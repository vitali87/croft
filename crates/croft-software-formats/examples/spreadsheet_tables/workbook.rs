//! Workbooks: reading xlsx, xls, ods and xlsb files into the grid, and writing the
//! edited cells of an xlsx back.

use std::path::Path;

use croft_software_formats::sheet::{column_letters, format_float, past_sheet_cap, split_header};

const XLSX_BYTES_CAP: u64 = 50 * 1024 * 1024;
/// The most cells one sheet's grid is built from, counting the dense
/// rectangle between its outermost values. The compressed-size cap above
/// doesn't bound this: repeat attributes, or two values at opposite
/// corners, expand a few hundred bytes to gigabytes (#1156).
const MAX_SHEET_CELLS: u64 = 10_000_000;

/// The formats a workbook comes in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Xlsx,
    Xls,
    Ods,
    Xlsb,
}

/// One worksheet, from the first row and column that hold something. Its first
/// row is the header.
#[derive(Clone, Debug, Default)]
pub struct Sheet {
    pub name: String,
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
    /// The row and the column of the header's first cell in the file, from 0.
    pub origin: (u32, u32),
    /// `(row, col)` of the xlsx body cells shown in a display form (a date,
    /// `21%`, `$1,234.50`; #1004), with the number the file stores for each,
    /// written as an unformatted cell shows it (`0.21`, the date's serial).
    pub raw_values: std::collections::HashMap<(usize, usize), String>,
}

impl Sheet {
    pub fn col_count(&self) -> usize {
        let widths = self.rows.iter().map(Vec::len);
        widths.max().unwrap_or(0).max(self.headers.len())
    }

    /// What the file holds for a cell: the number behind a formatted one.
    fn cell_value(&self, row: usize, col: usize) -> &str {
        let shown = || self.rows.get(row)?.get(col);
        (self.raw_values.get(&(row, col)).or_else(shown)).map_or("", String::as_str)
    }

    /// Change a body cell. `None` where the sheet has no such cell.
    pub fn set_cell(&mut self, row: usize, col: usize, value: String) -> Option<()> {
        let width = self.col_count();
        let cells = self.rows.get_mut(row).filter(|_| col < width)?;
        if cells.len() < width {
            cells.resize(width, String::new());
        }
        cells[col] = value;
        self.raw_values.remove(&(row, col));
        Some(())
    }
}

/// Read the sheets of the workbook at `path`.
pub fn open_workbook(path: &Path, kind: Kind) -> std::io::Result<Vec<Sheet>> {
    let size = std::fs::metadata(path)?.len();
    if size > XLSX_BYTES_CAP {
        return Err(past_sheet_cap(format!(
            "Spreadsheet too large ({size} bytes)"
        )));
    }
    // calamine expands an ODS's repeats while opening the workbook,
    // before any sheet is asked for, so its extent is measured from
    // the XML first.
    if kind == Kind::Ods {
        for (name, rows, cols) in ods_extents(path)? {
            check_sheet_extent(&name, rows, cols)?;
        }
    }
    let read = read_calamine_workbook(path, kind, &mut FormulaBudget::new());
    let sheets = read.map_err(|e| match e {
        WorkbookError::TooLarge(e) => e,
        WorkbookError::Calamine(e) => std::io::Error::other(format!("workbook open: {e}")),
    })?;
    if sheets.is_empty() {
        return Err(std::io::Error::other("workbook has no sheets"));
    }
    Ok(sheets)
}

const CONTENT_XML_VERSION: quick_xml::XmlVersion = quick_xml::XmlVersion::Explicit1_1;
pub const NORMALIZE_XML_VERSION: quick_xml::XmlVersion = quick_xml::XmlVersion::Explicit1_0;

/// Outcome of an xlsx edit save (#178, #1125).
pub struct XlsxSaveReport {
    /// The file with the cells changed; as it was when none could be.
    pub file: Vec<u8>,
    pub written: usize,
    /// In manual mode a recalculation request on load is insufficient.
    pub manual_recalculation: bool,
    /// Pending edits inside an intact array formula, excluding its anchor.
    pub array_blocked: Vec<String>,
    /// A1-style coordinates of formula cells left untouched because the
    /// caller did not consent to overwriting formulas.
    pub formula_skipped: Vec<String>,
    /// Formula cells whose cached results the save cleared (#1125), as
    /// `(sheet_name, row_1based, col_1based, formula)`, the formula without
    /// its `=` and expanded for each cell of a shared formula (empty when
    /// its text is unknown), so the open grid stops showing the old totals.
    pub cleared_formulas: Vec<(String, u32, u32, String)>,
}

/// A compressed shared template can expand into a separate formula per cell.
/// Limit retained text across all sheets, including rewritten dependents.
pub struct FormulaBudget(usize);

impl Default for FormulaBudget {
    fn default() -> Self {
        Self::new()
    }
}

impl FormulaBudget {
    pub fn new() -> Self {
        Self(64 * 1024 * 1024)
    }

    fn charge(&mut self, bytes: usize) -> Result<(), String> {
        self.0 = self
            .0
            .checked_sub(bytes)
            .ok_or_else(|| String::from("Workbook exceeds the formula memory limit"))?;
        Ok(())
    }
}

/// Write grid cell edits back into the workbook by patching only the edited
/// worksheet XML entries inside the `.xlsx` zip (#178): every untouched part
/// (styles, column widths, charts, drawings, shared strings, untouched cells)
/// is copied byte-for-byte and each edited cell's grid value is applied (booleans
/// as booleans, numbers as numbers, all else as inline strings). A cell that holds a FORMULA (`<f>`) is
/// skipped unless `overwrite_formulas`, since the grid shows calamine's cached
/// value and writing it back would destroy the formula silently.
///
/// Once any cell is written, every formula in the workbook loses its cached
/// result (`<v>`) and `xl/workbook.xml` asks for a full recalculation on load
/// (#1125): croft cannot recalculate, and a cached total left in place would
/// be shown as current by every reader after the inputs changed.
pub fn save_xlsx(
    sheets: &[Sheet],
    edits: &[(usize, usize, usize)],
    overwrite_formulas: bool,
    allow_manual_recalculation: bool,
    raw_zip: &[u8],
    budget: &mut FormulaBudget,
) -> Result<XlsxSaveReport, String> {
    use std::collections::{BTreeMap, HashMap};
    use std::io::{Read, Write};

    let mut archive =
        zip::ZipArchive::new(std::io::Cursor::new(raw_zip)).map_err(|e| e.to_string())?;

    let sheet_paths = resolve_xlsx_sheet_paths(&mut archive)?;

    // Group edits by target worksheet zip entry path -> row (1-based) -> col (1-based) -> value.
    type RowCellEdits = BTreeMap<u32, BTreeMap<u32, String>>;
    let mut edits_by_entry: HashMap<String, (String, RowCellEdits)> = HashMap::new();
    for &(si, r, c) in edits {
        let Some(data) = sheets.get(si) else {
            continue;
        };
        let entry_path = sheet_paths
            .get(&data.name)
            .ok_or_else(|| format!("Cannot locate worksheet {:?} for saving", data.name))?;
        let col = data.origin.1 + c as u32 + 1;
        let row = data.origin.0 + r as u32 + 2;
        let value = data.cell_value(r, c).to_string();
        edits_by_entry
            .entry(entry_path.clone())
            .or_insert_with(|| (data.name.clone(), BTreeMap::new()))
            .1
            .entry(row)
            .or_default()
            .insert(col, value);
    }

    let mut written = 0usize;
    let mut formula_skipped: Vec<String> = Vec::new();
    let mut any_formula_overwritten = false;
    let mut patched_xml: HashMap<String, Vec<u8>> = HashMap::new();

    let mut array_blocked = Vec::new();
    for (entry_path, (sheet_name, mut row_edits)) in edits_by_entry {
        let mut xml_bytes = Vec::new();
        {
            let mut file = archive.by_name(&entry_path).map_err(|e| e.to_string())?;
            file.read_to_end(&mut xml_bytes)
                .map_err(|e| e.to_string())?;
        }
        array_blocked.extend(hold_array_followers(
            &xml_bytes,
            &sheet_name,
            &mut row_edits,
            overwrite_formulas,
        )?);
        if row_edits.is_empty() {
            continue;
        }
        let patch = patch_worksheet_xml(
            &xml_bytes,
            &sheet_name,
            row_edits,
            overwrite_formulas,
            budget,
        )?;
        written += patch.written;
        formula_skipped.extend(patch.formula_skipped);
        any_formula_overwritten |= patch.formula_overwritten;
        patched_xml.insert(entry_path, patch.xml);
    }

    // Any written cell can change what a formula anywhere in the workbook
    // computes (#1125): drop every cached result and have the workbook
    // recalculated when it is next opened.
    let mut cleared_formulas = Vec::new();
    let mut manual_recalculation = false;
    if written > 0 {
        let wb_entry = resolve_zip_entry_name(&archive, "xl/workbook.xml")
            .ok_or_else(|| "missing xl/workbook.xml in xlsx archive".to_string())?;
        let mut wb_xml = Vec::new();
        archive
            .by_name(&wb_entry)
            .map_err(|e| e.to_string())?
            .read_to_end(&mut wb_xml)
            .map_err(|e| e.to_string())?;
        manual_recalculation = workbook_manual_calculation(&wb_xml)?;
        let mut worksheets: Vec<(&String, &String)> = sheet_paths.iter().collect();
        worksheets.sort();
        for (sheet_name, entry_path) in worksheets {
            let cleared = match patched_xml.get(entry_path) {
                Some(xml) => clear_formula_caches(xml, sheet_name, budget)?,
                None => {
                    let Ok(mut file) = archive.by_name(entry_path) else {
                        continue;
                    };
                    let mut xml = Vec::new();
                    file.read_to_end(&mut xml).map_err(|e| e.to_string())?;
                    clear_formula_caches(&xml, sheet_name, budget)?
                }
            };
            if let Some((xml, cells)) = cleared {
                patched_xml.insert(entry_path.clone(), xml);
                cleared_formulas.extend(cells);
            }
        }
        if manual_recalculation && !cleared_formulas.is_empty() && !allow_manual_recalculation {
            return Err(CONFIRM_MANUAL_RECALC.into());
        }
        patched_xml.insert(wb_entry, ensure_workbook_full_calc_on_load(&wb_xml)?);
    }

    // Overwriting a formula cell leaves any existing `xl/calcChain.xml`
    // pointing at a non-formula cell, which triggers Excel's corrupt-content
    // repair prompt. Drop the calculation chain (and its manifest/rel links)
    // when a formula was replaced so Excel rebuilds it cleanly on open.
    let mut dropped_entries: std::collections::HashSet<String> = std::collections::HashSet::new();
    if any_formula_overwritten {
        for i in 0..archive.len() {
            let file = archive.by_index(i).map_err(|e| e.to_string())?;
            let name = file.name().map_err(|e| e.to_string())?.into_owned();
            if name.eq_ignore_ascii_case("xl/calcChain.xml") {
                dropped_entries.insert(name);
            }
        }
        if !dropped_entries.is_empty() {
            if let Some(rels_name) = resolve_zip_entry_name(&archive, "xl/_rels/workbook.xml.rels")
                && let Ok(mut rels_file) = archive.by_name(&rels_name)
            {
                let mut rels_bytes = Vec::new();
                rels_file
                    .read_to_end(&mut rels_bytes)
                    .map_err(|e| e.to_string())?;
                patched_xml.insert(rels_name, strip_calc_chain_rels(&rels_bytes)?);
            }
            if let Some(ct_name) = resolve_zip_entry_name(&archive, "[Content_Types].xml")
                && let Ok(mut ct_file) = archive.by_name(&ct_name)
            {
                let mut ct_bytes = Vec::new();
                ct_file
                    .read_to_end(&mut ct_bytes)
                    .map_err(|e| e.to_string())?;
                patched_xml.insert(ct_name, strip_calc_chain_content_type(&ct_bytes)?);
            }
        }
    }

    let mut out_buf = std::io::Cursor::new(Vec::with_capacity(raw_zip.len()));
    {
        let mut writer = zip::ZipWriter::new(&mut out_buf);
        for i in 0..archive.len() {
            let file = archive.by_index(i).map_err(|e| e.to_string())?;
            let name = file.name().map_err(|e| e.to_string())?.into_owned();
            if dropped_entries.contains(&name) {
                continue;
            }
            if let Some(new_bytes) = patched_xml.get(&name) {
                let opts = zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Deflated);
                writer.start_file(&name, opts).map_err(|e| e.to_string())?;
                writer.write_all(new_bytes).map_err(|e| e.to_string())?;
            } else {
                writer.raw_copy_file(file).map_err(|e| e.to_string())?;
            }
        }
        writer.finish().map_err(|e| e.to_string())?;
    }

    let file = match written {
        0 => raw_zip.to_vec(),
        _ => out_buf.into_inner(),
    };
    Ok(XlsxSaveReport {
        file,
        array_blocked,
        written,
        formula_skipped,
        manual_recalculation: manual_recalculation && !cleared_formulas.is_empty(),
        cleared_formulas,
    })
}

pub const CONFIRM_MANUAL_RECALC: &str = "Manual calculation is enabled. Saving clears cached results. Recalculate in your spreadsheet app.";

/// The anchor and final result cell are inclusive, in one-based worksheet
/// coordinates. What-If tables store input addresses separately in r1/r2.
fn result_range(f: &quick_xml::events::BytesStart<'_>) -> Result<Option<[u32; 4]>, String> {
    let mut grouped = false;
    let mut range = None;
    for attr in f.attributes() {
        let attr = attr.map_err(|e| e.to_string())?;
        let value = attr
            .normalized_value(NORMALIZE_XML_VERSION)
            .map_err(|e| e.to_string())?;
        match attr.key.as_ref() {
            b"t" => grouped = matches!(value.as_ref(), "array" | "dataTable"),
            b"ref" => range = Some(value.replace('$', "")),
            _ => {}
        }
    }
    if !grouped {
        return Ok(None);
    }
    let Some(range) = range else { return Ok(None) };
    let (first, last) = range.split_once(':').unwrap_or((&range, &range));
    let (left, top) = parse_cell_ref(first)
        .filter(|&(c, r)| c > 0 && r > 0)
        .ok_or("Invalid formula anchor")?;
    let (right, bottom) = parse_cell_ref(last)
        .filter(|&(c, r)| c >= left && r >= top && c <= 16_384 && r <= 1_048_576)
        .ok_or("Invalid formula result range")?;
    Ok(Some([left, top, right, bottom]))
}

/// Grouped results belong to their anchor even without a cell element.
/// Visit only pending edits. Replacing the anchor with consent releases them.
fn hold_array_followers(
    xml: &[u8],
    sheet: &str,
    edits: &mut std::collections::BTreeMap<u32, std::collections::BTreeMap<u32, String>>,
    overwrite_formulas: bool,
) -> Result<Vec<String>, String> {
    use quick_xml::events::Event;
    let mut held = Vec::new();
    let mut reader = quick_xml::Reader::from_reader(xml);
    loop {
        match reader.read_event().map_err(|e| e.to_string())? {
            Event::Start(f) | Event::Empty(f) if f.local_name().as_ref() == b"f" => {
                let Some([left, top, right, bottom]) = result_range(&f)? else {
                    continue;
                };
                if overwrite_formulas && edits.get(&top).is_some_and(|row| row.contains_key(&left))
                {
                    continue;
                }
                for (&r, cells) in edits.range_mut(top..=bottom) {
                    cells.retain(|&c, _| {
                        if (left..=right).contains(&c) && (c, r) != (left, top) {
                            held.push(format!("{sheet}!{}{r}", column_letters(c)));
                            false
                        } else {
                            true
                        }
                    });
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    edits.retain(|_, row| !row.is_empty());
    Ok(held)
}

/// Preserve the workbook's calculation preference. Manual workbooks need
/// an explicit warning since the host may ignore fullCalcOnLoad.
fn workbook_manual_calculation(xml: &[u8]) -> Result<bool, String> {
    use quick_xml::events::Event;
    let mut reader = quick_xml::Reader::from_reader(xml);
    loop {
        match reader.read_event().map_err(|e| e.to_string())? {
            Event::Start(t) | Event::Empty(t) if t.local_name().as_ref() == b"calcPr" => {
                return Ok(t.attributes().flatten().any(|a| {
                    a.key.as_ref() == b"calcMode"
                        && a.normalized_value(NORMALIZE_XML_VERSION)
                            .is_ok_and(|v| v.eq_ignore_ascii_case("manual"))
                }));
            }
            Event::Eof => return Ok(false),
            _ => {}
        }
    }
}

/// Set `fullCalcOnLoad="1"` on `<calcPr>` in `xl/workbook.xml` (#1125), so
/// Excel and LibreOffice recalculate every formula when the saved workbook
/// opens instead of trusting results croft could not recompute. A workbook
/// without `<calcPr>` gains one where the schema orders it: before the first
/// element that follows it, or at the end of `<workbook>`.
fn ensure_workbook_full_calc_on_load(xml: &[u8]) -> Result<Vec<u8>, String> {
    use quick_xml::events::{BytesStart, Event};

    // The `CT_Workbook` children the schema puts after `calcPr`.
    const AFTER_CALC_PR: &[&[u8]] = &[
        b"oleSize",
        b"customWorkbookViews",
        b"pivotCaches",
        b"smartTagPr",
        b"smartTagTypes",
        b"webPublishing",
        b"fileRecoveryPr",
        b"webPublishObjects",
        b"extLst",
    ];
    fn with_full_calc(e: &BytesStart<'_>) -> BytesStart<'static> {
        let mut calc = BytesStart::new(String::from_utf8_lossy(e.name().as_ref()).into_owned());
        for attr in e.attributes().flatten() {
            if attr.key.local_name().as_ref() != b"fullCalcOnLoad" {
                calc.push_attribute(attr);
            }
        }
        calc.push_attribute(("fullCalcOnLoad", "1"));
        calc
    }
    let err = |e: &dyn std::fmt::Display| format!("xl/workbook.xml: {e}");

    let mut reader = quick_xml::Reader::from_reader(xml);
    let mut writer = quick_xml::Writer::new(Vec::with_capacity(xml.len() + 32));
    let mut buf = Vec::new();
    // Open elements; the root's children arrive at depth 1, and so does
    // the root's own end tag.
    let mut depth = 0usize;
    let mut prefix = String::new();
    let mut have_calc_pr = false;
    loop {
        let ev = reader.read_event_into(&mut buf).map_err(|e| err(&e))?;
        if !have_calc_pr && depth == 1 {
            let insert_here = match &ev {
                Event::Start(e) | Event::Empty(e) => {
                    AFTER_CALC_PR.contains(&e.local_name().as_ref())
                }
                Event::End(_) => true,
                _ => false,
            };
            if insert_here {
                have_calc_pr = true;
                let mut calc = BytesStart::new(prefixed_tag(&prefix, "calcPr"));
                calc.push_attribute(("fullCalcOnLoad", "1"));
                writer
                    .write_event(Event::Empty(calc))
                    .map_err(|e| err(&e))?;
            }
        }
        match ev {
            Event::Eof => break,
            Event::Empty(e) if depth == 1 && e.local_name().as_ref() == b"calcPr" => {
                have_calc_pr = true;
                writer.write_event(Event::Empty(with_full_calc(&e)))
            }
            Event::Start(e) if depth == 1 && e.local_name().as_ref() == b"calcPr" => {
                have_calc_pr = true;
                depth += 1;
                writer.write_event(Event::Start(with_full_calc(&e)))
            }
            Event::Start(e) => {
                if depth == 0 {
                    prefix = xml_tag_prefix(e.name().as_ref());
                }
                depth += 1;
                writer.write_event(Event::Start(e))
            }
            Event::End(e) => {
                depth = depth.saturating_sub(1);
                writer.write_event(Event::End(e))
            }
            other => writer.write_event(other),
        }
        .map_err(|e| err(&e))?;
        buf.clear();
    }
    Ok(writer.into_inner())
}

/// Drop the cached result of every formula cell in one worksheet part
/// (#1125): the `<v>` child goes, and so does the cell's `t`, which only
/// typed that result; the `<f>` stays exactly as it was. Returns the new
/// part and the cleared cells as `(sheet, row, col, formula)` (1-based,
/// formula without `=`, a shared formula expanded to each cell), or
/// `None` when the part holds no formula.
#[allow(clippy::type_complexity)]
fn clear_formula_caches(
    xml: &[u8],
    sheet_name: &str,
    budget: &mut FormulaBudget,
) -> Result<Option<(Vec<u8>, Vec<(String, u32, u32, String)>)>, String> {
    use quick_xml::events::{BytesEnd, BytesStart, Event};
    use std::collections::HashMap;

    let mut reader = quick_xml::Reader::from_reader(xml);
    let mut writer = quick_xml::Writer::new(Vec::with_capacity(xml.len()));
    let mut buf = Vec::new();
    let mut cell_buf = Vec::new();
    let mut cleared = Vec::new();
    // Shared-formula anchors by `si`, for the cells that only point at one.
    let mut masters: HashMap<String, SharedFormulaMaster> = HashMap::new();
    // Only the anchor of an array or data table carries an <f>. Its ref covers
    // cached results in the following cells. Keep ranges, never materialize
    // every coordinate in an untrusted workbook.
    // Result rectangles cannot overlap. Find the only candidate from
    // its left column and expire ranges in bottom-row order.
    let mut ranges = std::collections::BTreeMap::<u32, u32>::new();
    let mut expiry = std::collections::BinaryHeap::<std::cmp::Reverse<(u32, u32)>>::new();
    let mut in_sheet_data = false;
    let mut current_row_num = 0u32;
    let mut next_col = 1u32;
    let cell_ref = |e: &BytesStart<'_>, next_col: u32, row: u32| {
        e.attributes()
            .flatten()
            .find(|a| a.key.as_ref() == b"r")
            .and_then(|a| a.normalized_value(NORMALIZE_XML_VERSION).ok())
            .and_then(|s| parse_cell_ref(&s))
            .unwrap_or((next_col, row))
    };

    loop {
        let ev = reader
            .read_event_into(&mut buf)
            .map_err(|e| e.to_string())?;
        match ev {
            Event::Eof => break,
            Event::Start(ref e) if e.local_name().as_ref() == b"sheetData" => {
                in_sheet_data = true;
            }
            Event::End(ref e) if e.local_name().as_ref() == b"sheetData" => {
                in_sheet_data = false;
            }
            Event::Start(ref e) | Event::Empty(ref e)
                if in_sheet_data && e.local_name().as_ref() == b"row" =>
            {
                current_row_num = e
                    .attributes()
                    .flatten()
                    .find(|a| a.key.as_ref() == b"r")
                    .and_then(|a| a.normalized_value(NORMALIZE_XML_VERSION).ok())
                    .and_then(|s| s.parse::<u32>().ok())
                    .unwrap_or(current_row_num + 1);
                while let Some(&std::cmp::Reverse((bottom, left))) = expiry.peek() {
                    if bottom >= current_row_num {
                        break;
                    }
                    expiry.pop();
                    ranges.remove(&left);
                }
                next_col = 1;
            }
            Event::Empty(ref e) if in_sheet_data && e.local_name().as_ref() == b"c" => {
                next_col = cell_ref(e, next_col, current_row_num).0 + 1;
            }
            Event::Start(ref e) if in_sheet_data && e.local_name().as_ref() == b"c" => {
                let (col, row) = cell_ref(e, next_col, current_row_num);
                next_col = col + 1;
                let start = e.to_owned();
                // The cell's children, and what its `<f>` says.
                let mut children: Vec<Event<'static>> = Vec::new();
                let mut formula: Option<(String, Option<String>, bool)> = None;
                let mut in_f = false;
                let mut depth = 1usize;
                loop {
                    let inner = reader
                        .read_event_into(&mut cell_buf)
                        .map_err(|e| e.to_string())?;
                    match &inner {
                        Event::Start(t) | Event::Empty(t)
                            if depth == 1 && t.local_name().as_ref() == b"f" =>
                        {
                            let mut shared = None;
                            let mut has_ref = false;
                            let mut is_shared = false;

                            for attr in t.attributes().flatten() {
                                let value = attr
                                    .normalized_value(NORMALIZE_XML_VERSION)
                                    .map_err(|e| e.to_string())?;
                                match attr.key.as_ref() {
                                    b"t" => {
                                        is_shared = value.as_ref() == "shared";
                                    }
                                    b"si" => shared = Some(value.into_owned()),
                                    b"ref" => {
                                        has_ref = true;
                                    }
                                    _ => {}
                                }
                            }
                            if let Some([left, top, right, bottom]) = result_range(t)? {
                                if (left, top) != (col, row) {
                                    return Err("Invalid formula result anchor".into());
                                }
                                if ranges
                                    .range(..=right)
                                    .next_back()
                                    .is_some_and(|(_, &end)| end >= left)
                                {
                                    return Err("Overlapping formula result ranges".into());
                                }
                                ranges.insert(left, right);
                                expiry.push(std::cmp::Reverse((bottom, left)));
                            }
                            formula = Some((String::new(), shared.filter(|_| is_shared), has_ref));
                            if matches!(inner, Event::Start(_)) {
                                in_f = true;
                                depth += 1;
                            }
                        }
                        Event::Start(_) => depth += 1,
                        Event::End(_) => {
                            depth -= 1;
                            in_f = false;
                        }
                        Event::Text(t) if in_f => {
                            if let (Ok(s), Some(f)) =
                                (t.xml_content(CONTENT_XML_VERSION), formula.as_mut())
                            {
                                f.0.push_str(&s);
                            }
                        }
                        Event::CData(c) if in_f => {
                            if let (Ok(s), Some(f)) =
                                (c.xml_content(CONTENT_XML_VERSION), formula.as_mut())
                            {
                                f.0.push_str(&s);
                            }
                        }
                        Event::GeneralRef(r) if in_f => {
                            if let Some(f) = formula.as_mut() {
                                append_xml_ref(&mut f.0, r);
                            }
                        }
                        Event::Eof => return Err(String::from("worksheet ends inside a cell")),
                        _ => {}
                    }
                    if depth == 0 {
                        break;
                    }
                    children.push(inner.into_owned());
                    cell_buf.clear();
                }
                cell_buf.clear();
                let tag = String::from_utf8_lossy(start.name().as_ref()).into_owned();
                if formula.is_none()
                    && ranges
                        .range(..=col)
                        .next_back()
                        .is_some_and(|(_, &right)| col <= right)
                {
                    formula = Some((String::new(), None, false));
                }
                let Some((text, shared, has_ref)) = formula else {
                    writer
                        .write_event(Event::Start(start))
                        .map_err(|e| e.to_string())?;
                    for child in children {
                        writer.write_event(child).map_err(|e| e.to_string())?;
                    }
                    writer
                        .write_event(Event::End(BytesEnd::new(tag)))
                        .map_err(|e| e.to_string())?;
                    buf.clear();
                    continue;
                };
                let mut cleared_start = BytesStart::new(tag.clone());
                for attr in start.attributes().flatten() {
                    if attr.key.as_ref() != b"t" {
                        cleared_start.push_attribute(attr);
                    }
                }
                writer
                    .write_event(Event::Start(cleared_start))
                    .map_err(|e| e.to_string())?;
                // Every child but `<v>` (and what it holds).
                let mut child_depth = 0usize;
                let mut skipping = false;
                for child in children {
                    let at_top = child_depth == 0;
                    match &child {
                        Event::Start(_) => child_depth += 1,
                        Event::End(_) => child_depth -= 1,
                        _ => {}
                    }
                    if at_top {
                        skipping = match &child {
                            Event::Start(t) | Event::Empty(t) => t.local_name().as_ref() == b"v",
                            _ => false,
                        };
                    }
                    if !skipping {
                        writer.write_event(child).map_err(|e| e.to_string())?;
                    }
                }
                writer
                    .write_event(Event::End(BytesEnd::new(tag)))
                    .map_err(|e| e.to_string())?;
                let shown = match shared {
                    Some(si) if has_ref && !text.is_empty() => {
                        budget.charge(text.len())?;
                        masters.insert(
                            si,
                            SharedFormulaMaster {
                                col,
                                row,
                                formula: text.clone(),
                            },
                        );
                        text
                    }
                    Some(si) if text.is_empty() => masters.get(&si).map_or_else(String::new, |m| {
                        shift_excel_formula(
                            &m.formula,
                            i64::from(col) - i64::from(m.col),
                            i64::from(row) - i64::from(m.row),
                        )
                    }),
                    _ => text,
                };
                budget.charge(
                    shown
                        .len()
                        .saturating_add(sheet_name.len())
                        .saturating_add(std::mem::size_of::<(String, u32, u32, String)>()),
                )?;
                cleared.push((sheet_name.to_string(), row, col, shown));
                buf.clear();
                continue;
            }
            _ => {}
        }
        writer.write_event(ev).map_err(|e| e.to_string())?;
        buf.clear();
    }
    if cleared.is_empty() {
        return Ok(None);
    }
    Ok(Some((writer.into_inner(), cleared)))
}

/// Resolve an OOXML ZIP member path against `archive`, falling back to
/// ASCII case-insensitive matching so workbooks with uppercase entry names
/// (e.g. `xl/_rels/WORKBOOK.XML.RELS`) resolve to their actual member names.
fn resolve_zip_entry_name<R: std::io::Read + std::io::Seek>(
    archive: &zip::ZipArchive<R>,
    target: &str,
) -> Option<String> {
    let norm = target.replace('\\', "/");
    let norm = norm.trim_start_matches('/');
    if archive.index_for_name(norm).is_some() {
        return Some(norm.to_string());
    }
    archive
        .file_names()
        .flatten()
        .find(|name| name.eq_ignore_ascii_case(norm))
        .map(|name| name.into_owned())
}

/// Normalize a workbook relationship `Target` from `xl/_rels/workbook.xml.rels`
/// into an archive entry path (forward slashes, `.` and `..` segments resolved).
fn normalize_xlsx_rel_target(target: &str) -> String {
    let clean = target.replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    let is_abs = clean.starts_with('/');
    let is_xl_rooted = !is_abs && clean.to_ascii_lowercase().starts_with("xl/");
    if !is_abs && !is_xl_rooted {
        parts.push("xl");
    }
    for seg in clean.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

/// Remove `<Relationship>` entries referencing `calcChain.xml` from
/// `xl/_rels/workbook.xml.rels`.
fn strip_calc_chain_rels(xml: &[u8]) -> Result<Vec<u8>, String> {
    strip_xml_elements(xml, b"Relationship", |e| {
        e.attributes().flatten().any(|a| match a.key.as_ref() {
            b"Type" => a
                .normalized_value(NORMALIZE_XML_VERSION)
                .ok()
                .is_some_and(|v| v.ends_with("/calcChain")),
            b"Target" => a
                .normalized_value(NORMALIZE_XML_VERSION)
                .ok()
                .is_some_and(|v| {
                    normalize_xlsx_rel_target(&v).eq_ignore_ascii_case("xl/calcChain.xml")
                }),
            _ => false,
        })
    })
}

/// Remove `<Override>` entries referencing `/xl/calcChain.xml` from
/// `[Content_Types].xml`.
fn strip_calc_chain_content_type(xml: &[u8]) -> Result<Vec<u8>, String> {
    strip_xml_elements(xml, b"Override", |e| {
        e.attributes().flatten().any(|a| {
            a.key.as_ref() == b"PartName"
                && a.normalized_value(NORMALIZE_XML_VERSION)
                    .ok()
                    .is_some_and(|v| {
                        v.trim_start_matches('/')
                            .eq_ignore_ascii_case("xl/calcChain.xml")
                    })
        })
    })
}

/// Stream `xml` through `quick_xml`, omitting every element whose local name is
/// `local_name` and for which `should_drop` returns `true`.
fn strip_xml_elements(
    xml: &[u8],
    local_name: &[u8],
    should_drop: impl Fn(&quick_xml::events::BytesStart<'_>) -> bool,
) -> Result<Vec<u8>, String> {
    use quick_xml::events::Event;

    let mut reader = quick_xml::Reader::from_reader(xml);
    let mut writer = quick_xml::Writer::new(Vec::with_capacity(xml.len()));
    let mut buf = Vec::new();
    let mut skip_depth = 0usize;
    loop {
        let ev = reader
            .read_event_into(&mut buf)
            .map_err(|e| e.to_string())?;
        if skip_depth > 0 {
            match ev {
                Event::Start(_) => skip_depth += 1,
                Event::End(_) => skip_depth -= 1,
                Event::Eof => break,
                _ => {}
            }
            buf.clear();
            continue;
        }
        match ev {
            Event::Eof => break,
            Event::Empty(ref e) if e.local_name().as_ref() == local_name && should_drop(e) => {}
            Event::Start(ref e) if e.local_name().as_ref() == local_name && should_drop(e) => {
                skip_depth = 1;
            }
            _ => writer.write_event(ev).map_err(|e| e.to_string())?,
        }
        buf.clear();
    }
    Ok(writer.into_inner())
}

/// Map worksheet display names from `xl/workbook.xml` to their zip member paths
/// via `xl/_rels/workbook.xml.rels`.
pub fn resolve_xlsx_sheet_paths<R: std::io::Read + std::io::Seek>(
    archive: &mut zip::ZipArchive<R>,
) -> Result<std::collections::HashMap<String, String>, String> {
    use quick_xml::events::Event;
    use std::collections::HashMap;
    use std::io::Read;

    let wb_entry = resolve_zip_entry_name(archive, "xl/workbook.xml")
        .ok_or_else(|| "missing xl/workbook.xml in xlsx archive".to_string())?;
    let rels_entry = resolve_zip_entry_name(archive, "xl/_rels/workbook.xml.rels")
        .ok_or_else(|| "missing xl/_rels/workbook.xml.rels in xlsx archive".to_string())?;

    let mut wb_xml = Vec::new();
    archive
        .by_name(&wb_entry)
        .map_err(|e| e.to_string())?
        .read_to_end(&mut wb_xml)
        .map_err(|e| e.to_string())?;
    let mut rels_xml = Vec::new();
    archive
        .by_name(&rels_entry)
        .map_err(|e| e.to_string())?
        .read_to_end(&mut rels_xml)
        .map_err(|e| e.to_string())?;

    let mut rel_targets: HashMap<String, String> = HashMap::new();
    let mut reader = quick_xml::Reader::from_reader(rels_xml.as_slice());
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Empty(e)) | Ok(Event::Start(e))
                if e.local_name().as_ref() == b"Relationship" =>
            {
                let mut id = None;
                let mut target = None;
                for attr in e.attributes().flatten() {
                    match attr.key.as_ref() {
                        b"Id" => {
                            id = attr
                                .normalized_value(NORMALIZE_XML_VERSION)
                                .ok()
                                .map(|s| s.into_owned())
                        }
                        b"Target" => {
                            target = attr
                                .normalized_value(NORMALIZE_XML_VERSION)
                                .ok()
                                .map(|s| s.into_owned())
                        }
                        _ => {}
                    }
                }
                if let (Some(id), Some(target)) = (id, target) {
                    let norm = normalize_xlsx_rel_target(&target);
                    let resolved = resolve_zip_entry_name(archive, &norm).unwrap_or(norm);
                    rel_targets.insert(id, resolved);
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.to_string()),
            _ => {}
        }
        buf.clear();
    }

    let mut sheets = HashMap::new();
    let mut reader = quick_xml::Reader::from_reader(wb_xml.as_slice());
    buf.clear();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Empty(e)) | Ok(Event::Start(e)) if e.local_name().as_ref() == b"sheet" => {
                let mut name = None;
                let mut rid = None;
                for attr in e.attributes().flatten() {
                    if attr.key.as_ref() == b"name" {
                        // Calamine unescapes the raw name without XML
                        // whitespace normalization. Changing a tab to a space
                        // here would make a save miss the sheet it opened.
                        name = std::str::from_utf8(attr.value.as_ref())
                            .ok()
                            .and_then(|raw| quick_xml::escape::unescape(raw).ok())
                            .map(|name| name.into_owned());
                    } else if attr.key.as_ref() == b"r:id"
                        || attr.key.local_name().as_ref() == b"id"
                    {
                        rid = attr
                            .normalized_value(NORMALIZE_XML_VERSION)
                            .ok()
                            .map(|s| s.into_owned());
                    }
                }
                if let (Some(name), Some(rid)) = (name, rid)
                    && let Some(path) = rel_targets.get(&rid)
                {
                    sheets.insert(name, path.clone());
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.to_string()),
            _ => {}
        }
        buf.clear();
    }
    Ok(sheets)
}

/// Parse an A1-style cell reference (e.g. `"B3"`, `"AA12"`) into 1-based `(col, row)`.
fn parse_cell_ref(s: &str) -> Option<(u32, u32)> {
    let split = s.bytes().position(|b| b.is_ascii_digit())?;
    if split == 0 {
        return None;
    }
    let mut col: u32 = 0;
    for b in s[..split].bytes() {
        let up = b.to_ascii_uppercase();
        if !up.is_ascii_uppercase() {
            return None;
        }
        col = col.checked_mul(26)?.checked_add((up - b'A') as u32 + 1)?;
    }
    let row: u32 = s[split..].parse().ok()?;
    Some((col, row))
}

/// Extract the XML namespace prefix including its trailing colon (e.g. `"x:"`)
/// from a qualified element name, or `""` when the element is unprefixed.
fn xml_tag_prefix(name: &[u8]) -> String {
    match name.iter().position(|&b| b == b':') {
        Some(colon) => String::from_utf8_lossy(&name[..=colon]).into_owned(),
        None => String::new(),
    }
}

/// Qualify `local` with the worksheet's XML namespace `prefix` (e.g. `"x:"` + `"c"` -> `"x:c"`).
fn prefixed_tag(prefix: &str, local: &str) -> String {
    if prefix.is_empty() {
        local.to_string()
    } else {
        format!("{prefix}{local}")
    }
}

/// Emit a single `<c>` cell element, preserving the worksheet's XML namespace
/// prefix (`ns_prefix`) so patched cells remain in the spreadsheetml namespace.
fn write_xlsx_cell(
    writer: &mut quick_xml::Writer<Vec<u8>>,
    ns_prefix: &str,
    col: u32,
    row: u32,
    style: Option<&str>,
    value: &str,
) -> Result<(), String> {
    use quick_xml::events::{BytesEnd, BytesStart, BytesText, Event};

    let c_tag = prefixed_tag(ns_prefix, "c");
    let v_tag = prefixed_tag(ns_prefix, "v");
    let is_tag = prefixed_tag(ns_prefix, "is");
    let t_tag = prefixed_tag(ns_prefix, "t");

    let cell_ref = format!("{}{row}", column_letters(col));
    let mut c_start = BytesStart::new(c_tag.as_str());
    c_start.push_attribute(("r", cell_ref.as_str()));
    if let Some(s) = style {
        c_start.push_attribute(("s", s));
    }

    if value.eq_ignore_ascii_case("true") || value.eq_ignore_ascii_case("false") {
        c_start.push_attribute(("t", "b"));
        writer
            .write_event(Event::Start(c_start))
            .map_err(|e| e.to_string())?;
        writer
            .write_event(Event::Start(BytesStart::new(v_tag.as_str())))
            .map_err(|e| e.to_string())?;
        let bit = if value.eq_ignore_ascii_case("true") {
            "1"
        } else {
            "0"
        };
        writer
            .write_event(Event::Text(BytesText::new(bit)))
            .map_err(|e| e.to_string())?;
        writer
            .write_event(Event::End(BytesEnd::new(v_tag.as_str())))
            .map_err(|e| e.to_string())?;
        writer
            .write_event(Event::End(BytesEnd::new(c_tag.as_str())))
            .map_err(|e| e.to_string())?;
    } else if let Some(n) = xlsx_number(value) {
        writer
            .write_event(Event::Start(c_start))
            .map_err(|e| e.to_string())?;
        writer
            .write_event(Event::Start(BytesStart::new(v_tag.as_str())))
            .map_err(|e| e.to_string())?;
        let num_str = n.to_string();
        writer
            .write_event(Event::Text(BytesText::new(&num_str)))
            .map_err(|e| e.to_string())?;
        writer
            .write_event(Event::End(BytesEnd::new(v_tag.as_str())))
            .map_err(|e| e.to_string())?;
        writer
            .write_event(Event::End(BytesEnd::new(c_tag.as_str())))
            .map_err(|e| e.to_string())?;
    } else {
        c_start.push_attribute(("t", "inlineStr"));
        writer
            .write_event(Event::Start(c_start))
            .map_err(|e| e.to_string())?;
        writer
            .write_event(Event::Start(BytesStart::new(is_tag.as_str())))
            .map_err(|e| e.to_string())?;
        let mut t_start = BytesStart::new(t_tag.as_str());
        if value.starts_with(char::is_whitespace) || value.ends_with(char::is_whitespace) {
            t_start.push_attribute(("xml:space", "preserve"));
        }
        writer
            .write_event(Event::Start(t_start))
            .map_err(|e| e.to_string())?;
        writer
            .write_event(Event::Text(BytesText::new(value)))
            .map_err(|e| e.to_string())?;
        writer
            .write_event(Event::End(BytesEnd::new(t_tag.as_str())))
            .map_err(|e| e.to_string())?;
        writer
            .write_event(Event::End(BytesEnd::new(is_tag.as_str())))
            .map_err(|e| e.to_string())?;
        writer
            .write_event(Event::End(BytesEnd::new(c_tag.as_str())))
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Emit a newly inserted `<row>` element with all pending cells for `row`.
/// Returns how many cells that is.
fn write_new_xlsx_row(
    writer: &mut quick_xml::Writer<Vec<u8>>,
    ns_prefix: &str,
    row: u32,
    cols: &std::collections::BTreeMap<u32, String>,
) -> Result<usize, String> {
    use quick_xml::events::{BytesEnd, BytesStart, Event};

    let row_tag = prefixed_tag(ns_prefix, "row");
    let mut r_start = BytesStart::new(row_tag.as_str());
    let r_str = row.to_string();
    r_start.push_attribute(("r", r_str.as_str()));
    writer
        .write_event(Event::Start(r_start))
        .map_err(|e| e.to_string())?;
    let mut written = 0usize;
    for (&col, val) in cols {
        write_xlsx_cell(writer, ns_prefix, col, row, None, val)?;
        written += 1;
    }
    writer
        .write_event(Event::End(BytesEnd::new(row_tag.as_str())))
        .map_err(|e| e.to_string())?;
    Ok(written)
}

struct SharedFormulaMaster {
    col: u32,
    row: u32,
    formula: String,
}

pub fn append_xml_ref(out: &mut String, r: &quick_xml::events::BytesRef<'_>) {
    if let Ok(Some(ch)) = r.resolve_char_ref() {
        out.push(ch);
        return;
    }
    if let Ok(name) = r.xml_content(CONTENT_XML_VERSION) {
        match name.as_ref() {
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "amp" => out.push('&'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            other => {
                out.push('&');
                out.push_str(other);
                out.push(';');
            }
        }
    }
}

fn parse_col_letters(s: &str) -> Option<u32> {
    if s.is_empty() || s.len() > 3 {
        return None;
    }
    let mut col: u32 = 0;
    for b in s.bytes() {
        let up = b.to_ascii_uppercase();
        if !up.is_ascii_uppercase() {
            return None;
        }
        col = col.checked_mul(26)?.checked_add((up - b'A') as u32 + 1)?;
    }
    (1..=16_384).contains(&col).then_some(col)
}

/// Shift relative A1 cell references, whole-column ranges (`A:B`), and
/// whole-row ranges (`1:2`) inside an Excel formula by `(d_col, d_row)` while
/// leaving string literals, quoted sheet names, function names, sheet prefixes
/// (`S1!`), and `$`-pinned components untouched.
fn shift_excel_formula(formula: &str, d_col: i64, d_row: i64) -> String {
    if d_col == 0 && d_row == 0 {
        return formula.to_string();
    }
    let bytes = formula.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len + 8);
    let mut i = 0;

    let is_ident_left = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'.';
    let is_ident_right =
        |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'.' || b == b'(' || b == b'!';

    while i < len {
        let b = bytes[i];
        if b == b'"' || b == b'\'' {
            let quote = b;
            let start = i;
            i += 1;
            while i < len {
                if bytes[i] == quote {
                    i += 1;
                    if i < len && bytes[i] == quote {
                        i += 1;
                    } else {
                        break;
                    }
                } else {
                    i += formula[i..].chars().next().map_or(1, char::len_utf8);
                }
            }
            out.push_str(&formula[start..i]);
            continue;
        }

        if (b == b'$' || b.is_ascii_alphabetic()) && (i == 0 || !is_ident_left(bytes[i - 1])) {
            let mut j = i;
            let col_abs = bytes[j] == b'$';
            if col_abs {
                j += 1;
            }
            let col_start = j;
            while j < len && bytes[j].is_ascii_alphabetic() && j - col_start < 3 {
                j += 1;
            }
            let col_end = j;
            if col_end > col_start && j < len {
                let row_abs = bytes[j] == b'$';
                if row_abs {
                    j += 1;
                }
                let row_start = j;
                if j < len && (b'1'..=b'9').contains(&bytes[j]) {
                    while j < len && bytes[j].is_ascii_digit() && j - row_start < 7 {
                        j += 1;
                    }
                    let row_end = j;
                    let right_ok = j == len || !is_ident_right(bytes[j]);
                    if right_ok
                        && let Some((col, row)) = parse_cell_ref(&format!(
                            "{}{}",
                            &formula[col_start..col_end],
                            &formula[row_start..row_end]
                        ))
                        && col <= 16_384
                        && row <= 1_048_576
                    {
                        let new_col = if col_abs {
                            col as i64
                        } else {
                            col as i64 + d_col
                        };
                        let new_row = if row_abs {
                            row as i64
                        } else {
                            row as i64 + d_row
                        };
                        if (1..=16_384).contains(&new_col) && (1..=1_048_576).contains(&new_row) {
                            if col_abs {
                                out.push('$');
                            }
                            out.push_str(&column_letters(new_col as u32));
                            if row_abs {
                                out.push('$');
                            }
                            out.push_str(&new_row.to_string());
                        } else {
                            out.push_str("#REF!");
                        }
                        i = j;
                        continue;
                    }
                } else if !row_abs && bytes[col_end] == b':' && (i == 0 || bytes[i - 1] != b':') {
                    let mut k = col_end + 1;
                    let col2_abs = k < len && bytes[k] == b'$';
                    if col2_abs {
                        k += 1;
                    }
                    let col2_start = k;
                    while k < len && bytes[k].is_ascii_alphabetic() && k - col2_start < 3 {
                        k += 1;
                    }
                    let col2_end = k;
                    let right_ok = col2_end > col2_start
                        && (k == len || (!is_ident_right(bytes[k]) && bytes[k] != b':'));
                    if right_ok
                        && let Some(col1) = parse_col_letters(&formula[col_start..col_end])
                        && let Some(col2) = parse_col_letters(&formula[col2_start..col2_end])
                    {
                        let new_col1 = if col_abs {
                            col1 as i64
                        } else {
                            col1 as i64 + d_col
                        };
                        let new_col2 = if col2_abs {
                            col2 as i64
                        } else {
                            col2 as i64 + d_col
                        };
                        if (1..=16_384).contains(&new_col1) && (1..=16_384).contains(&new_col2) {
                            if col_abs {
                                out.push('$');
                            }
                            out.push_str(&column_letters(new_col1 as u32));
                            out.push(':');
                            if col2_abs {
                                out.push('$');
                            }
                            out.push_str(&column_letters(new_col2 as u32));
                        } else {
                            out.push_str("#REF!");
                        }
                        i = k;
                        continue;
                    }
                }
            }
        }

        if (b == b'$' || (b'1'..=b'9').contains(&b))
            && (i == 0 || (!is_ident_left(bytes[i - 1]) && bytes[i - 1] != b':'))
        {
            let mut j = i;
            let row1_abs = bytes[j] == b'$';
            if row1_abs {
                j += 1;
            }
            let row1_start = j;
            if j < len && (b'1'..=b'9').contains(&bytes[j]) {
                while j < len && bytes[j].is_ascii_digit() && j - row1_start < 7 {
                    j += 1;
                }
                let row1_end = j;
                if j < len && bytes[j] == b':' {
                    let mut k = j + 1;
                    let row2_abs = k < len && bytes[k] == b'$';
                    if row2_abs {
                        k += 1;
                    }
                    let row2_start = k;
                    if k < len && (b'1'..=b'9').contains(&bytes[k]) {
                        while k < len && bytes[k].is_ascii_digit() && k - row2_start < 7 {
                            k += 1;
                        }
                        let row2_end = k;
                        let right_ok = k == len || (!is_ident_right(bytes[k]) && bytes[k] != b':');
                        if right_ok
                            && let Ok(row1) = formula[row1_start..row1_end].parse::<u32>()
                            && let Ok(row2) = formula[row2_start..row2_end].parse::<u32>()
                            && (1..=1_048_576).contains(&row1)
                            && (1..=1_048_576).contains(&row2)
                        {
                            let new_row1 = if row1_abs {
                                row1 as i64
                            } else {
                                row1 as i64 + d_row
                            };
                            let new_row2 = if row2_abs {
                                row2 as i64
                            } else {
                                row2 as i64 + d_row
                            };
                            if (1..=1_048_576).contains(&new_row1)
                                && (1..=1_048_576).contains(&new_row2)
                            {
                                if row1_abs {
                                    out.push('$');
                                }
                                out.push_str(&new_row1.to_string());
                                out.push(':');
                                if row2_abs {
                                    out.push('$');
                                }
                                out.push_str(&new_row2.to_string());
                            } else {
                                out.push_str("#REF!");
                            }
                            i = k;
                            continue;
                        }
                    }
                }
            }
        }

        let ch = formula[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Pre-scan `xml` for shared-formula masters (`<f t="shared" ref="..." si="N">`),
/// returning every master (for expanding overwritten dependents) along with the
/// `si` keys whose master cell is itself in `pending_rows`.
#[allow(clippy::type_complexity)]
fn collect_shared_masters(
    xml: &[u8],
    pending_rows: &std::collections::BTreeMap<u32, std::collections::BTreeMap<u32, String>>,
    budget: &mut FormulaBudget,
) -> Result<
    (
        std::collections::HashMap<String, SharedFormulaMaster>,
        std::collections::HashSet<String>,
    ),
    String,
> {
    use quick_xml::events::Event;
    use std::collections::{HashMap, HashSet};

    let mut masters = HashMap::new();
    let mut replaced = HashSet::new();
    let mut reader = quick_xml::Reader::from_reader(xml);
    let mut buf = Vec::new();
    let mut in_sheet_data = false;
    let mut current_row_num = 0u32;
    let mut next_col = 1u32;
    let mut current_cell: Option<(u32, u32)> = None;
    let mut active_master: Option<(String, u32, u32, bool, String)> = None;

    loop {
        match reader
            .read_event_into(&mut buf)
            .map_err(|e| e.to_string())?
        {
            Event::Eof => break,
            Event::Start(ref e) if !in_sheet_data && e.local_name().as_ref() == b"sheetData" => {
                in_sheet_data = true;
            }
            Event::End(ref e) if in_sheet_data && e.local_name().as_ref() == b"sheetData" => {
                in_sheet_data = false;
            }
            Event::Start(ref e) | Event::Empty(ref e)
                if in_sheet_data && e.local_name().as_ref() == b"row" =>
            {
                current_row_num = e
                    .attributes()
                    .flatten()
                    .find(|a| a.key.as_ref() == b"r")
                    .and_then(|a| a.normalized_value(NORMALIZE_XML_VERSION).ok())
                    .and_then(|s| s.parse::<u32>().ok())
                    .unwrap_or(current_row_num + 1);
                next_col = 1;
            }
            Event::Start(ref e) if in_sheet_data && e.local_name().as_ref() == b"c" => {
                let coords = e
                    .attributes()
                    .flatten()
                    .find(|a| a.key.as_ref() == b"r")
                    .and_then(|a| a.normalized_value(NORMALIZE_XML_VERSION).ok())
                    .and_then(|s| parse_cell_ref(&s))
                    .unwrap_or((next_col, current_row_num));
                next_col = coords.0 + 1;
                current_cell = Some(coords);
            }
            Event::Empty(ref e) if in_sheet_data && e.local_name().as_ref() == b"c" => {
                let coords = e
                    .attributes()
                    .flatten()
                    .find(|a| a.key.as_ref() == b"r")
                    .and_then(|a| a.normalized_value(NORMALIZE_XML_VERSION).ok())
                    .and_then(|s| parse_cell_ref(&s))
                    .unwrap_or((next_col, current_row_num));
                next_col = coords.0 + 1;
            }
            Event::End(ref e) if in_sheet_data && e.local_name().as_ref() == b"c" => {
                current_cell = None;
            }
            Event::Start(ref e)
                if in_sheet_data && current_cell.is_some() && e.local_name().as_ref() == b"f" =>
            {
                let (col, row) = current_cell.unwrap();
                let will_overwrite = pending_rows
                    .get(&row)
                    .is_some_and(|cols| cols.contains_key(&col));
                let mut is_shared = false;
                let mut has_ref = false;
                let mut si = None;
                for attr in e.attributes().flatten() {
                    match attr.key.as_ref() {
                        b"t" => {
                            is_shared = attr
                                .normalized_value(NORMALIZE_XML_VERSION)
                                .is_ok_and(|v| v.as_ref() == "shared");
                        }
                        b"ref" => has_ref = true,
                        b"si" => {
                            si = attr
                                .normalized_value(NORMALIZE_XML_VERSION)
                                .ok()
                                .map(|v| v.into_owned())
                        }
                        _ => {}
                    }
                }
                if is_shared
                    && has_ref
                    && let Some(si) = si
                {
                    active_master = Some((si, col, row, will_overwrite, String::new()));
                }
            }
            Event::Text(ref t) if active_master.is_some() => {
                if let Ok(s) = t.xml_content(CONTENT_XML_VERSION) {
                    active_master.as_mut().unwrap().4.push_str(&s);
                }
            }
            Event::CData(ref c) if active_master.is_some() => {
                if let Ok(s) = c.xml_content(CONTENT_XML_VERSION) {
                    active_master.as_mut().unwrap().4.push_str(&s);
                }
            }
            Event::GeneralRef(ref r) if active_master.is_some() => {
                append_xml_ref(&mut active_master.as_mut().unwrap().4, r);
            }
            Event::End(ref e) if active_master.is_some() && e.local_name().as_ref() == b"f" => {
                let (si, col, row, will_overwrite, formula) = active_master.take().unwrap();
                if !formula.is_empty() {
                    budget.charge(formula.len())?;
                    if will_overwrite {
                        replaced.insert(si.clone());
                    }
                    masters.insert(si, SharedFormulaMaster { col, row, formula });
                }
            }
            _ => {}
        }
        buf.clear();
    }
    Ok((masters, replaced))
}

/// Replace any surviving shared-formula dependent (`<f t="shared" si="N"/>` or
/// `<f t="shared" si="N"></f>`) whose master was overwritten with a standalone
/// formula shifted to that dependent's coordinate.
fn materialize_orphaned_shared_formulas(
    xml: &[u8],
    all_masters: &std::collections::HashMap<String, SharedFormulaMaster>,
    replaced_si: &std::collections::HashSet<String>,
    budget: &mut FormulaBudget,
) -> Result<Vec<u8>, String> {
    use quick_xml::events::{BytesEnd, BytesStart, BytesText, Event};

    let mut reader = quick_xml::Reader::from_reader(xml);
    let mut writer = quick_xml::Writer::new(Vec::with_capacity(xml.len() + 256));
    let mut buf = Vec::new();
    let mut in_sheet_data = false;
    let mut current_row_num = 0u32;
    let mut next_col = 1u32;
    let mut current_cell: Option<(u32, u32)> = None;

    let write_standalone_f = |writer: &mut quick_xml::Writer<Vec<u8>>,
                              tag: &BytesStart<'_>,
                              formula: &str|
     -> Result<(), String> {
        let qname = String::from_utf8_lossy(tag.name().as_ref()).into_owned();
        let mut f_start = BytesStart::new(qname.as_str());
        for attr in tag.attributes().flatten() {
            if !matches!(attr.key.as_ref(), b"t" | b"si" | b"ref") {
                f_start.push_attribute(attr);
            }
        }
        writer
            .write_event(Event::Start(f_start))
            .map_err(|e| e.to_string())?;
        writer
            .write_event(Event::Text(BytesText::new(formula)))
            .map_err(|e| e.to_string())?;
        writer
            .write_event(Event::End(BytesEnd::new(qname.as_str())))
            .map_err(|e| e.to_string())?;
        Ok(())
    };

    let shared_dependent_si = |tag: &BytesStart<'_>| -> Option<String> {
        let mut is_shared = false;
        let mut has_ref = false;
        let mut si = None;
        for attr in tag.attributes().flatten() {
            match attr.key.as_ref() {
                b"t" => {
                    is_shared = attr
                        .normalized_value(NORMALIZE_XML_VERSION)
                        .is_ok_and(|v| v.as_ref() == "shared");
                }
                b"ref" => has_ref = true,
                b"si" => {
                    si = attr
                        .normalized_value(NORMALIZE_XML_VERSION)
                        .ok()
                        .map(|v| v.into_owned())
                }
                _ => {}
            }
        }
        if is_shared && !has_ref { si } else { None }
    };

    loop {
        let ev = reader
            .read_event_into(&mut buf)
            .map_err(|e| e.to_string())?;
        match ev {
            Event::Eof => break,
            Event::Start(ref e) if !in_sheet_data && e.local_name().as_ref() == b"sheetData" => {
                in_sheet_data = true;
                writer.write_event(ev).map_err(|e| e.to_string())?;
            }
            Event::End(ref e) if in_sheet_data && e.local_name().as_ref() == b"sheetData" => {
                in_sheet_data = false;
                writer.write_event(ev).map_err(|e| e.to_string())?;
            }
            Event::Start(ref e) | Event::Empty(ref e)
                if in_sheet_data && e.local_name().as_ref() == b"row" =>
            {
                current_row_num = e
                    .attributes()
                    .flatten()
                    .find(|a| a.key.as_ref() == b"r")
                    .and_then(|a| a.normalized_value(NORMALIZE_XML_VERSION).ok())
                    .and_then(|s| s.parse::<u32>().ok())
                    .unwrap_or(current_row_num + 1);
                next_col = 1;
                writer.write_event(ev).map_err(|e| e.to_string())?;
            }
            Event::Start(ref e) if in_sheet_data && e.local_name().as_ref() == b"c" => {
                let coords = e
                    .attributes()
                    .flatten()
                    .find(|a| a.key.as_ref() == b"r")
                    .and_then(|a| a.normalized_value(NORMALIZE_XML_VERSION).ok())
                    .and_then(|s| parse_cell_ref(&s))
                    .unwrap_or((next_col, current_row_num));
                next_col = coords.0 + 1;
                current_cell = Some(coords);
                writer.write_event(ev).map_err(|e| e.to_string())?;
            }
            Event::Empty(ref e) if in_sheet_data && e.local_name().as_ref() == b"c" => {
                let coords = e
                    .attributes()
                    .flatten()
                    .find(|a| a.key.as_ref() == b"r")
                    .and_then(|a| a.normalized_value(NORMALIZE_XML_VERSION).ok())
                    .and_then(|s| parse_cell_ref(&s))
                    .unwrap_or((next_col, current_row_num));
                next_col = coords.0 + 1;
                writer.write_event(ev).map_err(|e| e.to_string())?;
            }
            Event::End(ref e) if in_sheet_data && e.local_name().as_ref() == b"c" => {
                current_cell = None;
                writer.write_event(ev).map_err(|e| e.to_string())?;
            }
            Event::Empty(ref e)
                if in_sheet_data && current_cell.is_some() && e.local_name().as_ref() == b"f" =>
            {
                if let Some(si) = shared_dependent_si(e)
                    && replaced_si.contains(&si)
                    && let Some(master) = all_masters.get(&si)
                {
                    let (col, row) = current_cell.unwrap();
                    let shifted = shift_excel_formula(
                        &master.formula,
                        col as i64 - master.col as i64,
                        row as i64 - master.row as i64,
                    );
                    budget.charge(shifted.len())?;
                    write_standalone_f(&mut writer, e, &shifted)?;
                } else {
                    writer.write_event(ev).map_err(|e| e.to_string())?;
                }
            }
            Event::Start(ref e)
                if in_sheet_data && current_cell.is_some() && e.local_name().as_ref() == b"f" =>
            {
                if let Some(si) = shared_dependent_si(e)
                    && replaced_si.contains(&si)
                    && let Some(master) = all_masters.get(&si)
                {
                    let tag_owned = e.to_owned();
                    let mut inner_text = String::new();
                    let mut inner_buf = Vec::new();
                    let mut depth = 1usize;
                    while depth > 0 {
                        match reader
                            .read_event_into(&mut inner_buf)
                            .map_err(|err| err.to_string())?
                        {
                            Event::Start(_) => depth += 1,
                            Event::End(_) => depth -= 1,
                            Event::Text(ref t) if depth == 1 => {
                                if let Ok(s) = t.xml_content(CONTENT_XML_VERSION) {
                                    inner_text.push_str(&s);
                                }
                            }
                            Event::CData(ref c) if depth == 1 => {
                                if let Ok(s) = c.xml_content(CONTENT_XML_VERSION) {
                                    inner_text.push_str(&s);
                                }
                            }
                            Event::GeneralRef(ref r) if depth == 1 => {
                                append_xml_ref(&mut inner_text, r);
                            }
                            Event::Eof => break,
                            _ => {}
                        }
                        inner_buf.clear();
                    }
                    let (col, row) = current_cell.unwrap();
                    let formula = if inner_text.is_empty() {
                        shift_excel_formula(
                            &master.formula,
                            col as i64 - master.col as i64,
                            row as i64 - master.row as i64,
                        )
                    } else {
                        inner_text
                    };
                    budget.charge(formula.len())?;
                    write_standalone_f(&mut writer, &tag_owned, &formula)?;
                } else {
                    writer.write_event(ev).map_err(|e| e.to_string())?;
                }
            }
            _ => {
                writer.write_event(ev).map_err(|e| e.to_string())?;
            }
        }
        buf.clear();
    }
    Ok(writer.into_inner())
}

/// Result of patching one `.xlsx` worksheet XML part.
struct WorksheetPatch {
    xml: Vec<u8>,
    written: usize,
    formula_skipped: Vec<String>,
    formula_overwritten: bool,
}

fn patch_worksheet_xml(
    xml: &[u8],
    sheet_name: &str,
    mut pending_rows: std::collections::BTreeMap<u32, std::collections::BTreeMap<u32, String>>,
    overwrite_formulas: bool,
    budget: &mut FormulaBudget,
) -> Result<WorksheetPatch, String> {
    use quick_xml::events::{BytesEnd, Event};

    let (all_masters, replaced_si) = if overwrite_formulas {
        collect_shared_masters(xml, &pending_rows, budget)?
    } else {
        (
            std::collections::HashMap::new(),
            std::collections::HashSet::new(),
        )
    };

    let mut reader = quick_xml::Reader::from_reader(xml);
    let mut writer = quick_xml::Writer::new(Vec::with_capacity(xml.len() + 256));
    let mut buf = Vec::new();
    let mut written = 0usize;
    let mut formula_skipped = Vec::new();
    let mut formula_overwritten = false;
    let mut in_sheet_data = false;
    let mut ns_prefix = String::new();
    let mut current_row_num = 0u32;
    let mut current_col = 0u32;
    let mut current_row_edits: Option<std::collections::BTreeMap<u32, String>> = None;

    loop {
        let ev = reader
            .read_event_into(&mut buf)
            .map_err(|e| e.to_string())?;
        match ev {
            Event::Eof => break,
            Event::Start(ref e) if !in_sheet_data && e.local_name().as_ref() == b"sheetData" => {
                in_sheet_data = true;
                ns_prefix = xml_tag_prefix(e.name().as_ref());
                writer.write_event(ev).map_err(|e| e.to_string())?;
            }
            Event::Empty(ref e) if !in_sheet_data && e.local_name().as_ref() == b"sheetData" => {
                ns_prefix = xml_tag_prefix(e.name().as_ref());
                let sd_tag = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                let start = e.to_owned();
                writer
                    .write_event(Event::Start(start))
                    .map_err(|e| e.to_string())?;
                for (r, cols) in std::mem::take(&mut pending_rows) {
                    written += write_new_xlsx_row(&mut writer, &ns_prefix, r, &cols)?;
                }
                writer
                    .write_event(Event::End(BytesEnd::new(sd_tag.as_str())))
                    .map_err(|e| e.to_string())?;
            }
            Event::End(ref e) if in_sheet_data && e.local_name().as_ref() == b"sheetData" => {
                for (r, cols) in std::mem::take(&mut pending_rows) {
                    written += write_new_xlsx_row(&mut writer, &ns_prefix, r, &cols)?;
                }
                in_sheet_data = false;
                writer.write_event(ev).map_err(|e| e.to_string())?;
            }
            Event::Start(ref e)
                if in_sheet_data
                    && current_row_edits.is_none()
                    && e.local_name().as_ref() == b"row" =>
            {
                let row_num = e
                    .attributes()
                    .flatten()
                    .find(|a| a.key.as_ref() == b"r")
                    .and_then(|a| a.normalized_value(NORMALIZE_XML_VERSION).ok())
                    .and_then(|s| s.parse::<u32>().ok())
                    .unwrap_or(current_row_num + 1);
                current_row_num = row_num;
                current_col = 0;
                // Emit any new rows that sort before this row.
                let earlier: Vec<u32> = pending_rows.range(..row_num).map(|(&k, _)| k).collect();
                for r in earlier {
                    if let Some(cols) = pending_rows.remove(&r) {
                        written += write_new_xlsx_row(&mut writer, &ns_prefix, r, &cols)?;
                    }
                }
                current_row_edits = pending_rows.remove(&row_num);
                writer.write_event(ev).map_err(|e| e.to_string())?;
            }
            Event::Empty(ref e)
                if in_sheet_data
                    && current_row_edits.is_none()
                    && e.local_name().as_ref() == b"row" =>
            {
                let row_num = e
                    .attributes()
                    .flatten()
                    .find(|a| a.key.as_ref() == b"r")
                    .and_then(|a| a.normalized_value(NORMALIZE_XML_VERSION).ok())
                    .and_then(|s| s.parse::<u32>().ok())
                    .unwrap_or(current_row_num + 1);
                current_row_num = row_num;
                let earlier: Vec<u32> = pending_rows.range(..row_num).map(|(&k, _)| k).collect();
                for r in earlier {
                    if let Some(cols) = pending_rows.remove(&r) {
                        written += write_new_xlsx_row(&mut writer, &ns_prefix, r, &cols)?;
                    }
                }
                if let Some(cols) = pending_rows.remove(&row_num) {
                    let row_tag = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                    writer
                        .write_event(Event::Start(e.to_owned()))
                        .map_err(|e| e.to_string())?;
                    for (col, val) in cols {
                        write_xlsx_cell(&mut writer, &ns_prefix, col, row_num, None, &val)?;
                        written += 1;
                    }
                    writer
                        .write_event(Event::End(BytesEnd::new(row_tag.as_str())))
                        .map_err(|e| e.to_string())?;
                } else {
                    writer.write_event(ev).map_err(|e| e.to_string())?;
                }
            }
            Event::End(ref e)
                if in_sheet_data
                    && current_row_edits.is_some()
                    && e.local_name().as_ref() == b"row" =>
            {
                if let Some(rem_cols) = current_row_edits.take() {
                    for (col, val) in rem_cols {
                        write_xlsx_cell(&mut writer, &ns_prefix, col, current_row_num, None, &val)?;
                        written += 1;
                    }
                }
                writer.write_event(ev).map_err(|e| e.to_string())?;
            }
            Event::Start(ref e)
                if in_sheet_data
                    && current_row_edits.is_some()
                    && e.local_name().as_ref() == b"c" =>
            {
                let (c_col, c_row) = match e
                    .attributes()
                    .flatten()
                    .find(|a| a.key.as_ref() == b"r")
                    .and_then(|a| a.normalized_value(NORMALIZE_XML_VERSION).ok())
                    .and_then(|s| parse_cell_ref(&s))
                {
                    Some((col, row)) => {
                        current_col = col;
                        (col, row)
                    }
                    None => {
                        current_col += 1;
                        (current_col, current_row_num)
                    }
                };
                let style = e
                    .attributes()
                    .flatten()
                    .find(|a| a.key.as_ref() == b"s")
                    .and_then(|a| a.normalized_value(NORMALIZE_XML_VERSION).ok())
                    .map(|s| s.into_owned());
                let row_map = current_row_edits.as_mut().unwrap();
                let earlier_cols: Vec<u32> = row_map.range(..c_col).map(|(&k, _)| k).collect();
                for col in earlier_cols {
                    if let Some(val) = row_map.remove(&col) {
                        write_xlsx_cell(&mut writer, &ns_prefix, col, current_row_num, None, &val)?;
                        written += 1;
                    }
                }
                if let Some(new_val) = row_map.remove(&c_col) {
                    // Buffer inner events of `<c>...</c>` to check for `<f>` (formula).
                    let mut captured: Vec<Event<'static>> = vec![ev.into_owned()];
                    let mut depth = 1usize;
                    let mut is_formula = false;
                    let mut inner_buf = Vec::new();
                    while depth > 0 {
                        let inner = reader
                            .read_event_into(&mut inner_buf)
                            .map_err(|e| e.to_string())?;
                        match &inner {
                            Event::Start(tag) => {
                                if depth == 1 && tag.local_name().as_ref() == b"f" {
                                    is_formula = true;
                                }
                                depth += 1;
                            }
                            Event::Empty(tag) => {
                                if depth == 1 && tag.local_name().as_ref() == b"f" {
                                    is_formula = true;
                                }
                            }
                            Event::End(_) => depth -= 1,
                            Event::Eof => break,
                            _ => {}
                        }
                        captured.push(inner.into_owned());
                        inner_buf.clear();
                    }
                    if is_formula && !overwrite_formulas {
                        formula_skipped
                            .push(format!("{sheet_name}!{}{c_row}", column_letters(c_col)));
                        for cev in captured {
                            writer.write_event(cev).map_err(|e| e.to_string())?;
                        }
                    } else {
                        if is_formula {
                            formula_overwritten = true;
                        }
                        write_xlsx_cell(
                            &mut writer,
                            &ns_prefix,
                            c_col,
                            c_row,
                            style.as_deref(),
                            &new_val,
                        )?;
                        written += 1;
                    }
                    buf.clear();
                    continue;
                }
                writer.write_event(ev).map_err(|e| e.to_string())?;
            }
            Event::Empty(ref e)
                if in_sheet_data
                    && current_row_edits.is_some()
                    && e.local_name().as_ref() == b"c" =>
            {
                let (c_col, c_row) = match e
                    .attributes()
                    .flatten()
                    .find(|a| a.key.as_ref() == b"r")
                    .and_then(|a| a.normalized_value(NORMALIZE_XML_VERSION).ok())
                    .and_then(|s| parse_cell_ref(&s))
                {
                    Some((col, row)) => {
                        current_col = col;
                        (col, row)
                    }
                    None => {
                        current_col += 1;
                        (current_col, current_row_num)
                    }
                };
                let style = e
                    .attributes()
                    .flatten()
                    .find(|a| a.key.as_ref() == b"s")
                    .and_then(|a| a.normalized_value(NORMALIZE_XML_VERSION).ok())
                    .map(|s| s.into_owned());
                let row_map = current_row_edits.as_mut().unwrap();
                let earlier_cols: Vec<u32> = row_map.range(..c_col).map(|(&k, _)| k).collect();
                for col in earlier_cols {
                    if let Some(val) = row_map.remove(&col) {
                        write_xlsx_cell(&mut writer, &ns_prefix, col, current_row_num, None, &val)?;
                        written += 1;
                    }
                }
                if let Some(new_val) = row_map.remove(&c_col) {
                    write_xlsx_cell(
                        &mut writer,
                        &ns_prefix,
                        c_col,
                        c_row,
                        style.as_deref(),
                        &new_val,
                    )?;
                    written += 1;
                    buf.clear();
                    continue;
                }
                writer.write_event(ev).map_err(|e| e.to_string())?;
            }
            _ => {
                writer.write_event(ev).map_err(|e| e.to_string())?;
            }
        }
        buf.clear();
    }

    let mut xml = writer.into_inner();
    if !replaced_si.is_empty() {
        xml = materialize_orphaned_shared_formulas(&xml, &all_masters, &replaced_si, budget)?;
    }
    Ok(WorksheetPatch {
        xml,
        written,
        formula_skipped,
        formula_overwritten,
    })
}

/// The number an edited cell's text is stored as, or None to store it as
/// text. `f64::from_str` alone is too eager: it takes `nan` and `inf`
/// (and `1e400` becomes infinity), which Excel reports as a corrupt file,
/// and a zip code like `02134` would lose its leading zero.
fn xlsx_number(value: &str) -> Option<f64> {
    let digits = value.strip_prefix('-').unwrap_or(value);
    let plain = !digits.is_empty()
        && digits.starts_with(|c: char| c.is_ascii_digit())
        && digits
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '.' | 'e' | 'E' | '-' | '+'));
    let leading_zero = digits.len() > 1 && digits.starts_with('0') && !digits.starts_with("0.");
    if !plain || leading_zero {
        return None;
    }
    value.parse::<f64>().ok().filter(|n| n.is_finite())
}

/// Refuse a sheet whose dense extent is over [`MAX_SHEET_CELLS`], as a
/// [`PastSheetCap`] so the open is not rerouted to the text editor.
fn check_sheet_extent(name: &str, rows: u64, cols: u64) -> std::io::Result<()> {
    if rows.saturating_mul(cols) > MAX_SHEET_CELLS {
        return Err(past_sheet_cap(format!(
            "Sheet too large: {name} is {rows}x{cols} cells (max {}M)",
            MAX_SHEET_CELLS / 1_000_000
        )));
    }
    Ok(())
}

/// Expanded xlsx grids stay live together. Account for blank cells and
/// formula followers before calamine or Croft allocates the dense grid.
fn reserve_xlsx_grid(remaining: &mut u64, name: &str, extent: (u64, u64)) -> std::io::Result<()> {
    let (rows, cols) = extent;
    check_sheet_extent(name, rows, cols)?;
    *remaining = remaining
        .checked_sub(rows.saturating_mul(cols))
        .ok_or_else(|| {
            past_sheet_cap(format!(
                "Workbook too large: {name} would exceed the {}M cell limit across worksheets",
                MAX_SHEET_CELLS / 1_000_000
            ))
        })?;
    Ok(())
}

/// Each table's `(name, rows, columns)` as calamine will expand it: the
/// rectangle from the first to the last row and column holding a value,
/// with `number-rows-repeated` / `number-columns-repeated` counted inside
/// it. Repeated EMPTY rows and cells past the last value (LibreOffice pads
/// every sheet with them) expand to nothing, as in calamine. A cell holds a
/// value when calamine reads one from it: any `office:*value` attribute, or
/// a string value type (its text, even none). A value type alone, a comment
/// or a formula is empty. Streams content.xml, keeping only running bounds.
fn ods_extents(path: &Path) -> std::io::Result<Vec<(String, u64, u64)>> {
    use quick_xml::events::{BytesStart, Event};
    let file = std::fs::File::open(path)?;
    let mut zip = zip::ZipArchive::new(file).map_err(std::io::Error::other)?;
    let content = zip
        .by_name("content.xml")
        .map_err(|e| std::io::Error::other(format!("content.xml: {e}")))?;
    let mut reader = quick_xml::Reader::from_reader(std::io::BufReader::new(content));
    let xml_err = |e: quick_xml::Error| std::io::Error::other(format!("content.xml: {e}"));
    // calamine adds nothing for a repeat of 0, so neither does the count.
    let repeat = |e: &BytesStart, key: &[u8]| -> u64 {
        e.try_get_attribute(key)
            .ok()
            .flatten()
            .and_then(|a| std::str::from_utf8(&a.value).ok()?.trim().parse().ok())
            .unwrap_or(1)
    };
    let valued = |e: &BytesStart| {
        e.attributes().flatten().any(|a| match a.key.as_ref() {
            b"office:value"
            | b"office:string-value"
            | b"office:date-value"
            | b"office:time-value"
            | b"office:boolean-value" => true,
            b"office:value-type" => &*a.value == b"string",
            _ => false,
        })
    };
    let mut out = Vec::new();
    let mut buf = Vec::new();
    let mut skip = Vec::new();
    let mut table: Option<String> = None;
    // Rows seen so far (repeats counted), the first valued row's start, the
    // last valued row's end, and the valued columns' span over all rows.
    let (mut row_at, mut first, mut last, mut cols) = (0u64, None::<u64>, 0u64, None::<(u64, u64)>);
    // The open row: its repeat count, next column, and valued columns.
    let (mut row_repeat, mut col, mut span) = (1u64, 0u64, None::<(u64, u64)>);
    loop {
        let ev = reader.read_event_into(&mut buf).map_err(xml_err)?;
        let empty = matches!(ev, Event::Empty(_));
        match ev {
            Event::Start(e) | Event::Empty(e)
                if table.is_none() && e.name().as_ref() == b"table:table" =>
            {
                let name = e
                    .try_get_attribute(b"table:name")
                    .ok()
                    .flatten()
                    .map(|a| String::from_utf8_lossy(&a.value).into_owned())
                    .unwrap_or_default();
                table = Some(name);
                (row_at, first, last, cols) = (0, None, 0, None);
            }
            Event::Start(e) if e.name().as_ref() == b"table:table-row" => {
                (row_repeat, col, span) = (repeat(&e, b"table:number-rows-repeated"), 0, None);
            }
            Event::Empty(e) if e.name().as_ref() == b"table:table-row" => {
                row_at = row_at.saturating_add(repeat(&e, b"table:number-rows-repeated"));
            }
            Event::End(e) if e.name().as_ref() == b"table:table-row" => {
                if let Some((a, b)) = span
                    && row_repeat > 0
                {
                    first.get_or_insert(row_at);
                    last = row_at.saturating_add(row_repeat);
                    cols = Some(cols.map_or((a, b), |(lo, hi)| (lo.min(a), hi.max(b))));
                }
                row_at = row_at.saturating_add(row_repeat);
            }
            Event::Start(e) | Event::Empty(e)
                if matches!(
                    e.name().as_ref(),
                    b"table:table-cell" | b"table:covered-table-cell"
                ) =>
            {
                let n = repeat(&e, b"table:number-columns-repeated");
                if n > 0 && valued(&e) {
                    let end = col.saturating_add(n - 1);
                    span = Some(span.map_or((col, end), |(a, _)| (a, end)));
                }
                col = col.saturating_add(n);
                // The cell's text, comments and anything nested in it are
                // not cells of this table.
                if !empty {
                    let name = e.name().as_ref().to_vec();
                    reader
                        .read_to_end_into(quick_xml::name::QName(&name), &mut skip)
                        .map_err(xml_err)?;
                    skip.clear();
                }
            }
            Event::End(e) if e.name().as_ref() == b"table:table" => {
                let name = table.take().unwrap_or_default();
                match (first, cols) {
                    (Some(first), Some((lo, hi))) => out.push((name, last - first, hi - lo + 1)),
                    _ => out.push((name, 0, 0)),
                }
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    Ok(out)
}

/// Why a workbook did not load: refused for its extent, or calamine's own
/// error.
enum WorkbookError {
    TooLarge(std::io::Error),
    Calamine(calamine::Error),
}

impl From<calamine::Error> for WorkbookError {
    fn from(e: calamine::Error) -> Self {
        WorkbookError::Calamine(e)
    }
}

/// Calamine reports a grouped formula as a normal formula, without its
/// result rectangle. Read just the bounds so cleared or absent followers
/// remain addressable on reopen, even for recovery of pending edits.
fn xlsx_result_bounds(path: &Path) -> std::io::Result<std::collections::HashMap<String, [u32; 4]>> {
    use quick_xml::events::Event;
    use std::io::Error;
    let mut archive = zip::ZipArchive::new(std::fs::File::open(path)?).map_err(Error::other)?;
    let parts = resolve_xlsx_sheet_paths(&mut archive).map_err(Error::other)?;
    let mut bounds = std::collections::HashMap::new();
    for (name, part) in parts {
        let Ok(file) = archive.by_name(&part) else {
            continue;
        };
        let mut reader = quick_xml::Reader::from_reader(std::io::BufReader::new(file));
        let mut buf = Vec::new();
        let mut extent = None;
        let mut data = false;
        loop {
            match reader.read_event_into(&mut buf).map_err(Error::other)? {
                Event::Start(e) if e.local_name().as_ref() == b"sheetData" => data = true,
                Event::End(e) if e.local_name().as_ref() == b"sheetData" => break,
                Event::Start(f) | Event::Empty(f) if data && f.local_name().as_ref() == b"f" => {
                    if let Some([left, top, right, bottom]) =
                        result_range(&f).map_err(Error::other)?
                    {
                        let [r0, c0, r1, c1] =
                            extent.get_or_insert([top - 1, left - 1, bottom - 1, right - 1]);
                        *r0 = (*r0).min(top - 1);
                        *c0 = (*c0).min(left - 1);
                        *r1 = (*r1).max(bottom - 1);
                        *c1 = (*c1).max(right - 1);
                    }
                }
                Event::Eof => break,
                _ => {}
            }
            buf.clear();
        }
        if let Some(rect) = extent {
            bounds.insert(name, rect);
        }
    }
    Ok(bounds)
}

/// The dense extent `(rows, columns)` of a sheet's values, from its cells
/// streamed one at a time, so measuring it allocates nothing per cell.
/// calamine builds the range from the first to the last non-empty cell.
fn streamed_extent<E>(
    results: Option<[u32; 4]>,
    mut next: impl FnMut() -> Result<Option<(u32, u32, bool)>, E>,
) -> Result<(u64, u64), E> {
    let mut bounds = results.map(|[r0, c0, r1, c1]| (r0, r1, c0, c1));
    while let Some((r, c, empty)) = next()? {
        if empty {
            continue;
        }
        bounds = Some(match bounds {
            None => (r, r, c, c),
            Some((r0, r1, c0, c1)) => (r0.min(r), r1.max(r), c0.min(c), c1.max(c)),
        });
    }
    Ok(bounds.map_or((0, 0), |(r0, r1, c0, c1)| {
        ((r1 - r0) as u64 + 1, (c1 - c0) as u64 + 1)
    }))
}

/// Open a workbook with calamine. `open_workbook_auto` resolves the reader
/// from the file EXTENSION, so a content-routed file without one (#174)
/// needs the explicit reader for its sniffed kind.
fn open_calamine(
    path: &Path,
    kind: Kind,
) -> Result<calamine::Sheets<std::io::BufReader<std::fs::File>>, calamine::Error> {
    Ok(match calamine::open_workbook_auto(path) {
        Ok(w) => w,
        Err(_) => match kind {
            Kind::Xlsx => calamine::Sheets::Xlsx(calamine::open_workbook(path)?),
            Kind::Xls => calamine::Sheets::Xls(calamine::open_workbook(path)?),
            Kind::Ods => calamine::Sheets::Ods(calamine::open_workbook(path)?),
            Kind::Xlsb => calamine::Sheets::Xlsb(calamine::open_workbook(path)?),
        },
    })
}

fn read_calamine_workbook(
    path: &Path,
    kind: Kind,
    budget: &mut FormulaBudget,
) -> Result<Vec<Sheet>, WorkbookError> {
    use calamine::{Data, DataRef, Reader};
    use std::collections::HashMap;
    let mut workbook = open_calamine(path, kind)?;
    let result_bounds = if matches!(workbook, calamine::Sheets::Xlsx(_)) {
        xlsx_result_bounds(path).map_err(WorkbookError::TooLarge)?
    } else {
        HashMap::new()
    };
    // The xlsx number formats croft shows (#1004), one per entry of the
    // style palette calamine read with the workbook. Cells refer to them by
    // index. Only sheets with supported formats need the sparse style reader.
    let mut number_formats: Option<Vec<Option<XlsxNumFmt>>> = None;
    let sheet_names = workbook.sheet_names();
    let mut remaining_cells = MAX_SHEET_CELLS;
    let mut out: Vec<Sheet> = Vec::with_capacity(sheet_names.len());
    for name in sheet_names {
        let result_bounds = result_bounds.get(&name).copied();
        // Absolute (row, col) -> palette index of each number cell whose
        // style has a format croft shows, keyed before the grid is shifted.
        let mut formatted: HashMap<(u32, u32), usize> = HashMap::new();
        // xlsx and xlsb build a dense range from sparse cells, so two values
        // at opposite corners ask for the whole grid between them.
        // A sheet whose cells cannot be streamed (a chart sheet, a broken
        // part) is skipped rather than built unmeasured, as one whose range
        // cannot be read is below.
        // Formula cells with no cached result (#1125), `(row, col, formula)`:
        // read in the same pass and counted in the extent, so the grid
        // shows them, and makes room for them, within the cell budget.
        let mut uncached: Vec<(u32, u32, String)> = Vec::new();
        let extent = match &mut workbook {
            calamine::Sheets::Xlsx(x) => {
                let Ok(mut r) = x.worksheet_cells_reader(&name) else {
                    continue;
                };
                let formats = number_formats.get_or_insert_with(|| {
                    r.styles().iter().map(xlsx_style_number_format).collect()
                });
                let any_format = formats.iter().any(Option::is_some);
                let mut shared = std::collections::HashMap::new();
                let measured: Result<_, Option<String>> = streamed_extent(result_bounds, || {
                    let Some(c) = r.next_cell_with_formula_metadata().map_err(|_| None)? else {
                        return Ok(None);
                    };
                    let (row, col) = c.pos;
                    let empty = matches!(c.value, DataRef::Empty);
                    let mut shown = false;
                    if let Some(f) = c.formula {
                        if let calamine::XlsxFormulaMetadata::Shared { formula, .. } = &f {
                            budget.charge(formula.len()).map_err(Some)?;
                        }
                        if let Some(text) = xlsx_formula_text(&mut shared, c.pos, f, empty) {
                            budget
                                .charge(text.len().saturating_add(std::mem::size_of::<(
                                    u32,
                                    u32,
                                    String,
                                )>(
                                )))
                                .map_err(Some)?;
                            uncached.push((row, col, text));
                            shown = true;
                        }
                    }
                    Ok(Some((row, col, empty && !shown)))
                });
                let extent = match measured {
                    Ok(extent) => extent,
                    Err(None) => continue,
                    Err(Some(msg)) => {
                        return Err(WorkbookError::TooLarge(past_sheet_cap(msg)));
                    }
                };
                drop(r);
                // Calamine exposes formula metadata and style IDs through
                // separate readers. Only scan styles for a bounded range.
                reserve_xlsx_grid(&mut remaining_cells, &name, extent)
                    .map_err(WorkbookError::TooLarge)?;
                if any_format && let Ok(mut styles) = x.worksheet_cells_reader(&name) {
                    while let Ok(Some((row, col, style))) = styles.next_style_id() {
                        if formats.get(style).is_some_and(Option::is_some)
                            && (formatted.len() as u64) < MAX_SHEET_CELLS
                        {
                            formatted.insert((row, col), style);
                        }
                    }
                }
                Some(extent)
            }
            calamine::Sheets::Xlsb(x) => {
                let Ok(mut r) = x.worksheet_cells_reader(&name) else {
                    continue;
                };
                let Ok(extent) = streamed_extent(None, || {
                    r.next_cell().map(|c| {
                        c.map(|c| {
                            let (row, col) = c.get_position();
                            (row, col, matches!(c.get_value(), calamine::DataRef::Empty))
                        })
                    })
                }) else {
                    continue;
                };
                Some(extent)
            }
            _ => None,
        };
        if let Some((rows, cols)) = extent {
            check_sheet_extent(&name, rows, cols).map_err(WorkbookError::TooLarge)?;
        }
        let range = match workbook.worksheet_range(&name) {
            Ok(r) => r,
            Err(_) => continue,
        };
        let mut origin = range.start().unwrap_or((0, 0));
        // Only an xlsx grid takes edits, so only it keeps the numbers
        // behind what it shows.
        let keep_raw = kind == Kind::Xlsx;
        let mut raw_values = HashMap::new();
        let mut rows: Vec<Vec<String>> = Vec::with_capacity(range.height());
        for (ri, row) in range.rows().enumerate() {
            let mut shown = Vec::with_capacity(row.len());
            for (ci, d) in row.iter().enumerate() {
                let format = (!formatted.is_empty())
                    .then(|| formatted.get(&(origin.0 + ri as u32, origin.1 + ci as u32)))
                    .flatten()
                    .and_then(|&style| number_formats.as_ref()?.get(style)?.as_ref());
                let (text, raw) = match (d, format) {
                    (Data::Float(f), Some(fmt)) => (format_xlsx_number(*f, fmt), format_float(*f)),
                    (Data::Int(i), Some(fmt)) => {
                        (format_xlsx_number(*i as f64, fmt), i.to_string())
                    }
                    (Data::DateTime(dt), _) => {
                        (format_excel_datetime(dt), format_float(dt.as_f64()))
                    }
                    _ => {
                        shown.push(format_cell(d));
                        continue;
                    }
                };
                // An uncached formula may move the header above the first
                // value row and shift every column. Keep workbook coordinates
                // until the final origin is known.
                if keep_raw && raw != text {
                    raw_values.insert((origin.0 as usize + ri, origin.1 as usize + ci), raw);
                }
                shown.push(text);
            }
            rows.push(shown);
        }
        if !uncached.is_empty() || result_bounds.is_some() {
            (origin, rows) = place_uncached_formulas(origin, rows, uncached, result_bounds);
        }
        let raw_values = raw_values
            .into_iter()
            .filter_map(|((r, c), v)| {
                let row = r.checked_sub(origin.0 as usize + 1)?;
                Some(((row, c - origin.1 as usize), v))
            })
            .collect();
        let (headers, body) = split_header(rows);
        out.push(Sheet {
            name,
            headers: headers.unwrap_or_default(),
            rows: body,
            origin,
            raw_values,
        });
    }
    let _ = Data::Empty; // keeps the import explicit even if unused above
    Ok(out)
}

/// How a grid cell shows a formula whose result is not known (#1125):
/// `=SUM(B3:B4)`, the way a spreadsheet's formula bar writes it. Empty for
/// a formula whose text is not known either.
pub fn formula_display(formula: &str) -> String {
    if formula.is_empty() || formula.starts_with('=') {
        formula.to_string()
    } else {
        format!("={formula}")
    }
}

/// The formula text an xlsx cell shows when the file has no cached result
/// for it (#1125), or `None` for a cell that has one or holds no formula.
/// Each shared formula's anchor is remembered by its index as the cells
/// stream past, so a later cell of the group gets its own expansion; an
/// index is a key, never a size, so a crafted one allocates nothing.
fn xlsx_formula_text(
    shared: &mut std::collections::HashMap<usize, (String, (u32, u32))>,
    pos: (u32, u32),
    formula: calamine::XlsxFormulaMetadata,
    uncached: bool,
) -> Option<String> {
    use calamine::XlsxFormulaMetadata as F;
    let text = match formula {
        F::Normal { formula } => formula,
        F::Shared {
            shared_index,
            range,
            formula,
        } => {
            let start = range.map_or(pos, |r| r.start);
            shared.insert(shared_index, (formula.clone(), start));
            formula
        }
        F::SharedDerived { shared_index } if uncached => {
            let (template, start) = shared.get(&shared_index)?;
            calamine::expand_shared_formula(template, *start, pos).ok()?
        }
        _ => return None,
    };
    (uncached && !text.trim().is_empty()).then_some(text)
}

/// Lay the formula cells that have no cached result into a sheet's grid
/// as `=formula` (#1125). calamine's range spans the values only, so the
/// grid grows to reach a formula outside it, on any side; the formulas
/// were counted in the sheet's measured extent, so the grown grid is
/// within the cell budget. Returns the grid's new origin and rows.
fn place_uncached_formulas(
    origin: (u32, u32),
    rows: Vec<Vec<String>>,
    formulas: Vec<(u32, u32, String)>,
    results: Option<[u32; 4]>,
) -> ((u32, u32), Vec<Vec<String>>) {
    let width = rows.first().map_or(0, Vec::len);
    let values = !rows.is_empty() && width > 0;
    let mut bounds = values.then(|| {
        (
            origin.0,
            origin.1,
            origin.0 + rows.len() as u32 - 1,
            origin.1 + width as u32 - 1,
        )
    });
    let corners = results
        .into_iter()
        .flat_map(|[r0, c0, r1, c1]| [(r0, c0), (r1, c1)]);
    for (r, c) in formulas.iter().map(|&(r, c, _)| (r, c)).chain(corners) {
        bounds = Some(match bounds {
            None => (r, c, r, c),
            Some((r0, c0, r1, c1)) => (r0.min(r), c0.min(c), r1.max(r), c1.max(c)),
        });
    }
    let Some((r0, c0, r1, c1)) = bounds else {
        return (origin, rows);
    };
    let (height, new_width) = ((r1 - r0) as usize + 1, (c1 - c0) as usize + 1);
    let mut grid = if values && (r0, c0) == origin && (height, new_width) == (rows.len(), width) {
        rows
    } else {
        let mut grid = vec![vec![String::new(); new_width]; height];
        if values {
            let (dr, dc) = ((origin.0 - r0) as usize, (origin.1 - c0) as usize);
            for (ri, row) in rows.into_iter().enumerate() {
                for (ci, cell) in row.into_iter().enumerate() {
                    grid[dr + ri][dc + ci] = cell;
                }
            }
        }
        grid
    };
    for (r, c, formula) in formulas {
        let cell = &mut grid[(r - r0) as usize][(c - c0) as usize];
        if cell.is_empty() {
            *cell = formula_display(&formula);
        }
    }
    ((r0, c0), grid)
}

fn format_cell(d: &calamine::Data) -> String {
    match d {
        calamine::Data::Empty => std::string::String::new(),
        calamine::Data::String(s) => s.clone(),
        calamine::Data::Float(f) => format_float(*f),
        calamine::Data::Int(i) => i.to_string(),
        calamine::Data::Bool(b) => b.to_string(),
        calamine::Data::DateTime(dt) => format_excel_datetime(dt),
        calamine::Data::DateTimeIso(s) | calamine::Data::DurationIso(s) => s.clone(),
        // The code the file stores and every spreadsheet shows (`#DIV/0!`,
        // `#N/A`), not the Rust variant name (`#Div0`, `#NA`) (#1144).
        // calamine's `Display` spells error 0x2B `#DATA!`; Excel's code for it
        // is `#GETTING_DATA`.
        calamine::Data::Error(calamine::CellErrorType::GettingData) => {
            String::from("#GETTING_DATA")
        }
        calamine::Data::Error(e) => e.to_string(),
    }
}

/// Format an Excel date, time, datetime, or duration serial cell for display
/// (#1004). Uses `calamine::ExcelDateTime::to_ymd_hms_milli`, which handles
/// both the 1900 (including Excel's 1900-02-29 quirk) and 1904 date systems.
fn format_excel_datetime(dt: &calamine::ExcelDateTime) -> String {
    let val = dt.as_f64();
    if !val.is_finite() {
        return dt.to_string();
    }
    if dt.is_duration() {
        if val.abs() > 1e9 {
            return dt.to_string();
        }
        let neg = val < 0.0;
        let total_secs = (val.abs() * 86_400.0).round() as u64;
        let h = total_secs / 3600;
        let m = (total_secs % 3600) / 60;
        let s = total_secs % 60;
        let sign = if neg && total_secs > 0 { "-" } else { "" };
        return format!("{sign}{h}:{m:02}:{s:02}");
    }
    if val < 0.0 {
        return dt.to_string();
    }
    let (y, mo, d, h, m, s, ms) = dt.to_ymd_hms_milli();
    // Serial values strictly below 1.0 represent time-only cells (`09:30`),
    // except 0.0 in the 1904 epoch which is the literal date 1904-01-01.
    if val < 1.0 && ((y, mo, d) == (1899, 12, 31) || val > 0.0) {
        if s == 0 && ms == 0 {
            format!("{h:02}:{m:02}")
        } else {
            format!("{h:02}:{m:02}:{s:02}")
        }
    } else if h == 0 && m == 0 && s == 0 && ms == 0 {
        format!("{y:04}-{mo:02}-{d:02}")
    } else if s == 0 && ms == 0 {
        format!("{y:04}-{mo:02}-{d:02} {h:02}:{m:02}")
    } else {
        format!("{y:04}-{mo:02}-{d:02} {h:02}:{m:02}:{s:02}")
    }
}

/// Subset of Excel numeric formats (percentages, thousands grouping, currency
/// affixes) parsed from `xl/styles.xml` for xlsx preview display (#1004).
#[derive(Clone, Debug, PartialEq, Eq)]
enum XlsxNumFmt {
    Percent {
        min_decimals: u8,
        max_decimals: u8,
    },
    Number {
        prefix: String,
        suffix: String,
        thousands: bool,
        min_decimals: u8,
        max_decimals: u8,
    },
}

/// The longest number format code Excel accepts.
const MAX_NUM_FMT_CODE_CHARS: usize = 255;

/// Parse the positive (first) section of an Excel `formatCode` into an
/// [`XlsxNumFmt`] when it describes a percentage, thousands-grouped, or
/// currency/affixed number (#1004). Date/time, scientific, fraction, and
/// trailing-comma-scaled formats return `None` so callers keep their default
/// formatting, as does a code longer than Excel takes, so a workbook cannot
/// pad every cell it formats with a huge literal.
fn parse_xlsx_num_fmt(code: &str) -> Option<XlsxNumFmt> {
    if code.chars().count() > MAX_NUM_FMT_CODE_CHARS {
        return None;
    }
    let mut prefix = String::new();
    let mut suffix = String::new();
    let mut seen_digit = false;
    let mut seen_dot = false;
    let mut thousands = false;
    let mut trailing_comma = false;
    let mut is_percent = false;
    let mut min_decimals: u8 = 0;
    let mut max_decimals: u8 = 0;
    let mut chars = code.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            ';' => break,
            '"' => {
                let mut lit = String::new();
                for q in chars.by_ref() {
                    if q == '"' {
                        break;
                    }
                    lit.push(q);
                }
                if seen_digit {
                    suffix.push_str(&lit);
                } else {
                    prefix.push_str(&lit);
                }
            }
            '\\' => {
                if let Some(esc) = chars.next() {
                    if seen_digit {
                        suffix.push(esc);
                    } else {
                        prefix.push(esc);
                    }
                }
            }
            '_' | '*' => {
                let _ = chars.next();
            }
            '[' => {
                let mut content = String::new();
                for b in chars.by_ref() {
                    if b == ']' {
                        break;
                    }
                    content.push(b);
                }
                // Currency bracket token: `[$€-407]` or `[$$-409]`.
                if let Some(rest) = content.strip_prefix('$') {
                    let sym = rest.split('-').next().unwrap_or("");
                    if !sym.is_empty() {
                        if seen_digit {
                            suffix.push_str(sym);
                        } else {
                            prefix.push_str(sym);
                        }
                    }
                }
            }
            '0' => {
                seen_digit = true;
                trailing_comma = false;
                if seen_dot {
                    min_decimals = min_decimals.saturating_add(1).min(6);
                    max_decimals = max_decimals.saturating_add(1).min(6);
                }
            }
            '#' | '?' => {
                seen_digit = true;
                trailing_comma = false;
                if seen_dot {
                    max_decimals = max_decimals.saturating_add(1).min(6);
                }
            }
            '.' => {
                if seen_dot {
                    return None;
                }
                seen_dot = true;
                trailing_comma = false;
            }
            // Between digit placeholders a comma groups thousands. After
            // the last one, in the integer or the decimal part (`0,`,
            // `0.0,, "M"`), each comma divides the number by 1,000.
            ',' => {
                if seen_digit {
                    thousands |= !seen_dot;
                    trailing_comma = true;
                }
            }
            '%' => {
                is_percent = true;
            }
            'e' | 'E' | '/' | 'y' | 'Y' | 'm' | 'M' | 'd' | 'D' | 'h' | 'H' | 's' | 'S' | '@' => {
                return None;
            }
            '$' | '€' | '£' | '¥' | ' ' => {
                if seen_digit {
                    suffix.push(c);
                } else if c != ' ' || !prefix.is_empty() {
                    prefix.push(c);
                }
            }
            _ => {}
        }
    }
    if !seen_digit || trailing_comma {
        return None;
    }
    if is_percent {
        return Some(XlsxNumFmt::Percent {
            min_decimals,
            max_decimals,
        });
    }
    let suffix_trimmed = suffix.trim_end().to_string();
    let prefix_trimmed = prefix.trim_start().to_string();
    if thousands || !prefix_trimmed.is_empty() || !suffix_trimmed.is_empty() {
        Some(XlsxNumFmt::Number {
            prefix: prefix_trimmed,
            suffix: suffix_trimmed,
            thousands,
            min_decimals,
            max_decimals,
        })
    } else {
        None
    }
}

fn format_xlsx_number(val: f64, fmt: &XlsxNumFmt) -> String {
    if !val.is_finite() {
        return format_float(val);
    }
    let (scaled, prefix, suffix, thousands, min_dec, max_dec) = match fmt {
        XlsxNumFmt::Percent {
            min_decimals,
            max_decimals,
        } => (val * 100.0, "", "%", false, *min_decimals, *max_decimals),
        XlsxNumFmt::Number {
            prefix,
            suffix,
            thousands,
            min_decimals,
            max_decimals,
        } => (
            val,
            prefix.as_str(),
            suffix.as_str(),
            *thousands,
            *min_decimals,
            *max_decimals,
        ),
    };
    if !scaled.is_finite() || scaled.abs() >= 1e15 {
        return format_float(val);
    }
    let raw = format!("{:.prec$}", scaled.abs(), prec = max_dec as usize);
    let (int_part, frac_part) = match raw.split_once('.') {
        Some((i, f)) => {
            let mut f = f;
            while f.len() > min_dec as usize && f.ends_with('0') {
                f = &f[..f.len() - 1];
            }
            (i, f)
        }
        None => (raw.as_str(), ""),
    };
    let is_zero = int_part.bytes().all(|b| b == b'0') && frac_part.bytes().all(|b| b == b'0');
    let sign = if scaled < 0.0 && !is_zero { "-" } else { "" };
    let grouped = if thousands && int_part.len() > 3 {
        let mut out = String::with_capacity(int_part.len() + int_part.len() / 3);
        let lead = int_part.len() % 3;
        if lead > 0 {
            out.push_str(&int_part[..lead]);
        }
        for (idx, chunk) in int_part.as_bytes()[lead..].chunks(3).enumerate() {
            if lead > 0 || idx > 0 {
                out.push(',');
            }
            out.push_str(std::str::from_utf8(chunk).unwrap_or(""));
        }
        out
    } else {
        int_part.to_string()
    };
    if frac_part.is_empty() {
        format!("{sign}{prefix}{grouped}{suffix}")
    } else {
        format!("{sign}{prefix}{grouped}.{frac_part}{suffix}")
    }
}

/// The number format of one entry of an xlsx style palette (#1004), when it
/// is one croft shows (see [`parse_xlsx_num_fmt`]). calamine fills a
/// built-in format's code in from its id.
fn xlsx_style_number_format(style: &calamine::Style) -> Option<XlsxNumFmt> {
    parse_xlsx_num_fmt(&style.number_format.as_ref()?.format_code)
}

#[cfg(test)]
mod tests;

use std::path::Path;

mod history;
mod table_edits;
pub use history::StructureEdit;

/// An xlsx grid's edited cell as hot exit keeps it (#1593):
/// `(sheet name, row, col, value)`. The worksheet goes by its name, which
/// a workbook keeps unique, so a reorder since the backup does not put the
/// value on another worksheet.
pub use crate::session_state::{SavedFormula, SheetCellEdit, SheetFormulaEdit};

pub const CSV_BYTES_CAP: u64 = 25 * 1024 * 1024;

const CONTENT_XML_VERSION: quick_xml::XmlVersion = quick_xml::XmlVersion::Explicit1_1;
const NORMALIZE_XML_VERSION: quick_xml::XmlVersion = quick_xml::XmlVersion::Explicit1_0;

/// A sheet refused at a deliberate size cap (the file's bytes, or the cells
/// its grid would hold), not one that failed to parse: the open reports it
/// instead of falling through to the text editor, which would get around the
/// cap. It travels inside the `io::Error`, so callers tell the two apart by
/// type ([`is_size_refusal`]).
#[derive(Debug)]
pub struct PastSheetCap(String);

impl std::fmt::Display for PastSheetCap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PastSheetCap {}

/// A [`PastSheetCap`] refusal saying `message`.
fn past_sheet_cap(message: String) -> std::io::Error {
    std::io::Error::other(PastSheetCap(message))
}

/// Whether a sheet open was refused for its size rather than failing to
/// parse: one of this module's caps ([`PastSheetCap`]). An error from the
/// workbook readers that only says "too large", such as the zip reader's
/// "Archive header is too large" for a damaged archive, is a parse failure,
/// and the file falls through to the hex viewer like any other unreadable
/// workbook (#2709).
pub fn is_size_refusal(e: &std::io::Error) -> bool {
    e.get_ref().is_some_and(|inner| inner.is::<PastSheetCap>())
}
const XLSX_BYTES_CAP: u64 = 50 * 1024 * 1024;
/// The most cells one sheet's grid is built from, counting the dense
/// rectangle between its outermost values. The compressed-size cap above
/// doesn't bound this: repeat attributes, or two values at opposite
/// corners, expand a few hundred bytes to gigabytes (#1156).
const MAX_SHEET_CELLS: u64 = 10_000_000;
const MAX_COL_DISPLAY_W: u16 = 40;
const MIN_COL_DISPLAY_W: u16 = 3;

/// Source format the spreadsheet view was loaded from. Drives the small
/// header-line label and the parser dispatch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SheetKind {
    Csv,
    Tsv,
    Xlsx,
    Xls,
    Ods,
    Xlsb,
    /// Read-only SQLite browser (#182): tables page as worksheets.
    Sqlite,
    /// Tables from an extension's program (#3095), paged like SQLite's. It saves
    /// their cells too, if it can.
    Program,
}

impl SheetKind {
    pub fn label(self) -> &'static str {
        match self {
            SheetKind::Csv => "CSV",
            SheetKind::Tsv => "TSV",
            SheetKind::Xlsx => "XLSX",
            SheetKind::Xls => "XLS",
            SheetKind::Ods => "ODS",
            SheetKind::Xlsb => "XLSB",
            SheetKind::Sqlite => "SQLITE",
            SheetKind::Program => "TABLE",
        }
    }

    /// Whether the grid holds one page of a longer table, with the rest
    /// fetched as the reader gets there.
    pub fn paged(self) -> bool {
        matches!(self, SheetKind::Sqlite | SheetKind::Program)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SheetView {
    pub kind: SheetKind,
    /// Delimiter byte used when reading and saving CSV/TSV (`b','`, `b';'`,
    /// `b'\t'`, `b'|'`, #1003). `b','` for non-delimited formats.
    pub delim: u8,
    /// Optional Excel `sep=<ch>` header line preserved verbatim across saves
    /// (#1003).
    pub sep_header: Option<String>,
    /// Whether the CSV/TSV file started with a UTF-8 BOM (`\xef\xbb\xbf`),
    /// stripped for parsing so cell (0, 0) stays clean and re-emitted on save
    /// (#1003).
    pub has_utf8_bom: bool,
    /// Raw file size on disk, for the header line.
    pub source_byte_size: u64,
    /// One entry per worksheet (single entry for CSV/TSV).
    pub sheets: Vec<SheetData>,
    pub current_sheet: usize,
    /// Unsaved cell/row/column changes (#177). Mirrored into the
    /// editor's dirty flag so tab dots, close guards, and the FS-sync
    /// conflict contract all behave exactly like text tabs.
    pub dirty: bool,
    /// The in-grid cell editor when a cell is being typed into.
    pub editing: Option<CellEdit>,
    /// Cells the user edited since the last save (#178): (sheet, body
    /// row, col). The xlsx save path applies EXACTLY these through umya,
    /// so untouched cells (formulas included) are never rewritten from
    /// calamine's formatted strings. CSV saves ignore it (whole-file
    /// serialisation).
    pub cell_edits: Vec<(usize, usize, usize)>,
    /// One-shot confirmations belong to the workbook and its current edit set.
    pub confirm_formulas: bool,
    pub confirm_manual: bool,
    /// Each warning applies only to the workbook bytes that prompted it.
    pub warning_revision: Option<[u8; 32]>,
    pub conflict_revision: Option<[u8; 32]>,
    /// Frame-truth layout for mouse hit-testing, written by the render.
    pub grid: SheetGridLayout,
    /// Paging state (#182/#201) of a [`SheetKind::paged`] view: per-sheet
    /// (table name, page). Empty for every other kind.
    pub sqlite_pages: Vec<(String, usize)>,
    /// The extension program a [`SheetKind::Program`] view is read by.
    pub program: Option<TableProgram>,
    history: history::History,
}

impl SheetView {
    /// Commit the cell being typed into at the current sheet's caret: the
    /// value goes in the cell, an xlsx cell joins `cell_edits` and the view turns
    /// dirty. Every commit (Enter, Tab, a click elsewhere, a save) goes
    /// through here, so none can skip the record the xlsx save writes from
    /// (#1140, #1141). Returns the committed cell, or None with no edit open.
    pub fn commit_edit(&mut self) -> Option<(usize, usize)> {
        let edit = self.editing.take()?;
        if self.kind == SheetKind::Program {
            // What a program shows may not be all the file holds, so a cell left as
            // it was is not written.
            let data = self.sheets.get(self.current_sheet)?;
            let cell = (data.cur_row, data.cur_col);
            if data.cell_value(cell.0, cell.1) == edit.value {
                return Some(cell);
            }
        }
        self.edit_cell(edit.value)
    }

    /// Whether the grid takes edits: CSV, TSV and xlsx, and a table whose
    /// program saves it.
    pub fn editable(&self) -> bool {
        match (self.kind, &self.program) {
            (SheetKind::Csv | SheetKind::Tsv | SheetKind::Xlsx, _) => true,
            (SheetKind::Program, Some(program)) => {
                program.editable.get(self.current_sheet) == Some(&true)
            }
            _ => false,
        }
    }
}

/// What a view keeps about the extension program that reads it (#3095).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableProgram {
    /// The viewer that opened the file, `<extension id>/<viewer id>`.
    pub key: String,
    /// What was allowed to run when it did: a program that replaced it does not
    /// answer for this view.
    pub approval: String,
    /// How many rows a full page holds.
    pub page_rows: usize,
    /// What the reader sees for each table, by its place in the view.
    pub labels: Vec<String>,
    /// The file changed on disk, and nobody has asked for its tables since.
    pub stale: bool,
    /// The file changed on disk since these tables were read, whether or not
    /// they were asked for again.
    pub behind: bool,
    /// The number of the request this view is waiting for.
    pub waiting: Option<u64>,
    /// Which tables the program saves edited cells of, by their place in the view.
    pub editable: Vec<bool>,
    /// The unsaved cells that are on no page shown.
    pub kept: Vec<crate::ext_proto::EditedCell>,
    /// What the program wanted confirmed before it saves.
    pub confirm: Option<ConfirmSave>,
}

/// The cells a program was to save when it had something to confirm, and the
/// file's stamp then: a yes is about nothing else.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfirmSave {
    pub cells: Vec<crate::ext_proto::EditedCell>,
    pub stamp: Option<(std::time::SystemTime, u64)>,
}

/// In-grid cell input state (#177): plain value + char cursor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CellEdit {
    pub value: String,
    pub cursor: usize,
}

/// Geometry of the last painted grid frame (mouse hit-testing).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SheetGridLayout {
    pub data_top: u16,
    pub data_rows: u16,
    pub body_x: u16,
    pub body_w: u16,
}

/// Cell value written back to an `.xlsx` worksheet during save.
enum XlsxCellValue {
    Literal(String),
    Formula(SavedFormula),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SheetData {
    pub name: String,
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
    /// Pre-computed display widths in cells (clamped to
    /// `[MIN_COL_DISPLAY_W..=MAX_COL_DISPLAY_W]`). Stored so render can lay
    /// out columns without re-walking every row each frame.
    pub col_widths: Vec<u16>,
    pub scroll_row: usize,
    pub scroll_col: usize,
    /// Selected cell (#177): body-row and column indices. Arrow keys
    /// move it; the viewport follows.
    pub cur_row: usize,
    pub cur_col: usize,
    /// Absolute 0-based (row, col) of the used range's first cell in the
    /// SOURCE sheet (#178): calamine's grid starts at the used range, not
    /// A1, so writing an edit back needs this offset. (0, 0) for CSV.
    pub origin: (u32, u32),
    /// Origin of the legacy value-only grid, before uncached formulas
    /// expanded the range. Older recovery records use that coordinate space.
    pub value_origin: Option<(u32, u32)>,
    /// Rows of the source above this batch (#1222): a SQLite page holds
    /// rows `row_base + 1 ..` of its table, and is numbered so. 0 elsewhere.
    pub row_base: usize,
    /// Bumped by every edit of the data (#1593), so hot exit, which backs
    /// up only what changed since its last write, sees a grid change
    /// without comparing the cells.
    pub revision: u64,
    /// `(row, col)` of the cells holding SQL NULL (#1002), drawn as a
    /// dimmed `NULL` rather than as the empty string they store. Only a
    /// SQLite page has any, and its rows never move: sorting and row edits
    /// are CSV/TSV only.
    pub null_cells: std::collections::HashSet<(usize, usize)>,
    /// `(row, col)` of the xlsx body cells shown in a display form (a date,
    /// `21%`, `$1,234.50`; #1004), with the number the file stores for each,
    /// written as an unformatted cell shows it (`0.21`, the date's serial).
    /// Editing starts from it and the save writes it, so committing a cell
    /// as it was keeps the number and its format. Empty elsewhere.
    pub raw_values: std::collections::HashMap<(usize, usize), String>,
    /// `(row, col)` of xlsx body cells whose restored formula should be
    /// written back as `<f>` on save (after undoing a confirmed formula
    /// overwrite). Empty elsewhere.
    pub formulas: std::collections::HashMap<(usize, usize), SavedFormula>,
}

impl SheetData {
    pub fn col_count(&self) -> usize {
        self.col_widths.len()
    }
    pub fn row_count(&self) -> usize {
        self.rows.len()
    }
}

/// Assemble a SheetData from parts (the SQLite browser's tables).
pub fn sheet_data_from_parts(
    name: String,
    headers: Vec<String>,
    rows: Vec<Vec<String>>,
) -> SheetData {
    let col_widths = compute_col_widths((!headers.is_empty()).then_some(&headers), &rows);
    SheetData {
        name,
        headers,
        rows,
        col_widths,
        scroll_row: 0,
        scroll_col: 0,
        cur_row: 0,
        cur_col: 0,
        origin: (0, 0),
        value_origin: None,
        row_base: 0,
        revision: 0,
        null_cells: Default::default(),
        raw_values: Default::default(),
        formulas: Default::default(),
    }
}

/// Assemble a view over pre-built sheets (the SQLite browser).
pub fn view_from_sheets(
    kind: SheetKind,
    source_byte_size: u64,
    sheets: Vec<SheetData>,
) -> SheetView {
    SheetView {
        kind,
        delim: if kind == SheetKind::Tsv { b'\t' } else { b',' },
        sep_header: None,
        has_utf8_bom: false,
        source_byte_size,
        sheets,
        current_sheet: 0,
        dirty: false,
        editing: None,
        cell_edits: Vec::new(),
        confirm_formulas: false,
        confirm_manual: false,
        warning_revision: None,
        conflict_revision: None,
        grid: SheetGridLayout::default(),
        sqlite_pages: Vec::new(),
        program: None,
        history: history::History::default(),
    }
}

pub fn extension_is_sheet(ext: &str) -> bool {
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "csv" | "tsv" | "xlsx" | "xls" | "ods" | "xlsb"
    )
}

pub fn sheet_kind_from_ext(ext: &str) -> Option<SheetKind> {
    Some(match ext.to_ascii_lowercase().as_str() {
        "csv" => SheetKind::Csv,
        "tsv" => SheetKind::Tsv,
        "xlsx" => SheetKind::Xlsx,
        "xls" => SheetKind::Xls,
        "ods" => SheetKind::Ods,
        "xlsb" => SheetKind::Xlsb,
        _ => return None,
    })
}

pub fn open_sheet(path: &Path) -> std::io::Result<SheetView> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let kind = sheet_kind_from_ext(ext)
        .ok_or_else(|| std::io::Error::other("unsupported sheet extension"))?;
    open_sheet_with_kind(path, kind)
}

/// Open with an explicit kind, bypassing the extension: the content
/// router (#174) lands extensionless / misnamed workbooks here.
pub fn open_sheet_with_kind(path: &Path, kind: SheetKind) -> std::io::Result<SheetView> {
    let meta = std::fs::metadata(path)?;
    match kind {
        SheetKind::Csv | SheetKind::Tsv => {
            if meta.len() > CSV_BYTES_CAP {
                return Err(past_sheet_cap(format!(
                    "CSV/TSV too large ({} bytes)",
                    meta.len()
                )));
            }
            let bytes = std::fs::read(path)?;
            let (has_utf8_bom, delim, sep_header, parse_bytes) =
                detect_delimited_format(&bytes, kind);
            let sheet = parse_grid_records(parse_bytes, delim, "Sheet1", kind == SheetKind::Csv)
                .map_err(|e| std::io::Error::other(format!("CSV parse: {e}")))?;
            Ok(SheetView {
                kind,
                delim,
                sep_header,
                has_utf8_bom,
                source_byte_size: meta.len(),
                sheets: vec![sheet],
                current_sheet: 0,
                dirty: false,
                editing: None,
                cell_edits: Vec::new(),
                confirm_formulas: false,
                confirm_manual: false,
                warning_revision: None,
                conflict_revision: None,
                grid: SheetGridLayout::default(),
                sqlite_pages: Vec::new(),
                program: None,
                history: history::History::default(),
            })
        }
        SheetKind::Sqlite | SheetKind::Program => Err(std::io::Error::other(
            "a database's tables open through their own reader, not the sheet parser",
        )),
        SheetKind::Xlsx | SheetKind::Xls | SheetKind::Ods | SheetKind::Xlsb => {
            if meta.len() > XLSX_BYTES_CAP {
                return Err(past_sheet_cap(format!(
                    "Spreadsheet too large ({} bytes)",
                    meta.len()
                )));
            }
            // calamine expands an ODS's repeats while opening the workbook,
            // before any sheet is asked for, so its extent is measured from
            // the XML first.
            if kind == SheetKind::Ods {
                for (name, rows, cols) in ods_extents(path)? {
                    check_sheet_extent(&name, rows, cols)?;
                }
            }
            let sheets = read_calamine_workbook(path, kind, &mut FormulaBudget::new()).map_err(
                |e| match e {
                    WorkbookError::TooLarge(e) => e,
                    WorkbookError::Calamine(e) => {
                        std::io::Error::other(format!("workbook open: {e}"))
                    }
                },
            )?;
            if sheets.is_empty() {
                return Err(std::io::Error::other("workbook has no sheets"));
            }
            Ok(SheetView {
                kind,
                delim: b',',
                sep_header: None,
                has_utf8_bom: false,
                source_byte_size: meta.len(),
                sheets,
                current_sheet: 0,
                dirty: false,
                editing: None,
                cell_edits: Vec::new(),
                confirm_formulas: false,
                confirm_manual: false,
                warning_revision: None,
                conflict_revision: None,
                grid: SheetGridLayout::default(),
                sqlite_pages: Vec::new(),
                program: None,
                history: history::History::default(),
            })
        }
    }
}

/// Parse an Excel `sep=<ch>` (or `"sep=<ch>"`) first-line directive (#1003).
/// Returns `(delimiter, raw_first_line_without_eol, remaining_bytes)` when the
/// first line is a valid directive naming a single ASCII delimiter byte.
pub(crate) fn parse_sep_directive(bytes: &[u8]) -> Option<(u8, String, &[u8])> {
    let line_end = bytes
        .iter()
        .position(|&b| b == b'\n' || b == b'\r')
        .unwrap_or(bytes.len());
    let raw_line = std::str::from_utf8(&bytes[..line_end]).ok()?;
    let trimmed = raw_line.trim_matches(' ');
    let unquoted = trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(trimmed);
    if !unquoted.as_bytes().get(..4)?.eq_ignore_ascii_case(b"sep=") {
        return None;
    }
    let spec = &unquoted[4..];
    let delim = match spec {
        "," => b',',
        ";" => b';',
        "\t" | "\\t" => b'\t',
        "|" => b'|',
        ":" => b':',
        _ => return None,
    };
    let rest_start = if bytes.get(line_end..line_end + 2) == Some(b"\r\n") {
        line_end + 2
    } else if matches!(bytes.get(line_end), Some(b'\n' | b'\r')) {
        line_end + 1
    } else {
        line_end
    };
    Some((delim, raw_line.to_string(), &bytes[rest_start..]))
}

/// Detect UTF-8 BOM, delimiter, optional Excel `sep=` directive, and the body
/// slice to parse for a delimited grid (#1003).
pub fn detect_delimited_format(bytes: &[u8], kind: SheetKind) -> (bool, u8, Option<String>, &[u8]) {
    let (has_utf8_bom, body) = match bytes.strip_prefix(b"\xef\xbb\xbf") {
        Some(rest) => (true, rest),
        None => (false, bytes),
    };
    let (delim, sep_header, parse_bytes) = if matches!(kind, SheetKind::Tsv) {
        (b'\t', None, body)
    } else if let Some((d, hdr, rest)) = parse_sep_directive(body) {
        (d, Some(hdr), rest)
    } else {
        (sniff_delimiter(body), None, body)
    };
    (has_utf8_bom, delim, sep_header, parse_bytes)
}

/// Sniff the most consistent column delimiter for a CSV file (#1003): picks
/// among `,`, `;`, `\t`, and `|` by scanning up to the first 20 logical records
/// per candidate (opening quoted fields only at field boundaries so literal
/// quotes inside unquoted fields never suppress record breaks). Defaults to `,`
/// when no candidate appears or on a tie (preserving comma priority).
pub fn sniff_delimiter(bytes: &[u8]) -> u8 {
    const CANDIDATES: &[(u8, u8)] = &[(b',', 3), (b';', 2), (b'\t', 1), (b'|', 0)];
    const MAX_SAMPLE_BYTES: usize = 64 * 1024;
    const MAX_SAMPLE_ROWS: usize = 20;

    let sample = &bytes[..bytes.len().min(MAX_SAMPLE_BYTES)];
    type DelimScore = (bool, bool, usize, usize, u8);
    let mut best: Option<(DelimScore, u8)> = None;

    for &(cand, tie_prio) in CANDIDATES {
        let mut rows: Vec<usize> = Vec::new();
        let mut delim_count = 0usize;
        let mut has_content = false;
        let mut in_quotes = false;
        let mut at_field_start = true;
        let mut i = 0usize;
        while i < sample.len() && rows.len() < MAX_SAMPLE_ROWS {
            let b = sample[i];
            if in_quotes {
                if b == b'"' {
                    if sample.get(i + 1) == Some(&b'"') {
                        i += 2;
                        continue;
                    }
                    in_quotes = false;
                }
                has_content = true;
                i += 1;
                continue;
            }
            if b == b'"' && at_field_start {
                in_quotes = true;
                at_field_start = false;
                has_content = true;
            } else if b == cand {
                delim_count += 1;
                at_field_start = true;
                has_content = true;
            } else if b == b'\r' || b == b'\n' {
                if b == b'\r' && sample.get(i + 1) == Some(&b'\n') {
                    i += 1;
                }
                if has_content {
                    rows.push(delim_count);
                    delim_count = 0;
                    has_content = false;
                }
                at_field_start = true;
            } else {
                at_field_start = false;
                has_content = true;
            }
            i += 1;
        }
        // Do not score a row cut short at the sampling boundary.
        if has_content
            && rows.len() < MAX_SAMPLE_ROWS
            && !in_quotes
            && (sample.len() == bytes.len() || rows.is_empty())
        {
            rows.push(delim_count);
        }
        if rows.is_empty() {
            continue;
        }

        let total_rows = rows.len();
        let mut freq: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
        let mut non_zero_rows = 0usize;
        let mut min_c = usize::MAX;
        let mut max_c = 0usize;
        for c in rows {
            min_c = min_c.min(c);
            max_c = max_c.max(c);
            if c > 0 {
                non_zero_rows += 1;
                *freq.entry(c).or_insert(0) += 1;
            }
        }
        if non_zero_rows == 0 {
            continue;
        }
        let consistent = total_rows >= 2 && min_c > 0 && min_c == max_c;
        let all_nonzero = non_zero_rows == total_rows;
        let (modal_count, modal_freq) = freq
            .into_iter()
            .max_by_key(|&(count, f)| (f, count))
            .unwrap_or((0, 0));
        let score = (consistent, all_nonzero, modal_freq, modal_count, tie_prio);
        if best.is_none_or(|(best_score, _)| score > best_score) {
            best = Some((score, cand));
        }
    }
    best.map_or(b',', |(_, cand)| cand)
}

#[cfg(test)]
pub fn parse_delimited(bytes: &[u8], delim: u8, sheet_name: &str) -> Result<SheetData, csv::Error> {
    parse_grid_records(bytes, delim, sheet_name, delim != b'\t')
}

/// Read the quoting convention of the file type. A tab-delimited CSV still
/// supports quoted newlines, unlike a plain .tsv export.
pub fn parse_grid_records(
    bytes: &[u8],
    delim: u8,
    sheet_name: &str,
    quoting: bool,
) -> Result<SheetData, csv::Error> {
    // TSV has no quoting (#1136): `psql`, `mysql -B` and `cut` write a `"`
    // as a plain character, and reading one as a quote swallowed every row
    // after a cell that started with it.
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .delimiter(delim)
        .quoting(quoting)
        .from_reader(bytes);
    let mut rows: Vec<Vec<String>> = Vec::new();
    // The reader skips blank lines, so a single-column file lost every
    // empty value on the first save. They come back as empty rows. A
    // record's position is where the reader started looking for it, before
    // the blank lines it skipped, so those are the line breaks it opens with.
    for record in reader.records() {
        let r = record?;
        let start = r.position().map_or(0, |p| p.byte() as usize);
        let mut rest = bytes.get(start..).unwrap_or_default();
        // After a CRLF record the reader stops past the `\r`, so the `\n`
        // it starts on still belongs to that record's terminator.
        if start > 0 && bytes[start - 1] == b'\r' {
            rest = rest.strip_prefix(b"\n").unwrap_or(rest);
        }
        let mut blanks = 0usize;
        while let Some(tail) = rest
            .strip_prefix(b"\r\n")
            .or_else(|| rest.strip_prefix(b"\n"))
        {
            rest = tail;
            blanks += 1;
        }
        // Not before the first record, which becomes the header row.
        if !rows.is_empty() {
            rows.extend(std::iter::repeat_n(Vec::new(), blanks));
        }
        rows.push(r.iter().map(|s| s.to_string()).collect());
    }
    let (headers, body) = split_header(rows);
    let col_widths = compute_col_widths(headers.as_ref(), &body);
    Ok(SheetData {
        name: sheet_name.to_string(),
        headers: headers.unwrap_or_default(),
        rows: body,
        col_widths,
        scroll_row: 0,
        scroll_col: 0,
        cur_row: 0,
        cur_col: 0,
        origin: (0, 0),
        value_origin: None,
        row_base: 0,
        revision: 0,
        null_cells: Default::default(),
        raw_values: Default::default(),
        formulas: Default::default(),
    })
}

impl SheetData {
    /// Sort the body rows by column `col` (#578, a sortable results
    /// table): ascending, or descending when they already are ascending,
    /// so sorting the same column again reverses it. Cells that read as
    /// numbers compare as numbers and come before the rest, which compare
    /// as text without case. The sort is stable, and the cursor stays on
    /// the row it was on. Returns whether the order is now ascending.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn sort_by_column(&mut self, col: usize) -> bool {
        self.sort_with_order(col).0
    }

    fn sort_with_order(&mut self, col: usize) -> (bool, Vec<usize>) {
        self.revision += 1;
        // Numbers sort before text. Comparing a mixed pair as text instead
        // made the order cyclic (2 < 10 < "1a" < 2), and the standard sort
        // panics on a comparator that is not a total order (#1134). Each
        // cell is parsed and lowercased once, not on every comparison.
        enum Key {
            Num(f64),
            Text(String),
        }
        fn cmp(a: &Key, b: &Key) -> std::cmp::Ordering {
            use std::cmp::Ordering::{Greater, Less};
            match (a, b) {
                (Key::Num(x), Key::Num(y)) => x.total_cmp(y),
                (Key::Num(_), Key::Text(_)) => Less,
                (Key::Text(_), Key::Num(_)) => Greater,
                (Key::Text(a), Key::Text(b)) => a.cmp(b),
            }
        }
        let keys: Vec<Key> = self
            .rows
            .iter()
            .map(|r| {
                let cell = r.get(col).map_or("", String::as_str);
                match cell.trim().parse::<f64>() {
                    Ok(x) => Key::Num(x),
                    Err(_) => Key::Text(cell.to_lowercase()),
                }
            })
            .collect();
        let ascending = !keys.windows(2).all(|w| cmp(&w[0], &w[1]).is_le());
        let mut order: Vec<usize> = (0..self.rows.len()).collect();
        order.sort_by(|&i, &j| {
            let o = cmp(&keys[i], &keys[j]);
            if ascending { o } else { o.reverse() }
        });
        let cursor = order.iter().position(|&i| i == self.cur_row);
        let mut old: Vec<Option<Vec<String>>> = std::mem::take(&mut self.rows)
            .into_iter()
            .map(Some)
            .collect();
        self.rows = order.iter().filter_map(|&i| old[i].take()).collect();
        if let Some(c) = cursor {
            self.cur_row = c;
        }
        (ascending, order)
    }

    /// Overwrite one body cell (#177), growing a short row (the csv
    /// reader is `flexible`, so ragged rows are real) and refreshing the
    /// column widths so the grid re-lays-out immediately.
    pub fn set_cell(&mut self, row: usize, col: usize, value: String) {
        self.revision += 1;
        let had_formula = self.formulas.remove(&(row, col)).is_some();
        // A formatted cell set to the number it already holds keeps showing
        // its format (#1004); any other value replaces both.
        if !had_formula && self.raw_values.get(&(row, col)) == Some(&value) {
            return;
        }
        self.raw_values.remove(&(row, col));
        self.null_cells.remove(&(row, col));
        let Some(r) = self.rows.get_mut(row) else {
            return;
        };
        if r.len() <= col {
            r.resize(col + 1, String::new());
        }
        r[col] = value;
        self.recompute_widths();
    }

    /// Overwrite many cells at once (#1125), each `(row, col, value)` with
    /// `None` as the row for the header row: one revision bump and one
    /// pass over the sheet for the column widths, where `set_cell` per
    /// cell would re-measure the whole sheet for each. A row or column
    /// outside the grid is left alone.
    pub fn set_cells(&mut self, cells: Vec<(Option<usize>, usize, String)>) {
        if cells.is_empty() {
            return;
        }
        self.revision += 1;
        for (row, col, value) in cells {
            let target = match row {
                None => Some(&mut self.headers),
                Some(r) => self.rows.get_mut(r),
            };
            if let Some(cell) = target.and_then(|r| r.get_mut(col)) {
                if let Some(r) = row {
                    self.raw_values.remove(&(r, col));
                    self.null_cells.remove(&(r, col));
                }
                *cell = value;
            }
        }
        self.recompute_widths();
    }

    pub fn cell(&self, row: usize, col: usize) -> &str {
        self.rows
            .get(row)
            .and_then(|r| r.get(col))
            .map(String::as_str)
            .unwrap_or("")
    }

    /// The cell's value as the file holds it: the number behind a date or a
    /// number format (#1004), the shown text for every other cell. The cell
    /// editor starts from it, and an xlsx save writes it.
    pub fn cell_value(&self, row: usize, col: usize) -> &str {
        self.raw_values
            .get(&(row, col))
            .map_or_else(|| self.cell(row, col), String::as_str)
    }

    pub fn insert_row(&mut self, at: usize) {
        self.revision += 1;
        let cols = self.col_count().max(1);
        let at = at.min(self.rows.len());
        self.rows.insert(at, vec![String::new(); cols]);
        self.recompute_widths();
    }

    pub fn delete_row(&mut self, at: usize) -> bool {
        self.revision += 1;
        if at >= self.rows.len() {
            return false;
        }
        self.rows.remove(at);
        self.recompute_widths();
        true
    }

    pub fn insert_col(&mut self, at: usize) {
        self.revision += 1;
        // A fully EMPTY sheet gains its header cell too (#193 review):
        // without one, the first saved body row would be re-read as the
        // header on reopen and vanish from the editable grid.
        if self.headers.is_empty() && self.rows.is_empty() {
            self.headers.push(String::new());
            self.recompute_widths();
            return;
        }
        if !self.headers.is_empty() {
            let hat = at.min(self.headers.len());
            self.headers.insert(hat, String::new());
        }
        for r in &mut self.rows {
            let rat = at.min(r.len());
            r.insert(rat, String::new());
        }
        self.recompute_widths();
    }

    pub fn delete_col(&mut self, at: usize) -> bool {
        self.revision += 1;
        if at >= self.col_count() {
            return false;
        }
        if at < self.headers.len() {
            self.headers.remove(at);
        }
        for r in &mut self.rows {
            if at < r.len() {
                r.remove(at);
            }
        }
        self.recompute_widths();
        true
    }

    fn recompute_widths(&mut self) {
        let headers = (!self.headers.is_empty()).then_some(&self.headers);
        self.col_widths = compute_col_widths(headers, &self.rows);
    }
}

/// Serialize the sheet back to delimited bytes: the header row first
/// (it is the file's own row 0, split off at parse), then the body, with
/// the delimiter the file was READ with. `crlf` keeps a CRLF file CRLF:
/// rewritten with LF, editing one cell made the whole file a diff.
///
/// `original` is the file as it is on disk (empty for a new file). A row
/// whose values match one of its records goes back as that record's own
/// bytes, so an edit changes its own line only, whatever quoting the file
/// was written with (#1375). A changed or new row is quoted the way the
/// file is: every field (R `write.csv`, Python `QUOTE_ALL`), every field
/// but numbers (`QUOTE_NONNUMERIC`), or only where csv needs it.
#[cfg(test)]
pub fn serialize_delimited(data: &SheetData, delim: u8, crlf: bool, original: &[u8]) -> Vec<u8> {
    serialize_delimited_with_meta(data, delim, crlf, original, false, None, delim != b'\t')
}

/// Serialize a grid preserving a leading UTF-8 BOM and/or Excel `sep=`
/// directive line (#1003) while still keeping untouched records byte-identical
/// (#1375).
pub fn serialize_delimited_with_meta(
    data: &SheetData,
    delim: u8,
    crlf: bool,
    original: &[u8],
    has_utf8_bom: bool,
    sep_header: Option<&str>,
    quoting: bool,
) -> Vec<u8> {
    let orig_has_bom = original.starts_with(b"\xef\xbb\xbf");
    let orig_no_bom = original.strip_prefix(b"\xef\xbb\xbf").unwrap_or(original);
    let orig_body = if sep_header.is_some()
        && let Some((d, _, body)) = parse_sep_directive(orig_no_bom)
        && d == delim
    {
        body
    } else {
        orig_no_bom
    };
    let records = raw_records(orig_body, delim, quoting);
    // The file's record terminator, read from its first record rather than
    // its first `\n`, which may sit inside a quoted field.
    let terminator: &[u8] = match records.first() {
        Some(r) if !r.term.is_empty() => &orig_body[r.term.clone()],
        _ if crlf => b"\r\n",
        _ => b"\n",
    };
    // Never quoted for TSV, as it was read (#1136).
    let quote_style = if !quoting {
        csv::QuoteStyle::Never
    } else {
        file_quote_style(&records, orig_body, delim)
    };
    // Record indexes by values, in file order. A row takes the record at
    // its own position when that one has its values, so of two equal rows
    // written differently each keeps its own bytes; a moved row (a sort)
    // takes the first one left.
    let mut unchanged: std::collections::HashMap<&[String], Vec<usize>> =
        std::collections::HashMap::new();
    for (i, r) in records.iter().enumerate() {
        unchanged.entry(r.fields.as_slice()).or_default().push(i);
    }
    let mut out = Vec::new();
    if has_utf8_bom || orig_has_bom {
        out.extend_from_slice(b"\xef\xbb\xbf");
    }
    if orig_body.len() < orig_no_bom.len() {
        // Excel's directive may use a different line ending from the data.
        let directive = &orig_no_bom[..orig_no_bom.len() - orig_body.len()];
        out.extend_from_slice(directive);
        if !directive.ends_with(b"\n") && !directive.ends_with(b"\r") && !data.headers.is_empty() {
            out.extend_from_slice(terminator);
        }
    } else if let Some(hdr) = sep_header {
        out.extend_from_slice(hdr.as_bytes());
        out.extend_from_slice(terminator);
    }
    let mut at = 0usize;
    let mut write = |record: &[String]| {
        // A row with no fields is a blank line the file had (see
        // `parse_delimited`); the writer would emit `""` for it instead.
        if record.is_empty() {
            out.extend_from_slice(terminator);
            return;
        }
        let pos = at;
        at += 1;
        let reused = unchanged.get_mut(record).and_then(|q| {
            let k = q.iter().position(|&i| i == pos).unwrap_or(0);
            (!q.is_empty()).then(|| q.remove(k))
        });
        if let Some(i) = reused {
            let r = &records[i];
            out.extend_from_slice(&orig_body[r.span.clone()]);
            // Its own line ending; none only for the file's last line.
            out.extend_from_slice(if r.term.is_empty() {
                terminator
            } else {
                &orig_body[r.term.clone()]
            });
            return;
        }
        let mut w = csv::WriterBuilder::new()
            .delimiter(delim)
            .flexible(true)
            .terminator(if terminator == b"\r\n" {
                csv::Terminator::CRLF
            } else {
                csv::Terminator::Any(terminator[0])
            })
            .quote_style(quote_style)
            .from_writer(&mut out);
        let _ = w.write_record(record);
        let _ = w.flush();
    };
    if !data.headers.is_empty() {
        write(&data.headers);
    }
    for r in &data.rows {
        write(r);
    }
    // A file that ended without a line ending still does, unless its last
    // row is a blank line, which is nothing but its line ending.
    let unterminated = orig_body
        .last()
        .is_some_and(|b| !matches!(b, b'\r' | b'\n'));
    if unterminated && data.rows.last().is_none_or(|r| !r.is_empty()) {
        let cut = if out.ends_with(b"\r\n") {
            2
        } else {
            usize::from(matches!(out.last(), Some(b'\r' | b'\n')))
        };
        out.truncate(out.len() - cut);
    }
    out
}

/// One record of a delimited file as it is on disk (#1375).
struct RawRecord {
    /// Its values, as the grid shows them.
    fields: Vec<String>,
    /// Its bytes, line ending and blank lines around it left out.
    span: std::ops::Range<usize>,
    /// Its line ending: `\r\n`, `\n`, `\r`, or empty at the end of a file
    /// with none.
    term: std::ops::Range<usize>,
}

/// Every record of a delimited file with the bytes it was read from (#1375).
/// Read as [`parse_delimited`] reads, so a record's values are the ones the
/// grid shows. A file that does not parse yields none.
fn raw_records(bytes: &[u8], delim: u8, quoting: bool) -> Vec<RawRecord> {
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .delimiter(delim)
        .quoting(quoting)
        .from_reader(bytes);
    let mut out: Vec<RawRecord> = Vec::new();
    for record in reader.records() {
        let Ok(r) = record else {
            return Vec::new();
        };
        // Where the reader began looking for this record: the end of the
        // previous one, line ending included.
        let at = r.position().map_or(0, |p| p.byte() as usize);
        if let Some(prev) = out.last_mut() {
            prev.span.end = at;
        }
        // Past the blank lines (and a CRLF's `\n`) the reader skipped.
        let mut start = at;
        while matches!(bytes.get(start), Some(b'\r' | b'\n')) {
            start += 1;
        }
        out.push(RawRecord {
            fields: r.iter().map(str::to_string).collect(),
            span: start..bytes.len(),
            term: 0..0,
        });
    }
    for r in &mut out {
        let span = &mut r.span;
        while span.end > span.start && matches!(bytes[span.end - 1], b'\r' | b'\n') {
            span.end -= 1;
        }
        let rest = &bytes[span.end..];
        let len = if rest.starts_with(b"\r\n") {
            2
        } else {
            usize::from(matches!(rest.first(), Some(b'\r' | b'\n')))
        };
        r.term = span.end..span.end + len;
    }
    out
}

/// The quoting a delimited file was written with, read from its records:
/// every field quoted, or exactly the fields that are not numbers, or
/// neither (quote where needed). A number is what the csv writer's
/// `NonNumeric` style takes as one, so that style writes such a file back.
fn file_quote_style(records: &[RawRecord], bytes: &[u8], delim: u8) -> csv::QuoteStyle {
    let is_number = |s: &str| s.parse::<f64>().is_ok() || s.parse::<i128>().is_ok();
    let (mut quoted, mut bare_numbers, mut bare_other) = (0usize, 0usize, 0usize);
    for RawRecord { fields, span, .. } in records {
        let raw = &bytes[span.clone()];
        // The reader drops a UTF-8 BOM from the first value; a quote after
        // it still opens that field.
        let raw = if span.start == 0 {
            raw.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(raw)
        } else {
            raw
        };
        let flags = quoted_fields(raw, delim);
        if flags.len() != fields.len() {
            return csv::QuoteStyle::Necessary;
        }
        for (field, was_quoted) in fields.iter().zip(flags) {
            match (was_quoted, is_number(field)) {
                (true, _) => quoted += 1,
                (false, true) => bare_numbers += 1,
                (false, false) => bare_other += 1,
            }
        }
    }
    match (quoted, bare_numbers, bare_other) {
        (1.., 0, 0) => csv::QuoteStyle::Always,
        (1.., 1.., 0) => csv::QuoteStyle::NonNumeric,
        _ => csv::QuoteStyle::Necessary,
    }
}

/// For each field of one raw record, whether it was written in quotes.
fn quoted_fields(raw: &[u8], delim: u8) -> Vec<bool> {
    let mut flags = Vec::new();
    let mut i = 0;
    loop {
        let quoted = raw.get(i) == Some(&b'"');
        flags.push(quoted);
        if quoted {
            // Past the closing quote; `""` inside is an escaped quote.
            i += 1;
            while i < raw.len() {
                if raw[i] == b'"' {
                    if raw.get(i + 1) == Some(&b'"') {
                        i += 2;
                        continue;
                    }
                    break;
                }
                i += 1;
            }
        }
        match raw[i.min(raw.len())..].iter().position(|&b| b == delim) {
            Some(off) => i += off + 1,
            None => return flags,
        }
    }
}

/// Outcome of an xlsx edit save (#178, #1125).
pub struct XlsxSaveReport {
    /// Revision after the partial save, for a possible follow-up warning.
    pub revision: [u8; 32],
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
    /// Formula cells replaced during this save, as `(sheet_name, row_1based,
    /// col_1based, saved_formula)`, so undo across the save can restore `<f>`.
    pub overwritten_formulas: Vec<(String, u32, u32, SavedFormula)>,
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

/// Compare the exact workbook behind a warning, even on filesystems with
/// coarse timestamps. A partial save can produce a different revision.
pub fn workbook_revision(bytes: &[u8]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes).into()
}

/// Exercise the same snapshot writer against a file read at save time.
#[cfg(test)]
fn save_xlsx_edits(
    path: &Path,
    sheets: &[SheetData],
    edits: &[(usize, usize, usize)],
    overwrite_formulas: bool,
    allow_manual_recalculation: bool,
) -> Result<XlsxSaveReport, String> {
    let raw = std::fs::read(path).map_err(|e| e.to_string())?;
    save_xlsx_snapshot(
        path,
        sheets,
        edits,
        overwrite_formulas,
        allow_manual_recalculation,
        &raw,
        &mut FormulaBudget::new(),
    )
}

/// Write grid cell edits back into the workbook by patching only the edited
/// worksheet XML entries inside the `.xlsx` zip (#178): every untouched part
/// (styles, column widths, charts, drawings, shared strings, untouched cells)
/// is copied byte-for-byte, each edited cell's grid value is applied (booleans
/// as booleans, numbers as numbers, all else as inline strings), and the
/// workbook is written in place. A cell that holds a FORMULA (`<f>`) is
/// skipped unless `overwrite_formulas`, since the grid shows calamine's cached
/// value and writing it back would destroy the formula silently.
///
/// Once any cell is written, every formula in the workbook loses its cached
/// result (`<v>`) and `xl/workbook.xml` asks for a full recalculation on load
/// (#1125): croft cannot recalculate, and a cached total left in place would
/// be shown as current by every reader after the inputs changed.
pub fn save_xlsx_snapshot(
    path: &Path,
    sheets: &[SheetData],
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
    type RowCellEdits = BTreeMap<u32, BTreeMap<u32, XlsxCellValue>>;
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
        let value = match data.formulas.get(&(r, c)) {
            Some(formula) => XlsxCellValue::Formula(formula.clone()),
            None => XlsxCellValue::Literal(data.cell_value(r, c).to_string()),
        };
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
    let mut overwritten_formulas: Vec<(String, u32, u32, SavedFormula)> = Vec::new();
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
        overwritten_formulas.extend(
            patch
                .overwritten_formulas
                .into_iter()
                .map(|(row, col, formula)| (sheet_name.clone(), row, col, formula)),
        );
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
        // No file has been replaced yet. Batch saves must leave unsaved
        // edits pending until a direct save acknowledges the consequence.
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

    let saved = if written > 0 {
        if !std::fs::read(path).is_ok_and(|current| current == raw_zip) {
            return Err("Workbook changed during save. Save again to review the changes.".into());
        }
        write_file_atomically(path, out_buf.get_ref())?;
        out_buf.get_ref().as_slice()
    } else {
        raw_zip
    };
    Ok(XlsxSaveReport {
        revision: workbook_revision(saved),
        array_blocked,
        written,
        formula_skipped,
        manual_recalculation: manual_recalculation && !cleared_formulas.is_empty(),
        cleared_formulas,
        overwritten_formulas,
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
    edits: &mut std::collections::BTreeMap<u32, std::collections::BTreeMap<u32, XlsxCellValue>>,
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
                            held.push(format!("{sheet}!{}{r}", column_letters_pub(c)));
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

/// Write `bytes` to a sibling temporary file in the same directory as `path`,
/// flush/sync and close it, then atomically rename it over `path` so a disk-full
/// or I/O error never truncates the existing workbook.
fn write_file_atomically(path: &Path, mut bytes: &[u8]) -> Result<(), String> {
    StagedFile::new(path, &mut bytes)?.put()
}

/// A file written beside the one it is to replace. Dropped before that, it is
/// deleted.
pub struct StagedFile {
    at: std::path::PathBuf,
    path: std::path::PathBuf,
}

impl StagedFile {
    /// Copy `from` beside `path`, with the permissions of the file there.
    pub fn new(path: &Path, from: &mut impl std::io::Read) -> Result<Self, String> {
        stage_file(path, from)
    }

    /// Put it in its place.
    pub fn put(self) -> Result<(), String> {
        // Once it is there, dropping this finds nothing to delete.
        std::fs::rename(&self.at, &self.path).map_err(|e| e.to_string())
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.at);
    }
}

fn stage_file(path: &Path, from: &mut impl std::io::Read) -> Result<StagedFile, String> {
    use std::io::Write;
    use std::time::{SystemTime, UNIX_EPOCH};

    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let base_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("workbook.xlsx");
    let orig_perms = std::fs::metadata(path).ok().map(|m| m.permissions());
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);

    let mut created = None;
    for attempt in 0u32..64 {
        let candidate = parent.join(format!(".{base_name}.croft-tmp-{pid}-{nanos}-{attempt}"));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => {
                created = Some((candidate, file));
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    let (at, mut file) =
        created.ok_or_else(|| "could not allocate temporary file for xlsx save".to_string())?;
    let path = path.to_path_buf();
    let staged = StagedFile { at, path };

    let write_res = (|| -> std::io::Result<()> {
        if let Some(perms) = orig_perms {
            file.set_permissions(perms)?;
        }
        std::io::copy(from, &mut file)?;
        file.flush()?;
        file.sync_all()?;
        Ok(())
    })();
    drop(file);
    write_res.map_err(|e| e.to_string())?;
    Ok(staged)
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
fn resolve_xlsx_sheet_paths<R: std::io::Read + std::io::Seek>(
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
/// Returns `true` when a formula cell was emitted.
fn write_xlsx_cell(
    writer: &mut quick_xml::Writer<Vec<u8>>,
    ns_prefix: &str,
    col: u32,
    row: u32,
    style: Option<&str>,
    value: &XlsxCellValue,
) -> Result<bool, String> {
    use quick_xml::events::{BytesEnd, BytesStart, BytesText, Event};

    let c_tag = prefixed_tag(ns_prefix, "c");
    let v_tag = prefixed_tag(ns_prefix, "v");
    let is_tag = prefixed_tag(ns_prefix, "is");
    let t_tag = prefixed_tag(ns_prefix, "t");
    let f_tag = prefixed_tag(ns_prefix, "f");

    let cell_ref = format!("{}{row}", column_letters(col));
    let mut c_start = BytesStart::new(c_tag.as_str());
    c_start.push_attribute(("r", cell_ref.as_str()));
    if let Some(s) = style {
        c_start.push_attribute(("s", s));
    }

    let value = match value {
        XlsxCellValue::Formula(formula) => {
            writer
                .write_event(Event::Start(c_start))
                .map_err(|e| e.to_string())?;
            let mut f_start = BytesStart::new(f_tag.as_str());
            for (k, v) in &formula.attrs {
                f_start.push_attribute((k.as_str(), v.as_str()));
            }
            if formula.text.is_empty() {
                writer
                    .write_event(Event::Empty(f_start))
                    .map_err(|e| e.to_string())?;
            } else {
                writer
                    .write_event(Event::Start(f_start))
                    .map_err(|e| e.to_string())?;
                writer
                    .write_event(Event::Text(BytesText::new(&formula.text)))
                    .map_err(|e| e.to_string())?;
                writer
                    .write_event(Event::End(BytesEnd::new(f_tag.as_str())))
                    .map_err(|e| e.to_string())?;
            }
            writer
                .write_event(Event::End(BytesEnd::new(c_tag.as_str())))
                .map_err(|e| e.to_string())?;
            return Ok(true);
        }
        XlsxCellValue::Literal(s) => s.as_str(),
    };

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
    Ok(false)
}

/// Emit a newly inserted `<row>` element with all pending cells for `row`.
/// Returns `(cells_written, wrote_any_formula)`.
fn write_new_xlsx_row(
    writer: &mut quick_xml::Writer<Vec<u8>>,
    ns_prefix: &str,
    row: u32,
    cols: &std::collections::BTreeMap<u32, XlsxCellValue>,
) -> Result<(usize, bool), String> {
    use quick_xml::events::{BytesEnd, BytesStart, Event};

    let row_tag = prefixed_tag(ns_prefix, "row");
    let mut r_start = BytesStart::new(row_tag.as_str());
    let r_str = row.to_string();
    r_start.push_attribute(("r", r_str.as_str()));
    writer
        .write_event(Event::Start(r_start))
        .map_err(|e| e.to_string())?;
    let mut written = 0usize;
    let mut wrote_formula = false;
    for (&col, val) in cols {
        wrote_formula |= write_xlsx_cell(writer, ns_prefix, col, row, None, val)?;
        written += 1;
    }
    writer
        .write_event(Event::End(BytesEnd::new(row_tag.as_str())))
        .map_err(|e| e.to_string())?;
    Ok((written, wrote_formula))
}

struct SharedFormulaMaster {
    col: u32,
    row: u32,
    formula: String,
}

fn append_xml_ref(out: &mut String, r: &quick_xml::events::BytesRef<'_>) {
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
    pending_rows: &std::collections::BTreeMap<u32, std::collections::BTreeMap<u32, XlsxCellValue>>,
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

/// Extract the `<f>` formula definition from a buffered `<c>...</c>` element,
/// expanding shared-formula references into standalone formulas so they can be
/// restored independently on undo.
fn extract_captured_formula(
    captured: &[quick_xml::events::Event<'_>],
    col: u32,
    row: u32,
    all_masters: &std::collections::HashMap<String, SharedFormulaMaster>,
    budget: &mut FormulaBudget,
) -> Result<Option<SavedFormula>, String> {
    use quick_xml::events::Event;

    let mut depth = 1usize;
    let mut in_f = false;
    let mut found = false;
    let mut is_shared = false;
    let mut shared_si: Option<String> = None;
    let mut raw_attrs: Vec<(String, String)> = Vec::new();
    let mut text = String::new();

    for ev in captured.iter().skip(1) {
        match ev {
            Event::Start(tag) if depth == 1 && tag.local_name().as_ref() == b"f" => {
                found = true;
                in_f = true;
                depth += 1;
                for attr in tag.attributes().flatten() {
                    let key = String::from_utf8_lossy(attr.key.as_ref()).into_owned();
                    let val = attr
                        .normalized_value(NORMALIZE_XML_VERSION)
                        .map_err(|e| e.to_string())?
                        .into_owned();
                    match attr.key.as_ref() {
                        b"t" if val == "shared" => is_shared = true,
                        b"si" => shared_si = Some(val.clone()),
                        _ => {}
                    }
                    raw_attrs.push((key, val));
                }
            }
            Event::Empty(tag) if depth == 1 && tag.local_name().as_ref() == b"f" => {
                found = true;
                for attr in tag.attributes().flatten() {
                    let key = String::from_utf8_lossy(attr.key.as_ref()).into_owned();
                    let val = attr
                        .normalized_value(NORMALIZE_XML_VERSION)
                        .map_err(|e| e.to_string())?
                        .into_owned();
                    match attr.key.as_ref() {
                        b"t" if val == "shared" => is_shared = true,
                        b"si" => shared_si = Some(val.clone()),
                        _ => {}
                    }
                    raw_attrs.push((key, val));
                }
                break;
            }
            Event::Start(_) => depth += 1,
            Event::End(_) => {
                depth = depth.saturating_sub(1);
                if in_f && depth == 1 {
                    break;
                }
            }
            Event::Text(t) if in_f && depth == 2 => {
                if let Ok(s) = t.xml_content(CONTENT_XML_VERSION) {
                    text.push_str(&s);
                }
            }
            Event::CData(c) if in_f && depth == 2 => {
                if let Ok(s) = c.xml_content(CONTENT_XML_VERSION) {
                    text.push_str(&s);
                }
            }
            Event::GeneralRef(r) if in_f && depth == 2 => {
                append_xml_ref(&mut text, r);
            }
            _ => {}
        }
    }

    if !found {
        return Ok(None);
    }

    if is_shared && text.is_empty() {
        let Some(si) = shared_si.as_deref() else {
            return Ok(None);
        };
        let Some(master) = all_masters.get(si) else {
            return Ok(None);
        };
        text = shift_excel_formula(
            &master.formula,
            i64::from(col) - i64::from(master.col),
            i64::from(row) - i64::from(master.row),
        );
    }

    let attrs = if is_shared {
        raw_attrs
            .into_iter()
            .filter(|(k, _)| !matches!(k.as_str(), "t" | "si" | "ref"))
            .collect()
    } else {
        raw_attrs
    };
    let saved = SavedFormula { attrs, text };
    budget.charge(saved.byte_len())?;
    Ok(Some(saved))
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
    overwritten_formulas: Vec<(u32, u32, SavedFormula)>,
}

fn patch_worksheet_xml(
    xml: &[u8],
    sheet_name: &str,
    mut pending_rows: std::collections::BTreeMap<
        u32,
        std::collections::BTreeMap<u32, XlsxCellValue>,
    >,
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
    let mut overwritten_formulas = Vec::new();
    let mut formula_overwritten = false;
    let mut in_sheet_data = false;
    let mut ns_prefix = String::new();
    let mut current_row_num = 0u32;
    let mut current_col = 0u32;
    let mut current_row_edits: Option<std::collections::BTreeMap<u32, XlsxCellValue>> = None;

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
                    let (n, wrote_formula) = write_new_xlsx_row(&mut writer, &ns_prefix, r, &cols)?;
                    written += n;
                    formula_overwritten |= wrote_formula;
                }
                writer
                    .write_event(Event::End(BytesEnd::new(sd_tag.as_str())))
                    .map_err(|e| e.to_string())?;
            }
            Event::End(ref e) if in_sheet_data && e.local_name().as_ref() == b"sheetData" => {
                for (r, cols) in std::mem::take(&mut pending_rows) {
                    let (n, wrote_formula) = write_new_xlsx_row(&mut writer, &ns_prefix, r, &cols)?;
                    written += n;
                    formula_overwritten |= wrote_formula;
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
                        let (n, wrote_formula) =
                            write_new_xlsx_row(&mut writer, &ns_prefix, r, &cols)?;
                        written += n;
                        formula_overwritten |= wrote_formula;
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
                        let (n, wrote_formula) =
                            write_new_xlsx_row(&mut writer, &ns_prefix, r, &cols)?;
                        written += n;
                        formula_overwritten |= wrote_formula;
                    }
                }
                if let Some(cols) = pending_rows.remove(&row_num) {
                    let row_tag = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                    writer
                        .write_event(Event::Start(e.to_owned()))
                        .map_err(|e| e.to_string())?;
                    for (col, val) in cols {
                        formula_overwritten |=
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
                        formula_overwritten |= write_xlsx_cell(
                            &mut writer,
                            &ns_prefix,
                            col,
                            current_row_num,
                            None,
                            &val,
                        )?;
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
                        formula_overwritten |= write_xlsx_cell(
                            &mut writer,
                            &ns_prefix,
                            col,
                            current_row_num,
                            None,
                            &val,
                        )?;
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
                            if let Some(saved) = extract_captured_formula(
                                &captured,
                                c_col,
                                c_row,
                                &all_masters,
                                budget,
                            )? {
                                overwritten_formulas.push((c_row, c_col, saved));
                            }
                        }
                        formula_overwritten |= write_xlsx_cell(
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
                        formula_overwritten |= write_xlsx_cell(
                            &mut writer,
                            &ns_prefix,
                            col,
                            current_row_num,
                            None,
                            &val,
                        )?;
                        written += 1;
                    }
                }
                if let Some(new_val) = row_map.remove(&c_col) {
                    formula_overwritten |= write_xlsx_cell(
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
        overwritten_formulas,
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

/// 1-based column index to A1 letters (1 -> A, 27 -> AA).
pub fn column_letters_pub(col: u32) -> String {
    column_letters(col)
}

fn column_letters(mut col: u32) -> String {
    let mut s = String::new();
    while col > 0 {
        let rem = ((col - 1) % 26) as u8;
        s.insert(0, (b'A' + rem) as char);
        col = (col - 1) / 26;
    }
    s
}

fn split_header(mut rows: Vec<Vec<String>>) -> (Option<Vec<String>>, Vec<Vec<String>>) {
    if rows.is_empty() {
        return (None, Vec::new());
    }
    let header = rows.remove(0);
    (Some(header), rows)
}

fn compute_col_widths(headers: Option<&Vec<String>>, rows: &[Vec<String>]) -> Vec<u16> {
    let header_cols = headers.map(|h| h.len()).unwrap_or(0);
    let max_cols = rows
        .iter()
        .map(|r| r.len())
        .max()
        .unwrap_or(0)
        .max(header_cols);
    let mut widths = vec![MIN_COL_DISPLAY_W; max_cols];
    if let Some(h) = headers {
        for (i, cell) in h.iter().enumerate() {
            widths[i] = widths[i].max(display_width(cell));
        }
    }
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            if i >= widths.len() {
                continue;
            }
            widths[i] = widths[i].max(display_width(cell));
        }
    }
    for w in widths.iter_mut() {
        *w = (*w).clamp(MIN_COL_DISPLAY_W, MAX_COL_DISPLAY_W);
    }
    widths
}

/// The columns a grid body `body_w` wide shows from `scroll_col`: each one's
/// index, x offset and drawn width, with a one-column gap after each. The
/// renderer and mouse hit-testing both lay out with this, so a click lands
/// on the cell drawn under it. A first column wider than the whole body is
/// drawn clipped to it rather than left out: a narrow pane never shows an
/// empty grid because one value is long (a 20-character CJK value is 40
/// columns wide).
pub fn visible_columns(widths: &[u16], scroll_col: usize, body_w: u16) -> Vec<(usize, u16, u16)> {
    let mut out = Vec::new();
    let mut x_off = 0u16;
    for (c, &w) in widths.iter().enumerate().skip(scroll_col) {
        if x_off.saturating_add(w).saturating_add(1) > body_w {
            if out.is_empty() && body_w > 0 {
                out.push((c, 0, body_w));
            }
            break;
        }
        out.push((c, x_off, w));
        x_off += w + 1;
    }
    out
}

/// Screen columns a cell's text needs, capped at the widest a column gets.
/// Counted the way the grid draws it (#1138): CJK, Hangul and emoji take
/// two columns, so a count of chars gave `서울특별시` half its width and the
/// next column painted over it.
fn display_width(s: &str) -> u16 {
    use unicode_segmentation::UnicodeSegmentation;
    let mut w = 0;
    for g in s.graphemes(true) {
        w += grapheme_width(g);
        if w >= MAX_COL_DISPLAY_W as usize {
            break;
        }
    }
    w.min(MAX_COL_DISPLAY_W as usize) as u16
}

/// Columns one grapheme of a cell takes in the grid. A control character
/// is drawn as one visible glyph (`⏎`, `→`, `␀`), so it is one column each;
/// anything else is as wide as the terminal draws it.
pub fn grapheme_width(g: &str) -> usize {
    if g.contains(char::is_control) {
        g.chars().count()
    } else {
        unicode_width::UnicodeWidthStr::width(g)
    }
}

/// Columns `s` takes in the grid: [`grapheme_width`] summed.
pub fn text_width(s: &str) -> usize {
    use unicode_segmentation::UnicodeSegmentation;
    s.graphemes(true).map(grapheme_width).sum()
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
    kind: SheetKind,
) -> Result<calamine::Sheets<std::io::BufReader<std::fs::File>>, calamine::Error> {
    Ok(match calamine::open_workbook_auto(path) {
        Ok(w) => w,
        Err(auto_err) => match kind {
            SheetKind::Xlsx => calamine::Sheets::Xlsx(calamine::open_workbook(path)?),
            SheetKind::Xls => calamine::Sheets::Xls(calamine::open_workbook(path)?),
            SheetKind::Ods => calamine::Sheets::Ods(calamine::open_workbook(path)?),
            SheetKind::Xlsb => calamine::Sheets::Xlsb(calamine::open_workbook(path)?),
            SheetKind::Csv | SheetKind::Tsv | SheetKind::Sqlite | SheetKind::Program => {
                return Err(auto_err);
            }
        },
    })
}

fn read_calamine_workbook(
    path: &Path,
    kind: SheetKind,
    budget: &mut FormulaBudget,
) -> Result<Vec<SheetData>, WorkbookError> {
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
    let mut out: Vec<SheetData> = Vec::with_capacity(sheet_names.len());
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
        let value_origin = range.start();
        let mut origin = value_origin.unwrap_or((0, 0));
        // Only an xlsx grid takes edits, so only it keeps the numbers
        // behind what it shows.
        let keep_raw = kind == SheetKind::Xlsx;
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
        let col_widths = compute_col_widths(headers.as_ref(), &body);
        out.push(SheetData {
            name,
            headers: headers.unwrap_or_default(),
            rows: body,
            col_widths,
            scroll_row: 0,
            scroll_col: 0,
            cur_row: 0,
            cur_col: 0,
            origin,
            value_origin,
            row_base: 0,
            revision: 0,
            null_cells: Default::default(),
            raw_values,
            formulas: Default::default(),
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

/// A float as a spreadsheet shows a number with no format of its own:
/// positional while that reads well, exponent notation for the very small
/// and the very large (#1143). Positional `1e-50` is 52 characters, cut at
/// the column width to a row of zeros that reads as zero.
pub fn format_float(f: f64) -> String {
    let a = f.abs();
    if f.fract() == 0.0 && a < 1e15 {
        format!("{}", f as i64)
    } else if f.is_finite() && a != 0.0 && !(1e-4..1e15).contains(&a) {
        format!("{f:e}")
    } else {
        format!("{f}")
    }
}

#[cfg(any(test, feature = "test-hooks"))]
pub mod tests {
    use std::io::Write as _;
    use std::path::Path;

    /// A damaged zip (#2709): 16 bytes of junk in front shift every offset
    /// the archive records, and its one entry claims, through its zip64
    /// extra field, a local header at the last offset a u64 holds. Adding
    /// the shift overflows, and the zip reader fails with its own "Archive
    /// header is too large".
    pub fn overflowing_zip(p: &Path) {
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut z = zip::ZipWriter::new(&mut buf);
            let o = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            z.start_file("xl/workbook.xml", o).unwrap();
            z.write_all(b"<workbook/>").unwrap();
            z.finish().unwrap();
        }
        let mut bytes = buf.into_inner();
        let cd = bytes
            .windows(4)
            .position(|w| w == [0x50, 0x4b, 0x01, 0x02])
            .expect("a central directory entry");
        let name_len = u16::from_le_bytes([bytes[cd + 28], bytes[cd + 29]]) as usize;
        let extra_len = u16::from_le_bytes([bytes[cd + 30], bytes[cd + 31]]) as usize;
        // The local header offset becomes the zip64 sentinel, so the reader
        // takes it from the extra field instead.
        bytes[cd + 42..cd + 46].copy_from_slice(&u32::MAX.to_le_bytes());
        let mut zip64 = vec![0x01, 0x00, 0x08, 0x00];
        zip64.extend_from_slice(&u64::MAX.to_le_bytes());
        let at = cd + 46 + name_len + extra_len;
        bytes.splice(at..at, zip64.iter().copied());
        bytes[cd + 30..cd + 32].copy_from_slice(&((extra_len + 12) as u16).to_le_bytes());
        let eocd = bytes
            .windows(4)
            .rposition(|w| w == [0x50, 0x4b, 0x05, 0x06])
            .expect("an end of central directory");
        let cd_size = u32::from_le_bytes(bytes[eocd + 12..eocd + 16].try_into().unwrap()) + 12;
        bytes[eocd + 12..eocd + 16].copy_from_slice(&cd_size.to_le_bytes());
        let mut out = vec![0u8; 16];
        out.extend_from_slice(&bytes);
        std::fs::write(p, out).unwrap();
    }

    pub fn formatted_report_with_grid(
        dir: &Path,
        name: &str,
        date1904: bool,
        date_serial: &str,
        grid: Option<&str>,
    ) -> std::path::PathBuf {
        formatted_report_with_calc(dir, name, date1904, date_serial, grid, false)
    }

    pub fn formatted_report_with_calc(
        dir: &Path,
        name: &str,
        date1904: bool,
        date_serial: &str,
        grid: Option<&str>,
        manual: bool,
    ) -> std::path::PathBuf {
        let calc = if manual {
            r#"<calcPr calcMode="manual"/>"#
        } else {
            ""
        };
        let p = dir.join(name);
        let mut z = zip::ZipWriter::new(std::fs::File::create(&p).unwrap());
        let o = zip::write::SimpleFileOptions::default();
        let wb_pr = if date1904 {
            r#"<workbookPr date1904="1"/>"#
        } else {
            ""
        };
        z.start_file("[Content_Types].xml", o).unwrap();
        z.write_all(
                br#"<?xml version="1.0" encoding="UTF-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>
  <Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
  <Override PartName="/xl/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml"/>
</Types>"#,
            )
            .unwrap();
        z.start_file("_rels/.rels", o).unwrap();
        z.write_all(
                br#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>
</Relationships>"#,
            )
            .unwrap();
        z.start_file("xl/workbook.xml", o).unwrap();
        z.write_all(
                format!(
                    r#"<?xml version="1.0" encoding="UTF-8"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  {wb_pr}
  <sheets><sheet name="Report" sheetId="1" r:id="rId1"/></sheets>{calc}
</workbook>"#
                )
                .as_bytes(),
            )
            .unwrap();
        z.start_file("xl/_rels/workbook.xml.rels", o).unwrap();
        z.write_all(
                br#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>
</Relationships>"#,
            )
            .unwrap();
        // cellXfs indices: 0=General, 1=yyyy-mm-dd, 2=hh:mm, 3=yyyy-mm-dd hh:mm,
        // 4=currency euro, 5=builtin 0% (id 9), 6=builtin 0.00% (id 10), 7=USD.
        z.start_file("xl/styles.xml", o).unwrap();
        z.write_all(
            r##"<?xml version="1.0" encoding="UTF-8"?>
<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <numFmts count="5">
    <numFmt numFmtId="164" formatCode="yyyy-mm-dd"/>
    <numFmt numFmtId="165" formatCode="hh:mm"/>
    <numFmt numFmtId="166" formatCode="yyyy-mm-dd hh:mm"/>
    <numFmt numFmtId="167" formatCode="#,##0.00 &quot;€&quot;"/>
    <numFmt numFmtId="168" formatCode="$#,##0.00"/>
  </numFmts>
  <cellStyleXfs count="1"><xf numFmtId="0"/></cellStyleXfs>
  <cellXfs count="8">
    <xf numFmtId="0"/>
    <xf numFmtId="164" applyNumberFormat="1"/>
    <xf numFmtId="165" applyNumberFormat="1"/>
    <xf numFmtId="166" applyNumberFormat="1"/>
    <xf numFmtId="167" applyNumberFormat="1"/>
    <xf numFmtId="9" applyNumberFormat="1"/>
    <xf numFmtId="10" applyNumberFormat="1"/>
    <xf numFmtId="168" applyNumberFormat="1"/>
  </cellXfs>
</styleSheet>"##
                .as_bytes(),
        )
        .unwrap();
        z.start_file("xl/worksheets/sheet1.xml", o).unwrap();
        if let Some(grid) = grid {
            z.write_all(grid.as_bytes()).unwrap();
        } else {
            z.write_all(
                format!(
                    r#"<?xml version="1.0" encoding="UTF-8"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <sheetData>
    <row r="1">
      <c r="A1" t="inlineStr"><is><t>Order</t></is></c>
      <c r="B1" t="inlineStr"><is><t>Date</t></is></c>
      <c r="C1" t="inlineStr"><is><t>Time</t></is></c>
      <c r="D1" t="inlineStr"><is><t>Stamp</t></is></c>
      <c r="E1" t="inlineStr"><is><t>Amount</t></is></c>
      <c r="F1" t="inlineStr"><is><t>Tax</t></is></c>
      <c r="G1" t="inlineStr"><is><t>Rate</t></is></c>
      <c r="H1" t="inlineStr"><is><t>Usd</t></is></c>
    </row>
    <row r="2">
      <c r="A2" s="0"><v>1001</v></c>
      <c r="B2" s="1"><v>{date_serial}</v></c>
      <c r="C2" s="2"><v>0.3958333333333333</v></c>
      <c r="D2" s="3"><v>46268.73958333334</v></c>
      <c r="E2" s="4"><v>1234.5</v></c>
      <c r="F2" s="5"><v>0.21</v></c>
      <c r="G2" s="6"><v>0.215</v></c>
      <c r="H2" s="7"><v>-1234.5</v></c>
    </row>
  </sheetData>
</worksheet>"#
                )
                .as_bytes(),
            )
            .unwrap();
        }
        z.finish().unwrap();
        p
    }
}

#[cfg(test)]
mod unit_tests {
    use super::tests::*;
    use super::*;
    use std::collections::BTreeMap;
    use std::io::{Read as _, Write as _};
    use std::path::Path;

    #[test]
    fn worksheet_lookup_preserves_tabs_and_decodes_escapes_like_calamine() {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default();
        zip.start_file("xl/workbook.xml", opts).unwrap();
        zip.write_all(
            b"<workbook><sheets><sheet name='A\tB &amp; C' r:id='r1'/></sheets></workbook>",
        )
        .unwrap();
        zip.start_file("xl/_rels/workbook.xml.rels", opts).unwrap();
        zip.write_all(b"<Relationships><Relationship Id='r1' Target='worksheets/sheet1.xml'/></Relationships>").unwrap();
        zip.start_file("xl/worksheets/sheet1.xml", opts).unwrap();
        let mut archive = zip::ZipArchive::new(zip.finish().unwrap()).unwrap();
        let paths = resolve_xlsx_sheet_paths(&mut archive).unwrap();
        assert_eq!(paths["A\tB & C"], "xl/worksheets/sheet1.xml");
    }

    /// A damaged workbook whose zip reader says "too large" failed to
    /// parse; it was not refused for its size (#2709).
    #[test]
    fn a_damaged_workbook_is_not_refused_for_its_size() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("damaged.xlsx");
        overflowing_zip(&p);
        let e = open_sheet(&p).unwrap_err();
        assert!(
            e.to_string().contains("Archive header is too large"),
            "staging: the zip reader's own wording: {e}"
        );
        assert!(!is_size_refusal(&e), "{e}");
    }

    /// Formula error codes, scientific/positional float formatting, and strict
    /// finite XLSX numeric parsing.
    #[test]
    fn cell_formatting_and_number_parsing() {
        use calamine::{CellErrorType as E, Data};
        for (e, code) in [
            (E::Div0, "#DIV/0!"),
            (E::NA, "#N/A"),
            (E::Name, "#NAME?"),
            (E::Null, "#NULL!"),
            (E::Num, "#NUM!"),
            (E::Ref, "#REF!"),
            (E::Value, "#VALUE!"),
            (E::GettingData, "#GETTING_DATA"),
        ] {
            assert_eq!(format_cell(&Data::Error(e)), code);
        }

        for (v, want) in [
            (6.62607015e-34, "6.62607015e-34"),
            (1e-50, "1e-50"),
            (6.02214076e23, "6.02214076e23"),
            (1e300, "1e300"),
            (-2.5e-7, "-2.5e-7"),
            (0.0, "0"),
            (42.0, "42"),
            (1234.5678, "1234.5678"),
            (0.00012, "0.00012"),
            (-0.5, "-0.5"),
        ] {
            assert_eq!(format_float(v), want, "format_float({v})");
        }
        for v in [6.62607015e-34, 1e-50, 1e300, 6.02214076e23, 0.1 + 0.2] {
            let s = format_float(v);
            assert!(s.len() <= 24, "{s} fits a column");
            assert_eq!(s.parse::<f64>().unwrap(), v, "{s} reads back exactly");
        }

        for (text, want) in [
            ("42", Some(42.0)),
            ("-0.5", Some(-0.5)),
            ("0", Some(0.0)),
            ("1.5e3", Some(1500.0)),
            ("02134", None),
            ("nan", None),
            ("inf", None),
            ("-infinity", None),
            ("1e400", None),
            ("+5", None),
            ("", None),
            (".5", None),
            ("1-2", None),
        ] {
            assert_eq!(xlsx_number(text), want, "xlsx_number({text:?})");
        }
    }

    /// Visible column layout clipping, cell display-width capping, and A1
    /// column letter rollover.
    #[test]
    fn column_layout_and_width_helpers() {
        assert_eq!(
            visible_columns(&[5, 8, 4], 0, 19),
            vec![(0, 0, 5), (1, 6, 8)]
        );
        // Only the first visible column clips to body width; later wide columns wait for scroll.
        assert_eq!(visible_columns(&[40, 5], 0, 30), vec![(0, 0, 30)]);
        assert_eq!(visible_columns(&[3, 40], 1, 30), vec![(1, 0, 30)]);
        assert_eq!(visible_columns(&[5, 40], 0, 30), vec![(0, 0, 5)]);
        assert!(visible_columns(&[5], 0, 0).is_empty());

        // 39 narrow columns then a wide glyph would be 41; clamps at MAX_COL_DISPLAY_W.
        let s = format!("{}表", "x".repeat(MAX_COL_DISPLAY_W as usize - 1));
        assert_eq!(display_width(&s), MAX_COL_DISPLAY_W);
        assert_eq!(display_width("表表"), 4);

        for (col, letters) in [(1, "A"), (26, "Z"), (27, "AA"), (52, "AZ")] {
            assert_eq!(column_letters(col), letters, "col {col}");
        }
    }

    /// OOXML relationship path normalization, formula shifting, and sheet file
    /// extension classification.
    #[test]
    fn xlsx_rel_target_formula_shift_and_extensions() {
        for raw in [
            "worksheets/sheet1.xml",
            "./worksheets/sheet1.xml",
            "../xl/worksheets/sheet1.xml",
            "/xl/worksheets/sheet1.xml",
            "xl/worksheets/sheet1.xml",
            r"worksheets\sheet1.xml",
        ] {
            assert_eq!(
                normalize_xlsx_rel_target(raw),
                "xl/worksheets/sheet1.xml",
                "{raw}"
            );
        }

        assert_eq!(
            shift_excel_formula(
                r#"LOG10(S1!A2) + SUM(A$1:A2) + $B$3 + "B2" + 'Sheet 1'!C2"#,
                1,
                2
            ),
            r#"LOG10(S1!B4) + SUM(B$1:B4) + $B$3 + "B2" + 'Sheet 1'!D4"#
        );

        for ext in ["csv", "CSV", "tsv", "xlsx", "XLSX", "xls", "ods", "xlsb"] {
            assert!(extension_is_sheet(ext), "should accept: {ext}");
        }
        for ext in ["txt", "md", "rs", ""] {
            assert!(!extension_is_sheet(ext), "should reject: {ext:?}");
        }
    }

    /// Write a zip of `(name, text)` members.
    fn zip_of(path: &Path, members: &[(&str, &str)]) {
        let mut z = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        let o = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, text) in members {
            z.start_file(*name, o).unwrap();
            z.write_all(text.as_bytes()).unwrap();
        }
        z.finish().unwrap();
    }

    /// A one-table .ods whose `table:table` body is `rows`.
    fn ods_with(path: &Path, rows: &str) {
        let content = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" office:version="1.2"><office:body><office:spreadsheet><table:table table:name="Sheet1">{rows}</table:table></office:spreadsheet></office:body></office:document-content>"#
        );
        zip_of(
            path,
            &[
                ("mimetype", "application/vnd.oasis.opendocument.spreadsheet"),
                (
                    "META-INF/manifest.xml",
                    r#"<?xml version="1.0" encoding="UTF-8"?><manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0" manifest:version="1.2"><manifest:file-entry manifest:full-path="/" manifest:media-type="application/vnd.oasis.opendocument.spreadsheet"/><manifest:file-entry manifest:full-path="content.xml" manifest:media-type="text/xml"/></manifest:manifest>"#,
                ),
                ("content.xml", &content),
            ],
        );
    }

    /// A one-sheet .xlsx whose `sheetData` is `data`.
    fn xlsx_with(path: &Path, data: &str) {
        let sheet = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>{data}</sheetData></worksheet>"#
        );
        zip_of(
            path,
            &[
                (
                    "[Content_Types].xml",
                    r#"<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/></Types>"#,
                ),
                (
                    "_rels/.rels",
                    r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
                ),
                (
                    "xl/workbook.xml",
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
                ),
                (
                    "xl/_rels/workbook.xml.rels",
                    r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
                ),
                ("xl/worksheets/sheet1.xml", &sheet),
            ],
        );
    }

    /// ODS extent pre-scan counts bare `office:value` and empty string-typed
    /// cells while ignoring zero repeats, empty typed floats, and annotations (#1187).
    #[test]
    fn ods_extent_counting_handles_repeats_bare_values_and_empty_cells() {
        let tmp = tempfile::tempdir().unwrap();

        for (name, rows, want_rows, want_cols) in [
            (
                "bare.ods",
                r#"<table:table-row table:number-rows-repeated="700"><table:table-cell office:value="1" table:number-columns-repeated="16384"/></table:table-row>"#,
                700,
                16384,
            ),
            (
                "padded.ods",
                concat!(
                    r#"<table:table-row><table:table-cell office:value-type="string"><text:p>a</text:p></table:table-cell><table:table-cell table:number-columns-repeated="4"/><table:table-cell><office:annotation><text:p>note</text:p></office:annotation></table:table-cell></table:table-row>"#,
                    r#"<table:table-row table:number-rows-repeated="700"><table:table-cell office:value-type="float" table:number-columns-repeated="16384"/></table:table-row>"#,
                ),
                1,
                1,
            ),
            (
                "zero.ods",
                concat!(
                    r#"<table:table-row><table:table-cell office:value-type="string" table:number-columns-repeated="0"><text:p>gone</text:p></table:table-cell><table:table-cell office:value-type="string"><text:p>kept</text:p></table:table-cell></table:table-row>"#,
                    r#"<table:table-row table:number-rows-repeated="0"><table:table-cell office:value-type="string"><text:p>none</text:p></table:table-cell></table:table-row>"#,
                ),
                1,
                1,
            ),
            (
                "blank.ods",
                r#"<table:table-row><table:table-cell office:value-type="string"><text:p>a</text:p></table:table-cell><table:table-cell table:number-columns-repeated="2"/><table:table-cell office:value-type="string"/></table:table-row>"#,
                1,
                4,
            ),
        ] {
            let p = tmp.path().join(name);
            ods_with(&p, rows);
            assert_eq!(
                ods_extents(&p).unwrap(),
                [(String::from("Sheet1"), want_rows, want_cols)],
                "{name}"
            );
        }

        let padded = tmp.path().join("padded.ods");
        let view = open_sheet(&padded).unwrap();
        assert_eq!(view.sheets[0].headers, ["a"]);
    }

    /// ODS repeat bombs past the cell budget are refused before expansion,
    /// while LibreOffice trailing empty repeats still open cleanly (#1156).
    #[test]
    fn ods_cell_budget_refuses_huge_repeats_but_opens_libreoffice_padding() {
        let tmp = tempfile::tempdir().unwrap();

        let bomb = tmp.path().join("budget.ods");
        ods_with(
            &bomb,
            r#"<table:table-row table:number-rows-repeated="700"><table:table-cell office:value-type="string" table:number-columns-repeated="16384"><text:p>x</text:p></table:table-cell></table:table-row>"#,
        );
        assert!(std::fs::metadata(&bomb).unwrap().len() < 2048);
        let Err(err) = open_sheet(&bomb) else {
            panic!("must be refused");
        };
        let err = err.to_string();
        assert!(err.contains("too large"), "{err}");
        assert!(err.contains("700") && err.contains("16384"), "{err}");

        let real = tmp.path().join("real.ods");
        ods_with(
            &real,
            concat!(
                r#"<table:table-row><table:table-cell office:value-type="string"><text:p>name</text:p></table:table-cell><table:table-cell office:value-type="string"><text:p>qty</text:p></table:table-cell><table:table-cell table:number-columns-repeated="1022"/></table:table-row>"#,
                r#"<table:table-row table:number-rows-repeated="3"><table:table-cell office:value-type="string"><text:p>bolt</text:p></table:table-cell><table:table-cell office:value-type="float" office:value="4"><text:p>4</text:p></table:table-cell><table:table-cell table:number-columns-repeated="1022"/></table:table-row>"#,
                r#"<table:table-row table:number-rows-repeated="1048572"><table:table-cell table:number-columns-repeated="1024"/></table:table-row>"#,
            ),
        );
        let view = open_sheet(&real).unwrap();
        assert_eq!(view.sheets[0].headers, ["name", "qty"]);
        assert_eq!(view.sheets[0].rows.len(), 3);
        assert_eq!(view.sheets[0].cell(2, 1), "4");
    }

    /// XLSX open refuses unstreamable cells and opposite-corner cell bombs
    /// while opening sparse sheets within the cell budget (#1156, #1187).
    #[test]
    fn xlsx_open_enforces_cell_budget_and_streaming_errors() {
        let tmp = tempfile::tempdir().unwrap();

        let broken = tmp.path().join("broken.xlsx");
        xlsx_with(
            &broken,
            r#"<row r="1"><c r="A1" t="inlineStr"><is><t>x</t></is></c></row><row r="2"><c r="!!" t="n"><v>1</v></c></row>"#,
        );
        assert!(open_sheet(&broken).is_err(), "unstreamable cell ref fails");

        let corner = tmp.path().join("corner.xlsx");
        xlsx_with(
            &corner,
            r#"<row r="1"><c r="A1" t="inlineStr"><is><t>corner one</t></is></c></row><row r="1048576"><c r="XFD1048576" t="inlineStr"><is><t>corner two</t></is></c></row>"#,
        );
        let Err(err) = open_sheet(&corner) else {
            panic!("must be refused");
        };
        let err = err.to_string();
        assert!(err.contains("too large"), "{err}");
        assert!(err.contains("1048576") && err.contains("16384"), "{err}");

        let ok = tmp.path().join("ok.xlsx");
        xlsx_with(
            &ok,
            r#"<row r="1"><c r="A1" t="inlineStr"><is><t>h</t></is></c></row><row r="5000"><c r="T5000" t="inlineStr"><is><t>far</t></is></c></row>"#,
        );
        let view = open_sheet(&ok).unwrap();
        assert_eq!(view.sheets[0].rows.len(), 4999);
        assert_eq!(view.sheets[0].cell(4998, 19), "far");
    }

    /// The 30 house numbers from #1134: plain numbers mixed with `65a`-style
    /// values, which made the old comparator cyclic and the sort panic.
    const HOUSES: [&str; 30] = [
        "109", "114", "34", "63", "101", "62", "115", "65a", "97b", "117", "91", "116a", "94b",
        "61", "46", "79", "27", "62", "67", "104", "118b", "91", "86", "79", "112", "94", "112a",
        "31", "19", "58b",
    ];

    fn sheet_of(values: &[&str]) -> SheetData {
        let mut csv = String::from("name,house\n");
        for (i, v) in values.iter().enumerate() {
            csv.push_str(&format!("p{i},{v}\n"));
        }
        parse_delimited(csv.as_bytes(), b',', "s").unwrap()
    }

    fn column(d: &SheetData, c: usize) -> Vec<String> {
        d.rows.iter().map(|r| r[c].clone()).collect()
    }

    /// Sorting orders numbers numerically (including negative and scientific),
    /// orders text case-insensitively, toggles direction while keeping cursor
    /// and headers, and handles mixed number/text columns without cycling (#1134).
    #[test]
    fn sorting_handles_numeric_text_toggling_and_mixed_kinds() {
        let mut d = parse_delimited(b"name,count\nb,10\nA,9\nc,100\n", b',', "s").unwrap();
        d.cur_row = 2; // on "c"
        assert!(d.sort_by_column(1), "ascending first");
        assert_eq!(column(&d, 1), ["9", "10", "100"], "as numbers, not text");
        assert_eq!(d.rows[d.cur_row][0], "c", "the cursor keeps its row");
        assert!(!d.sort_by_column(1), "again: descending");
        assert_eq!(column(&d, 1), ["100", "10", "9"]);
        assert!(d.sort_by_column(0));
        assert_eq!(column(&d, 0), ["A", "b", "c"], "text without case");
        assert_eq!(d.headers, ["name", "count"], "the header stays put");

        let mut nums_only = sheet_of(&["10", "-2.5", "9", "1e3"]);
        nums_only.sort_by_column(1);
        assert_eq!(column(&nums_only, 1), ["-2.5", "9", "10", "1e3"]);

        // Mixed numeric and `65a`-style values (#1134): numbers first, then text.
        let mut mixed = sheet_of(&HOUSES);
        assert!(mixed.sort_by_column(1));
        let got = column(&mixed, 1);
        let nums: Vec<f64> = got.iter().map_while(|v| v.parse().ok()).collect();
        assert!(
            nums.windows(2).all(|w| w[0] <= w[1]),
            "numbers ascend: {got:?}"
        );
        let rest = &got[nums.len()..];
        assert!(
            rest.iter().all(|v| v.parse::<f64>().is_err()),
            "numbers first: {got:?}"
        );
        assert!(
            rest.windows(2)
                .all(|w| w[0].to_lowercase() <= w[1].to_lowercase())
        );
        assert_eq!(got.len(), HOUSES.len(), "no row lost");
        assert!(!mixed.sort_by_column(1));
        let mut rev = column(&mixed, 1);
        rev.reverse();
        assert_eq!(rev, got);
    }

    #[test]
    fn xlsx_edits_write_back_preserving_untouched_formulas() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("book.xlsx");
        // Build a minimal valid OOXML workbook fixture: headers on row 1, data
        // below, one formula cell.
        let mut book = super::test_xlsx::new_file();
        let ws = book.sheet_mut(0).unwrap();
        ws.cell_mut((1, 1)).set_value("name");
        ws.cell_mut((2, 1)).set_value("qty");
        ws.cell_mut((1, 2)).set_value("apples");
        ws.cell_mut((2, 2)).set_value_number(3);
        ws.cell_mut((1, 3)).set_value("pears");
        ws.cell_mut((2, 3)).set_formula("SUM(B2)");
        super::test_xlsx::write(&book, &p).unwrap();

        let mut view = open_sheet_with_kind(&p, SheetKind::Xlsx).unwrap();
        let data = &mut view.sheets[0];
        assert_eq!(data.cell(0, 0), "apples");
        // Edit a plain cell and TRY to edit the formula cell.
        data.set_cell(0, 1, String::from("99"));
        data.set_cell(1, 1, String::from("7"));
        let edits = vec![(0usize, 0usize, 1usize), (0, 1, 1)];
        let report = save_xlsx_edits(&p, &view.sheets, &edits, false, false).unwrap();
        assert_eq!(report.written, 1, "the formula cell is skipped");
        assert_eq!(
            report.formula_skipped,
            vec![String::from("Sheet1!B3")],
            "skip keys are sheet-qualified (#194 review)"
        );

        // calamine re-read sees the new number; XML re-read still holds
        // the formula.
        let again = open_sheet_with_kind(&p, SheetKind::Xlsx).unwrap();
        assert_eq!(again.sheets[0].cell(0, 1), "99");
        let book2 = super::test_xlsx::read(&p).unwrap();
        let ws2 = book2.sheet_by_name("Sheet1").unwrap();
        assert!(ws2.cell((2u32, 3u32)).unwrap().is_formula());

        // Explicit consent overwrites the formula with the literal.
        let report = save_xlsx_edits(&p, &view.sheets, &edits, true, false).unwrap();
        assert_eq!(report.written, 2);
        // Booleans round-trip TYPED, not as strings (#194 review).
        let data = &mut view.sheets[0];
        data.set_cell(0, 1, String::from("true"));
        data.set_cell(1, 1, String::from("FALSE"));
        let bool_edits = vec![(0usize, 0usize, 1usize), (0, 1, 1)];
        save_xlsx_edits(&p, &view.sheets, &bool_edits, true, false).unwrap();
        let again = open_sheet_with_kind(&p, SheetKind::Xlsx).unwrap();
        assert_eq!(
            again.sheets[0].cell(0, 1),
            "true",
            "typed bool re-reads as bool"
        );
        assert_eq!(again.sheets[0].cell(1, 1), "false");
        let book3 = super::test_xlsx::read(&p).unwrap();
        let ws3 = book3.sheet_by_name("Sheet1").unwrap();
        assert!(!ws3.cell((2u32, 3u32)).unwrap().is_formula());
    }

    /// #1125: editing an `.xlsx` input cell and saving must clear stale cached
    /// `<v>` results on formula cells (across all sheets) while keeping their
    /// `<f>` formulas intact, set `fullCalcOnLoad="1"` on `<calcPr>` in
    /// `xl/workbook.xml`, and display the formula (`=SUM(...)`) instead of the
    /// stale total when reopened.
    #[test]
    fn xlsx_edit_clears_stale_formula_caches_and_sets_full_calc_on_load() {
        use std::io::Read as _;
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("budget.xlsx");
        let mut book = super::test_xlsx::new_file();
        let ws = book.sheet_mut(0).unwrap();
        ws.set_name("Budget");
        ws.cell_mut((1, 2)).set_value("Item");
        ws.cell_mut((2, 2)).set_value("Amount");
        ws.cell_mut((1, 3)).set_value("Laptops");
        ws.cell_mut((2, 3)).set_value_number(4200.0);
        ws.cell_mut((1, 4)).set_value("Cloud");
        ws.cell_mut((2, 4)).set_value_number(1850.5);
        ws.cell_mut((1, 5)).set_value("Total");
        ws.cell_mut((2, 5))
            .set_formula("SUM(B3:B4)")
            .set_formula_result_number(6050.5);
        super::test_xlsx::write(&book, &p).unwrap();

        let mut view = super::open_sheet_with_kind(&p, super::SheetKind::Xlsx).unwrap();
        assert_eq!(view.sheets[0].cell(2, 1), "6050.5");
        view.sheets[0].set_cell(0, 1, String::from("4500"));
        let report = super::save_xlsx_edits(&p, &view.sheets, &[(0, 0, 1)], false, false).unwrap();
        assert_eq!(report.written, 1);
        assert_eq!(report.cleared_formulas.len(), 1);
        assert_eq!(report.cleared_formulas[0].0, "Budget");
        assert_eq!(report.cleared_formulas[0].3, "SUM(B3:B4)");

        // 1) xl/workbook.xml has fullCalcOnLoad="1" on <calcPr>.
        let file = std::fs::File::open(&p).unwrap();
        let mut archive = zip::ZipArchive::new(file).unwrap();
        let mut wb_xml = String::new();
        archive
            .by_name("xl/workbook.xml")
            .unwrap()
            .read_to_string(&mut wb_xml)
            .unwrap();
        assert!(
            wb_xml.contains("fullCalcOnLoad=\"1\""),
            "xl/workbook.xml must carry fullCalcOnLoad=\"1\": {wb_xml}"
        );

        // 2) Formula stays intact in worksheet XML, with its stale cached result cleared.
        let book2 = super::test_xlsx::read(&p).unwrap();
        let ws2 = book2.sheet_by_name("Budget").unwrap();
        let total = ws2.cell((2u32, 5u32)).unwrap();
        assert!(total.is_formula(), "formula must be preserved");
        assert_eq!(total.formula(), "SUM(B3:B4)");
        assert!(
            total.value().is_empty(),
            "stale cached total must be cleared, got {:?}",
            total.value()
        );

        // 3) Reopening in croft surfaces the formula rather than stale 6050.5.
        let reopened = super::open_sheet_with_kind(&p, super::SheetKind::Xlsx).unwrap();
        assert_eq!(reopened.sheets[0].cell(0, 1), "4500");
        assert_eq!(reopened.sheets[0].cell(2, 1), "=SUM(B3:B4)");
    }

    /// The text of one zip member of the workbook at `path`.
    fn zip_member(path: &std::path::Path, name: &str) -> String {
        use std::io::Read as _;
        let mut archive = zip::ZipArchive::new(std::fs::File::open(path).unwrap()).unwrap();
        let mut text = String::new();
        archive
            .by_name(name)
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        text
    }

    /// #1125: a save clears the cached result of every formula, shared ones
    /// included, keeps each `<f>` as written, reports each cell's own
    /// formula, and asks for a recalculation where the workbook had no
    /// `<calcPr>`. Reopened, formulas outside the values' extent still show.
    #[test]
    fn an_xlsx_save_clears_every_formula_cache_shared_ones_included() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("shared.xlsx");
        xlsx_with(
            &p,
            r#"<row r="1"><c r="A1" t="inlineStr"><is><t>n</t></is></c><c r="B1"><f>SUM(A2:A3)</f><v>3</v></c></row><row r="2"><c r="A2"><v>1</v></c><c r="B2"><f t="shared" ref="B2:B3" si="0">A2*2</f><v>2</v></c></row><row r="3"><c r="A3"><v>2</v></c><c r="B3"><f t="shared" si="0"/><v>4</v></c><c r="C3" t="str"><f>"x"&amp;A3</f><v>x2</v></c></row>"#,
        );
        let mut view = super::open_sheet_with_kind(&p, super::SheetKind::Xlsx).unwrap();
        assert_eq!(view.sheets[0].headers, ["n", "3", ""]);
        view.sheets[0].set_cell(0, 0, String::from("5"));
        let report = super::save_xlsx_edits(&p, &view.sheets, &[(0, 0, 0)], false, false).unwrap();
        assert_eq!(report.written, 1);
        let cleared: Vec<_> = report
            .cleared_formulas
            .iter()
            .map(|(s, r, c, f)| (s.as_str(), *r, *c, f.as_str()))
            .collect();
        assert_eq!(
            cleared,
            [
                ("Sheet1", 1, 2, "SUM(A2:A3)"),
                ("Sheet1", 2, 2, "A2*2"),
                ("Sheet1", 3, 2, "A3*2"),
                ("Sheet1", 3, 3, "\"x\"&A3"),
            ]
        );

        let sheet = zip_member(&p, "xl/worksheets/sheet1.xml");
        assert_strict_xml_valid(sheet.as_bytes());
        assert!(!sheet.contains("<v>3</v>"), "{sheet}");
        assert!(
            !sheet.contains("<v>4</v>") && !sheet.contains("x2"),
            "{sheet}"
        );
        assert!(
            !sheet.contains(r#"t="str""#),
            "a cleared result keeps no type: {sheet}"
        );
        assert!(sheet.contains(r#"<f t="shared" si="0"/>"#), "{sheet}");
        assert!(
            sheet.contains("<f>&quot;x&quot;&amp;A3</f>") || sheet.contains(r#"<f>"x"&amp;A3</f>"#),
            "{sheet}"
        );
        assert!(sheet.contains("<v>5</v>"), "the edit landed: {sheet}");
        let workbook = zip_member(&p, "xl/workbook.xml");
        assert!(
            workbook.contains(r#"<calcPr fullCalcOnLoad="1"/></workbook>"#),
            "{workbook}"
        );

        let reopened = super::open_sheet_with_kind(&p, super::SheetKind::Xlsx).unwrap();
        let s = &reopened.sheets[0];
        assert_eq!(s.origin, (0, 0));
        assert_eq!(s.headers, ["n", "=SUM(A2:A3)", ""]);
        assert_eq!(s.rows, [["5", "=A2*2", ""], ["2", "=A3*2", "=\"x\"&A3"]]);
    }

    /// #1125: a formula with no cached result above, left of, below or right
    /// of every value widens the grid to reach it instead of vanishing.
    #[test]
    fn uncached_formulas_outside_the_values_widen_the_grid() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("around.xlsx");
        xlsx_with(
            &p,
            r#"<row r="1"><c r="A1"><f>B2+1</f></c></row><row r="2"><c r="B2"><v>1</v></c><c r="C2"><v>2</v></c></row><row r="4"><c r="D4"><f>C2*2</f></c></row>"#,
        );
        let view = super::open_sheet(&p).unwrap();
        let s = &view.sheets[0];
        assert_eq!(s.origin, (0, 0));
        assert_eq!(s.headers, ["=B2+1", "", "", ""]);
        assert_eq!(
            s.rows,
            [["", "1", "2", ""], ["", "", "", ""], ["", "", "", "=C2*2"],]
        );
        assert_eq!(s.col_count(), 4);
    }

    /// #1125 (review): formulas count toward the cell budget like values, so
    /// two at opposite corners are refused before any grid is built for them.
    #[test]
    fn an_xlsx_with_uncached_formulas_at_opposite_corners_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("corner-formulas.xlsx");
        xlsx_with(
            &p,
            r#"<row r="1"><c r="A1"><f>1+1</f></c></row><row r="1048576"><c r="XFD1048576"><f>2+2</f></c></row>"#,
        );
        let Err(err) = super::open_sheet(&p) else {
            panic!("must be refused");
        };
        let err = err.to_string();
        assert!(err.contains("too large"), "{err}");
    }

    /// #1125: a shared formula's index is only a key: one far past any real
    /// group allocates nothing, and the group's cells still expand.
    #[test]
    fn a_huge_shared_formula_index_opens_and_expands() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("si.xlsx");
        xlsx_with(
            &p,
            r#"<row r="1"><c r="A1"><v>1</v></c><c r="B1"><f t="shared" ref="B1:B2" si="4000000000">A1*3</f></c></row><row r="2"><c r="A2"><v>2</v></c><c r="B2"><f t="shared" si="4000000000"/></c></row>"#,
        );
        let view = super::open_sheet(&p).unwrap();
        let s = &view.sheets[0];
        assert_eq!(s.headers, ["1", "=A1*3"]);
        assert_eq!(s.rows, [["2", "=A2*3"]]);
    }

    /// #1125: `fullCalcOnLoad="1"` joins an existing `<calcPr>` (replacing
    /// any other value of it), or a new one goes where the schema orders it,
    /// under the root's own prefix.
    #[test]
    fn full_calc_on_load_is_set_once_and_in_schema_order() {
        let patch = |xml: &str| {
            String::from_utf8(super::ensure_workbook_full_calc_on_load(xml.as_bytes()).unwrap())
                .unwrap()
        };
        assert_eq!(
            patch(r#"<workbook><sheets/><calcPr calcId="191029"/></workbook>"#),
            r#"<workbook><sheets/><calcPr calcId="191029" fullCalcOnLoad="1"/></workbook>"#
        );
        assert_eq!(
            patch(r#"<workbook><calcPr fullCalcOnLoad="0" calcId="1"></calcPr></workbook>"#),
            r#"<workbook><calcPr calcId="1" fullCalcOnLoad="1"></calcPr></workbook>"#
        );
        assert_eq!(
            patch(r#"<workbook><sheets/><definedNames/><pivotCaches/><extLst/></workbook>"#),
            r#"<workbook><sheets/><definedNames/><calcPr fullCalcOnLoad="1"/><pivotCaches/><extLst/></workbook>"#
        );
        assert_eq!(
            patch(r#"<x:workbook xmlns:x="urn:x"><x:sheets><x:sheet/></x:sheets></x:workbook>"#),
            r#"<x:workbook xmlns:x="urn:x"><x:sheets><x:sheet/></x:sheets><x:calcPr fullCalcOnLoad="1"/></x:workbook>"#
        );
    }

    /// #1125 (review): a batch of cell updates, header row included, bumps
    /// the revision once and lays the columns out for the new text.
    #[test]
    fn set_cells_updates_header_and_body_in_one_revision() {
        let mut s = super::sheet_data_from_parts(
            String::from("S"),
            vec![String::from("a"), String::from("1")],
            vec![vec![String::from("b"), String::from("2")]],
        );
        let before = s.revision;
        s.set_cells(vec![
            (None, 1, String::from("=SUM(B2:B9999)")),
            (Some(0), 1, String::from("=B1")),
            (Some(5), 0, String::from("outside")),
            (Some(0), 7, String::from("outside")),
        ]);
        assert_eq!(s.revision, before + 1);
        assert_eq!(s.headers, ["a", "=SUM(B2:B9999)"]);
        assert_eq!(s.rows, [["b", "=B1"]]);
        assert!(s.col_widths[1] as usize >= "=SUM(B2:B9999)".len());
    }

    /// Strict XML well-formedness check (matching start/end tags, including prefixes).
    fn assert_strict_xml_valid(xml: &[u8]) {
        let mut reader = quick_xml::Reader::from_reader(xml);
        let mut buf = Vec::new();
        loop {
            match reader.read_event_into(&mut buf) {
                Ok(quick_xml::events::Event::Eof) => break,
                Ok(_) => {}
                Err(e) => panic!("invalid XML: {e}\n{}", String::from_utf8_lossy(xml)),
            }
            buf.clear();
        }
    }

    /// Prefixed OOXML worksheets (`<x:worksheet xmlns:x="...">`), including
    /// self-closing `<x:row/>` and `<x:sheetData/>`, must keep their `x:`
    /// prefix on every generated tag and closing tag so strict XML parsers
    /// and Excel keep the edited cells in the spreadsheetml namespace.
    #[test]
    fn xlsx_patch_preserves_xml_namespace_prefix() {
        // 1. Editing both an existing prefixed cell and a self-closing `<x:row r="2"/>`
        //    plus inserting a brand-new row (`r="4"`).
        let xml = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<x:worksheet xmlns:x="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <x:sheetData>
    <x:row r="1"><x:c r="A1" t="inlineStr"><x:is><x:t>ColA</x:t></x:is></x:c></x:row>
    <x:row r="2"/>
    <x:row r="3"><x:c r="A3" t="inlineStr"><x:is><x:t>Old</x:t></x:is></x:c></x:row>
  </x:sheetData>
</x:worksheet>"#;
        let mut edits = BTreeMap::new();
        edits.insert(
            2,
            BTreeMap::from([(1, XlsxCellValue::Literal(String::from("Filled")))]),
        );
        edits.insert(
            3,
            BTreeMap::from([(1, XlsxCellValue::Literal(String::from("42")))]),
        );
        edits.insert(
            4,
            BTreeMap::from([(1, XlsxCellValue::Literal(String::from("true")))]),
        );

        let patch =
            patch_worksheet_xml(xml, "Sheet1", edits, false, &mut FormulaBudget::new()).unwrap();
        assert_eq!(patch.written, 3);
        assert!(patch.formula_skipped.is_empty());
        assert_strict_xml_valid(&patch.xml);
        let out_str = String::from_utf8(patch.xml).unwrap();
        assert!(out_str.contains("<x:row r=\"2\"><x:c r=\"A2\" t=\"inlineStr\"><x:is><x:t>Filled</x:t></x:is></x:c></x:row>"), "{out_str}");
        assert!(
            out_str.contains("<x:c r=\"A3\"><x:v>42</x:v></x:c>"),
            "{out_str}"
        );
        assert!(
            out_str.contains("<x:row r=\"4\"><x:c r=\"A4\" t=\"b\"><x:v>1</x:v></x:c></x:row>"),
            "{out_str}"
        );
        assert!(!out_str.contains("<c "), "no unprefixed <c>: {out_str}");
        assert!(
            !out_str.contains("</row>"),
            "no unprefixed </row>: {out_str}"
        );

        // 2. Self-closing `<x:sheetData/>` must close with `</x:sheetData>`.
        let empty_sd = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<x:worksheet xmlns:x="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><x:sheetData/></x:worksheet>"#;
        let mut sd_edits = BTreeMap::new();
        sd_edits.insert(
            1,
            BTreeMap::from([(1, XlsxCellValue::Literal(String::from("Hi")))]),
        );
        let patch2 = patch_worksheet_xml(
            empty_sd,
            "Sheet1",
            sd_edits,
            false,
            &mut FormulaBudget::new(),
        )
        .unwrap();
        assert_eq!(patch2.written, 1);
        assert_strict_xml_valid(&patch2.xml);
        let out2_str = String::from_utf8(patch2.xml).unwrap();
        assert!(out2_str.contains("</x:sheetData>"), "{out2_str}");
        assert!(
            out2_str.contains("<x:row r=\"1\"><x:c r=\"A1\""),
            "{out2_str}"
        );
    }

    /// OOXML allows `<c>` elements to omit the `r` attribute, assigning columns
    /// sequentially from the previous cell (ECMA-376 §18.3.1.4). Patching must
    /// replace such cells in place rather than appending duplicate `<c>` nodes
    /// out of order, while preserving styles and formula protection.
    #[test]
    fn xlsx_patch_handles_cells_without_r_attribute() {
        let xml = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <sheetData>
    <row r="1"><c t="inlineStr"><is><t>Name</t></is></c><c t="inlineStr"><is><t>Val</t></is></c><c t="inlineStr"><is><t>Formula</t></is></c></row>
    <row r="2"><c s="3" t="inlineStr"><is><t>Alice</t></is></c><c><v>10</v></c><c><f>B2*2</f><v>20</v></c><c s="4"/></row>
  </sheetData>
</worksheet>"#;
        let mut edits = BTreeMap::new();
        edits.insert(
            2,
            BTreeMap::from([
                (1, XlsxCellValue::Literal(String::from("Bob"))),
                (3, XlsxCellValue::Literal(String::from("99"))),
                (4, XlsxCellValue::Literal(String::from("filled"))),
            ]),
        );

        let patch =
            patch_worksheet_xml(xml, "Sheet1", edits, false, &mut FormulaBudget::new()).unwrap();
        assert_eq!(patch.written, 2, "A2 and D2 written; formula C2 skipped");
        assert_eq!(patch.formula_skipped, vec![String::from("Sheet1!C2")]);
        assert!(!patch.formula_overwritten);
        assert_strict_xml_valid(&patch.xml);
        let out_str = String::from_utf8(patch.xml).unwrap();
        assert!(
            !out_str.contains("Alice"),
            "old implicit-ref A2 must be replaced in place: {out_str}"
        );
        assert!(
            out_str.contains(
                "<c r=\"A2\" s=\"3\" t=\"inlineStr\"><is><t>Bob</t></is></c><c><v>10</v></c><c><f>B2*2</f><v>20</v></c><c r=\"D2\" s=\"4\" t=\"inlineStr\"><is><t>filled</t></is></c>"
            ),
            "exact in-place replacement in column order preserving styles: {out_str}"
        );
    }

    /// Overwriting a formula cell must drop stale `xl/calcChain.xml` and its
    /// manifest/relationship links so Excel does not flag a repair error;
    /// non-formula edits leave `xl/calcChain.xml` untouched.
    #[test]
    fn xlsx_formula_overwrite_drops_stale_calc_chain() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("with_calc_chain.xlsx");
        zip_of(
            &p,
            &[
                (
                    "[Content_Types].xml",
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>
  <Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
  <Override PartName="/xl/calcChain.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.calcChain+xml"/>
</Types>"#,
                ),
                (
                    "_rels/.rels",
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>
</Relationships>"#,
                ),
                (
                    "xl/workbook.xml",
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets>
</workbook>"#,
                ),
                (
                    "xl/_rels/workbook.xml.rels",
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/calcChain" Target="calcChain.xml"/>
</Relationships>"#,
                ),
                (
                    "xl/calcChain.xml",
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<calcChain xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><c r="B2" i="1"/></calcChain>"#,
                ),
                (
                    "xl/worksheets/sheet1.xml",
                    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <sheetData>
    <row r="1"><c r="A1" t="inlineStr"><is><t>Val</t></is></c><c r="B1" t="inlineStr"><is><t>Double</t></is></c></row>
    <row r="2"><c r="A2"><v>5</v></c><c r="B2"><f>A2*2</f><v>10</v></c></row>
  </sheetData>
</worksheet>"#,
                ),
            ],
        );

        // 1. Editing only plain cell A2 keeps xl/calcChain.xml intact.
        let mut view = open_sheet_with_kind(&p, SheetKind::Xlsx).unwrap();
        view.sheets[0].set_cell(0, 0, String::from("7"));
        save_xlsx_edits(&p, &view.sheets, &[(0, 0, 0)], false, false).unwrap();
        {
            let mut z = zip::ZipArchive::new(std::fs::File::open(&p).unwrap()).unwrap();
            assert!(
                z.by_name("xl/calcChain.xml").is_ok(),
                "non-formula edit preserves calcChain.xml"
            );
        }

        // 2. Overwriting formula cell B2 drops xl/calcChain.xml and cleans its
        //    [Content_Types].xml override and workbook.xml.rels relationship.
        view.sheets[0].set_cell(0, 1, String::from("14"));
        save_xlsx_edits(&p, &view.sheets, &[(0, 0, 1)], true, false).unwrap();
        {
            let mut z = zip::ZipArchive::new(std::fs::File::open(&p).unwrap()).unwrap();
            assert!(
                z.by_name("xl/calcChain.xml").is_err(),
                "stale calcChain.xml must be omitted after formula overwrite"
            );
            let mut rels = String::new();
            z.by_name("xl/_rels/workbook.xml.rels")
                .unwrap()
                .read_to_string(&mut rels)
                .unwrap();
            assert_strict_xml_valid(rels.as_bytes());
            assert!(!rels.contains("calcChain"), "rels cleaned: {rels}");
            assert!(rels.contains("worksheets/sheet1.xml"), "{rels}");

            let mut ct = String::new();
            z.by_name("[Content_Types].xml")
                .unwrap()
                .read_to_string(&mut ct)
                .unwrap();
            assert_strict_xml_valid(ct.as_bytes());
            assert!(!ct.contains("calcChain"), "content types cleaned: {ct}");
            assert!(ct.contains("/xl/worksheets/sheet1.xml"), "{ct}");
        }
        // Workbook still opens cleanly in both calamine and raw OOXML reader.
        let reopened = open_sheet_with_kind(&p, SheetKind::Xlsx).unwrap();
        assert_eq!(reopened.sheets[0].cell(0, 0), "7");
        assert_eq!(reopened.sheets[0].cell(0, 1), "14");
        let book = super::test_xlsx::read(&p).unwrap();
        assert_eq!(
            book.sheet_by_name("Sheet1")
                .unwrap()
                .cell((2u32, 2u32))
                .unwrap()
                .value(),
            "14"
        );
    }

    /// CSV parsing handles headers, quoted commas/newlines, ragged rows, column
    /// width clamping, and empty inputs.
    #[test]
    fn parse_delimited_handles_headers_quoting_ragged_rows_widths_and_empty() {
        let basic =
            parse_delimited(b"name,age,city\nAlice,30,NYC\nBob,25,SFO\n", b',', "Sheet1").unwrap();
        assert_eq!(basic.headers, vec!["name", "age", "city"]);
        assert_eq!(basic.rows.len(), 2);
        assert_eq!(basic.rows[0], vec!["Alice", "30", "NYC"]);
        assert_eq!(basic.col_widths.len(), 3);
        assert!(basic.col_widths[0] >= "Alice".len() as u16);

        // Quoted fields with embedded commas and newlines round-trip cleanly.
        let quoted = parse_delimited(b"a,b\n\"x,y\",\"two\nlines\"\n", b',', "S").unwrap();
        assert_eq!(
            quoted.rows,
            vec![vec!["x,y".to_string(), "two\nlines".to_string()]]
        );
        assert_eq!(
            serialize_delimited(&quoted, b',', false, b""),
            b"a,b\n\"x,y\",\"two\nlines\"\n".to_vec()
        );

        // Flexible mode tolerates ragged short rows.
        let ragged = parse_delimited(b"a,b,c\nshort\nx,y,z\n", b',', "Sheet1").unwrap();
        assert_eq!(ragged.rows, vec![vec!["short"], vec!["x", "y", "z"]]);

        // Column widths clamp to MAX_COL_DISPLAY_W.
        let wide_csv = format!("a,b\n{},2\n", "x".repeat(200));
        let wide = parse_delimited(wide_csv.as_bytes(), b',', "Sheet1").unwrap();
        assert_eq!(wide.col_widths[0], MAX_COL_DISPLAY_W);

        // Empty CSV produces an empty sheet.
        let empty = parse_delimited(b"", b',', "Sheet1").unwrap();
        assert!(empty.headers.is_empty());
        assert!(empty.rows.is_empty());
        assert!(empty.col_widths.is_empty());
    }

    /// Cell edits, row/column insertions and deletions, and growing an empty
    /// sheet keep headers, widths, and round-trip serialization consistent (#193).
    #[test]
    fn sheet_row_col_and_cell_edits_keep_structure_and_round_trip() {
        let mut ragged = parse_delimited(b"a,b,c\n1,2\n", b',', "S").unwrap();
        ragged.set_cell(0, 2, String::from("x,y"));
        assert_eq!(ragged.cell(0, 2), "x,y", "short row grew to hold the cell");
        assert_eq!(
            String::from_utf8(serialize_delimited(&ragged, b',', false, b"")).unwrap(),
            "a,b,c\n1,2,\"x,y\"\n",
            "delimiter-bearing cells are quoted, header row survives"
        );

        let mut d = parse_delimited(b"a,b\n1,2\n3,4\n", b',', "S").unwrap();
        d.insert_row(1);
        assert_eq!(d.rows.len(), 3);
        assert_eq!(d.cell(1, 0), "");
        assert!(d.delete_row(1));
        d.insert_col(1);
        assert_eq!(d.headers, vec!["a", "", "b"]);
        assert_eq!(d.cell(0, 2), "2");
        assert_eq!(d.col_count(), 3);
        assert!(d.delete_col(1));
        assert_eq!(d.headers, vec!["a", "b"]);
        assert_eq!(d.cell(1, 1), "4");
        assert!(!d.delete_col(9), "out of range refuses");
        assert_eq!(
            String::from_utf8(serialize_delimited(&d, b',', false, b"")).unwrap(),
            "a,b\n1,2\n3,4\n"
        );

        // #193 review: on an empty sheet, insert col + row, edit, save, reopen
        // without the body row being swallowed as the header.
        let mut empty = parse_delimited(b"", b',', "S").unwrap();
        empty.insert_col(0);
        assert_eq!(empty.headers, vec![String::new()], "the header cell exists");
        empty.insert_row(0);
        empty.set_cell(0, 0, String::from("v"));
        let out = serialize_delimited(&empty, b',', false, b"");
        let again = parse_delimited(&out, b',', "S").unwrap();
        assert_eq!(again.rows.len(), 1, "the body row survives the reopen");
        assert_eq!(again.cell(0, 0), "v");
    }

    /// Blank lines, leading blank lines before headers, and CRLF endings
    /// survive delimited round-trip saves.
    #[test]
    fn delimited_blank_lines_and_crlf_round_trip() {
        let src = b"name\nann\n\nbob\n\n\n\"x\ny\"\n";
        let d = parse_delimited(src, b',', "S").unwrap();
        assert_eq!(d.rows.len(), 6, "{:?}", d.rows);
        let out = serialize_delimited(&d, b',', false, b"");
        assert_eq!(out, src.to_vec(), "{}", String::from_utf8_lossy(&out));

        let lead = parse_delimited(b"\n\nh\n1\n", b',', "S").unwrap();
        assert_eq!(lead.headers, vec!["h"]);

        let crlf = b"a,b\r\n1,2\r\n\r\n3,4\r\n";
        let d = parse_delimited(crlf, b',', "S").unwrap();
        assert_eq!(serialize_delimited(&d, b',', true, b""), crlf.to_vec());
    }

    /// The #1136 repro: TSV as `psql`, `mysql -B` and `cut` write it, with
    /// `"` as a plain character.
    const PRODUCTS_TSV: &[u8] = b"sku\tname\tsize\tqty\nA1\tDeluxe widget\t5\"\t10\nA2\t\"Pro\" ruler\t12in\t4\nA3\t\"12 inch ruler\t12in\t7\nA4\tnut\tM6\t100\nA5\tbolt\tM6\t50\n";

    /// TSV treats quotes as plain characters, rewrites only edited cells, and
    /// round-trips plain/blank rows byte-for-byte (#1136).
    #[test]
    fn tsv_treats_quotes_as_plain_text_and_round_trips_edits() {
        let mut d = parse_delimited(PRODUCTS_TSV, b'\t', "S").unwrap();
        let skus: Vec<&str> = d.rows.iter().map(|r| r[0].as_str()).collect();
        assert_eq!(skus, vec!["A1", "A2", "A3", "A4", "A5"]);
        assert_eq!(d.cell(1, 1), "\"Pro\" ruler");
        assert_eq!(d.cell(2, 1), "\"12 inch ruler");

        d.set_cell(0, 3, String::from("12"));
        let out = serialize_delimited(&d, b'\t', false, b"");
        let want = String::from_utf8(PRODUCTS_TSV.to_vec())
            .unwrap()
            .replacen("5\"\t10", "5\"\t12", 1);
        assert_eq!(String::from_utf8(out).unwrap(), want);

        let plain = b"h1\th2\n1\t2\n\n3\t\n";
        let d = parse_delimited(plain, b'\t', "S").unwrap();
        assert_eq!(serialize_delimited(&d, b'\t', false, b""), plain.to_vec());
    }

    /// #1375: the repro, R `write.csv` / Python `QUOTE_ALL` style.
    const QUOTED_CSV: &[u8] = b"\"id\",\"name\",\"city\",\"score\"\n\"1\",\"Ada\",\"London\",\"91\"\n\"2\",\"Grace\",\"New York\",\"88\"\n\"3\",\"Linus\",\"Helsinki\",\"79\"\n";

    fn changed_lines(before: &[u8], after: &[u8]) -> Vec<(usize, String)> {
        let before = String::from_utf8_lossy(before);
        let after = String::from_utf8_lossy(after);
        let (b, a): (Vec<&str>, Vec<&str>) = (before.lines().collect(), after.lines().collect());
        assert_eq!(b.len(), a.len(), "line count changed:\n{after}");
        a.iter()
            .zip(&b)
            .enumerate()
            .filter(|(_, (a, b))| a != b)
            .map(|(i, (a, _))| (i, a.to_string()))
            .collect()
    }

    /// CSV saves preserve QUOTE_ALL, QUOTE_NONNUMERIC, minimal, and mixed
    /// quoting styles across edits, row insertions, sorts, and UTF-8 BOMs (#1375).
    #[test]
    fn csv_save_preserves_quoting_style_on_edits_inserts_and_sorts() {
        // QUOTE_ALL edit changes only that line and keeps quotes.
        let mut d = parse_delimited(QUOTED_CSV, b',', "S").unwrap();
        d.set_cell(0, 3, String::from("95"));
        let out = serialize_delimited(&d, b',', false, QUOTED_CSV);
        assert_eq!(
            changed_lines(QUOTED_CSV, &out),
            vec![(1, String::from("\"1\",\"Ada\",\"London\",\"95\""))]
        );

        // QUOTE_NONNUMERIC keeps numbers bare and text quoted.
        let nonnum = b"\"id\",\"name\",\"score\"\n1,\"Ada\",91\n2,\"Grace\",88.5\n";
        let mut d = parse_delimited(nonnum, b',', "S").unwrap();
        d.set_cell(1, 1, String::from("Grace H"));
        let out = serialize_delimited(&d, b',', false, nonnum);
        assert_eq!(
            changed_lines(nonnum, &out),
            vec![(2, String::from("2,\"Grace H\",88.5"))]
        );

        // Row inserted into QUOTE_ALL is quoted, including empty cells.
        let mut d = parse_delimited(QUOTED_CSV, b',', "S").unwrap();
        d.insert_row(3);
        d.set_cell(3, 1, String::from("Ken"));
        let out = String::from_utf8(serialize_delimited(&d, b',', false, QUOTED_CSV)).unwrap();
        assert!(
            out.starts_with(std::str::from_utf8(QUOTED_CSV).unwrap()),
            "{out}"
        );
        assert!(out.ends_with("\"\",\"Ken\",\"\",\"\"\n"), "{out}");

        // Sorted rows keep their original bytes.
        let mut d = parse_delimited(QUOTED_CSV, b',', "S").unwrap();
        d.sort_by_column(3);
        let out = String::from_utf8(serialize_delimited(&d, b',', false, QUOTED_CSV)).unwrap();
        assert_eq!(
            out,
            "\"id\",\"name\",\"city\",\"score\"\n\"3\",\"Linus\",\"Helsinki\",\"79\"\n\"2\",\"Grace\",\"New York\",\"88\"\n\"1\",\"Ada\",\"London\",\"91\"\n"
        );

        // Unquoted CSV quotes only cells that require it.
        let unquoted = b"id,name,city\n1,Ada,London\n2,Grace,Paris\n";
        let mut d = parse_delimited(unquoted, b',', "S").unwrap();
        d.set_cell(0, 2, String::from("London, UK"));
        assert_eq!(
            String::from_utf8(serialize_delimited(&d, b',', false, unquoted)).unwrap(),
            "id,name,city\n1,Ada,\"London, UK\"\n2,Grace,Paris\n"
        );

        // Mixed quoting (R bare NA) preserves untouched lines and quotes edits minimally.
        let mixed = b"\"id\",\"name\",\"score\"\n1,\"Ada\",NA\n2,\"Grace\",88\n";
        let mut d = parse_delimited(mixed, b',', "S").unwrap();
        d.set_cell(1, 2, String::from("90"));
        let out = serialize_delimited(&d, b',', false, mixed);
        assert_eq!(
            changed_lines(mixed, &out),
            vec![(2, String::from("2,Grace,90"))]
        );

        // UTF-8 BOM before a QUOTE_ALL header does not hide QUOTE_ALL detection.
        let mut bom = b"\xEF\xBB\xBF".to_vec();
        bom.extend_from_slice(QUOTED_CSV);
        let mut d = parse_delimited(&bom, b',', "S").unwrap();
        d.set_cell(0, 3, String::from("95"));
        let out = serialize_delimited(&d, b',', false, &bom);
        assert!(out.starts_with(&bom[..3]), "the BOM stays");
        assert_eq!(
            changed_lines(&bom, &out),
            vec![(1, String::from("\"1\",\"Ada\",\"London\",\"95\""))]
        );
    }

    /// Untouched CSV rows keep their exact original bytes, spacing, quoting,
    /// per-record line endings, and CRLF detection across quoted newlines (#1375).
    #[test]
    fn csv_save_preserves_untouched_bytes_and_line_endings() {
        let spaced = b"\"a\" ,b\r\n\"1\",2\r\n";
        let d = parse_delimited(spaced, b',', "S").unwrap();
        assert_eq!(serialize_delimited(&d, b',', true, spaced), spaced.to_vec());

        // Of two equal rows written differently, the untouched one keeps its bytes.
        let equal = b"h\n\"x\"\nx\n";
        let mut d = parse_delimited(equal, b',', "S").unwrap();
        d.set_cell(0, 0, String::from("y"));
        assert_eq!(
            String::from_utf8(serialize_delimited(&d, b',', false, equal)).unwrap(),
            "h\ny\nx\n"
        );

        // Missing final newline and mixed per-record line endings survive.
        let no_eof = b"h\na\nb";
        let mut d = parse_delimited(no_eof, b',', "S").unwrap();
        d.set_cell(0, 0, String::from("z"));
        assert_eq!(
            String::from_utf8(serialize_delimited(&d, b',', false, no_eof)).unwrap(),
            "h\nz\nb"
        );
        let mixed_eol = b"h\r\na\nb\r\n";
        let mut d = parse_delimited(mixed_eol, b',', "S").unwrap();
        d.set_cell(1, 0, String::from("c"));
        assert_eq!(
            String::from_utf8(serialize_delimited(&d, b',', true, mixed_eol)).unwrap(),
            "h\r\na\nc\r\n"
        );

        // A quoted LF inside the first field must not override CRLF record endings.
        let quoted_lf = b"\"first\nsecond\",b\r\n1,2\r\n";
        let mut d = parse_delimited(quoted_lf, b',', "S").unwrap();
        d.set_cell(0, 0, String::from("3"));
        assert_eq!(
            String::from_utf8(serialize_delimited(&d, b',', false, quoted_lf)).unwrap(),
            "\"first\nsecond\",b\r\n3,2\r\n"
        );
    }

    #[test]
    fn excel_datetime_formats_dates_times_datetimes_durations_and_1904_epoch() {
        use calamine::{Data, ExcelDateTime, ExcelDateTimeType};

        // 1900 epoch: date-only, datetime, datetime with seconds, time-only, midnight.
        let date = ExcelDateTime::new(46266.0, ExcelDateTimeType::DateTime, false);
        assert_eq!(format_cell(&Data::DateTime(date)), "2026-09-01");

        let dt = ExcelDateTime::new(46268.73958333334, ExcelDateTimeType::DateTime, false);
        assert_eq!(format_cell(&Data::DateTime(dt)), "2026-09-03 17:45");

        let dt_secs = ExcelDateTime::new(46268.73975694444, ExcelDateTimeType::DateTime, false);
        assert_eq!(format_cell(&Data::DateTime(dt_secs)), "2026-09-03 17:45:15");

        let time = ExcelDateTime::new(0.3958333333333333, ExcelDateTimeType::DateTime, false);
        assert_eq!(format_cell(&Data::DateTime(time)), "09:30");

        let midnight = ExcelDateTime::new(0.0, ExcelDateTimeType::DateTime, false);
        assert_eq!(format_cell(&Data::DateTime(midnight)), "00:00");

        // Duration (`[h]:mm:ss`): positive > 24h and negative.
        let dur = ExcelDateTime::new(1.5, ExcelDateTimeType::TimeDelta, false);
        assert_eq!(format_cell(&Data::DateTime(dur)), "36:00:00");
        let neg_dur = ExcelDateTime::new(-0.25, ExcelDateTimeType::TimeDelta, false);
        assert_eq!(format_cell(&Data::DateTime(neg_dur)), "-6:00:00");

        // 1904 epoch: serial 44804 is 2026-09-01, serial 0 is 1904-01-01, fractional is time.
        let date_1904 = ExcelDateTime::new(44804.0, ExcelDateTimeType::DateTime, true);
        assert_eq!(format_cell(&Data::DateTime(date_1904)), "2026-09-01");
        let epoch_1904 = ExcelDateTime::new(0.0, ExcelDateTimeType::DateTime, true);
        assert_eq!(format_cell(&Data::DateTime(epoch_1904)), "1904-01-01");
        let time_1904 = ExcelDateTime::new(0.3958333333333333, ExcelDateTimeType::DateTime, true);
        assert_eq!(format_cell(&Data::DateTime(time_1904)), "09:30");
    }

    /// A one-row "Report" workbook (#1004): an order number, then a date
    /// (`date_serial`), a time, a datetime, euros, 0%, 0.00% and dollars.
    fn formatted_report_xlsx(
        dir: &Path,
        name: &str,
        date1904: bool,
        date_serial: &str,
    ) -> std::path::PathBuf {
        formatted_report_with_grid(dir, name, date1904, date_serial, None)
    }

    #[test]
    fn xlsx_data_table_invalidates_only_its_results() {
        let xml = br#"<worksheet><sheetData><row r="2"><c r="B2"><v>41</v></c><c r="C2"><f t="dataTable" ref="$C$2:$D$3" r1="B2"/><v>4</v></c><c r="D2"><v>6</v></c></row><row r="3"><c r="B3"><v>42</v></c><c r="C3"><v>8</v></c><c r="D3"><v>10</v></c></row><row r="4"><c r="C4"><v>12</v></c></row></sheetData></worksheet>"#;
        let (saved, cleared) = clear_formula_caches(xml, "Report", &mut FormulaBudget::new())
            .unwrap()
            .unwrap();
        let xml = String::from_utf8(saved).unwrap();
        assert!(xml.contains(r#"t="dataTable""#));
        assert_eq!(
            cleared
                .iter()
                .map(|(_, r, c, _)| (*r, *c))
                .collect::<Vec<_>>(),
            [(2, 3), (2, 4), (3, 3), (3, 4)]
        );
        assert_eq!(xml.matches("<v>").count(), 3);
        for n in [41, 42, 12] {
            assert!(xml.contains(&format!("<v>{n}</v>")));
        }
    }

    #[test]
    fn xlsx_grid_budget_counts_formula_ranges_across_sheets() {
        let mut remaining = MAX_SHEET_CELLS;
        let extent = streamed_extent(Some([0, 0, 999, 5999]), || Ok::<_, ()>(None)).unwrap();
        assert_eq!(extent, (1000, 6000));
        reserve_xlsx_grid(&mut remaining, "A", extent).unwrap();
        assert!(is_size_refusal(
            &reserve_xlsx_grid(&mut remaining, "B", extent).unwrap_err()
        ));
        assert_eq!(remaining, 4_000_000);
        reserve_xlsx_grid(&mut remaining, "C", (1000, 4000)).unwrap();
        assert_eq!(remaining, 0);
    }

    #[test]
    fn xlsx_disjoint_ranges_expire_and_leave_gaps_untouched() {
        let xml = br#"<worksheet><sheetData>
        <row r="1"><c r="A1"><f t="array" ref="A1:B2">1</f><v>1</v></c><c r="D1"><f t="dataTable" ref="D1:D3"/><v>2</v></c></row>
        <row r="2"><c r="B2"><v>3</v></c><c r="C2"><v>4</v></c><c r="D2"><v>5</v></c></row>
        <row r="3"><c r="A3"><v>6</v></c><c r="B3"><v>7</v></c><c r="D3"><v>8</v></c></row>
        <row r="4"><c r="D4"><v>9</v></c></row></sheetData></worksheet>"#;
        let (_, cleared) = clear_formula_caches(xml, "Report", &mut FormulaBudget::new())
            .unwrap()
            .unwrap();
        assert_eq!(
            cleared
                .iter()
                .map(|(_, r, c, _)| (*r, *c))
                .collect::<Vec<_>>(),
            [(1, 1), (1, 4), (2, 2), (2, 4), (3, 4)]
        );
    }

    #[test]
    fn xlsx_empty_result_ranges_count_towards_the_grid_limit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wide.xlsx");
        for kind in ["array", "dataTable"] {
            xlsx_with(
                &path,
                &format!(
                    r#"<row r="1"><c r="A1"><f t="{kind}" ref="A1:XFD1048576">1</f></c></row>"#
                ),
            );
            assert!(open_sheet(&path).is_err());
        }
    }

    #[test]
    fn xlsx_shared_formulas_respect_one_budget_per_workbook_before_writing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shared.xlsx");
        let cells = r#"<row r="1"><c r="A1"><v>1</v></c></row><row r="2"><c r="A2"><v>3</v></c><c r="B2"><f t="shared" ref="B2:B4" si="1">A2+A2+A2+A2+A2</f></c></row><row r="3"><c r="B3"><f t="shared" si="1"/></c></row><row r="4"><c r="B4"><f t="shared" si="1"/></c></row>"#;
        xlsx_with(&path, cells);
        assert!(matches!(
            read_calamine_workbook(&path, SheetKind::Xlsx, &mut FormulaBudget(90)),
            Err(WorkbookError::TooLarge(_))
        ));
        xlsx_with(
            &path,
            &cells
                .replace("</f>", "</f><v>15</v>")
                .replace(r#"si="1"/>"#, r#"si="1"/><v>15</v>"#),
        );
        let mut view = open_sheet(&path).unwrap();
        view.sheets[0].set_cell(0, 0, String::from("8"));
        view.cell_edits.push((0, 0, 0));
        let original = std::fs::read(&path).unwrap();
        let err = save_xlsx_snapshot(
            &path,
            &view.sheets,
            &view.cell_edits,
            false,
            false,
            &original,
            &mut FormulaBudget(130),
        )
        .err()
        .unwrap();
        assert!(err.contains("formula memory limit"), "{err}");
        assert_eq!(std::fs::read(&path).unwrap(), original);
        assert_eq!(view.cell_edits, [(0, 0, 0)]);
    }

    #[test]
    fn xlsx_manual_calculation_is_detected_and_preserved() {
        let xml = br#"<workbook><calcPr calcMode="manual"/></workbook>"#;
        assert!(workbook_manual_calculation(xml).unwrap());
        let patched = ensure_workbook_full_calc_on_load(xml).unwrap();
        assert!(workbook_manual_calculation(&patched).unwrap());
        assert!(
            !workbook_manual_calculation(br#"<workbook><calcPr calcMode="auto"/></workbook>"#)
                .unwrap()
        );
    }

    #[test]
    fn xlsx_array_followers_lose_cached_results_but_not_neighboring_values() {
        let xml = br#"<worksheet><sheetData><row r="2"><c r="C2"><f t="array" ref="C2:D3">A2:B3*2</f><v>4</v></c><c r="D2"><v>6</v></c></row><row r="3"><c r="B3"><v>42</v></c><c r="C3"><v>8</v></c><c r="D3"><v>10</v></c></row><row r="4"><c r="C4"><v>12</v></c></row></sheetData></worksheet>"#;
        let (saved, cleared) = clear_formula_caches(xml, "Report", &mut FormulaBudget::new())
            .unwrap()
            .unwrap();
        assert_eq!(
            cleared
                .iter()
                .map(|(_, r, c, _)| (*r, *c))
                .collect::<Vec<_>>(),
            [(2, 3), (2, 4), (3, 3), (3, 4)]
        );
        let saved = String::from_utf8(saved).unwrap();
        assert!(saved.contains("A2:B3*2"));
        assert!(saved.contains("<v>42</v>"));
        assert!(saved.contains("<v>12</v>"));
        assert_eq!(saved.matches("<v>").count(), 2);
    }

    #[test]
    fn an_uncached_formula_shifts_the_raw_number_with_its_display() {
        let dir = tempfile::tempdir().unwrap();
        let p = formatted_report_with_grid(
            dir.path(),
            "shift.xlsx",
            false,
            "",
            Some(
                r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>
            <row r="1"><c r="A1"><f>B2+1</f></c></row>
            <row r="2"><c r="B2" s="5"><v>0.21</v></c></row>
            </sheetData></worksheet>"#,
            ),
        );
        let mut view = open_sheet(&p).unwrap();
        let data = &mut view.sheets[0];
        assert_eq!(data.headers[0], "=B2+1");
        assert_eq!(data.cell(0, 1), "21%");
        assert_eq!(data.cell_value(0, 1), "0.21");
        data.set_cells(vec![(Some(0), 1, "=B3+1".into())]);
        assert_eq!(data.cell_value(0, 1), "=B3+1");
    }

    #[test]
    fn xlsx_preview_formats_dates_times_percents_currency_and_1904_workbook() {
        let tmp = tempfile::tempdir().unwrap();
        let p1900 = formatted_report_xlsx(tmp.path(), "report1900.xlsx", false, "46266");
        let view = open_sheet(&p1900).unwrap();
        let row = &view.sheets[0].rows[0];
        assert_eq!(row[0], "1001");
        assert_eq!(row[1], "2026-09-01");
        assert_eq!(row[2], "09:30");
        assert_eq!(row[3], "2026-09-03 17:45");
        assert_eq!(row[4], "1,234.50 €");
        assert_eq!(row[5], "21%");
        assert_eq!(row[6], "21.50%");
        assert_eq!(row[7], "-$1,234.50");

        let p1904 = formatted_report_xlsx(tmp.path(), "report1904.xlsx", true, "44804");
        let view1904 = open_sheet(&p1904).unwrap();
        assert_eq!(view1904.sheets[0].rows[0][1], "2026-09-01");
        assert_eq!(view1904.sheets[0].rows[0][2], "09:30");
    }

    #[test]
    fn a_formatted_xlsx_cell_edits_and_saves_as_the_number_it_holds() {
        let tmp = tempfile::tempdir().unwrap();
        let p = formatted_report_xlsx(tmp.path(), "report.xlsx", false, "46266");
        let mut view = open_sheet(&p).unwrap();
        let shown = view.sheets[0].rows[0].clone();
        let data = &view.sheets[0];
        // The editor starts from the number, not from what the cell shows.
        assert_eq!(data.cell(0, 5), "21%");
        assert_eq!(data.cell_value(0, 5), "0.21");
        assert_eq!(data.cell_value(0, 1), "46266", "a date's serial");
        assert_eq!(data.cell_value(0, 3), "46268.73958333334");
        assert_eq!(data.cell_value(0, 7), "-1234.5");
        assert_eq!(
            data.cell_value(0, 0),
            "1001",
            "an unformatted cell is as shown"
        );

        // F2 then Enter on every cell: each is committed as it was.
        for c in 0..shown.len() {
            view.sheets[0].cur_row = 0;
            view.sheets[0].cur_col = c;
            let value = view.sheets[0].cell_value(0, c).to_string();
            view.editing = Some(super::CellEdit {
                cursor: value.len(),
                value,
            });
            assert_eq!(view.commit_edit(), Some((0, c)));
        }
        assert_eq!(view.cell_edits.len(), shown.len());
        assert_eq!(
            view.sheets[0].rows[0], shown,
            "the cells still show their formats"
        );
        super::save_xlsx_edits(&p, &view.sheets, &view.cell_edits, false, false).unwrap();
        let again = open_sheet(&p).unwrap();
        assert_eq!(
            again.sheets[0].rows[0], shown,
            "the saved cells are the same numbers under the same formats"
        );

        // A new number keeps the cell's format: it shows as typed until the
        // workbook is read again.
        let mut view = again;
        view.sheets[0].set_cell(0, 5, String::from("0.3"));
        assert_eq!(view.sheets[0].cell(0, 5), "0.3");
        assert_eq!(view.sheets[0].cell_value(0, 5), "0.3");
        super::save_xlsx_edits(&p, &view.sheets, &[(0, 0, 5)], false, false).unwrap();
        assert_eq!(open_sheet(&p).unwrap().sheets[0].rows[0][5], "30%");
    }

    #[test]
    fn number_formats_that_scale_or_run_too_long_are_left_to_the_default() {
        // Commas after the last digit placeholder divide by 1,000 each.
        for code in ["0.0,, \"M\"", "#,##0,", "0.00,", "#,##0.0,,\"M\""] {
            assert_eq!(parse_xlsx_num_fmt(code), None, "{code}");
        }
        assert_eq!(
            parse_xlsx_num_fmt("#,##0.0"),
            Some(XlsxNumFmt::Number {
                prefix: String::new(),
                suffix: String::new(),
                thousands: true,
                min_decimals: 1,
                max_decimals: 1,
            }),
            "a grouping comma still groups"
        );
        // A literal no longer than Excel takes is kept; a longer one is not.
        let fits = format!("0 \"{}\"", "x".repeat(MAX_NUM_FMT_CODE_CHARS - 4));
        assert!(parse_xlsx_num_fmt(&fits).is_some());
        let too_long = format!("0 \"{}\"", "x".repeat(MAX_NUM_FMT_CODE_CHARS));
        assert_eq!(parse_xlsx_num_fmt(&too_long), None);
    }

    fn make_minimal_xlsx(
        wb_entry: &str,
        rels_entry: &str,
        sheet_entry: &str,
        rel_target: &str,
        sheet_xml: &str,
    ) -> Vec<u8> {
        let mut cursor = std::io::Cursor::new(Vec::new());
        {
            let mut z = zip::ZipWriter::new(&mut cursor);
            let opts = zip::write::SimpleFileOptions::default();
            z.start_file("[Content_Types].xml", opts).unwrap();
            z.write_all(
                br#"<?xml version="1.0" encoding="UTF-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>
  <Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
</Types>"#,
            )
            .unwrap();
            z.start_file("_rels/.rels", opts).unwrap();
            z.write_all(
                br#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>
</Relationships>"#,
            )
            .unwrap();
            z.start_file(wb_entry, opts).unwrap();
            z.write_all(
                br#"<?xml version="1.0" encoding="UTF-8"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets>
</workbook>"#,
            )
            .unwrap();
            z.start_file(rels_entry, opts).unwrap();
            z.write_all(
                format!(
                    r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="{rel_target}"/>
</Relationships>"#
                )
                .as_bytes(),
            )
            .unwrap();
            z.start_file(sheet_entry, opts).unwrap();
            z.write_all(sheet_xml.as_bytes()).unwrap();
            z.finish().unwrap();
        }
        cursor.into_inner()
    }

    #[test]
    fn xlsx_save_handles_case_insensitive_zip_members_and_atomic_write() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("upper.xlsx");
        let sheet_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <sheetData>
    <row r="1"><c r="A1" t="inlineStr"><is><t>Col</t></is></c></row>
    <row r="2"><c r="A2"><v>10</v></c></row>
  </sheetData>
</worksheet>"#;
        let zip_bytes = make_minimal_xlsx(
            "XL/WORKBOOK.XML",
            "xl/_rels/WORKBOOK.XML.RELS",
            "XL/WORKSHEETS/SHEET1.XML",
            "worksheets/sheet1.xml",
            sheet_xml,
        );
        std::fs::write(&path, zip_bytes).unwrap();

        let mut data = sheet_data_from_parts(
            "Sheet1".to_string(),
            vec!["Col".to_string()],
            vec![vec!["42".to_string()]],
        );
        data.origin = (0, 0);
        let report = save_xlsx_edits(&path, &[data], &[(0, 0, 0)], false, false).unwrap();
        assert_eq!(report.written, 1);

        let saved = std::fs::read(&path).unwrap();
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(saved)).unwrap();
        let mut out_xml = String::new();
        archive
            .by_name("XL/WORKSHEETS/SHEET1.XML")
            .unwrap()
            .read_to_string(&mut out_xml)
            .unwrap();
        assert!(out_xml.contains("<v>42</v>"), "xml:\n{out_xml}");
        let entries: Vec<_> = std::fs::read_dir(dir.path()).unwrap().flatten().collect();
        assert_eq!(entries.len(), 1, "stray temp file left behind");
    }

    /// Overwriting a shared-formula master (explicit or implicit after a
    /// self-closing row) materializes surviving dependents without disturbing
    /// unrelated shared-formula groups.
    #[test]
    fn forced_edit_on_shared_formula_master_materializes_dependents() {
        let sheet_xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <sheetData>
    <row r="1">
      <c r="A1" t="inlineStr"><is><t>X</t></is></c>
      <c r="B1" t="inlineStr"><is><t>Y</t></is></c>
      <c r="C1" t="inlineStr"><is><t>Z</t></is></c>
    </row>
    <row r="2">
      <c r="A2"><v>10</v></c>
      <c r="B2"><f t="shared" ref="B2:B4" si="0">IF(A2&lt;100, $A$1 + A2*2, "A2")</f><v>20</v></c>
      <c r="C2"><f t="shared" ref="C2:C3" si="1">A2+1</f><v>11</v></c>
    </row>
    <row r="3">
      <c r="A3"><v>20</v></c>
      <c r="B3"><f t="shared" si="0"/><v>40</v></c>
      <c r="C3"><f t="shared" si="1"/><v>21</v></c>
    </row>
    <row r="4">
      <c r="A4"><v>30</v></c>
      <c r="B4"><f t="shared" si="0"></f><v>60</v></c>
    </row>
  </sheetData>
</worksheet>"#;

        let edits = BTreeMap::from([(
            2u32,
            BTreeMap::from([(2u32, XlsxCellValue::Literal("999".to_string()))]),
        )]);
        let patch =
            patch_worksheet_xml(sheet_xml, "Sheet1", edits, true, &mut FormulaBudget::new())
                .unwrap();
        assert_eq!(patch.written, 1);
        assert!(patch.formula_skipped.is_empty());
        assert!(patch.formula_overwritten);
        let out = String::from_utf8(patch.xml).unwrap();
        assert!(out.contains(r#"<c r="B2"><v>999</v></c>"#), "{out}");
        assert!(
            !out.contains(r#"si="0""#),
            "no orphaned si=0 shared reference may remain:\n{out}"
        );
        assert!(
            out.contains(
                r#"<c r="B3"><f>IF(A3&lt;100, $A$1 + A3*2, &quot;A2&quot;)</f><v>40</v></c>"#
            ),
            "B3 formula was not materialized accurately:\n{out}"
        );
        assert!(
            out.contains(
                r#"<c r="B4"><f>IF(A4&lt;100, $A$1 + A4*2, &quot;A2&quot;)</f><v>60</v></c>"#
            ),
            "B4 formula was not materialized accurately:\n{out}"
        );
        assert!(
            out.contains(r#"<f t="shared" ref="C2:C3" si="1">A2+1</f>"#),
            "{out}"
        );
        assert!(out.contains(r#"<f t="shared" si="1"/>"#), "{out}");

        // Implicit shared-formula master after a self-closing <row r="2"/>.
        let implicit_xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <sheetData>
    <row r="1"><c r="A1" t="inlineStr"><is><t>Val</t></is></c></row>
    <row r="2"/>
    <row>
      <c><f t="shared" ref="A3:A4" si="0">B3*2</f><v>10</v></c>
    </row>
    <row>
      <c><f t="shared" si="0"/><v>20</v></c>
    </row>
  </sheetData>
</worksheet>"#;
        let edits = BTreeMap::from([(
            3u32,
            BTreeMap::from([(1u32, XlsxCellValue::Literal("777".to_string()))]),
        )]);
        let patch = patch_worksheet_xml(
            implicit_xml,
            "Sheet1",
            edits,
            true,
            &mut FormulaBudget::new(),
        )
        .unwrap();
        assert_eq!(patch.written, 1);
        assert!(patch.formula_skipped.is_empty());
        assert!(patch.formula_overwritten);
        let out = String::from_utf8(patch.xml).unwrap();
        assert!(out.contains(r#"<c r="A3"><v>777</v></c>"#), "{out}");
        assert!(
            !out.contains(r#"si="0""#),
            "no orphaned si=0 shared reference may remain:\n{out}"
        );
        assert!(
            out.contains(r#"<c><f>B4*2</f><v>20</v></c>"#),
            "A4 dependent formula was not materialized accurately:\n{out}"
        );
    }

    /// Expanding a shared formula shifts whole-column (`A:A`, `$A:B`) and
    /// whole-row (`1:1`, `$1:2`) ranges while leaving 3D sheet prefixes
    /// (`AB:CD!A1`) intact and clamping out-of-bounds shifts to `#REF!`.
    #[test]
    fn shift_excel_formula_handles_whole_column_and_whole_row_ranges() {
        assert_eq!(shift_excel_formula("SUM(A:A)", 1, 0), "SUM(B:B)");
        assert_eq!(shift_excel_formula("SUM($A:B)", 2, 3), "SUM($A:D)");
        assert_eq!(
            shift_excel_formula("SUM(Sheet1!A:$B)", 1, 0),
            "SUM(Sheet1!B:$B)"
        );
        assert_eq!(shift_excel_formula("SUM(AB:CD!A1)", 1, 1), "SUM(AB:CD!B2)");
        assert_eq!(shift_excel_formula("SUM(A:B)", -1, 0), "SUM(#REF!)");

        assert_eq!(shift_excel_formula("SUM(1:1)", 0, 2), "SUM(3:3)");
        assert_eq!(shift_excel_formula("SUM($1:2)", 1, 3), "SUM($1:5)");
        assert_eq!(
            shift_excel_formula("SUM(Sheet1!1:$2)", 0, 1),
            "SUM(Sheet1!2:$2)"
        );
        assert_eq!(shift_excel_formula("SUM(1:2)", 0, -1), "SUM(#REF!)");

        let sheet_xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <sheetData>
    <row r="1">
      <c r="A1"><f t="shared" ref="A1:B1" si="0">SUM(A:A)</f><v>1</v></c>
      <c r="B1"><f t="shared" si="0"/><v>2</v></c>
    </row>
    <row r="2">
      <c r="A2"><f t="shared" ref="A2:A3" si="1">SUM(1:1)</f><v>3</v></c>
    </row>
    <row r="3">
      <c r="A3"><f t="shared" si="1"/><v>4</v></c>
    </row>
  </sheetData>
</worksheet>"#;
        let edits = BTreeMap::from([
            (
                1u32,
                BTreeMap::from([(1u32, XlsxCellValue::Literal("99".to_string()))]),
            ),
            (
                2u32,
                BTreeMap::from([(1u32, XlsxCellValue::Literal("88".to_string()))]),
            ),
        ]);
        let patch =
            patch_worksheet_xml(sheet_xml, "Sheet1", edits, true, &mut FormulaBudget::new())
                .unwrap();
        let out = String::from_utf8(patch.xml).unwrap();
        assert!(
            out.contains(r#"<c r="B1"><f>SUM(B:B)</f><v>2</v></c>"#),
            "{out}"
        );
        assert!(
            out.contains(r#"<c r="A3"><f>SUM(2:2)</f><v>4</v></c>"#),
            "{out}"
        );
    }

    /// #1003: European semicolon CSVs (with decimal commas and UTF-8 BOM),
    /// pipe-delimited CSVs, and Excel `sep=;` headers sniff the right
    /// delimiter and preserve BOM, `sep=`, and delimiter across edits and save.
    #[test]
    fn csv_sniffs_semicolon_pipe_and_sep_directive_and_preserves_them_on_save() {
        let dir = tempfile::tempdir().unwrap();

        // 1. Semicolon CSV with UTF-8 BOM and European decimal commas.
        let euro = dir.path().join("euro.csv");
        let euro_src = b"\xef\xbb\xbfid;name;amount\n1;M\xc3\xbcller;1.234,56\n2;Dupont;99,90\n";
        std::fs::write(&euro, euro_src).unwrap();
        let mut view = super::open_sheet(&euro).unwrap();
        assert_eq!(view.delim, b';');
        assert!(view.has_utf8_bom);
        assert_eq!(view.sheets[0].headers, vec!["id", "name", "amount"]);
        assert_eq!(view.sheets[0].rows[0], vec!["1", "Müller", "1.234,56"]);
        assert_eq!(view.sheets[0].rows[1], vec!["2", "Dupont", "99,90"]);

        // Edit row 1 and verify save keeps `;`, UTF-8 BOM, and untouched row 0.
        view.sheets[0].set_cell(1, 2, String::from("100,00"));
        let saved = super::serialize_delimited_with_meta(
            &view.sheets[0],
            view.delim,
            false,
            euro_src,
            view.has_utf8_bom,
            view.sep_header.as_deref(),
            true,
        );
        assert!(saved.starts_with(b"\xef\xbb\xbf"), "UTF-8 BOM preserved");
        assert_eq!(
            String::from_utf8(saved).unwrap(),
            "\u{feff}id;name;amount\n1;Müller;1.234,56\n2;Dupont;100,00\n"
        );

        // 2. Excel `sep=;` directive overrides sniffing even on 1-column data.
        let sep = dir.path().join("excel.csv");
        let sep_src = b"sep=;\r\na;b,c\r\n1;2,3\r\n";
        std::fs::write(&sep, sep_src).unwrap();
        let sep_view = super::open_sheet(&sep).unwrap();
        assert_eq!(sep_view.delim, b';');
        assert_eq!(sep_view.sep_header.as_deref(), Some("sep=;"));
        assert_eq!(sep_view.sheets[0].headers, vec!["a", "b,c"]);
        assert_eq!(sep_view.sheets[0].rows[0], vec!["1", "2,3"]);
        let sep_saved = super::serialize_delimited_with_meta(
            &sep_view.sheets[0],
            sep_view.delim,
            true,
            sep_src,
            sep_view.has_utf8_bom,
            sep_view.sep_header.as_deref(),
            true,
        );
        assert_eq!(sep_saved, sep_src, "sep=; round-trips byte-identical");

        let tabs = b"id\tnote\n1\t\"a\tb\nc\"\n2\tok\n";
        std::fs::write(&sep, tabs).unwrap();
        let mut view = super::open_sheet(&sep).unwrap();
        assert_eq!(view.delim, b'\t');
        assert_eq!(view.sheets[0].cell(0, 1), "a\tb\nc");
        view.sheets[0].set_cell(1, 1, "a\nb".into());
        assert_eq!(
            super::serialize_delimited_with_meta(
                &view.sheets[0],
                view.delim,
                false,
                tabs,
                false,
                None,
                true
            ),
            b"id\tnote\n1\t\"a\tb\nc\"\n2\t\"a\nb\"\n"
        );

        let mixed = b"\xef\xbb\xbf\"SEP=;\"\r\na;b,c\n1;2,3\n";
        std::fs::write(&sep, mixed).unwrap();
        let view = super::open_sheet(&sep).unwrap();
        assert_eq!(
            super::serialize_delimited_with_meta(
                &view.sheets[0],
                view.delim,
                false,
                mixed,
                view.has_utf8_bom,
                view.sep_header.as_deref(),
                true,
            ),
            mixed
        );
        assert!(super::parse_sep_directive("工場;時刻\n".as_bytes()).is_none());
        assert_eq!(
            super::parse_sep_directive(b"sep=\t\nx\ty").unwrap().0,
            b'\t'
        );
        assert_eq!(
            super::sniff_delimiter(b"id;note\n1;\"a,b\nc,d\"\n2;\"k\"\";l\"\n"),
            b';'
        );

        // 3. Pipe delimiter and quoted commas don't fool the sniffer.
        assert_eq!(
            super::sniff_delimiter(b"id|note\n1|\"a,b,c\"\n2|\"d,e,f\"\n"),
            b'|'
        );
        assert_eq!(super::sniff_delimiter(b"a,b\n1,\"x;y\"\n2,\"p;q\"\n"), b',');
        // Literal quote inside an unquoted field does not open quoting.
        assert_eq!(
            super::sniff_delimiter(b"item;Length (\");Price\nBolt;12;1,23\nNut;13;2,34\n"),
            b';'
        );
    }
}

/// Lightweight OOXML `.xlsx` test fixture builder and inspector backed by the
/// crate's existing `zip` + `quick-xml` dependencies, replacing the heavy
/// `umya-spreadsheet` dev-dependency (~140 transitive crates/features).
#[cfg(any(test, feature = "test-hooks"))]
pub mod test_xlsx {
    use std::collections::BTreeMap;
    use std::io::{Read as _, Write as _};
    use std::path::Path;

    #[derive(Clone, Debug, Default)]
    pub struct Cell {
        value: String,
        is_number: bool,
        formula: Option<String>,
    }

    impl Cell {
        pub fn set_value(&mut self, v: impl Into<String>) -> &mut Self {
            self.value = v.into();
            self.is_number = false;
            self.formula = None;
            self
        }

        pub fn set_value_number(&mut self, v: impl ToString) -> &mut Self {
            self.value = v.to_string();
            self.is_number = true;
            self.formula = None;
            self
        }

        pub fn set_formula(&mut self, f: impl Into<String>) -> &mut Self {
            self.formula = Some(f.into());
            self.is_number = false;
            self
        }

        pub fn set_formula_result_number(&mut self, v: impl ToString) -> &mut Self {
            self.value = v.to_string();
            self.is_number = true;
            self
        }

        pub fn set_formula_result_default(&mut self, v: impl Into<String>) -> &mut Self {
            self.value = v.into();
            self.is_number = false;
            self
        }

        pub fn is_formula(&self) -> bool {
            self.formula.is_some()
        }

        pub fn formula(&self) -> &str {
            self.formula.as_deref().unwrap_or("")
        }

        pub fn value(&self) -> &str {
            &self.value
        }
    }

    #[derive(Clone, Debug)]
    pub struct Sheet {
        name: String,
        /// Keyed by `(row, col)` 1-based so rows and columns emit in sorted order.
        cells: BTreeMap<(u32, u32), Cell>,
    }

    impl Sheet {
        pub fn set_name(&mut self, name: impl Into<String>) {
            self.name = name.into();
        }

        pub fn cell_mut(&mut self, (col, row): (u32, u32)) -> &mut Cell {
            self.cells.entry((row, col)).or_default()
        }

        pub fn cell(&self, (col, row): (u32, u32)) -> Option<&Cell> {
            self.cells.get(&(row, col))
        }
    }

    #[derive(Clone, Debug)]
    pub struct Workbook {
        sheets: Vec<Sheet>,
    }

    impl Workbook {
        pub fn sheet(&self, idx: usize) -> Option<&Sheet> {
            self.sheets.get(idx)
        }

        pub fn sheet_mut(&mut self, idx: usize) -> Option<&mut Sheet> {
            self.sheets.get_mut(idx)
        }

        pub fn sheet_by_name(&self, name: &str) -> Option<&Sheet> {
            self.sheets.iter().find(|s| s.name == name)
        }
    }

    pub fn new_file() -> Workbook {
        Workbook {
            sheets: vec![Sheet {
                name: String::from("Sheet1"),
                cells: BTreeMap::new(),
            }],
        }
    }

    fn col_letters(mut col: u32) -> String {
        let mut out = Vec::new();
        while col > 0 {
            let rem = (col - 1) % 26;
            out.push((b'A' + rem as u8) as char);
            col = (col - 1) / 26;
        }
        out.into_iter().rev().collect()
    }

    fn parse_cell_ref(r: &str) -> Option<(u32, u32)> {
        let split = r.find(|c: char| c.is_ascii_digit())?;
        let mut col = 0u32;
        for b in r[..split].bytes() {
            let c = b.to_ascii_uppercase();
            if !c.is_ascii_uppercase() {
                return None;
            }
            col = col.checked_mul(26)?.checked_add(u32::from(c - b'A') + 1)?;
        }
        let row: u32 = r[split..].parse().ok()?;
        Some((col, row))
    }

    fn xml_escape(s: &str) -> String {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
    }

    pub fn write(book: &Workbook, path: &Path) -> Result<(), String> {
        let file = std::fs::File::create(path).map_err(|e| e.to_string())?;
        let mut z = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default();

        let mut ct = String::from(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>"#,
        );
        for i in 1..=book.sheets.len() {
            ct.push_str(&format!(
                "\n  <Override PartName=\"/xl/worksheets/sheet{i}.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/>"
            ));
        }
        ct.push_str("\n</Types>");
        z.start_file("[Content_Types].xml", opts)
            .map_err(|e| e.to_string())?;
        z.write_all(ct.as_bytes()).map_err(|e| e.to_string())?;

        z.start_file("_rels/.rels", opts)
            .map_err(|e| e.to_string())?;
        z.write_all(
            br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>
</Relationships>"#,
        )
        .map_err(|e| e.to_string())?;

        let mut wb = String::from(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <sheets>"#,
        );
        let mut rels = String::from(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
        );
        for (idx, s) in book.sheets.iter().enumerate() {
            let n = idx + 1;
            wb.push_str(&format!(
                "\n    <sheet name=\"{}\" sheetId=\"{n}\" r:id=\"rId{n}\"/>",
                xml_escape(&s.name)
            ));
            rels.push_str(&format!(
                "\n  <Relationship Id=\"rId{n}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet{n}.xml\"/>"
            ));
        }
        wb.push_str("\n  </sheets>\n</workbook>");
        rels.push_str("\n</Relationships>");

        z.start_file("xl/workbook.xml", opts)
            .map_err(|e| e.to_string())?;
        z.write_all(wb.as_bytes()).map_err(|e| e.to_string())?;
        z.start_file("xl/_rels/workbook.xml.rels", opts)
            .map_err(|e| e.to_string())?;
        z.write_all(rels.as_bytes()).map_err(|e| e.to_string())?;

        for (idx, sheet) in book.sheets.iter().enumerate() {
            let n = idx + 1;
            let mut xml = String::from(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <sheetData>"#,
            );
            let mut rows: BTreeMap<u32, Vec<(u32, &Cell)>> = BTreeMap::new();
            for (&(row, col), cell) in &sheet.cells {
                rows.entry(row).or_default().push((col, cell));
            }
            for (row, cells) in rows {
                xml.push_str(&format!("\n    <row r=\"{row}\">"));
                for (col, cell) in cells {
                    let coord = format!("{}{row}", col_letters(col));
                    if let Some(f) = &cell.formula {
                        xml.push_str(&format!("<c r=\"{coord}\"><f>{}</f>", xml_escape(f)));
                        if !cell.value.is_empty() {
                            xml.push_str(&format!("<v>{}</v>", xml_escape(&cell.value)));
                        }
                        xml.push_str("</c>");
                    } else if cell.is_number {
                        xml.push_str(&format!(
                            "<c r=\"{coord}\"><v>{}</v></c>",
                            xml_escape(&cell.value)
                        ));
                    } else {
                        xml.push_str(&format!(
                            "<c r=\"{coord}\" t=\"inlineStr\"><is><t>{}</t></is></c>",
                            xml_escape(&cell.value)
                        ));
                    }
                }
                xml.push_str("</row>");
            }
            xml.push_str("\n  </sheetData>\n</worksheet>");
            z.start_file(format!("xl/worksheets/sheet{n}.xml"), opts)
                .map_err(|e| e.to_string())?;
            z.write_all(xml.as_bytes()).map_err(|e| e.to_string())?;
        }
        z.finish().map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn read(path: &Path) -> Result<Workbook, String> {
        use quick_xml::events::Event;

        let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
        let mut archive = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;

        // 1. Optional shared strings table
        let mut shared_strings = Vec::new();
        if let Ok(mut f) = archive.by_name("xl/sharedStrings.xml") {
            let mut s = String::new();
            f.read_to_string(&mut s).map_err(|e| e.to_string())?;
            let mut reader = quick_xml::Reader::from_str(&s);
            let mut in_si = false;
            let mut in_t = false;
            let mut cur = String::new();
            loop {
                match reader.read_event() {
                    Ok(Event::Start(e)) => match e.local_name().as_ref() {
                        b"si" => {
                            in_si = true;
                            cur.clear();
                        }
                        b"t" if in_si => in_t = true,
                        _ => {}
                    },
                    Ok(Event::Text(e)) if in_t => {
                        if let Ok(decoded) = e.decode() {
                            cur.push_str(&decoded);
                        }
                    }
                    Ok(Event::GeneralRef(e)) if in_t => {
                        super::append_xml_ref(&mut cur, &e);
                    }
                    Ok(Event::End(e)) => match e.local_name().as_ref() {
                        b"t" => in_t = false,
                        b"si" => {
                            in_si = false;
                            shared_strings.push(std::mem::take(&mut cur));
                        }
                        _ => {}
                    },
                    Ok(Event::Eof) => break,
                    Err(e) => return Err(e.to_string()),
                    _ => {}
                }
            }
        }

        // 2. Map sheet names to worksheet zip paths using sheet.rs's own resolver
        let sheet_paths =
            super::resolve_xlsx_sheet_paths(&mut archive).map_err(|e| e.to_string())?;
        // Preserve workbook sheet order from xl/workbook.xml
        let mut wb_xml = String::new();
        archive
            .by_name("xl/workbook.xml")
            .map_err(|e| e.to_string())?
            .read_to_string(&mut wb_xml)
            .map_err(|e| e.to_string())?;
        let mut ordered_names = Vec::new();
        {
            let mut reader = quick_xml::Reader::from_str(&wb_xml);
            loop {
                match reader.read_event() {
                    Ok(Event::Empty(e)) | Ok(Event::Start(e))
                        if e.local_name().as_ref() == b"sheet" =>
                    {
                        for attr in e.attributes().flatten() {
                            if attr.key.local_name().as_ref() == b"name"
                                && let Ok(v) = attr.normalized_value(super::NORMALIZE_XML_VERSION)
                            {
                                ordered_names.push(v.into_owned());
                            }
                        }
                    }
                    Ok(Event::Eof) => break,
                    Err(e) => return Err(e.to_string()),
                    _ => {}
                }
            }
        }

        let mut sheets = Vec::new();
        for name in ordered_names {
            let Some(ws_path) = sheet_paths.get(&name) else {
                continue;
            };
            let mut ws_xml = String::new();
            archive
                .by_name(ws_path)
                .map_err(|e| e.to_string())?
                .read_to_string(&mut ws_xml)
                .map_err(|e| e.to_string())?;

            let mut cells = BTreeMap::new();
            let mut reader = quick_xml::Reader::from_str(&ws_xml);
            let mut cur_coord: Option<(u32, u32)> = None;
            let mut cur_type = String::new();
            let mut cur_cell = Cell::default();
            let mut in_f = false;
            let mut in_v = false;
            let mut in_t = false;
            let mut buf_f = String::new();
            let mut buf_v = String::new();

            loop {
                match reader.read_event() {
                    Ok(Event::Start(e)) => match e.local_name().as_ref() {
                        b"c" => {
                            cur_coord = None;
                            cur_type.clear();
                            cur_cell = Cell::default();
                            buf_f.clear();
                            buf_v.clear();
                            for attr in e.attributes().flatten() {
                                match attr.key.local_name().as_ref() {
                                    b"r" => {
                                        if let Ok(v) =
                                            attr.normalized_value(super::NORMALIZE_XML_VERSION)
                                        {
                                            cur_coord = parse_cell_ref(&v);
                                        }
                                    }
                                    b"t" => {
                                        if let Ok(v) =
                                            attr.normalized_value(super::NORMALIZE_XML_VERSION)
                                        {
                                            cur_type = v.into_owned();
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                        b"f" if cur_coord.is_some() => {
                            in_f = true;
                            buf_f.clear();
                        }
                        b"v" if cur_coord.is_some() => {
                            in_v = true;
                            buf_v.clear();
                        }
                        b"t" if cur_coord.is_some() => in_t = true,
                        _ => {}
                    },
                    Ok(Event::Empty(e)) => {
                        if e.local_name().as_ref() == b"f" && cur_coord.is_some() {
                            cur_cell.formula = Some(String::new());
                        }
                    }
                    Ok(Event::Text(e)) => {
                        if let Ok(decoded) = e.decode() {
                            if in_f {
                                buf_f.push_str(&decoded);
                            } else if in_v || in_t {
                                buf_v.push_str(&decoded);
                            }
                        }
                    }
                    Ok(Event::GeneralRef(e)) => {
                        if in_f {
                            super::append_xml_ref(&mut buf_f, &e);
                        } else if in_v || in_t {
                            super::append_xml_ref(&mut buf_v, &e);
                        }
                    }
                    Ok(Event::End(e)) => match e.local_name().as_ref() {
                        b"f" => {
                            in_f = false;
                            cur_cell.formula = Some(std::mem::take(&mut buf_f));
                        }
                        b"v" => in_v = false,
                        b"t" => in_t = false,
                        b"c" => {
                            if let Some((col, row)) = cur_coord.take() {
                                cur_cell.value = match cur_type.as_str() {
                                    "s" => buf_v
                                        .trim()
                                        .parse::<usize>()
                                        .ok()
                                        .and_then(|i| shared_strings.get(i))
                                        .cloned()
                                        .unwrap_or_default(),
                                    "b" => match buf_v.trim() {
                                        "1" | "true" | "TRUE" => String::from("true"),
                                        _ => String::from("false"),
                                    },
                                    _ => std::mem::take(&mut buf_v),
                                };
                                cells.insert((row, col), std::mem::take(&mut cur_cell));
                            }
                        }
                        _ => {}
                    },
                    Ok(Event::Eof) => break,
                    Err(e) => return Err(e.to_string()),
                    _ => {}
                }
            }
            sheets.push(Sheet { name, cells });
        }

        Ok(Workbook { sheets })
    }
}

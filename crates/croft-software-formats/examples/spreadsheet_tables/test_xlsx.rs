//! Writes the workbooks that the tests start from, and reads what became of
//! them.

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
                    crate::workbook::append_xml_ref(&mut cur, &e);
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
        crate::workbook::resolve_xlsx_sheet_paths(&mut archive).map_err(|e| e.to_string())?;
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
                            && let Ok(v) =
                                attr.normalized_value(crate::workbook::NORMALIZE_XML_VERSION)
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
                                    if let Ok(v) = attr
                                        .normalized_value(crate::workbook::NORMALIZE_XML_VERSION)
                                    {
                                        cur_coord = parse_cell_ref(&v);
                                    }
                                }
                                b"t" => {
                                    if let Ok(v) = attr
                                        .normalized_value(crate::workbook::NORMALIZE_XML_VERSION)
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
                        crate::workbook::append_xml_ref(&mut buf_f, &e);
                    } else if in_v || in_t {
                        crate::workbook::append_xml_ref(&mut buf_v, &e);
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

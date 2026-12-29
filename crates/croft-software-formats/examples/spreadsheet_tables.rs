//! An extension program (#3095) that shows spreadsheets as tables, with croft's
//! own reader: the program of extensions/spreadsheets.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use croft_software_formats::ext_proto::{FileSource, Table, TablePage, Tables, serve};
use croft_software_formats::sheet::{self, SheetData, SheetKind};

const PAGE_ROWS: usize = 500;

/// Which file was read, so that turning a page doesn't read it all again.
type Stamp = (PathBuf, u64, Option<SystemTime>);

#[derive(Default)]
pub struct Spreadsheets {
    last: Option<(Stamp, Vec<SheetData>)>,
}

/// An extension's manifest gives this program files of any name: templates and
/// workbooks with macros are the same format as the plain ones.
fn kind(path: &Path) -> SheetKind {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    match ext.to_ascii_lowercase().as_str() {
        "xlt" | "xla" => SheetKind::Xls,
        ext => sheet::sheet_kind_from_ext(ext).unwrap_or(SheetKind::Xlsx),
    }
}

impl Spreadsheets {
    fn sheets(&mut self, path: &Path) -> Result<&[SheetData], String> {
        let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
        let stamp = (path.to_path_buf(), meta.len(), meta.modified().ok());
        if self.last.as_ref().is_none_or(|(of, _)| *of != stamp) {
            let view = sheet::open_sheet_with_kind(path, kind(path)).map_err(|e| e.to_string())?;
            self.last = Some((stamp, view.sheets));
        }
        Ok(self
            .last
            .as_ref()
            .map(|(_, sheets)| sheets.as_slice())
            .unwrap_or_default())
    }

    fn sheet(&mut self, path: &Path, name: &str) -> Result<&SheetData, String> {
        let sheets = self.sheets(path)?;
        let found = sheets.iter().find(|sheet| sheet.name == name);
        found.ok_or_else(|| format!("there is no sheet {name} any more"))
    }
}

fn page_of(sheet: &SheetData, page: usize) -> TablePage {
    let from = page.saturating_mul(PAGE_ROWS).min(sheet.rows.len());
    let to = (from + PAGE_ROWS).min(sheet.rows.len());
    let width = sheet.col_count();
    // A row can be wider than the header or narrower. An empty cell is empty,
    // not a missing value.
    let cell = |row: &[String], i: usize| row.get(i).cloned().unwrap_or_default();
    TablePage {
        columns: (0..width).map(|i| cell(&sheet.headers, i)).collect(),
        rows: sheet.rows[from..to]
            .iter()
            .map(|row| (0..width).map(|i| Some(cell(row, i))).collect())
            .collect(),
        more: to < sheet.rows.len(),
    }
}

impl FileSource for Spreadsheets {
    fn open(&mut self, path: &Path) -> Result<Tables, String> {
        let table = |sheet: &SheetData| Table {
            name: sheet.name.clone(),
            label: None,
            error: None,
            first: page_of(sheet, 0),
        };
        Ok(Tables {
            page_rows: PAGE_ROWS,
            tables: self.sheets(path)?.iter().map(table).collect(),
        })
    }

    fn page(&mut self, path: &Path, table: &str, page: usize) -> Result<TablePage, String> {
        Ok(page_of(self.sheet(path, table)?, page))
    }

    fn last_page(&mut self, path: &Path, table: &str) -> Result<usize, String> {
        let rows = self.sheet(path, table)?.rows.len();
        Ok(rows.saturating_sub(1) / PAGE_ROWS)
    }
}

fn main() -> std::io::Result<()> {
    serve(
        std::io::stdin().lock(),
        std::io::stdout(),
        &mut Spreadsheets::default(),
    )
}

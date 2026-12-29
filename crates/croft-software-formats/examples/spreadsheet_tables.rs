//! An extension program (#3095) that shows spreadsheets as tables and saves
//! the edits of the newer kinds, with croft's own reader and writer: the program of extensions/spreadsheets.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use croft_software_formats::ext_proto::{
    FileSource, SaveCells, SavedCells, Table, TablePage, Tables, serve,
};
use croft_software_formats::sheet::{self, FormulaBudget, SheetData, SheetKind};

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
        stored: (sheet.raw_values.iter())
            .filter(|((row, _), _)| (from..to).contains(row))
            .map(|((row, column), value)| (row - from, *column, value.clone()))
            .collect(),
    }
}

impl FileSource for Spreadsheets {
    fn open(&mut self, path: &Path) -> Result<Tables, String> {
        let editable = kind(path) == SheetKind::Xlsx;
        let table = |sheet: &SheetData| Table {
            name: sheet.name.clone(),
            label: None,
            error: None,
            editable,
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

    fn save_cells(&mut self, ask: &SaveCells) -> Result<SavedCells, String> {
        if kind(&ask.path) != SheetKind::Xlsx {
            return Err(String::from("this kind of spreadsheet is read-only"));
        }
        self.sheets(&ask.path)?;
        // Taken, since what it holds afterwards is not what is in the file.
        let mut sheets = self.last.take().map(|(_, s)| s).unwrap_or_default();
        let mut edits = Vec::new();
        for edit in &ask.cells {
            let place = sheets.iter().position(|sheet| sheet.name == edit.table);
            let cell = place.and_then(|at| {
                let width = sheets[at].col_count();
                let row = sheets[at].rows.get_mut(edit.row)?;
                if row.len() < width {
                    row.resize(width, String::new());
                }
                Some((at, row.get_mut(edit.column)?))
            });
            let Some((at, cell)) = cell else {
                let (row, column) = (edit.row + 1, edit.column + 1);
                return Err(format!(
                    "{} has no row {row}, column {column} any more",
                    edit.table
                ));
            };
            cell.clone_from(&edit.value);
            let cell = (edit.row, edit.column);
            sheets[at].raw_values.remove(&cell);
            edits.push((at, cell.0, cell.1));
        }
        let raw = std::fs::read(&ask.path).map_err(|e| e.to_string())?;
        std::fs::write(&ask.to, &raw).map_err(|e| e.to_string())?;
        let mut budget = FormulaBudget::new();
        let report = sheet::save_xlsx_snapshot(
            &ask.to,
            &sheets,
            &edits,
            ask.confirmed,
            true,
            &raw,
            &mut budget,
        )?;
        if !report.array_blocked.is_empty() {
            return Err(format!(
                "{} cannot change, being part of an array formula or a data table",
                report.array_blocked.join(", ")
            ));
        }
        let mut confirm = Vec::new();
        if !ask.confirmed && !report.formula_skipped.is_empty() {
            let cells = report.formula_skipped.join(", ");
            confirm.push(format!("This replaces the formula in {cells}."));
        }
        if !ask.confirmed && report.manual_recalculation && !report.cleared_formulas.is_empty() {
            confirm.push(String::from(sheet::CONFIRM_MANUAL_RECALC));
        }
        let confirm = (!confirm.is_empty()).then(|| confirm.join(" "));
        Ok(SavedCells { confirm })
    }
}

fn main() -> std::io::Result<()> {
    serve(
        std::io::stdin().lock(),
        std::io::stdout(),
        &mut Spreadsheets::default(),
    )
}

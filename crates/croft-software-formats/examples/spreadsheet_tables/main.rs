//! An extension program (#3095) that shows workbooks as tables and saves the
//! edits of the newer kinds: the program of extensions/spreadsheets.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use croft_software_formats::ext_proto::{
    FileSource, SaveCells, SavedCells, Table, TablePage, Tables, serve,
};

#[cfg(test)]
mod test_files;
#[cfg(test)]
mod test_xlsx;
#[cfg(test)]
mod tests;
mod workbook;

use workbook::{FormulaBudget, Kind, Sheet, open_workbook, save_xlsx};

/// The most rows of a page; a wide workbook gets fewer.
const PAGE_ROWS: usize = 500;
/// How much one answer holds of the sheets, which is less than croft takes. A
/// sheet that doesn't fit is asked for when the reader comes to it.
const ANSWER_CELLS: usize = 1_000_000;
const ANSWER_BYTES: usize = 24 * 1024 * 1024;

/// Which file was read, so that turning a page doesn't read it all again.
type Stamp = (PathBuf, u64, Option<SystemTime>);

/// A workbook as it was read.
struct Read {
    stamp: Stamp,
    sheets: Vec<Sheet>,
    page_rows: usize,
}

#[derive(Default)]
pub struct Spreadsheets {
    last: Option<Read>,
}

/// Templates and workbooks with macros are the same format as the plain ones, and
/// a workbook under a name of no such kind is most often an xlsx.
fn kind(path: &Path) -> Kind {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    match ext.to_ascii_lowercase().as_str() {
        "xls" | "xlt" | "xla" => Kind::Xls,
        "ods" => Kind::Ods,
        "xlsb" => Kind::Xlsb,
        _ => Kind::Xlsx,
    }
}

impl Spreadsheets {
    fn read(&mut self, path: &Path) -> Result<&Read, String> {
        let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
        let stamp = (path.to_path_buf(), meta.len(), meta.modified().ok());
        let read = match self.last.take().filter(|read| read.stamp == stamp) {
            Some(read) => read,
            None => {
                let sheets = open_workbook(path, kind(path)).map_err(|e| e.to_string())?;
                let page_rows = page_rows(&sheets);
                Read {
                    stamp,
                    sheets,
                    page_rows,
                }
            }
        };
        Ok(self.last.insert(read))
    }

    fn sheet(&mut self, path: &Path, name: &str) -> Result<(&Sheet, usize), String> {
        let read = self.read(path)?;
        let found = read.sheets.iter().find(|sheet| sheet.name == name);
        let sheet = found.ok_or_else(|| format!("there is no sheet {name} any more"))?;
        Ok((sheet, read.page_rows))
    }
}

/// What these rows take in an answer: their cells, and the bytes of their texts.
fn size_of(rows: &[Vec<String>], width: usize) -> (usize, usize) {
    let texts = rows.iter().flatten().map(String::len);
    (rows.len().max(1) * width, texts.sum())
}

fn fits((cells, bytes): (usize, usize)) -> bool {
    cells <= ANSWER_CELLS && bytes <= ANSWER_BYTES
}

/// How many rows a page has, so that every page of `sheets` fits in an answer.
fn page_rows(sheets: &[Sheet]) -> usize {
    let all_fit = |rows: usize| {
        (sheets.iter()).all(|sheet| {
            let width = sheet.col_count();
            (sheet.rows.chunks(rows)).all(|page| fits(size_of(page, width)))
        })
    };
    let mut rows = PAGE_ROWS;
    while rows > 1 && !all_fit(rows) {
        rows /= 2;
    }
    rows
}

fn page_of(sheet: &Sheet, page: usize, page_rows: usize) -> TablePage {
    let from = page.saturating_mul(page_rows).min(sheet.rows.len());
    let to = (from + page_rows).min(sheet.rows.len());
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
        let editable = kind(path) == Kind::Xlsx;
        let read = self.read(path)?;
        let mut used = (0, 0);
        let mut table = |sheet: &Sheet| {
            let rows = &sheet.rows[..read.page_rows.min(sheet.rows.len())];
            let (cells, bytes) = size_of(rows, sheet.col_count());
            let with_it = (used.0 + cells, used.1 + bytes);
            let first = if fits(with_it) || used == (0, 0) {
                used = with_it;
                page_of(sheet, 0, read.page_rows)
            } else {
                TablePage::not_read()
            };
            let (row, column) = sheet.origin;
            Table {
                name: sheet.name.clone(),
                label: None,
                error: None,
                editable,
                starts: Some((row as usize, column as usize)),
                size: Some((sheet.rows.len(), sheet.col_count())),
                first,
            }
        };
        Ok(Tables {
            page_rows: read.page_rows,
            tables: read.sheets.iter().map(&mut table).collect(),
        })
    }

    fn page(&mut self, path: &Path, table: &str, page: usize) -> Result<TablePage, String> {
        let (sheet, page_rows) = self.sheet(path, table)?;
        Ok(page_of(sheet, page, page_rows))
    }

    fn last_page(&mut self, path: &Path, table: &str) -> Result<usize, String> {
        let (sheet, page_rows) = self.sheet(path, table)?;
        Ok(sheet.rows.len().saturating_sub(1) / page_rows)
    }

    fn save_cells(&mut self, ask: &SaveCells) -> Result<SavedCells, String> {
        if kind(&ask.path) != Kind::Xlsx {
            return Err(String::from("this kind of spreadsheet is read-only"));
        }
        self.read(&ask.path)?;
        // Taken, since what it holds afterwards is not what is in the file.
        let mut sheets = self.last.take().map(|read| read.sheets).unwrap_or_default();
        let mut edits = Vec::new();
        for edit in &ask.cells {
            let place = sheets.iter().position(|sheet| sheet.name == edit.table);
            let set = place.and_then(|at| {
                sheets[at].set_cell(edit.row, edit.column, edit.value.clone())?;
                Some(at)
            });
            let Some(at) = set else {
                let (row, column) = (edit.row + 1, edit.column + 1);
                return Err(format!(
                    "{} has no row {row}, column {column} any more",
                    edit.table
                ));
            };
            edits.push((at, edit.row, edit.column));
        }
        let raw = std::fs::read(&ask.path).map_err(|e| e.to_string())?;
        let mut budget = FormulaBudget::new();
        let report = save_xlsx(&sheets, &edits, ask.confirmed, true, &raw, &mut budget)?;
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
            confirm.push(String::from(workbook::CONFIRM_MANUAL_RECALC));
        }
        if confirm.is_empty() {
            if report.written == 0 && !edits.is_empty() {
                return Err(String::from("none of these cells could be changed"));
            }
            std::fs::write(&ask.to, &report.file).map_err(|e| e.to_string())?;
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

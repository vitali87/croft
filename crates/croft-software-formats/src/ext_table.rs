//! The tables an extension's program reads (#3095) as the grid shows them:
//! one worksheet per table, a page at a time, as the SQLite browser's are.

use std::collections::HashSet;

use crate::ext_proto::{TablePage, Tables};
use crate::sheet::{
    SheetData, SheetKind, SheetView, TableProgram, sheet_data_from_parts, view_from_sheets,
};
use crate::sqlite_view::{mark_nulls, page_label};

/// The most cells one answer may fill the grid with. A row with too few cells is
/// filled up, so a small answer can stand for any number of them.
const MAX_CELLS: usize = 2_000_000;

fn check_size<'a>(pages: impl Iterator<Item = &'a TablePage>) -> Result<(), String> {
    let cells = pages.fold(0usize, |sum, page| {
        sum.saturating_add(page.columns.len().saturating_mul(page.rows.len().max(1)))
    });
    if cells > MAX_CELLS {
        return Err(format!(
            "it answered with {cells} cells, more than the {MAX_CELLS} croft shows at once"
        ));
    }
    Ok(())
}

/// Page `page` of the table at `idx` in `program`'s view, as the sheet the
/// grid shows.
pub fn sheet(
    program: &TableProgram,
    idx: usize,
    page: usize,
    got: TablePage,
) -> Result<SheetData, String> {
    check_size(std::iter::once(&got))?;
    let label = program
        .labels
        .get(idx)
        .map(String::as_str)
        .unwrap_or_default();
    let name = page_label(label, page, program.page_rows, got.rows.len(), got.more);
    let columns = got.columns.len();
    let mut nulls = HashSet::new();
    let rows = got
        .rows
        .into_iter()
        .enumerate()
        .map(|(r, mut cells)| {
            // One cell per column, whatever the program sent.
            cells.resize(columns, None);
            cells
                .into_iter()
                .enumerate()
                .map(|(c, cell)| {
                    cell.unwrap_or_else(|| {
                        nulls.insert((r, c));
                        String::new()
                    })
                })
                .collect()
        })
        .collect();
    let mut data = sheet_data_from_parts(name, got.columns, rows);
    data.row_base = page * program.page_rows;
    mark_nulls(&mut data, nulls);
    Ok(data)
}

/// The view over what the program behind viewer `key` read from a file of
/// `byte_size` bytes.
pub fn view(key: &str, byte_size: u64, read: Tables) -> Result<SheetView, String> {
    if read.tables.is_empty() {
        return Err(String::from("there are no tables in this file"));
    }
    check_size(read.tables.iter().map(|t| &t.first))?;
    let program = TableProgram {
        key: key.to_string(),
        page_rows: read.page_rows.max(1),
        labels: read
            .tables
            .iter()
            .map(|t| t.label.clone().unwrap_or_else(|| t.name.clone()))
            .collect(),
        stale: false,
        behind: false,
        approval: String::new(),
        waiting: None,
    };
    let mut pages = Vec::new();
    let mut sheets = Vec::new();
    for (idx, table) in read.tables.into_iter().enumerate() {
        pages.push((table.name, 0));
        sheets.push(match table.error {
            Some(why) => sheet_data_from_parts(
                format!("{}: {why}", program.labels[idx]),
                Vec::new(),
                Vec::new(),
            ),
            None => sheet(&program, idx, 0, table.first)?,
        });
    }
    let mut view = view_from_sheets(SheetKind::Program, byte_size, sheets);
    view.sqlite_pages = pages;
    view.program = Some(program);
    Ok(view)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ext_proto::Table;

    fn row(cells: &[Option<&str>]) -> Vec<Option<String>> {
        cells.iter().map(|c| c.map(str::to_string)).collect()
    }

    #[test]
    fn tables_become_sheets_with_their_place_nulls_and_errors() {
        let read = Tables {
            page_rows: 2,
            tables: vec![
                Table {
                    name: String::from("t1"),
                    label: Some(String::from("Fruit")),
                    error: None,
                    first: TablePage {
                        columns: vec![String::from("id"), String::from("name")],
                        rows: vec![row(&[Some("1"), None]), row(&[Some("2")])],
                        more: true,
                    },
                },
                Table {
                    name: String::from("t2"),
                    label: None,
                    error: Some(String::from("it is damaged")),
                    first: TablePage::default(),
                },
            ],
        };
        let view = view("lite/tables", 9, read).unwrap();
        assert_eq!(view.kind, SheetKind::Program);
        assert!(view.kind.paged() && !view.editable());
        assert_eq!(view.sheets[0].name, "Fruit: rows 1-2, more follow");
        assert_eq!(view.sheets[0].rows[1], ["2", ""], "a short row is filled");
        assert_eq!(
            view.sheets[0].null_cells,
            HashSet::from([(0, 1), (1, 1)]),
            "missing values read apart from empty ones"
        );
        assert_eq!(view.sheets[1].name, "t2: it is damaged");
        assert_eq!(view.sqlite_pages[1], (String::from("t2"), 0));

        let last = TablePage {
            columns: vec![String::from("id")],
            rows: vec![row(&[Some("3")])],
            more: false,
        };
        let program = view.program.unwrap();
        let wide = TablePage {
            columns: vec![String::new(); 10_000],
            rows: vec![Vec::new(); 10_000],
            more: false,
        };
        let why = super::sheet(&program, 0, 1, wide.clone()).unwrap_err();
        assert!(why.contains("100000000 cells"), "{why}");
        let table = |first| Table {
            name: String::from("t"),
            label: None,
            error: None,
            first,
        };
        let read = Tables {
            page_rows: 1,
            tables: vec![table(wide)],
        };
        assert!(super::view("lite/tables", 0, read).is_err());
        let sheet = sheet(&program, 0, 1, last).unwrap();
        assert_eq!(
            (sheet.name.as_str(), sheet.row_base),
            ("Fruit: rows 3-3", 2)
        );

        let none = Tables {
            page_rows: 2,
            tables: Vec::new(),
        };
        assert!(super::view("lite/tables", 0, none).is_err());
    }
}

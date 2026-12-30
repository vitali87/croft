//! The tables an extension's program reads (#3095) as the grid shows them:
//! one worksheet per table, a page at a time.

use std::collections::HashSet;

use crate::ext_proto::{TablePage, Tables};
use crate::sheet::{
    SheetData, SheetKind, SheetView, TableProgram, sheet_data_from_parts, view_from_sheets,
};

/// The most cells one answer may fill the grid with. A row with too few cells is
/// filled up, so a small answer can stand for any number of them.
pub const MAX_CELLS: usize = 2_000_000;

/// What the grid shows for a missing value.
pub const NULL_LABEL: &str = "NULL";

/// Show the cells at `nulls` as [`NULL_LABEL`], in columns wide enough for it.
fn mark_nulls(data: &mut SheetData, nulls: HashSet<(usize, usize)>) {
    for &(_, col) in &nulls {
        if let Some(w) = data.col_widths.get_mut(col) {
            *w = (*w).max(NULL_LABEL.len() as u16);
        }
    }
    data.null_cells = nulls;
}

/// The sheet name for a table page: honest about position, and about more
/// rows following without claiming a total nobody counted.
fn page_label(table: &str, page: usize, page_rows: usize, got: usize, more: bool) -> String {
    if page == 0 && !more {
        return format!("{table}: {got} rows");
    }
    let first = page * page_rows + 1;
    let last = page * page_rows + got;
    let tail = if more { ", more follow" } else { "" };
    format!("{table}: rows {first}-{last}{tail}")
}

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
    let there = |(row, column, _): &(usize, usize, String)| {
        (data.rows.get(*row)).is_some_and(|cells| *column < cells.len())
    };
    data.raw_values = (got.stored.into_iter().filter(there))
        .map(|(row, column, value)| ((row, column), value))
        .collect();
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
        unread: (read.tables.iter())
            .map(|t| t.error.is_none() && t.first.unread())
            .collect(),
        waiting: None,
        editable: (read.tables.iter())
            .map(|t| t.editable && t.error.is_none())
            .collect(),
        starts: read.tables.iter().map(|t| t.starts).collect(),
        sizes: read.tables.iter().map(|t| t.size).collect(),
        kept: Vec::new(),
        confirm: None,
    };
    let mut pages = Vec::new();
    let mut sheets = Vec::new();
    for (idx, table) in read.tables.into_iter().enumerate() {
        pages.push((table.name, 0));
        let unread = program.unread[idx].then(|| String::from("not read yet"));
        sheets.push(match table.error.or(unread) {
            Some(why) => sheet_data_from_parts(
                format!("{}: {why}", program.labels[idx]),
                Vec::new(),
                Vec::new(),
            ),
            None => sheet(&program, idx, 0, table.first)?,
        });
    }
    let mut view = view_from_sheets(SheetKind::Program, byte_size, sheets);
    view.table_pages = pages;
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
                    editable: false,
                    starts: None,
                    size: None,
                    first: TablePage {
                        columns: vec![String::from("id"), String::from("name")],
                        rows: vec![row(&[Some("1"), None]), row(&[Some("2")])],
                        more: true,
                        stored: Vec::new(),
                    },
                },
                Table {
                    name: String::from("t2"),
                    label: None,
                    error: Some(String::from("it is damaged")),
                    editable: false,
                    starts: None,
                    size: None,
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
        assert_eq!(view.table_pages[1], (String::from("t2"), 0));

        let last = TablePage {
            columns: vec![String::from("id")],
            rows: vec![row(&[Some("3")])],
            more: false,
            stored: Vec::new(),
        };
        let program = view.program.unwrap();
        let wide = TablePage {
            columns: vec![String::new(); 10_000],
            rows: vec![Vec::new(); 10_000],
            more: false,
            stored: Vec::new(),
        };
        let why = super::sheet(&program, 0, 1, wide.clone()).unwrap_err();
        assert!(why.contains("100000000 cells"), "{why}");
        let table = |first| Table {
            name: String::from("t"),
            label: None,
            error: None,
            editable: false,
            starts: None,
            size: None,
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

        let read = Tables {
            page_rows: 1,
            tables: vec![table(TablePage::not_read())],
        };
        let later = super::view("lite/tables", 0, read).unwrap();
        assert_eq!(later.sheets[0].name, "t: not read yet");
        assert_eq!(later.program.unwrap().unread, [true]);

        let none = Tables {
            page_rows: 2,
            tables: Vec::new(),
        };
        assert!(super::view("lite/tables", 0, none).is_err());
    }

    /// Edits follow the page they are on, and the cell editor starts from what the
    /// file holds.
    #[test]
    fn unsaved_cells_stay_with_their_rows() {
        let page = |cells: &[Option<&str>]| TablePage {
            columns: vec![String::from("share")],
            rows: cells.iter().map(|c| row(&[*c])).collect(),
            more: true,
            stored: vec![(0, 0, String::from("0.21")), (9, 0, String::from("9"))],
        };
        let table = Table {
            name: String::from("t"),
            label: None,
            error: None,
            editable: true,
            starts: None,
            size: None,
            first: page(&[Some("21%"), None]),
        };
        let read = Tables {
            page_rows: 2,
            tables: vec![table],
        };
        let mut view = super::view("lite/tables", 0, read.clone()).unwrap();
        assert!(view.editable());
        assert_eq!(view.sheets[0].raw_values.len(), 1, "one is not on the page");
        assert_eq!(view.sheets[0].cell_value(0, 0), "0.21");

        view.sheets[0].cur_row = 1;
        let typed = |value: &str| {
            Some(crate::sheet::CellEdit {
                value: value.to_string(),
                cursor: 0,
            })
        };
        view.editing = typed("");
        view.commit_edit();
        assert!(!view.dirty, "it is as missing as before");
        view.editing = typed("b");
        view.commit_edit();
        assert!(view.dirty && view.sheets[0].null_cells.is_empty());
        assert!(view.step_history(false));
        assert!(!view.dirty && view.sheets[0].null_cells.contains(&(1, 0)));
        assert!(view.step_history(true));

        let next = sheet(view.program.as_ref().unwrap(), 0, 1, page(&[Some("c")]));
        view.show_page(0, 1, next.unwrap());
        assert!(view.dirty && view.cell_edits.is_empty());
        view.editing = typed("C");
        view.commit_edit();
        let edits = view.table_edits();
        let places: Vec<_> = edits.iter().map(|e| (e.row, e.value.as_str())).collect();
        assert_eq!(places, [(1, "b"), (2, "C")]);

        // One is saved, the other was edited again since.
        let mut saved = edits.clone();
        saved[1].value = String::from("c2");
        view.note_saved_cells(&saved);
        assert!(view.dirty);
        assert_eq!(view.table_edits(), edits[1..]);
        view.note_saved_cells(&edits);
        assert!(!view.dirty);

        let mut again = super::view("lite/tables", 0, read).unwrap();
        view.restore_table_edits(edits);
        again.take_edits_of(view);
        assert_eq!(again.sheets[0].cell(1, 0), "b");
        assert!(again.dirty && again.program.as_ref().unwrap().kept.len() == 1);
        again.drop_table_edits();
        assert!(!again.dirty && again.table_edits().is_empty());
    }
}

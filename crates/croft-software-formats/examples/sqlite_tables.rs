//! An extension program that shows SQLite files as tables (#3095): what a
//! `[runtime]` with `tables = [...]` runs. docs/EXTENSIONS.md installs it.

use std::path::Path;

use croft_software_formats::ext_proto::{FileSource, Table, TablePage, Tables, serve};
use croft_software_formats::sqlite_view::{self, ROW_CAP};

pub struct Sqlite;

impl FileSource for Sqlite {
    fn open(&mut self, path: &Path) -> Result<Tables, String> {
        let view = sqlite_view::open_database(path)?;
        let tables = view
            .sqlite_pages
            .into_iter()
            .map(|(name, _)| match self.page(path, &name, 0) {
                Ok(first) => Table {
                    name,
                    label: None,
                    error: None,
                    editable: false,
                    first,
                },
                Err(why) => Table {
                    name,
                    label: None,
                    error: Some(why),
                    editable: false,
                    first: TablePage::default(),
                },
            })
            .collect();
        Ok(Tables {
            page_rows: ROW_CAP,
            tables,
        })
    }

    fn page(&mut self, path: &Path, table: &str, page: usize) -> Result<TablePage, String> {
        let got = sqlite_view::table_page(path, table, page)?;
        let nulls = got.nulls;
        let rows = got.rows.into_iter().enumerate().map(|(r, cells)| {
            let cells = cells.into_iter().enumerate();
            cells
                .map(|(c, cell)| (!nulls.contains(&(r, c))).then_some(cell))
                .collect()
        });
        Ok(TablePage {
            columns: got.headers,
            rows: rows.collect(),
            more: got.more,
            stored: Vec::new(),
        })
    }

    fn last_page(&mut self, path: &Path, table: &str) -> Result<usize, String> {
        sqlite_view::last_page(path, table)
    }
}

fn main() -> std::io::Result<()> {
    serve(std::io::stdin().lock(), std::io::stdout(), &mut Sqlite)
}

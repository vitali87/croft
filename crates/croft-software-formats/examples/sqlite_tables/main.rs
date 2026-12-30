//! An extension program that shows SQLite files as tables (#3095): what a
//! `[runtime]` with `tables = [...]` runs. docs/EXTENSIONS.md installs it.

mod database;

use std::path::Path;

use croft_software_formats::ext_proto::{FileSource, TablePage, Tables, serve};

struct Sqlite;

impl FileSource for Sqlite {
    fn open(&mut self, path: &Path) -> Result<Tables, String> {
        database::open(path)
    }

    fn page(&mut self, path: &Path, table: &str, page: usize) -> Result<TablePage, String> {
        database::page(path, table, page)
    }

    fn last_page(&mut self, path: &Path, table: &str) -> Result<usize, String> {
        database::last_page(path, table)
    }
}

fn main() -> std::io::Result<()> {
    serve(std::io::stdin().lock(), std::io::stdout(), &mut Sqlite)
}

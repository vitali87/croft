//! The tables of a SQLite file (#182), read-only: databases open with
//! SQLITE_OPEN_READONLY, so they are never changed or created (readers still
//! take SQLite's shared read locks while a query runs).

use std::path::Path;
use std::time::{Duration, Instant};

use croft_software_formats::ext_proto::{Table, TablePage, Tables};
use croft_software_formats::sheet::format_float;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags};

/// Rows to a page.
const PAGE_ROWS: usize = 500;

/// How long one query over a view may run before it is stopped (#1002). A
/// view is a query the database file defines, and `LIMIT` bounds the rows
/// it returns, not the work behind them: an aggregate over a huge join, or
/// a recursive CTE that never ends, would otherwise never let the file open,
/// since every view's first page is fetched then.
const VIEW_BUDGET: Duration = Duration::from_secs(1);

fn connect(path: &Path) -> Result<Connection, String> {
    Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| e.to_string())
}

/// A read-only connection for querying `table`. A view's queries are stopped
/// once they run past [`VIEW_BUDGET`].
fn open_for(path: &Path, table: &str) -> Result<Connection, String> {
    let conn = connect(path)?;
    if is_view(&conn, table) {
        let start = Instant::now();
        conn.progress_handler(10_000, Some(move || start.elapsed() > VIEW_BUDGET))
            .map_err(|e| e.to_string())?;
    }
    Ok(conn)
}

/// A query error as the reader sees it: a view stopped by
/// [`VIEW_BUDGET`] says so rather than SQLite's bare "interrupted".
fn query_error(e: rusqlite::Error) -> String {
    if e.sqlite_error_code() == Some(rusqlite::ErrorCode::OperationInterrupted) {
        format!(
            "stopped after {} s: the view takes too long to compute",
            VIEW_BUDGET.as_secs()
        )
    } else {
        e.to_string()
    }
}

fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Page `page` of a table or view.
pub fn page(path: &Path, table: &str, page: usize) -> Result<TablePage, String> {
    let conn = open_for(path, table)?;
    let table = quoted(table);
    // One row past the page says whether more follow. SQLite keeps no row count,
    // so `COUNT(*)` would read a whole table to turn one page.
    let offset = page * PAGE_ROWS;
    let probe = PAGE_ROWS + 1;
    let mut stmt = conn
        .prepare(&format!(
            "SELECT * FROM {table} LIMIT {probe} OFFSET {offset}"
        ))
        .map_err(query_error)?;
    let columns: Vec<String> = (stmt.column_names().into_iter())
        .map(str::to_string)
        .collect();
    let mut rows = Vec::new();
    let mut found = stmt.query([]).map_err(query_error)?;
    while let Some(row) = found.next().map_err(query_error)? {
        let cells = (0..columns.len()).map(|i| {
            Ok(match row.get_ref(i)? {
                ValueRef::Null => None,
                ValueRef::Integer(v) => Some(v.to_string()),
                // 1e-50 is not cut at the column width into a row of zeros (#1143).
                ValueRef::Real(v) => Some(format_float(v)),
                ValueRef::Text(t) => Some(String::from_utf8_lossy(t).into_owned()),
                ValueRef::Blob(b) => Some(format!("<blob {} bytes>", b.len())),
            })
        });
        rows.push(cells.collect::<Result<Vec<_>, _>>().map_err(query_error)?);
    }
    let more = rows.len() > PAGE_ROWS;
    rows.truncate(PAGE_ROWS);
    Ok(TablePage {
        columns,
        rows,
        more,
        stored: Vec::new(),
    })
}

/// The index of a table's last page (#1222). Counting reads the whole table, so
/// it is only done when the reader asks for the end.
pub fn last_page(path: &Path, table: &str) -> Result<usize, String> {
    let conn = open_for(path, table)?;
    let count = format!("SELECT count(*) FROM {}", quoted(table));
    let rows: i64 = conn
        .query_row(&count, [], |r| r.get(0))
        .map_err(query_error)?;
    Ok((rows.max(1) as usize - 1) / PAGE_ROWS)
}

/// Every table and view with its first page. One that cannot be read, such as a
/// view over a table that is gone, says why and leaves the others alone.
pub fn open(path: &Path) -> Result<Tables, String> {
    let conn = connect(path)?;
    let mut stmt = conn
        .prepare(
            "SELECT name FROM sqlite_master WHERE type IN ('table', 'view') \
             AND name NOT LIKE 'sqlite_%' ORDER BY name",
        )
        .map_err(|e| e.to_string())?;
    let names = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .and_then(Iterator::collect::<Result<Vec<_>, _>>)
        .map_err(|e| e.to_string())?;
    let tables = names.into_iter().map(|name| {
        let (first, error) = match page(path, &name, 0) {
            Ok(first) => (first, None),
            Err(why) => (TablePage::default(), Some(why)),
        };
        Table {
            label: is_view(&conn, &name).then(|| format!("{name} (view)")),
            name,
            error,
            editable: false,
            first,
        }
    });
    Ok(Tables {
        page_rows: PAGE_ROWS,
        tables: tables.collect(),
    })
}

/// Whether `name` is a view rather than a table.
fn is_view(conn: &Connection, name: &str) -> bool {
    conn.query_row(
        "SELECT type FROM sqlite_master WHERE name = ?1",
        [name],
        |r| r.get::<_, String>(0),
    )
    .is_ok_and(|t| t == "view")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(dir: &tempfile::TempDir, name: &str, sql: &str) -> std::path::PathBuf {
        let path = dir.path().join(name);
        Connection::open(&path).unwrap().execute_batch(sql).unwrap();
        path
    }

    fn cell(page: &TablePage, row: usize, column: usize) -> Option<&str> {
        page.rows[row][column].as_deref()
    }

    /// SQL for a table `name` with a row for each of 1..=n.
    fn numbers(name: &str, n: usize) -> String {
        format!(
            "CREATE TABLE {name} (n INTEGER); WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL \
             SELECT x+1 FROM c WHERE x < {n}) INSERT INTO {name} SELECT x FROM c;"
        )
    }

    #[test]
    fn tables_come_with_typed_cells() {
        let tmp = tempfile::tempdir().unwrap();
        let p = with(
            &tmp,
            "d.sqlite",
            "CREATE TABLE fruit (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT, price REAL, pic BLOB);
             INSERT INTO fruit (name, price, pic) VALUES ('apple', 1.5, x'00ff'), ('pear', NULL, NULL);
             CREATE TABLE empty_t (a TEXT);",
        );
        let read = open(&p).unwrap();
        let names: Vec<&str> = read.tables.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["empty_t", "fruit"], "sqlite_% internals excluded");
        let fruit = &read.tables[1].first;
        assert_eq!(fruit.columns, ["id", "name", "price", "pic"]);
        assert_eq!(cell(fruit, 0, 1), Some("apple"));
        assert_eq!(cell(fruit, 0, 2), Some("1.5"));
        assert_eq!(cell(fruit, 0, 3), Some("<blob 2 bytes>"));
        assert_eq!(cell(fruit, 1, 2), None, "NULL");
        assert!(!fruit.more);
    }

    #[test]
    fn very_small_and_very_large_reals_read_in_exponent_notation() {
        // #1143: positional 1e-50 was cut at the column width to zeros.
        let tmp = tempfile::tempdir().unwrap();
        let p = with(
            &tmp,
            "sci.db",
            "CREATE TABLE m (value REAL);
             INSERT INTO m VALUES (6.62607015e-34), (6.02214076e23), (1e-50), (3.14159), (0.0);",
        );
        let m = page(&p, "m", 0).unwrap();
        let values: Vec<&str> = (0..5).filter_map(|r| cell(&m, r, 0)).collect();
        assert_eq!(
            values,
            ["6.62607015e-34", "6.02214076e23", "1e-50", "3.14159", "0"]
        );
    }

    /// #1002: NULL reads apart from `''`, text keeps its newlines and tabs, and
    /// views are listed beside the tables, labelled, and paged the same way. A
    /// view over a dropped table says why, and the file still opens.
    #[test]
    fn nulls_views_and_multiline_text_come_through() {
        let tmp = tempfile::tempdir().unwrap();
        let p = with(
            &tmp,
            "shop.db",
            "CREATE TABLE customers (name TEXT, country TEXT, notes TEXT);
             INSERT INTO customers VALUES ('Ann', NULL, ''), ('Bo', '', 'line1' || char(10) || 'line2' || char(9) || 'tabbed');
             CREATE TABLE orders (id INTEGER, total REAL);
             INSERT INTO orders VALUES (1, 5.0), (2, 250.0);
             CREATE VIEW big_orders AS SELECT id FROM orders WHERE total > 100;
             CREATE TABLE gone (a INTEGER);
             CREATE VIEW stale AS SELECT a FROM gone;
             DROP TABLE gone;",
        );
        let read = open(&p).unwrap();
        let names: Vec<_> = (read.tables.iter())
            .map(|t| (t.name.as_str(), t.label.as_deref(), t.error.is_some()))
            .collect();
        assert_eq!(
            names,
            [
                ("big_orders", Some("big_orders (view)"), false),
                ("customers", None, false),
                ("orders", None, false),
                ("stale", Some("stale (view)"), true),
            ]
        );
        assert_eq!(cell(&read.tables[0].first, 0, 0), Some("2"));
        let customers = &read.tables[1].first;
        assert_eq!(cell(customers, 0, 1), None, "Ann's country is NULL");
        assert_eq!(cell(customers, 1, 1), Some(""), "Bo's is ''");
        assert_eq!(cell(customers, 0, 2), Some(""), "Ann's notes are ''");
        assert_eq!(cell(customers, 1, 2), Some("line1\nline2\ttabbed"));
        assert_eq!(last_page(&p, "big_orders"), Ok(0));
    }

    #[test]
    fn a_full_page_says_more_rows_follow() {
        let tmp = tempfile::tempdir().unwrap();
        let p = with(&tmp, "big.sqlite", &numbers("t", PAGE_ROWS + 7));
        let first = page(&p, "t", 0).unwrap();
        assert_eq!((first.rows.len(), first.more), (PAGE_ROWS, true));
        let next = page(&p, "t", 1).unwrap();
        assert_eq!((next.rows.len(), next.more), (7, false));
        assert_eq!(cell(&next, 0, 0), Some("501"));
    }

    /// #1002 review: a view is a query the file defines, and one that never
    /// returns a row must not keep the file from opening. It is stopped at
    /// [`VIEW_BUDGET`] and says so; the tables still open.
    #[test]
    fn a_view_that_never_finishes_is_stopped() {
        let tmp = tempfile::tempdir().unwrap();
        let p = with(
            &tmp,
            "forever.db",
            "CREATE TABLE t (a INTEGER); INSERT INTO t VALUES (1);
             CREATE VIEW forever AS
               WITH RECURSIVE r(x) AS (VALUES(1) UNION ALL SELECT x FROM r)
               SELECT count(*) FROM r;",
        );
        let start = Instant::now();
        let read = open(&p).unwrap();
        assert!(start.elapsed() < VIEW_BUDGET * 5, "{:?}", start.elapsed());
        let why = read.tables[0].error.as_deref().unwrap();
        assert!(why.starts_with("stopped after"), "{why}");
        assert_eq!(read.tables[1].first.rows.len(), 1);
        let err = last_page(&p, "forever").unwrap_err();
        assert!(err.starts_with("stopped after"), "{err}");
    }

    /// #1222: the last page's index, and 0 for an empty or one-page table.
    #[test]
    fn last_page_is_where_the_tables_rows_end() {
        let tmp = tempfile::tempdir().unwrap();
        let sql = [
            numbers("t", 2 * PAGE_ROWS + 7),
            numbers("full_page", PAGE_ROWS),
            String::from("CREATE TABLE e (n INTEGER);"),
        ];
        let p = with(&tmp, "pages.sqlite", &sql.concat());
        assert_eq!(last_page(&p, "t"), Ok(2));
        assert_eq!(last_page(&p, "full_page"), Ok(0), "exactly one page");
        assert_eq!(last_page(&p, "e"), Ok(0));
        assert!(last_page(&p, "missing").is_err());
    }

    #[test]
    fn a_non_database_reports_instead_of_crashing() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("junk.db");
        std::fs::write(&p, b"not a database at all").unwrap();
        assert!(open(&p).is_err());
    }

    #[test]
    fn readonly_never_creates_a_file() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("absent.sqlite");
        assert!(open(&p).is_err());
        assert!(!p.exists());
    }
}

//! What croft and an extension's program say to each other (#3095).
//!
//! croft starts the program and writes JSON-RPC 2.0 requests to its stdin, one
//! compact JSON object per line; the program answers on stdout the same way.
//! Anything it writes to stderr is a log, whose last line croft shows if the
//! program dies. Closed stdin means croft is done with it: exit.
//!
//! The first request is `initialize`. The rest carry everything they need, a
//! file's path included, so a program keeps nothing between requests and one
//! that was stopped or crashed is simply started again. That is also how a
//! request is cancelled.
//!
//! A program says what to show and croft draws it, with the user's theme and
//! shortcuts. So far it can show tables: it implements [`TableSource`] and
//! hands it to [`serve`]. docs/EXTENSIONS.md has the messages for programs not
//! written in Rust.

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

/// The protocol's version: the `api_version` of a manifest whose program
/// speaks it.
pub const VERSION: u32 = 2;

pub const INITIALIZE: &str = "initialize";
pub const TABLES_OPEN: &str = "tables/open";
pub const TABLES_PAGE: &str = "tables/page";
pub const TABLES_LAST_PAGE: &str = "tables/last_page";

/// The params of [`INITIALIZE`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Initialize {
    pub protocol: u32,
    /// croft's own version, for the program's log.
    pub croft: String,
}

/// The program's answer to [`INITIALIZE`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Initialized {
    pub protocol: u32,
}

/// The params of [`TABLES_OPEN`], answered with [`Tables`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenTables {
    pub path: PathBuf,
}

/// The params of [`TABLES_PAGE`], answered with a [`TablePage`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetPage {
    pub path: PathBuf,
    /// The [`Table::name`] it is a page of.
    pub table: String,
    /// Counted from 0.
    pub page: usize,
}

/// The params of [`TABLES_LAST_PAGE`], answered with [`LastPage`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetLastPage {
    pub path: PathBuf,
    pub table: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastPage {
    pub page: usize,
}

/// A file as tables, each with its first page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tables {
    /// How many rows a full page holds.
    pub page_rows: usize,
    pub tables: Vec<Table>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Table {
    /// What later requests call it.
    pub name: String,
    /// What the reader sees; the name when it is left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Why this one table cannot be read, when the others can.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default)]
    pub first: TablePage,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TablePage {
    pub columns: Vec<String>,
    /// One cell per column; `null` is a missing value, drawn apart from an
    /// empty one.
    pub rows: Vec<Vec<Option<String>>>,
    /// Whether rows follow this page.
    pub more: bool,
}

/// A program that shows files as tables. An error is the message the reader
/// gets.
pub trait TableSource {
    fn open(&mut self, path: &Path) -> Result<Tables, String>;
    fn page(&mut self, path: &Path, table: &str, page: usize) -> Result<TablePage, String>;
    fn last_page(&mut self, path: &Path, table: &str) -> Result<usize, String>;
}

/// Answer croft's requests until it closes `input`: a program's whole `main`,
/// with its stdin and stdout.
pub fn serve(
    input: impl BufRead,
    mut output: impl Write,
    source: &mut impl TableSource,
) -> std::io::Result<()> {
    for line in input.lines() {
        let line = line?;
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        // A message with no id wants no answer.
        let (Some(id), Some(method)) = (message.get("id"), message["method"].as_str()) else {
            continue;
        };
        let reply = match answer(method, &message["params"], source) {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            Err((code, why)) => json!({
                "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": why }
            }),
        };
        serde_json::to_writer(&mut output, &reply)?;
        output.write_all(b"\n")?;
        output.flush()?;
    }
    Ok(())
}

const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
/// The request was understood and could not be done.
const FAILED: i64 = -32000;

fn answer(
    method: &str,
    params: &Value,
    source: &mut impl TableSource,
) -> Result<Value, (i64, String)> {
    let failed = |why| (FAILED, why);
    let result = match method {
        INITIALIZE => json!(Initialized { protocol: VERSION }),
        TABLES_OPEN => {
            let ask: OpenTables = read(params)?;
            json!(source.open(&ask.path).map_err(failed)?)
        }
        TABLES_PAGE => {
            let ask: GetPage = read(params)?;
            json!(
                source
                    .page(&ask.path, &ask.table, ask.page)
                    .map_err(failed)?
            )
        }
        TABLES_LAST_PAGE => {
            let ask: GetLastPage = read(params)?;
            let page = source.last_page(&ask.path, &ask.table).map_err(failed)?;
            json!(LastPage { page })
        }
        _ => return Err((METHOD_NOT_FOUND, format!("unknown request {method:?}"))),
    };
    Ok(result)
}

fn read<T: DeserializeOwned>(params: &Value) -> Result<T, (i64, String)> {
    T::deserialize(params).map_err(|e| (INVALID_PARAMS, e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct OneTable;

    impl TableSource for OneTable {
        fn open(&mut self, path: &Path) -> Result<Tables, String> {
            if path != Path::new("/data/a.tbl") {
                return Err(String::from("not a table"));
            }
            Ok(Tables {
                page_rows: 2,
                tables: vec![Table {
                    name: String::from("fruit"),
                    label: None,
                    error: None,
                    first: self.page(path, "fruit", 0)?,
                }],
            })
        }

        fn page(&mut self, _: &Path, _: &str, page: usize) -> Result<TablePage, String> {
            Ok(TablePage {
                columns: vec![String::from("name")],
                rows: vec![vec![Some(format!("row {page}"))], vec![None]],
                more: page == 0,
            })
        }

        fn last_page(&mut self, _: &Path, _: &str) -> Result<usize, String> {
            Ok(1)
        }
    }

    /// The wire format is what programs in other languages are written
    /// against, so the exact JSON is asserted.
    #[test]
    fn requests_are_answered_in_order_and_mistakes_are_named() {
        let asked = [
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocol":2,"croft":"1.0"}}"#,
            "not json",
            r#"{"jsonrpc":"2.0","method":"later/notice"}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tables/open","params":{"path":"/data/a.tbl"}}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"tables/open","params":{"path":"/data/b"}}"#,
            r#"{"jsonrpc":"2.0","id":4,"method":"tables/page","params":{"path":"/data/a.tbl","table":"fruit","page":1}}"#,
            r#"{"jsonrpc":"2.0","id":5,"method":"tables/last_page","params":{"path":"/data/a.tbl","table":"fruit"}}"#,
            r#"{"jsonrpc":"2.0","id":6,"method":"tables/page","params":{}}"#,
            r#"{"jsonrpc":"2.0","id":7,"method":"trees/open","params":{}}"#,
        ]
        .join("\n");
        let mut out = Vec::new();
        serve(asked.as_bytes(), &mut out, &mut OneTable).unwrap();
        let replies: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(replies.len(), 7, "{replies:#?}");
        assert_eq!(replies[0]["result"], json!({ "protocol": 2 }));
        assert_eq!(
            replies[1]["result"],
            json!({ "page_rows": 2, "tables": [{ "name": "fruit", "first": {
                "columns": ["name"], "rows": [["row 0"], [null]], "more": true
            }}]})
        );
        assert_eq!(
            replies[2]["error"],
            json!({ "code": FAILED, "message": "not a table" })
        );
        assert_eq!(replies[3]["result"]["rows"][0][0], "row 1");
        assert_eq!(replies[4]["result"], json!({ "page": 1 }));
        assert_eq!(replies[5]["error"]["code"], INVALID_PARAMS);
        assert_eq!(replies[6]["error"]["code"], METHOD_NOT_FOUND);
        for (i, reply) in replies.iter().enumerate() {
            assert_eq!(reply["id"], i + 1);
        }
    }
}

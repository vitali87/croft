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
//! shortcuts. It can show tables and save the cells the user edits, show
//! documents and trees, report the problems in a file, and read the code of a
//! language: its colors, its outline and its parts. A webview can instead
//! supply an HTML panel and answer JSON messages from it.
//! It implements [`FileSource`] and hands it to [`serve`].
//! docs/EXTENSIONS.md has the messages for programs not written in Rust.

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

/// The protocol's version: the `api_version` of a manifest whose program
/// speaks it.
pub const VERSION: u32 = 2;

pub const INITIALIZE: &str = "initialize";
pub const WEBVIEWS_OPEN: &str = "webviews/open";
pub const WEBVIEWS_MESSAGE: &str = "webviews/message";
pub const TABLES_OPEN: &str = "tables/open";
pub const TABLES_PAGE: &str = "tables/page";
pub const TABLES_LAST_PAGE: &str = "tables/last_page";
pub const TABLES_SAVE: &str = "tables/save";
pub const DOCUMENTS_OPEN: &str = "documents/open";
pub const TREES_OPEN: &str = "trees/open";
pub const TREES_SAVE: &str = "trees/save";
pub const PROBLEMS_CHECK: &str = "problems/check";
pub const SYNTAX_HIGHLIGHT: &str = "syntax/highlight";
pub const SYNTAX_OUTLINE: &str = "syntax/outline";
pub const SYNTAX_SELECTION_RANGES: &str = "syntax/selection_ranges";

/// The one message a program sends unasked, with [`Progress`] as its params and
/// no id: how far it is with the request it is answering.
pub const PROGRESS: &str = "progress";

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
    /// Whether its cells can be edited, which [`TABLES_SAVE`] then writes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub editable: bool,
    /// The row and the column of its first header cell in the file, from 0;
    /// `None` when the program does not say. croft before 0.2.354 kept the
    /// unsaved cells of a workbook by their place in the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starts: Option<(usize, usize)>,
    /// How many rows, over all its pages, and columns it has; `None` when the
    /// program does not say. croft puts back no unsaved cell beyond them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<(usize, usize)>,
    /// Left with no columns and `more`, it is not read yet: croft asks for it
    /// when the reader comes to this table, so many tables fit in one answer.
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
    /// What the file holds for a cell shown otherwise, such as `0.21` for `21%`:
    /// the row on this page, the column and the value. Editing the cell starts
    /// from it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stored: Vec<(usize, usize, String)>,
}

impl TablePage {
    /// Whether this stands for a page the program has not read yet.
    pub fn unread(&self) -> bool {
        self.more && self.columns.is_empty() && self.rows.is_empty()
    }

    /// The page of a table that the program is to be asked for.
    pub fn not_read() -> Self {
        Self {
            more: true,
            ..Self::default()
        }
    }
}

/// The params of [`TABLES_SAVE`]: write the file at `path`, with `cells`
/// changed, to `to`, a new file in a folder that exists. croft puts that in the
/// place of `path`. Answered with [`SavedCells`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveCells {
    pub path: PathBuf,
    pub cells: Vec<EditedCell>,
    pub to: PathBuf,
    /// The user has seen what [`SavedCells::confirm`] said about these cells and
    /// saved again.
    #[serde(default)]
    pub confirmed: bool,
}

/// What the user typed in a cell.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct EditedCell {
    /// The [`Table::name`].
    pub table: String,
    /// Counted from 0 at the table's first row, whatever page it is on.
    pub row: usize,
    /// Counted from 0.
    pub column: usize,
    pub value: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedCells {
    /// Something the user should know before this is saved, such as that a
    /// formula will be lost. With it, nothing was written: croft shows it, and
    /// asks again if the user saves once more.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm: Option<String>,
}

/// The params of [`DOCUMENTS_OPEN`], answered with a [`Document`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenDocument {
    pub path: PathBuf,
    /// An empty folder of croft's for the document's pictures, which the
    /// Markdown then names by their file names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pictures: Option<PathBuf>,
}

/// A file as text to read, formatted with Markdown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Document {
    pub markdown: String,
}

/// The params of [`TREES_OPEN`], answered with a [`Tree`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenTree {
    pub path: PathBuf,
}

/// The params of [`TREES_SAVE`]: write what the node `node` holds to `to`, a new
/// file in a folder that exists. Answered with [`Saved`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveNode {
    pub path: PathBuf,
    /// The [`Node::id`].
    pub node: String,
    pub to: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Saved {}

/// The params of [`PROBLEMS_CHECK`], answered with [`Problems`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckFile {
    pub path: PathBuf,
}

/// What is wrong in a file, all of it: it replaces what was reported before.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Problems {
    pub problems: Vec<Problem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Problem {
    /// Counted from 1, as editors show it.
    pub line: u32,
    /// Counted from 1, in characters.
    #[serde(default = "first_column")]
    pub column: u32,
    #[serde(default)]
    pub severity: Severity,
    pub message: String,
}

fn first_column() -> u32 {
    1
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    #[default]
    Error,
    Warning,
    Info,
}

/// The params of [`SYNTAX_HIGHLIGHT`], answered with [`Highlights`]: a buffer as
/// it is now, saved or not. It is asked again after each edit, so a program that
/// remembers the last text and its parse tree answers sooner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HighlightText {
    /// The id of the `[[grammars]]` entry it is written in.
    pub language: String,
    pub text: String,
    /// The bytes that are in view, when the text is long: of what is outside
    /// them, croft uses only the strings and comments, so the rest can be left
    /// out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub within: Option<(usize, usize)>,
}

/// What the parts of a text are.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Highlights {
    /// From the first to the last, none over another. What none covers is plain
    /// text.
    pub spans: Vec<Highlight>,
}

/// The bytes from the first number up to the second, and what they are: a
/// tree-sitter capture name such as `keyword`, `string` or `function.method`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Highlight(pub usize, pub usize, pub std::borrow::Cow<'static, str>);

/// The params of [`SYNTAX_OUTLINE`], answered with an [`Outline`]: a buffer as it
/// is now, as in [`HighlightText`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutlineText {
    pub language: String,
    pub text: String,
}

/// What a text defines: its functions, types and the like.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outline {
    /// Every symbol, each before those it holds.
    pub symbols: Vec<Symbol>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Symbol {
    pub name: String,
    /// `function`, `method`, `class` and so on: what docs/EXTENSIONS.md lists.
    pub kind: std::borrow::Cow<'static, str>,
    /// The bytes of its name, where the reader is taken.
    pub at: (usize, usize),
    /// The bytes of all of it. The caret is in the symbol while it is in them.
    pub range: (usize, usize),
    /// How many symbols it is in.
    #[serde(default)]
    pub depth: u16,
}

/// The params of [`SYNTAX_SELECTION_RANGES`], answered with [`Around`]: what
/// Expand Selection selects next.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartsAround {
    pub language: String,
    pub text: String,
    /// The bytes of each selection. A caret has none: its two numbers are the
    /// same.
    pub selections: Vec<(usize, usize)>,
}

/// For each selection, in their order, the parts of the code that hold it and
/// more: their bytes, the smallest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Around {
    pub ranges: Vec<Vec<(usize, usize)>>,
}

/// How far a program is with what it was asked: croft shows it in the status
/// bar, and waits longer for a program that says it is still at work.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    /// What it is doing, in a few words.
    pub message: String,
    /// How much of it is done, from 0 to 100, if it knows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub percent: Option<u8>,
}

/// What a file is made of, as branches and leaves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tree {
    /// Every node, each before what is under it.
    pub nodes: Vec<Node>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Node {
    /// What later requests call it; no two have the same.
    pub id: String,
    pub label: String,
    /// A few more words, shown at the right: a size, a type, a value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// How many nodes it is under. It is under the last one before it with a
    /// smaller number.
    #[serde(default)]
    pub depth: usize,
    /// Whether it holds a file, which [`TREES_SAVE`] writes out for croft to
    /// open. `label` ends with the file's name.
    #[serde(default)]
    pub file: bool,
}

/// Open the panel declared in the manifest. Each tab gets an opaque instance id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenWebview {
    pub panel: String,
    pub instance: String,
}

/// A self-contained HTML document, including any styles and scripts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Webview {
    pub html: String,
}

/// A JSON value from a panel with messaging enabled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebviewMessage {
    pub panel: String,
    pub instance: String,
    pub body: Value,
}

/// A JSON value sent back to the same instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebviewReply {
    pub body: Value,
}

/// What a program can show. It has the methods for what its manifest
/// says. An error is the message the reader gets.
pub trait FileSource {
    fn open_webview(&mut self, _ask: &OpenWebview) -> Result<Webview, String> {
        Err(String::from("this extension has no webviews"))
    }

    fn webview_message(&mut self, _ask: &WebviewMessage) -> Result<WebviewReply, String> {
        Err(String::from("this extension takes no webview messages"))
    }

    fn open(&mut self, _path: &Path) -> Result<Tables, String> {
        Err(String::from(NO_TABLES))
    }

    fn page(&mut self, _path: &Path, _table: &str, _page: usize) -> Result<TablePage, String> {
        Err(String::from(NO_TABLES))
    }

    fn last_page(&mut self, _path: &Path, _table: &str) -> Result<usize, String> {
        Err(String::from(NO_TABLES))
    }

    /// Write the file with the cells changed to `ask.to`, or say what the user
    /// should confirm first.
    fn save_cells(&mut self, _ask: &SaveCells) -> Result<SavedCells, String> {
        Err(String::from("this extension saves no tables"))
    }

    /// `pictures` is where the document's pictures go, if croft has a place.
    fn document(&mut self, _path: &Path, _pictures: Option<&Path>) -> Result<Document, String> {
        Err(String::from("this extension shows no documents"))
    }

    fn tree(&mut self, _path: &Path) -> Result<Tree, String> {
        Err(String::from(NO_TREES))
    }

    fn check(&mut self, _path: &Path) -> Result<Problems, String> {
        Err(String::from("this extension checks no files"))
    }

    /// What the parts of the text are.
    fn highlight(&mut self, _ask: &HighlightText) -> Result<Highlights, String> {
        Err(String::from("this extension colors no code"))
    }

    /// What the text defines.
    fn outline(&mut self, _ask: &OutlineText) -> Result<Outline, String> {
        Err(String::from("this extension outlines no code"))
    }

    /// The parts of the text that hold each selection.
    fn parts_around(&mut self, _ask: &PartsAround) -> Result<Around, String> {
        Err(String::from("this extension knows no parts of code"))
    }

    /// Write the file that `node` holds to `to`.
    fn save_node(&mut self, _path: &Path, _node: &str, _to: &Path) -> Result<(), String> {
        Err(String::from(NO_TREES))
    }
}

const NO_TABLES: &str = "this extension shows no tables";
const NO_TREES: &str = "this extension shows no trees";

/// Answer croft's requests until it closes `input`: a program's whole `main`,
/// with its stdin and stdout.
pub fn serve(
    input: impl BufRead,
    mut output: impl Write,
    source: &mut impl FileSource,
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

/// Tell croft how far the program is with the request it is answering, for a
/// [`FileSource`] that takes long. `output` is where [`serve`] writes: stdout.
pub fn report(mut output: impl Write, progress: &Progress) -> std::io::Result<()> {
    let line = json!({ "jsonrpc": "2.0", "method": PROGRESS, "params": progress });
    writeln!(output, "{line}")?;
    output.flush()
}

const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
/// The request was understood and could not be done.
const FAILED: i64 = -32000;

fn answer(
    method: &str,
    params: &Value,
    source: &mut impl FileSource,
) -> Result<Value, (i64, String)> {
    let failed = |why| (FAILED, why);
    let result = match method {
        INITIALIZE => json!(Initialized { protocol: VERSION }),
        WEBVIEWS_OPEN => json!(source.open_webview(&read(params)?).map_err(failed)?),
        WEBVIEWS_MESSAGE => json!(source.webview_message(&read(params)?).map_err(failed)?),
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
        TABLES_SAVE => {
            let ask: SaveCells = read(params)?;
            json!(source.save_cells(&ask).map_err(failed)?)
        }
        DOCUMENTS_OPEN => {
            let ask: OpenDocument = read(params)?;
            json!(
                source
                    .document(&ask.path, ask.pictures.as_deref())
                    .map_err(failed)?
            )
        }
        TREES_OPEN => {
            let ask: OpenTree = read(params)?;
            json!(source.tree(&ask.path).map_err(failed)?)
        }
        TREES_SAVE => {
            let ask: SaveNode = read(params)?;
            (source.save_node(&ask.path, &ask.node, &ask.to)).map_err(failed)?;
            json!(Saved {})
        }
        PROBLEMS_CHECK => {
            let ask: CheckFile = read(params)?;
            json!(source.check(&ask.path).map_err(failed)?)
        }
        SYNTAX_HIGHLIGHT => {
            let ask: HighlightText = read(params)?;
            json!(source.highlight(&ask).map_err(failed)?)
        }
        SYNTAX_OUTLINE => {
            let ask: OutlineText = read(params)?;
            json!(source.outline(&ask).map_err(failed)?)
        }
        SYNTAX_SELECTION_RANGES => {
            let ask: PartsAround = read(params)?;
            json!(source.parts_around(&ask).map_err(failed)?)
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

    #[test]
    fn panels_get_only_a_name_an_instance_and_opt_in_json() {
        struct Panel;
        impl FileSource for Panel {
            fn open_webview(&mut self, ask: &OpenWebview) -> Result<Webview, String> {
                Ok(Webview {
                    html: format!("<p>{}/{}</p>", ask.panel, ask.instance),
                })
            }

            fn webview_message(&mut self, ask: &WebviewMessage) -> Result<WebviewReply, String> {
                Ok(WebviewReply {
                    body: json!([ask.panel, ask.instance, ask.body]),
                })
            }
        }
        let open = json!({"panel":"board", "instance":"one"});
        let post = json!({"panel":"board", "instance":"two","body":{"x":1}});
        let mut panel = Panel;
        assert_eq!(
            answer("webviews/open", &open, &mut panel).unwrap(),
            json!({"html":"<p>board/one</p>"})
        );
        assert_eq!(
            answer("webviews/message", &post, &mut panel).unwrap(),
            json!({"body":["board","two",{"x":1}]})
        );
        assert!(answer("webviews/open", &json!({"panel":"name"}), &mut panel).is_err());
        assert!(answer("webviews/message", &open, &mut panel).is_err());
        assert!(answer("webviews/open", &open, &mut OneTable).is_err());
        assert!(answer("webviews/message", &post, &mut OneTable).is_err());
    }

    struct OneTable;

    impl FileSource for OneTable {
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
                    editable: true,
                    starts: None,
                    size: None,
                    first: self.page(path, "fruit", 0)?,
                }],
            })
        }

        fn page(&mut self, _: &Path, _: &str, page: usize) -> Result<TablePage, String> {
            Ok(TablePage {
                columns: vec![String::from("name")],
                rows: vec![vec![Some(format!("row {page}"))], vec![None]],
                more: page == 0,
                stored: vec![(0, 0, format!("{page}"))],
            })
        }

        fn save_cells(&mut self, ask: &SaveCells) -> Result<SavedCells, String> {
            let [cell] = ask.cells.as_slice() else {
                return Err(String::from("one cell at a time"));
            };
            let confirm = format!("{} {} is a sum", cell.table, cell.row);
            Ok(SavedCells {
                confirm: (!ask.confirmed).then_some(confirm),
            })
        }

        fn last_page(&mut self, _: &Path, _: &str) -> Result<usize, String> {
            Ok(1)
        }
    }

    #[test]
    fn a_problem_needs_only_a_line_and_a_message() {
        let full = json!({ "line": 3, "column": 5, "severity": "warning", "message": "odd" });
        let problem: Problem = serde_json::from_value(full.clone()).unwrap();
        assert_eq!(json!(problem), full);
        let short = json!({ "line": 3, "message": "odd" });
        let problem: Problem = serde_json::from_value(short).unwrap();
        assert_eq!((problem.column, problem.severity), (1, Severity::Error));
    }

    #[test]
    fn a_text_is_colored_in_spans() {
        struct Shouts;
        impl FileSource for Shouts {
            fn highlight(&mut self, ask: &HighlightText) -> Result<Highlights, String> {
                let what = format!("{}.word", ask.language).into();
                let (start, end) = ask.within.unwrap_or((0, ask.text.len()));
                Ok(Highlights {
                    spans: vec![Highlight(start, end, what)],
                })
            }
        }
        let asked = r#"{"jsonrpc":"2.0","id":1,"method":"syntax/highlight","params":{"language":"loud","text":"HEY"}}"#;
        let part = asked.replace(r#""HEY""#, r#""HEY","within":[1,2]"#);
        for (asked, start, end) in [(asked, 0, 3), (&part, 1, 2)] {
            let mut out = Vec::new();
            serve(asked.as_bytes(), &mut out, &mut Shouts).unwrap();
            let reply: Value = serde_json::from_slice(&out).unwrap();
            let spans = json!({ "spans": [[start, end, "loud.word"]] });
            assert_eq!(reply["result"], spans);
        }
    }

    #[test]
    fn progress_is_a_line_without_an_id() {
        let mut out = Vec::new();
        let mut say = |message: &str, percent| {
            let message = String::from(message);
            report(&mut out, &Progress { message, percent }).unwrap();
        };
        say("reading", Some(40));
        say("sorting", None);
        let lines = String::from_utf8(out).unwrap();
        let mut lines = lines.lines().map(|l| serde_json::from_str(l).unwrap());
        let mut next = || -> Value { lines.next().unwrap() };
        assert_eq!(
            next(),
            json!({ "jsonrpc": "2.0", "method": "progress",
                "params": { "message": "reading", "percent": 40 } })
        );
        assert_eq!(next()["params"], json!({ "message": "sorting" }));
    }

    #[test]
    fn a_document_is_its_markdown() {
        struct Notes;
        impl FileSource for Notes {
            fn document(
                &mut self,
                path: &Path,
                _pictures: Option<&Path>,
            ) -> Result<Document, String> {
                let markdown = format!("# {}", path.display());
                Ok(Document { markdown })
            }
        }
        let asked =
            r#"{"jsonrpc":"2.0","id":1,"method":"documents/open","params":{"path":"/data/a"}}"#;
        let mut out = Vec::new();
        serve(asked.as_bytes(), &mut out, &mut Notes).unwrap();
        let reply: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(reply["result"], json!({ "markdown": "# /data/a" }));
    }

    #[test]
    fn a_tree_is_its_nodes_and_a_node_is_saved_where_croft_says() {
        struct Box;
        impl FileSource for Box {
            fn tree(&mut self, _: &Path) -> Result<Tree, String> {
                let folder = Node {
                    id: String::from("d"),
                    label: String::from("docs"),
                    ..Node::default()
                };
                let file = Node {
                    id: String::from("d/a"),
                    label: String::from("a.txt"),
                    detail: Some(String::from("3 B")),
                    depth: 1,
                    file: true,
                };
                let nodes = vec![folder, file];
                Ok(Tree { nodes })
            }

            fn save_node(&mut self, path: &Path, node: &str, to: &Path) -> Result<(), String> {
                match (path.to_str(), node, to.to_str()) {
                    (Some("/data/a"), "d/a", Some("/tmp/x")) => Ok(()),
                    _ => Err(String::from("no such file")),
                }
            }
        }
        let asked = [
            r#"{"jsonrpc":"2.0","id":1,"method":"trees/open","params":{"path":"/data/a"}}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"trees/save","params":{"path":"/data/a","node":"d/a","to":"/tmp/x"}}"#,
        ]
        .join("\n");
        let mut out = Vec::new();
        serve(asked.as_bytes(), &mut out, &mut Box).unwrap();
        let mut replies = out.split(|b| *b == b'\n');
        let mut result =
            || serde_json::from_slice::<Value>(replies.next().unwrap()).unwrap()["result"].take();
        assert_eq!(
            result(),
            json!({ "nodes": [
                { "id": "d", "label": "docs", "depth": 0, "file": false },
                { "id": "d/a", "label": "a.txt", "detail": "3 B", "depth": 1, "file": true },
            ]})
        );
        assert_eq!(result(), json!({}));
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
            r#"{"jsonrpc":"2.0","id":7,"method":"charts/open","params":{}}"#,
            r#"{"jsonrpc":"2.0","id":8,"method":"documents/open","params":{"path":"/data/a.txt"}}"#,
            r#"{"jsonrpc":"2.0","id":9,"method":"tables/save","params":{"path":"/data/a.tbl","cells":[{"table":"fruit","row":3,"column":0,"value":"fig"}],"to":"/tmp/x"}}"#,
            r#"{"jsonrpc":"2.0","id":10,"method":"tables/save","params":{"path":"/data/a.tbl","cells":[{"table":"fruit","row":3,"column":0,"value":"fig"}],"to":"/tmp/x","confirmed":true}}"#,
        ]
        .join("\n");
        let mut out = Vec::new();
        serve(asked.as_bytes(), &mut out, &mut OneTable).unwrap();
        let replies: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(replies.len(), 10, "{replies:#?}");
        assert_eq!(replies[0]["result"], json!({ "protocol": 2 }));
        assert_eq!(
            replies[1]["result"],
            json!({ "page_rows": 2, "tables": [{ "name": "fruit", "editable": true, "first": {
                "columns": ["name"], "rows": [["row 0"], [null]], "more": true,
                "stored": [[0, 0, "0"]]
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
        let why = &replies[7]["error"]["message"];
        assert_eq!(*why, "this extension shows no documents");
        assert_eq!(
            replies[8]["result"],
            json!({ "confirm": "fruit 3 is a sum" })
        );
        assert_eq!(replies[9]["result"], json!({}));
        for (i, reply) in replies.iter().enumerate() {
            assert_eq!(reply["id"], i + 1);
        }
    }
}

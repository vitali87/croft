//! User snippets, loaded from `~/.config/croft/snippets.json`.
//!
//! Format mirrors VS Code's global snippets file: a JSON object keyed by a
//! human name, each value carrying a `prefix`, a `body` (string or array of
//! lines), an optional `description`, and an optional comma-separated `scope`
//! of language ids the snippet applies to (empty = every language).
//!
//! ```json
//! {
//!   "Print to console": {
//!     "prefix": "log",
//!     "body": "console.log($1)$0",
//!     "scope": "javascript,typescript"
//!   }
//! }
//! ```
//!
//! The body is a VS Code snippet string: `$1`, `$2`, … are tab stops, `$0` the
//! final caret, `${1:name}` a placeholder. [`parse_body`] turns it into the
//! literal text to insert plus the ordered stop positions the editor drives.
//!
//! Supported syntax includes `$N`, `${N}`, nested `${N:placeholder}`,
//! live mirroring of repeated `$N` stops (a bare `$N` inherits its stop's
//! placeholder default, as in `<${1:div}>$2</$1>`), choices `${N|a,b|}` (the
//! first option is inserted), the `\$` / `\}` / `\\` escapes, and variables
//! `$NAME`, `${NAME}`, `${NAME:default}` (#914). Import warns
//! about unsupported regex transforms (`${1/(.*)/$1/}`) and keeps
//! them literal.

use std::path::{Path, PathBuf};

use serde::Deserialize;

/// One resolved tab stop within an expanded snippet body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TabStop {
    /// The stop number (`$1` -> 1, `$0` -> 0).
    pub num: u32,
    /// Char offset of the stop within the resolved text.
    pub offset: usize,
    /// Length in chars of the placeholder selected on landing (0 for a bare stop).
    pub len: usize,
}

/// The literal text an expanded snippet inserts, plus every occurrence of its
/// tab stops (ordered ascending by number with `$0` last, and by offset within
/// a repeated stop so callers can mirror all occurrences together).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedBody {
    pub text: String,
    pub stops: Vec<TabStop>,
}

/// Unknown variables number their placeholders from here while the body is
/// read, and after the snippet's own stops once it has been (#914).
const FIRST_UNKNOWN: u32 = 1 << 31;

/// Parse a VS Code snippet body into the text to insert and its tab stops.
///
/// Language servers send the same syntax for snippet completions, so it
/// follows the LSP grammar: placeholders nest (`${1:foo(${2:x})}`), repeated
/// stops keep every occurrence (with a bare `$N` inheriting the stop's
/// placeholder text, as in `<${1:div}>$2</$1>`), a choice inserts its first
/// option (`${1|one,two|}`), and only `\$`, `\}` and `\\` are escapes - any
/// other backslash is text, as in `printf("%d\n", $1)`.
///
/// `vars` resolves a variable such as `$TM_FILENAME` (#914): `Some` for one
/// croft knows, empty when it has no value here, and `None` for one it does
/// not. As in VS Code, an empty variable inserts its default, and an unknown
/// one without a default becomes a placeholder holding its name.
pub fn parse_body(body: &str, vars: &dyn Fn(&str) -> Option<String>) -> ParsedBody {
    let mut p = Parser::new(vars);
    let mut chars = body.chars().peekable();
    let nodes = p.seq(&mut chars, 0);

    // First non-bare occurrence of each stop number supplies the default text
    // for bare repeats of that stop (e.g. `<${1:div}>$2</$1>` or `$1 = ${1:x}`).
    let mut defaults = std::collections::HashMap::new();
    collect_default_nodes(&nodes, &mut defaults);
    let mut parsed = ParsedBody {
        text: String::new(),
        stops: Vec::new(),
    };
    let mut pos = 0;
    if p.too_deep || !emit_nodes(&nodes, &defaults, &mut Vec::new(), &mut parsed, &mut pos) {
        // A cyclic or excessively large expansion must not hang the editor.
        return ParsedBody {
            text: body.to_owned(),
            stops: Vec::new(),
        };
    }
    let ParsedBody { text, mut stops } = parsed;
    let top = stops
        .iter()
        .map(|s| s.num)
        .filter(|&n| n < FIRST_UNKNOWN)
        .max();
    for s in stops.iter_mut().filter(|s| s.num >= FIRST_UNKNOWN) {
        s.num = s.num - FIRST_UNKNOWN + top.unwrap_or(0) + 1;
    }
    // Ascending by number, `$0` (the final caret) always last, and document
    // order within a repeated stop.
    stops.sort_by_key(|s| (if s.num == 0 { u32::MAX } else { s.num }, s.offset));
    ParsedBody { text, stops }
}

/// Report syntax the editor can only partially import. Parse with empty
/// variable values to visit defaults without reading files or the clipboard.
#[derive(Default)]
pub struct ImportLimitations {
    pub transform: bool,
    pub choice: bool,
}

pub fn import_limitations(body: &str) -> ImportLimitations {
    let mut parser = Parser::new(&|_| Some(String::new()));
    parser.seq(&mut body.chars().peekable(), 0);
    parser.limitations
}

/// Consume a complete transform as one literal, so capture references in
/// its replacement (`$1`, `${1:/upcase}`) never become live tab stops.
fn transform(chars: &mut Chars) -> Option<String> {
    let mut look = chars.clone();
    if look.next()? != '{' {
        return None;
    }
    let mut text = String::from("${");
    while let Some(&ch) = look
        .peek()
        .filter(|ch| ch.is_ascii_alphanumeric() || **ch == '_')
    {
        text.push(ch);
        look.next();
    }
    if text.len() == 2 || look.next()? != '/' {
        return None;
    }
    text.push('/');
    let mut slashes = 1;
    let mut nesting = 0;
    while let Some(c) = look.next() {
        text.push(c);
        match c {
            '\\' => text.push(look.next()?),
            '{' => nesting += 1,
            '}' if nesting > 0 => nesting -= 1,
            '}' if slashes >= 3 => {
                *chars = look;
                return Some(text);
            }
            '}' => return None,
            '/' if nesting == 0 => slashes += 1,
            _ => {}
        }
    }
    None
}

type Chars<'a> = std::iter::Peekable<std::str::Chars<'a>>;

enum Node {
    Text(String),
    Stop {
        num: u32,
        bare: bool,
        children: Vec<Node>,
    },
}

fn collect_default_nodes<'a>(
    nodes: &'a [Node],
    out: &mut std::collections::HashMap<u32, &'a [Node]>,
) {
    for node in nodes {
        if let Node::Stop {
            num,
            bare,
            children,
        } = node
        {
            if !bare {
                out.entry(*num).or_insert(children.as_slice());
            }
            collect_default_nodes(children, out);
        }
    }
}

// Imported snippets and language-server completions can contain recursive
// references. Limit nesting and the work done duplicating placeholder trees.
const MAX_NESTING: usize = 64;

fn emit_nodes(
    nodes: &[Node],
    defaults: &std::collections::HashMap<u32, &[Node]>,
    active: &mut Vec<u32>,
    parsed: &mut ParsedBody,
    pos: &mut usize,
) -> bool {
    for node in nodes {
        match node {
            Node::Text(text) => {
                if parsed.text.len().saturating_add(text.len()) > 8 * 1024 * 1024 {
                    return false;
                }
                parsed.text.push_str(text);
                *pos += text.chars().count();
            }
            Node::Stop {
                num,
                bare,
                children,
            } => {
                // A self-reference would overlap the containing selection.
                if active.contains(num) {
                    continue;
                }
                if active.len() >= MAX_NESTING || parsed.stops.len() >= 4096 {
                    return false;
                }
                let start = *pos;
                // Reusing the subtree (rather than only its rendered text)
                // also mirrors nested stops when the outer one is skipped.
                let contents = if *bare {
                    defaults.get(num).copied().unwrap_or_default()
                } else {
                    children.as_slice()
                };
                active.push(*num);
                if !emit_nodes(contents, defaults, active, parsed, pos) {
                    return false;
                }
                active.pop();
                parsed.stops.push(TabStop {
                    num: *num,
                    offset: start,
                    len: *pos - start,
                });
            }
        }
    }
    true
}

struct Parser<'v> {
    /// The unknown variables met so far: the placeholder of the one at
    /// index `i` is numbered `FIRST_UNKNOWN + i`.
    unknown: Vec<String>,
    too_deep: bool,
    limitations: ImportLimitations,
    vars: &'v dyn Fn(&str) -> Option<String>,
}

impl<'v> Parser<'v> {
    fn new(vars: &'v dyn Fn(&str) -> Option<String>) -> Self {
        Parser {
            unknown: Vec::new(),
            too_deep: false,
            limitations: ImportLimitations::default(),
            vars,
        }
    }

    fn push_char(out: &mut Vec<Node>, c: char) {
        if let Some(Node::Text(s)) = out.last_mut() {
            s.push(c);
        } else {
            out.push(Node::Text(c.to_string()));
        }
    }

    fn push_str(out: &mut Vec<Node>, s: &str) {
        if s.is_empty() {
            return;
        }
        if let Some(Node::Text(prev)) = out.last_mut() {
            prev.push_str(s);
        } else {
            out.push(Node::Text(s.to_string()));
        }
    }

    /// Text up to the end, or inside a placeholder up to its closing `}`
    /// (consumed).
    fn seq(&mut self, chars: &mut Chars, depth: usize) -> Vec<Node> {
        if depth >= MAX_NESTING {
            self.too_deep = true;
            return Vec::new();
        }
        let mut out = Vec::new();
        while let Some(c) = chars.next() {
            match c {
                '\\' => match chars.peek() {
                    Some(&n) if matches!(n, '$' | '}' | '\\') => {
                        chars.next();
                        Self::push_char(&mut out, n);
                    }
                    _ => Self::push_char(&mut out, '\\'),
                },
                '}' if depth > 0 => return out,
                '$' => self.dollar(chars, &mut out, depth),
                _ => Self::push_char(&mut out, c),
            }
        }
        out
    }

    /// What follows a `$`: a stop, a placeholder, a choice, a variable, or a
    /// literal `$`.
    fn dollar(&mut self, chars: &mut Chars, out: &mut Vec<Node>, depth: usize) {
        if let Some(literal) = transform(chars) {
            self.limitations.transform = true;
            Self::push_str(out, &literal);
            return;
        }
        let mut look = chars.clone();
        let braced = look.peek() == Some(&'{');
        if braced {
            look.next();
        }
        if look
            .peek()
            .is_some_and(|c| c.is_ascii_alphabetic() || *c == '_')
        {
            self.variable(chars, look, braced, out, depth);
            return;
        }
        let mut digits = String::new();
        while let Some(&d) = look.peek().filter(|d| d.is_ascii_digit()) {
            digits.push(d);
            look.next();
        }
        let Some(num) = digits.parse::<u32>().ok().filter(|&n| n < FIRST_UNKNOWN) else {
            Self::push_char(out, '$');
            return;
        };
        if !braced {
            *chars = look;
            out.push(Node::Stop {
                num,
                bare: true,
                children: Vec::new(),
            });
            return;
        }
        match look.next() {
            Some('}') => {
                *chars = look;
                out.push(Node::Stop {
                    num,
                    bare: true,
                    children: Vec::new(),
                });
            }
            Some(':') => {
                *chars = look;
                let children = self.seq(chars, depth + 1);
                out.push(Node::Stop {
                    num,
                    bare: false,
                    children,
                });
            }
            Some('|') => {
                let Some(first) = choice_first(&mut look) else {
                    Self::push_char(out, '$');
                    return;
                };
                self.limitations.choice = true;
                *chars = look;
                out.push(Node::Stop {
                    num,
                    bare: false,
                    children: vec![Node::Text(first)],
                });
            }
            // Malformed `${N…`: not a stop, the `$` is literal.
            _ => Self::push_char(out, '$'),
        }
    }

    /// `$NAME`, `${NAME}` or `${NAME:default}`, with `look` just past the
    /// `$` or `${` (#914). A transform (`${NAME/…/…/}`) is not read: its
    /// `$` stays literal.
    fn variable<'c>(
        &mut self,
        chars: &mut Chars<'c>,
        mut look: Chars<'c>,
        braced: bool,
        out: &mut Vec<Node>,
        depth: usize,
    ) {
        let mut name = String::new();
        while let Some(&c) = look
            .peek()
            .filter(|c| c.is_ascii_alphanumeric() || **c == '_')
        {
            name.push(c);
            look.next();
        }
        let default = braced && look.peek() == Some(&':');
        if braced && !matches!(look.next(), Some('}' | ':')) {
            Self::push_char(out, '$');
            return;
        }
        *chars = look;
        let value = (self.vars)(&name);
        match value {
            Some(value) if !value.is_empty() => {
                if default {
                    // Read past the default, keeping none of it and looking
                    // up nothing in it: a variable there (`$CLIPBOARD`) can
                    // be slow to read, and its value would go nowhere.
                    let mut ignored = Parser::new(&|_| Some(String::new()));
                    ignored.seq(chars, depth + 1);
                    self.too_deep |= ignored.too_deep;
                }
                Self::push_str(out, &value);
            }
            _ if default => {
                let children = self.seq(chars, depth + 1);
                out.extend(children);
            }
            Some(_) => {}
            None => {
                let index = self.unknown.iter().position(|n| *n == name);
                let index = index.unwrap_or_else(|| {
                    self.unknown.push(name.clone());
                    self.unknown.len() - 1
                });
                out.push(Node::Stop {
                    num: FIRST_UNKNOWN + index as u32,
                    bare: false,
                    children: vec![Node::Text(name)],
                });
            }
        }
    }
}

/// The variables that depend only on the clock and chance (#914): the
/// `CURRENT_*` date and time parts in local time, `RANDOM`, `RANDOM_HEX` and
/// `UUID`, in VS Code's formats. `None` for any other name.
pub fn clock_var(name: &str) -> Option<String> {
    use ring::rand::SecureRandom;
    let mut bytes = [0u8; 16];
    if matches!(name, "RANDOM" | "RANDOM_HEX" | "UUID") {
        // A failed RNG leaves zeros: an id in a snippet, not a secret.
        let _ = ring::rand::SystemRandom::new().fill(&mut bytes);
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
    }
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let part = match name {
        "RANDOM" => {
            return Some(format!(
                "{:06}",
                u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) % 1_000_000
            ));
        }
        "RANDOM_HEX" => return Some(hex[..6].to_string()),
        "UUID" => {
            let parts = [
                &hex[..8],
                &hex[8..12],
                &hex[12..16],
                &hex[16..20],
                &hex[20..],
            ];
            return Some(parts.join("-"));
        }
        "CURRENT_SECONDS_UNIX" => return Some(secs.to_string()),
        _ => name.strip_prefix("CURRENT_")?,
    };
    // libc's localtime, as the terminal's timestamps take it: no date crate.
    // The alias is deprecated on musl; see `widgets::terminal::hhmmss`.
    #[allow(deprecated)]
    let secs = secs as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: both pointers are to live locals of the types it takes.
    if unsafe { libc::localtime_r(&secs, &mut tm) }.is_null() {
        return None;
    }
    let month =
        "January February March April May June July August September October November December";
    let month = month.split(' ').nth(tm.tm_mon as usize).unwrap_or_default();
    let day = "Sunday Monday Tuesday Wednesday Thursday Friday Saturday";
    let day = day.split(' ').nth(tm.tm_wday as usize).unwrap_or_default();
    let offset = tm.tm_gmtoff / 60;
    let sign = if offset < 0 { '-' } else { '+' };
    Some(match part {
        "YEAR" => (tm.tm_year + 1900).to_string(),
        "YEAR_SHORT" => format!("{:02}", (tm.tm_year + 1900) % 100),
        "MONTH" => format!("{:02}", tm.tm_mon + 1),
        "MONTH_NAME" => month.to_string(),
        "MONTH_NAME_SHORT" => month.chars().take(3).collect(),
        "DATE" => format!("{:02}", tm.tm_mday),
        "DAY_NAME" => day.to_string(),
        "DAY_NAME_SHORT" => day.chars().take(3).collect(),
        "HOUR" => format!("{:02}", tm.tm_hour),
        "MINUTE" => format!("{:02}", tm.tm_min),
        "SECOND" => format!("{:02}", tm.tm_sec),
        "TIMEZONE_OFFSET" => format!("{sign}{:02}:{:02}", offset.abs() / 60, offset.abs() % 60),
        _ => return None,
    })
}

/// The first option of a choice, reading past its closing `|}`. `\,`,
/// `\|` and `\\` escape inside it. `None` when the choice is unterminated.
fn choice_first(chars: &mut Chars) -> Option<String> {
    let mut first = String::new();
    let mut in_first = true;
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                let n = match chars.peek() {
                    Some(&n) if matches!(n, ',' | '|' | '\\') => {
                        chars.next();
                        n
                    }
                    _ => '\\',
                };
                if in_first {
                    first.push(n);
                }
            }
            ',' => in_first = false,
            '|' if chars.peek() == Some(&'}') => {
                chars.next();
                return Some(first);
            }
            _ if in_first => first.push(c),
            _ => {}
        }
    }
    None
}

/// Convert a char offset within a block of text to a (line delta, column)
/// relative to the block's start. Column is chars since the last newline.
pub fn offset_to_line_col(text: &str, offset: usize) -> (usize, usize) {
    let mut line = 0usize;
    let mut col = 0usize;
    for (i, c) in text.chars().enumerate() {
        if i == offset {
            break;
        }
        if c == '\n' {
            line += 1;
            col = 0;
        } else {
            col += 1;
        }
    }
    (line, col)
}

/// One user snippet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snippet {
    pub prefix: String,
    pub body: String,
    pub scope: Vec<String>,
}

impl Snippet {
    /// Whether this snippet applies to `language` (its scope is empty or names it).
    ///
    /// A `.jsx` file is `javascriptreact` and a `.jsonc` file `jsonc`, as in
    /// VS Code (#1641), so their own snippets apply there. Snippets scoped to
    /// the base language still apply too: before, croft called those files
    /// `javascript` and `json`, and a user's existing snippets keep working.
    fn applies_to(&self, language: &str) -> bool {
        let base = match language {
            "javascriptreact" => "javascript",
            "jsonc" => "json",
            other => other,
        };
        self.scope.is_empty() || self.scope.iter().any(|s| s == language || s == base)
    }
}

/// The loaded set of user snippets.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SnippetSet {
    snippets: Vec<Snippet>,
    /// What could not be loaded: the file itself, or one entry by name. The
    /// rest still loads (#1483).
    warnings: Vec<String>,
    /// The file did not parse at all, so nothing was loaded from it (#1191).
    broken: bool,
}

/// The on-disk value shape: `prefix` is a string or an array of them (VS Code
/// allows both); `body` is a string or an array of lines; `scope` is an
/// optional comma-separated language list.
#[derive(Debug, Deserialize)]
struct RawSnippet {
    #[serde(default)]
    prefix: Prefix,
    #[serde(default)]
    body: Body,
    #[serde(default)]
    scope: Option<String>,
}

/// A snippet's trigger words. VS Code lets one snippet answer to several
/// (`"prefix": ["for", "fori"]`), and to none when it is only meant for
/// Insert Snippet.
#[derive(Debug, Deserialize, Default)]
#[serde(untagged)]
enum Prefix {
    #[default]
    Missing,
    One(String),
    Many(Vec<String>),
}

impl Prefix {
    fn into_vec(self) -> Vec<String> {
        match self {
            Prefix::Missing => Vec::new(),
            Prefix::One(p) => vec![p],
            Prefix::Many(ps) => ps,
        }
    }
}

#[derive(Debug, Deserialize, Default)]
#[serde(untagged)]
enum Body {
    #[default]
    Missing,
    One(String),
    Many(Vec<String>),
}

impl Body {
    fn joined(&self) -> String {
        match self {
            Body::Missing => String::new(),
            Body::One(s) => s.clone(),
            Body::Many(lines) => lines.join("\n"),
        }
    }
}

impl SnippetSet {
    pub fn load(path: &Path) -> Self {
        let Ok(json) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        Self::from_json(&json)
    }

    pub fn from_json(json: &str) -> Self {
        Self::parse(json).0
    }

    /// The snippets in `json`, read as JSONC like VS Code's snippet files
    /// and croft's settings (comments and trailing commas, #1191), entry by
    /// entry, so one snippet croft cannot read is skipped and named in
    /// [`warnings`](Self::warnings) instead of taking every other snippet
    /// with it (#1483). The second half is why none were loaded when the
    /// file does not parse at all; it is in the warnings too.
    pub fn parse(json: &str) -> (Self, Option<String>) {
        let stripped = crate::jsonc::strip_jsonc(json);
        if stripped.trim().is_empty() {
            return (Self::default(), None);
        }
        let entries: serde_json::Map<String, serde_json::Value> = match serde_json::from_str(
            &stripped,
        ) {
            Ok(entries) => entries,
            Err(e) => {
                let why = format!(
                    "snippets.json could not be read: the file does not parse ({e}); NO snippets were loaded from it"
                );
                let set = Self {
                    snippets: Vec::new(),
                    warnings: vec![why.clone()],
                    broken: true,
                };
                return (set, Some(why));
            }
        };
        let mut snippets = Vec::new();
        let mut warnings = Vec::new();
        for (name, value) in entries {
            let raw: RawSnippet = match serde_json::from_value(value) {
                Ok(raw) => raw,
                Err(e) => {
                    warnings.push(format!("snippet {name:?} skipped: {e}"));
                    continue;
                }
            };
            let body = raw.body.joined();
            let scope: Vec<String> = raw
                .scope
                .map(|s| {
                    s.split(',')
                        .map(|p| p.trim().to_string())
                        .filter(|p| !p.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            for prefix in raw.prefix.into_vec() {
                if prefix.is_empty() {
                    continue;
                }
                snippets.push(Snippet {
                    prefix,
                    body: body.clone(),
                    scope: scope.clone(),
                });
            }
        }
        let set = Self {
            snippets,
            warnings,
            broken: false,
        };
        (set, None)
    }

    pub fn is_empty(&self) -> bool {
        self.snippets.is_empty()
    }

    /// Add `other`'s snippets after these, so on a shared prefix the ones
    /// already here win Tab expansion (#1484: the user's own over a
    /// project's). Its warnings are kept; whether this set is broken is not
    /// changed, since that describes the user's own file.
    pub fn append(&mut self, other: SnippetSet) {
        self.snippets.extend(other.snippets);
        self.warnings.extend(other.warnings);
    }

    /// What could not be loaded, one line each, for OUTPUT · Snippets.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// Whether the file did not parse at all, so nothing was loaded (#1191).
    pub fn is_broken(&self) -> bool {
        self.broken
    }

    /// Snippets in `language` whose prefix begins with `word` (case-sensitive,
    /// like VS Code); for injecting into the completion popup. An empty `word`
    /// still filters by language but matches every prefix.
    pub fn matching(&self, word: &str, language: &str) -> Vec<&Snippet> {
        self.snippets
            .iter()
            .filter(|s| s.applies_to(language) && s.prefix.starts_with(word))
            .collect()
    }

    /// The single snippet whose prefix exactly equals `word` in `language`, if
    /// any — the Tab-to-expand lookup.
    pub fn exact(&self, word: &str, language: &str) -> Option<&Snippet> {
        self.snippets
            .iter()
            .find(|s| s.prefix == word && s.applies_to(language))
    }
}

pub fn snippets_path() -> PathBuf {
    crate::profiles::file("snippets.json")
}

/// A workspace folder's own snippets (#1484), the files a team commits:
/// every `.vscode/*.code-snippets` (VS Code's project snippets), in name
/// order, then croft's `.croft/snippets.json`. Only files that exist.
pub fn project_files(root: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(root.join(".vscode"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|p| is_project_file(p) && p.is_file())
        .collect();
    files.sort();
    let croft = root.join(".croft").join("snippets.json");
    if croft.is_file() {
        files.push(croft);
    }
    files
}

/// Whether `path` is a project snippets file by its name and folder: a
/// `*.code-snippets` in a `.vscode` folder, or `.croft/snippets.json`.
pub fn is_project_file(path: &Path) -> bool {
    let parent = path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str());
    match parent {
        Some(".vscode") => path.extension().is_some_and(|e| e == "code-snippets"),
        Some(".croft") => path.file_name().is_some_and(|n| n == "snippets.json"),
        _ => false,
    }
}

/// Seeded on first "Configure User Snippets" so the user starts from a working
/// example rather than a blank buffer.
pub const TEMPLATE: &str = r#"// croft user snippets. Keyed by name; each has a "prefix" (or an array of
// them) you type then expand with Tab, a "body" (string or array of lines), and an optional "scope"
// (comma-separated language ids; omit for all languages).
// Tab stops: $1, $2 … in order, $0 final caret, ${1:placeholder} with default text.
{
  "Print to console": {
    "prefix": "log",
    "body": "console.log($1)$0",
    "scope": "javascript,typescript"
  },
  "Python main guard": {
    "prefix": "main",
    "body": [
      "if __name__ == \"__main__\":",
      "    ${1:main()}$0"
    ],
    "scope": "python"
  }
}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    /// `parse_body` with no variable known, the case most tests here pin.
    fn parse_body(body: &str) -> ParsedBody {
        super::parse_body(body, &|_| None)
    }

    /// Tab stops, placeholders (including nested), choices, escapes, `$0`
    /// sorting, and the position of every repeated stop.
    #[test]
    fn parse_body_stops_placeholders_choices_and_escapes() {
        // (label, body, expected_text, expected_stops: (num, offset, len))
        struct BodyCase(
            &'static str,
            &'static str,
            &'static str,
            &'static [(u32, usize, usize)],
        );
        let cases = [
            BodyCase(
                "bare stop",
                "console.log($1)",
                "console.log()",
                &[(1, 12, 0)],
            ),
            BodyCase(
                "placeholders",
                "for ${1:i} in ${2:range}:",
                "for i in range:",
                &[(1, 4, 1), (2, 9, 5)],
            ),
            BodyCase(
                "nested placeholders",
                "${1:foo(${2:x})}$0",
                "foo(x)",
                &[(1, 0, 6), (2, 4, 1), (0, 6, 0)],
            ),
            BodyCase(
                "non-escape backslash",
                r#"printf("%d\n", $1)"#,
                r#"printf("%d\n", )"#,
                &[(1, 15, 0)],
            ),
            BodyCase(
                "choice and escapes",
                r"${1|one,two|} \$5 \} a\b",
                "one $5 } a\\b",
                &[(1, 0, 3)],
            ),
            BodyCase(
                "$0 sorts last",
                "try:\n    $0\nexcept $1:",
                "try:\n    \nexcept :",
                &[(1, 17, 0), (0, 9, 0)],
            ),
            BodyCase(
                "repeated stop",
                "$1 = $1 + 1",
                " =  + 1",
                &[(1, 0, 0), (1, 3, 0)],
            ),
            BodyCase(
                "bare reference after a default",
                "<${1:div}>$2</$1>",
                "<div></div>",
                &[(1, 1, 3), (1, 7, 3), (2, 5, 0)],
            ),
            BodyCase(
                "bare reference before a default",
                "$1 = ${1:x} + 1",
                "x = x + 1",
                &[(1, 0, 1), (1, 4, 1)],
            ),
            BodyCase(
                "enclosing stop includes inherited text",
                "${2:bar $1 baz} ${1:foo}",
                "bar foo baz foo",
                &[(1, 4, 3), (1, 12, 3), (2, 0, 11)],
            ),
            BodyCase(
                "no overlapping self-reference",
                "${1:a $1 b}",
                "a  b",
                &[(1, 0, 4)],
            ),
        ];
        for BodyCase(label, body, text, stops) in cases {
            let p = parse_body(body);
            assert_eq!(p.text, text, "text for {label}");
            let got: Vec<_> = p.stops.iter().map(|s| (s.num, s.offset, s.len)).collect();
            assert_eq!(got, stops, "stops for {label}");
        }
    }

    /// References can cycle or grow far faster than the body. The editor
    /// leaves an oversized expansion as text and never creates partial mirrors.
    #[test]
    fn snippet_repeated_defaults_bound_recursive_expansion() {
        let deep = "${1:".repeat(80) + &"}".repeat(80);
        let parsed = parse_body(&deep);
        assert_eq!(parsed.text, deep);
        assert!(parsed.stops.is_empty());
        let cyclic = parse_body("${1:a$2} ${2:b$1}");
        assert_eq!(cyclic.text, "ab ba");
        let mut growing = String::from("${1:x}");
        for i in 2..20 {
            let prev = i - 1;
            growing.push_str(&format!("${{{i}:${prev}${prev}}}"));
        }
        let parsed = parse_body(&growing);
        assert_eq!(parsed.text, growing);
        assert!(parsed.stops.is_empty());
    }

    #[test]
    fn import_limitations_respect_nested_syntax_and_escapes() {
        let literal = r"${TM_FILENAME/(.*)\..+$/$1/} ${1/(.*)/${1:/upcase}/}";
        let parsed = parse_body(literal);
        assert_eq!(parsed.text, literal);
        assert!(parsed.stops.is_empty());
        assert!(import_limitations("${TM_SELECTED_TEXT:${1|a,b|}}").choice);
        assert!(!import_limitations(r"\${1|a,b|}").choice);
        assert!(import_limitations("${TM_FILENAME/(.*)\\..+$/$1/}").transform);
        assert!(import_limitations("const ${1/(.*)/${1:/upcase}/} = $1;").transform);
        assert!(!import_limitations("${1:x} = ${1:x} + 1 # $TM_FILENAME").transform);
        assert!(!import_limitations("${1:a/b/c} and $1 / $2").transform);
        assert!(!import_limitations(r"\${1/a/b/} ${1/unterminated").transform);
    }

    /// #914: variables insert values, fall back to defaults when empty/unknown,
    /// skip defaults unread without resolving inner variables, turn bare unknown
    /// variables into trailing placeholders, and leave transforms literal.
    #[test]
    fn parse_body_variables_defaults_and_unknowns() {
        let p = parse_body("$foo and ${bar} $1 $foo$0");
        assert_eq!(p.text, "foo and bar  foo");
        let stops: Vec<_> = p.stops.iter().map(|s| (s.num, s.offset, s.len)).collect();
        assert_eq!(
            stops,
            [(1, 12, 0), (2, 0, 3), (2, 13, 3), (3, 8, 3), (0, 16, 0)]
        );
        assert_eq!(parse_body("${foo/a/b/} $").text, "${foo/a/b/} $");

        let vars = |name: &str| match name {
            "TM_FILENAME" => Some("t.py".to_string()),
            "TM_SELECTED_TEXT" => Some(String::new()),
            _ => None,
        };
        let body = "# $TM_FILENAME ${TM_FILENAME:x$1} ${TM_SELECTED_TEXT:pass$2}$TM_SELECTED_TEXT${NOPE:d}";
        let p = super::parse_body(body, &vars);
        assert_eq!(p.text, "# t.py t.py passd");
        assert_eq!(
            p.stops,
            [TabStop {
                num: 2,
                offset: 16,
                len: 0,
            }]
        );

        // A variable with a value skips its default unread so `${TM_FILENAME:$CLIPBOARD}`
        // never triggers a lookup for variables inside the dropped default.
        let asked = std::cell::RefCell::new(Vec::new());
        let vars = |name: &str| {
            asked.borrow_mut().push(name.to_string());
            (name == "TM_FILENAME").then(|| String::from("t.py"))
        };
        let p = super::parse_body("${TM_FILENAME:${CLIPBOARD:$UUID}}", &vars);
        assert_eq!(p.text, "t.py");
        assert_eq!(*asked.borrow(), ["TM_FILENAME"]);
    }

    /// #914: clock and random variables match VS Code formats and reject unknown names.
    #[test]
    fn clock_variables_take_vs_code_s_formats() {
        let year = clock_var("CURRENT_YEAR").unwrap();
        assert!(year.len() == 4 && year.parse::<u32>().is_ok(), "{year}");
        assert_eq!(clock_var("CURRENT_MONTH").unwrap().len(), 2);
        assert_eq!(clock_var("CURRENT_TIMEZONE_OFFSET").unwrap().len(), 6);
        let uuid = clock_var("UUID").unwrap();
        assert_eq!((uuid.len(), &uuid[14..15], &uuid[8..9]), (36, "4", "-"));
        assert_ne!(uuid, clock_var("UUID").unwrap());
        assert_eq!(clock_var("RANDOM_HEX").unwrap().len(), 6);
        assert!(clock_var("CURRENT_NOPE").is_none() && clock_var("TM_FILENAME").is_none());
    }

    /// `offset_to_line_col` maps char offsets across newlines.
    #[test]
    fn offset_to_line_col_spans_newlines() {
        assert_eq!(offset_to_line_col("ab\ncd", 0), (0, 0));
        assert_eq!(offset_to_line_col("ab\ncd", 2), (0, 2));
        assert_eq!(offset_to_line_col("ab\ncd", 4), (1, 1));
    }

    /// #1191: JSONC comments and trailing commas load while preserving literal
    /// comment/comma markers inside strings, and `TEMPLATE` parses and expands.
    #[test]
    fn jsonc_loading_literal_markers_and_template() {
        let set = SnippetSet::from_json(
            "{\n  /* logging */\n  \"log\": { \"prefix\": \"log\", \"body\": \"console.log($1);\" },\n  \"todo\": { \"prefix\": \"todo\", \"body\": [\"// TODO: $1\",], },\n  \"cm\": { \"prefix\": \"cm\", \"body\": \"/* $1 */ f(a, }) // end\" },\n}\n",
        );
        assert_eq!(set.matching("log", "javascript").len(), 1);
        let todo = set.matching("todo", "javascript");
        assert_eq!(todo.len(), 1);
        assert_eq!(
            todo[0].body, "// TODO: $1",
            "a comment marker inside a string stays"
        );
        assert_eq!(set.matching("cm", "c")[0].body, "/* $1 */ f(a, }) // end");

        let template = SnippetSet::from_json(TEMPLATE);
        assert!(!template.is_empty());
        assert!(template.warnings().is_empty());
        let log = template
            .exact("log", "javascript")
            .expect("template log snippet");
        assert_eq!(parse_body(&log.body).text, "console.log()");
    }

    /// #1191, #1483: broken files report parse warnings, malformed entries are
    /// skipped and named while valid entries load, and empty/no-prefix inputs
    /// produce no warnings.
    #[test]
    fn parse_warnings_errors_and_empty_inputs() {
        let (set, warning) = SnippetSet::parse(r#"{"log": {"prefix": "log" "body": "x"}}"#);
        assert!(set.is_empty());
        assert!(set.is_broken());
        let warning = warning.expect("a parse warning");
        assert!(warning.contains("does not parse"), "{warning}");
        assert!(warning.starts_with("snippets.json could not be read"));

        for broken in ["{ \"Log\": { \"prefix\": \"log\", ", "not json"] {
            let set = SnippetSet::from_json(broken);
            assert!(set.is_empty(), "{broken}");
            assert!(set.is_broken(), "{broken}");
            assert_eq!(set.warnings().len(), 1, "{broken}");
            assert!(set.warnings()[0].starts_with("snippets.json could not be read"));
        }

        // One malformed entry is skipped and named while sibling entries load.
        let set = SnippetSet::from_json(
            r#"{
                "Log": { "prefix": "log", "body": "console.log($1)" },
                "Broken": { "prefix": 42, "body": "x" },
                "Main": { "prefix": "main", "body": "if __name__ == '__main__':" }
            }"#,
        );
        assert!(!set.is_broken());
        assert!(set.exact("log", "javascript").is_some());
        assert!(set.exact("main", "python").is_some());
        assert_eq!(set.warnings().len(), 1, "{:?}", set.warnings());
        assert!(
            set.warnings()[0].contains("\"Broken\""),
            "{:?}",
            set.warnings()
        );

        // Missing prefix (reachable via Insert Snippet in VS Code) and empty/comment-only files are clean.
        let no_prefix = SnippetSet::from_json(
            r##"{ "Header": { "body": "# header" }, "Log": { "prefix": "log", "body": "x" } }"##,
        );
        assert!(no_prefix.exact("log", "javascript").is_some());
        assert!(
            no_prefix.warnings().is_empty(),
            "{:?}",
            no_prefix.warnings()
        );

        for empty in ["", "// nothing yet\n", "{}"] {
            let (set, warning) = SnippetSet::parse(empty);
            assert!(set.is_empty(), "{empty:?}");
            assert!(!set.is_broken(), "{empty:?}");
            assert_eq!(warning, None, "{empty:?}");
            assert!(set.warnings().is_empty(), "{empty:?}");
        }
    }

    /// #1641: string/array bodies, array prefixes, language scope filtering,
    /// and base-language fallback for `javascriptreact` and `jsonc`.
    #[test]
    fn loading_prefixes_bodies_and_language_scopes() {
        let set = SnippetSet::from_json(
            r#"{
                "Log": { "prefix": "log", "body": "console.log($1)", "scope": "javascript, typescript" },
                "Guard": { "prefix": "main", "body": ["line1", "line2"] },
                "rfc": { "prefix": "rfc", "body": "x", "scope": "javascriptreact" },
                "clg": { "prefix": "clg", "body": "y", "scope": "javascript" },
                "key": { "prefix": "key", "body": "z", "scope": "json" },
                "For loop": {
                    "prefix": ["for", "fori"],
                    "body": ["for ${1:i} in range(${2:10}):", "    $0"],
                    "scope": "python"
                }
            }"#,
        );
        assert!(set.warnings().is_empty());
        assert!(set.exact("log", "typescript").is_some());
        assert!(set.exact("log", "python").is_none());
        assert_eq!(
            set.exact("main", "python")
                .expect("no-scope snippet is universal")
                .body,
            "line1\nline2"
        );
        // #1641: react/jsonc accept their own and base language scopes, not the reverse.
        assert!(set.exact("rfc", "javascriptreact").is_some());
        assert!(set.exact("clg", "javascriptreact").is_some());
        assert!(set.exact("key", "jsonc").is_some());
        assert!(set.exact("rfc", "javascript").is_none());
        assert!(set.exact("clg", "typescriptreact").is_none());
        // Array prefixes expand from every trigger word while respecting scope.
        for word in ["for", "fori"] {
            let s = set
                .exact(word, "python")
                .unwrap_or_else(|| panic!("{word} must expand"));
            assert_eq!(s.body, "for ${1:i} in range(${2:10}):\n    $0");
        }
        assert!(set.exact("fori", "rust").is_none(), "scope still applies");

        // An array prefix entry alongside TEMPLATE preserves existing snippets.
        let combined = format!(
            "{}, \"For loop\": {{ \"prefix\": [\"for\", \"fori\"], \"body\": \"x\" }} }}",
            TEMPLATE.trim_end().trim_end_matches('}').trim_end()
        );
        let combined = SnippetSet::from_json(&combined);
        assert!(combined.exact("log", "javascript").is_some());
        assert!(combined.exact("fori", "python").is_some());
    }

    /// #1484: `matching` filters by prefix and scope, `exact` requires a full
    /// prefix match, and `append` lets existing snippets win shared prefixes
    /// while keeping both visible in completion.
    #[test]
    fn matching_exact_and_append_precedence() {
        let mut set = SnippetSet::from_json(
            r#"{
                "Log": { "prefix": "log", "body": "mine", "scope": "javascript" },
                "Loop": { "prefix": "loop", "body": "y" }
            }"#,
        );
        assert!(set.exact("lo", "javascript").is_none());
        assert!(set.exact("log", "javascript").is_some());
        assert_eq!(set.matching("lo", "javascript").len(), 2);
        let py: Vec<&str> = set
            .matching("lo", "python")
            .iter()
            .map(|s| s.prefix.as_str())
            .collect();
        assert_eq!(py, ["loop"]);

        set.append(SnippetSet::from_json(
            r#"{
                "Team": { "prefix": "log", "body": "team", "scope": "javascript" },
                "Other": { "prefix": "tdb", "body": "db" }
            }"#,
        ));
        assert_eq!(set.exact("log", "javascript").unwrap().body, "mine");
        assert_eq!(set.exact("tdb", "python").unwrap().body, "db");
        assert_eq!(set.matching("log", "javascript").len(), 2);
    }

    /// #1484: project snippets load sorted `.vscode/*.code-snippets` files
    /// followed by `.croft/snippets.json`, ignoring non-matching files and directories.
    #[test]
    fn project_files_are_the_vscode_code_snippets_then_croft_s_own() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join(".vscode")).unwrap();
        std::fs::create_dir_all(root.join(".croft")).unwrap();
        for f in [
            ".vscode/z.code-snippets",
            ".vscode/a.code-snippets",
            ".vscode/settings.json",
            ".croft/snippets.json",
            "loose.code-snippets",
        ] {
            std::fs::write(root.join(f), "{}").unwrap();
        }
        std::fs::create_dir_all(root.join(".vscode/dir.code-snippets")).unwrap();
        let names: Vec<_> = project_files(root)
            .iter()
            .map(|p| p.strip_prefix(root).unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            [
                ".vscode/a.code-snippets",
                ".vscode/z.code-snippets",
                ".croft/snippets.json"
            ]
        );
        assert!(project_files(&root.join("nothing-here")).is_empty());
    }
}

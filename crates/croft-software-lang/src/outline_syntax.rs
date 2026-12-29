//! Tree-sitter outline provider: the same data the OUTLINE panel shows, but
//! derived locally from the buffer's own syntax tree instead of waiting on a
//! language server's `textDocument/documentSymbol`. This is what paints the
//! outline *instantly* on file open, before a cold rust-analyzer/ty has
//! finished indexing; the LSP reply later supersedes it with richer kinds and
//! detail. The design mirrors Zed (whose outline is a tree-sitter query by
//! deliberate choice) and aerial.nvim (whose default backend order is
//! `treesitter` first, `lsp` second).
//!
//! The grammar crates we depend on do not bundle a `tags` query, so the
//! per-language outline queries below are hand-written. Each pattern captures
//! the whole definition node as `@item` (its line span feeds follow-cursor)
//! and the name node as `@name.<kind>` (its text is the label, its start the
//! jump target, and the `<kind>` suffix selects the [`OutlineKind`]). Nesting
//! is recovered from byte-range containment rather than from the query, so one
//! flat pattern set yields the indented tree the panel renders.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use streaming_iterator::StreamingIterator;
use tree_sitter::{Language, Parser, Point, Query, QueryCursor};

use crate::ext_proto::{Outline, Symbol};
use crate::highlight::{CodeReader, LangKind, compute_line_starts};
use crate::lsp::manager::{OutlineKind, OutlineSymbol};
use crate::ts_pack::*;

/// The outline of `lines` as the file at `path`, from its own syntax tree;
/// empty for a language croft has no grammar for. Callable off the UI
/// thread, which is where the history scrubber builds it (#371).
pub fn symbols_for_lines(path: &std::path::Path, lines: &[String]) -> Vec<OutlineSymbol> {
    // By full path, so `Gemfile` and `Rakefile` (no extension) reach Ruby.
    let Some(kind) =
        crate::highlight::lang_for_path_and_first_line(path, lines.first().map(String::as_str))
    else {
        return Vec::new();
    };
    symbols_with_program(
        kind,
        crate::highlight::program_for(kind).as_deref(),
        &lines.join("\n"),
    )
}

/// The outline of `text` as `program`, an extension's, gives it, and else croft's
/// own. Not for the UI thread: a program can take its time.
pub fn symbols_with_program(
    kind: LangKind,
    program: Option<&dyn CodeReader>,
    text: &str,
) -> Vec<OutlineSymbol> {
    if let (LangKind::Custom(language), Some(program)) = (kind, program)
        && let Some(outline) = program.outline(language, text)
    {
        return symbols_of(outline, text);
    }
    symbols_for(kind, text.as_bytes())
}

/// What a program said `text` defines, by line and UTF-16 column.
fn symbols_of(outline: Outline, text: &str) -> Vec<OutlineSymbol> {
    let starts = compute_line_starts(text.as_bytes());
    let place = |byte: usize| {
        let line = starts.partition_point(|&start| start <= byte).max(1) - 1;
        let before = text.get(starts[line]..byte)?;
        Some((line as u32, before.encode_utf16().count() as u32))
    };
    let symbols = outline.symbols.into_iter();
    // A program can say anything; what lies outside the text is left out.
    let symbols = symbols.filter_map(|s| {
        let (line, character) = place(s.at.0)?;
        let (range_start_line, range_start_character) = place(s.range.0)?;
        let (range_end_line, range_end_character) = place(s.range.1)?;
        Some(OutlineSymbol {
            name: s.name,
            detail: None,
            kind: kind_from_suffix(&s.kind),
            depth: s.depth,
            line,
            character,
            range_start_line,
            range_end_line,
            range_start_character,
            range_end_character,
        })
    });
    symbols.collect()
}

/// What `text` defines, for an extension program (#3095) that reads code with one
/// of croft's own grammars; `tree` is the text's.
pub fn outline_of(kind: LangKind, tree: &tree_sitter::Tree, text: &str) -> Outline {
    let starts = compute_line_starts(text.as_bytes());
    // Of a tree, a column is counted in bytes.
    let byte = |line: u32, column: u32| starts[line as usize] + column as usize;
    let symbols = symbols_for_tree(kind, tree, text.as_bytes()).into_iter();
    let symbols = symbols.map(|s| {
        let at = byte(s.line, s.character);
        Symbol {
            at: (at, at + s.name.len()),
            range: (
                byte(s.range_start_line, s.range_start_character),
                byte(s.range_end_line, s.range_end_character),
            ),
            name: s.name,
            kind: suffix_of(s.kind).into(),
            depth: s.depth,
        }
    });
    Outline {
        symbols: symbols.collect(),
    }
}

/// Extract the outline for `source` in `kind`'s grammar. Returns an empty vec
/// for languages without an outline query (the panel then falls back to the
/// LSP reply, exactly as before this provider existed) or when parsing fails.
pub fn symbols_for(kind: LangKind, source: &[u8]) -> Vec<OutlineSymbol> {
    let Some(compiled) = compiled_for(kind) else {
        return declarative_outline(kind, source);
    };
    let mut parser = Parser::new();
    if parser.set_language(&compiled.lang).is_err() {
        return Vec::new();
    }
    let Some(tree) = parser.parse(source, None) else {
        return Vec::new();
    };
    symbols_for_tree(kind, &tree, source)
}

/// Extract the outline for `source` from an already-parsed syntax `tree`,
/// skipping a duplicate tree-sitter parse when the editor already holds a
/// fresh AST for the current buffer.
pub fn symbols_for_tree(
    kind: LangKind,
    tree: &tree_sitter::Tree,
    source: &[u8],
) -> Vec<OutlineSymbol> {
    let Some(compiled) = compiled_for(kind) else {
        return Vec::new();
    };

    let names = compiled.query.capture_names();
    let mut cursor = QueryCursor::new();
    let mut matches = cursor.matches(&compiled.query, tree.root_node(), source);
    let mut raw: Vec<Raw> = Vec::new();
    while let Some(m) = matches.next() {
        let mut name: Option<&str> = None;
        let mut kind_sym: Option<OutlineKind> = None;
        let mut sel: Option<(u32, u32)> = None;
        let mut full: Option<(usize, usize, Point, Point)> = None;
        for cap in m.captures {
            let cap_name = names[cap.index as usize];
            let node = cap.node;
            if cap_name == "item" {
                full = Some((
                    node.start_byte(),
                    node.end_byte(),
                    node.start_position(),
                    node.end_position(),
                ));
            } else if let Some(suffix) = cap_name.strip_prefix("name.") {
                name = node.utf8_text(source).ok();
                let start = node.start_position();
                sel = Some((start.row as u32, start.column as u32));
                kind_sym = Some(kind_from_suffix(suffix));
            }
        }
        if let (Some(name), Some(kind), Some((line, character)), Some((sb, eb, start, end))) =
            (name, kind_sym, sel, full)
        {
            raw.push(Raw {
                name: name.to_string(),
                kind,
                line,
                character,
                start_byte: sb,
                end_byte: eb,
                range_start_line: start.row as u32,
                range_end_line: end.row as u32,
                range_start_character: start.column as u32,
                range_end_character: end.column as u32,
            });
        }
    }

    // Document order, parents before children: ascending start, then the wider
    // span first so an enclosing node precedes the symbols it contains.
    raw.sort_by(|a, b| {
        a.start_byte
            .cmp(&b.start_byte)
            .then(b.end_byte.cmp(&a.end_byte))
    });

    // Depth = number of still-open ancestors. A stack of ancestor byte ranges
    // is popped until its top still encloses the current symbol's start. A
    // symbol with the very same range is a sibling, not a child: `int x, y;`
    // yields one symbol per declarator, all spanning the one declaration.
    let mut stack: Vec<(usize, usize)> = Vec::new();
    let mut out = Vec::with_capacity(raw.len());
    for r in raw {
        while stack.last().is_some_and(|&(start, end)| {
            r.start_byte >= end || (start, end) == (r.start_byte, r.end_byte)
        }) {
            stack.pop();
        }
        let depth = stack.len() as u16;
        stack.push((r.start_byte, r.end_byte));
        out.push(OutlineSymbol {
            name: r.name,
            detail: None,
            kind: r.kind,
            depth,
            line: r.line,
            character: r.character,
            range_start_line: r.range_start_line,
            range_end_line: r.range_end_line,
            range_start_character: r.range_start_character,
            range_end_character: r.range_end_character,
        });
    }
    out
}

/// A symbol before depth has been resolved; byte ranges drive the containment
/// pass that assigns nesting.
struct Raw {
    name: String,
    kind: OutlineKind,
    line: u32,
    character: u32,
    start_byte: usize,
    end_byte: usize,
    range_start_line: u32,
    range_end_line: u32,
    range_start_character: u32,
    range_end_character: u32,
}

struct Compiled {
    lang: Language,
    query: Query,
}

/// Compile (once) and cache the outline query for `kind`. `None` is cached too,
/// so an unsupported language is not re-probed every keystroke-batch.
fn compiled_for(kind: LangKind) -> Option<Arc<Compiled>> {
    static CACHE: OnceLock<Mutex<HashMap<LangKind, Option<Arc<Compiled>>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = cache.lock().unwrap();
    if let Some(entry) = guard.get(&kind) {
        return entry.clone();
    }
    let (lang, src) = match lang_and_query(kind) {
        Some(pair) => pair,
        None => {
            guard.insert(kind, None);
            return None;
        }
    };
    let built = match Query::new(&lang, src) {
        Ok(query) => Some(Arc::new(Compiled { lang, query })),
        Err(e) => {
            crate::log_file::log(&format!(
                "outline_syntax: outline query for {kind:?} failed to compile: {e}"
            ));
            None
        }
    };
    guard.insert(kind, built.clone());
    built
}

fn lang_and_query(kind: LangKind) -> Option<(Language, &'static str)> {
    Some(match kind {
        LangKind::Rust => (tree_sitter_rust::LANGUAGE.into(), RUST_QUERY),
        LangKind::Python => (tree_sitter_python::LANGUAGE.into(), PYTHON_QUERY),
        LangKind::JavaScript => (tree_sitter_javascript::LANGUAGE.into(), JS_QUERY),
        LangKind::TypeScript => (tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(), TS_QUERY),
        LangKind::Tsx => (tree_sitter_typescript::LANGUAGE_TSX.into(), TS_QUERY),
        LangKind::Go => (tree_sitter_go::LANGUAGE.into(), GO_QUERY),
        LangKind::Lua => (tree_sitter_lua::LANGUAGE.into(), LUA_QUERY),
        LangKind::C => (tree_sitter_c::LANGUAGE.into(), C_QUERY),
        LangKind::Cpp => (tree_sitter_cpp::LANGUAGE.into(), CPP_QUERY),
        LangKind::Ql => (tree_sitter_ql::LANGUAGE.into(), QL_QUERY),
        // Highlighted since #1226 but with no bundled language server, so
        // this query is their only outline (#1651).
        LangKind::Java => (tree_sitter_java::LANGUAGE.into(), JAVA_QUERY),
        LangKind::Ruby => (tree_sitter_ruby::LANGUAGE.into(), RUBY_QUERY),
        LangKind::CSharp => (tree_sitter_c_sharp::LANGUAGE.into(), CSHARP_QUERY),
        // Other languages either lack a useful symbol structure (json/toml/
        // yaml/css/html/bash) or use the declarative outline below; they fall
        // through to the LSP outline once a server replies.
        _ => return None,
    })
}

/// Lightweight symbol extraction for the languages added in #1632 that do not
/// bundle a compiled tree-sitter outline query (PHP, Kotlin, Swift, Dart,
/// Elixir, Terraform/HCL, GraphQL, Protobuf, INI, Haskell, Zig, R).
fn declarative_outline(kind: LangKind, source: &[u8]) -> Vec<OutlineSymbol> {
    let Ok(text) = std::str::from_utf8(source) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (row, raw_line) in text.lines().enumerate() {
        let trimmed = raw_line.trim_start();
        let indent = raw_line.len() - trimmed.len();
        let sym = match kind {
            LangKind::Php => extract_after_keywords(
                trimmed,
                &[
                    ("class ", OutlineKind::Class),
                    ("interface ", OutlineKind::Interface),
                    ("trait ", OutlineKind::Interface),
                    ("enum ", OutlineKind::Enum),
                    ("function ", OutlineKind::Function),
                ],
                &[
                    "public",
                    "private",
                    "protected",
                    "static",
                    "abstract",
                    "final",
                    "readonly",
                ],
            ),
            LangKind::Kotlin => extract_after_keywords(
                trimmed,
                &[
                    ("class ", OutlineKind::Class),
                    ("interface ", OutlineKind::Interface),
                    ("object ", OutlineKind::Module),
                    ("fun ", OutlineKind::Function),
                ],
                &[
                    "public",
                    "private",
                    "protected",
                    "internal",
                    "open",
                    "abstract",
                    "sealed",
                    "data",
                    "enum",
                    "inline",
                    "suspend",
                    "override",
                    "operator",
                    "infix",
                    "tailrec",
                ],
            ),
            LangKind::Swift => extract_after_keywords(
                trimmed,
                &[
                    ("class ", OutlineKind::Class),
                    ("struct ", OutlineKind::Struct),
                    ("enum ", OutlineKind::Enum),
                    ("protocol ", OutlineKind::Interface),
                    ("actor ", OutlineKind::Class),
                    ("func ", OutlineKind::Function),
                ],
                &[
                    "public",
                    "private",
                    "fileprivate",
                    "internal",
                    "open",
                    "static",
                    "final",
                    "override",
                    "mutating",
                    "nonmutating",
                    "async",
                ],
            ),
            LangKind::Dart => extract_after_keywords(
                trimmed,
                &[
                    ("class ", OutlineKind::Class),
                    ("mixin ", OutlineKind::Interface),
                    ("enum ", OutlineKind::Enum),
                    ("extension ", OutlineKind::Module),
                ],
                &["abstract", "base", "final", "interface", "sealed"],
            ),
            LangKind::Elixir => extract_after_keywords(
                trimmed,
                &[
                    ("defmodule ", OutlineKind::Module),
                    ("defprotocol ", OutlineKind::Interface),
                    ("def ", OutlineKind::Function),
                    ("defp ", OutlineKind::Function),
                    ("defmacro ", OutlineKind::Function),
                ],
                &[],
            ),
            LangKind::Hcl => extract_hcl_block(trimmed),
            LangKind::GraphQl => extract_after_keywords(
                trimmed,
                &[
                    ("type ", OutlineKind::Struct),
                    ("interface ", OutlineKind::Interface),
                    ("input ", OutlineKind::Struct),
                    ("enum ", OutlineKind::Enum),
                    ("union ", OutlineKind::Enum),
                    ("scalar ", OutlineKind::Class),
                    ("query ", OutlineKind::Function),
                    ("mutation ", OutlineKind::Function),
                    ("subscription ", OutlineKind::Function),
                    ("fragment ", OutlineKind::Function),
                ],
                &["extend"],
            ),
            LangKind::Protobuf => extract_after_keywords(
                trimmed,
                &[
                    ("message ", OutlineKind::Struct),
                    ("enum ", OutlineKind::Enum),
                    ("service ", OutlineKind::Interface),
                    ("rpc ", OutlineKind::Method),
                ],
                &[],
            ),
            LangKind::Ini => trimmed
                .strip_prefix('[')
                .and_then(|rest| rest.split_once(']'))
                .map(|(sec, _)| sec.trim())
                .filter(|sec| !sec.is_empty())
                .map(|sec| (sec.to_string(), OutlineKind::Module, 1usize)),
            LangKind::Haskell => extract_after_keywords(
                trimmed,
                &[
                    ("module ", OutlineKind::Module),
                    ("data ", OutlineKind::Struct),
                    ("newtype ", OutlineKind::Struct),
                    ("type ", OutlineKind::Class),
                    ("class ", OutlineKind::Interface),
                ],
                &[],
            ),
            LangKind::Zig => extract_after_keywords(
                trimmed,
                &[
                    ("fn ", OutlineKind::Function),
                    ("test ", OutlineKind::Function),
                ],
                &["pub", "export", "extern", "inline"],
            ),
            LangKind::R => extract_r_function(trimmed),
            _ => None,
        };
        if let Some((name, sym_kind, col_in_trimmed)) = sym {
            let line = row as u32;
            let character = raw_line
                .get(..indent + col_in_trimmed)
                .unwrap_or_default()
                .encode_utf16()
                .count() as u32;
            let depth = u16::from(indent >= 2);
            out.push(OutlineSymbol {
                name,
                kind: sym_kind,
                line,
                character,
                range_start_line: line,
                range_end_line: line,
                range_start_character: 0,
                range_end_character: u32::MAX,
                detail: None,
                depth,
            });
        }
    }
    out
}

fn extract_after_keywords(
    trimmed: &str,
    decls: &[(&str, OutlineKind)],
    modifiers: &[&str],
) -> Option<(String, OutlineKind, usize)> {
    let mut rest = trimmed;
    let mut offset = 0usize;
    loop {
        let mut advanced = false;
        for &m in modifiers {
            if let Some(after) = rest.strip_prefix(m)
                && after.starts_with(char::is_whitespace)
            {
                let next = after.trim_start();
                offset += rest.len() - next.len();
                rest = next;
                advanced = true;
                break;
            }
        }
        if !advanced {
            break;
        }
    }
    for &(kw, kind) in decls {
        if let Some(after) = rest.strip_prefix(kw) {
            let trimmed_after = after.trim_start();
            let col = offset + (rest.len() - trimmed_after.len());
            let name = take_symbol_name(trimmed_after)?;
            return Some((name.to_string(), kind, col));
        }
    }
    None
}

fn take_symbol_name(s: &str) -> Option<&str> {
    if let Some(quoted) = s.strip_prefix('"') {
        let end = quoted.find('"')?;
        let name = &quoted[..end];
        return (!name.is_empty()).then_some(name);
    }
    let end = s
        .find(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '.' | '?' | '!')))
        .unwrap_or(s.len());
    let name = &s[..end];
    (!name.is_empty()).then_some(name)
}

fn extract_hcl_block(trimmed: &str) -> Option<(String, OutlineKind, usize)> {
    for &(kw, kind) in &[
        ("resource ", OutlineKind::Struct),
        ("data ", OutlineKind::Struct),
        ("module ", OutlineKind::Module),
        ("variable ", OutlineKind::Variable),
        ("output ", OutlineKind::Property),
        ("provider ", OutlineKind::Module),
    ] {
        if let Some(after) = trimmed.strip_prefix(kw) {
            let labels: Vec<&str> = after
                .split('"')
                .skip(1)
                .step_by(2)
                .filter(|s| !s.is_empty())
                .collect();
            if !labels.is_empty() {
                return Some((labels.join("."), kind, kw.len()));
            }
        }
    }
    None
}

fn extract_r_function(trimmed: &str) -> Option<(String, OutlineKind, usize)> {
    let (lhs, rhs) = trimmed.split_once("<-")?;
    if !rhs.trim_start().starts_with("function") {
        return None;
    }
    let name = lhs.trim();
    if name.is_empty() || name.contains(char::is_whitespace) {
        return None;
    }
    Some((name.to_string(), OutlineKind::Function, 0))
}

/// The kinds a query, or an extension's program, can name.
const KINDS: [(&str, OutlineKind); 15] = [
    ("function", OutlineKind::Function),
    ("method", OutlineKind::Method),
    ("struct", OutlineKind::Struct),
    ("enum", OutlineKind::Enum),
    ("enum_member", OutlineKind::EnumMember),
    ("interface", OutlineKind::Interface),
    ("class", OutlineKind::Class),
    ("constant", OutlineKind::Constant),
    ("field", OutlineKind::Field),
    ("module", OutlineKind::Module),
    ("namespace", OutlineKind::Namespace),
    ("constructor", OutlineKind::Constructor),
    ("property", OutlineKind::Property),
    ("variable", OutlineKind::Variable),
    ("key", OutlineKind::Key),
];

fn kind_from_suffix(suffix: &str) -> OutlineKind {
    let known = KINDS.iter().find(|(name, _)| *name == suffix);
    known.map_or(OutlineKind::Field, |(_, kind)| *kind)
}

fn suffix_of(kind: OutlineKind) -> &'static str {
    let known = KINDS.iter().find(|(_, of)| *of == kind);
    known.map_or("field", |(name, _)| name)
}

const C_QUERY: &str = r#"
(function_definition declarator: (function_declarator declarator: (identifier) @name.function)) @item
(function_definition
  declarator: (pointer_declarator
    declarator: (function_declarator declarator: (identifier) @name.function))) @item
(struct_specifier name: (type_identifier) @name.struct body: (_)) @item
(union_specifier name: (type_identifier) @name.struct body: (_)) @item
(enum_specifier name: (type_identifier) @name.enum body: (_)) @item
(enumerator name: (identifier) @name.enum_member) @item
(field_declaration declarator: (field_identifier) @name.field) @item
(type_definition declarator: (type_identifier) @name.interface) @item
(preproc_function_def name: (identifier) @name.function) @item
"#;

const CPP_QUERY: &str = r#"
(function_definition declarator: (function_declarator declarator: (identifier) @name.function)) @item
(function_definition
  declarator: (function_declarator
    declarator: [
      (field_identifier) (qualified_identifier) (destructor_name) (operator_name)
    ] @name.method)) @item
(function_definition
  declarator: (pointer_declarator
    declarator: (function_declarator
      declarator: [(identifier) (field_identifier) (qualified_identifier)] @name.function))) @item
(function_definition
  declarator: (reference_declarator
    (function_declarator
      declarator: [
        (identifier) (field_identifier) (qualified_identifier) (operator_name)
      ] @name.function))) @item
(namespace_definition name: (_) @name.namespace) @item
(class_specifier name: (type_identifier) @name.class body: (_)) @item
(struct_specifier name: (type_identifier) @name.struct body: (_)) @item
(union_specifier name: (type_identifier) @name.struct body: (_)) @item
(enum_specifier name: (type_identifier) @name.enum body: (_)) @item
(enumerator name: (identifier) @name.enum_member) @item
(field_declaration declarator: (field_identifier) @name.field) @item
(alias_declaration name: (type_identifier) @name.interface) @item
(type_definition declarator: (type_identifier) @name.interface) @item
(preproc_function_def name: (identifier) @name.function) @item
"#;

const RUST_QUERY: &str = r#"
(function_item name: (identifier) @name.function) @item
(struct_item name: (type_identifier) @name.struct) @item
(union_item name: (type_identifier) @name.struct) @item
(enum_item name: (type_identifier) @name.enum) @item
(enum_variant name: (identifier) @name.enum_member) @item
(trait_item name: (type_identifier) @name.interface) @item
(type_item name: (type_identifier) @name.interface) @item
(mod_item name: (identifier) @name.module) @item
(const_item name: (identifier) @name.constant) @item
(static_item name: (identifier) @name.constant) @item
(macro_definition name: (identifier) @name.function) @item
(impl_item type: (type_identifier) @name.class) @item
(field_declaration name: (field_identifier) @name.field) @item
"#;

const PYTHON_QUERY: &str = r#"
(function_definition name: (identifier) @name.function) @item
(class_definition name: (identifier) @name.class) @item
"#;

const JS_QUERY: &str = r#"
(function_declaration name: (identifier) @name.function) @item
(generator_function_declaration name: (identifier) @name.function) @item
(class_declaration name: (identifier) @name.class) @item
(method_definition name: (property_identifier) @name.method) @item
"#;

const TS_QUERY: &str = r#"
(function_declaration name: (identifier) @name.function) @item
(class_declaration name: (type_identifier) @name.class) @item
(abstract_class_declaration name: (type_identifier) @name.class) @item
(method_definition name: (property_identifier) @name.method) @item
(interface_declaration name: (type_identifier) @name.interface) @item
(type_alias_declaration name: (type_identifier) @name.interface) @item
(enum_declaration name: (identifier) @name.enum) @item
"#;

const GO_QUERY: &str = r#"
(function_declaration name: (identifier) @name.function) @item
(method_declaration name: (field_identifier) @name.method) @item
(type_spec name: (type_identifier) @name.struct) @item
(const_spec name: (identifier) @name.constant) @item
"#;

const LUA_QUERY: &str = r#"
(function_declaration name: (identifier) @name.function) @item
(function_declaration name: (dot_index_expression field: (identifier) @name.function)) @item
(function_declaration name: (method_index_expression method: (identifier) @name.method)) @item
(field
  name: (identifier) @name.function
  value: (function_definition)) @item
(assignment_statement
  (variable_list
    .
    name: [
      (identifier) @name.function
      (dot_index_expression field: (identifier) @name.function)
    ])
  (expression_list
    .
    value: (function_definition))) @item
"#;

// The definition patterns of tree-sitter-ql's own `tags.scm`, recaptured in
// this file's `@item` / `@name.<kind>` shape. A `newtype` and its branches
// read as an enum and its members; member predicates nest under their class
// by byte containment.
const QL_QUERY: &str = r#"
(classlessPredicate name: (predicateName) @name.function) @item
(memberPredicate name: (predicateName) @name.method) @item
(module name: (moduleName) @name.module) @item
(dataclass name: (className) @name.class) @item
(datatype name: (className) @name.enum) @item
(datatypeBranch name: (className) @name.enum_member) @item
"#;

// The definition patterns of each grammar's own `tags.scm`, widened to the
// constructors, enums, records and fields an outline shows (#1651).
const JAVA_QUERY: &str = r#"
(class_declaration name: (identifier) @name.class) @item
(record_declaration name: (identifier) @name.class) @item
(interface_declaration name: (identifier) @name.interface) @item
(annotation_type_declaration name: (identifier) @name.interface) @item
(enum_declaration name: (identifier) @name.enum) @item
(enum_constant name: (identifier) @name.enum_member) @item
(constructor_declaration name: (identifier) @name.constructor) @item
(compact_constructor_declaration name: (identifier) @name.constructor) @item
(method_declaration name: (identifier) @name.method) @item
(field_declaration declarator: (variable_declarator name: (identifier) @name.field)) @item
"#;

const RUBY_QUERY: &str = r#"
(module name: [(constant) @name.module (scope_resolution name: (_) @name.module)]) @item
(class name: [(constant) @name.class (scope_resolution name: (_) @name.class)]) @item
(method name: (_) @name.method) @item
(singleton_method name: (_) @name.method) @item
"#;

const CSHARP_QUERY: &str = r#"
(namespace_declaration name: (_) @name.module) @item
(file_scoped_namespace_declaration name: (_) @name.module) @item
(class_declaration name: (identifier) @name.class) @item
(record_declaration name: (identifier) @name.class) @item
(struct_declaration name: (identifier) @name.struct) @item
(interface_declaration name: (identifier) @name.interface) @item
(enum_declaration name: (identifier) @name.enum) @item
(enum_member_declaration name: (identifier) @name.enum_member) @item
(constructor_declaration name: (identifier) @name.constructor) @item
(method_declaration name: (identifier) @name.method) @item
(property_declaration name: (identifier) @name.property) @item
(field_declaration (variable_declaration (variable_declarator name: (identifier) @name.field))) @item
"#;

#[cfg(test)]
mod tests {
    use super::*;

    type Sym<'a> = (&'a str, OutlineKind, u16);

    struct OutlineCase {
        label: &'static str,
        lang: LangKind,
        src: &'static [u8],
        exact: bool,
        expected: &'static [Sym<'static>],
    }

    fn names_kinds_depths(syms: &[OutlineSymbol]) -> Vec<Sym<'_>> {
        syms.iter()
            .map(|s| (s.name.as_str(), s.kind, s.depth))
            .collect()
    }

    fn check_cases(cases: &[OutlineCase]) {
        for c in cases {
            let syms = symbols_for(c.lang, c.src);
            let got = names_kinds_depths(&syms);
            if c.exact {
                assert_eq!(got.as_slice(), c.expected, "{}", c.label);
            } else {
                for sym in c.expected {
                    assert!(got.contains(sym), "{}: missing {sym:?} in {got:?}", c.label);
                }
            }
        }
    }

    /// Core bundled grammars extract nested outlines in document order.
    #[test]
    fn extracts_core_language_outlines() {
        check_cases(&[
            OutlineCase {
                label: "rust struct/impl/enum",
                lang: LangKind::Rust,
                src: b"struct Foo { x: i32 }\n\nimpl Foo {\n    fn new() -> Self { Foo { x: 0 } }\n    fn get(&self) -> i32 { self.x }\n}\n\nenum Color {\n    Red,\n    Green,\n}\n\nfn free() {}\n",
                exact: true,
                expected: &[
                    ("Foo", OutlineKind::Struct, 0),
                    ("x", OutlineKind::Field, 1),
                    ("Foo", OutlineKind::Class, 0),
                    ("new", OutlineKind::Function, 1),
                    ("get", OutlineKind::Function, 1),
                    ("Color", OutlineKind::Enum, 0),
                    ("Red", OutlineKind::EnumMember, 1),
                    ("Green", OutlineKind::EnumMember, 1),
                    ("free", OutlineKind::Function, 0),
                ],
            },
            OutlineCase {
                label: "python class and methods",
                lang: LangKind::Python,
                src: b"def top():\n    pass\n\nclass Greeter:\n    def __init__(self):\n        pass\n    def hi(self):\n        pass\n",
                exact: true,
                expected: &[
                    ("top", OutlineKind::Function, 0),
                    ("Greeter", OutlineKind::Class, 0),
                    ("__init__", OutlineKind::Function, 1),
                    ("hi", OutlineKind::Function, 1),
                ],
            },
            OutlineCase {
                label: "typescript interface and class",
                lang: LangKind::TypeScript,
                src: b"interface Shape { area(): number }\n\nclass Circle {\n  radius(): number { return 1; }\n}\n",
                exact: false,
                expected: &[
                    ("Shape", OutlineKind::Interface, 0),
                    ("Circle", OutlineKind::Class, 0),
                    ("radius", OutlineKind::Method, 1),
                ],
            },
            OutlineCase {
                label: "go struct and methods",
                lang: LangKind::Go,
                src: b"package main\n\ntype Point struct {\n\tX int\n}\n\nfunc (p Point) Norm() int {\n\treturn p.X\n}\n\nfunc Free() {}\n",
                exact: false,
                expected: &[
                    ("Point", OutlineKind::Struct, 0),
                    ("Norm", OutlineKind::Method, 0),
                    ("Free", OutlineKind::Function, 0),
                ],
            },
            OutlineCase {
                label: "lua functions and methods",
                lang: LangKind::Lua,
                src: b"function greet() end\nfunction Player.new() end\nfunction Player:move() end\nlocal Player = { jump = function() end }\nPlayer.attack = function() end\n",
                exact: false,
                expected: &[
                    ("greet", OutlineKind::Function, 0),
                    ("new", OutlineKind::Function, 0),
                    ("move", OutlineKind::Method, 0),
                    ("jump", OutlineKind::Function, 0),
                    ("attack", OutlineKind::Function, 0),
                ],
            },
            OutlineCase {
                label: "codeql modules, classes and predicates",
                lang: LangKind::Ql,
                src: b"module Util {\n  predicate isSmall(int i) { i < 10 }\n}\n\nclass Small extends int {\n  Small() { this = 1 }\n  int twice() { result = this * 2 }\n}\n",
                exact: false,
                expected: &[
                    ("Util", OutlineKind::Module, 0),
                    ("isSmall", OutlineKind::Function, 1),
                    ("Small", OutlineKind::Class, 0),
                    ("twice", OutlineKind::Method, 1),
                ],
            },
        ]);
    }

    /// #1651: Java (classes, interfaces, enums, record compact constructors),
    /// Ruby (nested modules/classes, `A::B`, singleton methods), and C#
    /// (namespaces, classes, properties, interfaces, structs, enums).
    #[test]
    fn extracts_java_ruby_and_csharp_outlines() {
        check_cases(&[
            OutlineCase {
                label: "java classes, constructors, methods, fields, interfaces, enums",
                lang: LangKind::Java,
                src: b"public class Cart {\n    private int total;\n    public Cart(int total) { this.total = total; }\n    public int getTotal() { return total; }\n    public void addItem(int price) { this.total += price; }\n}\n\ninterface Priced { int price(); }\nenum Size { SMALL, LARGE }\n",
                exact: true,
                expected: &[
                    ("Cart", OutlineKind::Class, 0),
                    ("total", OutlineKind::Field, 1),
                    ("Cart", OutlineKind::Constructor, 1),
                    ("getTotal", OutlineKind::Method, 1),
                    ("addItem", OutlineKind::Method, 1),
                    ("Priced", OutlineKind::Interface, 0),
                    ("price", OutlineKind::Method, 1),
                    ("Size", OutlineKind::Enum, 0),
                    ("SMALL", OutlineKind::EnumMember, 1),
                    ("LARGE", OutlineKind::EnumMember, 1),
                ],
            },
            OutlineCase {
                label: "java record compact constructor",
                lang: LangKind::Java,
                src: b"record Range(int lo, int hi) {\n    Range {\n        if (lo > hi) throw new IllegalArgumentException();\n    }\n}\n",
                exact: true,
                expected: &[
                    ("Range", OutlineKind::Class, 0),
                    ("Range", OutlineKind::Constructor, 1),
                ],
            },
            OutlineCase {
                label: "ruby modules, classes, scoped classes and methods",
                lang: LangKind::Ruby,
                src: b"module Shop\n  class Cart\n    def get_total\n      @total\n    end\n    def self.empty\n      new\n    end\n  end\nend\n\nclass Shop::Item\n  def price\n    1\n  end\nend\n",
                exact: true,
                expected: &[
                    ("Shop", OutlineKind::Module, 0),
                    ("Cart", OutlineKind::Class, 1),
                    ("get_total", OutlineKind::Method, 2),
                    ("empty", OutlineKind::Method, 2),
                    ("Item", OutlineKind::Class, 0),
                    ("price", OutlineKind::Method, 1),
                ],
            },
            OutlineCase {
                label: "csharp namespace, types and members",
                lang: LangKind::CSharp,
                src: b"namespace Shop {\n  public class Cart {\n    private int total;\n    public int Count { get; set; }\n    public Cart(int total) { this.total = total; }\n    public int GetTotal() { return total; }\n  }\n  interface IPriced { int Price(); }\n  struct Point { }\n  enum Size { Small, Large }\n}\n",
                exact: true,
                expected: &[
                    ("Shop", OutlineKind::Module, 0),
                    ("Cart", OutlineKind::Class, 1),
                    ("total", OutlineKind::Field, 2),
                    ("Count", OutlineKind::Property, 2),
                    ("Cart", OutlineKind::Constructor, 2),
                    ("GetTotal", OutlineKind::Method, 2),
                    ("IPriced", OutlineKind::Interface, 1),
                    ("Price", OutlineKind::Method, 2),
                    ("Point", OutlineKind::Struct, 1),
                    ("Size", OutlineKind::Enum, 1),
                    ("Small", OutlineKind::EnumMember, 2),
                    ("Large", OutlineKind::EnumMember, 2),
                ],
            },
        ]);
    }

    #[test]
    fn extracts_c_and_cpp_outlines() {
        use OutlineKind::*;
        check_cases(&[
            OutlineCase {
                label: "c",
                lang: LangKind::C,
                src: b"#define TWICE(x) ((x) * 2)\ntypedef struct { int a; } pair_t;\nstruct node { struct node *next; int value; };\nenum color { RED, BLUE };\nstatic int add(int a) { return a; }\nchar *name(void) { return 0; }\nint declared(int a);\n",
                exact: true,
                expected: &[
                    ("TWICE", Function, 0),
                    ("pair_t", Interface, 0),
                    ("a", Field, 1),
                    ("node", Struct, 0),
                    ("value", Field, 1),
                    ("color", Enum, 0),
                    ("RED", EnumMember, 1),
                    ("BLUE", EnumMember, 1),
                    ("add", Function, 0),
                    ("name", Function, 0),
                ],
            },
            OutlineCase {
                label: "cpp",
                lang: LangKind::Cpp,
                src: b"namespace app {\nclass Led {\npublic:\n  Led() {}\n  ~Led() {}\n  bool operator==(const Led &o) { return true; }\n  Led &self() { return *this; }\n  int pin;\n};\n}\nusing Id = int;\ntemplate <typename T> T twice(T a) { return a + a; }\nvoid app::Led::blink() {}\nclass Later;\n",
                exact: true,
                expected: &[
                    ("app", Namespace, 0),
                    ("Led", Class, 1),
                    ("Led", Function, 2),
                    ("~Led", Method, 2),
                    ("operator==", Method, 2),
                    ("self", Function, 2),
                    ("pin", Field, 2),
                    ("Id", Interface, 0),
                    ("twice", Function, 0),
                    ("app::Led::blink", Method, 0),
                ],
            },
        ]);
    }

    /// `int x, y;` is one declaration with two declarators: two sibling
    /// fields, neither nested under the other. Likewise in C#.
    #[test]
    fn multi_declarator_fields_are_siblings() {
        check_cases(&[
            OutlineCase {
                label: "java multi-declarator fields",
                lang: LangKind::Java,
                src: b"class P {\n    int x, y;\n    void m() {}\n}\n",
                exact: true,
                expected: &[
                    ("P", OutlineKind::Class, 0),
                    ("x", OutlineKind::Field, 1),
                    ("y", OutlineKind::Field, 1),
                    ("m", OutlineKind::Method, 1),
                ],
            },
            OutlineCase {
                label: "csharp multi-declarator fields",
                lang: LangKind::CSharp,
                src: b"class P {\n    int x, y;\n    void M() {}\n}\n",
                exact: true,
                expected: &[
                    ("P", OutlineKind::Class, 0),
                    ("x", OutlineKind::Field, 1),
                    ("y", OutlineKind::Field, 1),
                    ("M", OutlineKind::Method, 1),
                ],
            },
        ]);
    }

    /// #1651 negative: unsupported languages and files with only comments or
    /// expressions yield no outline symbols.
    #[test]
    fn returns_empty_for_unsupported_or_definitionless_sources() {
        for (lang, src) in [
            (LangKind::Json, &b"{\"a\": 1}"[..]),
            (LangKind::Java, b"// just a note\n/* and another */\n"),
            (LangKind::Ruby, b"# a note\nputs total\ncart.add_item(3)\n"),
            (LangKind::CSharp, b"// a note\nusing System;\n"),
        ] {
            assert!(symbols_for(lang, src).is_empty(), "{lang:?}");
        }
    }

    /// `Gemfile`, `Rakefile` and friends have no extension but are Ruby, so
    /// the path-based entry point outlines them.
    #[test]
    fn extensionless_ruby_files_are_outlined_by_name() {
        let lines = ["def build".to_string(), "end".to_string()];
        for name in ["Gemfile", "Rakefile", "Guardfile", "Vagrantfile"] {
            let syms = symbols_for_lines(std::path::Path::new(name), &lines);
            assert_eq!(
                names_kinds_depths(&syms).as_slice(),
                &[("build", OutlineKind::Method, 0)],
                "{name}"
            );
        }
    }

    #[test]
    fn selection_point_targets_the_name_not_the_keyword() {
        let src = b"fn alpha() {}\n";
        let syms = symbols_for(LangKind::Rust, src);
        assert_eq!(syms[0].name, "alpha");
        // `fn ` is three columns; the name starts at column 3.
        assert_eq!((syms[0].line, syms[0].character), (0, 3));
    }

    /// #1632: declarative outlines extract top-level symbols for newly added
    /// languages (Kotlin, Terraform/HCL, Protobuf, INI, Elixir, Zig, R).
    #[test]
    fn issue_1632_languages_produce_declarative_outlines() {
        assert_eq!(
            names_kinds_depths(&symbols_for(
                LangKind::Kotlin,
                b"data class User(val id: Int)\n  fun greet() {}\n"
            )),
            vec![
                ("User", OutlineKind::Class, 0),
                ("greet", OutlineKind::Function, 1),
            ]
        );
        assert_eq!(
            names_kinds_depths(&symbols_for(
                LangKind::Hcl,
                b"resource \"aws_s3_bucket\" \"logs\" {}\nvariable \"region\" {}\n"
            )),
            vec![
                ("aws_s3_bucket.logs", OutlineKind::Struct, 0),
                ("region", OutlineKind::Variable, 0),
            ]
        );
        assert_eq!(
            names_kinds_depths(&symbols_for(
                LangKind::Protobuf,
                b"message User {}\nservice Auth {\n  rpc Login(Req) returns (Res);\n}\n"
            )),
            vec![
                ("User", OutlineKind::Struct, 0),
                ("Auth", OutlineKind::Interface, 0),
                ("Login", OutlineKind::Method, 1),
            ]
        );
        assert_eq!(
            names_kinds_depths(&symbols_for(LangKind::Ini, b"[server]\nport = 8080\n")),
            vec![("server", OutlineKind::Module, 0)]
        );
    }
}

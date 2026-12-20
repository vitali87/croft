//! Declarative and runtime-loaded syntax grammars (#1632).
//!
//! Two capabilities share one registry:
//! 1. **Built-in declarative grammars** for widely used languages that don't
//!    bundle a compiled tree-sitter C parser (PHP, Kotlin, Swift, Dart,
//!    Elixir, Terraform/HCL, GraphQL, Protocol Buffers, INI, Haskell, Zig, R).
//!    Every token is coloured through the active [`SyntaxPalette`], comment
//!    tags (`TODO`/`FIXME`/…) are highlighted through [`comment_keyword_spans`],
//!    and string/comment byte ranges are returned as `protected` so
//!    bracket-pair colorisation skips them.
//! 2. **Extension grammars** are data. An extension can register portable
//!    token rules, or queries against a parser bundled in the executable.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, PoisonError, RwLock};

use tree_sitter_highlight::HighlightConfiguration;

use super::{
    HiSpan, LangKind, SyntaxPalette, comment_keyword_spans, palette_is_light,
    palette_style_for_name, project_range,
};
use crate::lsp::manifest::{self, GrammarDecl};

/// Pure-data specification for a declarative syntax grammar (used both for the
/// 12 built-in non-tree-sitter languages and for `[[grammars]]` declared in
/// user extensions).
#[derive(Clone, Debug)]
pub(crate) struct DeclarativeGrammar {
    pub line_comments: Vec<String>,
    pub block_comments: Vec<(String, String)>,
    pub nested_block_comments: bool,
    pub keywords: Vec<String>,
    pub types: Vec<String>,
    pub constants: Vec<String>,
    pub builtins: Vec<String>,
    pub decorators: Vec<String>,
    pub string_delimiters: Vec<String>,
    pub triple_quotes: bool,
    pub ini_sections: bool,
    pub pascal_case_types: bool,
    /// Highlight `$ident` variables (PHP) as constants/variables and `<?php` / `?>` tags.
    pub dollar_vars: bool,
    /// Highlight `:atom` literals (Elixir) as constants.
    pub colon_atoms: bool,
}

impl DeclarativeGrammar {
    fn from_decl(decl: &GrammarDecl) -> Self {
        let string_delimiters = if decl.string_delimiters.is_empty() {
            vec![String::from("\""), String::from("'")]
        } else {
            decl.string_delimiters.clone()
        };
        Self {
            line_comments: decl.line_comments.clone(),
            block_comments: decl
                .block_comments
                .iter()
                .map(|[a, b]| (a.clone(), b.clone()))
                .collect(),
            nested_block_comments: decl.nested_block_comments,
            keywords: decl.keywords.clone(),
            types: decl.types.clone(),
            constants: decl.constants.clone(),
            builtins: decl.builtins.clone(),
            decorators: decl.decorators.clone(),
            string_delimiters,
            triple_quotes: true,
            ini_sections: decl.ini_sections,
            pascal_case_types: decl.pascal_case_types,
            dollar_vars: false,
            colon_atoms: false,
        }
    }

    fn has_rules(&self) -> bool {
        !self.line_comments.is_empty()
            || !self.block_comments.is_empty()
            || !self.keywords.is_empty()
            || !self.types.is_empty()
            || !self.constants.is_empty()
            || !self.builtins.is_empty()
            || !self.decorators.is_empty()
            || self.ini_sections
    }
}

/// Static declarative spec for the 12 built-in non-tree-sitter languages (#1632).
pub(crate) fn builtin_declarative(kind: LangKind) -> Option<&'static DeclarativeGrammar> {
    static BUILTINS: OnceLock<HashMap<LangKind, DeclarativeGrammar>> = OnceLock::new();
    let map = BUILTINS.get_or_init(build_builtin_declaratives);
    map.get(&kind)
}

fn sv(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

fn build_builtin_declaratives() -> HashMap<LangKind, DeclarativeGrammar> {
    let mut m = HashMap::new();

    m.insert(
        LangKind::Php,
        DeclarativeGrammar {
            line_comments: sv(&["//", "#"]),
            block_comments: vec![("/*".into(), "*/".into())],
            nested_block_comments: false,
            keywords: sv(&[
                "abstract",
                "and",
                "array",
                "as",
                "break",
                "callable",
                "case",
                "catch",
                "class",
                "clone",
                "const",
                "continue",
                "declare",
                "default",
                "do",
                "echo",
                "else",
                "elseif",
                "empty",
                "enddeclare",
                "endfor",
                "endforeach",
                "endif",
                "endswitch",
                "endwhile",
                "enum",
                "eval",
                "exit",
                "extends",
                "final",
                "finally",
                "fn",
                "for",
                "foreach",
                "function",
                "global",
                "goto",
                "if",
                "implements",
                "include",
                "include_once",
                "instanceof",
                "insteadof",
                "interface",
                "isset",
                "list",
                "match",
                "namespace",
                "new",
                "or",
                "print",
                "private",
                "protected",
                "public",
                "readonly",
                "require",
                "require_once",
                "return",
                "static",
                "switch",
                "throw",
                "trait",
                "try",
                "unset",
                "use",
                "var",
                "while",
                "xor",
                "yield",
            ]),
            types: sv(&[
                "int", "float", "string", "bool", "void", "mixed", "never", "object", "iterable",
                "self", "parent",
            ]),
            constants: sv(&[
                "true",
                "false",
                "null",
                "TRUE",
                "FALSE",
                "NULL",
                "__FILE__",
                "__LINE__",
                "__DIR__",
                "__CLASS__",
                "__FUNCTION__",
                "__METHOD__",
                "__NAMESPACE__",
            ]),
            builtins: sv(&["$this", "die", "count", "strlen", "array_map", "var_dump"]),
            decorators: sv(&["#["]),
            string_delimiters: sv(&["\"", "'"]),
            triple_quotes: false,
            ini_sections: false,
            pascal_case_types: true,
            dollar_vars: true,
            colon_atoms: false,
        },
    );

    m.insert(
        LangKind::Kotlin,
        DeclarativeGrammar {
            line_comments: sv(&["//"]),
            block_comments: vec![("/*".into(), "*/".into())],
            nested_block_comments: true,
            keywords: sv(&[
                "abstract",
                "actual",
                "annotation",
                "as",
                "break",
                "by",
                "catch",
                "class",
                "companion",
                "const",
                "constructor",
                "continue",
                "crossinline",
                "data",
                "delegate",
                "do",
                "dynamic",
                "else",
                "enum",
                "expect",
                "external",
                "field",
                "file",
                "final",
                "finally",
                "for",
                "fun",
                "get",
                "if",
                "import",
                "in",
                "infix",
                "init",
                "inline",
                "inner",
                "interface",
                "internal",
                "is",
                "lateinit",
                "noinline",
                "object",
                "open",
                "operator",
                "out",
                "override",
                "package",
                "param",
                "private",
                "property",
                "protected",
                "public",
                "reified",
                "return",
                "sealed",
                "set",
                "super",
                "suspend",
                "tailrec",
                "this",
                "throw",
                "try",
                "typealias",
                "typeof",
                "val",
                "value",
                "var",
                "vararg",
                "when",
                "where",
                "while",
            ]),
            types: sv(&[
                "Any",
                "Unit",
                "Nothing",
                "Boolean",
                "Byte",
                "Short",
                "Int",
                "Long",
                "Float",
                "Double",
                "Char",
                "String",
                "Array",
                "List",
                "MutableList",
                "Map",
                "MutableMap",
                "Set",
                "MutableSet",
                "Sequence",
                "Pair",
                "Triple",
                "Result",
            ]),
            constants: sv(&["true", "false", "null"]),
            builtins: sv(&[
                "println", "print", "require", "check", "error", "TODO", "listOf", "mapOf", "setOf",
            ]),
            decorators: sv(&["@"]),
            string_delimiters: sv(&["\"", "'"]),
            triple_quotes: true,
            ini_sections: false,
            pascal_case_types: true,
            dollar_vars: false,
            colon_atoms: false,
        },
    );

    m.insert(
        LangKind::Swift,
        DeclarativeGrammar {
            line_comments: sv(&["//"]),
            block_comments: vec![("/*".into(), "*/".into())],
            nested_block_comments: true,
            keywords: sv(&[
                "actor",
                "any",
                "as",
                "associatedtype",
                "async",
                "await",
                "borrowing",
                "break",
                "case",
                "catch",
                "class",
                "consuming",
                "continue",
                "default",
                "defer",
                "deinit",
                "do",
                "else",
                "enum",
                "extension",
                "fallthrough",
                "fileprivate",
                "for",
                "func",
                "get",
                "guard",
                "if",
                "import",
                "in",
                "indirect",
                "infix",
                "init",
                "inout",
                "internal",
                "is",
                "isolated",
                "lazy",
                "let",
                "mutating",
                "nonisolated",
                "nonmutating",
                "open",
                "operator",
                "optional",
                "override",
                "package",
                "postfix",
                "precedencegroup",
                "prefix",
                "private",
                "protocol",
                "public",
                "repeat",
                "required",
                "rethrows",
                "return",
                "self",
                "Self",
                "set",
                "some",
                "static",
                "struct",
                "subscript",
                "super",
                "switch",
                "throw",
                "throws",
                "try",
                "typealias",
                "unowned",
                "var",
                "weak",
                "where",
                "while",
            ]),
            types: sv(&[
                "Int",
                "Int8",
                "Int16",
                "Int32",
                "Int64",
                "UInt",
                "Float",
                "Double",
                "Bool",
                "String",
                "Character",
                "Array",
                "Dictionary",
                "Set",
                "Optional",
                "Result",
                "Void",
                "Any",
                "AnyObject",
                "Error",
                "Task",
            ]),
            constants: sv(&["true", "false", "nil"]),
            builtins: sv(&[
                "print",
                "debugPrint",
                "fatalError",
                "precondition",
                "assert",
            ]),
            decorators: sv(&["@", "#"]),
            string_delimiters: sv(&["\""]),
            triple_quotes: true,
            ini_sections: false,
            pascal_case_types: true,
            dollar_vars: false,
            colon_atoms: false,
        },
    );

    m.insert(
        LangKind::Dart,
        DeclarativeGrammar {
            line_comments: sv(&["//"]),
            block_comments: vec![("/*".into(), "*/".into())],
            nested_block_comments: false,
            keywords: sv(&[
                "abstract",
                "as",
                "assert",
                "async",
                "await",
                "base",
                "break",
                "case",
                "catch",
                "class",
                "const",
                "continue",
                "covariant",
                "default",
                "deferred",
                "do",
                "else",
                "enum",
                "export",
                "extends",
                "extension",
                "external",
                "factory",
                "final",
                "finally",
                "for",
                "Function",
                "get",
                "hide",
                "if",
                "implements",
                "import",
                "in",
                "interface",
                "is",
                "late",
                "library",
                "mixin",
                "new",
                "on",
                "operator",
                "part",
                "required",
                "rethrow",
                "return",
                "sealed",
                "set",
                "show",
                "static",
                "super",
                "switch",
                "sync",
                "this",
                "throw",
                "try",
                "typedef",
                "var",
                "when",
                "while",
                "with",
                "yield",
            ]),
            types: sv(&[
                "void",
                "dynamic",
                "Object",
                "Never",
                "int",
                "double",
                "num",
                "bool",
                "String",
                "List",
                "Map",
                "Set",
                "Iterable",
                "Future",
                "Stream",
                "Widget",
                "BuildContext",
                "State",
            ]),
            constants: sv(&["true", "false", "null"]),
            builtins: sv(&["print", "identical"]),
            decorators: sv(&["@"]),
            string_delimiters: sv(&["\"", "'"]),
            triple_quotes: true,
            ini_sections: false,
            pascal_case_types: true,
            dollar_vars: false,
            colon_atoms: false,
        },
    );

    m.insert(
        LangKind::Elixir,
        DeclarativeGrammar {
            line_comments: sv(&["#"]),
            block_comments: Vec::new(),
            nested_block_comments: false,
            keywords: sv(&[
                "after",
                "alias",
                "and",
                "case",
                "catch",
                "cond",
                "def",
                "defdelegate",
                "defexception",
                "defguard",
                "defguardp",
                "defimpl",
                "defmacro",
                "defmacrop",
                "defmodule",
                "defoverridable",
                "defp",
                "defprotocol",
                "defstruct",
                "do",
                "else",
                "end",
                "fn",
                "for",
                "if",
                "import",
                "in",
                "not",
                "or",
                "quote",
                "raise",
                "receive",
                "require",
                "rescue",
                "reraise",
                "super",
                "throw",
                "try",
                "unless",
                "unquote",
                "unquote_splicing",
                "use",
                "when",
                "with",
            ]),
            types: sv(&[
                "Enum",
                "Map",
                "List",
                "Keyword",
                "Tuple",
                "String",
                "Integer",
                "Float",
                "Atom",
                "Stream",
                "Task",
                "Agent",
                "GenServer",
                "Supervisor",
                "Process",
                "IO",
                "File",
                "Path",
                "System",
                "Kernel",
            ]),
            constants: sv(&["true", "false", "nil"]),
            builtins: sv(&[
                "inspect", "puts", "elem", "put_elem", "hd", "tl", "length", "is_nil",
            ]),
            decorators: sv(&["@"]),
            string_delimiters: sv(&["\"", "'"]),
            triple_quotes: true,
            ini_sections: false,
            pascal_case_types: true,
            dollar_vars: false,
            colon_atoms: true,
        },
    );

    m.insert(
        LangKind::Hcl,
        DeclarativeGrammar {
            line_comments: sv(&["#", "//"]),
            block_comments: vec![("/*".into(), "*/".into())],
            nested_block_comments: false,
            keywords: sv(&[
                "resource",
                "data",
                "variable",
                "output",
                "locals",
                "module",
                "provider",
                "terraform",
                "required_providers",
                "backend",
                "lifecycle",
                "dynamic",
                "for_each",
                "count",
                "depends_on",
                "for",
                "in",
                "if",
                "else",
                "endif",
                "endfor",
                "moved",
                "import",
                "check",
                "assert",
                "precondition",
                "postcondition",
                "ephemeral",
            ]),
            types: sv(&[
                "string", "number", "bool", "list", "set", "map", "object", "tuple", "any",
            ]),
            constants: sv(&["true", "false", "null"]),
            builtins: sv(&[
                "var",
                "local",
                "path",
                "each",
                "self",
                "lookup",
                "merge",
                "concat",
                "coalesce",
                "format",
                "join",
                "split",
                "jsonencode",
                "jsondecode",
                "yamldecode",
                "file",
                "templatefile",
                "length",
                "keys",
                "values",
                "toset",
                "tolist",
                "tomap",
                "try",
            ]),
            decorators: Vec::new(),
            string_delimiters: sv(&["\""]),
            triple_quotes: false,
            ini_sections: false,
            pascal_case_types: false,
            dollar_vars: false,
            colon_atoms: false,
        },
    );

    m.insert(
        LangKind::GraphQl,
        DeclarativeGrammar {
            line_comments: sv(&["#"]),
            block_comments: Vec::new(),
            nested_block_comments: false,
            keywords: sv(&[
                "query",
                "mutation",
                "subscription",
                "fragment",
                "on",
                "type",
                "interface",
                "union",
                "enum",
                "input",
                "scalar",
                "schema",
                "extend",
                "implements",
                "directive",
                "repeatable",
            ]),
            types: sv(&["Int", "Float", "String", "Boolean", "ID"]),
            constants: sv(&["true", "false", "null"]),
            builtins: Vec::new(),
            decorators: sv(&["@"]),
            string_delimiters: sv(&["\""]),
            triple_quotes: true,
            ini_sections: false,
            pascal_case_types: true,
            dollar_vars: true,
            colon_atoms: false,
        },
    );

    m.insert(
        LangKind::Protobuf,
        DeclarativeGrammar {
            line_comments: sv(&["//"]),
            block_comments: vec![("/*".into(), "*/".into())],
            nested_block_comments: false,
            keywords: sv(&[
                "syntax",
                "edition",
                "package",
                "import",
                "public",
                "weak",
                "option",
                "message",
                "enum",
                "service",
                "rpc",
                "returns",
                "stream",
                "oneof",
                "map",
                "reserved",
                "extensions",
                "extend",
                "repeated",
                "optional",
                "required",
                "to",
                "max",
                "group",
            ]),
            types: sv(&[
                "double", "float", "int32", "int64", "uint32", "uint64", "sint32", "sint64",
                "fixed32", "fixed64", "sfixed32", "sfixed64", "bool", "string", "bytes",
            ]),
            constants: sv(&["true", "false"]),
            builtins: Vec::new(),
            decorators: Vec::new(),
            string_delimiters: sv(&["\"", "'"]),
            triple_quotes: false,
            ini_sections: false,
            pascal_case_types: true,
            dollar_vars: false,
            colon_atoms: false,
        },
    );

    m.insert(
        LangKind::Ini,
        DeclarativeGrammar {
            line_comments: sv(&[";", "#"]),
            block_comments: Vec::new(),
            nested_block_comments: false,
            keywords: Vec::new(),
            types: Vec::new(),
            constants: sv(&["true", "false", "yes", "no", "on", "off"]),
            builtins: Vec::new(),
            decorators: Vec::new(),
            string_delimiters: sv(&["\"", "'"]),
            triple_quotes: false,
            ini_sections: true,
            pascal_case_types: false,
            dollar_vars: false,
            colon_atoms: false,
        },
    );

    m.insert(
        LangKind::Haskell,
        DeclarativeGrammar {
            line_comments: sv(&["--"]),
            block_comments: vec![("{-".into(), "-}".into())],
            nested_block_comments: true,
            keywords: sv(&[
                "case",
                "class",
                "data",
                "default",
                "deriving",
                "do",
                "else",
                "forall",
                "foreign",
                "if",
                "import",
                "in",
                "infix",
                "infixl",
                "infixr",
                "instance",
                "let",
                "mdo",
                "module",
                "newtype",
                "of",
                "proc",
                "qualified",
                "rec",
                "then",
                "type",
                "where",
                "as",
                "hiding",
            ]),
            types: sv(&[
                "Int",
                "Integer",
                "Float",
                "Double",
                "Bool",
                "Char",
                "String",
                "Maybe",
                "Either",
                "IO",
                "Ordering",
                "Eq",
                "Ord",
                "Show",
                "Read",
                "Functor",
                "Applicative",
                "Monad",
                "Semigroup",
                "Monoid",
                "Foldable",
                "Traversable",
                "Num",
                "Integral",
                "Fractional",
            ]),
            constants: sv(&[
                "True", "False", "Nothing", "Just", "Left", "Right", "LT", "EQ", "GT",
            ]),
            builtins: sv(&[
                "putStrLn",
                "print",
                "map",
                "filter",
                "foldl",
                "foldr",
                "error",
                "undefined",
            ]),
            decorators: Vec::new(),
            string_delimiters: sv(&["\""]),
            triple_quotes: false,
            ini_sections: false,
            pascal_case_types: true,
            dollar_vars: false,
            colon_atoms: false,
        },
    );

    m.insert(
        LangKind::Zig,
        DeclarativeGrammar {
            line_comments: sv(&["//"]),
            block_comments: Vec::new(),
            nested_block_comments: false,
            keywords: sv(&[
                "addrspace",
                "align",
                "allowzero",
                "and",
                "anyframe",
                "anytype",
                "asm",
                "async",
                "await",
                "break",
                "callconv",
                "catch",
                "comptime",
                "const",
                "continue",
                "defer",
                "else",
                "enum",
                "errdefer",
                "error",
                "export",
                "extern",
                "fn",
                "for",
                "if",
                "inline",
                "linksection",
                "noalias",
                "noinline",
                "nosuspend",
                "opaque",
                "or",
                "orelse",
                "packed",
                "pub",
                "resume",
                "return",
                "struct",
                "suspend",
                "switch",
                "test",
                "threadlocal",
                "try",
                "union",
                "unreachable",
                "var",
                "volatile",
                "while",
            ]),
            types: sv(&[
                "bool",
                "void",
                "noreturn",
                "type",
                "anyerror",
                "comptime_int",
                "comptime_float",
                "usize",
                "isize",
                "u8",
                "u16",
                "u32",
                "u64",
                "u128",
                "i8",
                "i16",
                "i32",
                "i64",
                "i128",
                "f16",
                "f32",
                "f64",
                "f80",
                "f128",
                "c_int",
                "c_uint",
                "c_char",
            ]),
            constants: sv(&["true", "false", "null", "undefined"]),
            builtins: Vec::new(),
            decorators: sv(&["@"]),
            string_delimiters: sv(&["\"", "'"]),
            triple_quotes: false,
            ini_sections: false,
            pascal_case_types: true,
            dollar_vars: false,
            colon_atoms: false,
        },
    );

    m.insert(
        LangKind::R,
        DeclarativeGrammar {
            line_comments: sv(&["#"]),
            block_comments: Vec::new(),
            nested_block_comments: false,
            keywords: sv(&[
                "if", "else", "repeat", "while", "function", "for", "in", "next", "break",
                "return", "library", "require", "source",
            ]),
            types: sv(&[
                "numeric",
                "integer",
                "character",
                "logical",
                "complex",
                "raw",
                "list",
                "data.frame",
                "matrix",
                "factor",
                "vector",
                "tibble",
            ]),
            constants: sv(&[
                "TRUE",
                "FALSE",
                "NULL",
                "Inf",
                "NaN",
                "NA",
                "NA_integer_",
                "NA_real_",
                "NA_complex_",
                "NA_character_",
                "T",
                "F",
                "pi",
            ]),
            builtins: sv(&[
                "c", "print", "cat", "paste", "paste0", "sprintf", "length", "nrow", "ncol", "dim",
                "names", "summary", "str", "mean", "sum", "min", "max", "sd", "var", "lapply",
                "sapply", "apply", "seq", "rep", "which", "stop", "warning", "message",
            ]),
            decorators: Vec::new(),
            string_delimiters: sv(&["\"", "'", "`"]),
            triple_quotes: false,
            ini_sections: false,
            pascal_case_types: false,
            dollar_vars: false,
            colon_atoms: false,
        },
    );

    m
}

// ---------------------------------------------------------------------------
// Declarative tokenizer / highlighter
// ---------------------------------------------------------------------------

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn push_protected(protected: &mut Vec<(usize, usize)>, start: usize, end: usize) {
    if start >= end {
        return;
    }
    match protected.last_mut() {
        Some(last) if last.1 >= start => last.1 = last.1.max(end),
        _ => protected.push((start, end)),
    }
}

/// Highlight `text` with a [`DeclarativeGrammar`] against `palette`, writing
/// spans into `per_line` and string/comment byte ranges into `protected`.
pub(crate) fn highlight_declarative(
    grammar: &DeclarativeGrammar,
    text: &[u8],
    line_starts: &[usize],
    palette: &SyntaxPalette,
    cancel: Option<&std::sync::atomic::AtomicUsize>,
) -> Option<super::HighlightWithProtected> {
    let mut per_line: Vec<Vec<HiSpan>> = vec![Vec::new(); line_starts.len()];
    let mut protected: Vec<(usize, usize)> = Vec::new();
    let light = palette_is_light(palette);

    let st_comment = palette_style_for_name(palette, "comment");
    let st_string = palette_style_for_name(palette, "string");
    let st_keyword = palette_style_for_name(palette, "keyword");
    let st_type = palette_style_for_name(palette, "type");
    let st_constant = palette_style_for_name(palette, "constant");
    let st_function = palette_style_for_name(palette, "function");
    let st_tag = palette_style_for_name(palette, "tag");
    let st_fg = palette_style_for_name(palette, "");

    let mut cursor_line = 0;
    let emit_comment = |start: usize,
                        cursor_line: &mut usize,
                        end: usize,
                        per_line: &mut [Vec<HiSpan>],
                        protected: &mut Vec<(usize, usize)>| {
        push_protected(protected, start, end);
        for (s, e, st) in comment_keyword_spans(text, start, end, st_comment, light) {
            project_range(s, e, st, line_starts, cursor_line, per_line);
        }
    };

    let n = text.len();
    let mut i = 0;
    let mut at_line_start = true;
    while i < n {
        if cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed) != 0) {
            return None;
        }
        let b = text[i];
        if b == b'\n' {
            i += 1;
            at_line_start = true;
            continue;
        }
        if b == b' ' || b == b'\t' || b == b'\r' {
            i += 1;
            continue;
        }

        // 1. INI `[section]` headers and `key = value` keys at line start.
        if grammar.ini_sections && at_line_start {
            if b == b'['
                && let Some(rel_end) = text[i..].iter().position(|&c| c == b']' || c == b'\n')
                && text[i + rel_end] == b']'
            {
                let end = i + rel_end + 1;
                project_range(
                    i,
                    end,
                    st_type,
                    line_starts,
                    &mut cursor_line,
                    &mut per_line,
                );
                i = end;
                at_line_start = false;
                continue;
            }
            let line_end_rel = text[i..].iter().position(|&c| c == b'\n').unwrap_or(n - i);
            if !grammar
                .line_comments
                .iter()
                .any(|c| !c.is_empty() && text[i..].starts_with(c.as_bytes()))
                && let Some(eq_rel) = text[i..i + line_end_rel]
                    .iter()
                    .position(|&c| c == b'=' || c == b':')
            {
                let key_end = i + eq_rel;
                let trimmed_end = text[i..key_end]
                    .iter()
                    .rposition(|&c| !c.is_ascii_whitespace())
                    .map_or(i, |p| i + p + 1);
                if trimmed_end > i {
                    project_range(
                        i,
                        trimmed_end,
                        st_function,
                        line_starts,
                        &mut cursor_line,
                        &mut per_line,
                    );
                    i = key_end;
                    at_line_start = false;
                    continue;
                }
            }
        }
        at_line_start = false;

        // 2. PHP open/close tags (`<?php`, `<?=`, `?>`).
        if grammar.dollar_vars {
            if text[i..].starts_with(b"<?php") {
                project_range(
                    i,
                    i + 5,
                    st_tag,
                    line_starts,
                    &mut cursor_line,
                    &mut per_line,
                );
                i += 5;
                continue;
            }
            if text[i..].starts_with(b"<?=") {
                project_range(
                    i,
                    i + 3,
                    st_tag,
                    line_starts,
                    &mut cursor_line,
                    &mut per_line,
                );
                i += 3;
                continue;
            }
            if text[i..].starts_with(b"?>") {
                project_range(
                    i,
                    i + 2,
                    st_tag,
                    line_starts,
                    &mut cursor_line,
                    &mut per_line,
                );
                i += 2;
                continue;
            }
        }

        // 3. Block comments (optional nesting).
        if let Some((open, close)) = grammar
            .block_comments
            .iter()
            .find(|(o, _)| !o.is_empty() && text[i..].starts_with(o.as_bytes()))
        {
            let start = i;
            i += open.len();
            let mut depth = 1usize;
            while i < n && depth > 0 {
                if grammar.nested_block_comments && text[i..].starts_with(open.as_bytes()) {
                    depth += 1;
                    i += open.len();
                } else if text[i..].starts_with(close.as_bytes()) {
                    depth -= 1;
                    i += close.len();
                } else {
                    i += 1;
                }
            }
            emit_comment(start, &mut cursor_line, i, &mut per_line, &mut protected);
            continue;
        }

        // 4. Line comments.
        if grammar
            .line_comments
            .iter()
            .any(|c| !c.is_empty() && text[i..].starts_with(c.as_bytes()))
        {
            let start = i;
            while i < n && text[i] != b'\n' {
                i += 1;
            }
            emit_comment(start, &mut cursor_line, i, &mut per_line, &mut protected);
            continue;
        }

        // 5. Triple-quoted strings (`"""..."""`, `'''...'''`).
        if grammar.triple_quotes
            && (text[i..].starts_with(b"\"\"\"") || text[i..].starts_with(b"'''"))
        {
            let delim = &text[i..i + 3];
            let quote_str = if delim[0] == b'"' { "\"" } else { "'" };
            if grammar.string_delimiters.iter().any(|d| d == quote_str) {
                let start = i;
                i += 3;
                while i < n {
                    if text[i] == b'\\' && i + 1 < n {
                        i += 2;
                        continue;
                    }
                    if text[i..].starts_with(delim) {
                        i += 3;
                        break;
                    }
                    i += 1;
                }
                push_protected(&mut protected, start, i);
                project_range(
                    start,
                    i,
                    st_string,
                    line_starts,
                    &mut cursor_line,
                    &mut per_line,
                );
                continue;
            }
        }

        // 6. Single-delimiter strings (`"`, `'`, `` ` ``).
        if let Some(delim) = grammar
            .string_delimiters
            .iter()
            .find(|d| d.len() == 1 && text[i] == d.as_bytes()[0])
        {
            let q = delim.as_bytes()[0];
            let start = i;
            i += 1;
            let multiline = q == b'`';
            while i < n {
                if text[i] == b'\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                if text[i] == q {
                    i += 1;
                    break;
                }
                if !multiline && text[i] == b'\n' {
                    break;
                }
                i += 1;
            }
            push_protected(&mut protected, start, i);
            project_range(
                start,
                i,
                st_string,
                line_starts,
                &mut cursor_line,
                &mut per_line,
            );
            continue;
        }

        // 7. Decorators / attributes (`@Annotation`, `@import`, `#[Attribute]`).
        if let Some(prefix) = grammar
            .decorators
            .iter()
            .find(|d| !d.is_empty() && text[i..].starts_with(d.as_bytes()))
        {
            let start = i;
            let after = i + prefix.len();
            if after < n && is_ident_start(text[after]) {
                let mut end = after + 1;
                while end < n && (is_ident_continue(text[end]) || text[end] == b'.') {
                    end += 1;
                }
                if prefix == "#[" && end < n && text[end] == b']' {
                    end += 1;
                }
                project_range(
                    start,
                    end,
                    st_tag,
                    line_starts,
                    &mut cursor_line,
                    &mut per_line,
                );
                i = end;
                continue;
            }
        }

        // 8. `$variable` (PHP / GraphQL variables).
        if grammar.dollar_vars && b == b'$' && i + 1 < n && is_ident_start(text[i + 1]) {
            let start = i;
            i += 2;
            while i < n && is_ident_continue(text[i]) {
                i += 1;
            }
            let word = std::str::from_utf8(&text[start..i]).unwrap_or("");
            let st = if grammar.builtins.iter().any(|b| b == word) {
                st_tag
            } else {
                st_constant
            };
            project_range(start, i, st, line_starts, &mut cursor_line, &mut per_line);
            continue;
        }

        // 9. Elixir `:atom`.
        if grammar.colon_atoms
            && b == b':'
            && (i == 0 || text[i - 1] != b':')
            && i + 1 < n
            && is_ident_start(text[i + 1])
        {
            let start = i;
            i += 2;
            while i < n && (is_ident_continue(text[i]) || text[i] == b'?' || text[i] == b'!') {
                i += 1;
            }
            project_range(
                start,
                i,
                st_constant,
                line_starts,
                &mut cursor_line,
                &mut per_line,
            );
            continue;
        }

        // 10. Numbers (`0x1F`, `0b1010`, `0o755`, `3.14e-2`, `1_000`).
        if b.is_ascii_digit() {
            let start = i;
            if b == b'0'
                && i + 1 < n
                && matches!(text[i + 1], b'x' | b'X' | b'b' | b'B' | b'o' | b'O')
            {
                i += 2;
                while i < n && (text[i].is_ascii_hexdigit() || text[i] == b'_') {
                    i += 1;
                }
            } else {
                while i < n && (text[i].is_ascii_digit() || text[i] == b'_') {
                    i += 1;
                }
                if i + 1 < n && text[i] == b'.' && text[i + 1].is_ascii_digit() {
                    i += 1;
                    while i < n && (text[i].is_ascii_digit() || text[i] == b'_') {
                        i += 1;
                    }
                }
                if i < n && matches!(text[i], b'e' | b'E') {
                    let save = i;
                    i += 1;
                    if i < n && matches!(text[i], b'+' | b'-') {
                        i += 1;
                    }
                    if i < n && text[i].is_ascii_digit() {
                        while i < n && (text[i].is_ascii_digit() || text[i] == b'_') {
                            i += 1;
                        }
                    } else {
                        i = save;
                    }
                }
                while i < n && text[i].is_ascii_alphabetic() {
                    i += 1;
                }
            }
            project_range(
                start,
                i,
                st_constant,
                line_starts,
                &mut cursor_line,
                &mut per_line,
            );
            continue;
        }

        // 11. Identifiers: keywords, types, constants, builtins, function calls.
        if is_ident_start(b) {
            let start = i;
            i += 1;
            while i < n && is_ident_continue(text[i]) {
                i += 1;
            }
            let word = std::str::from_utf8(&text[start..i]).unwrap_or("");
            let style = if grammar.keywords.iter().any(|k| k == word) {
                st_keyword
            } else if grammar.constants.iter().any(|c| c == word) {
                st_constant
            } else if grammar.types.iter().any(|t| t == word) {
                st_type
            } else if grammar.builtins.iter().any(|b| b == word) {
                st_tag
            } else if is_followed_by_lparen(text, i) {
                st_function
            } else if grammar.pascal_case_types
                && word.as_bytes().first().is_some_and(u8::is_ascii_uppercase)
                && word.bytes().any(|c| c.is_ascii_lowercase())
            {
                st_type
            } else {
                st_fg
            };
            project_range(
                start,
                i,
                style,
                line_starts,
                &mut cursor_line,
                &mut per_line,
            );
            continue;
        }

        // 12. Any other byte / UTF-8 character.
        let ch_end = next_utf8_boundary(text, i);
        project_range(
            i,
            ch_end,
            st_fg,
            line_starts,
            &mut cursor_line,
            &mut per_line,
        );
        i = ch_end;
    }

    Some((per_line, protected))
}

fn is_followed_by_lparen(text: &[u8], mut i: usize) -> bool {
    while i < text.len() && (text[i] == b' ' || text[i] == b'\t') {
        i += 1;
    }
    text.get(i) == Some(&b'(')
}

fn next_utf8_boundary(text: &[u8], i: usize) -> usize {
    let mut e = i + 1;
    while e < text.len() && (text[e] & 0b1100_0000) == 0b1000_0000 {
        e += 1;
    }
    e
}

// ---------------------------------------------------------------------------
// Extension grammar registry
// ---------------------------------------------------------------------------

struct CustomGrammarEntry {
    id: &'static str,
    label: &'static str,
    line_comment: Option<&'static str>,
    block_comment: Option<(&'static str, &'static str)>,
    query: Option<QuerySpec>,
    declarative: Option<Arc<DeclarativeGrammar>>,
}

struct QuerySpec {
    parser: LangKind,
    text: String,
    config: OnceLock<Option<Arc<HighlightConfiguration>>>,
}

impl QuerySpec {
    /// Read a regular file within this extension only, even via symlinks.
    fn read(dir: &Path, decl: &GrammarDecl) -> Option<Self> {
        let id = super::normalised_language_id(decl.parser.as_deref()?);
        let parser = super::bundled_language_id(&id)?;
        let dir = dir.canonicalize().ok()?;
        let path = dir.join(decl.highlights.as_deref()?).canonicalize().ok()?;
        if !path.starts_with(&dir) || !path.is_file() {
            return None;
        }
        let text = std::fs::read_to_string(path).ok()?;
        Some(Self {
            parser,
            text,
            config: OnceLock::new(),
        })
    }

    fn config(&self) -> Option<Arc<HighlightConfiguration>> {
        self.config
            .get_or_init(|| {
                let mut cfg = HighlightConfiguration::new(
                    super::language_for(self.parser)?,
                    super::language_label(Some(self.parser)),
                    &super::standard_captures(&self.text),
                    "",
                    "",
                )
                .ok()?;
                cfg.configure(super::HIGHLIGHT_NAMES);
                Some(Arc::new(cfg))
            })
            .clone()
    }
}

#[derive(Default)]
struct CustomGrammarTable {
    by_id: HashMap<&'static str, CustomGrammarEntry>,
    by_ext: HashMap<String, &'static str>,
    by_name: Vec<(Vec<String>, &'static str)>,
}

static CUSTOM_TABLE: RwLock<Option<Arc<CustomGrammarTable>>> = RwLock::new(None);

#[cfg(test)]
thread_local! {
    static TEST_CUSTOM_TABLE: std::cell::RefCell<Option<Arc<CustomGrammarTable>>> =
        const { std::cell::RefCell::new(None) };
}

fn custom_table() -> Arc<CustomGrammarTable> {
    #[cfg(test)]
    if let Some(t) = TEST_CUSTOM_TABLE.with(|cell| cell.borrow().clone()) {
        return t;
    }
    if let Some(t) = CUSTOM_TABLE
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
    {
        return t.clone();
    }
    // Until startup supplies the enabled set, never load disabled extensions.
    let built = Arc::new(CustomGrammarTable::default());
    let mut guard = CUSTOM_TABLE.write().unwrap_or_else(PoisonError::into_inner);
    guard.get_or_insert(built).clone()
}

/// Rebuild the custom-grammar table from extension `(dir, toml_source)` pairs
/// (#1632). Under test the table is thread-local so parallel tests stay hermetic.
pub fn reload_enabled_grammars(
    sources: &[(PathBuf, String)],
    disabled: &std::collections::BTreeSet<String>,
) {
    let table = Arc::new(build_custom_table(sources, disabled));
    #[cfg(test)]
    TEST_CUSTOM_TABLE.with(|cell| *cell.borrow_mut() = Some(table));
    #[cfg(not(test))]
    {
        *CUSTOM_TABLE.write().unwrap_or_else(PoisonError::into_inner) = Some(table);
    }
}

#[cfg(test)]
pub fn reload_user_grammars(sources: &[(PathBuf, String)]) {
    reload_enabled_grammars(sources, &Default::default());
}

fn build_custom_table(
    sources: &[(PathBuf, String)],
    disabled: &std::collections::BTreeSet<String>,
) -> CustomGrammarTable {
    let mut table = CustomGrammarTable::default();
    for (ext_dir, src) in sources {
        let Ok(m) = manifest::parse_shared(src) else {
            continue;
        };
        if disabled.contains(&m.id) {
            continue;
        }
        for g in &m.grammars {
            let id = manifest::intern(&g.id.trim().to_ascii_lowercase());
            let label_src = if g.name.trim().is_empty() {
                g.id.as_str()
            } else {
                g.name.trim()
            };
            let label = manifest::intern(label_src);
            let line_comment = g
                .line_comments
                .first()
                .filter(|s| !s.is_empty())
                .map(|s| manifest::intern(s));
            let block_comment = g
                .block_comments
                .first()
                .filter(|[a, b]| !a.is_empty() && !b.is_empty())
                .map(|[a, b]| (manifest::intern(a), manifest::intern(b)));
            let query = QuerySpec::read(ext_dir, g);
            let rules = DeclarativeGrammar::from_decl(g);
            let declarative =
                (rules.has_rules() || !g.string_delimiters.is_empty()).then(|| Arc::new(rules));
            if query.is_none() && declarative.is_none() {
                continue;
            }
            for ext in &g.extensions {
                table.by_ext.insert(ext.to_ascii_lowercase(), id);
            }
            for pattern in &g.filenames {
                let parts = pattern.split('/').map(str::to_string).collect();
                table.by_name.push((parts, id));
            }
            table.by_id.insert(
                id,
                CustomGrammarEntry {
                    id,
                    label,
                    line_comment,
                    block_comment,
                    query,
                    declarative,
                },
            );
        }
    }
    table
}

/// Resolve a file extension to a custom extension grammar, if any.
pub(crate) fn custom_for_extension(ext: &str) -> Option<LangKind> {
    let t = custom_table();
    if t.by_ext.is_empty() {
        return None;
    }
    let lower = ext.to_ascii_lowercase();
    t.by_ext.get(&lower).copied().map(LangKind::Custom)
}

/// Resolve a file path by filename pattern to a custom extension grammar, if any.
pub(crate) fn custom_for_filename(path: &Path) -> Option<LangKind> {
    let t = custom_table();
    if t.by_name.is_empty() {
        return None;
    }
    let names = || path.components().filter_map(|c| c.as_os_str().to_str());
    let count = names().count();
    t.by_name
        .iter()
        .find(|(parts, _)| {
            parts.len() <= count
                && parts
                    .iter()
                    .rev()
                    .zip(names().rev())
                    .all(|(pat, name)| crate::lsp::languages::wildcard_match(pat, name))
        })
        .map(|(_, id)| LangKind::Custom(*id))
}

/// Resolve a language id (e.g. `"gleam"`) to a custom extension grammar.
pub(crate) fn custom_for_language_id(id: &str) -> Option<LangKind> {
    let t = custom_table();
    if t.by_id.is_empty() {
        return None;
    }
    let lower = id.trim().to_ascii_lowercase();
    t.by_id.get(lower.as_str()).map(|e| LangKind::Custom(e.id))
}

/// Display label for `LangKind::Custom(id)`.
pub(crate) fn custom_label(id: &'static str) -> &'static str {
    custom_table().by_id.get(id).map_or(id, |entry| entry.label)
}

/// Line-comment token declared by a custom extension grammar, if any.
pub(crate) fn custom_line_comment(id: &'static str) -> Option<&'static str> {
    custom_table().by_id.get(id)?.line_comment
}

/// Block-comment delimiters declared by a custom extension grammar, if any.
pub(crate) fn custom_block_comment(id: &'static str) -> Option<(&'static str, &'static str)> {
    custom_table().by_id.get(id)?.block_comment
}

pub(crate) fn custom_parser(id: &str) -> Option<LangKind> {
    Some(custom_table().by_id.get(id)?.query.as_ref()?.parser)
}

pub(crate) fn custom_config(id: &str) -> Option<Arc<HighlightConfiguration>> {
    custom_table().by_id.get(id)?.query.as_ref()?.config()
}

pub(crate) fn custom_declarative_for_id(id: &str) -> Option<Arc<DeclarativeGrammar>> {
    custom_table().by_id.get(id)?.declarative.clone()
}

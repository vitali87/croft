use ratatui::style::{Color, Modifier, Style};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock, RwLock};
use tree_sitter_highlight::{HighlightConfiguration, HighlightEvent, Highlighter};

use crate::ext_proto::Highlight;
use crate::theme::SyntaxPalette;
use crate::ts_pack::*;

mod grammars;
#[cfg(test)]
use grammars::reload_user_grammars;
pub use grammars::{
    CodeReader, color_with_programs, languages_of_programs, load_enabled_grammars_once,
    program_for, reload_enabled_grammars,
};
pub use grammars::{custom_block_comment, custom_line_comment};

/// Order matters: the index assigned by `HighlightConfiguration::configure`
/// is the same as the index into this slice and into `HIGHLIGHT_STYLES`.
pub const HIGHLIGHT_NAMES: &[&str] = &[
    "attribute",
    "boolean",
    "comment",
    "constant",
    "constant.builtin",
    "constructor",
    "function",
    "function.builtin",
    "function.macro",
    "function.method",
    "keyword",
    "label",
    "module",
    "number",
    "operator",
    "property",
    "punctuation",
    "punctuation.bracket",
    "punctuation.delimiter",
    "punctuation.special",
    "string",
    "string.escape",
    "string.special",
    "tag",
    "type",
    "type.builtin",
    "variable",
    "variable.builtin",
    "variable.parameter",
    // Markdown: tree-sitter-md's own captures (nvim-treesitter's `text.*`
    // names) plus the `text.list` / `text.quote` / `text.strike` the
    // Markdown overlays add. No other bundled grammar captures `text.*`.
    "text.emphasis",
    "text.list",
    "text.literal",
    "text.quote",
    "text.reference",
    "text.strike",
    "text.strong",
    "text.title",
    "text.uri",
];

const fn rgb(r: u8, g: u8, b: u8) -> Color {
    Color::Rgb(r, g, b)
}

/// What an HTML file embeds (#1649): `<style>` is CSS, and `<script>` is
/// JavaScript when its `type` is absent, empty, or a JavaScript MIME type
/// (parameters allowed), as a browser runs it. Not the bundled
/// query, which calls every script JavaScript and would colour a JSON-LD
/// block or a `<script type="text/template">` as code it is not: JSON
/// types get JSON, and any other non-JavaScript type stays raw text.
const HTML_INJECTIONS_QUERY: &str = r#"
((style_element
  (raw_text) @injection.content)
 (#set! injection.language "css"))

((script_element
  (start_tag) @_start
  (raw_text) @injection.content)
 (#not-match? @_start "(?i)\\stype\\s*=")
 (#set! injection.language "javascript"))

((script_element
  (start_tag) @_start
  (raw_text) @injection.content)
 (#match? @_start "(?i)\\stype\\s*=\\s*(\"\\s*((module|(text|application)/(x-)?(java|ecma)script|text/javascript1\\.[0-5]|text/(jscript|livescript))\\s*(;[^\"]*)?)?\"|'\\s*((module|(text|application)/(x-)?(java|ecma)script|text/javascript1\\.[0-5]|text/(jscript|livescript))\\s*(;[^']*)?)?'|(module|(text|application)/(x-)?(java|ecma)script|text/javascript1\\.[0-5]|text/(jscript|livescript))(;[^\\s>]*)?[\\s/>])")
 (#set! injection.language "javascript"))

((script_element
  (start_tag) @_start
  (raw_text) @injection.content)
 (#match? @_start "(?i)\\stype\\s*=\\s*[\"']?(importmap|speculationrules|application/(ld\\+)?json)[\"'\\s>]")
 (#set! injection.language "json"))
"#;

/// What a Vue or Svelte component embeds (#1632): `<script>` is
/// TypeScript when its `lang` says `ts` (TSX for `tsx`), else
/// JavaScript; `<style>` is CSS, whatever preprocessor its `lang` names
/// (SCSS and Less read close enough as CSS). Parsed with the HTML grammar,
/// which sees each block as an element with raw text inside.
const SFC_INJECTIONS_QUERY: &str = r#"
((style_element
  (raw_text) @injection.content)
 (#set! injection.language "css"))

((script_element
  (start_tag) @_start
  (raw_text) @injection.content)
 (#match? @_start "(?i)\\slang\\s*=\\s*[\"']?ts[\"'\\s>]")
 (#set! injection.language "typescript"))

((script_element
  (start_tag) @_start
  (raw_text) @injection.content)
 (#match? @_start "(?i)\\slang\\s*=\\s*[\"']?tsx[\"'\\s>]")
 (#set! injection.language "tsx"))

((script_element
  (start_tag) @_start
  (raw_text) @injection.content)
 (#not-match? @_start "(?i)\\slang\\s*=\\s*[\"']?tsx?[\"'\\s>]")
 (#set! injection.language "javascript"))
"#;

/// JSX-specific captures appended onto the shared TypeScript/TSX
/// highlights query. The bundled query has none of these, so JSX
/// tags and attribute names land in default foreground without it.
const TSX_JSX_OVERLAY_QUERY: &str = r#"
(jsx_opening_element name: (_) @tag)
(jsx_closing_element name: (_) @tag)
(jsx_self_closing_element name: (_) @tag)
(jsx_attribute (property_identifier) @attribute)
"#;

/// Parameter captures appended onto the bundled Python highlights
/// query. tree-sitter-python emits no @variable.parameter, so every
/// function and lambda parameter falls through to the broad
/// (identifier) @variable rule and renders in default foreground.
/// Appended LAST so these win over that rule under
/// tree-sitter-highlight's last-match-wins rule. Covers plain,
/// typed, defaulted, and *args / **kwargs forms.
const PYTHON_PARAM_OVERLAY_QUERY: &str = r#"
(parameters (identifier) @variable.parameter)
(lambda_parameters (identifier) @variable.parameter)
(typed_parameter (identifier) @variable.parameter)
(default_parameter name: (identifier) @variable.parameter)
(typed_default_parameter name: (identifier) @variable.parameter)
(parameters (list_splat_pattern (identifier) @variable.parameter))
(parameters (dictionary_splat_pattern (identifier) @variable.parameter))
(lambda_parameters (list_splat_pattern (identifier) @variable.parameter))
(lambda_parameters (dictionary_splat_pattern (identifier) @variable.parameter))
(typed_parameter (list_splat_pattern (identifier) @variable.parameter))
(typed_parameter (dictionary_splat_pattern (identifier) @variable.parameter))
"#;

/// Namespace + class heuristics appended LAST onto the bundled Python
/// highlights query, so they win under tree-sitter-highlight's
/// last-match-wins rule. This is how Helix/Zed/Neovim colour Python without
/// the language server: the two biggest cold-open mismatches against ty are
/// imported class references and module names, and both are recoverable from
/// syntax alone.
///
/// 1. Module names in `import` / `from ... import` statements are coloured
///    `@module` (yellow), matching ty's `namespace`. The bundled query leaves
///    them as plain `@variable` (grey), which is the most visible part of the
///    grey-to-yellow snap on an import-heavy file.
/// 2. CamelCase identifiers (a capital followed somewhere by a lowercase) are
///    coloured `@type` (yellow), matching ty's `class`. The bundled query
///    already singles capitalised names out, but as `@constructor` (blue),
///    which disagrees with ty's yellow. Restricting to names that contain a
///    lowercase letter deliberately excludes ALL_CAPS names, which the bundled
///    `@constant` rule keeps orange (ty calls those plain variables, but
///    highlighting module-level constants is a deliberate choice and they are
///    few). PEP 8 makes CamelCase an almost perfect proxy for "class".
const PYTHON_NAMESPACE_TYPE_OVERLAY_QUERY: &str = r#"
(import_statement name: (dotted_name (identifier) @module))
(import_statement name: (aliased_import (dotted_name (identifier) @module)))
(import_from_statement module_name: (dotted_name (identifier) @module))
(import_from_statement module_name: (relative_import (dotted_name (identifier) @module)))

((identifier) @type
 (#match? @type "^[A-Z].*[a-z]"))
"#;

/// Local-scope query for Python, passed as the locals slot of
/// `HighlightConfiguration::new`. tree-sitter-python ships none, so without
/// this a parameter is coloured only at its `def` site (by
/// `PYTHON_PARAM_OVERLAY_QUERY`); its references in the body fall through to
/// `(identifier) @variable` (grey) and stay grey until ty's semantic-token
/// overlay lands, which on a cold, heavy-import file is 1-2s after open. The
/// locals query lets tree-sitter link each body reference to its in-scope
/// definition and inherit the definition's colour instantly, the same way
/// Helix and Zed colour locals without waiting on the language server.
///
/// The Rust `tree-sitter-highlight` crate matches the BARE capture names
/// `local.scope` / `local.definition` / `local.reference` exactly (it does not
/// understand nvim-treesitter's dotted `@local.definition.parameter`
/// subtypes), so every capture below uses the bare form. Definition patterns
/// are listed before the broad `(identifier) @local.reference` so a node that
/// is both a definition and an identifier is recorded as a definition first
/// and not re-resolved as a reference.
const PYTHON_LOCALS_QUERY: &str = r#"
[
  (module)
  (function_definition)
  (lambda)
  (class_definition)
  (list_comprehension)
  (set_comprehension)
  (dictionary_comprehension)
  (generator_expression)
] @local.scope

(parameters (identifier) @local.definition)
(lambda_parameters (identifier) @local.definition)
(typed_parameter (identifier) @local.definition)
(default_parameter name: (identifier) @local.definition)
(typed_default_parameter name: (identifier) @local.definition)
(parameters (list_splat_pattern (identifier) @local.definition))
(parameters (dictionary_splat_pattern (identifier) @local.definition))
(lambda_parameters (list_splat_pattern (identifier) @local.definition))
(lambda_parameters (dictionary_splat_pattern (identifier) @local.definition))

(assignment left: (identifier) @local.definition)
(assignment left: (pattern_list (identifier) @local.definition))
(assignment left: (tuple_pattern (identifier) @local.definition))
(for_statement left: (identifier) @local.definition)
(for_statement left: (pattern_list (identifier) @local.definition))
(for_statement left: (tuple_pattern (identifier) @local.definition))
(for_in_clause left: (identifier) @local.definition)
(for_in_clause left: (pattern_list (identifier) @local.definition))
(for_in_clause left: (tuple_pattern (identifier) @local.definition))
(named_expression (identifier) @local.definition)
(as_pattern alias: (as_pattern_target) @local.definition)

; Imported module names bind a name in scope, so body references to them
; (`pydantic` in `pydantic.BaseModel`) resolve here and inherit the def's
; `@module` colour instantly, the same way parameters do. The `.` anchor binds
; only the first segment of a dotted import (`import a.b.c` binds `a`); an
; aliased import binds its alias.
(import_statement name: (dotted_name . (identifier) @local.definition))
(import_statement name: (aliased_import alias: (identifier) @local.definition))

(identifier) @local.reference
"#;

/// Locals overlay appended to the bundled `tree-sitter-typescript`
/// locals query (used for both TypeScript and TSX). The bundled query
/// captures `required_parameter` / `optional_parameter` as
/// `@local.definition` but ships NO `@local.scope` and NO
/// `@local.reference`, so without this overlay a parameter is coloured
/// only at its declaration and its body references stay default-coloured
/// until the language server's semantic-token overlay arrives. Adds the
/// missing scopes, single-identifier arrow parameters, `const`/`let`/`var`
/// declarators, and the broad reference capture so tree-sitter links body
/// references to their in-scope definition and colours them instantly.
/// Bundled definition patterns precede this overlay's `@local.reference`,
/// so a definition node is recorded as a definition, not re-resolved as a
/// reference. Bare capture names only (the Rust highlighter matches them
/// exactly).
const TS_LOCALS_OVERLAY_QUERY: &str = r#"
[
  (statement_block)
  (function_declaration)
  (function_expression)
  (arrow_function)
  (method_definition)
] @local.scope

(arrow_function parameter: (identifier) @local.definition)
(variable_declarator name: (identifier) @local.definition)

(identifier) @local.reference
"#;

/// Locals overlay PREPENDED to the bundled `tree-sitter-javascript`
/// locals query. That bundled query already has scopes, `variable_declarator`
/// definitions, and a broad `(identifier) @local.reference`, but it captures
/// only `(pattern/identifier)` as a definition, which a plain
/// `(formal_parameters (identifier))` parameter is NOT, so function
/// parameters were never recorded and their body references stayed
/// default-coloured until the language server replied. Prepending these
/// parameter-definition patterns (so they precede the bundled reference
/// capture) records parameters as definitions, letting body references
/// inherit the parameter colour instantly. Bare capture names only.
const JS_PARAM_LOCALS_OVERLAY_QUERY: &str = r#"
(formal_parameters (identifier) @local.definition)
(arrow_function parameter: (identifier) @local.definition)
(rest_pattern (identifier) @local.definition)
"#;

/// Highlights overlay appended to the bundled `tree-sitter-javascript`
/// highlights query. That query captures no `@variable.parameter` at all
/// (function parameters fall through to the broad `(identifier) @variable`
/// and render in default foreground), so unlike Python and TypeScript a JS
/// parameter was not even coloured at its declaration. Appended LAST so it
/// wins over the broad `@variable` rule under tree-sitter-highlight's
/// last-match-wins rule, matching the Python parameter overlay and giving
/// the locals query a parameter colour to propagate to body references.
const JS_PARAM_HIGHLIGHTS_OVERLAY_QUERY: &str = r#"
(formal_parameters (identifier) @variable.parameter)
(arrow_function parameter: (identifier) @variable.parameter)
(rest_pattern (identifier) @variable.parameter)
"#;

/// Broad identifier capture PREPENDED onto the bundled Rust highlights query.
/// tree-sitter-rust's highlights query has no catch-all `(identifier)` rule
/// (only specific ones: `@function` calls, `@constant`/`@constructor` by
/// regex, `@variable.parameter` at declarations, ...), so a parameter's body
/// reference matches no highlight capture at all. That breaks the locals
/// machinery: `tree-sitter-highlight` resolves the reference to its
/// definition's colour but only EMITS that colour when the reference node ALSO
/// carries a highlights capture (otherwise it skips emission entirely). This
/// catch-all gives every identifier a carrier capture. Prepended FIRST so the
/// bundled specific rules follow and win under last-match-wins; only
/// otherwise-unmatched identifiers take `@variable`, whose grey equals the
/// previous default foreground, so non-parameter identifiers look unchanged.
/// Mirrors `JS_PARAM_HIGHLIGHTS_OVERLAY_QUERY`.
const RUST_IDENTIFIER_OVERLAY_QUERY: &str = r#"(identifier) @variable"#;

/// Appended AFTER the bundled Rust highlights so it wins under last-match-wins.
/// Colours the two most pervasive tokens that otherwise recolour when
/// rust-analyzer's semantic overlay lands 1-3s after open (RA cold crate-graph
/// analysis, unfixable at the LSP layer):
///   - module/namespace path segments (`std::collections::`) which RA paints
///     `namespace` (yellow) but tree-sitter leaves grey @variable. Restricted
///     to lowercase leading segments via `#match?` so capitalized type paths
///     keep the bundled `@type` rule. Mirrors the bundled capitalized-`@type`
///     scoped rules but for lowercase -> `@module`.
///   - enum-variant DECLARATIONS (`enum E { A, B }`) which RA paints
///     `enumMember` (orange) but tree-sitter colours @constructor (blue-grey).
///     Variant USES (`E::A`) are deliberately NOT matched: syntactically they
///     are indistinguishable from a type path or associated const, so
///     colouring them would mis-paint real types. That residual recolour is
///     inherent to the combined model (VS Code has it too) and only the LSP
///     can resolve it.
const RUST_MODULE_OVERLAY_QUERY: &str = r#"
((scoped_identifier path: (identifier) @module)
 (#match? @module "^[a-z]"))
((scoped_identifier path: (scoped_identifier name: (identifier) @module))
 (#match? @module "^[a-z]"))
((scoped_type_identifier path: (identifier) @module)
 (#match? @module "^[a-z]"))
((scoped_type_identifier path: (scoped_identifier name: (identifier) @module))
 (#match? @module "^[a-z]"))
(enum_variant name: (identifier) @constant)
"#;

/// Appended AFTER `RUST_MODULE_OVERLAY_QUERY` so it wins under last-match-wins.
/// Colours `use` declarations the way rust-analyzer resolves them, killing the
/// most visible cold-open snap: the whole import block at the top of a file,
/// which the bundled query paints blue/grey and RA repaints yellow ~1-3s later
/// once crate-graph analysis lands.
///
/// This is the Rust counterpart of Python's `PYTHON_NAMESPACE_TYPE_OVERLAY_QUERY`,
/// but restricted to `use` position rather than a blanket CamelCase rule. In
/// Rust a blanket `(identifier) @type (#match? "^[A-Z]...")` would collide with
/// enum variants: `Some` / `None` / `Ok` / `Err` and custom variants are
/// CamelCase bare identifiers too, yet RA paints them `enumMember` (orange), not
/// type-yellow, and syntax cannot tell a variant from a type in expression
/// position. Inside a `use` path there is no such ambiguity: `Some`/`None`/etc.
/// are prelude items never written in `use`, so every capitalized import name is
/// a type/trait/struct (yellow) and every lowercase path segment is a module
/// (yellow `@module`). Empirically (token diff against RA's cached tokens for
/// the real src/remote.rs) imports are the single biggest type-coloured snap.
///
///   - Imported type/trait/struct names -> `@type`. `^[A-Z].*[a-z]` (a capital
///     plus a lowercase) excludes ALL_CAPS const imports, which RA paints as
///     `const` (orange) and the bundled `@constant` rule already handles.
///   - Brace-list module heads (`anyhow` in `anyhow::{...}`, `thread` in
///     `std::thread::{...}`) which the `scoped_identifier` module overlay does
///     not reach because a `scoped_use_list` path is not a `scoped_identifier`.
const RUST_USE_OVERLAY_QUERY: &str = r#"
((use_declaration argument: (scoped_identifier name: (identifier) @type))
 (#match? @type "^[A-Z].*[a-z]"))
((use_list (identifier) @type)
 (#match? @type "^[A-Z].*[a-z]"))
((use_as_clause alias: (identifier) @type)
 (#match? @type "^[A-Z].*[a-z]"))

((scoped_use_list path: (identifier) @module)
 (#match? @module "^[a-z]"))
((scoped_use_list path: (scoped_identifier name: (identifier) @module))
 (#match? @module "^[a-z]"))
"#;

/// Local-scope query for Rust, passed as the locals slot of
/// `HighlightConfiguration::new`. tree-sitter-rust ships no locals query, so
/// without this a parameter is coloured only at its declaration site (by the
/// bundled `(parameter (identifier) @variable.parameter)` rule); its
/// references in the body match no highlights capture (the Rust query has no
/// broad `(identifier) @variable` rule) and fall through to default grey until
/// rust-analyzer's semantic-token overlay lands, which on a cold crate is
/// ~25s after open. The locals query lets tree-sitter link each body
/// reference to its in-scope definition and inherit the definition's colour
/// instantly, the same way Helix and Zed colour locals without waiting on the
/// language server.
///
/// The Rust `tree-sitter-highlight` crate matches the BARE capture names
/// `local.scope` / `local.definition` / `local.reference` exactly. Definition
/// patterns are listed before the broad `(identifier) @local.reference` so a
/// node that is both a definition and an identifier is recorded as a
/// definition first and not re-resolved as a reference. A body reference only
/// inherits a colour when its definition node carries a highlights-query
/// capture: parameters do (`@variable.parameter`, orange), so their references
/// turn orange; plain `let` locals do not, so they stay default grey exactly
/// as before, matching rust-analyzer's own "parameters coloured, locals plain"
/// scheme. `self` is a dedicated `(self)` node, not an `(identifier)`, so it is
/// untouched and keeps its `@variable.builtin` colour.
const RUST_LOCALS_QUERY: &str = r#"
[
  (source_file)
  (function_item)
  (closure_expression)
  (block)
] @local.scope

(parameter (identifier) @local.definition)
(closure_parameters (identifier) @local.definition)
(let_declaration pattern: (identifier) @local.definition)
(for_expression pattern: (identifier) @local.definition)

(identifier) @local.reference
"#;

/// Overlay query for Lua: maps tree-sitter-lua's fine-grained captures
/// (@conditional, @repeat, @field, @method, @parameter, @preproc) onto
/// Highlights for CodeQL `.dbscheme` files (#578). The grammar crate ships
/// no query, so this one is croft's: table and column names, `@types`,
/// the column types, annotations, and QLDoc and comments.
const DBSCHEME_HIGHLIGHTS_QUERY: &str = r##"
[(line_comment) (block_comment) (qldoc)] @comment
(tableName) @function
(column colName: (simpleId) @property)
(caseDecl discriminator: (simpleId) @property)
(dbtype) @type
[(int) (float) (boolean) (date) (string) (varchar)] @type.builtin
[(unique) (ref) "case" "of"] @keyword
(annotation "#" @attribute)
(annotName) @attribute
(integer) @number
["(" ")" "[" "]"] @punctuation.bracket
["," ":" ";" "." "|" "="] @punctuation.delimiter
"##;

/// Croft's standard HIGHLIGHT_NAMES captures under the last-match-wins rule.
const LUA_OVERLAY_QUERY: &str = r#"
(if_statement [ "if" "elseif" "else" "then" "end" ] @keyword)
(elseif_statement [ "elseif" "then" "end" ] @keyword)
(else_statement [ "else" "end" ] @keyword)
(while_statement [ "while" "do" "end" ] @keyword)
(repeat_statement [ "repeat" "until" ] @keyword)
(for_statement [ "for" "do" "end" ] @keyword)
(parameters (identifier) @variable.parameter)
(field name: (identifier) @property)
(dot_index_expression field: (identifier) @property)
(function_declaration name: (method_index_expression method: (identifier) @function.method))
(function_call name: (method_index_expression method: (identifier) @function.method))
(hash_bang_line) @comment
"#;

/// Captures appended LAST onto tree-sitter-md's block highlights query, so
/// they win under last-match-wins. The bundled query leaves heading markers,
/// list and task markers, and quote markers on `punctuation.special`, which
/// every theme paints in the default foreground; these give them the heading,
/// list and quote styles, colour a whole block quote, and embolden a table's
/// header row.
const MARKDOWN_BLOCK_OVERLAY_QUERY: &str = r#"
[
  (atx_h1_marker)
  (atx_h2_marker)
  (atx_h3_marker)
  (atx_h4_marker)
  (atx_h5_marker)
  (atx_h6_marker)
  (setext_h1_underline)
  (setext_h2_underline)
] @text.title
[
  (list_marker_plus)
  (list_marker_minus)
  (list_marker_star)
  (list_marker_dot)
  (list_marker_parenthesis)
  (task_list_marker_checked)
  (task_list_marker_unchecked)
] @text.list
(block_quote) @text.quote
[
  (block_quote_marker)
  (block_continuation)
] @text.quote
(pipe_table_header (pipe_table_cell) @text.strong)
"#;

/// Replaces tree-sitter-md's block injection query rather than extending it,
/// because its patterns cannot work here as written. The block grammar leaves
/// anonymous hint nodes inside the ranges it hands off (the `*` of `**bold**`
/// in an `inline`, the brackets of `fn main() {}` in a fence), and
/// tree-sitter-highlight cuts every child out of an injection's range unless
/// `injection.include-children` is set, so the injected parser would see the
/// text with those characters gone. Neovim, whose query this is, excludes only
/// named children. A second pattern on the same node would inject it twice,
/// so the whole query is croft's. It also hands table cells to the inline
/// grammar (a cell has no `inline` child), as nvim-treesitter does, and drops
/// the bundled query's older "anything between two leading `---`" YAML rule,
/// since front matter parses as `minus_metadata`.
const MARKDOWN_BLOCK_INJECTION_QUERY: &str = r#"
(fenced_code_block
  (info_string
    (language) @injection.language)
  (code_fence_content) @injection.content
  (#set! injection.include-children))

((html_block) @injection.content
  (#set! injection.language "html")
  (#set! injection.include-children))

((minus_metadata) @injection.content
  (#set! injection.language "yaml")
  (#set! injection.include-children))

((plus_metadata) @injection.content
  (#set! injection.language "toml")
  (#set! injection.include-children))

((inline) @injection.content
  (#set! injection.language "markdown_inline")
  (#set! injection.include-children))

((pipe_table_cell) @injection.content
  (#set! injection.language "markdown_inline")
  (#set! injection.include-children))
"#;

/// Captures appended onto tree-sitter-md's inline highlights query, which
/// leaves strikethrough and email autolinks uncaptured.
const MARKDOWN_INLINE_OVERLAY_QUERY: &str = r#"
(strikethrough) @text.strike
(email_autolink) @text.uri
"#;

/// The active code-highlight palette. Seeded to the historical Base16-Ocean
/// defaults so highlighting works before any theme is applied, then overwritten
/// by `set_syntax_palette` on every theme switch. A process-wide `RwLock`
/// because both editors and the markdown preview highlight through the same
/// free functions; the write happens only on a theme switch (rare), reads are
/// uncontended.
// ponytail: one RwLock read per token — uncontended, and tree-sitter parsing
// dominates the pass, so it never shows up. Snapshot per-pass only if a
// profile ever says otherwise.
static SYNTAX: RwLock<SyntaxPalette> = RwLock::new(SyntaxPalette::BASE16);

/// Point the highlighter at a new theme's code palette. The app calls this from
/// `apply_theme` and then re-highlights open editors so the change is visible
/// immediately (cached spans carry baked colors).
pub fn set_syntax_palette(palette: SyntaxPalette) {
    // Under test the shared palette stays Base16. It is process-wide, every
    // `App::new` pushes its theme's palette (Croft Loch's is not Base16),
    // and App tests run on threads beside the highlight tests that pin
    // Base16 colours, so a push here would make those tests pass or fail by
    // scheduling. A test that needs another palette highlights through the
    // explicit-palette paths (`highlight_text_with_palette`,
    // `palette_style_for_name`) instead, or gives its thread a palette of
    // its own ([`set_thread_syntax_palette`]), which then takes the push.
    if crate::in_test_harness() {
        #[cfg(any(test, feature = "test-hooks"))]
        THREAD_SYNTAX.with(|own| {
            if own.get().is_some() {
                own.set(Some(palette));
            }
        });
        return;
    }
    *SYNTAX.write().unwrap() = palette;
}

#[cfg(any(test, feature = "test-hooks"))]
thread_local! {
    /// Under test, the code palette this thread highlights with instead of
    /// the shared one, when it has one. The screen goldens give their thread
    /// one, so `App::new`'s push of the theme's palette lands here and the
    /// editor shows the theme's own code colours, as in the running app,
    /// while the shared palette other tests pin stays Base16.
    static THREAD_SYNTAX: std::cell::Cell<Option<SyntaxPalette>> =
        const { std::cell::Cell::new(None) };
}

/// This thread's own code palette under test, if it has one.
#[cfg(any(test, feature = "test-hooks"))]
pub fn thread_syntax_palette() -> Option<SyntaxPalette> {
    THREAD_SYNTAX.with(std::cell::Cell::get)
}

/// Give this thread a code palette of its own under test, or `None` to read
/// the shared one again. The editor's highlight pass carries it to the
/// worker it starts.
#[cfg(any(test, feature = "test-hooks"))]
pub fn set_thread_syntax_palette(palette: Option<SyntaxPalette>) {
    THREAD_SYNTAX.with(|own| own.set(palette));
}

/// The palette keyed by capture name, resolved against the active theme's
/// [`SyntaxPalette`]. Shared by tree-sitter highlighting (via `style_for`) and
/// by the LSP semantic-token overlay (via `semantic_style_for`) so both layers
/// paint the same colors.
fn style_for_name(name: &str) -> Style {
    #[cfg(any(test, feature = "test-hooks"))]
    if let Some(own) = thread_syntax_palette() {
        return palette_style_for_name(&own, name);
    }
    palette_style_for_name(&SYNTAX.read().unwrap(), name)
}

/// Map a capture name to a style against a given palette (pure — no global
/// read, so it is unit-testable with any theme's palette). The bold/italic
/// emphasis on comments and keywords is structural and stays fixed across
/// themes; only the colors come from `p`.
fn palette_style_for_name(p: &SyntaxPalette, name: &str) -> Style {
    let fg = |c: (u8, u8, u8)| Style::default().fg(rgb(c.0, c.1, c.2));
    match name {
        "comment" => fg(p.comment).add_modifier(Modifier::ITALIC),
        "keyword" | "label" => fg(p.keyword).add_modifier(Modifier::BOLD),
        "string" | "string.escape" | "string.special" => fg(p.string),
        "number" | "boolean" | "constant" | "constant.builtin" | "variable.parameter" => {
            fg(p.constant)
        }
        "function" | "function.builtin" | "function.macro" | "function.method" | "constructor"
        | "property" => fg(p.function),
        "type" | "type.builtin" | "module" => fg(p.type_),
        "attribute" | "tag" | "variable.builtin" => fg(p.tag),
        "operator"
        | "punctuation"
        | "punctuation.bracket"
        | "punctuation.delimiter"
        | "punctuation.special"
        | "variable" => fg(p.fg),
        // Markdown, on the theme's own roles: headings take the keyword hue in
        // bold (VS Code Dark+'s `markup.heading` is its keyword blue), code
        // the string hue (`markup.inline.raw`), quotes the comment hue, and
        // emphasis only restyles the default foreground.
        "text.title" => fg(p.keyword).add_modifier(Modifier::BOLD),
        "text.list" => fg(p.keyword),
        "text.literal" => fg(p.string),
        "text.quote" => fg(p.comment),
        "text.reference" => fg(p.function),
        "text.uri" => fg(p.function).add_modifier(Modifier::UNDERLINED),
        "text.emphasis" => fg(p.fg).add_modifier(Modifier::ITALIC),
        "text.strong" => fg(p.fg).add_modifier(Modifier::BOLD),
        "text.strike" => fg(p.fg).add_modifier(Modifier::CROSSED_OUT),
        _ => fg(p.fg),
    }
}

/// Which tag gets which of the four hues below. Matched case-sensitively at
/// a word boundary so `todo!()` (a Rust macro, not a comment tag) and
/// `Autodocking` are left alone.
pub const COMMENT_KEYWORDS: &[(&str, TagHue)] = &[
    ("TODO", TagHue::Info),
    ("FIXME", TagHue::Alarm),
    ("XXX", TagHue::Alarm),
    ("BUG", TagHue::Alarm),
    ("HACK", TagHue::Odd),
    ("NOTE", TagHue::Info),
    ("WARNING", TagHue::Warn),
    ("OPTIMIZE", TagHue::Warn),
    ("SAFETY", TagHue::Warn),
    ("REVIEW", TagHue::Info),
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TagHue {
    Info,
    Alarm,
    Odd,
    Warn,
}

impl TagHue {
    /// The tag colour for a light or a dark theme.
    ///
    /// One fixed palette cannot serve both. The original four were picked
    /// against dark backgrounds and, measured against Croft Light's `#ffffff`
    /// editor, scored 2.02:1 (cyan), 2.78:1 (red), 2.42:1 (purple) and
    /// 1.62:1 (yellow) - `WARNING`, the one that most needs reading, was the
    /// worst. Darkening them for light themes fixes that and would ruin them
    /// on dark ones, so the choice follows the theme. The dark set is
    /// unchanged, so no dark theme shifts colour.
    fn color(self, light: bool) -> Color {
        match (self, light) {
            (TagHue::Info, false) => rgb(0x4F, 0xC1, 0xFF),
            (TagHue::Alarm, false) => rgb(0xFF, 0x6B, 0x6B),
            (TagHue::Odd, false) => rgb(0xC7, 0x8D, 0xFF),
            (TagHue::Warn, false) => rgb(0xFF, 0xC1, 0x4F),
            // 5.0:1 or better on #ffffff, all four.
            (TagHue::Info, true) => rgb(0x00, 0x5F, 0xB8),
            (TagHue::Alarm, true) => rgb(0xC0, 0x26, 0x26),
            (TagHue::Odd, true) => rgb(0x6D, 0x28, 0xD9),
            (TagHue::Warn, true) => rgb(0x8B, 0x5A, 0x00),
        }
    }
}

/// Whether `style` is one [`comment_keyword_spans`] paints on a tag: BOLD over
/// one of the tag hues. BOLD alone does not identify a tag - keywords are
/// BOLD too - so a caller that must keep tags must not key on it alone.
pub fn is_comment_tag_style(style: Style) -> bool {
    let Some(fg) = style.fg else {
        return false;
    };
    style.add_modifier.contains(Modifier::BOLD)
        && COMMENT_KEYWORDS
            .iter()
            .any(|&(_, hue)| fg == hue.color(false) || fg == hue.color(true))
}

/// Whether the active theme is a light one, inferred from its foreground.
///
/// A light theme paints dark text on a light background, so a DARK `fg` means
/// the background behind it is light. The palette carries no background
/// field, and this is the signal it does carry.
fn palette_is_light(p: &SyntaxPalette) -> bool {
    let (r, g, b) = p.fg;
    // Rec. 601 luma, the cheap perceptual brightness the rest of the TUI uses.
    let luma = 0.299 * r as f32 + 0.587 * g as f32 + 0.114 * b as f32;
    luma < 128.0
}

/// Whether the character ENDING at byte `i` is a word character.
///
/// The byte-level test was not enough: in UTF-8 prose the continuation bytes
/// of a letter like `\u{4fee}` are all >= 0x80, so a byte-level test called them
/// non-word and `\u{4fee}TODO\u{5fa9}` highlighted a tag that is plainly
/// inside a word. Decoding the neighbour and asking `is_alphanumeric` gets
/// every script right, not just Latin.
fn word_char_ends_at(text: &[u8], i: usize) -> bool {
    // Walk back off any continuation bytes to the character's first byte.
    let mut s = i;
    while s > 0 && text[s - 1] & 0b1100_0000 == 0b1000_0000 {
        s -= 1;
    }
    if s == 0 {
        return false;
    }
    s -= 1;
    std::str::from_utf8(&text[s..i])
        .ok()
        .and_then(|t| t.chars().next_back())
        .is_some_and(|c| c.is_alphanumeric() || c == '_')
}

/// Whether the character STARTING at byte `i` is a word character.
fn word_char_starts_at(text: &[u8], i: usize) -> bool {
    // A character is at most 4 bytes; decode the shortest valid prefix.
    let upto = (i + 4).min(text.len());
    for e in i + 1..=upto {
        if let Ok(t) = std::str::from_utf8(&text[i..e])
            && let Some(c) = t.chars().next()
        {
            return c.is_alphanumeric() || c == '_';
        }
    }
    false
}

/// Split a comment's byte range `[start, end)` of `text` into sub-ranges,
/// recoloring any [`COMMENT_KEYWORDS`] hit (at a word boundary) with a bold
/// tag style and leaving the rest at the comment's own `base_style`. Adjacent
/// same-style ranges are merged so ordinary comments emit exactly one span,
/// matching the pre-existing cost for a comment with no tags.
fn comment_keyword_spans(
    text: &[u8],
    start: usize,
    end: usize,
    base_style: Style,
    light: bool,
) -> Vec<(usize, usize, Style)> {
    let mut out: Vec<(usize, usize, Style)> = Vec::new();
    let mut push = |s: usize, e: usize, st: Style| {
        if s >= e {
            return;
        }
        match out.last_mut() {
            Some((_, last_e, last_st)) if *last_e == s && *last_st == st => *last_e = e,
            _ => out.push((s, e, st)),
        }
    };
    let mut i = start;
    while i < end {
        let before_ok = i == start || !word_char_ends_at(text, i);
        let mut matched = None;
        if before_ok {
            for &(kw, hue) in COMMENT_KEYWORDS {
                let kw_end = i + kw.len();
                if kw_end <= end
                    && &text[i..kw_end] == kw.as_bytes()
                    && (kw_end == end || !word_char_starts_at(text, kw_end))
                {
                    matched = Some((kw_end, hue.color(light)));
                    break;
                }
            }
        }
        match matched {
            Some((kw_end, color)) => {
                push(i, kw_end, base_style.fg(color).add_modifier(Modifier::BOLD));
                i = kw_end;
            }
            None => {
                // Advance one byte (not a decoded char) since the keyword
                // table is ASCII-only and byte-level scanning is enough to
                // find every match; UTF-8 continuation bytes never satisfy
                // `before_ok` against an ASCII keyword's first byte anyway.
                push(i, i + 1, base_style);
                i += 1;
            }
        }
    }
    out
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum LangKind {
    Rust,
    Python,
    JavaScript,
    TypeScript,
    Tsx,
    Json,
    Xml,
    Toml,
    Yaml,
    Markdown,
    Go,
    Html,
    Css,
    Bash,
    C,
    Cpp,
    Lua,
    Ql,
    /// A CodeQL database schema (`.dbscheme`, #578).
    Dbscheme,
    // Files most repositories carry whatever they are written in (#1226).
    Java,
    Ruby,
    CSharp,
    Sql,
    Make,
    Dockerfile,
    /// Single-file components (#1632): HTML outside, with `<script>` and
    /// `<style>` blocks in the language their `lang` attribute names.
    Vue,
    Svelte,
    /// Astro component (#1632): optional `---` TypeScript frontmatter followed
    /// by HTML with `<script>` and `<style>` blocks.
    Astro,
    // Widely-used languages beyond the compiled tree-sitter set (#1632).
    Php,
    Kotlin,
    Swift,
    Dart,
    Elixir,
    Hcl,
    GraphQl,
    Protobuf,
    Ini,
    Haskell,
    Zig,
    R,
    /// A grammar contributed by a user extension via `[[grammars]]` in
    /// `extension.toml` (#1632), keyed by its interned lowercase language id.
    Custom(&'static str),
}

/// Display name for a language mode, matching VS Code's status-bar labels.
/// `None` is a buffer with no recognised grammar.
pub fn language_label(lang: Option<LangKind>) -> &'static str {
    language_names(lang).0
}

/// The display name and VS Code scope id for each mode. Keep both names
/// together so the picker and snippet matching cover the same languages.
pub fn language_names(lang: Option<LangKind>) -> (&'static str, &'static str) {
    match lang {
        None => ("Plain Text", "plaintext"),
        Some(LangKind::Rust) => ("Rust", "rust"),
        Some(LangKind::Python) => ("Python", "python"),
        Some(LangKind::JavaScript) => ("JavaScript", "javascript"),
        Some(LangKind::TypeScript) => ("TypeScript", "typescript"),
        Some(LangKind::Tsx) => ("TypeScript JSX", "typescriptreact"),
        Some(LangKind::Json) => ("JSON", "json"),
        Some(LangKind::Xml) => ("XML", "xml"),
        Some(LangKind::Toml) => ("TOML", "toml"),
        Some(LangKind::Yaml) => ("YAML", "yaml"),
        Some(LangKind::Markdown) => ("Markdown", "markdown"),
        Some(LangKind::Go) => ("Go", "go"),
        Some(LangKind::Html) => ("HTML", "html"),
        Some(LangKind::Css) => ("CSS", "css"),
        Some(LangKind::Bash) => ("Shell Script", "shellscript"),
        Some(LangKind::C) => ("C", "c"),
        Some(LangKind::Cpp) => ("C++", "cpp"),
        Some(LangKind::Lua) => ("Lua", "lua"),
        Some(LangKind::Ql) => ("CodeQL", "ql"),
        Some(LangKind::Dbscheme) => ("CodeQL Database Scheme", "dbscheme"),
        Some(LangKind::Java) => ("Java", "java"),
        Some(LangKind::Ruby) => ("Ruby", "ruby"),
        Some(LangKind::CSharp) => ("C#", "csharp"),
        Some(LangKind::Sql) => ("SQL", "sql"),
        Some(LangKind::Make) => ("Makefile", "makefile"),
        Some(LangKind::Dockerfile) => ("Dockerfile", "dockerfile"),
        Some(LangKind::Vue) => ("Vue", "vue"),
        Some(LangKind::Svelte) => ("Svelte", "svelte"),
        Some(LangKind::Astro) => ("Astro", "astro"),
        Some(LangKind::Php) => ("PHP", "php"),
        Some(LangKind::Kotlin) => ("Kotlin", "kotlin"),
        Some(LangKind::Swift) => ("Swift", "swift"),
        Some(LangKind::Dart) => ("Dart", "dart"),
        Some(LangKind::Elixir) => ("Elixir", "elixir"),
        Some(LangKind::Hcl) => ("Terraform / HCL", "hcl"),
        Some(LangKind::GraphQl) => ("GraphQL", "graphql"),
        Some(LangKind::Protobuf) => ("Protocol Buffers", "proto"),
        Some(LangKind::Ini) => ("INI", "ini"),
        Some(LangKind::Haskell) => ("Haskell", "haskell"),
        Some(LangKind::Zig) => ("Zig", "zig"),
        Some(LangKind::R) => ("R", "r"),
        Some(LangKind::Custom(id)) => (grammars::custom_label(id), id),
    }
}

/// The bare tree-sitter grammar handle for `kind` — the parser the
/// expand-selection node-ancestry fallback walks (#254). Returns `None` for
/// token grammars that have no bundled Tree-sitter parser.
pub fn language_for(kind: LangKind) -> Option<tree_sitter::Language> {
    if let LangKind::Custom(id) = kind {
        return grammars::custom_parser(id).and_then(language_for);
    }
    Some(match kind {
        LangKind::Rust => tree_sitter_rust::LANGUAGE.into(),
        LangKind::Python => tree_sitter_python::LANGUAGE.into(),
        LangKind::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
        LangKind::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        LangKind::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
        LangKind::Json => tree_sitter_json::LANGUAGE.into(),
        LangKind::Xml => tree_sitter_xml::LANGUAGE_XML.into(),
        LangKind::Toml => tree_sitter_toml_ng::LANGUAGE.into(),
        LangKind::Yaml => tree_sitter_yaml::LANGUAGE.into(),
        LangKind::Markdown => tree_sitter_md::LANGUAGE.into(),
        LangKind::Go => tree_sitter_go::LANGUAGE.into(),
        LangKind::Html => tree_sitter_html::LANGUAGE.into(),
        LangKind::Css => tree_sitter_css::LANGUAGE.into(),
        LangKind::Bash => tree_sitter_bash::LANGUAGE.into(),
        LangKind::C => tree_sitter_c::LANGUAGE.into(),
        LangKind::Cpp => tree_sitter_cpp::LANGUAGE.into(),
        LangKind::Lua => tree_sitter_lua::LANGUAGE.into(),
        LangKind::Ql => tree_sitter_ql::LANGUAGE.into(),
        LangKind::Dbscheme => tree_sitter_ql_dbscheme::LANGUAGE.into(),
        LangKind::Java => tree_sitter_java::LANGUAGE.into(),
        LangKind::Ruby => tree_sitter_ruby::LANGUAGE.into(),
        LangKind::CSharp => tree_sitter_c_sharp::LANGUAGE.into(),
        LangKind::Sql => tree_sitter_sequel::LANGUAGE.into(),
        LangKind::Make => tree_sitter_make::LANGUAGE.into(),
        LangKind::Dockerfile => tree_sitter_containerfile::LANGUAGE.into(),
        LangKind::Vue | LangKind::Svelte | LangKind::Astro => tree_sitter_html::LANGUAGE.into(),
        LangKind::Php
        | LangKind::Kotlin
        | LangKind::Swift
        | LangKind::Dart
        | LangKind::Elixir
        | LangKind::Hcl
        | LangKind::GraphQl
        | LangKind::Protobuf
        | LangKind::Ini
        | LangKind::Haskell
        | LangKind::Zig
        | LangKind::R
        | LangKind::Custom(_) => return None,
    })
}

fn builtin_or_custom_id(kind: LangKind) -> Option<&'static str> {
    Some(match kind {
        LangKind::Custom(id) => id,
        LangKind::Php => "php",
        LangKind::Kotlin => "kotlin",
        LangKind::Swift => "swift",
        LangKind::Dart => "dart",
        LangKind::Elixir => "elixir",
        LangKind::Hcl => "hcl",
        LangKind::GraphQl => "graphql",
        LangKind::Protobuf => "proto",
        LangKind::Ini => "ini",
        LangKind::Haskell => "haskell",
        LangKind::Zig => "zig",
        LangKind::R => "r",
        LangKind::Astro => "astro",
        _ => return None,
    })
}

pub fn lang_for_extension(ext: &str) -> Option<LangKind> {
    if let Some(custom) = grammars::custom_for_extension(ext) {
        return Some(custom);
    }
    // Preserve Unix `.C` (uppercase) as C++ before case-folding.
    if ext == "C" {
        return Some(LangKind::Cpp);
    }
    Some(match ext.to_ascii_lowercase().as_str() {
        "rs" => LangKind::Rust,
        "py" | "pyi" | "pyw" => LangKind::Python,
        "js" | "mjs" | "cjs" | "jsx" => LangKind::JavaScript,
        // `.mts` / `.cts` are TypeScript's ES module and CommonJS files, as
        // `.mjs` / `.cjs` are JavaScript's (#1162).
        "ts" | "mts" | "cts" => LangKind::TypeScript,
        "tsx" => LangKind::Tsx,
        "json" | "jsonc" | "code-workspace" => LangKind::Json,
        "xml" | "xsd" | "xsl" | "xslt" | "svg" | "plist" | "csproj" | "fsproj" | "vbproj"
        | "props" | "targets" | "slnx" | "resx" => LangKind::Xml,
        "toml" => LangKind::Toml,
        "yaml" | "yml" => LangKind::Yaml,
        "md" | "markdown" => LangKind::Markdown,
        "go" => LangKind::Go,
        "html" | "htm" => LangKind::Html,
        "css" | "scss" | "sass" | "less" => LangKind::Css,
        "sh" | "bash" | "zsh" => LangKind::Bash,
        "c" | "h" => LangKind::C,
        "cpp" | "cc" | "cxx" | "c++" | "hpp" | "hxx" | "h++" => LangKind::Cpp,
        "lua" => LangKind::Lua,
        // CodeQL queries and libraries (#578).
        "ql" | "qll" => LangKind::Ql,
        "dbscheme" => LangKind::Dbscheme,
        "java" => LangKind::Java,
        "rb" | "rake" | "gemspec" | "ru" => LangKind::Ruby,
        "cs" | "csx" => LangKind::CSharp,
        "sql" => LangKind::Sql,
        "mk" | "mak" => LangKind::Make,
        "dockerfile" | "containerfile" => LangKind::Dockerfile,
        "vue" => LangKind::Vue,
        "svelte" => LangKind::Svelte,
        "astro" => LangKind::Astro,
        "php" | "phtml" => LangKind::Php,
        "kt" | "kts" => LangKind::Kotlin,
        "swift" => LangKind::Swift,
        "dart" => LangKind::Dart,
        "ex" | "exs" => LangKind::Elixir,
        "tf" | "tfvars" | "hcl" => LangKind::Hcl,
        "graphql" | "gql" => LangKind::GraphQl,
        "proto" => LangKind::Protobuf,
        "ini" | "cfg" | "conf" => LangKind::Ini,
        "hs" | "lhs" => LangKind::Haskell,
        "zig" | "zon" => LangKind::Zig,
        "r" => LangKind::R,
        _ => return None,
    })
}

/// The language for `path`: what `files_associations` gives it (#1574),
/// else a user extension filename pattern (#1632), else its extension, else a
/// well-known file name with none of its own (`Dockerfile`, `Makefile`,
/// `Gemfile`, #1226).
pub fn lang_for_path(path: &std::path::Path) -> Option<LangKind> {
    lang_for_path_and_first_line(path, None)
}

/// Use file associations first, then the file's name and extension.
/// A first-line pattern can identify scripts with no recognised suffix.
/// An explicit `plaintext` association suppresses all detection (#1066).
pub fn lang_for_path_and_first_line(
    path: &std::path::Path,
    first_line: Option<&str>,
) -> Option<LangKind> {
    // The user's or the workspace's `files_associations` come first (#1574).
    if let Some(id) = associated_language_id(path) {
        if id == "plaintext" {
            return None;
        }
        if let Some(lang) = lang_for_language_id(&id) {
            return Some(lang);
        }
    }
    if let Some(custom) = grammars::custom_for_filename(path) {
        return Some(custom);
    }
    let name = path.file_name()?.to_str()?;
    let by_name = match name {
        "Dockerfile" | "Containerfile" | "dockerfile" | "containerfile" => {
            Some(LangKind::Dockerfile)
        }
        "Makefile" | "makefile" | "GNUmakefile" => Some(LangKind::Make),
        "Gemfile" | "Rakefile" | "Guardfile" | "Vagrantfile" => Some(LangKind::Ruby),
        // Tool configs written in JSON with comments (#1084).
        ".eslintrc" | ".babelrc" | ".prettierrc" | ".swcrc" | ".jshintrc" | ".jscsrc" => {
            Some(LangKind::Json)
        }
        // `Dockerfile.dev`, `Containerfile.prod`: the suffix names a stage,
        // not a language.
        _ if name.starts_with("Dockerfile.") || name.starts_with("Containerfile.") => {
            Some(LangKind::Dockerfile)
        }
        _ => None,
    };
    by_name
        .or_else(|| path.extension()?.to_str().and_then(lang_for_extension))
        .or_else(|| {
            let lang = crate::ext_manifest::languages::from_path(path)?;
            lang_for_language_id(lang.lsp_id())
        })
        .or_else(|| first_line.and_then(lang_for_first_line))
}

/// The highlighter language inferred from a file's opening line (a `#!`
/// shebang, #1066), or `None`. Uses the manifest `[[languages]]` table first
/// so highlighting and LSP routing agree on every shebang, with a fallback for
/// Ruby scripts (which have a grammar but no bundled LSP).
pub fn lang_for_first_line(first_line: &str) -> Option<LangKind> {
    if let Some(lang) = crate::ext_manifest::languages::from_first_line(first_line)
        && let Some(kind) = lang_for_language_id(lang.lsp_id())
    {
        return Some(kind);
    }
    let line = first_line
        .split(['\n', '\r'])
        .next()
        .unwrap_or("")
        .trim_start_matches('\u{feff}');
    if let Some(rest) = line.strip_prefix("#!") {
        let mut parts = rest.split_whitespace();
        let interp = parts.next().unwrap_or("");
        let base = interp.rsplit('/').next().unwrap_or(interp);
        let cmd = if base == "env" {
            parts
                .find(|tok| !tok.starts_with('-') && !tok.contains('='))
                .unwrap_or("")
        } else {
            base
        };
        if cmd == "ruby"
            || cmd.starts_with("ruby") && cmd[4..].chars().all(|c| c.is_ascii_digit() || c == '.')
        {
            return Some(LangKind::Ruby);
        }
    }
    None
}

/// The highlighter language for a VS Code language id (`html`,
/// `typescriptreact`, `shellscript`), the ids `files_associations` names
/// (#1574). None for an id croft has no grammar for.
pub fn lang_for_language_id(id: &str) -> Option<LangKind> {
    let norm = normalised_language_id(id);
    grammars::custom_for_language_id(&norm).or_else(|| bundled_language_id(&norm))
}

/// Parser aliases only refer to bundled languages and cannot form cycles.
fn bundled_language_id(norm: &str) -> Option<LangKind> {
    Some(match norm {
        "rust" => LangKind::Rust,
        "python" => LangKind::Python,
        "javascript" | "javascriptreact" => LangKind::JavaScript,
        "typescript" => LangKind::TypeScript,
        "typescriptreact" => LangKind::Tsx,
        "json" => LangKind::Json,
        "xml" => LangKind::Xml,
        "toml" => LangKind::Toml,
        "yaml" => LangKind::Yaml,
        "markdown" => LangKind::Markdown,
        "go" => LangKind::Go,
        "html" => LangKind::Html,
        "css" | "scss" | "sass" => LangKind::Css,
        "shellscript" => LangKind::Bash,
        "c" => LangKind::C,
        "cpp" => LangKind::Cpp,
        "lua" => LangKind::Lua,
        "ql" => LangKind::Ql,
        "dbscheme" => LangKind::Dbscheme,
        "java" => LangKind::Java,
        "ruby" => LangKind::Ruby,
        "csharp" => LangKind::CSharp,
        "sql" => LangKind::Sql,
        "makefile" => LangKind::Make,
        "dockerfile" => LangKind::Dockerfile,
        "vue" => LangKind::Vue,
        "svelte" => LangKind::Svelte,
        "astro" => LangKind::Astro,
        "php" => LangKind::Php,
        "kotlin" => LangKind::Kotlin,
        "swift" => LangKind::Swift,
        "dart" => LangKind::Dart,
        "elixir" => LangKind::Elixir,
        "hcl" | "terraform" => LangKind::Hcl,
        "graphql" => LangKind::GraphQl,
        "proto" | "proto3" | "protobuf" => LangKind::Protobuf,
        "ini" | "properties" => LangKind::Ini,
        "haskell" => LangKind::Haskell,
        "zig" => LangKind::Zig,
        "r" => LangKind::R,
        _ => return None,
    })
}

/// A language id as VS Code spells it, from the forms people also write
/// in `files.associations` (`jsonc`, `bash`, `c++`, `text`).
pub fn normalised_language_id(id: &str) -> String {
    let id = id.trim().to_ascii_lowercase();
    match id.as_str() {
        "jsonc" | "json5" => "json",
        "js" => "javascript",
        "jsx" => "javascriptreact",
        "ts" => "typescript",
        "tsx" => "typescriptreact",
        "sh" | "bash" | "zsh" | "shell" => "shellscript",
        "c++" => "cpp",
        "cs" | "c#" => "csharp",
        "md" => "markdown",
        "yml" => "yaml",
        "htm" => "html",
        "make" => "makefile",
        "py" => "python",
        "rs" => "rust",
        "rb" => "ruby",
        "kt" | "kts" => "kotlin",
        "tf" | "tfvars" => "terraform",
        "gql" => "graphql",
        "ex" | "exs" => "elixir",
        "hs" => "haskell",
        "text" | "txt" | "plain" => "plaintext",
        _ => return id,
    }
    .to_string()
}

/// Whether `files_associations` can use the language id `id` (#1574):
/// `plaintext`, or a language croft highlights or has a server for.
/// `id` is already [`normalised_language_id`].
pub fn known_language_id(id: &str) -> bool {
    id == "plaintext"
        || lang_for_language_id(id).is_some()
        || crate::ext_manifest::languages::resolve(id).is_some()
}

/// One workspace's `files_associations` (#1574), ready to match: each glob
/// with the language id it names, those with a `/` (matched against the
/// workspace-relative path) ahead of file-name globs, and a longer glob
/// ahead of a shorter one, so the most specific match wins.
struct Associations {
    root: std::path::PathBuf,
    rules: Vec<AssociationRule>,
}

struct AssociationRule {
    matcher: globset::GlobMatcher,
    by_path: bool,
    id: String,
}

static ASSOCIATIONS: RwLock<Vec<Associations>> = RwLock::new(Vec::new());

/// Set the `files_associations` the settings give the workspace at `root`
/// (#1574), VS Code's `files.associations`: a glob without a `/` matches
/// the file name (`*.tpl`, `Jenkinsfile`), one with a `/` the path from the
/// workspace root (`**/templates/*.txt`). An empty map clears them.
pub fn set_file_associations(
    root: &std::path::Path,
    map: &std::collections::BTreeMap<String, String>,
) {
    let mut rules: Vec<(usize, AssociationRule)> = map
        .iter()
        .filter_map(|(pattern, id)| {
            // An id croft knows nothing of is dropped here, before ranking,
            // so it cannot shadow a less specific glob that names a real
            // language.
            let id = normalised_language_id(id);
            if !known_language_id(&id) {
                return None;
            }
            let pattern = pattern.trim().trim_start_matches("./");
            let glob = globset::GlobBuilder::new(pattern)
                .literal_separator(true)
                .build()
                .ok()?;
            Some((
                pattern.len(),
                AssociationRule {
                    matcher: glob.compile_matcher(),
                    by_path: pattern.contains('/'),
                    id,
                },
            ))
        })
        .collect();
    rules.sort_by(|(a_len, a), (b_len, b)| b.by_path.cmp(&a.by_path).then(b_len.cmp(a_len)));
    let mut all = ASSOCIATIONS.write().unwrap_or_else(|e| e.into_inner());
    all.retain(|a| a.root != root);
    if !rules.is_empty() {
        all.push(Associations {
            root: root.to_path_buf(),
            rules: rules.into_iter().map(|(_, r)| r).collect(),
        });
    }
}

/// The language id `files_associations` gives `path` (#1574), from the
/// innermost workspace holding it; None when no glob matches.
pub fn associated_language_id(path: &std::path::Path) -> Option<String> {
    let all = ASSOCIATIONS.read().unwrap_or_else(|e| e.into_inner());
    let found = all
        .iter()
        .filter(|a| path.starts_with(&a.root))
        .max_by_key(|a| a.root.as_os_str().len())?;
    let rel = path.strip_prefix(&found.root).ok()?;
    let name = path.file_name()?;
    found
        .rules
        .iter()
        .find(|r| {
            if r.by_path {
                r.matcher.is_match(rel)
            } else {
                r.matcher.is_match(name)
            }
        })
        .map(|r| r.id.clone())
}

/// Map a fenced code block's info string to a highlighter language. Accepts
/// the common fence names and falls back to the file-extension table. Shared
/// by the rendered preview and the editor's Markdown injections, so a fence
/// colours the same in both.
///
/// Attributes after the language are not part of it (#1642): rustdoc and
/// mdBook write `rust,ignore` and `rust,no_run`, Pandoc and Quarto
/// `{python}`, `{.python .numberLines}` and `{#id .python}`.
pub fn lang_for_fence(info: &str) -> Option<LangKind> {
    let info = info.trim_start();
    let tag = if let Some(attrs) = info.strip_prefix('{') {
        // A Pandoc attribute list: the language is its first class (or a
        // bare Quarto word), wherever it sits; `#id` and `key=value`
        // entries are skipped.
        let attrs = attrs.split('}').next().unwrap_or("");
        attrs
            .split(|c: char| c.is_whitespace() || c == ',')
            .find(|entry| !entry.is_empty() && !entry.starts_with('#') && !entry.contains('='))
            .unwrap_or("")
            .trim_start_matches('.')
    } else {
        let word = info.split_whitespace().next().unwrap_or("");
        word.split(',').next().unwrap_or("")
    };
    Some(match tag.to_ascii_lowercase().as_str() {
        "rust" => LangKind::Rust,
        "python" => LangKind::Python,
        "javascript" => LangKind::JavaScript,
        "typescript" => LangKind::TypeScript,
        "golang" => LangKind::Go,
        "shell" | "console" | "terminal" => LangKind::Bash,
        "codeql" => LangKind::Ql,
        "csharp" | "c#" => LangKind::CSharp,
        "ruby" => LangKind::Ruby,
        "make" | "makefile" => LangKind::Make,
        "docker" => LangKind::Dockerfile,
        "kotlin" => LangKind::Kotlin,
        "elixir" => LangKind::Elixir,
        "terraform" => LangKind::Hcl,
        "protobuf" | "proto3" => LangKind::Protobuf,
        "haskell" => LangKind::Haskell,
        other => return lang_for_extension(other),
    })
}

/// Rename the older nvim-treesitter capture names some bundled queries use
/// (`@conditional`, `@repeat`, `@field`, ...) to the ones in
/// [`HIGHLIGHT_NAMES`], so their keywords and fields colour like every
/// other language's (#1226), and drop the spell-check tags that would
/// otherwise blank the colour before them (#1465).
fn standard_captures(query: &str) -> String {
    static RENAMES: std::sync::OnceLock<[(regex::Regex, &str); 6]> = std::sync::OnceLock::new();
    let renames = RENAMES.get_or_init(|| {
        let re = |names: &str| regex::Regex::new(&format!(r"@(?:{names})\b")).expect("static");
        [
            (
                re(r"conditional|include|repeat|exception|storageclass|type\.qualifier"),
                "@keyword",
            ),
            (re("float"), "@number"),
            (re("field"), "@property"),
            (re("parameter"), "@variable.parameter"),
            (re(r"function\.call"), "@function"),
            (re(r"constant\.macro"), "@constant"),
        ]
    });
    let mut out = query.to_string();
    for (re, to) in renames {
        out = re.replace_all(&out, *to).into_owned();
    }
    // Spell-check tags carry no colour, and a later capture on the same
    // node wins: `(comment) @comment @spell` drew comments as plain code
    // (#1465). Drop them where they follow another capture.
    static SPELL: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let spell =
        SPELL.get_or_init(|| regex::Regex::new(r"(@[\w.]+)\s+@(?:no)?spell\b").expect("static"));
    spell.replace_all(&out, "$1").into_owned()
}

/// A C or C++ char literal is a string, as VS Code colours it, not the
/// `@number` tree-sitter-c gives it. Bracket-pair colorization skips only
/// strings and comments, so as a number the `(` in `'('` counted as code and
/// reddened every later closing brace (#1510). Last, because the last
/// pattern to capture a node wins.
const C_CHAR_OVERLAY_QUERY: &str = "(char_literal) @string";

/// Language grammar + query strings shared by both `tree-sitter-highlight`
/// (injection-bearing languages) and the direct incremental `tree_sitter::Tree`
/// highlighter.
struct LangQueries {
    language: tree_sitter::Language,
    name: &'static str,
    highlights: std::borrow::Cow<'static, str>,
    injections: &'static str,
    locals: std::borrow::Cow<'static, str>,
}

/// Languages with injections or portable grammar rules use the whole-file
/// highlighter. The rest share a directly editable tree with the editor.
pub fn supports_incremental(kind: LangKind) -> bool {
    builtin_or_custom_id(kind).is_none()
        && !matches!(
            kind,
            LangKind::Markdown | LangKind::Html | LangKind::Vue | LangKind::Svelte
        )
}

fn lang_queries(kind: LangKind) -> Option<LangQueries> {
    use std::borrow::Cow;
    Some(match kind {
        LangKind::Rust => {
            // Prepend a broad `(identifier) @variable` carrier so the locals
            // query can emit a parameter reference's resolved colour (the
            // tree-sitter-highlight crate only emits a resolved reference when
            // its node also carries a highlights capture). Bundled specific
            // rules follow and win under last-match-wins.
            let highlights = format!(
                "{}\n{}\n{}\n{}",
                RUST_IDENTIFIER_OVERLAY_QUERY,
                tree_sitter_rust::HIGHLIGHTS_QUERY,
                RUST_MODULE_OVERLAY_QUERY,
                RUST_USE_OVERLAY_QUERY,
            );
            LangQueries {
                language: tree_sitter_rust::LANGUAGE.into(),
                name: "rust",
                highlights: Cow::Owned(highlights),
                injections: tree_sitter_rust::INJECTIONS_QUERY,
                locals: Cow::Borrowed(RUST_LOCALS_QUERY),
            }
        }
        LangKind::Python => {
            // The bundled Python highlights.scm emits no
            // @variable.parameter, so parameters render as plain
            // @variable. Append the overlay LAST so its parameter
            // captures override the broad (identifier) @variable rule
            // under tree-sitter-highlight's last-match-wins rule.
            let combined = format!(
                "{}\n{}\n{}",
                tree_sitter_python::HIGHLIGHTS_QUERY,
                PYTHON_PARAM_OVERLAY_QUERY,
                PYTHON_NAMESPACE_TYPE_OVERLAY_QUERY,
            );
            LangQueries {
                language: tree_sitter_python::LANGUAGE.into(),
                name: "python",
                highlights: Cow::Owned(combined),
                injections: "",
                locals: Cow::Borrowed(PYTHON_LOCALS_QUERY),
            }
        }
        LangKind::JavaScript => {
            // Prepend parameter-definition captures so plain
            // `(formal_parameters (identifier))` params (which the bundled
            // query's `(pattern/identifier)` does not match) are recorded as
            // definitions and their body references inherit the parameter
            // colour instantly.
            let locals = format!(
                "{}\n{}",
                JS_PARAM_LOCALS_OVERLAY_QUERY,
                tree_sitter_javascript::LOCALS_QUERY,
            );
            // Append the parameter highlights overlay so JS parameters are
            // coloured `@variable.parameter` (the bundled query has none); the
            // locals query then propagates that colour to body references.
            let highlights = format!(
                "{}\n{}",
                tree_sitter_javascript::HIGHLIGHT_QUERY,
                JS_PARAM_HIGHLIGHTS_OVERLAY_QUERY,
            );
            LangQueries {
                language: tree_sitter_javascript::LANGUAGE.into(),
                name: "javascript",
                highlights: Cow::Owned(highlights),
                injections: tree_sitter_javascript::INJECTIONS_QUERY,
                locals: Cow::Owned(locals),
            }
        }
        LangKind::TypeScript => {
            // The bundled TypeScript highlights.scm captures only @type,
            // @type.builtin, @variable.parameter, @punctuation.bracket,
            // and @keyword. All the @function / @function.method /
            // @property / @constructor / @constant captures live in the
            // tree-sitter-javascript highlights.scm; the TypeScript
            // grammar inherits from the JavaScript one but the Rust
            // tree-sitter-highlight crate does not auto-resolve the
            // `; inherits:` directive, so the queries have to be
            // concatenated by hand. JS first so the TS file overrides
            // it where they overlap (capitalized identifiers as @type
            // rather than @constructor, etc.). Tree-sitter-highlight
            // applies last-matching capture on overlapping ranges.
            let combined = format!(
                "{}\n{}",
                tree_sitter_javascript::HIGHLIGHT_QUERY,
                tree_sitter_typescript::HIGHLIGHTS_QUERY,
            );
            // The bundled TS locals query has only parameter definitions; the
            // overlay adds the scopes and reference capture it lacks so body
            // references colour instantly.
            let locals = format!(
                "{}\n{}",
                tree_sitter_typescript::LOCALS_QUERY,
                TS_LOCALS_OVERLAY_QUERY,
            );
            LangQueries {
                language: tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
                name: "typescript",
                highlights: Cow::Owned(combined),
                injections: "",
                locals: Cow::Owned(locals),
            }
        }
        LangKind::Tsx => {
            // Same fix as TypeScript above (JS query prepended for
            // @function / @property / etc.), plus a JSX overlay
            // appended LAST so its (jsx_attribute (property_identifier)
            // @attribute) capture wins over the JS query's broad
            // (property_identifier) @property capture under
            // tree-sitter-highlight's last-match-wins rule.
            let combined = format!(
                "{}\n{}\n{}",
                tree_sitter_javascript::HIGHLIGHT_QUERY,
                tree_sitter_typescript::HIGHLIGHTS_QUERY,
                TSX_JSX_OVERLAY_QUERY,
            );
            // Same locals overlay as TypeScript: bundled param definitions
            // plus the scopes and reference capture they lack.
            let locals = format!(
                "{}\n{}",
                tree_sitter_typescript::LOCALS_QUERY,
                TS_LOCALS_OVERLAY_QUERY,
            );
            LangQueries {
                language: tree_sitter_typescript::LANGUAGE_TSX.into(),
                name: "tsx",
                highlights: Cow::Owned(combined),
                injections: "",
                locals: Cow::Owned(locals),
            }
        }
        LangKind::Json => LangQueries {
            language: tree_sitter_json::LANGUAGE.into(),
            name: "json",
            highlights: Cow::Borrowed(tree_sitter_json::HIGHLIGHTS_QUERY),
            injections: "",
            locals: Cow::Borrowed(""),
        },
        LangKind::Xml => LangQueries {
            language: tree_sitter_xml::LANGUAGE_XML.into(),
            name: "xml",
            highlights: Cow::Borrowed(tree_sitter_xml::XML_HIGHLIGHT_QUERY),
            injections: "",
            locals: Cow::Borrowed(""),
        },
        LangKind::Toml => LangQueries {
            language: tree_sitter_toml_ng::LANGUAGE.into(),
            name: "toml",
            highlights: Cow::Borrowed(tree_sitter_toml_ng::HIGHLIGHTS_QUERY),
            injections: "",
            locals: Cow::Borrowed(""),
        },
        LangKind::Yaml => LangQueries {
            language: tree_sitter_yaml::LANGUAGE.into(),
            name: "yaml",
            highlights: Cow::Borrowed(tree_sitter_yaml::HIGHLIGHTS_QUERY),
            injections: "",
            locals: Cow::Borrowed(""),
        },
        LangKind::Markdown => LangQueries {
            language: tree_sitter_md::LANGUAGE.into(),
            name: "markdown",
            highlights: Cow::Owned(format!(
                "{}\n{}",
                tree_sitter_md::HIGHLIGHT_QUERY_BLOCK,
                MARKDOWN_BLOCK_OVERLAY_QUERY,
            )),
            injections: MARKDOWN_BLOCK_INJECTION_QUERY,
            locals: Cow::Borrowed(""),
        },
        LangKind::Go => LangQueries {
            language: tree_sitter_go::LANGUAGE.into(),
            name: "go",
            highlights: Cow::Borrowed(tree_sitter_go::HIGHLIGHTS_QUERY),
            injections: "",
            locals: Cow::Borrowed(""),
        },
        LangKind::Html => LangQueries {
            language: tree_sitter_html::LANGUAGE.into(),
            name: "html",
            highlights: Cow::Borrowed(tree_sitter_html::HIGHLIGHTS_QUERY),
            injections: HTML_INJECTIONS_QUERY,
            locals: Cow::Borrowed(""),
        },
        LangKind::Vue | LangKind::Svelte | LangKind::Astro => LangQueries {
            language: tree_sitter_html::LANGUAGE.into(),
            name: "html",
            highlights: Cow::Borrowed(tree_sitter_html::HIGHLIGHTS_QUERY),
            injections: SFC_INJECTIONS_QUERY,
            locals: Cow::Borrowed(""),
        },
        LangKind::Css => LangQueries {
            language: tree_sitter_css::LANGUAGE.into(),
            name: "css",
            highlights: Cow::Borrowed(tree_sitter_css::HIGHLIGHTS_QUERY),
            injections: "",
            locals: Cow::Borrowed(""),
        },
        LangKind::Bash => LangQueries {
            language: tree_sitter_bash::LANGUAGE.into(),
            name: "bash",
            highlights: Cow::Borrowed(tree_sitter_bash::HIGHLIGHT_QUERY),
            injections: "",
            locals: Cow::Borrowed(""),
        },
        LangKind::C => LangQueries {
            language: tree_sitter_c::LANGUAGE.into(),
            name: "c",
            highlights: Cow::Owned(format!(
                "{}\n{C_CHAR_OVERLAY_QUERY}",
                tree_sitter_c::HIGHLIGHT_QUERY
            )),
            injections: "",
            locals: Cow::Borrowed(""),
        },
        LangKind::Cpp => {
            // tree-sitter-cpp's highlights.scm only adds C++'s captures on
            // top of C's: its tree-sitter.json lists C's query first, and
            // tree-sitter-highlight does not follow that, so on its own it
            // left comments, strings, `#include` and most keywords plain
            // (#1510). Concatenated by hand, as for TypeScript over JS.
            let combined = format!(
                "{}\n{}\n{C_CHAR_OVERLAY_QUERY}",
                tree_sitter_c::HIGHLIGHT_QUERY,
                tree_sitter_cpp::HIGHLIGHT_QUERY,
            );
            LangQueries {
                language: tree_sitter_cpp::LANGUAGE.into(),
                name: "cpp",
                highlights: Cow::Owned(combined),
                injections: "",
                locals: Cow::Borrowed(""),
            }
        }
        LangKind::Lua => LangQueries {
            language: tree_sitter_lua::LANGUAGE.into(),
            name: "lua",
            highlights: Cow::Owned(format!(
                "{}\n{}",
                tree_sitter_lua::HIGHLIGHTS_QUERY,
                LUA_OVERLAY_QUERY,
            )),
            injections: tree_sitter_lua::INJECTIONS_QUERY,
            locals: Cow::Borrowed(tree_sitter_lua::LOCALS_QUERY),
        },
        // Every capture in the bundled query is already one of
        // HIGHLIGHT_NAMES, so it needs no overlay.
        LangKind::Ql => LangQueries {
            language: tree_sitter_ql::LANGUAGE.into(),
            name: "ql",
            highlights: Cow::Borrowed(tree_sitter_ql::HIGHLIGHTS_QUERY),
            injections: "",
            locals: Cow::Borrowed(""),
        },
        LangKind::Dbscheme => LangQueries {
            language: tree_sitter_ql_dbscheme::LANGUAGE.into(),
            name: "ql_dbscheme",
            highlights: Cow::Borrowed(DBSCHEME_HIGHLIGHTS_QUERY),
            injections: "",
            locals: Cow::Borrowed(""),
        },
        LangKind::Java => LangQueries {
            language: tree_sitter_java::LANGUAGE.into(),
            name: "java",
            highlights: Cow::Borrowed(tree_sitter_java::HIGHLIGHTS_QUERY),
            injections: "",
            locals: Cow::Borrowed(""),
        },
        LangKind::Ruby => LangQueries {
            language: tree_sitter_ruby::LANGUAGE.into(),
            name: "ruby",
            highlights: Cow::Borrowed(tree_sitter_ruby::HIGHLIGHTS_QUERY),
            injections: "",
            locals: Cow::Borrowed(tree_sitter_ruby::LOCALS_QUERY),
        },
        LangKind::CSharp => LangQueries {
            language: tree_sitter_c_sharp::LANGUAGE.into(),
            name: "c_sharp",
            highlights: Cow::Borrowed(tree_sitter_c_sharp::HIGHLIGHTS_QUERY),
            injections: "",
            locals: Cow::Borrowed(""),
        },
        LangKind::Sql => LangQueries {
            language: tree_sitter_sequel::LANGUAGE.into(),
            name: "sql",
            highlights: Cow::Owned(standard_captures(tree_sitter_sequel::HIGHLIGHTS_QUERY)),
            injections: "",
            locals: Cow::Borrowed(""),
        },
        LangKind::Make => LangQueries {
            language: tree_sitter_make::LANGUAGE.into(),
            name: "make",
            highlights: Cow::Owned(standard_captures(tree_sitter_make::HIGHLIGHTS_QUERY)),
            injections: "",
            locals: Cow::Borrowed(""),
        },
        LangKind::Dockerfile => LangQueries {
            language: tree_sitter_containerfile::LANGUAGE.into(),
            name: "dockerfile",
            highlights: Cow::Owned(standard_captures(
                tree_sitter_containerfile::HIGHLIGHTS_QUERY,
            )),
            injections: "",
            locals: Cow::Borrowed(""),
        },
        LangKind::Php
        | LangKind::Kotlin
        | LangKind::Swift
        | LangKind::Dart
        | LangKind::Elixir
        | LangKind::Hcl
        | LangKind::GraphQl
        | LangKind::Protobuf
        | LangKind::Ini
        | LangKind::Haskell
        | LangKind::Zig
        | LangKind::R
        | LangKind::Custom(_) => return None,
    })
}

fn build_config(kind: LangKind) -> Option<HighlightConfiguration> {
    let q = lang_queries(kind)?;
    let mut cfg = HighlightConfiguration::new(
        q.language,
        q.name,
        q.highlights.as_ref(),
        q.injections,
        q.locals.as_ref(),
    )
    .ok()?;
    cfg.configure(HIGHLIGHT_NAMES);
    Some(cfg)
}

/// Compiled direct `tree_sitter::Query` for incremental AST highlighting
/// (locals + highlights concatenated in exact `tree-sitter-highlight` order).
struct IncrementalConfig {
    language: tree_sitter::Language,
    query: tree_sitter::Query,
    protected_query: tree_sitter::Query,
    protected_query_has_patterns: bool,
    highlights_pattern_index: usize,
    highlight_indices: Vec<Option<u8>>,
    is_protected_highlight: [bool; HIGHLIGHT_NAMES.len() + 1],
    protected_capture_is_protected: Vec<bool>,
    non_local_variable_patterns: Vec<bool>,
    local_scope_capture_index: Option<u32>,
    local_def_capture_index: Option<u32>,
    local_def_value_capture_index: Option<u32>,
    local_ref_capture_index: Option<u32>,
    has_locals: bool,
}

fn resolve_highlight_index(cap_name: &str) -> Option<u8> {
    // Match `HighlightConfiguration::configure`: longest dot-prefix in
    // `HIGHLIGHT_NAMES` (e.g. `function.method.builtin` -> `function.method`).
    let mut best: Option<(usize, u8)> = None;
    for (hi, &recognized) in HIGHLIGHT_NAMES.iter().enumerate() {
        if cap_name == recognized
            || cap_name
                .strip_prefix(recognized)
                .is_some_and(|rest| rest.starts_with('.'))
        {
            let score = recognized.len();
            if best.is_none_or(|(b, _)| score > b) {
                best = Some((score, hi as u8));
            }
        }
    }
    best.map(|(_, hi)| hi)
}

static INCREMENTAL_CONFIGS: OnceLock<Mutex<HashMap<LangKind, &'static IncrementalConfig>>> =
    OnceLock::new();

fn shared_incremental_config(kind: LangKind) -> Option<&'static IncrementalConfig> {
    if !supports_incremental(kind) {
        return None;
    }
    let cache = INCREMENTAL_CONFIGS.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(cfg) = cache.lock().unwrap().get(&kind) {
        return Some(cfg);
    }
    let built = build_incremental_config(kind)?;
    let mut guard = cache.lock().unwrap();
    Some(
        guard
            .entry(kind)
            .or_insert_with(|| Box::leak(Box::new(built))),
    )
}

fn build_incremental_config(kind: LangKind) -> Option<IncrementalConfig> {
    let q = lang_queries(kind)?;
    let has_locals = !q.locals.trim().is_empty();
    let mut combined = String::with_capacity(q.locals.len() + q.highlights.len() + 1);
    let locals_len = q.locals.len();
    combined.push_str(q.locals.as_ref());
    if !combined.is_empty() && !combined.ends_with('\n') {
        combined.push('\n');
    }
    let highlights_offset = combined.len();
    combined.push_str(q.highlights.as_ref());
    let query = tree_sitter::Query::new(&q.language, &combined).ok()?;
    let mut highlights_pattern_index = 0usize;
    if locals_len > 0 {
        for i in 0..query.pattern_count() {
            if query.start_byte_for_pattern(i) < highlights_offset {
                highlights_pattern_index = i + 1;
            }
        }
    }
    let non_local_variable_patterns = (0..query.pattern_count())
        .map(|i| {
            query
                .property_predicates(i)
                .iter()
                .any(|(prop, positive)| !*positive && prop.key.as_ref() == "local")
        })
        .collect();
    let mut is_protected_highlight = [false; HIGHLIGHT_NAMES.len() + 1];
    for (i, &name) in HIGHLIGHT_NAMES.iter().enumerate() {
        is_protected_highlight[i] = name.starts_with("string") || name.starts_with("comment");
    }
    let mut local_scope_capture_index = None;
    let mut local_def_capture_index = None;
    let mut local_def_value_capture_index = None;
    let mut local_ref_capture_index = None;
    let mut highlight_indices = Vec::with_capacity(query.capture_names().len());
    for (i, &cap_name) in query.capture_names().iter().enumerate() {
        match cap_name {
            "local.scope" => local_scope_capture_index = Some(i as u32),
            "local.definition" => local_def_capture_index = Some(i as u32),
            "local.definition-value" => local_def_value_capture_index = Some(i as u32),
            "local.reference" => local_ref_capture_index = Some(i as u32),
            _ => {}
        }
        highlight_indices.push(resolve_highlight_index(cap_name));
    }
    // Pre-compile a highlights-only query with all non-protected patterns
    // disabled so windowed large-file passes can collect document-wide
    // string/comment candidates without matching identifiers or punctuation.
    let mut protected_query = tree_sitter::Query::new(&q.language, q.highlights.as_ref()).ok()?;
    let protected_capture_is_protected: Vec<bool> = protected_query
        .capture_names()
        .iter()
        .map(|&cap_name| {
            resolve_highlight_index(cap_name).is_some_and(|hi| is_protected_highlight[hi as usize])
        })
        .collect();
    let mut protected_query_has_patterns = false;
    for p in 0..protected_query.pattern_count() {
        let has_prot = protected_query
            .capture_quantifiers(p)
            .iter()
            .enumerate()
            .any(|(ci, q)| {
                !matches!(q, tree_sitter::CaptureQuantifier::Zero)
                    && protected_capture_is_protected
                        .get(ci)
                        .copied()
                        .unwrap_or(false)
            });
        if has_prot {
            protected_query_has_patterns = true;
        } else {
            protected_query.disable_pattern(p);
        }
    }
    Some(IncrementalConfig {
        language: q.language,
        query,
        protected_query,
        protected_query_has_patterns,
        highlights_pattern_index,
        highlight_indices,
        is_protected_highlight,
        protected_capture_is_protected,
        non_local_variable_patterns,
        local_scope_capture_index,
        local_def_capture_index,
        local_def_value_capture_index,
        local_ref_capture_index,
        has_locals,
    })
}

/// Precomputed style table indexed by `HIGHLIGHT_NAMES` position (plus default
/// at index `HIGHLIGHT_NAMES.len()`), replacing per-token string matching with
/// a single array lookup.
struct PaletteLut {
    styles: [Style; HIGHLIGHT_NAMES.len() + 1],
    is_protected: [bool; HIGHLIGHT_NAMES.len() + 1],
    is_comment: [bool; HIGHLIGHT_NAMES.len() + 1],
    is_light: bool,
}

impl PaletteLut {
    fn from_palette(palette: &SyntaxPalette) -> Self {
        let mut styles = [Style::default(); HIGHLIGHT_NAMES.len() + 1];
        let mut is_protected = [false; HIGHLIGHT_NAMES.len() + 1];
        let mut is_comment = [false; HIGHLIGHT_NAMES.len() + 1];
        for (i, &name) in HIGHLIGHT_NAMES.iter().enumerate() {
            styles[i] = palette_style_for_name(palette, name);
            is_protected[i] = name.starts_with("string") || name.starts_with("comment");
            is_comment[i] = name.starts_with("comment");
        }
        styles[HIGHLIGHT_NAMES.len()] = palette_style_for_name(palette, "");
        Self {
            styles,
            is_protected,
            is_comment,
            is_light: palette_is_light(palette),
        }
    }
}

/// Compute the byte-level `(row, col)` `tree_sitter::Point` at `offset` in
/// `bytes` using SIMD `memchr` newline scans.
fn byte_point(bytes: &[u8], offset: usize) -> tree_sitter::Point {
    let prefix = &bytes[..offset];
    let mut row = 0usize;
    let mut last_nl = None;
    for pos in memchr::memchr_iter(b'\n', prefix) {
        row += 1;
        last_nl = Some(pos);
    }
    let col = match last_nl {
        Some(pos) => offset - (pos + 1),
        None => offset,
    };
    tree_sitter::Point::new(row, col)
}

/// Advance `start` point across `slice` using SIMD `memchr` newline scans.
fn advance_point(start: tree_sitter::Point, slice: &[u8]) -> tree_sitter::Point {
    let mut row = start.row;
    let mut last_nl = None;
    for pos in memchr::memchr_iter(b'\n', slice) {
        row += 1;
        last_nl = Some(pos);
    }
    let col = match last_nl {
        Some(pos) => slice.len() - (pos + 1),
        None => start.column + slice.len(),
    };
    tree_sitter::Point::new(row, col)
}

/// Compute the minimal `tree_sitter::InputEdit` transforming `old` into `new`
/// from their common prefix and suffix. Returns `None` when `old == new`.
pub fn compute_input_edit(old: &[u8], new: &[u8]) -> Option<tree_sitter::InputEdit> {
    let min_len = old.len().min(new.len());
    // Fast word-sized prefix scan before narrowing to exact byte offset.
    let mut prefix = 0usize;
    while prefix + 64 <= min_len && old[prefix..prefix + 64] == new[prefix..prefix + 64] {
        prefix += 64;
    }
    while prefix < min_len && old[prefix] == new[prefix] {
        prefix += 1;
    }
    if prefix == old.len() && prefix == new.len() {
        return None;
    }
    // Keep `prefix` on a UTF-8 char boundary in both `old` and `new` so
    // multibyte edits stay clean without indexing past EOF on appends/truncations.
    while prefix > 0
        && ((prefix < old.len() && (old[prefix] & 0xC0) == 0x80)
            || (prefix < new.len() && (new[prefix] & 0xC0) == 0x80))
    {
        prefix -= 1;
    }
    let max_suffix = (old.len() - prefix).min(new.len() - prefix);
    let mut suffix = 0usize;
    while suffix + 64 <= max_suffix
        && old[old.len() - suffix - 64..old.len() - suffix]
            == new[new.len() - suffix - 64..new.len() - suffix]
    {
        suffix += 64;
    }
    while suffix < max_suffix && old[old.len() - 1 - suffix] == new[new.len() - 1 - suffix] {
        suffix += 1;
    }
    let mut old_end = old.len() - suffix;
    let mut new_end = new.len() - suffix;
    while (old_end < old.len() && (old[old_end] & 0xC0) == 0x80)
        || (new_end < new.len() && (new[new_end] & 0xC0) == 0x80)
    {
        if old_end < old.len() {
            old_end += 1;
        }
        if new_end < new.len() {
            new_end += 1;
        }
    }
    let start_position = byte_point(old, prefix);
    let old_end_position = advance_point(start_position, &old[prefix..old_end]);
    let new_end_position = advance_point(start_position, &new[prefix..new_end]);
    Some(tree_sitter::InputEdit {
        start_byte: prefix,
        old_end_byte: old_end,
        new_end_byte: new_end,
        start_position,
        old_end_position,
        new_end_position,
    })
}

/// Parse `text` with `kind`'s grammar, incrementally reusing `prev` (`(old_tree,
/// old_text)`) via `Tree::edit` whenever supplied. Aborts promptly and returns
/// `None` if `cancel` is set to non-zero.
pub fn parse_tree_incremental(
    kind: LangKind,
    text: &[u8],
    prev: Option<(&tree_sitter::Tree, &[u8])>,
    cancel: Option<&std::sync::atomic::AtomicUsize>,
) -> Option<tree_sitter::Tree> {
    let cfg = shared_incremental_config(kind)?;
    if let Some((old_tree, old_text)) = prev
        && old_text == text
    {
        return Some(old_tree.clone());
    }
    let mut parser = tree_sitter::Parser::new();
    parser.set_language(&cfg.language).ok()?;
    let edited_old = prev.map(|(old_tree, old_text)| {
        let mut cloned = old_tree.clone();
        if let Some(edit) = compute_input_edit(old_text, text) {
            cloned.edit(&edit);
        }
        cloned
    });
    let mut opts = tree_sitter::ParseOptions::new();
    let mut cb = |_state: &tree_sitter::ParseState| {
        if cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed) != 0) {
            std::ops::ControlFlow::Break(())
        } else {
            std::ops::ControlFlow::Continue(())
        }
    };
    if cancel.is_some() {
        opts = opts.progress_callback(&mut cb);
    }
    let mut slice_cb = |byte_offset: usize, _position: tree_sitter::Point| -> &[u8] {
        text.get(byte_offset..).unwrap_or(&[])
    };
    parser.parse_with_options(&mut slice_cb, edited_old.as_ref(), Some(opts))
}

/// Find the enclosing top-level AST child containing `byte_offset` so
/// viewport-scoped queries with `locals` still see parameter/local definitions
/// from the start of the enclosing function/impl/class.
fn enclosing_scope_start(tree: &tree_sitter::Tree, byte_offset: usize) -> usize {
    let root = tree.root_node();
    let Some(mut node) = root.descendant_for_byte_range(byte_offset, byte_offset) else {
        return byte_offset;
    };
    while let Some(parent) = node.parent() {
        if parent.id() == root.id() {
            break;
        }
        node = parent;
    }
    node.start_byte().min(byte_offset)
}

/// Optional byte range limiting tree-sitter query execution and span
/// allocation to a viewport slice; document-wide string/comment protection is
/// extracted separately via [`protected_ranges_for_tree`].
pub enum HighlightWindow {
    Viewport(std::ops::Range<usize>),
}

/// Highlight `text` from an already-parsed `tree` with an optional span window.
pub fn highlight_tree_with_protected(
    kind: LangKind,
    tree: &tree_sitter::Tree,
    text: &[u8],
    line_starts: &[usize],
    byte_window: Option<HighlightWindow>,
    cancel: Option<&std::sync::atomic::AtomicUsize>,
) -> Option<HighlightWithProtected> {
    let palette = *SYNTAX.read().unwrap();
    #[cfg(any(test, feature = "test-hooks"))]
    let palette = thread_syntax_palette().unwrap_or(palette);
    highlight_tree_with_palette_cancel(kind, tree, text, line_starts, &palette, byte_window, cancel)
}

/// Extract document-wide protected (string/comment) byte ranges from an
/// already-parsed `tree` without allocating per-line `HiSpan`s.
///
/// Uses a two-stage query: a pre-filtered string/comment-only query locates
/// candidate ranges across the whole AST, and the full highlights query
/// refines only those candidate ranges so innermost non-protected captures
/// (such as template-string interpolations or JSON property keys) match
/// full-file [`highlight_tree_with_protected`] byte for byte.
pub fn protected_ranges_for_tree(
    kind: LangKind,
    tree: &tree_sitter::Tree,
    text: &[u8],
    cancel: Option<&std::sync::atomic::AtomicUsize>,
) -> Option<Vec<(usize, usize)>> {
    use streaming_iterator::StreamingIterator;

    let Some(cfg) = shared_incremental_config(kind) else {
        return Some(Vec::new());
    };
    if !cfg.protected_query_has_patterns {
        return Some(Vec::new());
    }
    let mut candidates: Vec<(usize, usize)> = Vec::new();
    let mut cursor = tree_sitter::QueryCursor::new();
    let mut seen = 0usize;
    {
        let mut captures = cursor.captures(&cfg.protected_query, tree.root_node(), text);
        while let Some((m, cap_idx)) = captures.next() {
            seen += 1;
            if seen & 0xFF == 0
                && cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed) != 0)
            {
                return None;
            }
            let cap = m.captures[*cap_idx];
            if !cfg.protected_capture_is_protected[cap.index as usize] {
                continue;
            }
            let r = cap.node.byte_range();
            if r.is_empty() {
                continue;
            }
            match candidates.last_mut() {
                Some(last) if last.1 >= r.start => last.1 = last.1.max(r.end),
                _ => candidates.push((r.start, r.end)),
            }
        }
    }
    if candidates.is_empty() {
        return Some(Vec::new());
    }

    let mut protected: Vec<(usize, usize)> = Vec::with_capacity(candidates.len());
    let mut hi_stack: Vec<(usize, bool)> = Vec::new();
    for (cs, ce) in candidates {
        if cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed) != 0) {
            return None;
        }
        cursor.set_byte_range(cs..ce);
        hi_stack.clear();
        let mut pos = cs;
        let mut cur_node_id: Option<usize> = None;
        let mut cur_node_range: std::ops::Range<usize> = 0..0;
        let mut cur_highlight: Option<u8> = None;

        let emit_prot = |s: usize, e: usize, is_prot: bool, out: &mut Vec<(usize, usize)>| {
            if !is_prot {
                return;
            }
            let a = s.max(cs);
            let b = e.min(ce);
            if a >= b {
                return;
            }
            match out.last_mut() {
                Some(last) if last.1 >= a => last.1 = last.1.max(b),
                _ => out.push((a, b)),
            }
        };

        let flush_prot_node = |node_range: std::ops::Range<usize>,
                               resolved: Option<u8>,
                               hi_stack: &mut Vec<(usize, bool)>,
                               pos: &mut usize,
                               out: &mut Vec<(usize, usize)>| {
            let Some(hi) = resolved else {
                return;
            };
            if node_range.is_empty() || node_range.end <= *pos || node_range.start >= ce {
                return;
            }
            let is_prot = cfg.is_protected_highlight[hi as usize];
            let start = node_range.start.max(*pos);
            while let Some(&(top_end, top_prot)) = hi_stack.last() {
                if top_end <= start {
                    if top_end > *pos {
                        emit_prot(*pos, top_end, top_prot, out);
                        *pos = top_end;
                    }
                    hi_stack.pop();
                } else {
                    break;
                }
            }
            if start > *pos {
                let active = hi_stack.last().is_some_and(|&(_, p)| p);
                emit_prot(*pos, start, active, out);
                *pos = start;
            }
            if node_range.end > *pos {
                hi_stack.push((node_range.end, is_prot));
            }
        };

        let mut captures = cursor.captures(&cfg.query, tree.root_node(), text);
        while let Some((m, cap_idx)) = captures.next() {
            if m.pattern_index < cfg.highlights_pattern_index {
                continue;
            }
            let cap = m.captures[*cap_idx];
            let node = cap.node;
            let nid = node.id();
            if cur_node_id != Some(nid) {
                if cur_node_id.is_some() {
                    flush_prot_node(
                        cur_node_range.clone(),
                        cur_highlight,
                        &mut hi_stack,
                        &mut pos,
                        &mut protected,
                    );
                }
                cur_node_id = Some(nid);
                cur_node_range = node.byte_range();
            }
            cur_highlight = cfg.highlight_indices[cap.index as usize];
        }
        if cur_node_id.is_some() {
            flush_prot_node(
                cur_node_range,
                cur_highlight,
                &mut hi_stack,
                &mut pos,
                &mut protected,
            );
        }
        while let Some((top_end, top_prot)) = hi_stack.pop() {
            let clamped = top_end.min(ce);
            if clamped > pos {
                emit_prot(pos, clamped, top_prot, &mut protected);
                pos = clamped;
            }
        }
    }
    Some(protected)
}

fn highlight_tree_with_palette_cancel(
    kind: LangKind,
    tree: &tree_sitter::Tree,
    text: &[u8],
    line_starts: &[usize],
    palette: &SyntaxPalette,
    byte_window: Option<HighlightWindow>,
    cancel: Option<&std::sync::atomic::AtomicUsize>,
) -> Option<HighlightWithProtected> {
    let mut per_line: Vec<Vec<HiSpan>> = vec![Vec::new(); line_starts.len()];
    let mut protected: Vec<(usize, usize)> = Vec::new();
    let lut = PaletteLut::from_palette(palette);
    let mut cursor_line = match &byte_window {
        Some(HighlightWindow::Viewport(win)) => line_starts
            .partition_point(|&at| at <= win.start.min(text.len()))
            .saturating_sub(1),
        None => 0,
    };
    walk_tree(kind, tree, text, byte_window, cancel, |start, end, hi| {
        let idx = hi as usize;
        if lut.is_protected[idx] {
            match protected.last_mut() {
                Some(last) if last.1 >= start => last.1 = last.1.max(end),
                _ => protected.push((start, end)),
            }
        }
        let style = lut.styles[idx];
        let mut put = |start, end, style| {
            project_range(
                start,
                end,
                style,
                line_starts,
                &mut cursor_line,
                &mut per_line,
            );
        };
        if lut.is_comment[idx] {
            for (ks, ke, st) in comment_keyword_spans(text, start, end, style, lut.is_light) {
                put(ks, ke, st);
            }
        } else {
            put(start, end, style);
        }
    })?;
    Some((per_line, protected))
}

/// Say what each part of `text` is, from the first to the last: `emit` gets its
/// bytes and the index of its name in [`HIGHLIGHT_NAMES`], or one past the last
/// for what no query names. `None` once `cancel` is set.
fn walk_tree<'a>(
    kind: LangKind,
    tree: &tree_sitter::Tree,
    text: &'a [u8],
    byte_window: Option<HighlightWindow>,
    cancel: Option<&std::sync::atomic::AtomicUsize>,
    mut emit: impl FnMut(usize, usize, u8),
) -> Option<()> {
    use streaming_iterator::StreamingIterator;

    let Some(cfg) = shared_incremental_config(kind) else {
        return Some(());
    };
    let default_idx = HIGHLIGHT_NAMES.len() as u8;

    let (emit_start, emit_end, query_start) = match byte_window {
        Some(HighlightWindow::Viewport(win)) => {
            let s = win.start.min(text.len());
            let e = win.end.min(text.len()).max(s);
            let qs = if cfg.has_locals {
                enclosing_scope_start(tree, s)
            } else {
                s
            };
            (s, e, qs)
        }
        None => (0usize, text.len(), 0usize),
    };

    let mut cursor = tree_sitter::QueryCursor::new();
    if query_start > 0 || emit_end < text.len() {
        cursor.set_byte_range(query_start..emit_end);
    }

    struct LocalDef<'a> {
        name: &'a str,
        value_end: usize,
        highlight: Option<u8>,
    }
    struct LocalScope<'a> {
        inherits: bool,
        end: usize,
        defs: Vec<LocalDef<'a>>,
    }

    let mut scope_stack: Vec<LocalScope<'a>> = vec![LocalScope {
        inherits: false,
        end: usize::MAX,
        defs: Vec::new(),
    }];
    // Active nested highlight stack: `(end_byte, highlight_index)`.
    let mut hi_stack: Vec<(usize, u8)> = Vec::new();
    let mut pos = query_start;

    let mut emit_source = |s: usize, e: usize, hi: u8| {
        let (start, end) = (s.max(emit_start), e.min(emit_end));
        if start < end {
            emit(start, end, hi);
        }
    };

    struct NodeCapture {
        pattern_index: usize,
        capture_index: u32,
        scope_inherits: bool,
        def_value_end: usize,
    }

    let mut flush_node = |node_range: std::ops::Range<usize>,
                          node_caps: &[NodeCapture],
                          scope_stack: &mut Vec<LocalScope<'a>>,
                          hi_stack: &mut Vec<(usize, u8)>,
                          pos: &mut usize| {
        if node_caps.is_empty() || node_range.is_empty() {
            return;
        }
        while scope_stack.last().is_some_and(|s| node_range.start > s.end) {
            scope_stack.pop();
        }
        let mut reference_highlight: Option<u8> = None;
        let mut def_slot: Option<(usize, usize)> = None;
        let mut has_highlight_cap = false;
        let mut current_highlight: Option<u8> = None;

        for nc in node_caps {
            if nc.pattern_index < cfg.highlights_pattern_index {
                if Some(nc.capture_index) == cfg.local_scope_capture_index {
                    def_slot = None;
                    scope_stack.push(LocalScope {
                        inherits: nc.scope_inherits,
                        end: node_range.end,
                        defs: Vec::new(),
                    });
                } else if Some(nc.capture_index) == cfg.local_def_capture_index {
                    reference_highlight = None;
                    def_slot = None;
                    if let Ok(name) = std::str::from_utf8(&text[node_range.clone()]) {
                        let scope_idx = scope_stack.len() - 1;
                        let scope = &mut scope_stack[scope_idx];
                        let def_idx = scope.defs.len();
                        scope.defs.push(LocalDef {
                            name,
                            value_end: nc.def_value_end,
                            highlight: None,
                        });
                        def_slot = Some((scope_idx, def_idx));
                    }
                } else if Some(nc.capture_index) == cfg.local_ref_capture_index
                    && def_slot.is_none()
                    && let Ok(name) = std::str::from_utf8(&text[node_range.clone()])
                {
                    for scope in scope_stack.iter().rev() {
                        if let Some(hi) = scope.defs.iter().rev().find_map(|def| {
                            if def.name == name && node_range.start >= def.value_end {
                                Some(def.highlight)
                            } else {
                                None
                            }
                        }) {
                            reference_highlight = hi;
                            break;
                        }
                        if !scope.inherits {
                            break;
                        }
                    }
                }
            } else {
                if has_highlight_cap
                    && (def_slot.is_some() || reference_highlight.is_some())
                    && cfg.non_local_variable_patterns[nc.pattern_index]
                {
                    continue;
                }
                has_highlight_cap = true;
                current_highlight = cfg.highlight_indices[nc.capture_index as usize];
            }
        }

        if !has_highlight_cap {
            return;
        }
        if let Some((si, di)) = def_slot {
            scope_stack[si].defs[di].highlight = current_highlight;
        }
        let Some(resolved) = reference_highlight.or(current_highlight) else {
            return;
        };

        // Close any active highlight spans that end at or before this node.
        let start = node_range.start.max(*pos);
        while let Some(&(top_end, top_hi)) = hi_stack.last() {
            if top_end <= start {
                if top_end > *pos {
                    emit_source(*pos, top_end, top_hi);
                    *pos = top_end;
                }
                hi_stack.pop();
            } else {
                break;
            }
        }
        if start > *pos {
            let active = hi_stack.last().map_or(default_idx, |&(_, h)| h);
            emit_source(*pos, start, active);
            *pos = start;
        }
        if node_range.end > *pos {
            hi_stack.push((node_range.end, resolved));
        }
    };

    let mut cur_node_id: Option<usize> = None;
    let mut cur_node_range: std::ops::Range<usize> = 0..0;
    let mut cur_caps: Vec<NodeCapture> = Vec::with_capacity(4);
    let mut seen_captures = 0usize;

    let mut captures = cursor.captures(&cfg.query, tree.root_node(), text);
    while let Some((m, cap_idx)) = captures.next() {
        seen_captures += 1;
        if seen_captures & 0xFF == 0
            && cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed) != 0)
        {
            return None;
        }
        let cap = m.captures[*cap_idx];
        let node = cap.node;
        let nid = node.id();
        if cur_node_id != Some(nid) {
            if cur_node_id.is_some() {
                flush_node(
                    cur_node_range.clone(),
                    &cur_caps,
                    &mut scope_stack,
                    &mut hi_stack,
                    &mut pos,
                );
                cur_caps.clear();
            }
            cur_node_id = Some(nid);
            cur_node_range = node.byte_range();
        }
        let mut scope_inherits = true;
        let mut def_value_end = 0usize;
        if m.pattern_index < cfg.highlights_pattern_index {
            if Some(cap.index) == cfg.local_scope_capture_index {
                for prop in cfg.query.property_settings(m.pattern_index) {
                    if prop.key.as_ref() == "local.scope-inherits" {
                        scope_inherits = prop.value.as_ref().is_none_or(|r| r.as_ref() == "true");
                    }
                }
            } else if Some(cap.index) == cfg.local_def_capture_index {
                for other in m.captures {
                    if Some(other.index) == cfg.local_def_value_capture_index {
                        def_value_end = other.node.byte_range().end;
                    }
                }
            }
        }
        cur_caps.push(NodeCapture {
            pattern_index: m.pattern_index,
            capture_index: cap.index,
            scope_inherits,
            def_value_end,
        });
    }
    if cur_node_id.is_some() {
        flush_node(
            cur_node_range,
            &cur_caps,
            &mut scope_stack,
            &mut hi_stack,
            &mut pos,
        );
    }

    // Drain any remaining nested spans and trailing uncaptured text up to `emit_end`.
    while let Some((top_end, top_hi)) = hi_stack.pop() {
        let clamped = top_end.min(emit_end);
        if clamped > pos {
            emit_source(pos, clamped, top_hi);
            pos = clamped;
        }
    }
    if emit_end > pos {
        emit_source(pos, emit_end, default_idx);
    }
    Some(())
}

/// One styled byte-range inside a line.
///
/// The offsets are `u32` (#1707): an open file keeps a span per token, the
/// largest thing it holds, and `usize` offsets made each 32 bytes rather
/// than 24. Nothing is lost: tree-sitter's own offsets are `u32`, and the
/// editor refuses files past `MAX_FILE_BYTES`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HiSpan {
    pub start: u32,
    pub end: u32,
    pub style: Style,
}

impl HiSpan {
    /// A span over the line's bytes `start..end`.
    pub fn new(start: usize, end: usize, style: Style) -> Self {
        let narrow = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        Self {
            start: narrow(start),
            end: narrow(end),
            style,
        }
    }

    /// The line's bytes this span covers.
    pub fn range(&self) -> std::ops::Range<usize> {
        self.start as usize..self.end as usize
    }

    /// This span cut off at byte `len`, or `None` when it starts there or
    /// later.
    pub fn clipped(mut self, len: usize) -> Option<Self> {
        if self.range().start >= len {
            return None;
        }
        self.end = self.end.min(u32::try_from(len).unwrap_or(u32::MAX));
        Some(self)
    }
}

// One built `HighlightConfiguration` per language, shared process-wide by every
// editor on every thread. Compiling the (overlay-augmented) tree-sitter queries
// costs tens of milliseconds; without sharing, each new tab rebuilt them on its
// first highlight, blocking the first paint. The cache is process-wide (not
// thread-local) so a background prewarm thread can build the configs while the
// UI paints, and the UI thread then reads the finished build straight out of
// the cache. The config is immutable after `build_config` calls `configure` and
// lives for the rest of the process, so it is leaked to `&'static` once per
// language (a bounded, one-time cost): an injection callback has to hand
// tree-sitter a borrow that outlives the highlight pass, which a cached `Arc`
// cannot.
static SHARED_CONFIGS: OnceLock<Mutex<HashMap<LangKind, &'static HighlightConfiguration>>> =
    OnceLock::new();

/// Build once per process and return the shared highlight configuration for
/// `kind`, or `None` if the language has no tree-sitter config. The expensive
/// `build_config` runs outside the lock so a UI-thread highlight never blocks
/// behind the background prewarm; if two threads race, the double-check keeps
/// the first build and drops the loser's, so only one is ever leaked.
fn shared_config(kind: LangKind) -> Option<&'static HighlightConfiguration> {
    let cache = SHARED_CONFIGS.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(cfg) = cache.lock().unwrap().get(&kind) {
        return Some(cfg);
    }
    let built = build_config(kind)?;
    let mut guard = cache.lock().unwrap();
    Some(
        guard
            .entry(kind)
            .or_insert_with(|| Box::leak(Box::new(built))),
    )
}

/// tree-sitter-md's inline grammar (emphasis, code spans, links), which the
/// block grammar injects into every paragraph, heading and table cell as
/// `markdown_inline`. Not a [`LangKind`]: no file is ever inline Markdown on
/// its own. Built once per process, like [`shared_config`].
fn markdown_inline_config() -> Option<&'static HighlightConfiguration> {
    static INLINE: OnceLock<Option<&'static HighlightConfiguration>> = OnceLock::new();
    *INLINE.get_or_init(|| {
        let highlights = format!(
            "{}\n{}",
            tree_sitter_md::HIGHLIGHT_QUERY_INLINE,
            MARKDOWN_INLINE_OVERLAY_QUERY,
        );
        let mut cfg = HighlightConfiguration::new(
            tree_sitter_md::INLINE_LANGUAGE.into(),
            "markdown_inline",
            &highlights,
            tree_sitter_md::INJECTION_QUERY_INLINE,
            "",
        )
        .ok()?;
        cfg.configure(HIGHLIGHT_NAMES);
        Some(&*Box::leak(Box::new(cfg)))
    })
}

/// The configuration a Markdown injection names: the inline grammar for
/// `markdown_inline`, else a fenced block's language (`rust`, `py`, ...),
/// front matter's `yaml` / `toml`, or an HTML block's `html`. An unknown name
/// (`latex`, a fence tag croft has no grammar for) stays uninjected, so the
/// block keeps its literal colour.
fn markdown_injection(name: &str) -> Option<&'static HighlightConfiguration> {
    if name == "markdown_inline" {
        return markdown_inline_config();
    }
    shared_config(lang_for_fence(name)?)
}

/// The languages an HTML file embeds (#1649), and only those: the injected
/// JavaScript names a tagged template's language after its tag, and
/// `html\`...\`` inside a script must not start another HTML layer.
fn html_injection(name: &str) -> Option<&'static HighlightConfiguration> {
    shared_config(match name {
        "javascript" => LangKind::JavaScript,
        "css" => LangKind::Css,
        "json" => LangKind::Json,
        _ => return None,
    })
}

/// The languages a Vue or Svelte component embeds (#1632).
fn sfc_injection(name: &str) -> Option<&'static HighlightConfiguration> {
    shared_config(match name {
        "javascript" => LangKind::JavaScript,
        "typescript" => LangKind::TypeScript,
        "tsx" => LangKind::Tsx,
        "css" => LangKind::Css,
        _ => return None,
    })
}

/// Pre-build the tree-sitter highlight configurations so the first file open
/// does not pay the query-compilation cost on the paint path. Safe to call from
/// any thread (the cache is process-wide); call once at startup off the UI
/// thread. Idempotent.
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
pub fn prewarm_configs() {
    for kind in [
        LangKind::Rust,
        LangKind::Python,
        LangKind::TypeScript,
        LangKind::Tsx,
        LangKind::JavaScript,
    ] {
        if supports_incremental(kind) {
            let _ = shared_incremental_config(kind);
        } else {
            let _ = shared_config(kind);
        }
    }
}

/// Workspace-scoped variant of [`prewarm_configs`]: compiles the opened file's
/// grammar first, then only the languages evidenced by top-level workspace
/// manifest files (falling back to Rust/Python/TypeScript when none match).
pub fn prewarm_configs_for_workspace(root: &std::path::Path, open_file: Option<&std::path::Path>) {
    let mut kinds: Vec<LangKind> = Vec::with_capacity(6);
    fn push_unique(kinds: &mut Vec<LangKind>, k: LangKind) {
        if !kinds.contains(&k) {
            kinds.push(k);
        }
    }
    if let Some(p) = open_file
        && let Some(k) = lang_for_path(p)
    {
        push_unique(&mut kinds, k);
    }
    if root.join("Cargo.toml").exists() {
        push_unique(&mut kinds, LangKind::Rust);
        push_unique(&mut kinds, LangKind::Toml);
    }
    if root.join("package.json").exists() || root.join("tsconfig.json").exists() {
        push_unique(&mut kinds, LangKind::TypeScript);
        push_unique(&mut kinds, LangKind::Tsx);
        push_unique(&mut kinds, LangKind::JavaScript);
        push_unique(&mut kinds, LangKind::Json);
    }
    if root.join("pyproject.toml").exists()
        || root.join("requirements.txt").exists()
        || root.join("setup.py").exists()
    {
        push_unique(&mut kinds, LangKind::Python);
    }
    if root.join("go.mod").exists() {
        push_unique(&mut kinds, LangKind::Go);
    }
    if root.join("CMakeLists.txt").exists() || root.join("Makefile").exists() {
        push_unique(&mut kinds, LangKind::Cpp);
        push_unique(&mut kinds, LangKind::C);
    }
    if kinds.is_empty() {
        kinds.extend([LangKind::Rust, LangKind::Python, LangKind::TypeScript]);
    }
    for kind in kinds {
        if supports_incremental(kind) {
            let _ = shared_incremental_config(kind);
        } else {
            let _ = shared_config(kind);
        }
    }
}

pub struct LangRegistry {
    _private: (),
}

impl Default for LangRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl LangRegistry {
    pub fn new() -> Self {
        Self { _private: () }
    }

    /// Return the shared configuration for `kind`, building it once per process.
    /// Takes `&mut self` for call-site compatibility, but state lives in the
    /// process-wide `SHARED_CONFIGS` so all editors reuse one build.
    pub fn get(&mut self, kind: LangKind) -> Option<&'static HighlightConfiguration> {
        shared_config(kind)
    }
}

/// Highlight `text` and project the events onto per-line span lists.
/// `line_starts[i]` is the byte offset of the start of line i in `text`.
pub fn highlight_text(
    registry: &mut LangRegistry,
    kind: LangKind,
    text: &[u8],
    line_starts: &[usize],
) -> Vec<Vec<HiSpan>> {
    highlight_text_with_protected(registry, kind, text, line_starts).0
}

/// [`highlight_text`] plus the absolute byte ranges the grammar captured as
/// strings or comments, merged and ascending. Bracket-pair colorization skips
/// brackets inside them: a `{` in a string literal or a `)` in a comment is
/// prose, not structure. The innermost capture decides, so the code inside a
/// template-string interpolation still participates.
pub fn highlight_text_with_protected(
    registry: &mut LangRegistry,
    kind: LangKind,
    text: &[u8],
    line_starts: &[usize],
) -> (Vec<Vec<HiSpan>>, Vec<(usize, usize)>) {
    highlight_text_with_protected_cancel(registry, kind, text, line_starts, None)
        .unwrap_or_else(|| (vec![Vec::new(); line_starts.len()], Vec::new()))
}

/// Highlight spans per line together with protected (string/comment) byte ranges.
pub type HighlightWithProtected = (Vec<Vec<HiSpan>>, Vec<(usize, usize)>);

/// Like [`highlight_text_with_protected`], aborting early and returning `None`
/// if `cancel` is set to `true` while tree-sitter is parsing/highlighting.
pub fn highlight_text_with_protected_cancel(
    registry: &mut LangRegistry,
    kind: LangKind,
    text: &[u8],
    line_starts: &[usize],
    cancel: Option<&std::sync::atomic::AtomicUsize>,
) -> Option<HighlightWithProtected> {
    // Snapshot the palette once per pass: the write happens only on a theme
    // switch, and one read beats a lock round-trip per token.
    let palette = *SYNTAX.read().unwrap();
    #[cfg(any(test, feature = "test-hooks"))]
    let palette = thread_syntax_palette().unwrap_or(palette);
    highlight_text_with_palette_cancel(registry, kind, text, line_starts, &palette, cancel)
}

/// [`highlight_text`] against an explicit palette (pure in the palette — no
/// global read, so tests can pin any theme's colors hermetically).
#[cfg(test)]
fn highlight_text_with_palette(
    registry: &mut LangRegistry,
    kind: LangKind,
    text: &[u8],
    line_starts: &[usize],
    palette: &SyntaxPalette,
) -> HighlightWithProtected {
    highlight_text_with_palette_cancel(registry, kind, text, line_starts, palette, None)
        .unwrap_or_else(|| (vec![Vec::new(); line_starts.len()], Vec::new()))
}

fn highlight_text_with_palette_cancel(
    registry: &mut LangRegistry,
    kind: LangKind,
    text: &[u8],
    line_starts: &[usize],
    palette: &SyntaxPalette,
    cancel: Option<&std::sync::atomic::AtomicUsize>,
) -> Option<HighlightWithProtected> {
    if supports_incremental(kind) {
        let tree = parse_tree_incremental(kind, text, None, cancel)?;
        return highlight_tree_with_palette_cancel(
            kind,
            &tree,
            text,
            line_starts,
            palette,
            None,
            cancel,
        );
    }
    if kind == LangKind::Astro {
        return highlight_astro_with_palette(registry, text, line_starts, palette, cancel);
    }
    if let LangKind::Custom(id) = kind {
        if let Some(cfg) = grammars::custom_config(id) {
            return highlight_config_with_palette(&cfg, kind, text, line_starts, palette, cancel);
        }
        if let Some(decl) = grammars::custom_declarative_for_id(id) {
            return grammars::highlight_declarative(&decl, text, line_starts, palette, cancel);
        }
        return Some((vec![Vec::new(); line_starts.len()], Vec::new()));
    }
    if let Some(decl) = grammars::builtin_declarative(kind) {
        return grammars::highlight_declarative(decl, text, line_starts, palette, cancel);
    }
    let Some(cfg) = registry.get(kind) else {
        return Some((vec![Vec::new(); line_starts.len()], Vec::new()));
    };
    highlight_config_with_palette(cfg, kind, text, line_starts, palette, cancel)
}

/// Highlight an Astro component (#1632): optional `--- ... ---` TypeScript
/// frontmatter at the top of the file followed by HTML with `<script>`/`<style>`
/// injections.
fn highlight_astro_with_palette(
    registry: &mut LangRegistry,
    text: &[u8],
    line_starts: &[usize],
    palette: &SyntaxPalette,
    cancel: Option<&std::sync::atomic::AtomicUsize>,
) -> Option<HighlightWithProtected> {
    if line_starts.len() >= 2
        && astro_is_fence(text, line_starts, 0)
        && let Some(close_line) =
            (1..line_starts.len()).find(|&l| astro_is_fence(text, line_starts, l))
    {
        let mut per_line: Vec<Vec<HiSpan>> = vec![Vec::new(); line_starts.len()];
        let mut protected: Vec<(usize, usize)> = Vec::new();
        let mut cursor_line = 0;
        let fence_style = palette_style_for_name(palette, "punctuation.delimiter");

        // Opening `---` fence line.
        let open_end = line_end_byte(text, line_starts, 0);
        project_range(
            0,
            open_end,
            fence_style,
            line_starts,
            &mut cursor_line,
            &mut per_line,
        );

        // Frontmatter body (lines 1..close_line) highlighted as TypeScript.
        if close_line > 1 {
            let fm_start = line_starts[1];
            let fm_end = line_starts[close_line];
            let sub_starts: Vec<usize> = line_starts[1..close_line]
                .iter()
                .map(|s| s - fm_start)
                .collect();
            let (fm_lines, fm_prot) = highlight_text_with_palette_cancel(
                registry,
                LangKind::TypeScript,
                &text[fm_start..fm_end],
                &sub_starts,
                palette,
                cancel,
            )?;
            for (i, spans) in fm_lines.into_iter().enumerate() {
                per_line[1 + i] = spans;
            }
            for (s, e) in fm_prot {
                protected.push((s + fm_start, e + fm_start));
            }
        }

        // Closing `---` fence line.
        let close_start = line_starts[close_line];
        let close_end = line_end_byte(text, line_starts, close_line);
        project_range(
            close_start,
            close_end,
            fence_style,
            line_starts,
            &mut cursor_line,
            &mut per_line,
        );

        // Template body after the closing fence highlighted via SFC HTML+script+style.
        let body_line = close_line + 1;
        if body_line < line_starts.len() {
            let body_start = line_starts[body_line];
            let sub_starts: Vec<usize> = line_starts[body_line..]
                .iter()
                .map(|s| s - body_start)
                .collect();
            let (body_lines, body_prot) = highlight_text_with_palette_cancel(
                registry,
                LangKind::Vue,
                &text[body_start..],
                &sub_starts,
                palette,
                cancel,
            )?;
            for (i, spans) in body_lines.into_iter().enumerate() {
                per_line[body_line + i] = spans;
            }
            for (s, e) in body_prot {
                protected.push((s + body_start, e + body_start));
            }
        }
        return Some((per_line, protected));
    }
    highlight_text_with_palette_cancel(registry, LangKind::Vue, text, line_starts, palette, cancel)
}

fn line_end_byte(text: &[u8], line_starts: &[usize], line: usize) -> usize {
    let next = line_starts.get(line + 1).copied().unwrap_or(text.len());
    let mut end = next;
    if end > line_starts[line] && text[end - 1] == b'\n' {
        end -= 1;
    }
    if end > line_starts[line] && text[end - 1] == b'\r' {
        end -= 1;
    }
    end
}

fn astro_is_fence(text: &[u8], line_starts: &[usize], line: usize) -> bool {
    let start = line_starts[line];
    let end = line_end_byte(text, line_starts, line);
    text[start..end].trim_ascii() == b"---"
}

fn highlight_config_with_palette(
    cfg: &HighlightConfiguration,
    kind: LangKind,
    text: &[u8],
    line_starts: &[usize],
    palette: &SyntaxPalette,
    cancel: Option<&std::sync::atomic::AtomicUsize>,
) -> Option<HighlightWithProtected> {
    let mut painter = Painter::new(text, line_starts, palette);
    let mut hl = Highlighter::new();
    // Markdown resolves its injections (inline text, fenced code, front
    // matter) and HTML its `<script>` and `<style>` bodies (#1649).
    // Elsewhere they stay off: other grammars' queries inject by whatever a
    // template tag or macro happens to be called.
    let events = match hl.highlight(cfg, text, cancel, |name| match kind {
        LangKind::Markdown => markdown_injection(name),
        LangKind::Html => html_injection(name),
        LangKind::Vue | LangKind::Svelte | LangKind::Astro => sfc_injection(name),
        _ => None,
    }) {
        Ok(e) => e,
        Err(_) => return None,
    };

    let mut stack: Vec<usize> = Vec::new();
    for ev in events {
        match ev {
            Ok(HighlightEvent::HighlightStart(h)) => stack.push(h.0),
            Ok(HighlightEvent::HighlightEnd) => {
                stack.pop();
            }
            Ok(HighlightEvent::Source { start, end }) => {
                let name = match stack.last() {
                    Some(idx) => HIGHLIGHT_NAMES.get(*idx).copied().unwrap_or(""),
                    None => "",
                };
                painter.protect(start, end, name);
                painter.paint(start, end, name);
            }
            Err(tree_sitter_highlight::Error::Cancelled) => return None,
            Err(_) => {}
        }
    }
    Some((painter.per_line, painter.protected))
}

/// Colors a text part by part, from its start to its end.
struct Painter<'a> {
    text: &'a [u8],
    line_starts: &'a [usize],
    palette: &'a SyntaxPalette,
    light: bool,
    cursor_line: usize,
    per_line: Vec<Vec<HiSpan>>,
    protected: Vec<(usize, usize)>,
}

impl<'a> Painter<'a> {
    fn new(text: &'a [u8], line_starts: &'a [usize], palette: &'a SyntaxPalette) -> Self {
        Self {
            text,
            line_starts,
            palette,
            light: palette_is_light(palette),
            cursor_line: 0,
            per_line: vec![Vec::new(); line_starts.len()],
            protected: Vec::new(),
        }
    }

    /// The bytes `start..end`, after all painted before, are a `name`; an empty
    /// one is uncaptured source, which takes the palette's default fg.
    fn paint(&mut self, start: usize, end: usize, name: &str) {
        if start >= end {
            return;
        }
        let style = palette_style_for_name(self.palette, name);
        // Recolor TODO/FIXME/NOTE/HACK/XXX/BUG tags inside the comment body (the
        // "Better Comments" convention) so they stand out from ordinary prose.
        let pieces = match name.starts_with("comment") {
            true => comment_keyword_spans(self.text, start, end, style, self.light),
            false => {
                self.put(start, end, style);
                return;
            }
        };
        for (s, e, st) in pieces {
            self.put(s, e, st);
        }
    }

    /// Note the bytes `start..end`, after all noted before, if a `name` is a
    /// string or a comment.
    fn protect(&mut self, start: usize, end: usize, name: &str) {
        if name.starts_with("string") || name.starts_with("comment") {
            match self.protected.last_mut() {
                Some(last) if last.1 >= start => last.1 = last.1.max(end),
                _ => self.protected.push((start, end)),
            }
        }
    }

    fn put(&mut self, start: usize, end: usize, style: Style) {
        let (starts, cursor) = (self.line_starts, &mut self.cursor_line);
        project_range(start, end, style, starts, cursor, &mut self.per_line);
    }
}

/// Color `text` as `program`, an extension's, says. `None` if it cannot, and the
/// language's own rules have to do. With `within`, only the lines of those bytes
/// are colored; the strings and comments are the whole text's.
pub fn highlight_with_program(
    program: &dyn CodeReader,
    kind: LangKind,
    text: &str,
    line_starts: &[usize],
    within: Option<(usize, usize)>,
) -> Option<HighlightWithProtected> {
    let LangKind::Custom(language) = kind else {
        return None;
    };
    let found = program.color(language, text, within)?;
    let palette = *SYNTAX.read().unwrap();
    #[cfg(any(test, feature = "test-hooks"))]
    let palette = thread_syntax_palette().unwrap_or(palette);
    let mut painter = Painter::new(text.as_bytes(), line_starts, &palette);
    let (first, last) = within.unwrap_or((0, text.len()));
    let mut at = 0;
    for Highlight(start, end, name) in found.spans {
        // A program can say anything; half a character cannot be drawn.
        if start < at || start >= end || text.get(start..end).is_none() {
            continue;
        }
        painter.paint(at.max(first), start.min(last), "");
        painter.protect(start, end, &name);
        painter.paint(start.max(first), end.min(last), &name);
        at = end;
    }
    painter.paint(at.max(first), last, "");
    Some((painter.per_line, painter.protected))
}

/// What the parts of `text` are, for an extension program (#3095) that colors
/// code with one of croft's own grammars, and the text's tree: handed back as
/// `before` with its text, it makes the next answer, after an edit, a fast one.
/// `None` for a language that croft does not read as one tree. Outside the bytes
/// `within`, it names only strings and comments, and all of them `string`.
pub fn capture_names(
    kind: LangKind,
    text: &str,
    within: Option<(usize, usize)>,
    before: Option<(&tree_sitter::Tree, &str)>,
) -> Option<(Vec<Highlight>, tree_sitter::Tree)> {
    if !supports_incremental(kind) {
        return None;
    }
    let before = before.map(|(tree, text)| (tree, text.as_bytes()));
    let tree = parse_tree_incremental(kind, text.as_bytes(), before, None)?;
    let mut spans: Vec<Highlight> = Vec::new();
    let window = within.map(|(start, end)| HighlightWindow::Viewport(start..end));
    let outside = match within {
        Some(_) => protected_ranges_for_tree(kind, &tree, text.as_bytes(), None)?,
        None => Vec::new(),
    };
    let (first, last) = within.unwrap_or((0, text.len()));
    let outside = |from: usize, to: usize| {
        let clipped = (outside.iter()).map(move |&(s, e)| (s.max(from), e.min(to)));
        let some = clipped.filter(|(s, e)| s < e);
        some.map(|(s, e)| Highlight(s, e, "string".into()))
    };
    spans.extend(outside(0, first));
    walk_tree(
        kind,
        &tree,
        text.as_bytes(),
        window,
        None,
        |start, end, hi| {
            let Some(name) = HIGHLIGHT_NAMES.get(hi as usize) else {
                return;
            };
            match spans.last_mut() {
                Some(last) if last.1 == start && last.2 == *name => last.1 = end,
                _ => spans.push(Highlight(start, end, (*name).into())),
            }
        },
    )?;
    spans.extend(outside(last, text.len()));
    Some((spans, tree))
}

/// The parts of a text that hold the bytes `selection` and more, the smallest
/// first, by its syntax tree.
pub fn nodes_around(tree: &tree_sitter::Tree, selection: (usize, usize)) -> Vec<(usize, usize)> {
    let mut node = (tree.root_node()).descendant_for_byte_range(selection.0, selection.1);
    let (mut around, mut last) = (Vec::new(), selection);
    while let Some(at) = node {
        let (start, end) = (at.start_byte(), at.end_byte());
        if start <= last.0 && end >= last.1 && (start, end) != last {
            last = (start, end);
            around.push(last);
        }
        node = at.parent();
    }
    around
}

fn project_range(
    mut start: usize,
    end: usize,
    style: Style,
    line_starts: &[usize],
    cursor_line: &mut usize,
    per_line: &mut [Vec<HiSpan>],
) {
    if start >= end || line_starts.is_empty() {
        return;
    }
    // Highlight events arrive in ascending byte order, so advance `cursor_line`
    // monotonically in O(1) amortized instead of binary-searching every token.
    let mut line_idx = *cursor_line;
    if line_idx < line_starts.len() && start >= line_starts[line_idx] {
        while line_idx + 1 < line_starts.len() && line_starts[line_idx + 1] <= start {
            line_idx += 1;
        }
    } else {
        line_idx = match line_starts.binary_search(&start) {
            Ok(i) => i,
            Err(i) => i.saturating_sub(1),
        };
    }
    while start < end && line_idx < line_starts.len() {
        let line_start = line_starts[line_idx];
        let next_line_start = line_starts.get(line_idx + 1).copied().unwrap_or(usize::MAX);
        let chunk_end = end.min(next_line_start);
        // If we ran into the next-line boundary, the last byte before it is the '\n'
        // separator, which is not part of the line string. Trim it from the span.
        let on_boundary = chunk_end == next_line_start && line_idx + 1 < line_starts.len();
        let span_end_abs = if on_boundary && chunk_end > line_start {
            chunk_end - 1
        } else {
            chunk_end
        };
        if span_end_abs > start {
            let span = HiSpan::new(start - line_start, span_end_abs - line_start, style);
            let line = &mut per_line[line_idx];
            match line.last_mut() {
                // Runs the grammar split but that paint alike are one span
                // (#1707): two in five of a pass's spans continued the one
                // before in the same style, and each is kept as long as the
                // tab is open.
                Some(last) if last.end == span.start && last.style == style => last.end = span.end,
                _ => line.push(span),
            }
        }
        start = chunk_end;
        if on_boundary {
            line_idx += 1;
        }
    }
    *cursor_line = line_idx.min(line_starts.len().saturating_sub(1));
}

/// Map a standard LSP semantic-token type name onto a croft capture
/// name, then to its `Style`. Returns `None` for token types we do not
/// recolor, so the underlying tree-sitter highlight shows through, which
/// is the VS Code / Zed "combined" fallback model: semantic wins only
/// where it has an opinion, otherwise syntax prevails.
fn semantic_style_for(token_type: &str) -> Option<Style> {
    let capture = match token_type {
        // `selfParameter`/`clsParameter` are ty's split of `self`/`cls` out of
        // the generic `parameter` type; color them like any other parameter.
        "parameter" | "selfParameter" | "clsParameter" => "variable.parameter",
        "variable" => "variable",
        "property" => "property",
        "function" | "method" => "function",
        "macro" => "function.macro",
        "namespace" => "module",
        "type" | "class" | "enum" | "interface" | "struct" | "typeParameter" => "type",
        // `builtinConstant` is ty's type for `True`/`False`/`None`/`...`.
        "enumMember" | "builtinConstant" => "constant",
        "keyword" | "modifier" => "keyword",
        "comment" => "comment",
        "string" => "string",
        "number" => "number",
        "regexp" => "string.special",
        "operator" => "operator",
        "decorator" => "attribute",
        "event" | "label" => "label",
        _ => return None,
    };
    Some(style_for_name(capture))
}

/// Decode an LSP `textDocument/semanticTokens/full` `data` array into
/// per-line byte-offset spans, ready to overlay on the tree-sitter
/// highlights. The array is flat groups of 5 u32:
/// `[deltaLine, deltaStartChar, length, tokenType, tokenModifiers]`,
/// each field relative to the previous token. `token_type_names` is the
/// server's legend in index order. LSP positions are UTF-16 code units;
/// we convert to byte offsets against `text`. Tokens whose type maps to
/// no croft style are skipped (tree-sitter base shows through).
pub fn decode_semantic_tokens(
    data: &[u32],
    token_type_names: &[String],
    text: &[u8],
    line_starts: &[usize],
) -> Vec<Vec<HiSpan>> {
    let src = match std::str::from_utf8(text) {
        Ok(s) => s,
        Err(_) => return vec![Vec::new(); line_starts.len()],
    };
    // The style each legend entry paints, looked up once rather than per
    // token.
    let styles: Vec<Option<Style>> = token_type_names
        .iter()
        .map(|name| semantic_style_for(name))
        .collect();
    let style_of = |ttype: u32| styles.get(ttype as usize).copied().flatten();
    // Each line's list sized to its tokens up front (#1707): grown by
    // doubling, about a third of the overlay was spare capacity, kept for
    // as long as the tab.
    let mut counts = vec![0usize; line_starts.len()];
    let mut line: usize = 0;
    for group in data.chunks_exact(5) {
        line += group[0] as usize;
        if line < counts.len() && style_of(group[3]).is_some() {
            counts[line] += 1;
        }
    }
    let mut per_line: Vec<Vec<HiSpan>> = counts.into_iter().map(Vec::with_capacity).collect();
    let mut line: usize = 0;
    let mut col_u16: u32 = 0;
    // Tokens within a line arrive in non-decreasing UTF-16 column order;
    // cache the current line slice, its ASCII status (checked once per line,
    // not once per token), and the `(u16_pos, byte_pos)` cursor so both huge
    // minified ASCII lines and non-ASCII lines decode in O(line_len) total.
    let mut cached_line: usize = usize::MAX;
    let mut cached_line_str: &str = "";
    let mut cached_is_ascii = true;
    let mut cursor_u16: u32 = 0;
    let mut cursor_byte: usize = 0;
    for group in data.chunks_exact(5) {
        let (delta_line, delta_start, length, ttype) = (group[0], group[1], group[2], group[3]);
        if delta_line > 0 {
            line += delta_line as usize;
            col_u16 = delta_start;
        } else {
            col_u16 += delta_start;
        }
        if line >= line_starts.len() {
            continue;
        }
        let Some(style) = style_of(ttype) else {
            continue;
        };
        if cached_line != line {
            let line_start = line_starts[line];
            let content_end = match line_starts.get(line + 1) {
                Some(&next) => next.saturating_sub(1).max(line_start),
                None => src.len(),
            };
            cached_line = line;
            cached_line_str = &src[line_start..content_end];
            cached_is_ascii = cached_line_str.is_ascii();
            cursor_u16 = 0;
            cursor_byte = 0;
        }
        let span = if cached_is_ascii {
            let b0 = col_u16 as usize;
            let b1 = col_u16.checked_add(length).map(|e| e as usize);
            b1.filter(|&end| end <= cached_line_str.len())
                .map(|end| (b0, end))
        } else {
            if col_u16 < cursor_u16 {
                cursor_u16 = 0;
                cursor_byte = 0;
            }
            utf16_span_to_bytes_from(
                cached_line_str,
                col_u16,
                length,
                &mut cursor_u16,
                &mut cursor_byte,
            )
        };
        if let Some((b0, b1)) = span
            && b1 > b0
        {
            per_line[line].push(HiSpan::new(b0, b1, style));
        }
    }
    per_line
}

/// Convert a UTF-16 `[start, start+len)` column range within a single
/// line into a byte `[start, end)` range, advancing `(cur_u16, cur_byte)` from
/// an earlier column on the same line. Returns `None` if the range falls
/// outside the line. Positions landing exactly at end-of-line are clamped to
/// the line length.
fn utf16_span_to_bytes_from(
    line: &str,
    start_u16: u32,
    len_u16: u32,
    cur_u16: &mut u32,
    cur_byte: &mut usize,
) -> Option<(usize, usize)> {
    let end_u16 = start_u16.checked_add(len_u16)?;
    let mut u16_count = *cur_u16;
    let mut byte = *cur_byte;
    let mut b_start: Option<usize> = None;
    let mut b_end: Option<usize> = None;
    for ch in line[byte..].chars() {
        if u16_count == start_u16 {
            b_start = Some(byte);
            *cur_u16 = u16_count;
            *cur_byte = byte;
        }
        if u16_count == end_u16 {
            b_end = Some(byte);
            break;
        }
        u16_count += ch.len_utf16() as u32;
        byte += ch.len_utf8();
    }
    if u16_count == start_u16 {
        if b_start.is_none() {
            *cur_u16 = u16_count;
            *cur_byte = byte;
        }
        b_start.get_or_insert(byte);
    }
    if u16_count == end_u16 {
        b_end.get_or_insert(byte);
    }
    Some((b_start?, b_end?))
}

/// Build a `line_starts` table from raw bytes.
pub fn compute_line_starts(text: &[u8]) -> Vec<usize> {
    let mut out = vec![0usize];
    for pos in memchr::memchr_iter(b'\n', text) {
        out.push(pos + 1);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Letting go of an extension's program waits for it to leave (#3095), so
    /// the UI thread, which takes it from the editors, is not the one to do it.
    #[test]
    fn a_program_no_longer_used_is_let_go_elsewhere() {
        struct Leaves(std::sync::mpsc::Sender<std::thread::ThreadId>);
        impl CodeReader for Leaves {
            fn key(&self) -> String {
                String::new()
            }
            fn color(
                &self,
                _: &str,
                _: &str,
                _: Option<(usize, usize)>,
            ) -> Option<crate::ext_proto::Highlights> {
                None
            }
        }
        impl Drop for Leaves {
            fn drop(&mut self) {
                let _ = self.0.send(std::thread::current().id());
            }
        }
        let (left, leaves) = std::sync::mpsc::channel();
        let program: std::sync::Arc<dyn CodeReader> = std::sync::Arc::new(Leaves(left));
        assert_eq!(color_with_programs([("loud", program)].into()), ["loud"]);
        assert_eq!(color_with_programs(HashMap::new()), ["loud"]);
        let by = leaves.recv_timeout(std::time::Duration::from_secs(10));
        assert_ne!(by.unwrap(), std::thread::current().id());
    }

    /// #1574: `files_associations` for a workspace that exists only for
    /// one test, so no other test's paths are under it.
    fn associated(map: &[(&str, &str)]) -> (tempfile::TempDir, std::path::PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        let map = map
            .iter()
            .map(|(g, id)| (g.to_string(), id.to_string()))
            .collect();
        set_file_associations(&root, &map);
        (tmp, root)
    }

    /// #1574: `files_associations` override extensions inside their workspace,
    /// match path globs containing `/`, rank by specificity, support
    /// `plaintext`, ignore unknown ids without shadowing, and clear cleanly.
    #[test]
    fn file_associations_override_rank_ignore_unknown_and_clear() {
        let (_t1, r1) = associated(&[("*.tpl", "html"), ("*.json5", "jsonc")]);
        assert_eq!(
            lang_for_path(&r1.join("templates/card.tpl")),
            Some(LangKind::Html)
        );
        assert_eq!(lang_for_path(&r1.join("a.json5")), Some(LangKind::Json));
        assert_eq!(
            lang_for_path(std::path::Path::new("/elsewhere/card.tpl")),
            None,
            "outside the workspace"
        );

        let (_t2, r2) = associated(&[("**/templates/*.txt", "html")]);
        assert_eq!(
            lang_for_path(&r2.join("templates/a.txt")),
            Some(LangKind::Html)
        );
        assert_eq!(
            lang_for_path(&r2.join("site/templates/b.txt")),
            Some(LangKind::Html)
        );
        assert_eq!(lang_for_path(&r2.join("a.txt")), None);
        assert_eq!(lang_for_path(&r2.join("templates/deep/c.txt")), None);

        let (_t3, r3) = associated(&[
            ("*.txt", "markdown"),
            ("**/templates/*.txt", "html"),
            ("Jenkinsfile", "java"),
        ]);
        assert_eq!(
            lang_for_path(&r3.join("templates/a.txt")),
            Some(LangKind::Html)
        );
        assert_eq!(lang_for_path(&r3.join("b.txt")), Some(LangKind::Markdown));
        assert_eq!(
            associated_language_id(&r3.join("ci/Jenkinsfile")).as_deref(),
            Some("java")
        );

        let (_t4, r4) = associated(&[("*.json", "plaintext"), ("*.rs", "klingon")]);
        assert_eq!(lang_for_path(&r4.join("big.json")), None);
        assert_eq!(lang_for_path(&r4.join("main.rs")), Some(LangKind::Rust));

        let (_t5, r5) = associated(&[("*.tpl", "html"), ("templates/*.tpl", "klingon")]);
        assert_eq!(
            lang_for_path(&r5.join("templates/card.tpl")),
            Some(LangKind::Html)
        );
        assert_eq!(
            associated_language_id(&r5.join("templates/card.tpl")).as_deref(),
            Some("html")
        );

        let (_t6, r6) = associated(&[("*.rs", "python")]);
        assert_eq!(lang_for_path(&r6.join("a.rs")), Some(LangKind::Python));
        set_file_associations(&r6, &std::collections::BTreeMap::new());
        assert_eq!(lang_for_path(&r6.join("a.rs")), Some(LangKind::Rust));
    }

    /// `lang_for_extension` resolves every supported file extension (including
    /// `#1162` `.mts`/`.cts`, `#197` XML variants, `#578` CodeQL, and `#1632`
    /// Vue/Svelte) and returns `None` for unknown or empty extensions.
    #[test]
    fn lang_for_extension_maps_known_and_rejects_unknown() {
        let cases = [
            ("rs", Some(LangKind::Rust)),
            ("py", Some(LangKind::Python)),
            ("ts", Some(LangKind::TypeScript)),
            ("mts", Some(LangKind::TypeScript)),
            ("cts", Some(LangKind::TypeScript)),
            ("tsx", Some(LangKind::Tsx)),
            ("js", Some(LangKind::JavaScript)),
            ("jsx", Some(LangKind::JavaScript)),
            ("json", Some(LangKind::Json)),
            ("xml", Some(LangKind::Xml)),
            ("xsd", Some(LangKind::Xml)),
            ("csproj", Some(LangKind::Xml)),
            ("fsproj", Some(LangKind::Xml)),
            ("vbproj", Some(LangKind::Xml)),
            ("props", Some(LangKind::Xml)),
            ("targets", Some(LangKind::Xml)),
            ("slnx", Some(LangKind::Xml)),
            ("resx", Some(LangKind::Xml)),
            ("plist", Some(LangKind::Xml)),
            ("svg", Some(LangKind::Xml)),
            ("toml", Some(LangKind::Toml)),
            ("yaml", Some(LangKind::Yaml)),
            ("yml", Some(LangKind::Yaml)),
            ("md", Some(LangKind::Markdown)),
            ("go", Some(LangKind::Go)),
            ("html", Some(LangKind::Html)),
            ("htm", Some(LangKind::Html)),
            ("css", Some(LangKind::Css)),
            ("scss", Some(LangKind::Css)),
            ("less", Some(LangKind::Css)),
            ("sh", Some(LangKind::Bash)),
            ("c", Some(LangKind::C)),
            ("h", Some(LangKind::C)),
            ("cpp", Some(LangKind::Cpp)),
            ("cc", Some(LangKind::Cpp)),
            ("cxx", Some(LangKind::Cpp)),
            ("hpp", Some(LangKind::Cpp)),
            ("hxx", Some(LangKind::Cpp)),
            ("lua", Some(LangKind::Lua)),
            ("ql", Some(LangKind::Ql)),
            ("qll", Some(LangKind::Ql)),
            ("dbscheme", Some(LangKind::Dbscheme)),
            ("vue", Some(LangKind::Vue)),
            ("svelte", Some(LangKind::Svelte)),
            ("xyz", None),
            ("", None),
        ];
        for (ext, want) in cases {
            assert_eq!(lang_for_extension(ext), want, "{ext:?}");
        }
    }

    /// #1226, #1632: `lang_for_path` resolves common repository filenames,
    /// staged Dockerfiles, dotfiles, and Vue/Svelte components while leaving
    /// lookalike names Plain Text.
    #[test]
    fn lang_for_path_resolves_repository_filenames_and_rejects_lookalikes() {
        let cases = [
            ("Dockerfile", Some(LangKind::Dockerfile)),
            ("Containerfile", Some(LangKind::Dockerfile)),
            ("Dockerfile.dev", Some(LangKind::Dockerfile)),
            ("build.dockerfile", Some(LangKind::Dockerfile)),
            ("Makefile", Some(LangKind::Make)),
            ("GNUmakefile", Some(LangKind::Make)),
            ("rules.mk", Some(LangKind::Make)),
            ("schema.sql", Some(LangKind::Sql)),
            ("App.java", Some(LangKind::Java)),
            ("app.rb", Some(LangKind::Ruby)),
            ("Gemfile", Some(LangKind::Ruby)),
            ("Program.cs", Some(LangKind::CSharp)),
            (".babelrc", Some(LangKind::Json)),
            (".eslintrc", Some(LangKind::Json)),
            (".prettierrc", Some(LangKind::Json)),
            ("app.code-workspace", Some(LangKind::Json)),
            ("main.rs", Some(LangKind::Rust)),
            ("App.vue", Some(LangKind::Vue)),
            ("README", None),
            ("notes.txt", None),
            ("Makefile.am", None),
            ("mydockerfile", None),
            ("Dockerfiles", None),
        ];
        for (name, want) in cases {
            let path = std::path::Path::new("/repo/sub").join(name);
            assert_eq!(lang_for_path(&path), want, "{name}");
        }
        assert!(shared_config(LangKind::Vue).is_some());
        assert!(shared_config(LangKind::Svelte).is_some());
    }

    /// `compute_line_starts` tracks empty, single-line, multi-line, trailing-LF,
    /// and newline-only buffers.
    #[test]
    fn compute_line_starts_tracks_every_line_offset() {
        let cases: &[(&str, &[u8], &[usize])] = &[
            ("empty", b"", &[0]),
            ("single line", b"hello", &[0]),
            ("multiple lines", b"a\nbb\nccc", &[0, 2, 5]),
            ("trailing newline", b"a\nb\n", &[0, 2, 4]),
            ("only newlines", b"\n\n\n", &[0, 1, 2, 3]),
        ];
        for &(label, input, want) in cases {
            assert_eq!(compute_line_starts(input), want, "{label}");
        }
    }

    /// `project_range` splits across lines, strips trailing `\n`, handles
    /// single-line spans, and ignores zero-length ranges.
    #[test]
    fn project_range_projects_splits_trims_newlines_and_skips_empty() {
        let style = Style::default();

        // Splits "abc\ndef" (1..6) into "bc" (1..3) on line 0 and "de" (0..2) on line 1.
        let mut split = [Vec::new(), Vec::new()];
        project_range(1, 6, style, &[0, 4], &mut 0, &mut split);
        assert_eq!(split[0].len(), 1);
        assert_eq!(split[0][0].range(), 1..3);
        assert_eq!(split[1].len(), 1);
        assert_eq!(split[1][0].range(), 0..2);

        // Excludes '\n' at byte 3 for "abc\n" (0..4).
        let mut trimmed = [Vec::new(), Vec::new()];
        project_range(0, 4, style, &[0, 4], &mut 0, &mut trimmed);
        assert_eq!(trimmed[0].len(), 1);
        assert_eq!(trimmed[0][0].range(), 0..3);

        // Single-line span leaves subsequent line empty.
        let mut single = [Vec::new(), Vec::new()];
        project_range(1, 4, style, &[0, 5], &mut 0, &mut single);
        assert_eq!(single[0].len(), 1);
        assert_eq!(single[0][0].range(), 1..4);
        assert!(single[1].is_empty());

        // Zero-length range is a no-op.
        let mut empty = [Vec::new()];
        project_range(3, 3, style, &[0], &mut 0, &mut empty);
        assert!(empty[0].is_empty());
    }

    /// #1226, #1465: `standard_captures` maps legacy nvim-treesitter capture
    /// names and drops trailing `@spell`/`@nospell` tags without touching
    /// lookalike capture names.
    #[test]
    fn standard_captures_normalizes_legacy_names_and_drops_spell_tags() {
        let cases = [
            (
                "legacy captures",
                "(a) @conditional (b) @float (c) @field (d) @parameter",
                "(a) @keyword (b) @number (c) @property (d) @variable.parameter",
            ),
            (
                "prefix lookalikes untouched",
                "(a) @fieldset (b) @keyword",
                "(a) @fieldset (b) @keyword",
            ),
            (
                "trailing spell/nospell dropped",
                "(comment) @comment @spell\n(x) @keyword.directive @nospell",
                "(comment) @comment\n(x) @keyword.directive",
            ),
            (
                "spelling lookalike and lone spell kept",
                "(a) @comment @spelling (b) @spell",
                "(a) @comment @spelling (b) @spell",
            ),
        ];
        for (label, input, want) in cases {
            assert_eq!(standard_captures(input), want, "{label}");
        }
    }

    /// Palette roles, structural modifiers, theme lightness inference, and
    /// uncaptured source fallback all follow the active `SyntaxPalette`.
    #[test]
    fn palette_roles_lightness_and_uncaptured_source_follow_theme() {
        let one_dark = crate::theme::Theme::from_id("one-dark-pro").syntax();
        assert_eq!(
            palette_style_for_name(&one_dark, "keyword").fg,
            Some(rgb(0xc6, 0x78, 0xdd))
        );
        assert!(
            palette_style_for_name(&one_dark, "keyword")
                .add_modifier
                .contains(Modifier::BOLD)
        );
        assert_eq!(
            palette_style_for_name(&one_dark, "string").fg,
            Some(rgb(0x98, 0xc3, 0x79))
        );
        assert_eq!(
            palette_style_for_name(&one_dark, "comment").fg,
            Some(rgb(0x7f, 0x84, 0x8e))
        );
        assert!(
            palette_style_for_name(&one_dark, "comment")
                .add_modifier
                .contains(Modifier::ITALIC)
        );
        assert_eq!(
            palette_style_for_name(&one_dark, "variable.parameter").fg,
            palette_style_for_name(&one_dark, "number").fg
        );
        assert_eq!(
            palette_style_for_name(&SyntaxPalette::BASE16, "type").fg,
            Some(rgb(0xeb, 0xcb, 0x8b))
        );

        let mut light = SyntaxPalette::BASE16;
        light.fg = (0x24, 0x29, 0x2e);
        assert!(palette_is_light(&light), "dark fg implies a light theme");
        let mut dark = SyntaxPalette::BASE16;
        dark.fg = (0xc0, 0xc5, 0xce);
        assert!(!palette_is_light(&dark), "light fg implies a dark theme");

        // Uncaptured bytes take the active palette's fg, never hardcoded Base16.
        let gruvbox_ish = SyntaxPalette {
            fg: (0xeb, 0xdb, 0xb2),
            ..SyntaxPalette::BASE16
        };
        let mut reg = LangRegistry::new();
        let src = "let x = 1;\n";
        let ls = compute_line_starts(src.as_bytes());
        let h = highlight_text_with_palette(
            &mut reg,
            LangKind::Rust,
            src.as_bytes(),
            &ls,
            &gruvbox_ish,
        )
        .0;
        let slate = Some(rgb(0xc0, 0xc5, 0xce));
        let cream = Some(rgb(0xeb, 0xdb, 0xb2));
        assert!(
            h[0].iter().all(|s| s.style.fg != slate),
            "no span may keep the Base16 default when the palette differs: {:?}",
            h[0]
        );
        assert!(
            h[0].iter().any(|s| s.style.fg == cream),
            "default-foreground spans must use the palette fg: {:?}",
            h[0]
        );
    }

    /// Compiled `HighlightConfiguration`s are cached process-wide and shared
    /// across independent `LangRegistry` instances.
    #[test]
    fn highlight_configs_are_shared_across_editors() {
        prewarm_configs();
        let mut a = LangRegistry::new();
        let mut b = LangRegistry::new();
        let ca = a.get(LangKind::Rust).expect("rust config");
        let ca2 = a.get(LangKind::Rust).expect("cached rust config");
        let cb = b.get(LangKind::Rust).expect("shared rust config");
        assert!(std::ptr::eq(ca, ca2));
        assert!(
            std::ptr::eq(ca, cb),
            "every editor must share one built highlight config"
        );
    }

    /// The shared palette never leaves Base16 under test: every `App::new`
    /// pushes its theme's palette (Croft Loch's is its own), and the tests
    /// here that pin Base16 colours must not pass or fail by which App test
    /// happened to run beside them.
    #[test]
    fn the_shared_palette_stays_base16_under_test() {
        set_syntax_palette(crate::theme::SyntaxPalette::LOCH);
        assert_eq!(*SYNTAX.read().unwrap(), SyntaxPalette::BASE16);
    }

    /// A thread with a palette of its own takes the push the shared palette
    /// ignores under test and highlights with it; a thread without one
    /// never sees it.
    #[test]
    fn a_thread_with_its_own_palette_takes_the_push_under_test() {
        let src = b"fn main() {}";
        let keyword = |h: &[Vec<HiSpan>]| h[0][0].style.fg;
        let line_starts = compute_line_starts(src);
        set_thread_syntax_palette(Some(SyntaxPalette::BASE16));
        set_syntax_palette(SyntaxPalette::LOCH);
        assert_eq!(thread_syntax_palette(), Some(SyntaxPalette::LOCH));
        let own = highlight_text(&mut LangRegistry::new(), LangKind::Rust, src, &line_starts);
        let elsewhere = std::thread::spawn(move || {
            highlight_text(&mut LangRegistry::new(), LangKind::Rust, src, &line_starts)
        })
        .join()
        .unwrap();
        set_thread_syntax_palette(None);
        assert_eq!(
            keyword(&own),
            palette_style_for_name(&SyntaxPalette::LOCH, "keyword").fg
        );
        assert_eq!(
            keyword(&elsewhere),
            palette_style_for_name(&SyntaxPalette::BASE16, "keyword").fg
        );
        assert_eq!(*SYNTAX.read().unwrap(), SyntaxPalette::BASE16);
    }

    /// #1707: `HiSpan` stays 24 bytes and adjacent runs painted with the same
    /// style coalesce into one span.
    #[test]
    fn spans_stay_compact_and_merge_adjacent_identical_runs() {
        assert_eq!(std::mem::size_of::<HiSpan>(), 24);
        let src = "fn main() {\n    let total = items.len() + other.len(); // count\n}\n";
        let ls = compute_line_starts(src.as_bytes());
        let mut reg = LangRegistry::new();
        let h = highlight_text(&mut reg, LangKind::Rust, src.as_bytes(), &ls);
        assert!(h[1].len() > 4, "{:?}", h[1]);
        for line in &h {
            for pair in line.windows(2) {
                assert!(
                    pair[0].end != pair[1].start || pair[0].style != pair[1].style,
                    "{pair:?} paint alike and touch"
                );
            }
        }
    }

    /// Comment keyword tags (`TODO`, etc.) split out as bold distinct spans
    /// inside comments, never fire on code macros like `todo!()`, and leave
    /// tag-free comments as a single merged span.
    #[test]
    fn comment_tags_highlight_in_comments_not_code_or_plain_comments() {
        let mut reg = LangRegistry::new();

        let src = "// TODO: fix this\nfn main() {}\n";
        let h = highlight_text(
            &mut reg,
            LangKind::Rust,
            src.as_bytes(),
            &compute_line_starts(src.as_bytes()),
        );
        assert!(h[0].len() >= 2, "expected TODO split out: {:?}", h[0]);
        let tag_span = h[0]
            .iter()
            .find(|sp| &src.as_bytes()[sp.range()] == b"TODO")
            .expect("a span covering exactly \"TODO\"");
        assert!(tag_span.style.add_modifier.contains(Modifier::BOLD));
        assert_ne!(
            tag_span.style.fg,
            palette_style_for_name(&SyntaxPalette::BASE16, "comment").fg
        );

        // `todo!()` in code is a macro, not a comment tag.
        let macro_src = "fn f() { todo!() }\n";
        let hm = highlight_text(
            &mut reg,
            LangKind::Rust,
            macro_src.as_bytes(),
            &compute_line_starts(macro_src.as_bytes()),
        );
        if let Some(sp) = hm[0]
            .iter()
            .find(|sp| macro_src.as_bytes()[sp.range()].eq_ignore_ascii_case(b"todo"))
        {
            assert!(
                !sp.style.add_modifier.contains(Modifier::BOLD)
                    || sp.style.fg != Some(rgb(0x4F, 0xC1, 0xFF)),
                "todo!() must not be recolored as a comment tag"
            );
        }

        // Plain comment with no tag collapses into one span covering the full line.
        let plain = "// just a normal comment\nfn main() {}\n";
        let hp = highlight_text(
            &mut reg,
            LangKind::Rust,
            plain.as_bytes(),
            &compute_line_starts(plain.as_bytes()),
        );
        assert_eq!(
            hp[0].len(),
            1,
            "whole plain comment must stay one span: {:?}",
            hp[0]
        );
        assert_eq!(hp[0][0].range(), 0.."// just a normal comment".len());
    }

    /// Comment-tag word boundaries decode UTF-8 neighbours so a tag embedded
    /// inside CJK letters is ignored while a space-delimited tag still highlights.
    #[test]
    fn comment_tag_word_boundaries_respect_non_ascii_prose() {
        let mut reg = LangRegistry::new();
        let embedded = "// \u{4fee}TODO\u{5fa9}\nfn main() {}\n";
        let h = highlight_text(
            &mut reg,
            LangKind::Rust,
            embedded.as_bytes(),
            &compute_line_starts(embedded.as_bytes()),
        );
        assert_eq!(
            h[0].len(),
            1,
            "TODO embedded in CJK letters stays one span: {:?}",
            h[0]
        );

        let spaced = "// \u{4fee}\u{5fa9} TODO here\nfn main() {}\n";
        let hs = highlight_text(
            &mut reg,
            LangKind::Rust,
            spaced.as_bytes(),
            &compute_line_starts(spaced.as_bytes()),
        );
        assert!(
            hs[0].len() > 1,
            "space-delimited TODO after CJK text still highlights: {:?}",
            hs[0]
        );
    }

    /// Every tag colour must be readable on the background its theme implies.
    /// The original fixed palette scored as low as 1.62:1 on Croft Light's
    /// white editor; WCAG AA wants 4.5:1 for body text. This pins both sets.
    #[test]
    fn tag_colours_are_readable_on_their_own_theme() {
        fn luminance(c: (u8, u8, u8)) -> f64 {
            fn ch(v: u8) -> f64 {
                let v = v as f64 / 255.0;
                if v <= 0.03928 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            }
            0.2126 * ch(c.0) + 0.7152 * ch(c.1) + 0.0722 * ch(c.2)
        }
        fn contrast(a: (u8, u8, u8), b: (u8, u8, u8)) -> f64 {
            let (la, lb) = (luminance(a), luminance(b));
            (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
        }
        fn parts(c: Color) -> (u8, u8, u8) {
            match c {
                Color::Rgb(r, g, b) => (r, g, b),
                other => panic!("tag colour is not rgb: {other:?}"),
            }
        }
        // Croft Light's editor background, and a representative dark one.
        let white = (0xff, 0xff, 0xff);
        let dark = (0x28, 0x2a, 0x36);
        for &(kw, hue) in COMMENT_KEYWORDS {
            let on_light = contrast(parts(hue.color(true)), white);
            assert!(
                on_light >= 4.5,
                "{kw} on a light theme is {on_light:.2}:1, want >= 4.5:1"
            );
            let on_dark = contrast(parts(hue.color(false)), dark);
            assert!(
                on_dark >= 4.5,
                "{kw} on a dark theme is {on_dark:.2}:1, want >= 4.5:1"
            );
        }
    }

    /// `decode_semantic_tokens` colours body parameter references, skips
    /// unmapped token types, and converts UTF-16 columns past multi-byte chars.
    #[test]
    fn decode_semantic_tokens_maps_parameters_skips_unknown_and_handles_utf16() {
        let src = "def f(x):\n    return x\n";
        let ls = compute_line_starts(src.as_bytes());
        let legend = ["parameter".to_string(), "variable".to_string()];
        let data = [0u32, 6, 1, 0, 0, 1, 11, 1, 0, 0];
        let spans = decode_semantic_tokens(&data, &legend, src.as_bytes(), &ls);
        let col = "    return x".rfind('x').unwrap();
        let span = spans[1]
            .iter()
            .find(|s| s.range().contains(&col))
            .expect("semantic span for body parameter `x`");
        assert_eq!(span.style.fg, Some(rgb(0xd0, 0x87, 0x70)));

        let uni = "x = \"é\" + ab\n";
        let uls = compute_line_starts(uni.as_bytes());
        let ulegend = ["bogusType".to_string(), "variable".to_string()];
        let udata = [0u32, 0, 1, 0, 0, 0, 10, 2, 1, 0];
        let uspans = decode_semantic_tokens(&udata, &ulegend, uni.as_bytes(), &uls);
        assert_eq!(uspans[0].len(), 1, "only mapped token survives");
        let byte_col = uni.find("ab").unwrap();
        assert_eq!(uspans[0][0].range(), byte_col..byte_col + 2);
    }

    /// Locals queries link body references of function parameters to their
    /// parameter colour instantly (without LSP) across Python, TS, TSX, JS, and Rust.
    #[test]
    fn locals_queries_color_body_parameter_references_across_languages() {
        let cases = [
            (
                LangKind::Python,
                "def f(text):\n    return text + text\n",
                "    return text + text",
            ),
            (
                LangKind::TypeScript,
                "function f(text: string) {\n    return text + text;\n}\n",
                "    return text + text;",
            ),
            (
                LangKind::Tsx,
                "function f(text: string) {\n    return text + text;\n}\n",
                "    return text + text;",
            ),
            (
                LangKind::JavaScript,
                "function f(text) {\n    return text + text;\n}\n",
                "    return text + text;",
            ),
            (
                LangKind::Rust,
                "fn f(text: i32) -> i32 {\n    text + text\n}\n",
                "    text + text",
            ),
        ];
        let mut reg = LangRegistry::new();
        let param_fg = Some(rgb(0xd0, 0x87, 0x70));
        let default_fg = Some(rgb(0xc0, 0xc5, 0xce));
        for (lang, src, line1) in cases {
            let ls = compute_line_starts(src.as_bytes());
            let h = highlight_text(&mut reg, lang, src.as_bytes(), &ls);
            let first = line1.find("text").expect("first body ref");
            let second = line1[first + 4..].find("text").expect("second body ref") + first + 4;
            for col in [first, second] {
                let span = h[1]
                    .iter()
                    .find(|s| s.range().contains(&col))
                    .unwrap_or_else(|| panic!("{lang:?}: no span covers body ref at col {col}"));
                assert_eq!(span.style.fg, param_fg, "{lang:?} col {col}");
                assert_ne!(span.style.fg, default_fg);
            }
        }
    }

    /// Color of the first occurrence of `needle` on the line at `row`.
    fn py_color(src: &str, row: usize, needle: &str) -> Option<Color> {
        let mut reg = LangRegistry::new();
        let ls = compute_line_starts(src.as_bytes());
        let h = highlight_text(&mut reg, LangKind::Python, src.as_bytes(), &ls);
        let line = src.split('\n').nth(row)?;
        let col = line.find(needle)?;
        h[row]
            .iter()
            .find(|s| s.range().contains(&col))
            .and_then(|s| s.style.fg)
    }

    /// Python overlays colour def/splat parameters, imported modules (including
    /// body references via locals), and CamelCase classes while leaving
    /// ALL_CAPS constants on the bundled `@constant` colour.
    #[test]
    fn python_overlays_color_parameters_imports_and_classes_excluding_all_caps() {
        let yellow = rgb(0xeb, 0xcb, 0x8b);
        let orange = rgb(0xd0, 0x87, 0x70);
        let default_fg = rgb(0xc0, 0xc5, 0xce);

        let params_src = "def f(text, n=1, *args, **kw):\n    return text\n";
        for name in ["text", "n", "args", "kw"] {
            let fg = py_color(params_src, 0, name);
            assert_eq!(fg, Some(orange), "parameter `{name}`");
            assert_ne!(fg, Some(default_fg));
        }

        let imports_src = "import pydantic\n\
from anterior.lib_tasks.schema import Config\n\
\n\
def f() -> Config:\n\
    return pydantic.BaseModel()\n";
        for (row, needle, label) in [
            (0, "pydantic", "import module name"),
            (1, "anterior", "from-import module head"),
            (1, "schema", "from-import module tail"),
            (1, "Config", "imported class name"),
            (3, "Config", "class as annotation"),
            (4, "pydantic", "module base in body via locals"),
            (4, "BaseModel", "CamelCase attr ref"),
        ] {
            assert_eq!(py_color(imports_src, row, needle), Some(yellow), "{label}");
        }

        assert_eq!(py_color("MAX_SIZE = 300\n", 0, "MAX_SIZE"), Some(orange));
    }

    fn span_at<'a>(spans: &'a [HiSpan], line: &str, needle: &str) -> Option<&'a HiSpan> {
        let off = line.find(needle)?;
        let end = off + needle.len();
        spans
            .iter()
            .find(|sp| sp.range().start <= off && sp.range().end >= end)
    }

    /// Rust highlighting produces bounded per-line spans and keeps specific
    /// captures (calls, types, capitalized scoped path heads) over the
    /// prepended `(identifier) @variable` carrier.
    #[test]
    fn highlight_rust_produces_bounded_spans_and_keeps_specific_captures() {
        let mut reg = LangRegistry::new();
        let basic = "fn main() {\n    let x = 1;\n}\n";
        let hb = highlight_text(
            &mut reg,
            LangKind::Rust,
            basic.as_bytes(),
            &compute_line_starts(basic.as_bytes()),
        );
        assert_eq!(hb.len(), 4);
        assert!(!hb[0].is_empty(), "line 0 should have spans");
        let line0_len = "fn main() {".len();
        for sp in &hb[0] {
            assert!(sp.range().start <= line0_len && sp.range().end <= line0_len);
            assert!(sp.start <= sp.end);
        }

        let src = "fn run() {\n    let v = compute(x);\n    let p: Parser = v;\n    let _ = String::from(\"x\");\n    let _ = Command::new(\"y\");\n    let _ = Shade::Dark;\n}\n";
        let h = highlight_text(
            &mut reg,
            LangKind::Rust,
            src.as_bytes(),
            &compute_line_starts(src.as_bytes()),
        );
        let lines: Vec<&str> = src.lines().collect();
        let function = Some(rgb(0x8f, 0xa1, 0xb3));
        let yellow = Some(rgb(0xeb, 0xcb, 0x8b));
        let default_fg = Some(rgb(0xc0, 0xc5, 0xce));

        let call = span_at(&h[1], lines[1], "compute").expect("call name span");
        assert_eq!(call.style.fg, function);
        assert_ne!(call.style.fg, default_fg);

        for (row, needle) in [(2, "Parser"), (3, "String"), (4, "Command"), (5, "Shade")] {
            let sp = span_at(&h[row], lines[row], needle).unwrap_or_else(|| panic!("{needle}"));
            assert_eq!(sp.style.fg, yellow, "`{needle}` must keep @type yellow");
            assert_ne!(sp.style.fg, default_fg);
        }
    }

    /// Rust overlays colour module path segments, enum variant declarations,
    /// and `use` imports (including brace-list heads) to match rust-analyzer
    /// without yellowing enum variants in expression position (`Some(1)`).
    #[test]
    fn highlight_rust_module_use_and_enum_overlays_match_lsp() {
        let mut reg = LangRegistry::new();
        let src = "use std::collections::BTreeSet;\n\
use anyhow::{Context, Result};\n\
enum Shade { Light, Dark }\n\
fn f() {\n\
    let _ = Some(1);\n\
}\n";
        let h = highlight_text(
            &mut reg,
            LangKind::Rust,
            src.as_bytes(),
            &compute_line_starts(src.as_bytes()),
        );
        let lines: Vec<&str> = src.lines().collect();
        let yellow = Some(rgb(0xeb, 0xcb, 0x8b));
        let orange = Some(rgb(0xd0, 0x87, 0x70));

        for (row, needle, want) in [
            (0, "std", yellow),
            (0, "collections", yellow),
            (0, "BTreeSet", yellow),
            (1, "anyhow", yellow),
            (1, "Context", yellow),
            (1, "Result", yellow),
            (2, "Light", orange),
            (2, "Dark", orange),
        ] {
            let sp = span_at(&h[row], lines[row], needle).unwrap_or_else(|| panic!("{needle}"));
            assert_eq!(sp.style.fg, want, "`{needle}` on line {row}");
        }

        let some = span_at(&h[4], lines[4], "Some").expect("span for `Some`");
        assert_ne!(
            some.style.fg, yellow,
            "enum variant in expression position must not be coloured type-yellow"
        );
    }

    const TAG_COLOR: Color = Color::Rgb(0xbf, 0x61, 0x6a);
    const ATTRIBUTE_COLOR: Color = Color::Rgb(0xbf, 0x61, 0x6a);
    const FUNCTION_COLOR: Color = Color::Rgb(0x8f, 0xa1, 0xb3);
    const PROPERTY_COLOR: Color = Color::Rgb(0x8f, 0xa1, 0xb3);

    /// TSX overlay highlights JSX opening, closing, and self-closing tag names
    /// as `@tag` and JSX attribute names as `@attribute` (winning over the JS
    /// query's generic `@property` capture).
    #[test]
    fn tsx_jsx_tags_and_attributes_take_overlay_colors() {
        let mut reg = LangRegistry::new();
        let src = "const a = <div className=\"y\" onClick={f}>hi</div>;\nconst b = <Icon name=\"plus\" />;\nconst c = <div className=\"y\" />;\n";
        let h = highlight_text(
            &mut reg,
            LangKind::Tsx,
            src.as_bytes(),
            &compute_line_starts(src.as_bytes()),
        );
        let lines: Vec<&str> = src.lines().collect();

        // Opening and closing `div` tags on line 0.
        assert_eq!(
            span_at(&h[0], lines[0], "div").unwrap().style.fg,
            Some(TAG_COLOR)
        );
        let first = lines[0].find("div").unwrap();
        let close_off = lines[0][first + 3..].find("div").unwrap() + first + 3;
        let close_span = h[0]
            .iter()
            .find(|sp| sp.range().start <= close_off && sp.range().end >= close_off + 3)
            .expect("closing `div` span");
        assert_eq!(close_span.style.fg, Some(TAG_COLOR));

        // JSX attributes on opening and self-closing tags take @attribute.
        for name in ["className", "onClick"] {
            assert_eq!(
                span_at(&h[0], lines[0], name).unwrap().style.fg,
                Some(ATTRIBUTE_COLOR),
                "JSX attribute `{name}`"
            );
        }
        assert_eq!(
            span_at(&h[1], lines[1], "Icon").unwrap().style.fg,
            Some(TAG_COLOR)
        );
        assert_eq!(
            span_at(&h[2], lines[2], "className").unwrap().style.fg,
            Some(ATTRIBUTE_COLOR),
            "JSX overlay must win over generic @property"
        );
    }

    /// TypeScript and TSX inherit the JavaScript query's `@function`,
    /// `@property`, and `@function.method` captures.
    #[test]
    fn typescript_and_tsx_inherit_js_function_property_and_method_captures() {
        let mut reg = LangRegistry::new();
        let src =
            "const a = useMemo(() => 1);\nconst b = styles.sectionHeader;\nconst c = arr.map(f);\n";
        let ls = compute_line_starts(src.as_bytes());
        let lines: Vec<&str> = src.lines().collect();
        for kind in [LangKind::TypeScript, LangKind::Tsx] {
            let h = highlight_text(&mut reg, kind, src.as_bytes(), &ls);
            for (row, needle, want) in [
                (0, "useMemo", FUNCTION_COLOR),
                (1, "sectionHeader", PROPERTY_COLOR),
                (2, "map", FUNCTION_COLOR),
            ] {
                let sp = span_at(&h[row], lines[row], needle)
                    .unwrap_or_else(|| panic!("{kind:?}: no span for {needle}"));
                assert_eq!(sp.style.fg, Some(want), "{kind:?}: {needle}");
            }
        }
    }

    /// The issue's C++ sample (#1510): a comment, a preprocessor include,
    /// keywords, a string and a char literal, each holding a bracket.
    const CPP_SAMPLE: &str = "// greet the user (politely\n#include <string>\nint main() {\n    std::string s = \"smile :)\";\n    char c = '(';\n    return s.size() + c;\n}\n";

    /// The style of the span over `needle` on whichever line holds it.
    fn style_of(h: &[Vec<HiSpan>], src: &str, needle: &str) -> Option<Style> {
        src.lines()
            .zip(h)
            .find(|(line, _)| line.contains(needle))
            .and_then(|(line, spans)| span_at(spans, line, needle))
            .map(|sp| sp.style)
    }

    /// #1510: C++ inherits C's captures alongside its own, and both C and C++
    /// colour char literals as strings and protect brackets inside them.
    #[test]
    fn c_and_cpp_share_captures_and_protect_char_literals() {
        let mut reg = LangRegistry::new();
        let starts = compute_line_starts(CPP_SAMPLE.as_bytes());
        let (c, c_prot) =
            highlight_text_with_protected(&mut reg, LangKind::C, CPP_SAMPLE.as_bytes(), &starts);
        let (cpp, cpp_prot) =
            highlight_text_with_protected(&mut reg, LangKind::Cpp, CPP_SAMPLE.as_bytes(), &starts);

        let plain = style_for_name("").fg;
        for needle in ["// greet", "#include", "\"smile :)\"", "return", "int"] {
            let got = style_of(&cpp, CPP_SAMPLE, needle).map(|s| s.fg);
            assert!(
                got.is_some() && got != Some(plain),
                "C++ leaves {needle:?} in the plain colour"
            );
            assert_eq!(
                got,
                style_of(&c, CPP_SAMPLE, needle).map(|s| s.fg),
                "C++ colours {needle:?} as C does"
            );
        }
        assert!(style_of(&cpp, CPP_SAMPLE, "std").is_some(), "namespace");

        let at = CPP_SAMPLE.find("'('").unwrap() + 1;
        for (kind, h, protected) in [(LangKind::C, &c, &c_prot), (LangKind::Cpp, &cpp, &cpp_prot)] {
            assert_eq!(
                style_of(h, CPP_SAMPLE, "'('").map(|s| s.fg),
                style_of(h, CPP_SAMPLE, "\"smile :)\"").map(|s| s.fg),
                "{kind:?}: char literal takes the string colour"
            );
            assert!(
                protected.iter().any(|&(s, e)| s <= at && at < e),
                "{kind:?}: the '(' in a char literal is protected"
            );
        }
    }

    /// #654: Markdown in the editor was all but colourless. The block
    /// grammar's `text.*` captures had no palette role, its markers sat on the
    /// default-foreground `punctuation.special`, and no injection was ever
    /// resolved, so emphasis, code spans, links and fenced code went uncoloured
    /// too. Each element now takes a theme role, and a fence is coloured by
    /// its own language.
    #[test]
    fn markdown_elements_and_fenced_code_take_theme_styles() {
        let mut reg = LangRegistry::new();
        let src = "# Title here\n\
                   \n\
                   - item with **bold**, *slanted*, ~~gone~~ and `code`\n\
                   \n\
                   > quoted words\n\
                   \n\
                   See [the docs](https://example.com).\n\
                   \n\
                   | Head |\n\
                   | ---- |\n\
                   | `cell` |\n\
                   \n\
                   ```rust\n\
                   fn main() {}\n\
                   ```\n";
        let ls = compute_line_starts(src.as_bytes());
        let p = SyntaxPalette::BASE16;
        let h =
            highlight_text_with_palette(&mut reg, LangKind::Markdown, src.as_bytes(), &ls, &p).0;
        let lines: Vec<&str> = src.lines().collect();
        let style = |line: usize, text: &str| {
            span_at(&h[line], lines[line], text)
                .unwrap_or_else(|| panic!("no span for {text:?} on {:?}", lines[line]))
                .style
        };
        let role = |name: &str| palette_style_for_name(&p, name);
        assert_eq!(style(0, "#"), role("text.title"));
        assert_eq!(style(0, "Title"), role("text.title"));
        assert_eq!(style(2, "-"), role("text.list"));
        assert_eq!(style(2, "bold"), role("text.strong"));
        assert_eq!(style(2, "slanted"), role("text.emphasis"));
        assert_eq!(style(2, "gone"), role("text.strike"));
        assert_eq!(style(2, "code"), role("text.literal"));
        assert_eq!(style(4, ">"), role("text.quote"));
        assert_eq!(style(4, "quoted"), role("text.quote"));
        assert_eq!(style(6, "the docs"), role("text.reference"));
        assert_eq!(style(6, "https://example.com"), role("text.uri"));
        assert_eq!(style(8, "Head"), role("text.strong"));
        assert_eq!(style(10, "cell"), role("text.literal"));
        assert_eq!(
            style(13, "fn"),
            role("keyword"),
            "the rust fence is injected"
        );
        // Token for token, the fence colours as the same line would in a `.rs` file.
        let rust_src = "fn main() {}\n";
        let rust_ls = compute_line_starts(rust_src.as_bytes());
        let rust = highlight_text_with_palette(
            &mut reg,
            LangKind::Rust,
            rust_src.as_bytes(),
            &rust_ls,
            &p,
        )
        .0;
        for token in ["fn", "main"] {
            let standalone = span_at(&rust[0], "fn main() {}", token)
                .expect("rust span")
                .style;
            assert_eq!(style(13, token), standalone, "{token} in the fence");
        }
        // None of them is the plain foreground a colourless file shows.
        for name in [
            "text.title",
            "text.list",
            "text.literal",
            "text.quote",
            "text.reference",
            "text.uri",
            "text.emphasis",
            "text.strong",
            "text.strike",
        ] {
            assert_ne!(role(name), role("variable"), "{name} is styled");
        }
    }

    /// YAML front matter is handed to the YAML grammar, so its keys colour as
    /// they would in a `.yaml` file rather than as Markdown prose.
    #[test]
    fn markdown_front_matter_highlights_as_yaml() {
        let mut reg = LangRegistry::new();
        let src = "---\ntitle: Notes\n---\n\n# Notes\n";
        let ls = compute_line_starts(src.as_bytes());
        let p = SyntaxPalette::BASE16;
        let h =
            highlight_text_with_palette(&mut reg, LangKind::Markdown, src.as_bytes(), &ls, &p).0;
        let yaml_src = "title: Notes\n";
        let yaml_ls = compute_line_starts(yaml_src.as_bytes());
        let yaml = highlight_text_with_palette(
            &mut reg,
            LangKind::Yaml,
            yaml_src.as_bytes(),
            &yaml_ls,
            &p,
        )
        .0;
        let in_md = span_at(&h[1], "title: Notes", "title").expect("front matter span");
        let in_yaml = span_at(&yaml[0], "title: Notes", "title").expect("yaml span");
        assert_eq!(in_md.style, in_yaml.style);
        assert_ne!(in_md.style, palette_style_for_name(&p, "variable"));
    }

    /// The style `needle` gets on line `row` of `src` highlighted as `kind`.
    fn embedded_style(kind: LangKind, src: &str, row: usize, needle: &str) -> Option<Style> {
        let mut reg = LangRegistry::new();
        let ls = compute_line_starts(src.as_bytes());
        let p = SyntaxPalette::BASE16;
        let h = highlight_text_with_palette(&mut reg, kind, src.as_bytes(), &ls, &p).0;
        let line = src.lines().nth(row)?;
        span_at(&h[row], line, needle).map(|sp| sp.style)
    }

    const PAGE: &str = "<style>\n  body { color: red; }\n</style>\n<script>\n  const greeting = \"hello\";\n</script>\n";

    /// #1649: HTML embeds `<style>` as CSS and `<script>` according to its
    /// `type` (JS, module, JSON-LD, classic MIME params, or raw text for
    /// templates), while empty scripts and non-HTML tagged templates stay untouched.
    #[test]
    fn html_embeds_script_and_style_blocks_by_type() {
        let js = "const greeting = \"hello\";\n";
        let keyword = embedded_style(LangKind::JavaScript, js, 0, "const");
        assert!(keyword.is_some());
        assert_eq!(embedded_style(LangKind::Html, PAGE, 4, "const"), keyword);
        assert_eq!(
            embedded_style(LangKind::Html, PAGE, 4, "\"hello\""),
            embedded_style(LangKind::JavaScript, js, 0, "\"hello\"")
        );
        assert_eq!(
            embedded_style(LangKind::Html, PAGE, 3, "script"),
            embedded_style(LangKind::Html, "<p>\n", 0, "p")
        );

        let css = "  body { color: red; }\n";
        let prop = embedded_style(LangKind::Css, css, 0, "color");
        assert!(prop.is_some());
        assert_eq!(embedded_style(LangKind::Html, PAGE, 1, "color"), prop);
        assert_eq!(
            embedded_style(LangKind::Html, PAGE, 1, "body"),
            embedded_style(LangKind::Css, css, 0, "body")
        );

        let json = r#"{ "name": "croft" }"#;
        let ld = format!("<script type=\"application/ld+json\">\n{json}\n</script>\n");
        let key = embedded_style(LangKind::Json, &format!("{json}\n"), 0, "\"name\"");
        assert!(key.is_some());
        assert_eq!(embedded_style(LangKind::Html, &ld, 1, "\"name\""), key);

        for open_tag in [
            "<script type=\"module\">",
            "<script type=\"\">",
            "<script type=\"  \">",
            "<script type=''>",
            "<script type=\"text/javascript; charset=utf-8\">",
            "<script type=\" Text/JavaScript \">",
            "<script type=application/x-javascript>",
            "<script type=\"text/jscript\">",
        ] {
            let page = format!("{open_tag}\nconst x = 1;\n</script>\n");
            assert_eq!(
                embedded_style(LangKind::Html, &page, 1, "const"),
                keyword,
                "{open_tag}"
            );
        }
        let template = "<script type=\"text/template\">\nconst x = 1;\n</script>\n";
        assert_ne!(
            embedded_style(LangKind::Html, template, 1, "const"),
            keyword,
            "a template is not JavaScript"
        );

        // Empty script and non-HTML tagged templates remain unchanged.
        let empty = "<script></script>\n<h1>Title</h1>\n";
        assert_eq!(
            embedded_style(LangKind::Html, empty, 1, "h1"),
            embedded_style(LangKind::Html, "<h1>Title</h1>\n", 0, "h1")
        );
        let tagged = "const s = css`a { color: red }`;\n";
        assert_ne!(
            embedded_style(LangKind::JavaScript, tagged, 0, "color"),
            embedded_style(LangKind::Css, "a { color: red }\n", 0, "color"),
        );
    }

    const VUE: &str = "<template>\n  <p class=\"msg\">{{ msg }}</p>\n</template>\n<script setup lang=\"ts\">\nconst count: number = 1;\n</script>\n<style scoped>\np { color: red; }\n</style>\n";

    /// #1632: Vue and Svelte components highlight templates as HTML, styles as
    /// CSS, and scripts according to `lang` (`ts`, `tsx`, `js`, or default JS),
    /// whereas plain HTML ignores a `<script lang="ts">` attribute.
    #[test]
    fn vue_and_svelte_embed_template_script_and_style_unlike_plain_html() {
        let ts = "const count: number = 1;\n";
        let number = embedded_style(LangKind::TypeScript, ts, 0, "number");
        assert!(number.is_some());
        assert_eq!(embedded_style(LangKind::Vue, VUE, 4, "number"), number);
        assert_eq!(
            embedded_style(LangKind::Vue, VUE, 4, "const"),
            embedded_style(LangKind::TypeScript, ts, 0, "const")
        );
        assert_eq!(
            embedded_style(LangKind::Vue, VUE, 1, "p"),
            embedded_style(LangKind::Html, "<p>\n", 0, "p")
        );
        assert_eq!(
            embedded_style(LangKind::Vue, VUE, 7, "color"),
            embedded_style(LangKind::Css, "p { color: red; }\n", 0, "color")
        );
        assert!(embedded_style(LangKind::Vue, VUE, 7, "color").is_some());

        let svelte = "<script>\n  let name = \"world\";\n</script>\n<h1>Hello {name}!</h1>\n";
        assert_eq!(
            embedded_style(LangKind::Svelte, svelte, 1, "let"),
            embedded_style(LangKind::JavaScript, "let name = \"world\";\n", 0, "let")
        );
        assert!(embedded_style(LangKind::Svelte, svelte, 1, "let").is_some());

        let tsx = "<script lang=\"tsx\">\nconst n: number = 1;\n</script>\n";
        assert_eq!(
            embedded_style(LangKind::Vue, tsx, 1, "number"),
            embedded_style(LangKind::Tsx, "const n: number = 1;\n", 0, "number")
        );
        let js_lang = "<script lang=\"js\">\nconst n = 1;\n</script>\n";
        assert_eq!(
            embedded_style(LangKind::Vue, js_lang, 1, "const"),
            embedded_style(LangKind::JavaScript, "const n = 1;\n", 0, "const")
        );

        // Plain HTML does not interpret `lang="ts"` as TypeScript.
        let html_lang = "<script lang=\"ts\">\nconst n: number = 1;\n</script>\n";
        assert_eq!(
            embedded_style(LangKind::Html, html_lang, 1, "const"),
            embedded_style(LangKind::JavaScript, "const n = 1;\n", 0, "const")
        );
        assert_ne!(
            embedded_style(LangKind::Html, html_lang, 1, "number"),
            embedded_style(LangKind::TypeScript, "const n: number = 1;\n", 0, "number")
        );
    }

    /// #197, #1226: bundled grammars (XML, Lua, Java, Ruby, C#, SQL, Make,
    /// Dockerfile) load and highlight their tokens and keywords.
    #[test]
    fn bundled_grammars_highlight_expected_tokens() {
        let mut reg = LangRegistry::default();
        let xml = "<config version=\"1.2\">\n  <name enabled=\"true\">demo</name>\n</config>\n";
        let h_xml = highlight_text(
            &mut reg,
            LangKind::Xml,
            xml.as_bytes(),
            &compute_line_starts(xml.as_bytes()),
        );
        assert!(!h_xml[0].is_empty() && !h_xml[1].is_empty());

        let lua = "local function greet(name)\n    -- comment\n    if name then\n        return 42\n    end\nend\n";
        let lua_ls = compute_line_starts(lua.as_bytes());
        let h_lua = highlight_text(&mut reg, LangKind::Lua, lua.as_bytes(), &lua_ls);
        assert_eq!(h_lua.len(), lua_ls.len());
        let lua_lines: Vec<&str> = lua.lines().collect();
        for (row, tok) in [
            (0, "local"),
            (0, "greet"),
            (1, "-- comment"),
            (2, "if"),
            (2, "then"),
            (3, "return"),
            (3, "42"),
        ] {
            assert!(
                span_at(&h_lua[row], lua_lines[row], tok).is_some(),
                "lua {tok}"
            );
        }

        let p = SyntaxPalette::BASE16;
        let kw_style = palette_style_for_name(&p, "keyword");
        for (kind, src, keyword) in [
            (LangKind::Java, "class A { int x = 1; }\n", "class"),
            (LangKind::Ruby, "def greet\n  puts 1\nend\n", "def"),
            (LangKind::CSharp, "public class A { }\n", "class"),
            (
                LangKind::Sql,
                "SELECT id FROM users WHERE id = 1;\n",
                "SELECT",
            ),
            (LangKind::Make, "ifeq ($(CC),gcc)\nendif\n", "ifeq"),
            (LangKind::Dockerfile, "FROM alpine\nRUN echo hi\n", "FROM"),
        ] {
            let ls = compute_line_starts(src.as_bytes());
            let h = highlight_text_with_palette(&mut reg, kind, src.as_bytes(), &ls, &p).0;
            let line0 = src.lines().next().unwrap();
            let span = span_at(&h[0], line0, keyword)
                .unwrap_or_else(|| panic!("{kind:?}: no span on {keyword:?}"));
            assert_eq!(span.style, kw_style, "{kind:?}: {keyword:?}");
        }
    }

    /// #578: CodeQL `.ql` and `.dbscheme` grammars assign distinct roles to
    /// comments, keywords, attributes, tables, columns, and types.
    #[test]
    fn codeql_and_dbscheme_grammars_assign_distinct_roles() {
        let mut reg = LangRegistry::new();
        let p = SyntaxPalette::BASE16;

        let ql = "// finds calls\nclass Call extends Expr {\n  Call() { this = this }\n}\n";
        let h_ql = highlight_text_with_palette(
            &mut reg,
            LangKind::Ql,
            ql.as_bytes(),
            &compute_line_starts(ql.as_bytes()),
            &p,
        )
        .0;
        let ql_lines: Vec<&str> = ql.lines().collect();
        let comment = span_at(&h_ql[0], ql_lines[0], "// finds calls").expect("comment");
        let keyword = span_at(&h_ql[1], ql_lines[1], "class").expect("keyword");
        let class = span_at(&h_ql[1], ql_lines[1], "Call").expect("class");
        assert_eq!(comment.style, palette_style_for_name(&p, "comment"));
        assert_eq!(keyword.style, palette_style_for_name(&p, "keyword"));
        assert_eq!(class.style, palette_style_for_name(&p, "type"));
        assert_ne!(keyword.style, class.style);

        let db = "// files\n#keyset[id]\nfiles(unique int id: @file, string name: string ref);\n";
        let h_db = highlight_text_with_palette(
            &mut reg,
            LangKind::Dbscheme,
            db.as_bytes(),
            &compute_line_starts(db.as_bytes()),
            &p,
        )
        .0;
        let db_lines: Vec<&str> = db.lines().collect();
        for (row, text, role) in [
            (0, "// files", "comment"),
            (1, "keyset", "attribute"),
            (2, "files", "function"),
            (2, "unique", "keyword"),
            (2, "int", "type.builtin"),
            (2, "@file", "type"),
            (2, "name", "property"),
        ] {
            let sp = span_at(&h_db[row], db_lines[row], text)
                .unwrap_or_else(|| panic!("no span for {text}"));
            assert_eq!(sp.style, palette_style_for_name(&p, role), "{text}");
        }
    }

    /// #1465: SQL and Dockerfile comments keep the comment style after
    /// dropping trailing `@spell` tags while adjacent keywords keep theirs.
    #[test]
    fn sql_and_dockerfile_comments_and_adjacent_code_highlight_correctly() {
        let p = SyntaxPalette::BASE16;
        let comment = palette_style_for_name(&p, "comment");
        let keyword = palette_style_for_name(&p, "keyword");
        let mut reg = LangRegistry::new();

        let cases = [
            (
                LangKind::Sql,
                "-- line comment\nSELECT 1; -- trailing comment\n/* block comment */\nSELECT 2;\n",
                &[
                    (0usize, "-- line comment"),
                    (1, "-- trailing comment"),
                    (2, "/* block comment */"),
                ][..],
                1usize,
                "SELECT",
            ),
            (
                LangKind::Dockerfile,
                "# line comment\nFROM alpine:3.20\n# install curl\nRUN apk add curl\n",
                &[(0, "# line comment"), (2, "# install curl")][..],
                1,
                "FROM",
            ),
        ];
        for (kind, src, comments, kw_row, kw_word) in cases {
            let ls = compute_line_starts(src.as_bytes());
            let h = highlight_text_with_palette(&mut reg, kind, src.as_bytes(), &ls, &p).0;
            let lines: Vec<&str> = src.lines().collect();
            for &(row, text) in comments {
                let span = span_at(&h[row], lines[row], text)
                    .unwrap_or_else(|| panic!("{kind:?}: no span on {text:?}"));
                assert_eq!(span.style, comment, "{kind:?}: {text:?} is a comment");
            }
            let kw_span = span_at(&h[kw_row], lines[kw_row], kw_word)
                .unwrap_or_else(|| panic!("{kind:?}: no span on {kw_word:?}"));
            assert_eq!(kw_span.style, keyword, "{kind:?}: {kw_word:?}");
        }
    }

    /// Incremental `compute_input_edit` + `parse_tree_incremental` must match a
    /// fresh parse across ASCII, multiline, and multibyte edits, and windowed
    /// `highlight_tree_with_protected` must match full-file spans inside the
    /// window (even when multiline strings and `locals` scopes cross the start).
    #[test]
    fn incremental_tree_edit_and_windowed_highlight_match_full_parse() {
        let base = "fn alpha(param: &str) -> usize {\n\
            let banner = \"line one\n\
            line two\";\n\
            let n = param.len();\n\
            n + banner.len()\n\
        }\n\
        fn beta(item: i32) -> i32 {\n\
            let doubled = item * 2;\n\
            doubled + item\n\
        }\n";

        let edits = [
            // Single-char ASCII insert
            base.replace("item * 2", "item * 20"),
            // Pure EOF append (`prefix == old.len()`)
            format!("{base}const TAIL: i32 = 1;"),
            // Pure EOF truncation (`prefix == new.len()`)
            base[..base.len() - 12].to_string(),
            // Truncation to empty buffer
            String::new(),
            // Multiline deletion & replacement
            base.replace("let doubled = item * 2;\n    doubled + item", "item + 1"),
            // Multibyte UTF-8 edit inside string
            base.replace("line two", "line 🚀 東京"),
            // Shared UTF-8 lead byte (`é` 0xC3 0xA9 -> `è` 0xC3 0xA8)
            base.replace("line two", "café"),
        ];
        // Shared lead-byte transition directly via `compute_input_edit`
        assert!(
            compute_input_edit(
                "let s = \"café\";".as_bytes(),
                "let s = \"cafè\";".as_bytes()
            )
            .is_some()
        );
        assert!(compute_input_edit(b"value = 1", b"value = 12").is_some());
        assert!(compute_input_edit(b"value = 12", b"value = 1").is_some());
        assert!(compute_input_edit(b"", b"fn x() {}").is_some());

        let base_tree =
            parse_tree_incremental(LangKind::Rust, base.as_bytes(), None, None).expect("base tree");
        for edited in edits {
            let inc_tree = parse_tree_incremental(
                LangKind::Rust,
                edited.as_bytes(),
                Some((&base_tree, base.as_bytes())),
                None,
            )
            .expect("incremental tree");
            let fresh_tree = parse_tree_incremental(LangKind::Rust, edited.as_bytes(), None, None)
                .expect("fresh tree");
            assert_eq!(
                inc_tree.root_node().to_sexp(),
                fresh_tree.root_node().to_sexp(),
                "incremental AST must match fresh parse"
            );

            let ls = compute_line_starts(edited.as_bytes());
            let inc_hi = highlight_tree_with_protected(
                LangKind::Rust,
                &inc_tree,
                edited.as_bytes(),
                &ls,
                None,
                None,
            )
            .expect("incremental highlight");
            let fresh_hi = highlight_tree_with_protected(
                LangKind::Rust,
                &fresh_tree,
                edited.as_bytes(),
                &ls,
                None,
                None,
            )
            .expect("fresh highlight");
            assert_eq!(inc_hi.0, fresh_hi.0, "spans must match full parse");
            assert_eq!(inc_hi.1, fresh_hi.1, "protected spans must match");
        }

        // Windowed highlight starting mid-function (inside multiline string and
        // after `param` binding) must match full-file spans on every row in range.
        let ls = compute_line_starts(base.as_bytes());
        let full = highlight_tree_with_protected(
            LangKind::Rust,
            &base_tree,
            base.as_bytes(),
            &ls,
            None,
            None,
        )
        .expect("full highlight");
        let lo_line = 2; // "line two\";" inside alpha(), after `param` declaration
        let hi_line = 6; // up to fn beta
        let win_bytes = ls[lo_line]..ls[hi_line];
        let windowed = highlight_tree_with_protected(
            LangKind::Rust,
            &base_tree,
            base.as_bytes(),
            &ls,
            Some(HighlightWindow::Viewport(win_bytes.clone())),
            None,
        )
        .expect("windowed highlight");
        for line in lo_line..hi_line {
            assert_eq!(
                windowed.0[line], full.0[line],
                "windowed spans on line {line} must match full-file spans"
            );
        }
        let expected_protected: Vec<(usize, usize)> = full
            .1
            .iter()
            .copied()
            .filter_map(|(s, e)| {
                let cs = s.max(win_bytes.start);
                let ce = e.min(win_bytes.end);
                (cs < ce).then_some((cs, ce))
            })
            .collect();
        assert_eq!(
            windowed.1, expected_protected,
            "windowed protected ranges must equal full-file protected ranges clipped to the window"
        );
        assert!(
            windowed.0[0].is_empty() && windowed.0[hi_line + 1].is_empty(),
            "lines outside the window stay empty"
        );
    }

    /// #1066: shell dotfiles and `#!` shebang scripts pick their grammar
    /// without an extension, while an explicit `plaintext` file association
    /// still overrides the shebang.
    #[test]
    fn shebangs_and_shell_dotfiles_highlight_without_extension() {
        for dotfile in [".bashrc", ".bash_profile", ".profile", ".zshrc", ".envrc"] {
            assert_eq!(
                lang_for_path(std::path::Path::new(dotfile)),
                Some(LangKind::Bash),
                "{dotfile}"
            );
        }
        assert_eq!(
            lang_for_path_and_first_line(
                std::path::Path::new("/tmp/bin/run"),
                Some("#!/usr/bin/env python3"),
            ),
            Some(LangKind::Python)
        );
        assert_eq!(
            lang_for_path_and_first_line(
                std::path::Path::new("/tmp/bin/deploy"),
                Some("#!/bin/bash"),
            ),
            Some(LangKind::Bash)
        );
        assert_eq!(
            lang_for_path_and_first_line(
                std::path::Path::new("/tmp/bin/tool"),
                Some("#!/usr/bin/env ruby"),
            ),
            Some(LangKind::Ruby)
        );
        assert_eq!(
            lang_for_path_and_first_line(
                std::path::Path::new("/tmp/notes"),
                Some("plain text first line"),
            ),
            None
        );

        let root = std::path::PathBuf::from("/tmp/croft-1066-assoc-test");
        let mut map = std::collections::BTreeMap::new();
        map.insert(String::from("deploy"), String::from("plaintext"));
        set_file_associations(&root, &map);
        assert_eq!(
            lang_for_path_and_first_line(&root.join("deploy"), Some("#!/bin/bash")),
            None,
            "explicit plaintext association must override shebang"
        );
        set_file_associations(&root, &std::collections::BTreeMap::new());
    }

    /// Two-stage `protected_ranges_for_tree` matches full-document
    /// `highlight_tree_with_protected` byte-for-byte across languages with
    /// raw strings, template interpolations, JSON property keys, and comments.
    #[test]
    fn protected_ranges_for_tree_matches_full_highlight_across_languages() {
        let cases: &[(LangKind, &str)] = &[
            (
                LangKind::Rust,
                "/// doc ( [ {\nfn f() {\n    let s = \"hello ( ] }\";\n    let r = r#\"raw { }\"#; // end (\n}\n",
            ),
            (
                LangKind::TypeScript,
                "const msg = `hi ${foo({ a: \"x\" })}!`;\n// comment [ ]\nconst s = \"str ( )\";\n",
            ),
            (
                LangKind::Json,
                "{\n  \"key (not protected)\": \"value (protected)\",\n  \"arr\": [1, \"two\"]\n}\n",
            ),
            (
                LangKind::Python,
                "# comment (\ndef f(x):\n    return f\"val={x + (1)}\" + 'plain [ ]'\n",
            ),
        ];
        for &(kind, src) in cases {
            let tree = parse_tree_incremental(kind, src.as_bytes(), None, None).expect("parse");
            let ls = compute_line_starts(src.as_bytes());
            let full = highlight_tree_with_protected(kind, &tree, src.as_bytes(), &ls, None, None)
                .expect("full highlight");
            let fast =
                protected_ranges_for_tree(kind, &tree, src.as_bytes(), None).expect("protected");
            assert_eq!(
                fast, full.1,
                "protected_ranges_for_tree mismatch for {kind:?}"
            );
        }
    }

    /// `decode_semantic_tokens` caches the line slice and ASCII check per line
    /// and advances its UTF-16 cursor accurately across ASCII and multi-byte
    /// lines (including surrogate-pair emoji).
    #[test]
    fn decode_semantic_tokens_handles_multi_token_ascii_and_unicode_lines() {
        let src = "let foo = bar + baz;\nlet 🚀 = café + x;\nlet end = ok;\n";
        let ls = compute_line_starts(src.as_bytes());
        let legend = vec!["variable".to_string()];
        // Line 0 (ASCII): `foo` @ 4..7, `bar` @ 10..13, `baz` @ 16..19
        // Line 1 (UTF-16): `🚀` is 2 UTF-16 units (4 bytes) at u16 col 4;
        // `café` starts at u16 col 9 (byte 11), len 4 (byte len 5);
        // `x` starts at u16 col 16 (byte 19), len 1.
        // Line 2 (ASCII): `end` @ 4..7, `ok` @ 10..12
        let data = vec![
            0, 4, 3, 0, 0, // foo
            0, 6, 3, 0, 0, // bar
            0, 6, 3, 0, 0, // baz
            1, 9, 4, 0, 0, // café
            0, 7, 1, 0, 0, // x
            1, 4, 3, 0, 0, // end
            0, 6, 2, 0, 0, // ok
        ];
        let spans = decode_semantic_tokens(&data, &legend, src.as_bytes(), &ls);
        let extract = |line: usize| -> Vec<&str> {
            let line_start = ls[line];
            let line_end = ls.get(line + 1).map_or(src.len(), |&n| n - 1);
            let line_str = &src[line_start..line_end];
            spans[line]
                .iter()
                .map(|s| &line_str[s.start as usize..s.end as usize])
                .collect()
        };
        assert_eq!(extract(0), vec!["foo", "bar", "baz"]);
        assert_eq!(extract(1), vec!["café", "x"]);
        assert_eq!(extract(2), vec!["end", "ok"]);
    }

    /// #1632: every file type listed in the issue resolves to its own language
    /// (never Plain Text), carries a human label, and highlights keywords/tokens.
    #[test]
    fn issue_1632_languages_resolve_and_highlight() {
        let files = [
            ("App.vue", LangKind::Vue, "Vue"),
            ("Counter.svelte", LangKind::Svelte, "Svelte"),
            ("Page.astro", LangKind::Astro, "Astro"),
            ("index.php", LangKind::Php, "PHP"),
            ("Main.kt", LangKind::Kotlin, "Kotlin"),
            ("build.gradle.kts", LangKind::Kotlin, "Kotlin"),
            ("main.swift", LangKind::Swift, "Swift"),
            ("app.dart", LangKind::Dart, "Dart"),
            ("hello.ex", LangKind::Elixir, "Elixir"),
            ("Main.hs", LangKind::Haskell, "Haskell"),
            ("main.zig", LangKind::Zig, "Zig"),
            ("stats.R", LangKind::R, "R"),
            ("schema.graphql", LangKind::GraphQl, "GraphQL"),
            ("api.proto", LangKind::Protobuf, "Protocol Buffers"),
            ("main.tf", LangKind::Hcl, "Terraform / HCL"),
            ("app.ini", LangKind::Ini, "INI"),
        ];
        for (name, expected, label) in files {
            let got = lang_for_path(std::path::Path::new(name));
            assert_eq!(got, Some(expected), "{name}");
            assert_eq!(language_label(got), label, "{name}");
        }

        // Uppercase `.C` stays C++ while `.c` stays C.
        assert_eq!(lang_for_extension("C"), Some(LangKind::Cpp));
        assert_eq!(lang_for_extension("c"), Some(LangKind::C));

        let samples = [
            (
                LangKind::Php,
                "<?php\nfunction greet($name) { return \"hi\"; }\n",
                1,
                "function",
                "keyword",
            ),
            (
                LangKind::Kotlin,
                "data class User(val id: Int)\n",
                0,
                "class",
                "keyword",
            ),
            (
                LangKind::Swift,
                "struct Point { let x: Double }\n",
                0,
                "struct",
                "keyword",
            ),
            (
                LangKind::Dart,
                "class WidgetApp extends StatelessWidget {}\n",
                0,
                "class",
                "keyword",
            ),
            (
                LangKind::Elixir,
                "defmodule Hello do\n  def run, do: :ok\nend\n",
                0,
                "defmodule",
                "keyword",
            ),
            (
                LangKind::Hcl,
                "resource \"aws_s3_bucket\" \"b\" {\n  acl = \"private\"\n}\n",
                0,
                "resource",
                "keyword",
            ),
            (
                LangKind::GraphQl,
                "type Query {\n  user(id: ID!): User\n}\n",
                0,
                "type",
                "keyword",
            ),
            (
                LangKind::Protobuf,
                "syntax = \"proto3\";\nmessage User { string name = 1; }\n",
                1,
                "message",
                "keyword",
            ),
            (
                LangKind::Ini,
                "[database]\nhost = localhost\n",
                0,
                "[database]",
                "type",
            ),
            (
                LangKind::Haskell,
                "module Main where\nmain :: IO ()\n",
                0,
                "module",
                "keyword",
            ),
            (
                LangKind::Zig,
                "pub fn main() void {\n  const x: u32 = 1;\n}\n",
                0,
                "fn",
                "keyword",
            ),
            (
                LangKind::R,
                "compute <- function(x) { return(TRUE) }\n",
                0,
                "function",
                "keyword",
            ),
        ];
        let p = SyntaxPalette::BASE16;
        for (kind, src, row, token, role) in samples {
            let mut reg = LangRegistry::new();
            let ls = compute_line_starts(src.as_bytes());
            let (lines, _prot) =
                highlight_text_with_palette(&mut reg, kind, src.as_bytes(), &ls, &p);
            let line_str = src.lines().nth(row).unwrap();
            let span = span_at(&lines[row], line_str, token)
                .unwrap_or_else(|| panic!("{kind:?}: no span on {token:?}"));
            assert_eq!(
                span.style,
                palette_style_for_name(&p, role),
                "{kind:?}: {token:?} should colour as {role}"
            );
        }
    }

    /// #1632: Astro highlights `---` frontmatter as TypeScript and the template
    /// body as HTML + `<script>`/`<style>`.
    #[test]
    fn astro_component_highlights_ts_frontmatter_and_html_body() {
        let astro = "---\nconst count: number = 1;\n---\n<main class=\"box\">\n  <p>{count}</p>\n</main>\n<style>\np { color: red; }\n</style>\n";
        let ts = "const count: number = 1;\n";
        assert_eq!(
            embedded_style(LangKind::Astro, astro, 1, "const"),
            embedded_style(LangKind::TypeScript, ts, 0, "const")
        );
        assert_eq!(
            embedded_style(LangKind::Astro, astro, 1, "number"),
            embedded_style(LangKind::TypeScript, ts, 0, "number")
        );
        assert_eq!(
            embedded_style(LangKind::Astro, astro, 3, "main"),
            embedded_style(LangKind::Html, "<main>\n", 0, "main")
        );
        assert_eq!(
            embedded_style(LangKind::Astro, astro, 7, "color"),
            embedded_style(LangKind::Css, "p { color: red; }\n", 0, "color")
        );
    }

    /// Extension queries use a bundled parser and stay inside their own folder.
    #[test]
    fn grammar_queries_reuse_a_parser_and_respect_disable_and_file_boundaries() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("invoice");
        std::fs::create_dir(&dir).unwrap();
        let source = r#"
id = "invoice-tools"
name = "Invoice Tools"
api_version = 1

[[grammars]]
id = "invoice"
extensions = ["invoice"]
parser = "json"
highlights = "colors.scm"
"#;
        let path = dir.join("colors.scm");
        std::fs::write(&path, "(number) @keyword").unwrap();
        let sources = [(dir.clone(), source.to_string())];
        reload_user_grammars(&sources);
        let kind = lang_for_extension("invoice").unwrap();
        let src = b"42";
        let palette = SyntaxPalette::BASE16;
        let (lines, _) =
            highlight_text_with_palette(&mut LangRegistry::new(), kind, src, &[0], &palette);
        assert_eq!(
            lines[0][0].style,
            palette_style_for_name(&palette, "keyword")
        );
        assert!(language_for(kind).is_some());

        reload_enabled_grammars(&sources, &["invoice-tools".to_owned()].into());
        assert_eq!(lang_for_extension("invoice"), None);
        std::fs::remove_file(&path).unwrap();
        let outside = root.path().join("another.scm");
        std::fs::write(&outside, "(number) @type").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, &path).unwrap();
        reload_user_grammars(&sources);
        let kind = lang_for_extension("invoice").unwrap();
        let (lines, _) =
            highlight_text_with_palette(&mut LangRegistry::new(), kind, src, &[0], &palette);
        assert!(
            lines[0].is_empty(),
            "a query outside the folder is not used"
        );
        reload_user_grammars(&[]);
    }

    /// Two extensions cannot share a language: the first one keeps it, with
    /// its own comment marks, and a language-server restart changes neither.
    #[test]
    fn a_language_has_one_owner_and_a_later_launch_table_is_ignored() {
        let source = |id: &str, ext: &str, mark: &str| {
            let toml = format!(
                "id = \"{id}\"\nname = \"X\"\napi_version = 1\n[[grammars]]\nid = \"invoice\"\n\
                 extensions = [\"{ext}\"]\nkeywords = [\"due\"]\nline_comments = [\"{mark}\"]\n"
            );
            (std::path::PathBuf::from(id), toml)
        };
        let both = [source("one", "inv", "#"), source("two", "invc", ";")];
        reload_user_grammars(&both);
        assert_eq!(lang_for_extension("inv"), Some(LangKind::Custom("invoice")));
        assert_eq!(lang_for_extension("invc"), None);
        assert_eq!(custom_line_comment("invoice"), Some("#"));
        load_enabled_grammars_once(&both[1..], &Default::default());
        assert_eq!(custom_line_comment("invoice"), Some("#"));
        reload_enabled_grammars(&both, &["one".to_owned()].into());
        assert_eq!(custom_line_comment("invoice"), Some(";"));
        reload_user_grammars(&[]);
    }

    /// Workers can discard stale token passes just like incremental parses.
    #[test]
    fn cancelled_token_grammar_does_not_publish_a_partial_frame() {
        let cancelled = std::sync::atomic::AtomicUsize::new(1);
        assert!(
            highlight_text_with_protected_cancel(
                &mut LangRegistry::new(),
                LangKind::Kotlin,
                b"val x = 0",
                &[0],
                Some(&cancelled)
            )
            .is_none()
        );
    }

    /// #1632: an extension declaring `[[grammars]]` registers its file type,
    /// status-bar label, comments, and syntax highlighting at runtime.
    #[test]
    fn extension_contributed_grammar_registers_and_highlights_its_file_type() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = r#"
id = "lang-gleam"
name = "Gleam"
api_version = 1

[[grammars]]
id = "gleam"
name = "Gleam"
extensions = ["gleam"]
filenames = ["Gleamfile"]
line_comments = ["//"]
keywords = ["pub", "fn", "let", "case"]
types = ["Int", "String"]
constants = ["True", "False"]
"#;
        reload_user_grammars(&[(dir.path().to_path_buf(), manifest.to_string())]);
        let kind = lang_for_extension("gleam").expect(".gleam resolves to custom grammar");
        assert_eq!(kind, LangKind::Custom("gleam"));
        assert_eq!(
            lang_for_path(std::path::Path::new("src/Gleamfile")),
            Some(LangKind::Custom("gleam"))
        );
        assert_eq!(
            lang_for_language_id("gleam"),
            Some(LangKind::Custom("gleam"))
        );
        assert_eq!(language_label(Some(kind)), "Gleam");
        assert_eq!(custom_line_comment("gleam"), Some("//"));

        let src = "// TODO: ship\npub fn add(x: Int) { let ok = True }\n";
        let p = SyntaxPalette::BASE16;
        let mut reg = LangRegistry::new();
        let ls = compute_line_starts(src.as_bytes());
        let (lines, prot) = highlight_text_with_palette(&mut reg, kind, src.as_bytes(), &ls, &p);
        assert!(!prot.is_empty(), "comment range is protected");
        let line1 = src.lines().nth(1).unwrap();
        assert_eq!(
            span_at(&lines[1], line1, "pub").unwrap().style,
            palette_style_for_name(&p, "keyword")
        );
        assert_eq!(
            span_at(&lines[1], line1, "Int").unwrap().style,
            palette_style_for_name(&p, "type")
        );
        assert_eq!(
            span_at(&lines[1], line1, "True").unwrap().style,
            palette_style_for_name(&p, "constant")
        );

        // Clearing extensions restores plain text for `.gleam`.
        reload_user_grammars(&[]);
        assert_eq!(lang_for_extension("gleam"), None);
    }
}

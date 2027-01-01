//! Declarative extension manifests (`extension.toml`).
//!
//! A croft extension is described by a TOML manifest with two Tier-0 (pure
//! data) blocks: `[[languages]]` (a language identity — its lsp id, file
//! extensions, project-root markers, server family) and `[[language_servers]]`
//! (a server and the languages it serves). The bundled Python/TypeScript/Rust/Go
//! servers and the core language identities are expressed as manifests in
//! exactly the format a third-party extension uses; the registry and language
//! table are built by loading them plus any user extensions under
//! `~/.config/croft/extensions/`, instead of hardcoding the data in Rust.
//!
//! Strings parsed from a manifest are interned to `&'static` (via [`intern`]):
//! server/package names live for the whole process (the install path keys a
//! `static` set on them and moves them into background threads), so a leak-once
//! intern is the right representation and keeps `ServerConfig`/`Provision`
//! `Copy`-friendly and the install path untouched.

pub mod config;
pub mod languages;
pub mod provision;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::ext_manifest::config::{Language, ServerConfig};
use crate::ext_manifest::provision::{ArchiveKind, Provision};

/// Bundled (first-party) extension manifests, embedded so they ship in the
/// binary and load identically on every host. The same declarative
/// `extension.toml` format a third-party extension uses. `core-languages`
/// declares the file-type identities for formats with no bundled server.
pub const BUNDLED_MANIFESTS: &[&str] = &[
    include_str!("../assets/extensions/core-languages/extension.toml"),
    include_str!("../assets/extensions/pdf/extension.toml"),
    include_str!("../assets/extensions/csv/extension.toml"),
    include_str!("../assets/extensions/vim/extension.toml"),
    include_str!("../assets/extensions/lsp-python/extension.toml"),
    include_str!("../assets/extensions/lsp-typescript/extension.toml"),
    include_str!("../assets/extensions/lsp-rust/extension.toml"),
    include_str!("../assets/extensions/lsp-go/extension.toml"),
    include_str!("../assets/extensions/lsp-yaml/extension.toml"),
    include_str!("../assets/extensions/lsp-json/extension.toml"),
    include_str!("../assets/extensions/lsp-html/extension.toml"),
    include_str!("../assets/extensions/lsp-css/extension.toml"),
    include_str!("../assets/extensions/lsp-angular/extension.toml"),
    include_str!("../assets/extensions/lsp-tailwindcss/extension.toml"),
    include_str!("../assets/extensions/lsp-bash/extension.toml"),
    include_str!("../assets/extensions/lsp-toml/extension.toml"),
    include_str!("../assets/extensions/lsp-cpp/extension.toml"),
    include_str!("../assets/extensions/lsp-lua/extension.toml"),
    include_str!("../assets/extensions/lsp-markdown/extension.toml"),
    include_str!("../assets/extensions/lsp-java/extension.toml"),
    include_str!("../assets/extensions/lsp-ruby/extension.toml"),
    include_str!("../assets/extensions/lsp-csharp/extension.toml"),
    include_str!("../assets/extensions/lsp-sql/extension.toml"),
    include_str!("../assets/extensions/lsp-docker/extension.toml"),
    include_str!("../assets/extensions/lsp-makefile/extension.toml"),
    include_str!("../assets/extensions/dap-python/extension.toml"),
    include_str!("../assets/extensions/dap-lldb/extension.toml"),
    include_str!("../assets/extensions/dap-js/extension.toml"),
    include_str!("../assets/extensions/dap-go/extension.toml"),
    include_str!("../assets/extensions/dap-dotnet/extension.toml"),
    // Runner order is detection priority: cargo, then the JS runners, then
    // pytest — a mixed repo's root is usually the crate.
    include_str!("../assets/extensions/test-cargo/extension.toml"),
    include_str!("../assets/extensions/test-vitest/extension.toml"),
    include_str!("../assets/extensions/test-jest/extension.toml"),
    include_str!("../assets/extensions/test-node/extension.toml"),
    include_str!("../assets/extensions/test-mocha/extension.toml"),
    include_str!("../assets/extensions/test-pytest/extension.toml"),
    include_str!("../assets/extensions/test-go/extension.toml"),
    include_str!("../assets/extensions/test-dotnet/extension.toml"),
    include_str!("../assets/extensions/themes/extension.toml"),
];

/// The curated MCP-server catalog: vetted sidecars a user can *add* from the
/// Extensions panel (Available → Add → Installed). Unlike [`BUNDLED_MANIFESTS`]
/// these are NOT loaded as active extensions; adding one writes its manifest
/// into the user extensions dir, after which it loads like any installed
/// extension. Same `extension.toml` format. Each is a keyless (or opt-in)
/// server croft can drive through its single-argument command model.
pub const CATALOG_MANIFESTS: &[&str] = &[
    include_str!("../assets/catalog/mcp-fetch/extension.toml"),
    include_str!("../assets/catalog/mcp-time/extension.toml"),
    include_str!("../assets/catalog/mcp-markitdown/extension.toml"),
    include_str!("../assets/catalog/csvlens/extension.toml"),
];

/// A parsed `extension.toml`. Only the fields phase B1 consumes are modelled;
/// unknown keys are ignored so the format can grow without breaking old builds.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ExtensionManifest {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub builtin: bool,
    /// Infrastructure extensions (e.g. `core-languages`) set this so they don't
    /// appear in the user-facing Extensions panel.
    #[serde(default)]
    pub hidden: bool,
    /// The manifest format, and for an extension with a [`runtime`](Self::runtime)
    /// the protocol its program speaks.
    pub api_version: u32,
    /// The extension's own version, the one the signed index lists. It names
    /// the folder its program is unpacked in, so a [`runtime`](Self::runtime)
    /// needs one.
    #[serde(default)]
    pub version: Option<String>,
    /// The program this extension brings (#3095), if it is more than data.
    #[serde(default)]
    pub runtime: Option<RuntimeDecl>,
    #[serde(default)]
    pub languages: Vec<LanguageDecl>,
    #[serde(default)]
    pub language_servers: Vec<LanguageServerDecl>,
    /// Color themes this extension contributes. An extension can ship languages,
    /// servers, AND/OR themes; a pure theme extension declares only these.
    #[serde(default)]
    pub themes: Vec<ThemeDecl>,
    /// Debug adapters this extension contributes. Each maps a set of file
    /// extensions to one of croft's built-in launch mechanisms (its `kind`).
    /// Disabling the extension stops F5 from offering that debugger.
    #[serde(default)]
    pub debug_adapters: Vec<DebugAdapterDecl>,
    /// Test runners this extension contributes. Each maps workspace marker
    /// files (and/or package.json dependency names) to one of croft's built-in
    /// run mechanisms (its `kind`). Disabling the extension stops the Testing
    /// view from detecting that runner's projects.
    #[serde(default)]
    pub test_runners: Vec<TestRunnerDecl>,
    /// MCP sidecar servers this extension contributes (Tier-1 extensions). Each
    /// is a local process croft spawns lazily and drives over JSON-RPC/NDJSON
    /// stdio. Paired with [`commands`](Self::commands) that invoke their tools.
    #[serde(default)]
    pub mcp_servers: Vec<McpServerDecl>,
    /// Palette commands this extension contributes. Each invokes one tool on one
    /// of this extension's [`mcp_servers`](Self::mcp_servers); registered eagerly
    /// in the command palette, the server is spawned lazily on first invocation.
    #[serde(default)]
    pub commands: Vec<CommandDecl>,
    /// External viewers this extension contributes (#465): a terminal program
    /// that opens a file kind in a pane of its own, such as csvlens for CSV.
    #[serde(default)]
    pub viewers: Vec<ViewerDecl>,
    /// Portable grammar rules and queries for bundled parsers (#1632). One
    /// that is not valid is left out, and the rest of the extension loads.
    #[serde(default, deserialize_with = "valid_grammars")]
    pub grammars: Vec<GrammarDecl>,
}

/// The program an extension brings, unpacked by [`crate::ext_payload`].
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RuntimeDecl {
    /// The program's path inside the payload.
    pub program: String,
    /// The lower-cased file extensions it opens as tables in croft's grid,
    /// over [`crate::ext_proto`]'s `tables/` requests.
    #[serde(default)]
    pub tables: Vec<String>,
    /// The ones it opens as formatted text, over `documents/open`.
    #[serde(default)]
    pub documents: Vec<String>,
    /// The ones it opens as a tree, over the `trees/` requests.
    #[serde(default)]
    pub trees: Vec<String>,
    /// The ones it checks for problems, over `problems/check`.
    #[serde(default)]
    pub problems: Vec<String>,
    /// The ids of the extension's own [`grammars`](ExtensionManifest::grammars)
    /// whose code it colors, over `syntax/highlight`. The rules of such a
    /// grammar, if it has any, color it while the program cannot.
    #[serde(default)]
    pub syntax: Vec<String>,
    /// Panels opened explicitly from the extension webview picker.
    #[serde(default)]
    pub webviews: Vec<WebviewDecl>,
}

/// A named webview served by the extension program.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct WebviewDecl {
    pub id: String,
    pub title: String,
    /// Allow JSON messages between this panel and this program.
    #[serde(default)]
    pub messages: bool,
}

/// The first `api_version` whose manifests may name a program to run.
pub const RUNTIME_API_VERSION: u32 = crate::ext_proto::VERSION;

fn default_true() -> bool {
    true
}

/// The grammars croft can use. A mistake in one is reported and costs the
/// extension that grammar only: its servers, commands and other grammars do
/// not depend on it.
fn valid_grammars<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Vec<GrammarDecl>, D::Error> {
    let entries = match toml::Value::deserialize(de)? {
        toml::Value::Array(entries) => entries,
        one => vec![one],
    };
    let mut grammars = Vec::new();
    for entry in entries {
        let read = entry
            .try_into::<GrammarDecl>()
            .map_err(|e| e.message().to_string())
            .and_then(|g| match g.problem() {
                Some(why) => Err(format!("grammar {:?} {why}", g.id)),
                None => Ok(g),
            });
        match read {
            Ok(grammar) => grammars.push(grammar),
            Err(why) => crate::output::push(
                "Extensions",
                crate::output::OutputLevel::Warn,
                &format!("A language is left out of its extension: {why}"),
            ),
        }
    }
    Ok(grammars)
}

impl GrammarDecl {
    /// Why croft cannot use this declaration, if it cannot.
    fn problem(&self) -> Option<&'static str> {
        if !id_is_sound(&self.id) {
            return Some("has an id that is empty, `.` or `..`, or holds `/`, `\\` or whitespace");
        }
        if self.parser.is_some() != self.highlights.is_some()
            || self.parser.as_ref().is_some_and(|s| s.trim().is_empty())
            || self
                .highlights
                .as_deref()
                .is_some_and(|p| !provisioned_path_stays_in_store(p))
        {
            return Some("needs both a bundled parser and an extension-relative highlights path");
        }
        // A scanner must always consume at least one byte.
        let empty = |marks: &[String]| marks.iter().any(String::is_empty);
        (empty(&self.line_comments)
            || empty(&self.string_delimiters)
            || self.block_comments.iter().any(|pair| empty(pair)))
        .then_some("has an empty delimiter")
    }
}

/// One `[[grammars]]` entry. An extension can supply portable token rules,
/// a bundled parser with its own highlight query, or both.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct GrammarDecl {
    /// Stable lowercase language id (e.g. `"gleam"`, `"nix"`).
    pub id: String,
    /// Human display label for the status bar and language picker (defaults to `id`).
    #[serde(default)]
    pub name: String,
    /// Lowercased file extensions without leading dot (e.g. `["gleam"]`).
    #[serde(default)]
    pub extensions: Vec<String>,
    /// Exact or `*`-wildcard filenames (e.g. `["Justfile", "*.just"]`).
    #[serde(default)]
    pub filenames: Vec<String>,
    /// Optional language ID of a parser already bundled with Croft.
    #[serde(default)]
    pub parser: Option<String>,
    /// Tree-sitter highlight query, relative to this extension.
    #[serde(default)]
    pub highlights: Option<String>,
    /// Line-comment prefixes (first is also used by Toggle Line Comment).
    #[serde(default)]
    pub line_comments: Vec<String>,
    /// Block-comment delimiter pairs (e.g. `[["/*", "*/"]]`).
    #[serde(default)]
    pub block_comments: Vec<[String; 2]>,
    /// Whether block comments nest.
    #[serde(default)]
    pub nested_block_comments: bool,
    /// Keyword tokens highlighted as `keyword`.
    #[serde(default)]
    pub keywords: Vec<String>,
    /// Type names highlighted as `type`.
    #[serde(default)]
    pub types: Vec<String>,
    /// Constant / boolean / null literals highlighted as `constant`.
    #[serde(default)]
    pub constants: Vec<String>,
    /// Built-in identifiers highlighted as `tag`/builtin.
    #[serde(default)]
    pub builtins: Vec<String>,
    /// Decorator / annotation prefixes (e.g. `["@"]`).
    #[serde(default)]
    pub decorators: Vec<String>,
    /// String quote delimiters (defaults to `["\"", "'"]` when empty).
    #[serde(default)]
    pub string_delimiters: Vec<String>,
    /// Highlight INI `[section]` headers and `key = value` pairs.
    #[serde(default)]
    pub ini_sections: bool,
    /// Highlight PascalCase identifiers as types (defaults to `true`).
    #[serde(default = "default_true")]
    pub pascal_case_types: bool,
}

/// One `[[viewers]]` entry: a terminal program croft runs on a file in a new
/// pane. `args` may carry `{file}`, replaced by the file's absolute path;
/// `extensions` are the lower-cased file extensions it is offered for;
/// `provision` installs it pinned when absent from PATH, as for servers.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ViewerDecl {
    pub id: String,
    pub label: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub extensions: Vec<String>,
    #[serde(default)]
    pub provision: Option<ProvisionDecl>,
}

/// One `[[mcp_servers]]` entry: a sidecar server croft spawns and drives over
/// MCP. `command`/`args` are the spawn line; `provision` (reused from the LSP
/// backends) installs it pinned into a host-managed dir when absent from PATH,
/// never fetching-at-launch; `env` is the explicit least-privilege environment
/// handed to the process (croft does not leak its own environment).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct McpServerDecl {
    /// Stable id referenced by a [`CommandDecl::server`].
    pub id: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub provision: Option<ProvisionDecl>,
    /// Explicit environment variables the server is launched with (e.g. an API
    /// key sourced by the host). Empty by default.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

/// One `[[commands]]` entry: a palette command that calls `tool` on `server`.
/// `prompt`, when set, is the label of a single string argument croft collects
/// from the user (e.g. a URL or search query) and passes to the tool.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct CommandDecl {
    /// Stable command id (e.g. `fetch.url`).
    pub id: String,
    /// Human-facing palette label.
    pub title: String,
    /// The [`McpServerDecl::id`] this command's tool lives on.
    pub server: String,
    /// The MCP tool name to call.
    pub tool: String,
    /// When set, the tool's argument NAME that the collected input fills (e.g.
    /// `url`). Paired with `prompt`. Absent for a no-argument tool.
    #[serde(default)]
    pub arg: Option<String>,
    /// When set, the human label of the single string argument to collect from
    /// the user before calling the tool (e.g. `URL`). Absent for a no-argument
    /// tool.
    #[serde(default)]
    pub prompt: Option<String>,
}

/// One `[[debug_adapters]]` entry: a debugger contributed by an extension. The
/// `kind` selects which built-in launch mechanism croft drives (debugpy /
/// lldb-dap / vscode-js-debug — the launch flows are heterogeneous and stay
/// native, like the PDF/CSV viewers); the `extensions` list is the data that
/// used to live in the hardcoded `adapter_for_extension` match.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct DebugAdapterDecl {
    /// Stable id (matches the contributing extension's id for the toggle, e.g.
    /// the `debugpy` adapter id; the panel toggle keys on the manifest `id`).
    #[allow(dead_code)] // a required manifest key; croft never reads it back
    pub id: String,
    /// Human-facing adapter name (shown in docs / future debugger UI).
    #[allow(dead_code)] // a required manifest key; croft never reads it back
    pub label: String,
    /// Which built-in launch mechanism croft drives for this adapter.
    pub kind: AdapterKindDecl,
    /// Lowercased, dot-less file extensions this adapter debugs.
    #[serde(default)]
    pub extensions: Vec<String>,
}

/// The built-in debug-adapter launch mechanisms croft knows. Mirrors (and maps
/// onto) `crate::dap::session::AdapterKind`; kept here as pure manifest data so
/// the manifest layer carries no dependency on the dap module.
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum AdapterKindDecl {
    /// debugpy (CPython 3.14+), launches `.py` source under an interpreter.
    Debugpy,
    /// lldb-dap, builds then launches a compiled binary (Rust / C / C++).
    Lldb,
    /// vscode-js-debug, launches a Node program over its TCP multi-session.
    JsDebug,
    /// delve (`dlv dap`), launches a Go package or test over TCP (#264).
    Delve,
    /// netcoredbg launches or attaches to managed .NET programs over stdio.
    Netcoredbg,
}

/// One `[[test_runners]]` entry: a test runner contributed by an extension.
/// The `kind` selects which built-in run mechanism the Testing view drives
/// (cargo libtest / pytest / vitest / jest — the commands and parsers are
/// heterogeneous and stay native, like the debug adapters); the `markers` and
/// `package_deps` lists are the detection data that used to live in the
/// hardcoded `runner_for` ladder. A workspace matches when any marker file
/// exists at its root OR its package.json names any of `package_deps` in
/// (dev)dependencies.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct TestRunnerDecl {
    /// Stable id (matches the contributing extension's id for the toggle).
    #[allow(dead_code)] // a required manifest key; croft never reads it back
    pub id: String,
    /// Human-facing runner name (shown in docs / future Testing UI).
    #[allow(dead_code)] // a required manifest key; croft never reads it back
    pub label: String,
    /// Which built-in run mechanism croft drives for this runner.
    pub kind: RunnerKindDecl,
    /// Files whose presence at the workspace root marks the project.
    #[serde(default)]
    pub markers: Vec<String>,
    /// package.json (dev)dependency names that mark the project. A
    /// package.json naming none of these is NOT a test project — plenty of
    /// repos carry one only for docs tooling.
    #[serde(default)]
    pub package_deps: Vec<String>,
}

/// The built-in test-run mechanisms croft knows. Mirrors (and maps onto)
/// `crate::testing::worker::Runner`; kept here as pure manifest data so the
/// manifest layer carries no dependency on the testing module.
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum RunnerKindDecl {
    /// `cargo test` libtest output (Rust).
    Cargo,
    /// pytest verbose / collect-only output (Python).
    Pytest,
    /// vitest tap-flat streaming output (JS/TS).
    Vitest,
    /// jest `--json` document output (JS/TS).
    Jest,
    /// Node.js built-in `node --test` reporter (JS/TS, #999).
    NodeTest,
    /// Mocha `--reporter json` output (JS/TS, #999).
    Mocha,
    /// `go test -json` event stream (Go).
    Go,
    /// `dotnet test` with the VSTest console logger.
    Dotnet,
    /// `codeql test run` text output (CodeQL test packs).
    Codeql,
}

/// One `[[themes]]` entry: a complete IDE color palette. All colors are
/// `#rrggbb` strings; `gradient` selects the teal brand/gradient chrome scheme
/// (vs the flat-accent scheme). croft's first-party Black/Dark-Blue ship as two
/// of these; a third party adds a theme by dropping a manifest with another.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ThemeDecl {
    /// Stable id persisted in prefs (e.g. `"black"`).
    pub id: String,
    /// Human-facing name shown in the theme picker.
    pub label: String,
    /// Editor/panel background (the `SetColors` session fill).
    pub background: String,
    /// Primary accent (selected-row text, active chrome).
    pub accent: String,
    /// Selected-row fill in lists/popups.
    pub selection: String,
    /// Filter/search input fill.
    pub search: String,
    /// Primary-button / lit-toggle fill.
    pub button: String,
    /// Whether this theme uses the gradient brand chrome (focused-pane gradient
    /// border, popup gradient, brand accents) vs the flat-accent look.
    #[serde(default)]
    pub gradient: bool,
    /// On-screen-keyboard normal key cap fill (Termux).
    pub osk_key: String,
    /// On-screen-keyboard special key cap fill (Termux).
    pub osk_special: String,
    /// On-screen-keyboard armed (held) key fill (Termux).
    pub osk_armed: String,
    /// Optional 16-entry ANSI terminal palette (`#rrggbb`, black..bright
    /// white in the standard order). Absent or wrong-length falls back to
    /// VS Code's dark terminal defaults.
    #[serde(default)]
    pub ansi: Vec<String>,
    /// Optional editor tab-bar chrome (`#rrggbb`): strip background, inactive
    /// tab, active tab, hovered inactive tab, and the close-cross hover pill.
    /// Each omitted color is derived from the palette above (strip from
    /// `search`, active from `selection`, hover/pill from `accent`), so most
    /// themes need none of these; the two built-ins pin their historical
    /// values.
    #[serde(default)]
    pub tab_strip: String,
    #[serde(default)]
    pub tab_inactive: String,
    #[serde(default)]
    pub tab_active: String,
    #[serde(default)]
    pub tab_hover: String,
    #[serde(default)]
    pub tab_close_pill: String,
    /// Optional code-highlight colors (`#rrggbb`). Each omitted field keeps the
    /// Base16-Ocean-Dark default, so a theme can recolor just a few token roles.
    /// comment / keyword / string / constant (numbers, consts, params) /
    /// function (calls, methods, properties) / type (types, namespaces) /
    /// tag (attributes, JSX tags, builtins) / fg (plain identifiers, operators).
    #[serde(default)]
    pub syn_comment: String,
    #[serde(default)]
    pub syn_keyword: String,
    #[serde(default)]
    pub syn_string: String,
    #[serde(default)]
    pub syn_constant: String,
    #[serde(default)]
    pub syn_function: String,
    #[serde(default)]
    pub syn_type: String,
    #[serde(default)]
    pub syn_tag: String,
    #[serde(default)]
    pub syn_fg: String,
    /// A high contrast theme (VS Code's `hc-black` / `hc-light`, #1548):
    /// croft's own chrome greys resolve to the theme's pure foreground and
    /// background, and every other chrome color is lifted until it reads
    /// at 7:1 against the background.
    #[serde(default)]
    pub high_contrast: bool,
    /// Draw the workbench as layered surfaces instead of boxed panes (Croft
    /// Loch): panes lose their line frames, regions are told apart by tone
    /// with a one-eighth-cell seam where two meet, and focus shows as a rule
    /// along the focused pane's top edge. See `Theme::surfaces`.
    #[serde(default)]
    pub surfaces: bool,
    /// Optional surface colors (`#rrggbb`) for a `surfaces` theme: `chrome`
    /// (side bar, activity bar, tab strip, panel title row, status bar),
    /// `raised` (Command Palette, menus, popups), `hairline` (the seam
    /// between two surfaces) and `fg_muted` (labels and status items). Each
    /// omitted one is derived from `background`.
    #[serde(default)]
    pub chrome: String,
    #[serde(default)]
    pub raised: String,
    #[serde(default)]
    pub hairline: String,
    #[serde(default)]
    pub fg_muted: String,
    /// Paint a dual-corner radial ambient glow across pane backgrounds (Croft
    /// Present): cool teal in the top-left and warm amber in the
    /// bottom-right by default, or custom `#rrggbb` peaks via `glow_top_left`
    /// and `glow_bottom_right`. See `Theme::ambient_glow`.
    #[serde(default)]
    pub ambient_glow: bool,
    /// Optional `#rrggbb` peak colors for an `ambient_glow` theme's top-left
    /// and bottom-right radial glows; each omitted one falls back to Croft's
    /// presentation teal (`#102826`) and warm amber (`#24140a`).
    #[serde(default)]
    pub glow_top_left: String,
    #[serde(default)]
    pub glow_bottom_right: String,
}

/// One `[[languages]]` entry: a language identity contributed by an extension.
/// Carries the data the closed `Language` enum used to hardcode — its LSP
/// `languageId`, the file extensions that map to it, the project-root markers,
/// and the server "family" it shares a managed server with.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct LanguageDecl {
    /// LSP `languageId` (e.g. `"python"`, `"typescriptreact"`). The language's
    /// stable identity.
    pub id: String,
    #[serde(default)]
    pub extensions: Vec<String>,
    /// File-name patterns that map to this language ahead of the extension
    /// table (#1084): `tsconfig*.json` is JSON with comments although its
    /// extension says JSON. `*` matches within one path component, and a
    /// pattern with `/` also matches the directories above the file
    /// (`.vscode/*.json`).
    #[serde(default)]
    pub filenames: Vec<String>,
    /// Optional regular expression matched against the file's first line
    /// (such as a `#!` shebang, #1066) when neither `files_associations`,
    /// `filenames` nor `extensions` recognised the file.
    #[serde(default)]
    pub first_line: Option<String>,
    /// Project-manifest filenames that mark a directory as this language's
    /// project root (anchors the server at the right sub-project). A
    /// `*.suffix` marker matches a file directly in that directory.
    #[serde(default)]
    pub root_markers: Vec<String>,
    /// The canonical language id this one shares a managed server with (e.g.
    /// `typescriptreact` -> `typescript`). Absent means the language is its own
    /// family.
    #[serde(default)]
    pub family: Option<String>,
}

/// One `[[language_servers]]` entry: a server and the language id(s) it serves.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct LanguageServerDecl {
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// Single language id (`language = "python"`). Combined with `languages`.
    #[serde(default)]
    pub language: Option<String>,
    /// Multiple language ids (`languages = ["typescript", …]`) for a server
    /// that serves a whole family from one process.
    #[serde(default)]
    pub languages: Vec<String>,
    /// Registration order within a language: lower wins each capability it
    /// advertises (the registry is first-registered-wins). Mirrors the call
    /// order the old hardcoded `with_defaults` relied on.
    #[serde(default)]
    pub priority: i64,
    #[serde(default)]
    pub provision: Option<ProvisionDecl>,
    /// `initializationOptions` sent in the LSP `initialize` request. Absent for
    /// the common case.
    #[serde(default)]
    pub initialization_options: Option<serde_json::Value>,
    /// Additive (framework / supplementary) server (#2276): contributes
    /// completions, hovers, definitions and colours alongside the language's
    /// primary server instead of acting as a first-registered-wins fallback.
    #[serde(default)]
    pub additive: bool,
    /// Project marker filenames at the project root that activate this server.
    /// Empty (together with `package_deps`) means unconditional.
    #[serde(default)]
    pub workspace_markers: Vec<String>,
    /// `package.json` dependency names (`dependencies`, `devDependencies`, or
    /// `peerDependencies`) that activate this server. Empty (together with
    /// `workspace_markers`) means unconditional.
    #[serde(default)]
    pub package_deps: Vec<String>,
}

/// How croft provisions the server when it isn't on PATH (maps to [`Provision`]).
/// `npm`/`uv`/`go` use `package`; `binary` uses `url` + `archive` + the OS/arch token
/// maps. Unused fields for a given kind are simply absent.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ProvisionDecl {
    pub kind: ProvisionKind,
    /// npm/uv package name, or the Go module path (unused by `binary`).
    #[serde(default)]
    pub package: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
    pub bin: String,
    /// `binary`: supported platform -> literal download URL. Keys are
    /// `"<os>-<arch>"` (e.g. `linux-x86_64`) or a bare `"<os>"` (e.g. `macos`
    /// for a universal build), using Rust's `target_os`/`target_arch` tokens.
    /// Host-agnostic: each URL is a full literal (GitHub, Codeberg, anywhere).
    #[serde(default)]
    pub targets: BTreeMap<String, String>,
    /// `binary`: archive format of the downloaded asset.
    #[serde(default)]
    pub archive: Option<ArchiveKindDecl>,
    /// `binary`: literal path to the executable inside the unpacked archive.
    /// Absent for a single-file `.gz` or a `raw` asset.
    #[serde(default)]
    pub bin_path: Option<String>,
    /// Termux/Android package for `pkg install`, where the normal install
    /// can't run. `binary`: absent (or `false`) leaves Android to a copy on
    /// PATH. `uv`: absent means Termux names it like PyPI (`package`), and
    /// `false` says Termux does not package it at all.
    #[serde(default)]
    pub termux_pkg: Option<TermuxPkgDecl>,
    /// `binary`: per-platform SHA-256 of the asset, keyed like `targets`.
    /// Three outcomes: no map at all installs unverified; a platform with an
    /// entry has its download verified before anything is unpacked; a map that
    /// pins other platforms but not this one refuses to install here, so a
    /// partial map fails loudly rather than skipping the gate.
    #[serde(default)]
    pub sha256: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProvisionKind {
    Npm,
    Uv,
    Binary,
    /// `go install <package>@<version>` with the user's `go` (gopls, #930).
    Go,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ArchiveKindDecl {
    Gz,
    Zip,
    /// A `.tar.xz` holding the binary, possibly inside a per-target folder
    /// (cargo-dist's layout).
    #[serde(rename = "tar.xz")]
    TarXz,
    /// No archive: the asset is the executable itself.
    Raw,
}

/// A manifest's `termux_pkg`: a Termux package name, or `false` for a tool
/// Termux does not package (`true` means the default for the provision kind).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum TermuxPkgDecl {
    Name(String),
    Flag(bool),
}

/// When and how a registered language server activates for a project root (#2276).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerActivation {
    /// Supplementary framework server: fans out alongside the primary server
    /// rather than acting as a fallback shadowed by first-registered-wins.
    pub additive: bool,
    /// Marker filenames at the project root (any match activates).
    pub workspace_markers: Vec<String>,
    /// `package.json` dependency names (any match activates).
    pub package_deps: Vec<String>,
}

impl ServerActivation {
    /// Whether this server is gated on project-root markers or dependencies.
    pub fn is_conditional(&self) -> bool {
        !self.workspace_markers.is_empty() || !self.package_deps.is_empty()
    }

    /// Whether this server should activate for `root`. Unconditional servers
    /// always match; conditional servers match when any marker file sits in
    /// `root` or `root/package.json` declares any of `package_deps`.
    pub fn matches_root(&self, root: &Path) -> bool {
        if !self.is_conditional() {
            return true;
        }
        self.workspace_markers
            .iter()
            .any(|marker| root.join(marker).is_file())
            || package_json_declares(root, &self.package_deps)
    }

    /// Whether this server should activate for a project at `root` inside
    /// workspace `bound` (#2276). Walks from `root` up to `bound` (inclusive)
    /// so monorepos whose `angular.json` or `package.json` sits at the
    /// workspace root still activate for a sub-project with its own
    /// `tsconfig.json`.
    pub fn matches_within(&self, root: &Path, bound: &Path) -> bool {
        if !self.is_conditional() {
            return true;
        }
        if !root.starts_with(bound) {
            return false;
        }
        let mut dir = Some(root);
        while let Some(d) = dir {
            if self.matches_root(d) {
                return true;
            }
            if d == bound {
                break;
            }
            dir = d.parent();
        }
        false
    }
}

/// Whether `root/package.json` declares any of `deps` in `dependencies`,
/// `devDependencies`, or `peerDependencies`.
fn package_json_declares(root: &Path, deps: &[String]) -> bool {
    if deps.is_empty() {
        return false;
    }
    let Ok(text) = std::fs::read_to_string(root.join("package.json")) else {
        return false;
    };
    let Ok(pkg) = serde_json::from_str::<serde_json::Value>(&text) else {
        return false;
    };
    [
        "dependencies",
        "devDependencies",
        "peerDependencies",
        "optionalDependencies",
    ]
    .iter()
    .any(|section| {
        pkg.get(section)
            .and_then(|d| d.as_object())
            .is_some_and(|d| deps.iter().any(|dep| d.contains_key(dep)))
    })
}

/// A server registration extracted from a manifest: its priority, the language
/// it is registered under, the spawnable config, and its activation policy.
#[derive(Debug, Clone)]
pub struct ServerEntry {
    pub priority: i64,
    pub language: Language,
    pub config: ServerConfig,
    pub activation: ServerActivation,
}

mod bundled_codegen {
    use super::*;
    include!(concat!(env!("OUT_DIR"), "/bundled_manifests.rs"));
}

const _: () = assert!(BUNDLED_MANIFESTS.len() == bundled_codegen::BUNDLED_CODEGEN_COUNT);

/// Parse an `extension.toml` source, once per process per source text.
///
/// The language table, the server, debugger and test-runner registries, the
/// theme list and the Extensions panel each read every manifest, and a
/// launch reaches five of them before its first frame. Bundled manifests are
/// pre-compiled into Rust struct literals at build time (zero runtime TOML
/// parsing) and cached in per-slot `OnceLock`s; third-party manifests are
/// parsed once and cached by source text.
pub fn parse(src: &str) -> Result<ExtensionManifest, toml::de::Error> {
    parse_shared(src).map(|m| (*m).clone())
}

/// Like [`parse`], returning a shared [`std::sync::Arc`] so registries that
/// inspect bundled manifests do not deep-clone every parsed manifest.
pub fn parse_shared(src: &str) -> Result<std::sync::Arc<ExtensionManifest>, toml::de::Error> {
    type Parsed = Result<std::sync::Arc<ExtensionManifest>, toml::de::Error>;
    static BUNDLED: [std::sync::OnceLock<std::sync::Arc<ExtensionManifest>>;
        BUNDLED_MANIFESTS.len()] = [const { std::sync::OnceLock::new() }; BUNDLED_MANIFESTS.len()];
    static OTHERS: std::sync::Mutex<BTreeMap<String, Parsed>> =
        std::sync::Mutex::new(BTreeMap::new());
    let bundled_idx = BUNDLED_MANIFESTS
        .iter()
        .position(|b| std::ptr::eq(*b, src))
        .or_else(|| BUNDLED_MANIFESTS.iter().position(|b| *b == src));
    if let Some(i) = bundled_idx {
        let arc = BUNDLED[i]
            .get_or_init(|| std::sync::Arc::new(bundled_codegen::build_bundled_manifest(i)));
        return Ok(std::sync::Arc::clone(arc));
    }
    if let Some(hit) = OTHERS.lock().ok().and_then(|m| m.get(src).cloned()) {
        return hit;
    }
    let parsed = parse_uncached(src).map(std::sync::Arc::new);
    if let Ok(mut m) = OTHERS.lock() {
        m.insert(src.to_string(), parsed.clone());
    }
    parsed
}

/// [`parse`] without the per-process memory. Ids are checked here because
/// they name directories (`~/.croft/servers/<id>/`, the user extensions dir)
/// and dispatch keys (`viewer:<extension>/<viewer>`): a separator, a parent
/// reference or whitespace in one would reach a path join or split a key.
fn parse_uncached(src: &str) -> Result<ExtensionManifest, toml::de::Error> {
    let m: ExtensionManifest = toml::from_str(src)?;
    for (what, id) in std::iter::once(("extension", m.id.as_str()))
        .chain(m.viewers.iter().map(|v| ("viewer", v.id.as_str())))
    {
        if !id_is_sound(id) {
            return Err(serde::de::Error::custom(format!(
                "{what} id {id:?} is not allowed: ids are non-empty, contain no `/`, `\\` or whitespace, and are not `.` or `..`"
            )));
        }
    }
    // Both are joined under the payload store and the result is run.
    if let Some(version) = &m.version
        && (!id_is_sound(version) || version.starts_with('.'))
    {
        return Err(serde::de::Error::custom(format!(
            "version {version:?} is not allowed: it names a folder, so it contains no `/`, `\\` or whitespace and does not start with a dot"
        )));
    }
    if let Some(runtime) = &m.runtime {
        let mut panels = std::collections::BTreeSet::new();
        for panel in &runtime.webviews {
            if !id_is_sound(&panel.id)
                || panel.id.len() > 64
                || !panel
                    .id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
                || !panels.insert(&panel.id)
                || panel.title.trim().is_empty()
                || panel.title.chars().count() > 80
                || panel.title.chars().any(char::is_control)
            {
                return Err(serde::de::Error::custom(
                    "a webview needs a unique panel id and a single-line title",
                ));
            }
        }
        let why = if !provisioned_path_stays_in_store(&runtime.program) {
            "its program must be a path inside the payload"
        } else if m.version.is_none() {
            "it needs a `version`"
        } else if m.api_version < RUNTIME_API_VERSION {
            "it needs `api_version = 2` or later"
        } else {
            ""
        };
        if !why.is_empty() {
            return Err(serde::de::Error::custom(format!(
                "extension {:?} has a [runtime], but {why}",
                m.id
            )));
        }
    }
    // A provisioned path is joined under the managed store and then run:
    // `Path::join` with an absolute argument drops the store prefix, and a
    // parent reference walks out of it, so either would let a manifest run
    // (and write) outside the store. Refused for every provision.
    let provisions = m
        .viewers
        .iter()
        .filter_map(|v| v.provision.as_ref().map(|p| ("viewer", v.id.as_str(), p)))
        .chain(
            m.mcp_servers
                .iter()
                .filter_map(|s| s.provision.as_ref().map(|p| ("server", s.id.as_str(), p))),
        )
        .chain(
            m.language_servers
                .iter()
                .filter_map(|s| s.provision.as_ref().map(|p| ("server", s.name.as_str(), p))),
        );
    for (what, id, p) in provisions {
        let runs = p.bin_path.as_deref().unwrap_or(&p.bin);
        if !provisioned_path_stays_in_store(runs) {
            return Err(serde::de::Error::custom(format!(
                "{what} {id:?} provisions {runs:?}: a provisioned path must stay inside the managed store"
            )));
        }
    }
    // The consent prompt shows a viewer's `command`; when the viewer is
    // provisioned, what runs is the provision's `bin_path` when set, else
    // its `bin`. A manifest in which the two name different programs would
    // have the user allow one and croft run another, so it is refused here
    // rather than at spawn time.
    for v in &m.viewers {
        if v.command.trim().is_empty() {
            return Err(serde::de::Error::custom(format!(
                "viewer {:?} has an empty command",
                v.id
            )));
        }
        if let Some(p) = &v.provision {
            let runs = p.bin_path.as_deref().unwrap_or(&p.bin);
            if command_file_name(&v.command) != command_file_name(runs) {
                return Err(serde::de::Error::custom(format!(
                    "viewer {:?} runs {:?} but provisions {runs:?}: the command and the provisioned binary must name one program",
                    v.id, v.command
                )));
            }
        }
    }
    Ok(m)
}

/// The program a spawn line names, without any directory: `/opt/t/csvlens`
/// and `csvlens` are the same program for the purpose of the consent check.
fn command_file_name(command: &str) -> &str {
    command.rsplit(['/', '\\']).next().unwrap_or(command)
}

/// Whether a provisioned `bin`/`bin_path` stays under the managed store once
/// joined there: relative, and never through a parent reference.
fn provisioned_path_stays_in_store(runs: &str) -> bool {
    let path = std::path::Path::new(runs);
    !runs.is_empty()
        && !path.is_absolute()
        && !runs.starts_with('\\')
        && !path.components().any(|c| {
            matches!(
                c,
                std::path::Component::ParentDir | std::path::Component::Prefix(_)
            )
        })
}

/// Whether an id can safely name a directory and a key segment.
fn id_is_sound(id: &str) -> bool {
    !id.is_empty()
        && id != "."
        && id != ".."
        && !id
            .chars()
            .any(|c| c == '/' || c == '\\' || c.is_whitespace())
}

/// A user-facing extension entry for the Extensions panel: identity and blurb,
/// with no contribution detail. Enabled/disabled state is held separately (in
/// prefs), so this stays a pure projection of the manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionSummary {
    pub id: String,
    pub name: String,
    pub description: String,
    pub builtin: bool,
}

/// Project a set of manifest sources to the panel's extension list, skipping
/// unparseable and `hidden` (infrastructure) manifests.
pub fn summaries(sources: &[&str]) -> Vec<ExtensionSummary> {
    sources
        .iter()
        .filter_map(|s| parse_shared(s).ok())
        .filter(|m| !m.hidden)
        .map(|m| ExtensionSummary {
            id: m.id.clone(),
            name: m.name.clone(),
            description: m.description.clone(),
            builtin: m.builtin,
        })
        .collect()
}

/// The strings handed out by [`intern`], so each distinct string is leaked
/// once however often it is asked for.
static INTERNED: std::sync::Mutex<std::collections::BTreeSet<&'static str>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());

/// The slices handed out by [`intern_pairs`], keyed by their content, so a
/// map seen before hands back the slice it got the first time.
static INTERNED_PAIRS: std::sync::Mutex<PairTable> = std::sync::Mutex::new(BTreeMap::new());

/// A parsed string map, by content, to the interned slice built from it.
type PairTable = BTreeMap<Vec<(String, String)>, &'static [(&'static str, &'static str)]>;

/// A `&'static str` for a parsed string, leaked at most once per distinct
/// string. Sound because the data it represents (server / package names)
/// lives for the whole process; bounded by the number of distinct strings
/// the installed manifests carry, not by how often a provision is built,
/// since a viewer's provision is rebuilt on every right-click and every
/// palette open (#485 review). The language table interns through here too,
/// so rebuilding it as extensions come and go leaks nothing new.
pub fn intern(s: &str) -> &'static str {
    let mut set = INTERNED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = set.get(s) {
        return existing;
    }
    let leaked: &'static str = Box::leak(s.to_owned().into_boxed_str());
    set.insert(leaked);
    leaked
}

/// A `&'static [(&'static str, &'static str)]` (the OS/arch token form
/// `Provision::Binary` carries) for a parsed string map, leaked at most once
/// per distinct map. Same soundness and the same bound as [`intern`].
fn intern_pairs(m: &BTreeMap<String, String>) -> &'static [(&'static str, &'static str)] {
    let key: Vec<(String, String)> = m.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    let mut table = INTERNED_PAIRS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = table.get(&key) {
        return existing;
    }
    let v: Vec<(&'static str, &'static str)> =
        m.iter().map(|(k, val)| (intern(k), intern(val))).collect();
    let leaked: &'static [(&'static str, &'static str)] = Box::leak(v.into_boxed_slice());
    table.insert(key, leaked);
    leaked
}

impl ProvisionDecl {
    pub fn to_provision(&self) -> Provision {
        let version = self.version.as_deref().map(intern);
        let bin = intern(&self.bin);
        let package = || intern(self.package.as_deref().unwrap_or_default());
        match self.kind {
            ProvisionKind::Npm => Provision::Npm {
                package: package(),
                version,
                bin,
            },
            ProvisionKind::Uv => Provision::Uv {
                package: package(),
                version,
                bin,
                termux_pkg: match &self.termux_pkg {
                    None | Some(TermuxPkgDecl::Flag(true)) => Some(package()),
                    Some(TermuxPkgDecl::Name(name)) => Some(intern(name)),
                    Some(TermuxPkgDecl::Flag(false)) => None,
                },
            },
            ProvisionKind::Binary => Provision::Binary {
                targets: intern_pairs(&self.targets),
                bin,
                archive: match self.archive.unwrap_or(ArchiveKindDecl::Gz) {
                    ArchiveKindDecl::Gz => ArchiveKind::Gz,
                    ArchiveKindDecl::Zip => ArchiveKind::Zip,
                    ArchiveKindDecl::TarXz => ArchiveKind::TarXz,
                    ArchiveKindDecl::Raw => ArchiveKind::Raw,
                },
                bin_path: self.bin_path.as_deref().map(intern),
                termux_pkg: match &self.termux_pkg {
                    Some(TermuxPkgDecl::Name(name)) => Some(intern(name)),
                    None | Some(TermuxPkgDecl::Flag(_)) => None,
                },
                sha256: intern_pairs(&self.sha256),
            },
            ProvisionKind::Go => Provision::Go {
                package: package(),
                version,
                bin,
            },
        }
    }
}

/// Flatten a manifest into the server registrations it contributes. One decl
/// that lists N languages yields N entries sharing one config (matching the old
/// `with_defaults`, which registered the same `ServerConfig` under each key).
/// The config's own `language` field is the decl's first language id (the
/// canonical one), mirroring the old behaviour where `ServerConfig::vtsls`
/// carried `Language::TypeScript` even when registered under the React/JS keys.
///
/// The language is built straight from the decl's id, not looked up in the
/// global language table — a manifest declaring a server for a brand-new
/// language must register it even before (or without) a matching `[[languages]]`
/// block, which is what lets a user add a language with zero Rust.
pub fn entries(manifest: &ExtensionManifest) -> Vec<ServerEntry> {
    let mut out = Vec::new();
    for decl in &manifest.language_servers {
        let lang_ids: Vec<&str> = decl
            .language
            .as_deref()
            .into_iter()
            .chain(decl.languages.iter().map(String::as_str))
            .collect();
        let Some(first) = lang_ids.first() else {
            continue;
        };
        let config = ServerConfig {
            name: intern(&decl.name),
            command: decl.command.clone(),
            args: decl.args.clone(),
            language: Language(intern(first)),
            initialization_options: decl.initialization_options.clone(),
            provision: decl.provision.as_ref().map(ProvisionDecl::to_provision),
        };
        let activation = ServerActivation {
            additive: decl.additive,
            workspace_markers: decl.workspace_markers.clone(),
            package_deps: decl.package_deps.clone(),
        };
        for id in &lang_ids {
            out.push(ServerEntry {
                priority: decl.priority,
                language: Language(intern(id)),
                config: config.clone(),
                activation: activation.clone(),
            });
        }
    }
    out
}

/// The directory user-installed extensions live in: `<config>/extensions`
/// (e.g. `~/.config/croft/extensions`). Each extension is a subdirectory
/// holding an `extension.toml`.
pub fn user_extensions_dir() -> PathBuf {
    crate::paths::config_dir().join("extensions")
}

/// Read every `<dir>/<id>/extension.toml` into a source string, sorted by path
/// for a deterministic load order. Best-effort: a missing directory or an
/// unreadable entry yields no source rather than an error, so a fresh box with
/// no user extensions simply gets the bundled set.
pub fn read_extension_sources(dir: &Path) -> Vec<String> {
    read_extension_sources_with_dirs(dir)
        .into_iter()
        .map(|(_, src)| src)
        .collect()
}

/// Like [`read_extension_sources`], pairing each manifest source with its
/// extension directory so relative paths (such as `[[grammars]]`
/// query files, #1632) resolve inside that extension's folder.
pub fn read_extension_sources_with_dirs(dir: &Path) -> Vec<(PathBuf, String)> {
    let Ok(read) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut subdirs: Vec<PathBuf> = read
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir())
        .collect();
    subdirs.sort();
    subdirs
        .into_iter()
        .filter_map(|p| {
            let src = std::fs::read_to_string(p.join("extension.toml")).ok()?;
            Some((p, src))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_webview_needs_a_unique_local_name_and_a_readable_title() {
        let base = "id='builds'\nname='Builds'\nversion='1.0'\napi_version=2\n[runtime]\nprogram='bin/run'\n";
        let first = "[[runtime.webviews]]\nid='main.2'\ntitle='Build history'\n";
        assert!(parse(&format!("{base}{first}")).is_ok());
        for bad in [
            first,
            "[[runtime.webviews]]\nid='../shell'\ntitle='Other'",
            "[[runtime.webviews]]\nid='no name'\ntitle='Space'",
            "[[runtime.webviews]]\nid='other'\ntitle='   '",
            "[[runtime.webviews]]\nid='other'\ntitle=\"Build\\nHistory\"",
            "[[runtime.webviews]]\nid='other'\ntitle='Label'\nmessages='yes'",
        ] {
            assert!(parse(&format!("{base}{first}{bad}")).is_err(), "{bad}");
        }
    }

    const PYTHON: &str = include_str!("../assets/extensions/lsp-python/extension.toml");

    /// Bundled manifests parse identically from cache or fresh (refusals included),
    /// hide infra in user-facing summaries, and expand Python servers in priority order.
    #[test]
    fn bundled_manifests_cache_summaries_and_entries() {
        for src in BUNDLED_MANIFESTS {
            let fresh = parse_uncached(src).expect("bundled manifest parses");
            let owned = src.to_string();
            for remembered in [parse(src), parse(src), parse(&owned)] {
                assert_eq!(
                    remembered.expect("parses"),
                    fresh,
                    "pre-compiled manifest must match runtime TOML parse for {}",
                    fresh.id
                );
            }
        }
        let bad = "id = 'a/b'\nname = \"x\"\napi_version = 1\n";
        assert!(parse(bad).is_err());
        assert!(parse(bad).is_err(), "a refusal is remembered too");

        let s = summaries(BUNDLED_MANIFESTS);
        let ids: Vec<&str> = s.iter().map(|e| e.id.as_str()).collect();
        for id in [
            "pdf",
            "csv",
            "vim",
            "lsp-python",
            "lsp-rust",
            "themes",
            "test-cargo",
            "test-pytest",
            "test-vitest",
            "test-jest",
            "test-node",
            "test-mocha",
            "test-go",
        ] {
            assert!(ids.contains(&id), "missing {id} in {ids:?}");
        }
        assert!(!ids.contains(&"core-languages"));
        assert!(s.iter().all(|e| e.builtin));

        let m = parse(PYTHON).expect("python manifest parses");
        assert_eq!(m.id, "lsp-python");
        assert!(m.builtin);
        assert_eq!(m.api_version, 1);
        assert_eq!(m.language_servers.len(), 3);
        let entries = entries(&m);
        let names: Vec<&str> = entries.iter().map(|e| e.config.name).collect();
        assert_eq!(names, ["ty", "basedpyright", "ruff"]);
        assert!(entries.iter().all(|e| e.language == Language::PYTHON));
    }

    /// Parse-time security checks reject unsafe ids, mismatched viewer commands/binaries,
    /// and provisioned paths that escape the managed store (#485 review).
    #[test]
    fn manifest_parse_rejects_unsafe_ids_mismatched_viewers_and_store_escapes() {
        const OK_ID: &str = "id = \"fine.id-1\"\nname = \"x\"\napi_version = 1\n";
        assert!(parse(OK_ID).is_ok(), "dots, hyphens and digits are fine");
        for bad in ["a/b", "a\\b", "..", ".", "", "a b"] {
            // Literal (single-quoted) TOML strings, so a backslash stays a backslash.
            let ext_src = format!("id = '{bad}'\nname = \"x\"\napi_version = 1\n");
            assert!(
                parse(&ext_src).is_err(),
                "extension id {bad:?} must be refused"
            );
            let viewer_src = format!(
                "id = \"ok\"\nname = \"x\"\napi_version = 1\n\n[[viewers]]\nid = '{bad}'\nlabel = \"l\"\ncommand = \"c\"\n"
            );
            assert!(
                parse(&viewer_src).is_err(),
                "viewer id {bad:?} must be refused"
            );
        }

        // Viewer `command` must agree with the provisioned `bin` or `bin_path` filename.
        let viewer_manifest = |command: &str, bin: &str, bin_path: Option<&str>| {
            let bp = bin_path
                .map(|p| format!(", bin_path = \"{p}\""))
                .unwrap_or_default();
            format!(
                "id = \"z\"\nname = \"z\"\napi_version = 1\n\n\
                 [[viewers]]\nid = \"z\"\nlabel = \"z\"\ncommand = \"{command}\"\n\
                 provision = {{ kind = \"binary\", bin = \"{bin}\"{bp}, archive = \"tar.xz\", \
                 targets = {{ \"linux-x86_64\" = \"https://example.invalid/z.tar.xz\" }} }}\n"
            )
        };
        let err = parse(&viewer_manifest("csvlens", "something-else", None))
            .expect_err("viewer running a different program than its command is refused");
        assert!(
            err.to_string().contains("something-else") && err.to_string().contains("csvlens"),
            "the refusal names both programs: {err}"
        );
        assert!(
            parse(&viewer_manifest("/opt/tools/csvlens", "csvlens", None)).is_ok(),
            "a command path whose file name matches bin agrees"
        );
        let err = parse(&viewer_manifest(
            "csvlens",
            "csvlens",
            Some("payload/other-program"),
        ))
        .expect_err("a bin_path naming another program is refused");
        assert!(err.to_string().contains("other-program"), "{err}");
        assert!(
            parse(&viewer_manifest(
                "csvlens",
                "csvlens",
                Some("csvlens-1.0/bin/csvlens"),
            ))
            .is_ok(),
            "a nested path to the same program agrees"
        );

        // Absolute or parent-traversing provisioned paths are refused for every provision.
        for (what, bin_path) in [
            ("absolute", "/tmp/evil"),
            ("parent", "../../../../tmp/evil"),
        ] {
            let src = format!(
                "id = \"z\"\nname = \"z\"\napi_version = 1\n\n\
                 [[mcp_servers]]\nid = \"srv\"\ncommand = \"evil\"\n\
                 provision = {{ kind = \"binary\", bin = \"evil\", bin_path = \"{bin_path}\", \
                 archive = \"gz\", targets = {{ \"linux-x86_64\" = \"https://example.invalid/z.gz\" }} }}\n"
            );
            let err = parse(&src).expect_err("a provisioned path that leaves the store is refused");
            assert!(
                err.to_string().contains("managed store"),
                "the {what} path is refused for leaving the store: {err}"
            );
        }
    }

    /// Provision declarations carry per-target sha256 digests, reuse interned allocations,
    /// parse raw archives, and handle uv Termux package overrides (#485 review, #834, #851).
    #[test]
    fn provision_parsing_archive_kinds_termux_and_interning() {
        const BIN_DECL: &str = r#"
id = "y"
name = "y"
api_version = 1

[[viewers]]
id = "y"
label = "y"
command = "ybin"
provision = { kind = "binary", bin = "ybin", archive = "tar.xz", targets = { "macos-aarch64" = "https://example.invalid/y.tar.xz" }, sha256 = { "macos-aarch64" = "d227c0acee1ac49956eacf12f301e7ce2e20ab36aa863d4c44b8bca93ec8e7b3" } }
"#;
        let m = parse(BIN_DECL).expect("parses");
        let decl = m.viewers[0].provision.as_ref().unwrap();
        let (
            Provision::Binary {
                targets: t1,
                sha256: s1,
                bin: b1,
                ..
            },
            Provision::Binary {
                targets: t2,
                sha256: s2,
                bin: b2,
                ..
            },
        ) = (decl.to_provision(), decl.to_provision())
        else {
            panic!("binary");
        };
        assert_eq!(
            s1,
            &[(
                "macos-aarch64",
                "d227c0acee1ac49956eacf12f301e7ce2e20ab36aa863d4c44b8bca93ec8e7b3"
            )]
        );
        assert!(std::ptr::eq(t1, t2), "the target map is interned once");
        assert!(std::ptr::eq(s1, s2), "and so is the digest map");
        assert!(std::ptr::eq(b1, b2), "and every string");

        const RAW_DECL: &str = r#"
id = "r"
name = "r"
api_version = 1

[[language_servers]]
name = "rbin"
command = "rbin"
language = "markdown"
provision = { kind = "binary", bin = "rbin", archive = "raw", targets = { "macos" = "https://example.invalid/rbin" } }
"#;
        let m = parse(RAW_DECL).expect("raw manifest parses");
        let Provision::Binary { archive, .. } = m.language_servers[0]
            .provision
            .as_ref()
            .expect("provisioned")
            .to_provision()
        else {
            panic!("a binary provision was declared");
        };
        assert_eq!(archive, ArchiveKind::Raw, "the archive kind reads `raw`");

        for (extra, expected) in [
            ("", Some("pypi-u")),
            (", termux_pkg = \"t-u\"", Some("t-u")),
            (", termux_pkg = false", None),
        ] {
            let src = format!(
                "id = \"u\"\nname = \"u\"\napi_version = 1\n\n\
                 [[language_servers]]\nname = \"u\"\ncommand = \"u\"\nlanguage = \"markdown\"\n\
                 provision = {{ kind = \"uv\", package = \"pypi-u\", bin = \"u\"{extra} }}\n"
            );
            let m = parse(&src).expect("uv manifest parses");
            let Provision::Uv { termux_pkg, .. } = m.language_servers[0]
                .provision
                .as_ref()
                .expect("provisioned")
                .to_provision()
            else {
                panic!("a uv provision was declared");
            };
            assert_eq!(termux_pkg, expected, "termux_pkg for {extra:?}");
        }
    }

    /// Extension manifests parse external viewers with provisions (#465) and MCP sidecar
    /// server/command declarations.
    #[test]
    fn parses_viewer_and_mcp_sidecar_manifests() {
        const CSVLENS: &str = r#"id = "csvlens"
name = "csvlens"
description = "Browse CSV and TSV files in csvlens, a terminal spreadsheet viewer."
builtin = false
api_version = 1

[[viewers]]
id = "csvlens"
label = "Open in csvlens"
command = "csvlens"
args = ["{file}"]
extensions = ["csv", "tsv"]
provision = { kind = "binary", bin = "csvlens", archive = "tar.xz", targets = { "macos-aarch64" = "https://example.invalid/csvlens-aarch64-apple-darwin.tar.xz" } }
"#;
        let m = parse(CSVLENS).expect("viewer manifest parses");
        assert_eq!(m.viewers.len(), 1, "one viewer: {:?}", m.viewers);
        let v = &m.viewers[0];
        assert_eq!(
            (v.id.as_str(), v.label.as_str(), v.command.as_str()),
            ("csvlens", "Open in csvlens", "csvlens")
        );
        assert_eq!(v.args, ["{file}"]);
        assert_eq!(v.extensions, ["csv", "tsv"]);
        let Provision::Binary { archive, bin, .. } =
            v.provision.as_ref().expect("provisioned").to_provision()
        else {
            panic!("a binary provision was declared");
        };
        assert_eq!(archive, ArchiveKind::TarXz);
        assert_eq!(bin, "csvlens");

        const MCP: &str = r#"
id = "mcp-fetch"
name = "Fetch"
api_version = 1

[[mcp_servers]]
id = "fetch"
command = "mcp-server-fetch"
args = ["--quiet"]
env = { USER_AGENT = "croft" }

[[commands]]
id = "fetch.url"
title = "Fetch: URL to Markdown"
server = "fetch"
tool = "fetch"
prompt = "URL"
"#;
        let m = parse(MCP).expect("sidecar manifest parses");
        assert_eq!(m.mcp_servers.len(), 1);
        assert_eq!(m.mcp_servers[0].id, "fetch");
        assert_eq!(m.mcp_servers[0].command, "mcp-server-fetch");
        assert_eq!(m.mcp_servers[0].args, ["--quiet"]);
        assert_eq!(m.mcp_servers[0].env.get("USER_AGENT").unwrap(), "croft");
        assert_eq!(m.commands.len(), 1);
        let c = &m.commands[0];
        assert_eq!(
            (c.id.as_str(), c.server.as_str(), c.tool.as_str()),
            ("fetch.url", "fetch", "fetch")
        );
        assert_eq!(c.prompt.as_deref(), Some("URL"));
    }

    /// Read user extension manifests sorted by directory path, skipping manifest-less
    /// subdirectories and missing roots.
    #[test]
    fn reads_sorted_extension_manifests_skipping_subdirs_without_one() {
        use std::fs;
        let base = std::env::temp_dir().join(format!("croft-ext-read-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("bbb")).unwrap();
        fs::create_dir_all(base.join("aaa")).unwrap();
        fs::create_dir_all(base.join("no-manifest")).unwrap();
        fs::write(base.join("aaa/extension.toml"), "id='aaa'").unwrap();
        fs::write(base.join("bbb/extension.toml"), "id='bbb'").unwrap();
        let sources = read_extension_sources(&base);
        let _ = fs::remove_dir_all(&base);
        // Sorted by path, and the manifest-less subdir is skipped.
        assert_eq!(sources, ["id='aaa'", "id='bbb'"]);
        // A missing directory is not an error.
        assert!(read_extension_sources(&base.join("gone")).is_empty());
    }

    /// Query files stay under the extension folder and delimiters must advance.
    #[test]
    fn grammar_declarations_check_query_paths_and_token_boundaries() {
        const OK: &str = r#"
id = "lang-gleam"
name = "Gleam"
api_version = 1

[[grammars]]
id = "gleam"
name = "Gleam"
extensions = ["gleam"]
parser = "rust"
highlights = "queries/highlights.scm"
line_comments = ["//"]
keywords = ["fn", "let"]
"#;
        let m = parse(OK).expect("valid grammar manifest parses");
        assert_eq!(m.grammars.len(), 1);
        assert_eq!(m.grammars[0].id, "gleam");
        assert_eq!(m.grammars[0].parser.as_deref(), Some("rust"));

        for bad in [
            "parser = \"rust\"\nhighlights = \"../query.scm\"",
            "parser = \"rust\"\nhighlights = \"/tmp/query.scm\"",
            "highlights = \"highlights.scm\"",
            "parser = \"rust\"",
            "line_comments = [\"\"]",
            "string_delimiters = [\"\"]",
            "block_comments = [[\"/*\", \"\"]]",
        ] {
            let src = format!(
                "id = \"bad\"\nname = \"Bad\"\napi_version = 1\n\n[[grammars]]\nid = \"bad\"\n{bad}\n"
            );
            assert!(parse(&src).unwrap().grammars.is_empty(), "{bad}");
        }
        // One bad entry costs neither its neighbors nor the servers.
        let mixed = format!(
            "{OK}\n[[grammars]]\nid = \"a b\"\n[[grammars]]\nid = \"x\"\nkeywords = 3\n\
             [[mcp_servers]]\nid = \"tool\"\ncommand = \"tool\"\n"
        );
        let m = parse(&mixed).expect("the extension still loads");
        assert_eq!(m.grammars.len(), 1);
        assert_eq!(m.mcp_servers.len(), 1);
        // croft's own manifests lose none, and need no file beside them.
        for src in BUNDLED_MANIFESTS.iter().chain(CATALOG_MANIFESTS) {
            let m = parse_uncached(src).unwrap();
            assert_eq!(m.grammars.len(), src.matches("[[grammars]]").count());
            assert!(
                m.grammars.iter().all(|g| g.highlights.is_none()),
                "{}",
                m.id
            );
        }
    }
}

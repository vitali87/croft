//! Durable user preferences.
//!
//! Distinct from [`crate::session_state`], which is a per-pid handoff file
//! deleted after a self-re-exec: these settings persist across every launch.
//! Stored as JSON at `~/.config/croft/config.json`, an XDG path that resolves
//! the same on macOS and Linux so the local and remote builds stay in lockstep
//! (the golden rule: identical behavior on both targets).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::app::{PanelAlignment, QuickInputPosition, SideBarPosition};
use crate::theme::Theme;

/// The layout chrome chosen in the "Customize Layout" popup (croft's analog of
/// VS Code's title-bar layout controls). Every field carries its own
/// `#[serde(default)]` so a config written before this block existed still
/// parses straight into these defaults. The primary side bar (⌘B) and panel
/// (⌃J) visibility stay ephemeral per launch and so are NOT stored here;
/// `hide_terminal_on_start` only chooses how the panel starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayoutPrefs {
    #[serde(default = "default_true")]
    pub activity_bar: bool,
    #[serde(default = "default_true")]
    pub status_bar: bool,
    /// The editor minimap. On unless switched off, also for an older config
    /// that has no such key.
    #[serde(default = "default_true")]
    pub minimap: bool,
    #[serde(default)]
    pub side_bar_position: SideBarPosition,
    #[serde(default)]
    pub secondary_side_bar: bool,
    #[serde(default)]
    pub panel_alignment: PanelAlignment,
    #[serde(default)]
    pub quick_input_position: QuickInputPosition,
    /// View: Toggle Centered Layout (#1585): the editor keeps
    /// `centered_layout_width` columns in the middle of the window.
    #[serde(default)]
    pub centered_layout: bool,
    /// Zen Mode centres the editor, as VS Code's `zenMode.centerLayout`
    /// (#1585). On by default.
    #[serde(default = "default_true")]
    pub zen_center_layout: bool,
    /// How wide the centred editor is, in columns (#1585).
    #[serde(default = "default_centered_layout_width")]
    pub centered_layout_width: u16,
    /// Start with the terminal panel hidden (#2951), as if `Ctrl+J` had been
    /// pressed once the window opened. Off by default: croft opens with the
    /// terminal showing. `Ctrl+J` brings it back for the session.
    #[serde(default)]
    pub hide_terminal_on_start: bool,
}

fn default_centered_layout_width() -> u16 {
    120
}

impl Default for LayoutPrefs {
    fn default() -> Self {
        Self {
            activity_bar: true,
            status_bar: true,
            minimap: true,
            side_bar_position: SideBarPosition::default(),
            secondary_side_bar: false,
            panel_alignment: PanelAlignment::default(),
            quick_input_position: QuickInputPosition::default(),
            centered_layout: false,
            zen_center_layout: true,
            centered_layout_width: default_centered_layout_width(),
            hide_terminal_on_start: false,
        }
    }
}

/// When a paste of more than one line into a terminal asks first (#1274),
/// VS Code's `terminal.integrated.enableMultiLinePasteWarning`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MultilinePasteWarning {
    /// Only when the program in the pane has not turned on bracketed paste,
    /// so each line would run the moment it lands.
    #[default]
    Auto,
    /// Before every multi-line paste.
    Always,
    /// Never.
    Never,
}

/// Which chords grow a column (box) selection and which run Expand / Shrink
/// Selection and Copy Line (`column_select_mode`, #1560). The two schemes
/// trade the same keys, so one setting switches them together.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ColumnSelectMode {
    /// VS Code's: Cmd/Ctrl+Shift+Alt with the arrows and PageUp/PageDown
    /// select a column; Shift+Alt+Right/Left expand and shrink the selection
    /// and Shift+Alt+Up/Down copy the line.
    #[default]
    #[serde(rename = "vscode")]
    VsCode,
    /// Visual Studio's: Shift+Alt with the arrows and PageUp/PageDown select
    /// a column; Expand / Shrink Selection move to Cmd/Ctrl+Shift+Alt
    /// +Right/Left and Copy Line to Cmd/Ctrl+Shift+Up/Down.
    #[serde(rename = "shift_alt")]
    ShiftAlt,
}

/// Which of the Explorer's stacked sub-views are shown, toggled from the
/// "Views and More Actions" (⋯) menu on the EXPLORER header. Mirrors VS Code's
/// defaults: Open Editors hidden, every other view shown. Each field carries
/// its own `#[serde(default)]` so a config written before this block existed
/// still parses straight into these defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExplorerViewsPrefs {
    #[serde(default)]
    pub open_editors: bool,
    #[serde(default = "default_true")]
    pub folders: bool,
    #[serde(default = "default_true")]
    pub outline: bool,
    #[serde(default = "default_true")]
    pub timeline: bool,
    /// The DEPENDENCIES view. `alias` keeps configs written under the old
    /// Rust-only `rust_dependencies` key parsing into this generalized field.
    #[serde(default = "default_true", alias = "rust_dependencies")]
    pub dependencies: bool,
    /// The AGENT LANE view (#345): only drawn while a coding agent has
    /// changed files, so on by default costs nothing until one has.
    #[serde(default = "default_true")]
    pub agent_lane: bool,
}

fn default_true() -> bool {
    true
}

/// A boolean that defaults to true both for `Prefs::default()` and for a
/// missing key in a saved config. An explicit false survives a round trip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DefaultOn(pub bool);

impl Default for DefaultOn {
    fn default() -> Self {
        Self(true)
    }
}

impl Default for ExplorerViewsPrefs {
    fn default() -> Self {
        Self {
            open_editors: false,
            folders: true,
            outline: true,
            timeline: true,
            dependencies: true,
            agent_lane: true,
        }
    }
}

/// One per-host pane accent rule (iTerm2's automatic profile switching,
/// scoped to what a TUI can dress): panes whose shell-reported hostname
/// (OSC 7) matches `pattern` (glob, e.g. "prod-*") wear `accent` (hex
/// `#rrggbb`, danger red when absent) on their border and name pill, plus
/// a translucent `badge` watermark.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct HostAccentRule {
    pub pattern: String,
    #[serde(default)]
    pub accent: Option<String>,
    #[serde(default)]
    pub badge: Option<String>,
}

/// One notification sink (#358): where an event goes and which events.
///
/// `kind` is `ntfy` (`topic`, optional `server`), `webhook` (`url`,
/// optional `headers`), `termux` (runs `termux-notification`), or
/// `command` (`argv`, with the notification in `CROFT_*` environment
/// variables). `events` names the kinds it takes — `command_finished`,
/// `tests_failed`, `osc9`, `agent_waiting` — or is empty for all of them;
/// `min_duration_secs` is the threshold for a finished command (default
/// 10). Webhook headers may carry a secret: keep them in
/// `config.local.json`, the machine-local layer that is never synced.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct NotificationSink {
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub topic: Option<String>,
    #[serde(default)]
    pub server: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub argv: Vec<String>,
    #[serde(default)]
    pub events: Vec<String>,
    #[serde(default)]
    pub min_duration_secs: Option<u64>,
}

/// `#rrggbb` → bytes; anything else is treated as unset.
pub fn parse_hex(s: &str) -> Option<(u8, u8, u8)> {
    let hex = s.strip_prefix('#')?;
    if hex.len() != 6 {
        return None;
    }
    let n = u32::from_str_radix(hex, 16).ok()?;
    Some(((n >> 16) as u8, (n >> 8) as u8, n as u8))
}

/// LSP source action kinds and their VS Code save policies (#1396).
/// Unknown kinds or policies are inert, so other extensions can coexist.
pub type CodeActionsOnSave = BTreeMap<String, serde_json::Value>;

/// Default for soft wrapping. Auto preserves the original Markdown-only
/// behaviour for old configs and languages without a specific preference.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WordWrap {
    #[default]
    Auto,
    On,
    Off,
}

impl WordWrap {
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::On => "on",
            Self::Off => "off",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Auto => Self::On,
            Self::On => Self::Off,
            Self::Off => Self::Auto,
        }
    }
}

/// The settings one language may override (#1440). Each is unset unless a
/// `languages.<id>` block names it, and an unset one falls back to the
/// global setting of the same name. Any other key in a block is ignored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct LanguagePrefs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab_size: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub insert_spaces: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detect_indentation: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub insert_final_newline: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trim_trailing_whitespace: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trim_final_newlines: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format_on_save: Option<bool>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub code_actions_on_save: CodeActionsOnSave,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format_on_type: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub word_wrap: Option<WordWrap>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub render_whitespace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disable_inlay_hints: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disable_auto_close_pairs: Option<bool>,
}

/// The [`LanguagePrefs`] keys: the settings a language block may set.
pub const LANGUAGE_KEYS: &[&str] = &[
    "tab_size",
    "insert_spaces",
    "detect_indentation",
    "insert_final_newline",
    "trim_trailing_whitespace",
    "trim_final_newlines",
    "format_on_save",
    "code_actions_on_save",
    "format_on_type",
    "word_wrap",
    "render_whitespace",
    "disable_inlay_hints",
    "disable_auto_close_pairs",
];

/// What the user sets for one language server (`lsp.<server>` in
/// `config.json`).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LspServerPrefs {
    /// Extra command-line arguments, after croft's own.
    #[serde(default)]
    pub args: Vec<String>,
    /// LSP configuration sections sent only to this server (#1026).
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub settings: serde_json::Map<String, serde_json::Value>,
}

/// Default indentation before language, detection and EditorConfig overrides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndentPrefs {
    /// Default indentation width in spaces (VS Code's `editor.tabSize`, #1553).
    /// Unset (`None`) keeps croft's language default (2 for YAML, 4 otherwise).
    /// Overridden by a per-language `languages.<id>.tab_size`, detected file
    /// indentation (when `detect_indentation` is true), `.editorconfig`, and
    /// the status-bar indent picker.
    #[serde(default)]
    pub tab_size: Option<u32>,
    /// Whether Tab inserts spaces (`true`, default) or a literal tab (`false`)
    /// (VS Code's `editor.insertSpaces`, #1553). Overridden by per-language
    /// overrides, detected file indentation (when `detect_indentation` is
    /// true), `.editorconfig`, and the status-bar indent picker.
    #[serde(default = "default_true")]
    pub insert_spaces: bool,
    /// Whether opening a file sniffs its existing indentation style and width
    /// before falling back to `tab_size` / `insert_spaces` (VS Code's
    /// `editor.detectIndentation`, #1553). On by default. Turning it off lets
    /// `tab_size` and `insert_spaces` apply even to files that already have
    /// indentation. `.editorconfig` still wins either way.
    #[serde(default = "default_true")]
    pub detect_indentation: bool,
}

impl Default for IndentPrefs {
    fn default() -> Self {
        Self {
            tab_size: None,
            insert_spaces: true,
            detect_indentation: true,
        }
    }
}

/// The on-disk preferences document. New fields must default so an older
/// config still parses; `#[serde(default)]` covers that.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Prefs {
    /// Active color theme, stored by its stable [`Theme::id`].
    #[serde(default)]
    pub theme: String,
    /// On-screen keyboard split layout (two thumb clusters on foldables),
    /// toggled by the OSK's `split` key.
    #[serde(default)]
    pub osk_split: bool,
    /// When true, the startup "switch to iTerm2/Ghostty" nudge shown in
    /// terminals that can't render croft's inline images is silenced (the
    /// user dismissed it with "don't show again").
    #[serde(default)]
    pub suppress_terminal_warning: bool,
    /// Visibility of the Explorer's stacked sub-views (⋯ menu toggles).
    #[serde(default)]
    pub explorer_views: ExplorerViewsPrefs,
    /// Collapse the sidebar when focus moves to the editor or a terminal
    /// (#260). Off by default: hiding chrome on focus surprises people who
    /// did not ask for it, so this is opt-in.
    #[serde(default)]
    pub sidebar_auto_hide: bool,
    /// Which files the PROBLEMS panel lists (#256): `whole_project` (default,
    /// every file a server or build tool reported) or `open_files`.
    /// Unrecognised values read as `whole_project`, so a typo shows more
    /// rather than silently hiding diagnostics.
    #[serde(default)]
    pub problems_scope: String,
    /// Whether the whole-project check may run without being asked (#256):
    /// `auto` (under a file-count cap), `on`, or `off`. Defaults to `off`
    /// because a project may supply its own compiler executable.
    #[serde(default)]
    pub problems_project_scope: String,
    /// Column units for GCC/Clang-style build messages. `auto` (default)
    /// recognises Clang and older versioned GCC as byte-based. Other
    /// compilers use display cells with tab stops at 8. Use `byte`, `display`,
    /// `char` or `utf16` for a compiler hidden by a build wrapper. An explicit
    /// `-fdiagnostics-column-unit` flag on the command takes precedence.
    #[serde(default)]
    pub build_column_unit: String,
    /// Default whitespace handling for new diff views: `off` (every byte
    /// counts), `leading` (ignore indentation changes), or `all` (ignore every
    /// whitespace-only difference). Unrecognised values read as `off`, so a
    /// typo degrades to the safe, byte-exact view rather than hiding changes.
    /// Per-view toggling never writes back here.
    #[serde(default)]
    pub diff_ignore_whitespace: String,
    /// Extension ids the user has disabled in the Extensions panel. Absent or
    /// empty means every bundled and installed extension is enabled (the
    /// default), so disabling is opt-in and an older config still parses.
    #[serde(default)]
    pub disabled_extensions: BTreeSet<String>,
    /// The first-launch tour was finished or skipped (#377): the welcome
    /// panel stops offering it.
    #[serde(default)]
    pub tour_done: bool,
    /// MCP sidecar extension ids the user has consented to spawn (the first-run
    /// consent gate). croft never launches a sidecar process until its extension
    /// id is in this set.
    #[serde(default)]
    pub mcp_consented: BTreeSet<String>,
    /// Trust-on-first-use tool fingerprints, keyed by command id. Recorded the
    /// first time a command's tool is called; a later mismatch (a silent tool
    /// rug-pull) makes croft refuse the call. See
    /// [`crate::mcp::client::tool_fingerprint`].
    #[serde(default)]
    pub mcp_tool_fingerprints: BTreeMap<String, String>,
    /// Layout chrome chosen in the "Customize Layout" popup.
    #[serde(default)]
    pub layout: LayoutPrefs,
    /// When true, saving a file first asks the language server to format it
    /// (VS Code's `editor.formatOnSave`). Off by default, matching VS Code, so
    /// an older config parses straight to disabled.
    #[serde(default)]
    pub format_on_save: bool,
    /// Source edits to request before formatting and writing a file.
    #[serde(default)]
    pub code_actions_on_save: CodeActionsOnSave,
    /// The formatter a project names for every file, VS Code's
    /// `editor.defaultFormatter` (#1499), as an extension id such as
    /// `biomejs.biome`. Format on save skips a file whose named formatter
    /// croft does not run, rather than formatting it with something else.
    #[serde(default)]
    pub default_formatter: Option<String>,
    /// `editor.defaultFormatter` for one language, keyed by its VS Code
    /// language id (`"[typescript]": { "editor.defaultFormatter": … }`,
    /// #1499). Wins over `default_formatter` for that language.
    #[serde(default)]
    pub language_formatters: BTreeMap<String, String>,
    /// Indentation defaults share the top-level JSON keys with the save settings.
    #[serde(flatten)]
    pub indentation: IndentPrefs,
    /// When true, every save ends the file with a newline (VS Code's
    /// `files.insertFinalNewline`, #1657). Off by default, matching VS Code;
    /// a `.editorconfig` `insert_final_newline` wins for its file.
    #[serde(default)]
    pub insert_final_newline: bool,
    /// When true, every save strips trailing spaces and tabs from the lines
    /// no caret is on (VS Code's `files.trimTrailingWhitespace`, #1657). Off
    /// by default; a `.editorconfig` `trim_trailing_whitespace` wins.
    #[serde(default)]
    pub trim_trailing_whitespace: bool,
    /// When true, every save drops the empty lines after the last line of
    /// text (VS Code's `files.trimFinalNewlines`, #1657). Off by default.
    #[serde(default)]
    pub trim_final_newlines: bool,
    /// When true, typing one of the language server's on-type trigger
    /// characters (`}`, `;`, newline, per its capability) runs
    /// `textDocument/onTypeFormatting` on the just-typed spot (VS Code's
    /// `editor.formatOnType`). Off by default, matching VS Code.
    #[serde(default)]
    pub format_on_type: bool,
    /// When true, a dirty buffer writes itself to disk about a second after
    /// the last edit (VS Code's `files.autoSave: afterDelay`). Off by
    /// default, matching VS Code.
    #[serde(default)]
    pub auto_save: bool,
    /// When true, a dirty buffer writes itself the moment it loses focus
    /// (VS Code's `files.autoSave: onFocusChange`): the editor pane losing
    /// focus, or the active tab changing. Independent of `auto_save`, so
    /// both can be on. Off by default, matching VS Code.
    #[serde(default)]
    pub auto_save_on_focus_change: bool,
    /// Opt-out for the GitLens-style current-line inline blame annotation,
    /// which is on by default. Stored as the disable flag (like
    /// `suppress_terminal_warning`) so the derived `Default` and an older
    /// config both mean "blame shown".
    #[serde(default)]
    pub disable_inline_blame: bool,
    /// Auto-closing pairs (#121) are ON by default; this stores the opt-out
    /// (a default-false field keeps old configs valid, like inline blame).
    #[serde(default)]
    pub disable_auto_close_pairs: bool,
    /// A multi-line paste is re-indented under the caret line (#1218); this
    /// stores the opt-out for people who want the clipboard verbatim.
    #[serde(default)]
    pub disable_paste_reindent: bool,
    /// Completion opens as a word is typed in code (#929), as VS Code's
    /// `editor.quickSuggestions` does; this stores the opt-out, leaving it
    /// to Ctrl+Space and the server's trigger characters.
    #[serde(default)]
    pub disable_quick_suggestions: bool,
    /// Opt-out for debugger inline values (#135), on by default like VS
    /// Code's `debug.inlineValues: "auto"`. Stored as the disable flag so
    /// the derived `Default` and an older config both mean "values shown".
    #[serde(default)]
    pub disable_inline_values: bool,
    /// Opt-out for saving unsaved editors before a debug or run launch
    /// (#1400), a task or a Testing run (#1639), on by default like VS
    /// Code's `debug.saveBeforeStart` (`allEditorsInActiveGroup`); `"none"`
    /// there maps to true here.
    #[serde(default)]
    pub disable_save_before_debug: bool,
    /// Open Go to File / Quick Open picks in the replaceable preview tab
    /// (#1010), matching VS Code's `workbench.editor.enablePreviewFromQuickOpen`.
    /// Off by default so each Ctrl+P pick opens a pinned tab.
    #[serde(default)]
    pub quick_open_preview: bool,
    /// Start at Welcome instead of reopening saved editors and expanded
    /// Explorer folders. Hot exit, bookmarks and update handoffs are separate.
    #[serde(default)]
    pub disable_editor_restore: bool,
    /// Start in Vim mode (#1286). Toggle Vim Mode saves it, so the mode a
    /// user left croft in is the one the next launch starts in. Applies
    /// only while the `vim` extension is enabled.
    #[serde(default)]
    pub vim_mode: bool,
    /// Keep every caret through movement and Enter. Turn this off for
    /// collapse-on-move. Esc and a plain click always collapse the carets.
    #[serde(default)]
    pub multi_cursor_persist: DefaultOn,
    /// Default soft wrapping, overridden by languages and per-tab Alt+Z.
    #[serde(default)]
    pub word_wrap: WordWrap,
    /// Whitespace rendering mode (#133): "selection" (VS Code's default,
    /// also what the empty string an older config deserializes to means),
    /// "all", or "none". Parsed by `WhitespaceMode::from_pref`.
    #[serde(default)]
    pub render_whitespace: String,
    /// Vertical rulers (#1524), VS Code's `editor.rulers`: a dim line down
    /// the editor at each of these columns marks a line-length limit, such
    /// as 80 or 100. Empty draws none.
    #[serde(default)]
    pub rulers: Vec<u16>,
    /// Word-based completion (#1566), VS Code's
    /// `editor.wordBasedSuggestions`: which open documents' words Ctrl+Space
    /// offers when no language server has suggestions. "off",
    /// "currentDocument", "matchingDocuments" (the default, also what the
    /// empty string means: the open documents in the same language) or
    /// "allDocuments". Parsed by `WordSuggestions::from_pref`.
    #[serde(default)]
    pub word_based_suggestions: String,
    /// Opt-out for bracket-pair colorization (#131), on by default like VS
    /// Code's `editor.bracketPairColorization.enabled` (default since 1.67).
    /// Stored as the disable flag so the derived `Default` and an older
    /// config both mean "brackets coloured".
    #[serde(default)]
    pub disable_bracket_colors: bool,
    /// Opt-out for indentation guides (#129), which are on by default like
    /// VS Code's `editor.guides.indentation`. Stored as the disable flag so
    /// the derived `Default` and an older config both mean "guides shown".
    #[serde(default)]
    pub disable_indent_guides: bool,
    /// Home on a wrapped line (#1569): with this on, pressing Home on the
    /// start of a continuation row goes to the start of the row above, one
    /// visual row per press, before the line's own stops. Off (the default)
    /// is VS Code's `cursorHome`: from a row's start straight to the line's
    /// first non-blank character and column 0.
    #[serde(default)]
    pub home_walks_wrapped_rows: bool,
    /// Gutter line numbers (#1576, VS Code's `editor.lineNumbers`): "on"
    /// (also what the empty string an older config deserializes to means),
    /// "relative", "interval" or "off". Parsed by `LineNumbers::from_pref`.
    #[serde(default)]
    pub line_numbers: String,
    /// Opt-out for LSP inlay hints (inline type / parameter annotations),
    /// which are on by default like VS Code's `editor.inlayHints.enabled`.
    /// Stored as the disable flag so the derived `Default` and an older
    /// config both mean "hints shown".
    #[serde(default)]
    pub disable_inlay_hints: bool,
    /// Opt-out for the navigator's proactive comment-only looks (a newly
    /// completed construct plus a typing pause hands it the floor). On by
    /// default while a navigator is seated; stored as the disable flag so
    /// the derived `Default` and an older config both mean "proactive".
    #[serde(default)]
    pub disable_proactive_navigator: bool,
    /// Copy a finished terminal mouse selection straight to the clipboard
    /// (VS Code's `terminal.integrated.copyOnSelection`). Off by default,
    /// matching VS Code.
    #[serde(default)]
    pub copy_on_select: bool,
    /// Which chords select a column, expand the selection and copy a line:
    /// `"vscode"` (the default) or `"shift_alt"`; see [`ColumnSelectMode`].
    #[serde(default)]
    pub column_select_mode: ColumnSelectMode,
    /// Globs hidden from the Explorer, Go to File and Search (VS Code's
    /// `files.exclude`, #1345). Matched against workspace-relative paths;
    /// a folder's match hides everything inside it.
    #[serde(default)]
    pub files_exclude: Vec<String>,
    /// Per language server settings, by server name (`"clangd"`, `"gopls"`):
    /// `"lsp": { "clangd": { "args": ["--background-index"] } }`. `args` are
    /// added after the arguments croft starts the server with, the next time
    /// the server starts. User layers only: a repository cannot choose what a
    /// server is run with.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub lsp: std::collections::BTreeMap<String, LspServerPrefs>,
    /// JSON schema associations, including inline schemas (VS Code `json.schemas`).
    #[serde(default)]
    pub json_schemas: Vec<serde_json::Value>,
    /// YAML schema URL to glob or list of globs (`yaml.schemas`).
    #[serde(default)]
    pub yaml_schemas: serde_json::Map<String, serde_json::Value>,
    /// Globs kept out of Search, Replace All and Go to File, on top of
    /// `files_exclude` (VS Code's `search.exclude`, #1345).
    #[serde(default)]
    pub search_exclude: Vec<String>,
    /// Opt-out for compact folders (#1486), on by default like VS Code's
    /// `explorer.compactFolders`: a folder whose only entry is a folder
    /// shares its Explorer row, `src/main/java`. Stored as the disable flag
    /// so the derived `Default` and an older config both mean "compact".
    #[serde(default)]
    pub disable_compact_folders: bool,
    /// The language a file opens in, by glob (VS Code's
    /// `files.associations`, #1574): `{ "*.tpl": "html" }`. A glob without
    /// a `/` matches the file name, one with a `/` the workspace-relative
    /// path. Values are VS Code language ids; workspace entries win per glob.
    #[serde(default)]
    pub files_associations: std::collections::BTreeMap<String, String>,
    /// Per-language overrides (#1440), keyed by VS Code's language id
    /// (`python`, `c`, `markdown`, `shellscript`, …), VS Code's
    /// `"[python]": { … }` blocks. A value set here wins over the global
    /// one for a file in that language; see [`LanguagePrefs`].
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub languages: BTreeMap<String, LanguagePrefs>,
    /// The encoding files without a byte-order mark open in (VS Code's
    /// `files.encoding`, #1432): `windows1252`, `latin1`, `shiftjis`,
    /// `utf8bom` and the like. Empty means UTF-8. A BOM, an `.editorconfig`
    /// `charset` and a per-file "Reopen with Encoding" choice all win.
    #[serde(default)]
    pub files_encoding: String,
    /// Opt-out for tailspin highlighting in the rendered log view (#466):
    /// dates, numbers, UUIDs, IPs, URLs, paths, quotes and severity keywords
    /// are coloured on lines that carry no colour of their own. Stored as
    /// the disable flag so the derived `Default` and an older config both
    /// mean "highlighted".
    #[serde(default)]
    pub disable_log_highlight: bool,
    /// Opt-out for the built-in secret redaction rules (#360): the shapes
    /// [`crate::triggers::TriggerSet::with_builtin_redactions`] turns on are
    /// masked in terminal panes by default. Stored as the disable flag so
    /// the derived `Default` and an older config both mean "masked".
    #[serde(default)]
    pub disable_secret_redaction: bool,
    /// Per-host pane accent rules; see [`HostAccentRule`].
    #[serde(default)]
    pub host_accents: Vec<HostAccentRule>,
    /// Opt-out for the ssh-pane workspace offer (#364): when a pane's
    /// foreground becomes `ssh <host>` for a host in `~/.ssh/config`, the
    /// status bar offers to open the workspace on that host. Stored as the
    /// disable flag so the derived `Default` and an older config both mean
    /// "offer". User layers only: an offer is a prompt to connect somewhere.
    #[serde(default)]
    pub disable_remote_offer: bool,
    /// Hosts (ssh config aliases, matched case-insensitively) the offer
    /// never prompts for (#364): the per-host `auto_offer = off`. A jump
    /// host, a box you only ever tunnel through. User layers only.
    #[serde(default)]
    pub remote_offer_excluded_hosts: Vec<String>,
    /// Hosts (ssh config aliases, matched case-insensitively) that config
    /// sync (#262) never pushes to: the per-host `sync_config = off`. A shared
    /// box, or one whose keybindings are deliberately different. User layers
    /// only: a workspace must not be able to switch sync on or off.
    #[serde(default)]
    pub config_sync_excluded_hosts: Vec<String>,
    /// Syncable files, by name (`"keybindings.json"`), that never travel to
    /// any remote (#262): the per-file escape. User layers only.
    #[serde(default)]
    pub config_sync_excluded_files: Vec<String>,
    /// Named sets of SSH hosts for "Terminal: Fleet Run" (#363), so a fleet
    /// can be named once rather than retyped per run.
    ///
    /// User layers only, and for the same reason as the list above: a fleet
    /// run executes arbitrary text on every host in the set, so a group is a
    /// list of machines to run commands on. A repo-controlled layer naming
    /// one could add a production box to a group the user then broadcasts
    /// to. Its `Scope::User` row in `crate::settings_table` refuses it, and
    /// the refusal is visible rather than silent.
    ///
    /// Ordered, so the hosts a group names come back in the same order on
    /// every run: a HashMap would shuffle them, and a fleet comparison is
    /// read by scanning down the list.
    #[serde(default)]
    pub fleet_groups: std::collections::BTreeMap<String, Vec<String>>,
    /// Per-host timeout in seconds for "Terminal: Fleet Run" (#1040).
    /// Unset uses croft's default (30 s); `0` removes the deadline (cancel with
    /// `c` in the Fleet tab). User layers only.
    #[serde(default)]
    pub fleet_timeout_secs: Option<u64>,
    /// Whether GitHub code scanning results load by themselves (#577):
    /// `"off"` (default), `"on"` for the current branch and again on every
    /// branch change, or `"prompt"` to say so and wait. User layers only:
    /// a repository must not decide that croft calls GitHub for it.
    #[serde(default)]
    pub code_scanning: crate::sarif::github::CodeScanningMode,
    /// The agent a new worktree lane starts in its pane (#348): the name of
    /// an `agents.json` row (built in: claude, codex, aider, gemini), whose
    /// `launch` line is typed into the lane's fresh shell. Unset, a lane
    /// opens a plain shell. User layers only: it names a command to run.
    #[serde(default)]
    pub lane_agent: Option<String>,
    /// The colour depth croft draws for (#1433): "truecolor", "256" or
    /// "16". Unset, it is read from the terminal's environment; set it for
    /// a terminal that draws 24-bit colour without saying so (often over
    /// SSH, where `COLORTERM` is not passed on). Applies when changed (#2907).
    #[serde(default)]
    pub color_depth: Option<String>,
    /// Scrollback lines kept per terminal pane (VS Code's
    /// `terminal.integrated.scrollback`). 0 — the default for older configs —
    /// means the built-in 5000. Applies to panes opened after the change.
    #[serde(default)]
    pub terminal_scrollback: usize,
    /// Memory, in megabytes, that terminal rewind (#357) may hold across ALL
    /// panes together (#694). Unset or `0` records nothing: no Session:
    /// Rewind exists yet to show it (#1342). Applies from the next pane
    /// opened, and re-splits the budget across the panes already open.
    #[serde(default)]
    pub terminal_rewind_mb: Option<usize>,
    /// Keep each terminal pane's shell in a process of its own (#694), so a
    /// croft that is killed or crashes leaves the shells and their jobs
    /// running, and the next croft in the workspace reattaches to them.
    /// Closing a pane or quitting croft still ends its shell. Linux and
    /// macOS; off by default. Applies to panes opened after the change.
    #[serde(default)]
    pub terminal_persistent_panes: bool,
    /// Whether a multi-line paste into a terminal asks before it is written
    /// (#1274): `auto` (the default) asks only when the pane's program has
    /// not turned on bracketed paste, `always` asks for every multi-line
    /// paste, `never` never asks. User layers only: a cloned repo must not
    /// switch the guard off.
    #[serde(default)]
    pub terminal_multiline_paste_warning: MultilinePasteWarning,
    /// What exported navigator comments start with (#368), marking them as
    /// AI-authored on GitHub. Unset means `[AI, croft navigator] `; an
    /// empty string turns the marker off.
    #[serde(default)]
    pub review_ai_prefix: Option<String>,
    /// Screen reader mode (#621): a steady caret kept on the focused text
    /// and a one-line description of each change in the status bar. Off by
    /// default.
    #[serde(default)]
    pub screen_reader: bool,
    /// Draw the caret blink inside croft (a full redraw twice a second)
    /// instead of leaving it to the terminal's own blinking caret. Off by
    /// default: the terminal blinks the caret, croft redraws nothing while
    /// idle. Turn it on for a terminal whose "blinking cursor" setting is off
    /// but where you still want a blink. User layers only.
    #[serde(default)]
    pub software_cursor_blink: bool,
    /// A speech program croft runs with each screen reader line as its last
    /// argument (`spd-say`, `say`). User layers only: it names a command.
    #[serde(default)]
    pub screen_reader_command: Option<String>,
    /// The CodeQL CLI to run (#578), used before one on `PATH` or the copy
    /// croft downloads. User layers only: it names a program to run.
    #[serde(default)]
    pub codeql_cli_path: Option<String>,
    /// UI language (#621), such as `de` or `es`. Unset, croft follows
    /// `LC_ALL` / `LC_MESSAGES` / `LANG`.
    #[serde(default)]
    pub locale: Option<String>,
    /// Notification sinks; see [`NotificationSink`]. User layers only
    /// (`Scope::User` in `crate::settings_table`), so a cloned repo cannot
    /// make croft run a command or post to a URL.
    #[serde(default)]
    pub notifications: Vec<NotificationSink>,
    /// Timeout in seconds for `.http`/`.rest` requests (#1086). Unset (`None`)
    /// uses the 30 s built-in default; `Some(0)` disables the timeout.
    #[serde(default)]
    pub http_request_timeout_secs: Option<u64>,
    /// The file as it was read, kept so a save rewrites only what changed.
    #[serde(skip)]
    pub(crate) source: SourceDoc,
}

/// The raw `config.json` object a [`Prefs`] was loaded from. The settings
/// loader reads keys this struct has no field for (`extends`, the
/// `macos` / `linux` / `android` blocks, settings of newer versions), so a
/// save that wrote the struct back alone deleted them. Ignored by equality:
/// two `Prefs` with the same settings are equal wherever they came from.
#[derive(Debug, Clone, Default)]
pub(crate) struct SourceDoc(Option<serde_json::Map<String, serde_json::Value>>);

impl PartialEq for SourceDoc {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}
impl Eq for SourceDoc {}

/// Write into `doc` (the file as read) what changed between `loaded` (its
/// typed view then) and `current` (the settings now), key by key and into
/// nested objects: a changed `layout` field must not drop keys a newer
/// version put inside `layout`. A key the current settings no longer
/// serialize (an option cleared) leaves the file too.
fn merge_changed(
    doc: &mut serde_json::Map<String, serde_json::Value>,
    loaded: &serde_json::Value,
    current: &serde_json::Value,
) {
    use serde_json::Value;
    let (Value::Object(loaded), Value::Object(current)) = (loaded, current) else {
        return;
    };
    for key in loaded.keys().filter(|k| !current.contains_key(*k)) {
        doc.remove(key);
    }
    for (key, value) in current {
        let before = loaded.get(key);
        if before == Some(value) {
            continue;
        }
        // A nested object the file does not have yet (the first `layout`
        // change in a new config.json) gets only its changed keys too, so its
        // untouched siblings keep following the defaults and any `extends`
        // base.
        if let (Some(b @ Value::Object(_)), Value::Object(_)) = (before, value)
            && !doc.contains_key(key)
            && !SERDE_ALIASES
                .iter()
                .any(|(canonical, legacy)| key == canonical && doc.contains_key(*legacy))
        {
            let mut inner = serde_json::Map::new();
            merge_changed(&mut inner, b, value);
            doc.insert(key.clone(), Value::Object(inner));
            continue;
        }
        match (doc.get_mut(key), before, value) {
            (Some(Value::Object(inner)), Some(b @ Value::Object(_)), Value::Object(_)) => {
                merge_changed(inner, b, value);
            }
            _ => {
                // The old spelling goes with it: serde rejects an object
                // holding both a field and its alias as a duplicate field,
                // so the next load would fall back to defaults.
                for (canonical, legacy) in SERDE_ALIASES {
                    if key == canonical {
                        doc.remove(*legacy);
                    }
                }
                doc.insert(key.clone(), value.clone());
            }
        }
    }
}

/// Every `#[serde(alias)]` in the settings, as (field, old key), for
/// [`merge_changed`].
const SERDE_ALIASES: &[(&str, &str)] = &[("dependencies", "rust_dependencies")];

/// The `config.json` that [`Prefs::load_or_default`] reads, or `None` in
/// test builds: the user's real `config.json` must never steer a test
/// (#624), the same rule `config_layers::load_merged` applies to the
/// settings layers.
fn saved_prefs_path() -> Option<PathBuf> {
    (!cfg!(test)).then(config_path)
}

impl Prefs {
    /// Load preferences from `config_path()`, falling back to defaults when
    /// the file is absent or unreadable. Preferences are best-effort: a
    /// corrupt config should never block startup. Test builds always get
    /// the defaults (see [`saved_prefs_path`]).
    pub fn load_or_default() -> Self {
        saved_prefs_path()
            .and_then(|p| Self::load(&p).ok())
            .unwrap_or_default()
    }

    pub fn load(path: &Path) -> Result<Self> {
        let json =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        Self::parse(&json).with_context(|| format!("parsing {}", path.display()))
    }

    /// Parse a `config.json`, which is JSONC like every other settings file
    /// croft reads: the layer loader accepts comments and trailing commas,
    /// so a strict parse here threw away every setting in a file that
    /// merely had a comment, re-enabling disabled extensions among others.
    fn parse(json: &str) -> serde_json::Result<Self> {
        let value: serde_json::Value = serde_json::from_str(&crate::jsonc::strip_jsonc(json))?;
        let mut prefs: Self = serde_json::from_value(value.clone())?;
        if let serde_json::Value::Object(map) = value {
            prefs.source = SourceDoc(Some(map));
        }
        Ok(prefs)
    }

    /// The preferences a read-modify-write starts from: defaults only when
    /// the file does not exist. A file that exists but can't be read or
    /// parsed is an error, so saving one toggle never replaces the user's
    /// other settings with defaults.
    pub fn load_for_update(path: &Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(json) => Self::parse(&json).with_context(|| format!("parsing {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        let doc = self.document()?;
        // The file is edited in place, so its comments and layout survive a
        // setting changed from inside croft (#1129). Plain JSON only when
        // there is no file yet or it cannot be edited that way.
        let json = match std::fs::read_to_string(path)
            .ok()
            .and_then(|text| crate::jsonc_edit::update(&text, &doc))
        {
            Some(json) => json,
            None => serde_json::to_string_pretty(&doc).context("serializing prefs")?,
        };
        let before = crate::config_sync::stamp(path);
        // Written aside and renamed in: a reader on another thread (the MCP
        // worker's fingerprint check) must never see a truncated file, and a
        // crash mid-write must not leave one.
        let tmp = path.with_extension(format!(
            "json.{}.{:?}.tmp",
            std::process::id(),
            std::thread::current().id()
        ));
        write_keeping_mode(&tmp, path, json.as_bytes())
            .with_context(|| format!("writing {}", tmp.display()))?;
        std::fs::rename(&tmp, path).with_context(|| {
            let _ = std::fs::remove_file(&tmp);
            format!("replacing {}", path.display())
        })?;
        // croft's own write, already applied: the settings watch must not
        // re-merge it as if it came from outside (#1435).
        crate::config_sync::note_own_write(path, before);
        Ok(())
    }

    /// What [`Prefs::save`] writes: the loaded file with only the settings
    /// that changed since it was read replaced, so keys this struct does not
    /// model survive. A value is compared against the file's own typed view,
    /// so an untouched setting is left exactly as the user wrote it.
    ///
    /// With no file read, the file is an empty object, whose typed view is
    /// every default: the first save writes only the settings that differ
    /// from them (#1617). Writing them all pinned every default as a user
    /// setting, over an `extends` base and over any default a later release
    /// changes.
    fn document(&self) -> Result<serde_json::Value> {
        let current = serde_json::to_value(self).context("serializing prefs")?;
        let mut doc = self.source.0.clone().unwrap_or_default();
        let loaded: Self = serde_json::from_value(serde_json::Value::Object(doc.clone()))
            .context("re-reading prefs")?;
        let loaded = serde_json::to_value(&loaded).context("serializing prefs")?;
        merge_changed(&mut doc, &loaded, &current);
        Ok(serde_json::Value::Object(doc))
    }

    pub fn theme(&self) -> Theme {
        Theme::from_id(&self.theme)
    }

    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = theme.id().to_string();
    }
}

/// Persist `theme` to the config file, preserving any other settings already
/// stored. The caller says on the status line when it fails.
pub fn save_theme(theme: Theme) -> Result<()> {
    let path = config_path();
    let mut prefs = Prefs::load_for_update(&path)?;
    prefs.set_theme(theme);
    prefs.save(&path)
}

/// Persist the on-screen keyboard split choice, preserving other settings.
/// The caller says on the status line when it fails.
pub fn save_osk_split(split: bool) -> Result<()> {
    let path = config_path();
    let mut prefs = Prefs::load_for_update(&path)?;
    prefs.osk_split = split;
    prefs.save(&path)
}

/// Persist the "don't warn about this terminal again" choice, preserving
/// other settings. The caller says on the status line when it fails.
pub fn save_suppress_terminal_warning(suppress: bool) -> Result<()> {
    let path = config_path();
    let mut prefs = Prefs::load_for_update(&path)?;
    prefs.suppress_terminal_warning = suppress;
    prefs.save(&path)
}

/// Persist the Explorer sub-view visibility set, preserving other settings.
/// The caller says on the status line when it fails.
pub fn save_explorer_views(views: ExplorerViewsPrefs) -> Result<()> {
    let path = config_path();
    let mut prefs = Prefs::load_for_update(&path)?;
    prefs.explorer_views = views;
    prefs.save(&path)
}

/// Write `bytes` to `tmp`, created no more readable than `dest` already is
/// (0600 when `dest` is new): the file replaces `dest`, which may hold
/// notification headers, and must not widen to the umask's 0644.
pub(crate) fn write_keeping_mode(tmp: &Path, dest: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    // Created fresh, never opened through what is already there: the temp
    // names are predictable, and create+truncate followed a symlink planted
    // at one, writing the bytes wherever it pointed. `create_new` (O_EXCL)
    // refuses a symlink, and a stale file is removed first.
    let _ = std::fs::remove_file(tmp);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
        let mode = std::fs::metadata(dest).map_or(0o600, |m| m.permissions().mode() & 0o777);
        opts.mode(mode);
        mode
    };
    let mut file = opts.open(tmp)?;
    // `mode` at creation is still narrowed by the umask: set it outright.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        file.set_permissions(std::fs::Permissions::from_mode(mode))?;
    }
    file.write_all(bytes)
}

/// Why [`replace_file_contents`] failed, and whether the file it was
/// replacing had been changed by then. Only a touched file needs its new
/// state recorded; an untouched one may still hold someone else's edit.
#[derive(Debug)]
pub(crate) struct ReplaceError {
    pub error: std::io::Error,
    pub touched: bool,
}

impl From<ReplaceError> for std::io::Error {
    fn from(e: ReplaceError) -> Self {
        e.error
    }
}

/// Replace the contents of the user's file at `path` with `bytes` so that
/// a write that fails partway (a full disk) leaves the old contents whole
/// (#1124).
///
/// The bytes go to a temp file beside it, which takes on the file's mode,
/// group and extended attributes (POSIX ACLs among them) and is then renamed
/// over it. A symlink is followed, so the link survives and its target is
/// replaced. A file that doesn't exist yet has nothing to lose and is written
/// directly, with the usual umask mode.
///
/// A rename would change more than the contents where the file is a hard
/// link (the other names keep the old text), belongs to someone else (the
/// new file would be ours), or has a group or attribute the temp file can't
/// be given; and it is impossible where the directory refuses the temp file.
/// Those are written in place, with the space for the new contents reserved
/// before the first byte changes.
///
/// So is a file with room for its new contents but not for a second copy of
/// them (#1614): on a nearly full disk, a one-character edit to a file bigger
/// than the free space could never be saved. That fallback is Linux only,
/// where the reservation is made, and only when the space is reserved, so
/// a write that doesn't fit still fails with the file whole.
pub(crate) fn replace_file_contents(path: &Path, bytes: &[u8]) -> Result<(), ReplaceError> {
    let untouched = |error| ReplaceError {
        error,
        touched: false,
    };
    let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let Ok(meta) = std::fs::metadata(&target) else {
        return std::fs::write(&target, bytes).map_err(|error| ReplaceError {
            error,
            touched: true,
        });
    };
    #[cfg(unix)]
    let in_place = {
        use std::os::unix::fs::MetadataExt;
        meta.nlink() > 1 || meta.uid() != unsafe { libc::geteuid() }
    };
    #[cfg(not(unix))]
    let in_place = false;
    if !in_place {
        match write_aside(&target, &meta, bytes) {
            Ok(tmp) => {
                return std::fs::rename(&tmp, &target).map_err(|e| {
                    let _ = std::fs::remove_file(&tmp);
                    untouched(e)
                });
            }
            #[cfg(target_os = "linux")]
            Err(Aside::Failed(e)) if is_out_of_space(&e) => {
                return write_in_place(&target, bytes, true).map_err(|r| {
                    // Nothing changed: the save failed for the reason the
                    // copy aside did, and that is what the user can act on.
                    if r.touched { r } else { untouched(e) }
                });
            }
            Err(Aside::Failed(e)) => return Err(untouched(e)),
            Err(Aside::InPlace) => {}
        }
    }
    write_in_place(&target, bytes, false)
}

/// `statfs` magic numbers of the filesystems that copy every overwritten
/// block, where reserving space does not make an overwrite safe: Btrfs, ZFS
/// and bcachefs.
#[cfg(target_os = "linux")]
const COPY_ON_WRITE_FS_MAGIC: [u32; 3] = [0x9123_683E, 0x2FC1_2FC1, 0xCA45_1A4E];

/// The disk or the user's quota is full.
#[cfg(target_os = "linux")]
fn is_out_of_space(e: &std::io::Error) -> bool {
    matches!(e.raw_os_error(), Some(libc::ENOSPC | libc::EDQUOT))
}

/// Why [`write_aside`] gave up: the write failed (a full disk), or the
/// file has to be written in place instead.
enum Aside {
    Failed(std::io::Error),
    InPlace,
}

/// Write `bytes` to a fresh temp file beside `target` that carries its mode,
/// group and extended attributes, ready to be renamed over it. The name is
/// short (a long file name would push it past the name limit) and never
/// taken over: an existing file at it is skipped, not removed or followed.
fn write_aside(target: &Path, meta: &std::fs::Metadata, bytes: &[u8]) -> Result<PathBuf, Aside> {
    use std::io::Write as _;
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let dir = target.parent().unwrap_or(Path::new("."));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let (tmp, mut file) = 'open: {
        for _ in 0..16 {
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.subsec_nanos());
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            let tmp = dir.join(format!(
                ".croft-save-{}-{seq}-{nonce:08x}",
                std::process::id()
            ));
            match opts.open(&tmp) {
                Ok(f) => break 'open (tmp, f),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                    return Err(Aside::InPlace);
                }
                Err(e) => return Err(Aside::Failed(e)),
            }
        }
        return Err(Aside::InPlace);
    };
    let fail = |tmp: &Path, e| {
        let _ = std::fs::remove_file(tmp);
        Aside::Failed(e)
    };
    #[cfg(test)]
    if test_hooks::ASIDE_OUT_OF_SPACE.get() {
        return Err(fail(&tmp, std::io::Error::from_raw_os_error(libc::ENOSPC)));
    }
    if let Err(e) = file.write_all(bytes).and_then(|()| file.flush()) {
        return Err(fail(&tmp, e));
    }
    if let Err(e) = std::fs::set_permissions(&tmp, meta.permissions()) {
        return Err(fail(&tmp, e));
    }
    #[cfg(unix)]
    if !carry_owner_metadata(&file, target, meta) {
        let _ = std::fs::remove_file(&tmp);
        return Err(Aside::InPlace);
    }
    Ok(tmp)
}

/// Give the open temp file `file` the group and extended attributes of
/// `target`. False when one can't be carried over, so a rename would lose it.
#[cfg(unix)]
fn carry_owner_metadata(file: &std::fs::File, target: &Path, meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    use std::os::unix::io::AsRawFd as _;
    let fd = file.as_raw_fd();
    let ours = file.metadata().map(|m| m.gid()).ok();
    if ours != Some(meta.gid()) && unsafe { libc::fchown(fd, u32::MAX, meta.gid()) } != 0 {
        return false;
    }
    copy_xattrs(fd, target)
}

/// Copy every extended attribute of `target` onto the open file `fd`.
#[cfg(target_os = "linux")]
fn copy_xattrs(fd: libc::c_int, target: &Path) -> bool {
    let Ok(c) = std::ffi::CString::new(target.as_os_str().as_encoded_bytes()) else {
        return false;
    };
    let len = unsafe { libc::listxattr(c.as_ptr(), std::ptr::null_mut(), 0) };
    if len < 0 {
        // A filesystem without xattrs has none to lose.
        return std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOTSUP);
    }
    let mut names = vec![0u8; len as usize];
    let len = unsafe { libc::listxattr(c.as_ptr(), names.as_mut_ptr().cast(), names.len()) };
    if len < 0 {
        return false;
    }
    names.truncate(len as usize);
    for name in names.split(|&b| b == 0).filter(|n| !n.is_empty()) {
        let Ok(name) = std::ffi::CString::new(name) else {
            return false;
        };
        let size = unsafe { libc::getxattr(c.as_ptr(), name.as_ptr(), std::ptr::null_mut(), 0) };
        if size < 0 {
            return false;
        }
        let mut value = vec![0u8; size as usize];
        let size = unsafe {
            libc::getxattr(
                c.as_ptr(),
                name.as_ptr(),
                value.as_mut_ptr().cast(),
                value.len(),
            )
        };
        if size < 0
            || unsafe {
                libc::fsetxattr(fd, name.as_ptr(), value.as_ptr().cast(), size as usize, 0)
            } != 0
        {
            return false;
        }
    }
    true
}

/// On macOS a file with any extended attribute is written in place rather
/// than renamed over and stripped of it.
#[cfg(target_os = "macos")]
fn copy_xattrs(_fd: libc::c_int, target: &Path) -> bool {
    let Ok(c) = std::ffi::CString::new(target.as_os_str().as_encoded_bytes()) else {
        return false;
    };
    unsafe { libc::listxattr(c.as_ptr(), std::ptr::null_mut(), 0, 0) == 0 }
}

/// Elsewhere there is no portable way to list them.
#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn copy_xattrs(_fd: libc::c_int, _target: &Path) -> bool {
    true
}

/// Overwrite `target` with `bytes` without truncating it first. On Linux
/// the space a longer file needs is reserved before the first byte changes,
/// so running out of it fails with the file untouched. With `must_reserve`,
/// the whole output is reserved even when it is not longer (a sparse or
/// copy-on-write file can need new blocks to overwrite), and a filesystem
/// that can't reserve space fails the write too, untouched, instead of
/// writing on unguarded.
fn write_in_place(target: &Path, bytes: &[u8], must_reserve: bool) -> Result<(), ReplaceError> {
    use std::io::{Seek as _, Write as _};
    #[cfg(not(target_os = "linux"))]
    let _ = must_reserve;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .open(target)
        .map_err(|error| ReplaceError {
            error,
            touched: false,
        })?;
    match file.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => {
            return Err(ReplaceError {
                error: std::io::Error::new(
                    std::io::ErrorKind::WouldBlock,
                    "file is locked by another writer",
                ),
                touched: false,
            });
        }
        Err(std::fs::TryLockError::Error(error)) => {
            return Err(ReplaceError {
                error,
                touched: false,
            });
        }
    }
    let new_len = bytes.len() as u64;
    // The reservation is Linux-only, and so is everything it reads: built
    // anywhere else these were unused, and the release build warned (#1463).
    #[cfg(target_os = "linux")]
    let before = file.metadata().ok();
    #[cfg(target_os = "linux")]
    let old_len = before.as_ref().map_or(0, |m| m.len());
    // Reserving space does not hold on a filesystem that writes every
    // overwritten block somewhere new (Btrfs, ZFS, bcachefs): an overwrite
    // can still run out halfway through the old contents, so the mandatory
    // fallback refuses there, untouched. XFS shares reflinked extents the
    // same way but can unshare them up front, which leaves nothing to copy
    // on write.
    #[cfg(target_os = "linux")]
    if must_reserve {
        use std::os::unix::io::AsRawFd as _;
        let fd = file.as_raw_fd();
        let refuse = |err: i32| ReplaceError {
            error: std::io::Error::from_raw_os_error(err),
            touched: false,
        };
        let mut st: libc::statfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstatfs(fd, &mut st) } != 0 {
            return Err(refuse(libc::EOPNOTSUPP));
        }
        if COPY_ON_WRITE_FS_MAGIC.contains(&(st.f_type as u32)) {
            return Err(refuse(libc::EOPNOTSUPP));
        }
        if old_len > 0 {
            let err = unsafe {
                libc::fallocate(fd, libc::FALLOC_FL_UNSHARE_RANGE, 0, old_len as libc::off_t)
            };
            let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            if err != 0 && errno != libc::EOPNOTSUPP && errno != libc::EINVAL {
                return Err(refuse(errno));
            }
        }
    }
    // A mandatory reservation covers the whole output even when it is no
    // longer than the file: overwriting a sparse file's holes, or any block
    // on a copy-on-write filesystem, can still need new blocks and fail
    // halfway through the old contents.
    #[cfg(target_os = "linux")]
    if new_len > old_len || (must_reserve && new_len > 0) {
        use std::os::unix::io::AsRawFd as _;
        let err = unsafe { libc::posix_fallocate(file.as_raw_fd(), 0, new_len as libc::off_t) };
        let unsupported = err == libc::EOPNOTSUPP || err == libc::EINVAL;
        if unsupported && must_reserve {
            return Err(ReplaceError {
                error: std::io::Error::from_raw_os_error(err),
                touched: false,
            });
        }
        if err != 0 && !unsupported {
            // A reservation that failed partway may have grown the file: cut
            // it back. The contents are as they were, but the attempt can
            // still have moved the file's timestamp (ext4 marks it modified
            // before checking the size), which is then croft's own doing.
            let after = file.metadata().ok();
            if after.as_ref().is_some_and(|m| m.len() != old_len) {
                let _ = file.set_len(old_len);
            }
            let stamp = |m: &std::fs::Metadata| (m.modified().ok(), m.len());
            let touched = before.as_ref().map(stamp) != file.metadata().ok().as_ref().map(stamp);
            return Err(ReplaceError {
                error: std::io::Error::from_raw_os_error(err),
                touched,
            });
        }
    }
    file.seek(std::io::SeekFrom::Start(0))
        .and_then(|_| file.write_all(bytes))
        .and_then(|()| file.set_len(new_len))
        .and_then(|()| file.flush())
        .map_err(|error| ReplaceError {
            error,
            touched: true,
        })
}

/// Outcome of [`restore_file_if_matches`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GuardedRestore {
    /// The file still matched the expected contents and was restored in place.
    Restored,
    /// The file changed, moved, or was replaced by another writer; left untouched.
    Changed,
    /// Another writer currently holds a lock on the file; left untouched so the
    /// UI thread never blocks waiting for it.
    Busy,
}

/// Restore `bytes` into `path` only if `path` still refers to the same regular
/// file whose inode (when `expected_inode` is provided on Unix) and contents
/// satisfy `matches_expected` (#983).
///
/// Opens `path` without following symlinks (`O_NOFOLLOW` on Unix), acquires a
/// nonblocking exclusive advisory lock on the open file descriptor (returning
/// [`GuardedRestore::Busy`] if another writer holds it), verifies inode
/// identity (`lstat` vs `fstat` and `expected_inode`) and full bytes directly
/// from that descriptor, re-verifies the descriptor after validation so an
/// unlocked in-place write during validation is preserved, reserves extra space
/// up front on Linux, writes in place with best-effort rollback to the verified
/// bytes on I/O error, and re-verifies `lstat` afterward. If another process
/// replaces `path` via atomic rename concurrently, our fd writes only to the
/// unlinked old inode, leaving the newer save untouched and reporting
/// [`GuardedRestore::Changed`].
pub(crate) fn restore_file_if_matches(
    path: &Path,
    expected_len: u64,
    expected_inode: Option<(u64, u64)>,
    matches_expected: impl FnOnce(&[u8]) -> bool,
    bytes: &[u8],
) -> Result<GuardedRestore, std::io::Error> {
    use std::io::{Read as _, Seek as _, Write as _};
    if !path.canonicalize().is_ok_and(|p| p == path) {
        return Ok(GuardedRestore::Changed);
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = match opts.open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(GuardedRestore::Changed),
        #[cfg(unix)]
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => return Ok(GuardedRestore::Changed),
        Err(e) => return Err(e),
    };
    match file.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Ok(GuardedRestore::Busy),
        Err(std::fs::TryLockError::Error(e)) => return Err(e),
    }
    let fmeta = file.metadata()?;
    let Ok(lmeta) = std::fs::symlink_metadata(path) else {
        return Ok(GuardedRestore::Changed);
    };
    if !fmeta.is_file() || !lmeta.is_file() || fmeta.len() != expected_len {
        return Ok(GuardedRestore::Changed);
    }
    #[cfg(unix)]
    let inode_id = {
        use std::os::unix::fs::MetadataExt as _;
        let fid = (fmeta.dev(), fmeta.ino());
        if fid != (lmeta.dev(), lmeta.ino()) || expected_inode.is_some_and(|want| want != fid) {
            return Ok(GuardedRestore::Changed);
        }
        fid
    };
    #[cfg(not(unix))]
    let _ = expected_inode;
    let mut current = Vec::with_capacity(expected_len as usize);
    file.seek(std::io::SeekFrom::Start(0))?;
    file.read_to_end(&mut current)?;
    if current.len() as u64 != expected_len || !matches_expected(&current) {
        return Ok(GuardedRestore::Changed);
    }
    // Re-check path identity and bytes directly from our locked descriptor
    // after validation finishes so an atomic rename or an unlocked in-place
    // write that landed during validation is preserved untouched.
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let same_path = std::fs::symlink_metadata(path)
            .ok()
            .filter(|m| m.is_file())
            .is_some_and(|m| (m.dev(), m.ino()) == inode_id);
        if !same_path {
            return Ok(GuardedRestore::Changed);
        }
    }
    let mut verify = Vec::with_capacity(current.len());
    file.seek(std::io::SeekFrom::Start(0))?;
    file.read_to_end(&mut verify)?;
    if verify != current {
        return Ok(GuardedRestore::Changed);
    }
    let new_len = bytes.len() as u64;
    #[cfg(target_os = "linux")]
    if new_len > fmeta.len() {
        use std::os::unix::io::AsRawFd as _;
        let err = unsafe { libc::posix_fallocate(file.as_raw_fd(), 0, new_len as libc::off_t) };
        let unsupported = err == libc::EOPNOTSUPP || err == libc::EINVAL;
        if err != 0 && !unsupported {
            let _ = file.set_len(fmeta.len());
            return Err(std::io::Error::from_raw_os_error(err));
        }
    }
    let write_res = file
        .seek(std::io::SeekFrom::Start(0))
        .and_then(|_| file.write_all(bytes))
        .and_then(|()| file.set_len(new_len))
        .and_then(|()| file.flush());
    if let Err(err) = write_res {
        let _ = file
            .seek(std::io::SeekFrom::Start(0))
            .and_then(|_| file.write_all(&current))
            .and_then(|()| file.set_len(current.len() as u64))
            .and_then(|()| file.flush());
        return Err(err);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let same_path = std::fs::symlink_metadata(path)
            .ok()
            .filter(|m| m.is_file())
            .is_some_and(|m| (m.dev(), m.ino()) == inode_id);
        if !same_path {
            return Ok(GuardedRestore::Changed);
        }
    }
    Ok(GuardedRestore::Restored)
}

/// Faults a test can inject into the save path.
#[cfg(test)]
pub(crate) mod test_hooks {
    thread_local! {
        /// Fail the copy aside the way a full disk does (#1614).
        pub(crate) static ASIDE_OUT_OF_SPACE: std::cell::Cell<bool> =
            const { std::cell::Cell::new(false) };
    }
}

/// The settings file under `config_dir`. The real config dir means the
/// active profile's file (#618), which is what startup reads; saving
/// consent or disabled extensions to the base file instead let a revoked
/// consent survive a restart under a profile.
fn prefs_file_in(config_dir: &Path) -> PathBuf {
    if config_dir == crate::paths::config_dir() {
        config_path()
    } else {
        config_dir.join("config.json")
    }
}

/// Persist the set of disabled extension ids, preserving other settings.
/// The caller says on the status line when it fails.
pub fn save_disabled_extensions_in(config_dir: &Path, disabled: &BTreeSet<String>) -> Result<()> {
    let path = prefs_file_in(config_dir);
    let mut prefs = Prefs::load_for_update(&path)?;
    prefs.disabled_extensions = disabled.clone();
    prefs.save(&path)
}

/// Record that the tour was finished or skipped (#377), under an explicit
/// config dir so a test can point it at a scratch dir.
pub fn save_tour_done_in(config_dir: &Path) -> Result<()> {
    let path = config_dir.join("config.json");
    // A config.json croft cannot read is left alone, not replaced by
    // defaults with only this flag set.
    let mut prefs = Prefs::load_for_update(&path)?;
    prefs.tour_done = true;
    prefs.save(&path)
}

/// Record a first-run consent for `ext_id` under an explicit config dir: the app carries the
/// dir it was built with, so a test can point it at a scratch dir instead
/// of mutating the process-wide environment (which races sibling tests).
pub fn save_mcp_consent_in(config_dir: &Path, ext_id: &str) -> Result<()> {
    let path = prefs_file_in(config_dir);
    let mut prefs = Prefs::load_for_update(&path)?;
    prefs.mcp_consented.insert(ext_id.to_string());
    prefs.save(&path)
}

/// Forget a recorded first-run consent under an explicit config dir; see
/// [`save_mcp_consent_in`] for why the dir is a parameter. Every user
/// settings file that grants it forgets it (#2920 review): `config.json`,
/// where croft records consents, `config.local.json` beside it, whose list
/// adds to that one, any file either `extends`, and the platform blocks in
/// each, so an uninstalled extension asks again when it is added back.
/// Each file is edited in place, so its other keys and comments stay; the
/// first file that cannot be written is the error, after the rest are
/// done.
pub fn forget_mcp_consent_in(config_dir: &Path, ext_id: &str) -> Result<()> {
    let prefs_path = prefs_file_in(config_dir);
    let user_dir = prefs_path.parent().unwrap_or(config_dir);
    let merged = crate::config_layers::load_merged_with(
        user_dir,
        config_dir,
        None,
        crate::config_layers::current_platform(),
    );
    let mut files: Vec<&PathBuf> = Vec::new();
    for path in &merged.chain {
        if !files.contains(&path) {
            files.push(path);
        }
    }
    let mut first_error = None;
    for path in files {
        if let Err(e) = forget_mcp_consent_at(path, ext_id) {
            first_error.get_or_insert(e);
        }
    }
    first_error.map_or(Ok(()), Err)
}

/// Take `ext_id` out of the `mcp_consented` lists of the settings file at
/// `path` (the top level and each platform block), editing the file in
/// place; nothing is written when it does not list it or does not exist.
///
/// Read as the settings loader reads a layer: a file it refused (a named
/// pipe or a device such as `/dev/zero` named by an `extends`, or one past
/// its size limit) gave no consent to forget, and reading it here would hang
/// or never end (#2920 review).
fn forget_mcp_consent_at(path: &Path, ext_id: &str) -> Result<()> {
    let Some(text) = crate::config_layers::read_layer_file(path, &mut Vec::new()) else {
        return Ok(());
    };
    let Some(edited) = crate::settings_editor::remove_from_list(&text, "mcp_consented", ext_id)
        .map_err(anyhow::Error::msg)
        .with_context(|| format!("editing {}", path.display()))?
    else {
        return Ok(());
    };
    let tmp = path.with_extension(format!(
        "json.{}.{:?}.tmp",
        std::process::id(),
        std::thread::current().id()
    ));
    write_keeping_mode(&tmp, path, edited.as_bytes())
        .with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| {
        let _ = std::fs::remove_file(&tmp);
        format!("replacing {}", path.display())
    })
}

/// Trust-on-first-use check of the tool a command calls, under an explicit
/// config dir (see [`save_mcp_consent_in`] for why the dir is a parameter).
/// The first fingerprint seen for `command_id` is recorded, preserving other
/// settings (best-effort: a write failure is swallowed); false when a
/// different one was recorded before, meaning the tool definition changed.
pub fn trust_mcp_tool_in(config_dir: &Path, command_id: &str, fingerprint: &str) -> bool {
    let path = prefs_file_in(config_dir);
    // An unreadable config can't vouch for a fingerprint, and saving over
    // it would lose every other setting: refuse the call instead.
    let Ok(mut prefs) = Prefs::load_for_update(&path) else {
        return false;
    };
    match prefs.mcp_tool_fingerprints.get(command_id) {
        Some(prev) => prev == fingerprint,
        None => {
            prefs
                .mcp_tool_fingerprints
                .insert(command_id.to_string(), fingerprint.to_string());
            let _ = prefs.save(&path);
            true
        }
    }
}

/// Forget the recorded tool fingerprints of `command_ids`, so each tool is
/// trusted afresh on its next run; see [`trust_mcp_tool_in`].
pub fn forget_mcp_tool_fingerprints_in(config_dir: &Path, command_ids: &[String]) -> Result<()> {
    let path = prefs_file_in(config_dir);
    let mut prefs = Prefs::load_for_update(&path)?;
    let before = prefs.mcp_tool_fingerprints.len();
    prefs
        .mcp_tool_fingerprints
        .retain(|id, _| !command_ids.contains(id));
    if prefs.mcp_tool_fingerprints.len() == before {
        return Ok(());
    }
    prefs.save(&path)
}

/// Persist the Customize Layout chrome choices, preserving other settings.
/// The caller says on the status line when it fails.
pub fn save_layout(layout: LayoutPrefs) -> Result<()> {
    let path = config_path();
    let mut prefs = Prefs::load_for_update(&path)?;
    prefs.layout = layout;
    prefs.save(&path)
}

/// Persist the auto-close-pairs choice, preserving other settings. Stored
/// negated (`disable_auto_close_pairs`) so an absent key means enabled.
/// The caller says on the status line when it fails.
pub fn save_auto_close_pairs(enabled: bool) -> Result<()> {
    let path = config_path();
    let mut prefs = Prefs::load_for_update(&path)?;
    prefs.disable_auto_close_pairs = !enabled;
    prefs.save(&path)
}

/// Persist the screen reader choice, preserving other settings.
pub fn save_screen_reader(enabled: bool) -> Result<()> {
    let path = config_path();
    let mut prefs = Prefs::load_for_update(&path)?;
    prefs.screen_reader = enabled;
    prefs.save(&path)
}

/// Persist the format-on-type choice, preserving other settings.
/// The caller says on the status line when it fails.
pub fn save_format_on_type(enabled: bool) -> Result<()> {
    let path = config_path();
    let mut prefs = Prefs::load_for_update(&path)?;
    prefs.format_on_type = enabled;
    prefs.save(&path)
}

/// Persist the format-on-save choice, preserving other settings. The caller
/// says on the status line when it fails.
pub fn save_format_on_save(enabled: bool) -> Result<()> {
    let path = config_path();
    let mut prefs = Prefs::load_for_update(&path)?;
    prefs.format_on_save = enabled;
    prefs.save(&path)
}

/// Persist the secret-redaction toggle (#360), preserving other settings.
pub fn save_disable_secret_redaction(disabled: bool) -> Result<()> {
    set_disable_secret_redaction(&config_path(), disabled)
}

/// [`save_disable_secret_redaction`] against an explicit path. Goes through
/// [`prefs_for_update`] so a malformed config is refused, not replaced.
fn set_disable_secret_redaction(path: &Path, disabled: bool) -> Result<()> {
    let mut prefs = prefs_for_update(path)?;
    prefs.disable_secret_redaction = disabled;
    prefs.save(path)
}

/// Persist the log-highlight toggle (#466) as its disable flag. Goes through
/// [`prefs_for_update`] so a malformed config is refused, not replaced.
pub fn save_disable_log_highlight(disabled: bool) -> Result<()> {
    let path = config_path();
    let mut prefs = prefs_for_update(&path)?;
    prefs.disable_log_highlight = disabled;
    prefs.save(&path)
}

pub fn save_copy_on_select(enabled: bool) -> Result<()> {
    let path = config_path();
    let mut prefs = Prefs::load_for_update(&path)?;
    prefs.copy_on_select = enabled;
    prefs.save(&path)
}

/// The scrollback size terminal panes spawn with: the user's
/// `terminal_scrollback` when set, clamped to a sane range, else the
/// built-in default.
pub fn terminal_scrollback_lines(configured: usize, default: usize) -> usize {
    if configured == 0 {
        default
    } else {
        configured.clamp(100, 200_000)
    }
}

/// Persist the auto-save choice, preserving other settings. The caller
/// says on the status line when it fails.
pub fn save_auto_save(enabled: bool) -> Result<()> {
    let path = config_path();
    let mut prefs = Prefs::load_for_update(&path)?;
    prefs.auto_save = enabled;
    prefs.save(&path)
}

/// Persist the on-focus-change auto-save choice, preserving other
/// settings. Best-effort, like [`save_auto_save`].
pub fn save_auto_save_on_focus_change(enabled: bool) -> Result<()> {
    let path = config_path();
    let mut prefs = Prefs::load_for_update(&path)?;
    prefs.auto_save_on_focus_change = enabled;
    prefs.save(&path)
}

/// Persist the auto-hide side bar choice (#260), preserving other settings.
/// Best-effort, like [`save_auto_save`].
pub fn save_sidebar_auto_hide(enabled: bool) -> Result<()> {
    let path = config_path();
    let mut prefs = prefs_for_update(&path)?;
    prefs.sidebar_auto_hide = enabled;
    prefs.save(&path)
}

/// The prefs to mutate in a `save_*` helper: the file's contents, or defaults
/// only when the file is genuinely ABSENT.
///
/// `Prefs::load` cannot tell "no config yet" from "config is malformed" —
/// both are `Err` — so `unwrap_or_default()` on a corrupt file would write
/// defaults over it and erase every unrelated setting the user had. A first
/// run must still work, so absence maps to defaults; anything else refuses,
/// leaving the file for the user to fix.
fn prefs_for_update(path: &Path) -> Result<Prefs> {
    match Prefs::load(path) {
        Ok(p) => Ok(p),
        // Branch on the error itself rather than a follow-up `path.exists()`:
        // a dangling symlink at the config path reports "does not exist" while
        // the open failed for a different reason, and defaults written through
        // it would clobber whatever it points at. `load` wraps the io error in
        // context, so the cause is in the chain rather than the top error.
        Err(e) => {
            let missing = e
                .chain()
                .filter_map(|c| c.downcast_ref::<std::io::Error>())
                .any(|io| io.kind() == std::io::ErrorKind::NotFound);
            if missing {
                return Ok(Prefs::default());
            }
            Err(e)
        }
    }
}

/// Persist whether the whole-project check may auto-run (#256).
/// Best-effort, like [`save_problems_scope`].
pub fn save_problems_project_scope(mode: &str) -> Result<()> {
    let path = config_path();
    let mut prefs = prefs_for_update(&path)?;
    prefs.problems_project_scope = mode.to_string();
    prefs.save(&path)
}

/// Persist the PROBLEMS scope (#256), preserving other settings.
/// Best-effort, like [`save_auto_save`].
pub fn save_problems_scope(mode: &str) -> Result<()> {
    let path = config_path();
    let mut prefs = prefs_for_update(&path)?;
    prefs.problems_scope = mode.to_string();
    prefs.save(&path)
}

pub fn save_inline_blame(enabled: bool) -> Result<()> {
    let path = config_path();
    let mut prefs = Prefs::load_for_update(&path)?;
    prefs.disable_inline_blame = !enabled;
    prefs.save(&path)
}

/// Persist the debugger inline-values toggle (stored as its disable flag).
pub fn save_inline_values(enabled: bool) -> Result<()> {
    let path = config_path();
    let mut prefs = Prefs::load_for_update(&path)?;
    prefs.disable_inline_values = !enabled;
    prefs.save(&path)
}

/// Persist Vim mode as the mode croft starts in (#1286), under an explicit
/// config dir so a test can point it at a scratch dir.
pub fn save_vim_mode_in(config_dir: &Path, enabled: bool) -> Result<()> {
    let path = prefs_file_in(config_dir);
    let mut prefs = Prefs::load_for_update(&path)?;
    prefs.vim_mode = enabled;
    prefs.save(&path)
}

/// Persist the multi-cursor persistence toggle, under an explicit config dir
/// so a test can point it at a scratch dir.
pub fn save_multi_cursor_persist_in(config_dir: &Path, enabled: bool) -> Result<()> {
    let path = prefs_file_in(config_dir);
    let mut prefs = Prefs::load_for_update(&path)?;
    prefs.multi_cursor_persist = DefaultOn(enabled);
    prefs.save(&path)
}

/// Persist the default in the active profile. Alt+Z is local to a tab.
pub fn save_word_wrap_in(config_dir: &Path, mode: WordWrap) -> Result<()> {
    let path = prefs_file_in(config_dir);
    let mut prefs = Prefs::load_for_update(&path)?;
    prefs.word_wrap = mode;
    prefs.save(&path)
}

/// Persist the whitespace rendering mode ("selection" / "all" / "none").
pub fn save_render_whitespace(mode: &str) -> Result<()> {
    let path = config_path();
    let mut prefs = Prefs::load_for_update(&path)?;
    prefs.render_whitespace = mode.to_string();
    prefs.save(&path)
}

/// Persist the gutter's line number mode (#1576).
pub fn save_line_numbers(mode: &str) -> Result<()> {
    let path = config_path();
    let mut prefs = Prefs::load_for_update(&path)?;
    prefs.line_numbers = mode.to_string();
    prefs.save(&path)
}

/// Persist the bracket-pair colorization toggle (stored as its disable flag).
pub fn save_bracket_colors(enabled: bool) -> Result<()> {
    let path = config_path();
    let mut prefs = Prefs::load_for_update(&path)?;
    prefs.disable_bracket_colors = !enabled;
    prefs.save(&path)
}

/// Persist the indentation-guides toggle (stored as its disable flag).
pub fn save_indent_guides(enabled: bool) -> Result<()> {
    let path = config_path();
    let mut prefs = Prefs::load_for_update(&path)?;
    prefs.disable_indent_guides = !enabled;
    prefs.save(&path)
}

pub fn save_inlay_hints(enabled: bool) -> Result<()> {
    let path = config_path();
    let mut prefs = Prefs::load_for_update(&path)?;
    prefs.disable_inlay_hints = !enabled;
    prefs.save(&path)
}

pub fn save_proactive_navigator(enabled: bool) -> Result<()> {
    let path = config_path();
    let mut prefs = Prefs::load_for_update(&path)?;
    prefs.disable_proactive_navigator = !enabled;
    prefs.save(&path)
}

pub fn config_path() -> PathBuf {
    // Through the active profile (#618); the config dir when there is none.
    crate::profiles::file("config.json")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The keys of the `config.json` in `dir`.
    fn saved_keys(dir: &Path) -> Vec<String> {
        let doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("config.json")).unwrap())
                .unwrap();
        let mut keys: Vec<String> = doc.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        keys
    }

    /// #1617: the first save writes only changed top-level or nested fields so
    /// defaults are never pinned over an `extends` base, while an existing file
    /// keeps keys the user explicitly wrote even when they hold default values.
    #[test]
    fn first_save_writes_only_changed_fields_and_preserves_extends_and_existing_keys() {
        let dir = tempfile::tempdir().unwrap();
        save_tour_done_in(dir.path()).unwrap();
        assert_eq!(saved_keys(dir.path()), ["tour_done"]);

        // An `extends` base added after the first save still applies and
        // untouched settings retain Default provenance.
        let base = dir.path().join("base.json");
        std::fs::write(&base, r#"{ "vim_mode": true }"#).unwrap();
        let path = dir.path().join("config.json");
        let mut doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        doc["extends"] = serde_json::Value::String(base.display().to_string());
        std::fs::write(&path, doc.to_string()).unwrap();
        let merged = crate::config_layers::load_merged_from(dir.path(), None, "linux");
        assert!(merged.prefs.vim_mode, "{:?}", merged.warnings);
        assert!(merged.prefs.tour_done);
        assert_eq!(
            crate::config_layers::layer_of(&merged.provenance, "format_on_save"),
            crate::config_layers::LayerKind::Default,
            "a setting nobody set is not a user setting"
        );

        // Multi-field first save writes only the changed keys.
        let multi = tempfile::tempdir().unwrap();
        let multi_path = multi.path().join("config.json");
        let mut prefs = Prefs::load_for_update(&multi_path).unwrap();
        prefs.vim_mode = true;
        prefs.suppress_terminal_warning = true;
        prefs.save(&multi_path).unwrap();
        assert_eq!(
            saved_keys(multi.path()),
            ["suppress_terminal_warning", "vim_mode"]
        );
        assert_eq!(
            Prefs::load(&multi_path).unwrap(),
            Prefs {
                vim_mode: true,
                suppress_terminal_warning: true,
                ..Prefs::default()
            }
        );

        // Nested first save writes only the changed field inside `layout`.
        let nested = tempfile::tempdir().unwrap();
        let nested_path = nested.path().join("config.json");
        let mut prefs = Prefs::load_for_update(&nested_path).unwrap();
        prefs.layout.status_bar = !prefs.layout.status_bar;
        prefs.save(&nested_path).unwrap();
        let doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&nested_path).unwrap()).unwrap();
        let layout: Vec<&str> = doc["layout"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(layout, ["status_bar"], "{doc}");
        assert_eq!(Prefs::load(&nested_path).unwrap(), prefs);

        // Existing file keeps user-written default keys when another setting saves.
        let existing = tempfile::tempdir().unwrap();
        let existing_path = existing.path().join("config.json");
        std::fs::write(&existing_path, r#"{"vim_mode": false, "theme": "dark"}"#).unwrap();
        save_tour_done_in(existing.path()).unwrap();
        assert_eq!(
            saved_keys(existing.path()),
            ["theme", "tour_done", "vim_mode"]
        );
        let doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&existing_path).unwrap()).unwrap();
        assert_eq!(doc["vim_mode"], false);
        assert_eq!(doc["theme"], "dark");
    }

    /// #1129: saving edits JSONC in place so comments, key order, trailing
    /// commas, and unknown top-level or nested keys survive while removed map
    /// entries are dropped; missing or non-object files fall back to plain JSON.
    #[test]
    fn saving_preserves_comments_unknown_keys_and_falls_back_to_plain_json() {
        // Unknown nested keys survive while removed map entries are dropped.
        let nested_dir = tempfile::tempdir().unwrap();
        let nested_path = nested_dir.path().join("config.json");
        std::fs::write(
            &nested_path,
            r#"{"explorer_views": {"open_editors": false, "future_view": true},
                "mcp_tool_fingerprints": {"a": "1", "b": "2"}}"#,
        )
        .unwrap();
        let mut prefs = Prefs::load(&nested_path).unwrap();
        prefs.explorer_views.open_editors = true;
        prefs.mcp_tool_fingerprints.remove("a");
        prefs.save(&nested_path).unwrap();
        let doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&nested_path).unwrap()).unwrap();
        assert_eq!(doc["explorer_views"]["open_editors"], true);
        assert_eq!(doc["explorer_views"]["future_view"], true);
        assert!(doc["mcp_tool_fingerprints"].get("a").is_none(), "{doc}");
        assert_eq!(doc["mcp_tool_fingerprints"]["b"], "2");

        // Unmodeled top-level keys (`extends`, platform blocks, future keys)
        // and comments survive incremental saves.
        let jsonc_dir = tempfile::tempdir().unwrap();
        let jsonc_path = jsonc_dir.path().join("config.json");
        std::fs::write(
            &jsonc_path,
            r#"{
  // shared base
  "extends": "base.json",
  "macos": {"theme": "light"},
  "future_setting": 7,
  "theme": "dark",
  "osk_split": true,
}"#,
        )
        .unwrap();
        assert!(Prefs::load(&jsonc_path).unwrap().osk_split);
        save_mcp_consent_in(jsonc_dir.path(), "ext").unwrap();
        set_disable_secret_redaction(&jsonc_path, true).unwrap();
        let text = std::fs::read_to_string(&jsonc_path).unwrap();
        assert!(text.contains("// shared base"), "{text}");
        let doc: serde_json::Value =
            serde_json::from_str(&crate::jsonc::strip_jsonc(&text)).unwrap();
        assert_eq!(doc["extends"], "base.json");
        assert_eq!(doc["macos"]["theme"], "light");
        assert_eq!(doc["future_setting"], 7);
        assert_eq!(doc["theme"], "dark");
        assert_eq!(doc["osk_split"], true);
        assert_eq!(doc["disable_secret_redaction"], true);
        let reloaded = Prefs::load(&jsonc_path).unwrap();
        assert!(reloaded.mcp_consented.contains("ext") && reloaded.disable_secret_redaction);

        // Exact byte-for-byte preservation of block/line comments and ordering.
        let comments_dir = tempfile::tempdir().unwrap();
        let comments_path = comments_dir.path().join("config.json");
        let original = r#"{
  // Team defaults live in dotfiles; keep this file small.
  "theme": "dark",
  /* Format on save is OFF on purpose: prettier fights ruff here.
     See INFRA-2231 before turning it back on. */
  "format_on_save": false,
  "linux": {
    "theme": "nord", // matches the tmux theme on the build boxes
  },
}
"#;
        std::fs::write(&comments_path, original).unwrap();
        let mut prefs = Prefs::load_for_update(&comments_path).unwrap();
        prefs.auto_save = true;
        prefs.save(&comments_path).unwrap();
        let saved = std::fs::read_to_string(&comments_path).unwrap();
        assert_eq!(
            saved,
            original.replace("  },\n}", "  },\n  \"auto_save\": true,\n}"),
            "{saved}"
        );
        assert!(Prefs::load(&comments_path).unwrap().auto_save);

        // Missing file writes plain JSON, and non-object JSONC rejects in-place edit.
        let fresh_dir = tempfile::tempdir().unwrap();
        let fresh_path = fresh_dir.path().join("config.json");
        let mut prefs = Prefs::load_for_update(&fresh_path).unwrap();
        prefs.auto_save = true;
        prefs.save(&fresh_path).unwrap();
        let doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&fresh_path).unwrap()).unwrap();
        assert_eq!(doc["auto_save"], true);
        assert!(crate::jsonc_edit::update("[]", &doc).is_none());
    }

    /// Saving atomically replaces `config.json`, leaves no temp file behind,
    /// and preserves restrictive file permissions (`0o600`) on Unix.
    #[test]
    fn saving_replaces_atomically_without_temp_files_and_keeps_mode() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, "{}").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        save_mcp_consent_in(dir.path(), "ext").unwrap();
        assert!(
            Prefs::load_for_update(&path)
                .unwrap()
                .mcp_consented
                .contains("ext")
        );
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(names, [std::ffi::OsString::from("config.json")]);
        assert_eq!(prefs_file_in(dir.path()), path);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    /// #294, #360, #377: read-modify-write helpers (`load_for_update`,
    /// `prefs_for_update`, `save_tour_done_in`, `set_disable_secret_redaction`)
    /// start from defaults when absent, refuse corrupt configs without altering
    /// them on disk, and preserve unrelated settings on valid/JSONC configs.
    #[test]
    fn updates_refuse_corrupt_configs_and_default_when_absent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");

        assert!(Prefs::load_for_update(&path).is_ok(), "absent -> defaults");
        assert!(prefs_for_update(&path).is_ok(), "absent -> defaults");

        let broken = "{ \"theme\": \"dark\", oops }";
        std::fs::write(&path, broken).unwrap();
        assert!(Prefs::load_for_update(&path).is_err());
        assert!(prefs_for_update(&path).is_err());
        assert!(save_tour_done_in(dir.path()).is_err());
        assert!(set_disable_secret_redaction(&path, true).is_err());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            broken,
            "corrupt config must stay untouched on disk"
        );

        // Fresh directory: `save_tour_done_in` creates `config.json`.
        let fresh = tempfile::tempdir().unwrap();
        save_tour_done_in(fresh.path()).unwrap();
        assert!(
            Prefs::load(&fresh.path().join("config.json"))
                .unwrap()
                .tour_done
        );

        // Valid JSONC reads through `load_for_update`.
        std::fs::write(&path, "{\n  // comment\n  \"format_on_save\": true,\n}").unwrap();
        assert!(Prefs::load_for_update(&path).unwrap().format_on_save);

        // Valid config preserves unrelated settings across updates.
        let p = Prefs {
            theme: String::from("some-theme"),
            ..Default::default()
        };
        p.save(&path).unwrap();
        assert_eq!(prefs_for_update(&path).unwrap().theme, "some-theme");
        set_disable_secret_redaction(&path, true).unwrap();
        let back = Prefs::load(&path).unwrap();
        assert!(back.disable_secret_redaction);
        assert_eq!(back.theme, "some-theme");
    }

    /// MCP tools are trusted on first use, refused once their fingerprint
    /// changes, preserve unrelated prefs, and can be forgotten individually.
    #[test]
    fn mcp_tool_trust_on_first_use_and_forgetting_fingerprints() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        save_mcp_consent_in(dir, "ext").unwrap();
        assert!(trust_mcp_tool_in(dir, "ext.cmd", "fp1"));
        assert!(trust_mcp_tool_in(dir, "ext.cmd", "fp1"));
        assert!(!trust_mcp_tool_in(dir, "ext.cmd", "fp2"));
        assert!(trust_mcp_tool_in(dir, "other.cmd", "o1"));

        let saved = Prefs::load(&dir.join("config.json")).unwrap();
        assert_eq!(
            saved
                .mcp_tool_fingerprints
                .get("ext.cmd")
                .map(String::as_str),
            Some("fp1")
        );
        assert!(
            saved.mcp_consented.contains("ext"),
            "other settings survive"
        );

        forget_mcp_tool_fingerprints_in(dir, &[String::from("ext.cmd")]).unwrap();
        assert!(trust_mcp_tool_in(dir, "ext.cmd", "fp2"));
        assert!(!trust_mcp_tool_in(dir, "other.cmd", "o2"));
    }

    /// Full `Prefs` round-trip through disk, backwards-compatible defaults for
    /// older configs (#1585), per-language override filtering (#1440), and
    /// `ColumnSelectMode` spelling parsing (#1560).
    #[test]
    fn round_trips_prefs_fields_and_preserves_legacy_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");

        let mut prefs = Prefs {
            osk_split: true,
            suppress_terminal_warning: true,
            format_on_save: true,
            format_on_type: true,
            disable_inlay_hints: true,
            auto_save: true,
            copy_on_select: true,
            terminal_scrollback: 20_000,
            multi_cursor_persist: DefaultOn(false),
            column_select_mode: ColumnSelectMode::ShiftAlt,
            explorer_views: ExplorerViewsPrefs {
                open_editors: true,
                timeline: false,
                ..ExplorerViewsPrefs::default()
            },
            layout: LayoutPrefs {
                activity_bar: false,
                status_bar: false,
                minimap: false,
                side_bar_position: SideBarPosition::Right,
                secondary_side_bar: true,
                panel_alignment: PanelAlignment::Justify,
                quick_input_position: QuickInputPosition::Center,
                centered_layout: true,
                zen_center_layout: false,
                centered_layout_width: 100,
                hide_terminal_on_start: true,
            },
            ..Prefs::default()
        };
        prefs.set_theme(Theme::BLACK);
        prefs.save(&path).expect("save");
        let loaded = Prefs::load(&path).expect("load");
        assert_eq!(loaded, prefs);
        assert_eq!(loaded.theme(), Theme::BLACK);

        // Older minimal config parses into every expected default.
        std::fs::write(&path, r#"{"theme":"dark"}"#).expect("write old config");
        let old = Prefs::load(&path).expect("load old");
        assert!(!old.osk_split);
        assert!(!old.suppress_terminal_warning);
        assert!(!old.format_on_save);
        assert!(!old.format_on_type);
        assert!(!old.disable_inlay_hints);
        assert!(!old.auto_save);
        assert!(!old.copy_on_select);
        assert_eq!(old.terminal_scrollback, 0);
        assert!(old.multi_cursor_persist.0);
        assert!(Prefs::default().multi_cursor_persist.0);
        assert_eq!(old.column_select_mode, ColumnSelectMode::VsCode);

        assert_eq!(old.explorer_views, ExplorerViewsPrefs::default());
        assert!(!old.explorer_views.open_editors);
        assert!(
            old.explorer_views.folders
                && old.explorer_views.outline
                && old.explorer_views.timeline
                && old.explorer_views.dependencies
        );

        assert_eq!(old.layout, LayoutPrefs::default());
        assert!(old.layout.activity_bar && old.layout.status_bar && old.layout.minimap);
        assert_eq!(old.layout.side_bar_position, SideBarPosition::Left);
        assert!(!old.layout.secondary_side_bar);
        assert_eq!(old.layout.panel_alignment, PanelAlignment::Center);
        assert_eq!(old.layout.quick_input_position, QuickInputPosition::Top);
        assert!(!old.layout.centered_layout && old.layout.zen_center_layout);
        assert!(!old.layout.hide_terminal_on_start);
        assert_eq!(old.layout.centered_layout_width, 120);

        // `ColumnSelectMode` spellings (#1560).
        for (json, expected) in [
            ("{}", ColumnSelectMode::VsCode),
            (
                r#"{"column_select_mode":"vscode"}"#,
                ColumnSelectMode::VsCode,
            ),
            (
                r#"{"column_select_mode":"shift_alt"}"#,
                ColumnSelectMode::ShiftAlt,
            ),
        ] {
            let parsed: Prefs = serde_json::from_str(json).unwrap();
            assert_eq!(parsed.column_select_mode, expected, "{json}");
        }

        // Per-language override blocks ignore unknown keys and omit empty map (#1440).
        let lang_prefs: Prefs = serde_json::from_str(
            r#"{"languages":{"c":{"format_on_save":true,"theme":"light","font_size":3}}}"#,
        )
        .unwrap();
        assert_eq!(
            lang_prefs.languages.get("c"),
            Some(&LanguagePrefs {
                format_on_save: Some(true),
                ..LanguagePrefs::default()
            })
        );
        let default_json = serde_json::to_string(&Prefs::default()).unwrap();
        assert!(!default_json.contains("languages"), "{default_json}");
    }

    /// Legacy `rust_dependencies` aliases into `explorer_views.dependencies`,
    /// and saving a change drops the old key so both never coexist as a
    /// duplicate field on reload.
    #[test]
    fn explorer_views_migrates_legacy_rust_dependencies_alias() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, r#"{"explorer_views":{"rust_dependencies":false}}"#).unwrap();
        let mut prefs = Prefs::load(&path).expect("load legacy");
        assert!(!prefs.explorer_views.dependencies);
        prefs.explorer_views.dependencies = true;
        prefs.explorer_views.timeline = false;
        prefs.save(&path).expect("save over legacy");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("rust_dependencies"), "{text}");
        let reloaded = Prefs::load(&path).expect("reload").explorer_views;
        assert!(reloaded.dependencies && !reloaded.timeline, "{text}");
    }

    /// #624: a test build reads no saved `config.json`, `config_path()` lives
    /// under croft's config dir, and an absent file falls back to `Theme::default`.
    #[test]
    fn a_test_build_reads_no_saved_prefs() {
        assert_eq!(saved_prefs_path(), None);
        assert_eq!(Prefs::load_or_default(), Prefs::default());

        let p = config_path();
        assert!(p.to_string_lossy().contains("croft"));
        assert_eq!(p.file_name().unwrap(), "config.json");

        let dir = tempfile::tempdir().unwrap();
        let absent = dir.path().join("missing/config.json");
        assert_eq!(
            Prefs::load(&absent).unwrap_or_default().theme(),
            Theme::default()
        );
    }

    /// `terminal_scrollback_lines` maps `0` to the default and clamps non-zero
    /// values into `100..=200_000`.
    #[test]
    fn terminal_scrollback_lines_defaults_and_clamps() {
        assert_eq!(terminal_scrollback_lines(0, 5000), 5000, "0 = unset");
        assert_eq!(terminal_scrollback_lines(20_000, 5000), 20_000);
        assert_eq!(terminal_scrollback_lines(5, 5000), 100, "floor");
        assert_eq!(terminal_scrollback_lines(9_999_999, 5000), 200_000, "cap");
    }

    /// #983: `restore_file_if_matches` restores an unchanged target in place,
    /// preserves concurrent atomic-rename and unlocked in-place saves made
    /// during validation, refuses a different successor inode with identical
    /// bytes, and returns `Busy` without blocking when another handle holds an
    /// exclusive lock (matching `write_in_place`'s nonblocking lock).
    #[cfg(unix)]
    #[test]
    fn restore_file_if_matches_guards_races_locks_and_successor_inodes() {
        use std::os::unix::fs::MetadataExt as _;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("target.txt");
        std::fs::write(&path, b"after").unwrap();
        let canonical = path.canonicalize().unwrap();
        let orig_inode = {
            let m = std::fs::symlink_metadata(&canonical).unwrap();
            (m.dev(), m.ino())
        };

        // 1. Concurrent atomic-rename save during validation stays intact.
        let raced = restore_file_if_matches(
            &canonical,
            5,
            Some(orig_inode),
            |now| {
                assert_eq!(now, b"after");
                let staged = dir.path().join(".staged");
                std::fs::write(&staged, b"newer external save").unwrap();
                std::fs::rename(&staged, &canonical).unwrap();
                true
            },
            b"before",
        )
        .unwrap();
        assert_eq!(raced, GuardedRestore::Changed);
        assert_eq!(std::fs::read(&canonical).unwrap(), b"newer external save");

        // 2. Successor file with identical bytes but a different inode is refused.
        let successor = restore_file_if_matches(
            &canonical,
            b"newer external save".len() as u64,
            Some(orig_inode),
            |now| now == b"newer external save",
            b"before",
        )
        .unwrap();
        assert_eq!(successor, GuardedRestore::Changed);
        assert_eq!(std::fs::read(&canonical).unwrap(), b"newer external save");

        // 3. Concurrent unlocked in-place write to the SAME inode during
        //    validation is preserved and reported as `Changed`.
        let cur_inode = {
            let m = std::fs::symlink_metadata(&canonical).unwrap();
            (m.dev(), m.ino())
        };
        let in_place_raced = restore_file_if_matches(
            &canonical,
            b"newer external save".len() as u64,
            Some(cur_inode),
            |now| {
                assert_eq!(now, b"newer external save");
                std::fs::write(&canonical, b"in-place same-len!!").unwrap();
                true
            },
            b"before",
        )
        .unwrap();
        assert_eq!(in_place_raced, GuardedRestore::Changed);
        assert_eq!(std::fs::read(&canonical).unwrap(), b"in-place same-len!!");

        // 4. External advisory lock returns `Busy` without blocking, and
        //    `write_in_place` also fails nonblockingly without touching bytes.
        let locker = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&canonical)
            .unwrap();
        locker.lock().unwrap();
        let busy = restore_file_if_matches(
            &canonical,
            b"in-place same-len!!".len() as u64,
            Some(cur_inode),
            |_| unreachable!("busy lock must return before reading"),
            b"before",
        )
        .unwrap();
        assert_eq!(busy, GuardedRestore::Busy);
        let write_busy = write_in_place(&canonical, b"clobber", false).unwrap_err();
        assert!(!write_busy.touched);
        assert_eq!(write_busy.error.kind(), std::io::ErrorKind::WouldBlock);
        drop(locker);

        // 5. Once unlocked and unchanged, restore succeeds cleanly.
        let restored = restore_file_if_matches(
            &canonical,
            b"in-place same-len!!".len() as u64,
            Some(cur_inode),
            |now| now == b"in-place same-len!!",
            b"before",
        )
        .unwrap();
        assert_eq!(restored, GuardedRestore::Restored);
        assert_eq!(std::fs::read(&canonical).unwrap(), b"before");
    }
}

use anyhow::{Context, Result};
use crossterm::{
    event::{
        self, DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
        EnableFocusChange, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
        KeyModifiers, KeyboardEnhancementFlags, MouseButton, MouseEvent, MouseEventKind,
        PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
    },
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};
use std::collections::BTreeSet;
use std::io::{Stdout, stdout};
use std::path::{Path, PathBuf};
use std::time::Duration;

mod agents_collab;
mod bottom_panel;
mod click;
mod code_scanning;
mod codeql;
mod commands;
mod completion;
mod cursor_blink;
mod debugger;
mod diff_edit;
mod diff_merge;
mod editor_input;
mod editor_layout;
mod editor_tabs;
mod explorer;
mod explorer_undo;
mod ext_tables;
mod frame;
mod fs_watch;
mod git_worker;
mod host_integration;
mod hover;
mod inline_images;
mod key_input;
mod language_servers;
mod memory_report;
mod menus;
mod message_card;
mod mouse_input;
mod nav;
mod overlay;
mod perf_hud;
mod popups;
mod project_check;
mod prompts;
mod remote_sessions;
mod review;
mod right_click;
mod runners;
mod save_restore;
mod saved_marks;
mod scm;
mod screencast;
mod search;
mod search_refresh;
mod settings;
mod shortcut_capture;
pub(crate) mod sidebar_dwell;
mod task_chains;
mod terminal_panes;
mod terminal_tools;
mod tick;
mod viewers;
mod vim_marks;
mod vim_ops;
mod vim_repeat;
mod wanted_viewers;
mod web_preview;
pub(crate) use web_preview::check::run as check_preview;
pub(crate) use web_preview::doctor::run as preview_doctor;
mod welcome;
mod welcome_screen;
mod workbench;
mod workspace_load;
use agents_collab::*;
use bottom_panel::*;
use click::{ClickTracker, ModifiedClickTracker};
use code_scanning::*;
use codeql::*;
#[cfg(test)]
use commands::*;
use completion::*;
use cursor_blink::CursorBlink;
use debugger::*;
use editor_input::*;
use editor_tabs::*;
use explorer::*;
use frame::*;
use fs_watch::FsWatch;
use git_worker::GitWorker;
pub(crate) use host_integration::reattach_reassert_seq;
pub(crate) use host_integration::takeover_mode_seq;
use host_integration::*;
use hover::{HOVER_DELAY, HoverDwell};
use inline_images::*;
use key_input::*;
use language_servers::*;
use menus::*;
use nav::{NavHistory, NavLoc};
use overlay::OverlayManager;
use perf_hud::PerfHud;
use project_check::*;
use prompts::*;
use remote_sessions::*;
use review::*;
use runners::*;
use save_restore::*;
use scm::*;
use screencast::Screencast;
use search::*;
use settings::*;
use sidebar_dwell::{AUTO_HIDE_DWELL, SidebarDwell};
use task_chains::{PendingChainLaunch, PendingTaskChain};
use terminal_panes::*;
#[cfg(test)]
use terminal_tools::*;
use tick::*;
use viewers::*;
use welcome::WelcomeState;
#[cfg(test)]
use welcome_screen::*;
pub(crate) use workbench::PanelAlignment;
pub(crate) use workbench::QuickInputPosition;
pub(crate) use workbench::SideBarPosition;
use workbench::*;

use crate::lsp::manager::CompletionTrigger;
use crate::lsp::manager::{diagnostics_by_source, diagnostics_source, diagnostics_store_key};
use crate::paths::croft_cache_dir;
use crate::proc::info::cwd_of_pid;
use crate::theme::BRAND_ORANGE;

use crate::dependencies::{Dependency, Ecosystem};
use crate::search::SearchRequest;
use crate::widgets::{
    dependencies::DependenciesPanel,
    editor::{Editor, EditorTabs},
    file_tree::FileTree,
    open_editors::{OpenEditorItem, OpenEditorsPanel},
    outline::OutlinePanel,
    remote::RemotePanel,
    run_debug::RunDebugPanel,
    search::{SearchPanel, SearchProgress},
    source_control::SourceControlPanel,
    terminal::{MouseAction, MouseButtonKind, MouseMods, PtyTerminal},
    timeline::TimelinePanel,
};

/// Which sidebar view is active in the left side panel.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SidebarView {
    Explorer,
    Search,
    SourceControl,
    Remote,
    RunDebug,
    Extensions,
    Testing,
    /// CodeQL (#578): databases, queries, query history, AST viewer.
    CodeQL,
}

/// Which Explorer sub-views are shown, toggled from the ⋯ menu. Wraps the
/// persisted [`crate::prefs::ExplorerViewsPrefs`] so the app can query/flip a
/// view by its [`ExplorerView`] without touching the serde struct's fields
/// directly.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct ExplorerViewVisibility {
    flags: crate::prefs::ExplorerViewsPrefs,
}

/// One in-flight `textDocument/selectionRange` request (#254): the
/// Expand Selection gesture waiting on its chains. `positions` snapshots
/// the exact cursors the request was fired for, so a reply (or a reuse
/// attempt) after ANY caret movement is recognised as stale even though
/// `edit_seq` did not move.
struct PendingSelectionRanges {
    id: u64,
    path: PathBuf,
    seq: u64,
    presses: usize,
    /// What was selected when asking.
    selections: Vec<crate::widgets::editor::EditorSelection>,
    /// Where the answer comes from when it is an extension's program that was
    /// asked (#3095) and not a language server.
    program: Option<crate::jobs::Job<Option<crate::ext_proto::Around>>>,
}

/// Where a row of Bookmarks: View Bookmarks points: the tab holding the
/// mark (its editor group by depth-first index, then its index in that
/// group), the file it shows and the 1-based line.
#[derive(Clone, Debug)]
struct BookmarkTarget {
    group: usize,
    tab: usize,
    path: PathBuf,
    line: usize,
}

/// Recording a new shortcut in the Keyboard Shortcuts editor (#612): one
/// value owns input until a shortcut is confirmed or cancelled.
#[derive(Clone, Debug)]
enum ShortcutCapture {
    /// The next keystroke is `cmd`'s new chord, if it comes within
    /// [`SHORTCUT_RECORD_WINDOW`] of `since`.
    Recording {
        cmd: crate::widgets::command_palette::Command,
        since: std::time::Instant,
    },
    /// The leader cannot be assigned by itself.
    Second {
        cmd: crate::widgets::command_palette::Command,
        leader: crate::keymap::Chord,
        since: std::time::Instant,
    },
    /// Confirm even a free shortcut before changing the file.
    Confirming {
        cmd: crate::widgets::command_palette::Command,
        chord: crate::keymap::Shortcut,
        owners: Vec<crate::widgets::command_palette::Command>,
    },
}

/// Pre-Zen visibility snapshot, restored verbatim when Zen Mode is toggled
/// off so the workspace returns to exactly the chrome it had before.
#[derive(Clone, Copy, Debug, Default)]
struct PreZenLayout {
    activity_bar: bool,
    status_bar: bool,
    side_bar: bool,
    secondary_side_bar: bool,
    panel: bool,
}

/// Hit-test rects for the three layout-control icons (Toggle Primary Side
/// Bar, Toggle Panel, Customize Layout) rendered at the top-right of the
/// editor tab strip and the welcome screen — croft's analog of VS Code's
/// title-bar layout controls.
#[derive(Clone, Copy, Default)]
struct LayoutIconAreas {
    toggle_side_bar: Rect,
    toggle_panel: Rect,
    customize: Rect,
}

/// Where each clickable item of the status bar was drawn this frame. Empty
/// when the bar is hidden or the item does not fit.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct StatusHitAreas {
    /// The status message's own cells; a click opens the Messages output
    /// channel, where every message is kept in full (#1609).
    message: Rect,
    /// The problem counts; a click opens PROBLEMS.
    diagnostics: Rect,
    /// The running CodeQL query's chip; a click cancels it (#578).
    codeql: Rect,
    /// The in-flight `.http` request's chip; a click cancels it (#1086).
    http: Rect,
    /// The croft update pills ("Update ready", the drift rebuild hint); a
    /// click does what the updater chord does (#865).
    update: Rect,
    /// The "Update Available" pill under the update card; a click opens or
    /// folds the card.
    offer: Rect,
    /// The `Ln X, Col Y` readout. A click opens the Go to Line prompt: a
    /// readout becomes a control, as in VS Code.
    position: Rect,
    /// The indentation, encoding, line-ending and language items; a click
    /// opens the picker that changes each.
    indent: Rect,
    encoding: Rect,
    eol: Rect,
    /// Active Python interpreter chip on Python files (#1373); a click opens
    /// **Python: Select Interpreter**.
    python_interpreter: Rect,
    language: Rect,
    /// The agents chip; empty when no agent is seated.
    agents: Rect,
}

/// Where each tab and button of the panel was drawn this frame. The lists are
/// in lock-step with `terminals`: a pane that is hidden or has no such button
/// holds an empty rect, so a button's position names its terminal.
#[derive(Debug, Default, PartialEq)]
struct PanelHitAreas {
    /// The "PROBLEMS", "OUTPUT", "PORTS", "CAPTURES" and "TERMINAL" tabs.
    problems_tab: Rect,
    output_tab: Rect,
    ports_tab: Rect,
    captures_tab: Rect,
    terminal_tab: Rect,
    /// The panel's maximize / restore button (#1980), the click form of
    /// `Ctrl+Shift+J`: grow the panel over the editor, or give the editor its
    /// rows back. Rightmost on the panel's tab row, on every tab, since it
    /// sizes the whole panel.
    maximize_button: Rect,
    /// The focus-mode (`⛶`) button at the right of the panel's tab row
    /// (#1980): it maximizes the ACTIVE terminal across the panel, or restores
    /// the split. One button for the panel rather than one per pane, because
    /// the mode rearranges every pane at once. Empty with fewer than two
    /// terminals or off the TERMINAL tab.
    focus_button: Rect,
    /// The "[+]" buttons. Empty when every pane is too narrow for the label.
    add_buttons: Vec<Rect>,
    /// The profile-caret (`⌄`) buttons. Clicking one opens the profile picker.
    profile_buttons: Vec<Rect>,
    /// The "[-]" buttons. Empty when only one terminal is open: closing the
    /// last one would leave the pane empty, which croft forbids.
    close_buttons: Vec<Rect>,
    /// The pane name pills at each pane's top-left. A press on one starts a
    /// drag-reorder. Empty with one terminal.
    pane_labels: Vec<Rect>,
    /// The collapse (`‹`) buttons (#313). A pane that is already collapsed,
    /// too narrow for the glyph, or maximized holds an empty rect.
    collapse_buttons: Vec<Rect>,
    /// The one-column strips collapsed panes leave behind (#313). Clicking
    /// anywhere down a strip gives that pane its width back; expanded panes
    /// hold an empty rect. The WHOLE strip is the target, not just the
    /// chevron: one column is already a small thing to hit without also
    /// demanding the right row.
    collapsed_strips: Vec<Rect>,
    /// The maximize-mode rail's rows down the panel's right edge. Clicking one
    /// hands that terminal the maximized pane. Empty outside maximize mode.
    rail_rows: Vec<Rect>,
    /// The maximize rail's own column, so the wheel can scroll it.
    rail: Rect,
}

impl PanelHitAreas {
    /// Empty every area, keeping the lists' room so a frame allocates
    /// nothing. The fields are named without `..`, so a new one is a compile
    /// error here until it is reset too.
    fn reset(&mut self) {
        let Self {
            problems_tab,
            output_tab,
            ports_tab,
            captures_tab,
            terminal_tab,
            maximize_button,
            focus_button,
            add_buttons,
            profile_buttons,
            close_buttons,
            pane_labels,
            collapse_buttons,
            collapsed_strips,
            rail_rows,
            rail,
        } = self;
        for area in [
            problems_tab,
            output_tab,
            ports_tab,
            captures_tab,
            terminal_tab,
            maximize_button,
            focus_button,
            rail,
        ] {
            *area = Rect::default();
        }
        for list in [
            add_buttons,
            profile_buttons,
            close_buttons,
            pane_labels,
            collapse_buttons,
            collapsed_strips,
            rail_rows,
        ] {
            list.clear();
        }
    }
}

/// Result of [`compute_chrome_layout`]: the rectangles for each workspace
/// region within the horizontal `main` band. Hidden regions are `None` and
/// consume no width.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
struct ChromeLayout {
    activity: Option<Rect>,
    primary_side: Option<Rect>,
    secondary_side: Option<Rect>,
    /// The editor + terminal column (always present).
    right: Rect,
    /// Column of the seam between the editor and the primary side bar, where a
    /// resize drag starts. `None` when the primary side bar is hidden.
    sidebar_splitter_x: Option<u16>,
}

/// Centered popup geometry for frames of any size. Min bounds cap at the
/// frame because Ord::clamp panics on min > max, and a frame with no
/// cells on an axis gets no popup at all.
fn fallback_popup_rect(full: Rect, max_w_cap: u16) -> Rect {
    if full.width == 0 || full.height == 0 {
        return Rect {
            width: 0,
            height: 0,
            ..full
        };
    }
    let max_w = max_w_cap.min(full.width);
    let max_h = full.height;
    let width = (full.width.saturating_mul(7) / 10).clamp(40.min(max_w), max_w);
    let height = (full.height.saturating_mul(6) / 10).clamp(10.min(max_h), max_h);
    Rect {
        x: full.x + (full.width.saturating_sub(width)) / 2,
        y: full.y + (full.height.saturating_sub(height)) / 4,
        width,
        height,
    }
}

#[derive(Default, Clone, Copy)]
struct SidebarAreas {
    /// Where each activity-bar icon sits. Clicking the sponsor heart opens
    /// croft's GitHub Sponsors page; the settings gear, bottom-anchored like
    /// VS Code's "Manage" button, opens the settings menu.
    activity_icons: ActivityBlocks,
}

/// One activity-bar icon's pre-encoded pictures, one per state, so a hover
/// only swaps which one is sent and never bakes again.
#[cfg_attr(test, derive(Default))]
pub struct ActivityIconImages {
    /// Shown while the icon is selected: its view is open, or for the
    /// settings gear its menu is, so the button reads as pressed. `None` for
    /// the sponsor heart, which opens a web page and is never selected.
    active: Option<String>,
    /// At rest.
    inactive: String,
    /// Brightened while the pointer rests on it.
    hovered: String,
}

/// Pre-encoded iTerm2 OSC-1337 inline-image escape sequences for each icon
/// state. Encoded once in `App::init_graphics` (no PNG re-encoding per
/// frame) and rewritten under the activity-bar block after every ratatui
/// frame draw, since ratatui's bg-clear overdraws the image.
#[cfg_attr(test, derive(Default))]
pub struct ActivityBarImages {
    /// Each activity-bar icon's pictures, indexed by [`ActivityIcon`].
    icons: [ActivityIconImages; ActivityIcon::ALL.len()],
    /// Customize Layout toolbar icons (top-right of the editor / welcome),
    /// baked OPAQUE at the 4×2-cell toolbar box so they paint in front of the
    /// container's top line. The side-bar / panel icons carry an on/off pair
    /// (filled vs. hollow) matching their visibility; every icon also has a
    /// brighter `_hover` variant emitted while the pointer rests on it, exactly
    /// like the activity-bar icons.
    layout_sidebar_on: String,
    layout_sidebar_on_hover: String,
    layout_sidebar_off: String,
    layout_sidebar_off_hover: String,
    layout_panel_on: String,
    layout_panel_on_hover: String,
    layout_panel_off: String,
    layout_panel_off_hover: String,
    layout_customize: String,
    layout_customize_hover: String,
}

/// Everything [`App::bake_chrome_images`] needs, resolved on the UI thread so
/// the bake can run on one of its own.
#[derive(Clone, Copy)]
struct ChromeBakeInput {
    protocol: crate::iterm2_inline::InlineImageProtocol,
    cell: (u32, u32),
    is_tmux: bool,
    icon_bg: ::image::Rgba<u8>,
    icon_ink: crate::iterm2_inline::IconInk,
    sponsor_ink: crate::iterm2_inline::IconInk,
}

/// The pictures [`App::init_graphics`] bakes off the UI thread; `None` for
/// any that failed to bake.
struct ChromeImages {
    activity: Option<ActivityBarImages>,
    run_debug: Option<String>,
    ssh: Option<String>,
}

/// What the welcome wordmark is baked for. A picture baked for any other (a
/// relayout, a theme switch, a font zoom since) is stale.
#[derive(Clone, Copy, PartialEq)]
struct WelcomeBakeKey {
    layout: WelcomeLayout,
    cell: (u32, u32),
    bg: ::image::Rgba<u8>,
    light: bool,
    protocol: crate::iterm2_inline::InlineImageProtocol,
}

/// Single source of truth for the application's user-facing name.
pub const APP_NAME: &str = "croft";

/// The status bar's three text tones, so hierarchy comes from brightness
/// rather than from dividers or a colour per item: `text` for the values you
/// read (branch, line and column, language), `muted` for settings and
/// commentary, and `dim` for labels and for counts that are zero.
#[derive(Clone, Copy)]
struct StatusTones {
    text: Color,
    muted: Color,
    dim: Color,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pane {
    Tree,
    Editor,
    Terminal,
}

/// Which tab the bottom panel group shows. The panel is the "terminal group"
/// VS Code-style: a tab strip over a shared region. `Terminal` shows the live
/// shell(s); `Problems` shows aggregated workspace diagnostics; `Output` is the
/// read-only per-channel log viewer.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum BottomPanelTab {
    Terminal,
    Problems,
    Output,
    Ports,
    Captures,
}

impl BottomPanelTab {
    /// Every tab, in the strip's left-to-right order (VS Code's panel-group
    /// order). The strip paints from this list, so a tab cannot be
    /// clickable without being in it.
    const ALL: [BottomPanelTab; 5] = [
        BottomPanelTab::Problems,
        BottomPanelTab::Output,
        BottomPanelTab::Terminal,
        BottomPanelTab::Ports,
        BottomPanelTab::Captures,
    ];

    /// The tab's strip label in English, the catalog key it is drawn
    /// through (#1583).
    fn label(self) -> &'static str {
        match self {
            BottomPanelTab::Problems => "PROBLEMS",
            BottomPanelTab::Output => "OUTPUT",
            BottomPanelTab::Terminal => "TERMINAL",
            BottomPanelTab::Ports => "PORTS",
            BottomPanelTab::Captures => "CAPTURES",
        }
    }

    /// The palette command that shows this tab (#852). No catch-all: a new
    /// tab fails to compile until it names one, so no tab ships reachable
    /// only by a click on the strip.
    fn show_command(self) -> crate::widgets::command_palette::Command {
        use crate::widgets::command_palette::Command;
        match self {
            BottomPanelTab::Terminal => Command::FocusTerminal,
            BottomPanelTab::Problems => Command::ShowProblems,
            BottomPanelTab::Output => Command::ShowOutput,
            BottomPanelTab::Ports => Command::ShowPorts,
            BottomPanelTab::Captures => Command::ShowCaptures,
        }
    }
}

/// A transient, click-only notification that a browsable port just appeared in
/// the terminal. It never captures keystrokes — the terminal owns those — so
/// the user clicks an action or lets it auto-dismiss. The forward actions only
/// apply on a remote session (a local port is already reachable).
struct PortToast {
    port: u16,
    process: Option<String>,
    origin_remote: bool,
    shown_at: std::time::Instant,
    /// Action button hit rects, recomputed each render.
    buttons: Vec<(Rect, PortToastAction)>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum CreateKind {
    File,
    Folder,
}

/// The bottom-left "a newer croft is available" popup (#333), a card in
/// the manner of Ghostty's (`widgets/update_popup.rs`) over its status-bar
/// pill. Click-only like the port toast: it never takes a keystroke from
/// the editor or a terminal. It is down while the staged build runs (the
/// status bar shows that, #1852) and comes back with `ready` set, offering
/// Relaunch instead of Update, once the build has landed.
struct UpdateToast {
    release: crate::update_check::Release,
    ready: bool,
    /// Why the last Update did not stage the version (#1844): said in the
    /// popup, which then offers Retry.
    failed: Option<&'static str>,
    /// False once Later folded the card into its status-bar pill, which
    /// opens it again.
    open: bool,
    /// Action hit rects, recomputed each render.
    buttons: Vec<(Rect, UpdateToastAction)>,
    /// What the card painted in each of `buttons`, to tell whether a later
    /// overlay covered it before the frame went out.
    painted: Vec<Vec<ratatui::buffer::Cell>>,
}

/// A fenced block about to run (#353), parked behind the confirm popup.
#[derive(Clone, Debug)]
struct PendingRunBlock {
    pane_name: String,
    cwd: PathBuf,
    command: String,
    /// What the block runs, shown whole in the popup: the block as written,
    /// or a transcript's commands without their prompts (#1473). The fence
    /// was refused if it carried control characters, so it renders as typed.
    code: String,
    /// Turns the popup red: the block looks destructive or said `{confirm}`.
    destructive: bool,
    /// The document this block came from, for `{persist}`'s write-back.
    doc: Option<PathBuf>,
    /// The fence opener's SOURCE line, which keys the captured output.
    block_line: usize,
    /// `{persist}`: write the capture back into the document.
    persist: bool,
    /// `{timeout=N}`: stop CAPTURING after N seconds. Never stops the
    /// process; the block keeps running in its pane.
    capture_timeout: Option<std::time::Duration>,
}

/// A recorded shell command about to be re-run from a decoration menu or
/// `Cmd+K Shift+R`, parked behind a confirm popup so forged or visually
/// spoofed OSC 133 marks cannot execute commands without explicit review.
#[derive(Clone, Debug)]
struct PendingRerunCommand {
    pane_uid: u64,
    pane_name: String,
    /// The visible, control-stripped command that will be written to the PTY.
    cmd: String,
    /// Whether the OSC 133 mark pair that produced this decoration carried
    /// this pane's shell-integration authentication token.
    authenticated: bool,
    /// Turns the popup red when the command looks destructive or unverified.
    destructive: bool,
}

/// A block whose output croft is waiting for (#354).
///
/// Armed when the block is typed into its pane and settled by
/// [`App::settle_block_captures`] when the shell reports the command
/// finished.
///
/// IDENTITY, NOT POSITION (#440, landed as #441). `after` is the id of the
/// last command the pane had already finished when the block was typed, so
/// this block's command is the first decoration whose id is greater. Ids
/// are monotonic and the collector never renumbers them, so an evicted
/// command reads as GONE rather than as its neighbour - which is what makes
/// the `{persist}` write safe rather than merely guarded.
///
/// The previous shape indexed the decoration list, which is a sliding
/// window: an eviction shifted every index down and index `seen` came to
/// name a stranger. That was narrowed with a high-water sample and could
/// not be closed by one, because any length-derived signal samples a value
/// that can move twice between observations. An id cannot move at all.
struct PendingCapture {
    pane_name: String,
    doc: Option<PathBuf>,
    block_line: usize,
    /// Ids at or below this belong to commands that finished BEFORE the
    /// block was typed.
    ///
    /// `None` is a sentinel, not a special case: ids start at 1, so `None`
    /// and `Some(0)` select identically and a fresh pane needs no separate
    /// handling.
    ///
    /// THE RESIDUAL IS IN THE SELECTION, NOT HERE. Settling takes the
    /// EARLIEST qualifying id, which is this block's command only if
    /// nothing else finished in the gap between arming and the keystrokes
    /// reaching the shell. A command completing in that gap is taken
    /// instead, on a pane with a full history exactly as on a fresh one -
    /// `after` does not enter into it. The window is much smaller than the
    /// eviction one it replaced, since a foreign command must now COMPLETE
    /// in the gap rather than merely exist, and the outcome self-corrects
    /// on the next run. Closing it properly means arming after the
    /// keystrokes are known to have landed, which is a different change.
    after: Option<u64>,
    started: std::time::Instant,
    timeout: Option<std::time::Duration>,
    persist: bool,
}

#[derive(Clone, PartialEq, Eq, Debug)]
enum MenuAction {
    /// A row of Source Control's `⋯` actions menu (#871).
    Scm(crate::widgets::scm_menu::ScmAction),
    /// A row of the Commit button's `▾` dropdown (#871).
    Commit(crate::widgets::source_control::CommitMenuItem),
    Create(CreateKind),
    /// Run a palette command: a row of the user's menu (`menu.json`).
    RunCommand(crate::widgets::command_palette::Command),
    /// Move every path in `paths` to the OS trash (recoverable). One entry
    /// for a single right-click, more when a multi-selection is active.
    Delete {
        paths: Vec<PathBuf>,
    },
    /// Open the rename prompt pre-filled with the entry's current name.
    Rename(PathBuf),
    /// Cut the listed paths to the explorer clipboard for later Paste.
    Cut(Vec<PathBuf>),
    /// Copy the listed paths to the explorer clipboard for later Paste.
    Copy(Vec<PathBuf>),
    /// Paste the explorer clipboard's payload into `target_dir`.
    Paste(PathBuf),
    /// Undo the most recent Explorer file operation (#984).
    ExplorerUndo,
    /// Redo the most recently undone Explorer file operation (#984).
    ExplorerRedo,
    /// Stash this path as the "compare anchor" so the next file the user
    /// right-clicks can be diffed against it.
    SelectForCompare(PathBuf),
    /// Open a side-by-side diff between the previously-selected anchor and
    /// the file the user just right-clicked.
    CompareWithSelected {
        anchor: PathBuf,
        other: PathBuf,
    },
    /// Re-root the workspace at the right-clicked folder. Folder-only -
    /// files can't be roots. Used to dive into a nested git repo without
    /// relaunching croft.
    MakeRoot(PathBuf),
    /// Add another folder to the workspace (multi-root, #147): opens the
    /// fuzzy directory picker in add-folder mode.
    AddWorkspaceFolder,
    /// Drop a SECONDARY workspace root from the folder set (#147).
    RemoveWorkspaceFolder(PathBuf),
    /// Copy the absolute path of the right-clicked editor tab to the system
    /// clipboard (VS Code's "Copy Path"). Available wherever the tab is backed
    /// by a real on-disk path, local or remote.
    CopyTabPath(PathBuf),
    /// Copy the right-clicked editor tab's path relative to the workspace root
    /// (VS Code's "Copy Relative Path"). Falls back to the absolute path when
    /// the file lives outside the workspace root. Local or remote.
    CopyTabRelativePath(PathBuf),
    /// Copy multiple Explorer-selected paths (newline-joined), absolute or
    /// relative to their workspace root (#1028).
    CopyExplorerPaths {
        paths: Vec<PathBuf>,
        relative: bool,
    },
    /// Open Search scoped to the clicked Explorer folder (#1028).
    FindInFolder(PathBuf),
    /// Open a new integrated terminal pane whose cwd is the clicked folder
    /// (or the clicked file's parent folder, #1028).
    OpenInTerminal(PathBuf),
    /// Open the clicked Explorer file in an adjacent editor group, creating a
    /// horizontal split if needed (#1028).
    OpenToSide(PathBuf),
    /// Reveal the right-clicked editor tab's file in the Explorer tree:
    /// expand its parent folders, select its row, and focus the Explorer.
    /// Mirrors VS Code's "Reveal in Explorer View". Works local and remote.
    RevealInExplorer(PathBuf),
    /// Reveal the path in macOS Finder via `open -R`. Local-macOS only:
    /// on a remote SSH session croft runs on the headless host where no
    /// Finder exists, so the menu omits this entry entirely rather than
    /// offering a no-op.
    RevealInFinder(PathBuf),
    /// Open the file in an extension-contributed viewer (#465): the viewer's
    /// id and the file.
    OpenInViewer(String, PathBuf),
    /// Close the editor tab at `idx`. Mirrors clicking the tab's `×`
    /// glyph; surfaces in the tab-strip right-click menu so the four
    /// close actions (Close / Others / Right / All) live in one place.
    CloseTab(usize),
    /// Close every editor tab whose index ≠ `keep_idx`.
    CloseOtherTabs(usize),
    /// Close every editor tab whose index > `from_idx`.
    CloseTabsToRight(usize),
    /// Close every editor tab and reset the pane to a blank state.
    CloseAllTabs,
    /// Close every saved (non-dirty) editor tab, keeping any with unsaved
    /// changes. Mirrors VS Code's "Close Saved".
    CloseSavedTabs,
    /// Promote the preview tab at `idx` to a permanent tab so a later
    /// single-click open won't replace it (VS Code's "Keep Open"). Only
    /// surfaced for a tab that is currently the replaceable preview slot.
    KeepTabOpen(usize),
    /// Toggle the pinned state of the tab at `idx` (VS Code's "Pin" / "Unpin").
    /// Pinned tabs stay leftmost and survive Close Others / Close to the Right.
    ToggleTabPin(usize),
    /// Split the editor side by side, the new (focused) duplicate to the RIGHT
    /// (VS Code "Split Right"). The default split.
    SplitEditor,
    /// Split side by side, the new focused duplicate to the LEFT ("Split Left").
    SplitEditorLeft,
    /// Split stacked, the new focused duplicate ABOVE ("Split Up").
    SplitEditorUp,
    /// Split stacked, the new focused duplicate BELOW ("Split Down").
    SplitEditorDown,
    /// Move the active editor into the group above ("Move Above").
    MoveEditorUp,
    /// Move the active editor into the group below ("Move Below").
    MoveEditorDown,
    /// Move the active editor into the group to the left ("Move Left").
    MoveEditorLeft,
    /// Move the active editor into the group to the right ("Move Right").
    MoveEditorRight,
    /// Open a second view of the active file beside it ("Split in Group").
    SplitInGroup,
    /// Move keyboard focus to the left editor group (while split).
    FocusGroupLeft,
    /// Move keyboard focus to the right editor group (while split).
    FocusGroupRight,
    /// VS Code "Move into New Window": detach the tab at `idx` into a
    /// full-screen, chrome-free editor window (Esc returns it). The tab leaves
    /// its group, which collapses if it was the group's last tab.
    MoveIntoNewWindow(usize),
    /// VS Code "Copy into New Window" (⌘K O): open a duplicate view of the tab
    /// at `idx` in a full-screen editor window, leaving the original in place.
    CopyIntoNewWindow(usize),
    /// Editor body: LSP "Rename Symbol" of the identifier at buffer `(row,
    /// col)`. Captured at right-click so the later dispatch targets the same
    /// symbol the user clicked.
    RenameSymbolAt {
        row: usize,
        col: usize,
    },
    /// Editor body: "Copy Permalink" / "Open on Remote" (#1610) for the
    /// selected lines, else the caret's.
    CopyPermalink,
    OpenOnRemote,
    /// Editor body: "Change All Occurrences" of the word at buffer `(row,
    /// col)` (multi-cursor select within the current file).
    ChangeAllOccurrencesAt {
        row: usize,
        col: usize,
    },
    /// Editor body: LSP "Go to Definition" of the identifier at buffer
    /// `(row, col)`.
    GoToDefinitionAt {
        row: usize,
        col: usize,
    },
    /// Editor body: LSP "Go to Declaration" of the identifier at buffer
    /// `(row, col)`. Distinct from definition for languages that separate the
    /// two (C/C++ header prototype vs `.c` body, TypeScript `.d.ts` vs source).
    GoToDeclarationAt {
        row: usize,
        col: usize,
    },
    /// Editor body: LSP "Go to Type Definition" of the identifier at buffer
    /// `(row, col)`. Jumps to where the *type* of the expression under the
    /// cursor is defined (e.g. the `User` struct for `let u = get_user()`),
    /// as opposed to where the symbol itself is defined.
    GoToTypeDefinitionAt {
        row: usize,
        col: usize,
    },
    /// Editor body: LSP "Go to Implementations" of the abstraction at buffer
    /// `(row, col)`. Walks down from a trait / interface / abstract method to
    /// the concrete implementors; the server often returns many, in which case
    /// the results are offered as a picker built from `GoToLocation` items.
    GoToImplementationAt {
        row: usize,
        col: usize,
    },
    /// Editor body: LSP "Go to References" of the symbol at buffer `(row, col)`.
    /// Finds every use of the symbol project-wide (declaration included, like VS
    /// Code); the server almost always returns many, which are offered as a
    /// picker built from `GoToLocation` items.
    GoToReferencesAt {
        row: usize,
        col: usize,
    },
    /// Return to the location before the last navigation jump (#31).
    NavigateBack,
    NavigateForward,
    /// Editor body: LSP "Quick Fix" of the position at buffer `(row, col)`.
    QuickFixAt {
        row: usize,
        col: usize,
    },
    /// A breadcrumb picker's file (#1608): open it as Quick Open would.
    OpenCrumbFile(PathBuf),
    /// A breadcrumb picker's folder (#1608): list it in the picker of
    /// `crumb`, where the listing started.
    BrowseCrumbFolder {
        dir: PathBuf,
        crumb: usize,
    },
    /// Jump straight to an already-resolved location (LSP line/character). Used
    /// for the entries of the multi-result "Go to Implementations" / "Go to
    /// References" pickers, where each row is one location; selecting it records
    /// nav history and opens the file at that position.
    GoToLocation {
        path: PathBuf,
        line: u32,
        col: u32,
    },
    /// Editor gutter: toggle a bookmark on 1-based `line`. The gutter menu has
    /// no cursor to act on, so the line rides the action; the label reads
    /// "Toggle Bookmark" either way, as the Bookmarks extension's does.
    ToggleBookmarkAt {
        line: usize,
    },
    /// Editor gutter: jump to the next bookmark in the open file, wrapping at
    /// the end. Not line-scoped, so it rides the menu as a command.
    NextBookmark,
    /// Editor gutter: mirror of [`MenuAction::NextBookmark`] walking upwards.
    PreviousBookmark,
    /// Editor gutter: toggle a breakpoint on 1-based `line`. Built from a
    /// glyph-margin right-click; the label reads "Add Breakpoint" or "Remove
    /// Breakpoint" depending on whether one already sits on that line, but both
    /// resolve to the same toggle. Mirrors VS Code's glyph-margin menu.
    ToggleBreakpointAt {
        line: usize,
    },
    /// The clicked source line and the inspection that offered it. A jump
    /// skips intervening statements while Run to Cursor executes them.
    DebugCursorAt {
        path: PathBuf,
        line: usize,
        inspection: u64,
        jump: bool,
    },
    /// Editor gutter: open the breakpoint-condition editor for 1-based `line`,
    /// creating the breakpoint if absent. VS Code's "Add Conditional
    /// Breakpoint" / "Edit Condition".
    EditBreakpointConditionAt {
        line: usize,
    },
    /// Editor gutter: open the logpoint editor for 1-based `line`, creating
    /// the breakpoint if absent. VS Code's "Add Logpoint" / "Edit Logpoint".
    EditLogpointAt {
        line: usize,
    },
    /// Editor gutter: ask the resident navigator about 0-based `line`
    /// (opens the ask box scoped to that line).
    AskNavigatorAt {
        line: usize,
    },
    /// Editor body: ask the navigator about the selected 0-based inclusive
    /// line span (the selection's text rides the turn).
    AskNavigatorSelection {
        start: usize,
        end: usize,
    },
    /// CAPTURES row: ask the navigator about the selected captured line,
    /// with the pane rows around it (#372).
    AskNavigatorAboutCapture,
    /// VARIABLES or WATCH row: copy its value (#1546). With `expression`
    /// and an adapter that offers it, the full value comes from an
    /// `evaluate` in the `clipboard` context, which is not cut as the
    /// row's `value` may be; otherwise `value` itself is copied.
    CopyDebugValue {
        expression: Option<String>,
        value: String,
    },
    /// VARIABLES row: copy its `evaluateName`; WATCH row: its expression.
    CopyDebugExpression(String),
    /// VARIABLES row: watch its `evaluateName`.
    AddDebugWatch(String),
    /// VARIABLES row: edit its value via DAP `setVariable` / `setExpression` (#976).
    SetDebugVariable {
        target: crate::dap::session::VariableTarget,
        value: String,
    },
    /// WATCH row: stop watching expression `index`.
    RemoveDebugWatch(usize),
    /// CALL STACK row: copy the whole stack, a frame a line.
    CopyCallStack,
    /// PROBLEMS row: copy `file:line:col: severity: message [source]` (#1104).
    CopyProblem {
        path: PathBuf,
        item: crate::widgets::problems::ProblemItem,
    },
    /// PROBLEMS row: copy the diagnostic's full message text (#1104).
    CopyProblemMessage(String),
    /// PROBLEMS row: have the navigator fix this diagnostic as a streamed,
    /// cancellable edit (#374).
    FixProblemWithNavigator {
        path: PathBuf,
        item: crate::widgets::problems::ProblemItem,
    },
    /// OUTLINE row: open lines `first..=last` of the Outline's file as a
    /// symbol tab named `name` (#369).
    OpenSymbolTab {
        path: PathBuf,
        name: String,
        first: usize,
        last: usize,
    },
    /// OUTLINE row: jump to the symbol, as a left click does.
    GoToOutlineSymbol {
        path: PathBuf,
        line: u32,
        col: u32,
    },
    /// Editor body: one level of the call hierarchy for the symbol at buffer
    /// `(row, col)` — callers when `incoming`, callees otherwise.
    ShowCallsAt {
        row: usize,
        col: usize,
        incoming: bool,
    },
    /// Settings gear → "Color Theme": replace the gear menu with the theme
    /// picker (the list of themes with a check on the active one).
    OpenThemePicker,
    /// Explorer "Views and More Actions" (⋯) entry: flip the visibility of one
    /// stacked sub-view (Open Editors / Folders / Outline / Timeline / Rust
    /// Dependencies) and persist the choice.
    ToggleExplorerView(ExplorerView),
    /// Customize Layout: re-open the Customize Layout popup (so a toggle the
    /// user just flipped stays visible for the next one, like VS Code).
    OpenCustomizeLayout,
    /// Customize Layout: show/hide the left activity bar.
    ToggleActivityBar,
    /// Customize Layout: show/hide the primary side bar (same as ⌘B).
    ToggleSideBar,
    ToggleAutoHideSideBar,
    /// Customize Layout: show/hide the secondary side bar (the Outline).
    ToggleSecondarySideBar,
    /// Customize Layout: show/hide the bottom panel (the terminal, same as ⌃J).
    TogglePanel,
    /// Customize Layout: show/hide the bottom status bar.
    ToggleStatusBar,
    /// Customize Layout: dock the primary side bar to `position`.
    SetSideBarPosition(SideBarPosition),
    /// Customize Layout: set the bottom panel's horizontal alignment.
    SetPanelAlignment(PanelAlignment),
    /// Customize Layout: anchor the quick input at `position`.
    SetQuickInputPosition(QuickInputPosition),
    /// Customize Layout: toggle Zen Mode (hide all chrome / restore).
    ToggleZenMode,
    /// Customize Layout: centre the editor (#1585).
    ToggleCenteredLayout,
    /// Run the active editor's code lens at this index (#608).
    RunCodeLens(usize),
    /// Terminal pane right-click: rename the pane at `idx`.
    RenameTerminal(usize),
    /// Terminal pane right-click: clear the pane at `idx`'s screen + scrollback.
    ClearTerminal(usize),
    /// Terminal pane right-click: maximize the pane at `idx` across the
    /// panel (or restore the even split when already maximized).
    ToggleMaximizeTerminal(usize),
    /// Terminal pane right-click: collapse the pane at `idx` to a strip, or
    /// expand it again (#313).
    ToggleCollapseTerminal(usize),
    /// Terminal pane right-click: copy the pane's selection to the clipboard.
    /// Offered only while the pane HAS one, so the entry never copies nothing.
    TerminalCopySelection,
    /// Terminal pane right-click: paste the host clipboard into the pane.
    TerminalPaste,
    /// Editor right-click (#1117): the editor's own Cut, Copy and Paste, as
    /// its keys do them. Cut and Copy are offered only with a selection.
    EditorCut,
    EditorCopy,
    EditorPaste,
    /// Editor right-click (#1117): open the Command Palette.
    ShowCommandPalette,
    /// Terminal pane right-click: enter quick-select hint mode on the pane.
    TerminalQuickSelect,
    /// Terminal pane right-click: enter copy mode (keyboard selection with
    /// vi motions) on the pane.
    TerminalCopyMode,
    /// Terminal pane right-click: open the durable command-history search.
    TerminalCommandHistory,
    /// Terminal pane right-click: dump the pane's scrollback into a scratch
    /// editor tab.
    OpenScrollbackInEditor,
    /// Terminal pane right-click: toggle broadcast input (keystrokes go to
    /// every pane at once; enabling routes through the confirm popup).
    ToggleBroadcastInput,
    /// Terminal pane right-click while broadcasting: toggle whether the
    /// active pane receives the mirrored input.
    ToggleBroadcastExclusion,
    /// Terminal pane right-click: restore the most recently closed pane
    /// while it is still inside the undo-close grace window.
    UndoCloseTerminal,
    /// Terminal pane right-click: open another terminal next to the active
    /// one, as `Cmd+T` does (#1598).
    SplitTerminal,
    /// Terminal pane right-click: close the pane at `idx`, as `Cmd+W` does
    /// for the active one (#1598).
    KillTerminal(usize),
    /// Command decoration menu: copy the command's output span to the
    /// clipboard (pane `idx`, the clicked decoration embedded).
    CopyCommandOutput(usize, crate::widgets::terminal::CommandDecoration),
    /// Command decoration menu: select the command's output span in the pane.
    SelectCommandOutput(usize, crate::widgets::terminal::CommandDecoration),
    /// Command decoration menu: type the command at the shell again.
    RerunCommand(usize, crate::widgets::terminal::CommandDecoration),
    /// Terminal profile dropdown (`⌄`): open a new pane running this shell path.
    NewTerminalWithProfile(String),
    /// Minimap right-click menu: show/hide the editor minimap.
    ToggleMinimap,
    /// Minimap right-click menu: move the strip to the given editor edge.
    SetMinimapSide(MinimapSide),
    /// Status-bar EOL picker: switch the buffer's line-ending style.
    SetLineEnding(crate::widgets::editor::LineEnding),
    /// Status-bar encoding picker: reopen the file decoded with this encoding.
    SetEncoding(&'static encoding_rs::Encoding),
    /// Status-bar / palette encoding picker: switch the buffer's encoding and
    /// save the current text to disk (#1088).
    SaveWithEncoding(&'static encoding_rs::Encoding),
    /// Status-bar indentation picker: pin spaces-vs-tabs and width for newly
    /// typed indentation.
    SetIndentStyle(crate::widgets::editor::IndentStyle),
    /// Status-bar indentation picker: rewrite existing leading indentation.
    /// `true` converts tabs to spaces, `false` converts spaces to tabs.
    ConvertIndentation(bool),
    /// A COMMITS graph row's right-click menu (#1627): act on the clicked
    /// commit, by full hash, with its short hash for the status line.
    CommitAction {
        action: CommitAction,
        hash: String,
        short: String,
    },
}

/// A compound's members and the name to report them under (#310).
struct CompoundLaunch {
    members: Vec<crate::dap::configs::DebugConfig>,
    compound: String,
    /// The compound's `stopAll`, carried to the moment the set is replaced.
    stop_all: bool,
}

/// One viewed mark waiting to reach GitHub (#365).
struct PrViewedWrite {
    /// The review tab's `owner/repo#n`, so a later tab's failure is not
    /// reported against this one.
    key: String,
    pr_id: String,
    path: String,
    viewed: bool,
}

/// A code scanning lookup in flight (#577).
struct CodeScanList {
    branch: String,
    /// Load what it finds (`on`, or the palette command), rather than only
    /// saying it is there (`prompt`).
    load: bool,
    rx: std::sync::mpsc::Receiver<Result<Vec<crate::sarif::github::Analysis>, String>>,
}

/// A pull request head checked out into a sibling worktree (#365).
struct PrCheckout {
    number: u64,
    path: PathBuf,
    /// The commit checked out: a HEAD anywhere else means new commits.
    oid: String,
    /// Whether review mode created the worktree; one that was already there
    /// is never removed by leaving.
    created: bool,
}

/// `${input:…}` questions waiting on the user (#1424): asked one at a
/// time, then `then` runs with the answers.
struct InputRun {
    ask: Vec<crate::dap::configs::LaunchInput>,
    answers: std::collections::BTreeMap<String, String>,
    then: InputThen,
}

/// A launch.json config launch parked behind its `preLaunchTask` (#250): the
/// task runs in a terminal pane, and the FinishedCommand sweep decides.
struct PendingDebugLaunch {
    /// Uid of the pane the task command was written to.
    pane: u64,
    /// The task's command line, matched against the pane's next finished
    /// command (OSC 133 reports what actually ran).
    command: String,
    /// What to do once the task exits 0.
    step: PendingLaunchStep,
    /// When the task was written, for the no-command-mark fallback below.
    started: std::time::Instant,
    /// A background task (#1541): settled by the end of its first build
    /// cycle, which its watch matcher reports, since it never exits.
    watch: bool,
}

#[derive(Clone, Debug)]
struct ExplorerClipboard {
    mode: ExplorerClipMode,
    paths: Vec<PathBuf>,
}

struct PendingFileMove {
    request_id: u64,
    op: FileMove,
    renames: Vec<crate::lsp::manager::FileRenameOp>,
    /// What was to move when the request went out (#984).
    sources: explorer_undo::MoveSources,
    deadline: std::time::Instant,
    /// The open buffers' `edit_seq`s when the request went out (#1151).
    baseline: Vec<(PathBuf, u64)>,
}

/// Numbers each App's scratch keybindings file under test (#612), so tests
/// running in parallel never share one.
static TEST_KEYBINDINGS_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Accumulated type-to-jump state for the Explorer. `prefix` lowercase
/// only; `last` is the instant of the most recent keystroke.
#[derive(Clone, Debug)]
struct TreeTypeahead {
    prefix: String,
    last: std::time::Instant,
}

struct ContextMenu {
    /// Top-left of the menu in absolute terminal coordinates.
    origin: (u16, u16),
    /// Items, in display order.
    items: Vec<MenuEntry>,
    /// Highlighted top-level row.
    selected: usize,
    /// Index into `items` of the currently open submenu (a `Submenu` entry), or
    /// `None` when no submenu is open.
    open_submenu: Option<usize>,
    /// Highlighted row WITHIN the open submenu (only meaningful when
    /// `open_submenu` is `Some`).
    submenu_selected: usize,
    /// Where any New File / New Folder should be created.
    target_dir: PathBuf,
    /// The breadcrumb whose picker this is (#1608): Left / Right step to
    /// the neighbouring crumb's picker.
    crumb: Option<usize>,
    /// The first top-level row on screen: a menu taller than the terminal
    /// (a big folder's breadcrumb picker) scrolls to keep the highlight in
    /// view. Kept by `scroll_for`.
    scroll: std::cell::Cell<usize>,
    /// The first child row on screen inside the open submenu, driven by the
    /// wheel (`wheel_active`) and kept in range by
    /// render_context_menu.
    submenu_scroll: std::cell::Cell<usize>,
    /// How the menu is drawn and where it opens.
    look: MenuLook,
    /// The keyboard (or the wheel) has moved the highlight, so a look that
    /// otherwise shows none draws it. A [`MenuLook::Panel`] menu always
    /// shows its highlight; Source Control's menus show it only once the
    /// keyboard drives them, so one opened with a click looks as it did.
    keyed: bool,
}

/// How a [`ContextMenu`] is drawn and placed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MenuLook {
    /// croft's menus: a bordered panel at the menu's origin (a card in a
    /// `surfaces` theme), with each row's shortcut on its right.
    Panel,
    /// Source Control's `⋯` actions menu (#871): rows with a coloured
    /// glyph and no border, opened under the header's `⋯` pill, each
    /// fly-out beside its row. A click on a fly-out's row toggles it. `op`
    /// is the operation the repository was in when it opened, whose rows
    /// lead the menu (#1356); the rows are drawn from it.
    ScmActions { op: Option<crate::git::RepoOp> },
    /// The Commit button's `▾` dropdown (#871): the same rows, under the
    /// `▾`. A click outside it closes it and goes on to what it lands on.
    CommitActions,
}

#[derive(Clone, PartialEq, Eq, Debug)]
enum PromptKind {
    Create(CreateKind),
    /// Rename the entry at `path`. The prompt's `target_dir` holds the
    /// entry's parent; `buffer` is pre-filled with the current basename.
    Rename(PathBuf),
    /// File: Save As… (#1203): a path for the active tab's buffer, relative
    /// to `target_dir` (the workspace root) unless absolute. `buffer` starts
    /// as the tab's own path.
    SaveAs,
    /// LSP "Rename Symbol" (F2 in the editor): rename the identifier at
    /// `(row, col)` in `path`. `buffer` is pre-filled with the symbol; on
    /// commit the new name drives a `textDocument/rename` request.
    RenameSymbol {
        path: PathBuf,
        row: usize,
        col: usize,
    },
    /// Debugger "Add Conditional Breakpoint" / "Edit Condition": edit the
    /// boolean condition for the breakpoint on 1-based `line` of `path`. The
    /// buffer is pre-filled with any existing condition; on commit the
    /// breakpoint is created (if absent) and the condition attached/cleared,
    /// then pushed to a live session. A popup, never the status line.
    BreakpointCondition {
        path: PathBuf,
        line: usize,
    },
    /// Debugger "Add Logpoint" / "Edit Logpoint": edit the log message for
    /// the breakpoint on 1-based `line` of `path` (`{expr}` holes are
    /// interpolated by the adapter, which prints instead of pausing). Same
    /// commit shape as [`PromptKind::BreakpointCondition`].
    Logpoint {
        path: PathBuf,
        line: usize,
    },
    /// Debugger "Add Hit Count Breakpoint" (#611): the DAP `hitCondition`
    /// for the breakpoint on 1-based `line` of `path`. Same commit shape as
    /// [`PromptKind::BreakpointCondition`].
    HitCondition {
        path: PathBuf,
        line: usize,
    },
    /// Debugger "Add Function Breakpoint" (#611): a function name to pause
    /// on entry to.
    FunctionBreakpoint,
    /// Debugger "Break When Value Changes" (#611): a variable name from the
    /// paused frame's scopes.
    DataBreakpoint,
    /// Profiles: New Profile (#618): the new profile's name.
    NewProfile,
    ReviewComment,
    ReviewSummary,
    StickyNote,
    /// Rename the terminal pane at `idx`. The buffer is pre-filled with its
    /// current label; on commit the name overrides the auto label.
    RenameTerminal(usize),
    /// Annotate a span of terminal output on pane `pane` (Cmd+K N with a
    /// selection). `existing` edits that annotation in place; otherwise
    /// `line`/`start`/`len` pin a new one. A blank commit cancels (or, for
    /// an existing note, deletes it).
    AnnotateTerminal {
        pane: usize,
        line: i32,
        /// Scroll-clock reading `line` was captured against when the prompt
        /// OPENED. The commit anchors with this pair: sampling a fresh
        /// baseline at commit would mis-pin the note by every row that
        /// streamed while the user typed it.
        clock: i64,
        start: u16,
        len: u16,
        existing: Option<usize>,
    },
}

struct Prompt {
    label: String,
    buffer: String,
    /// Caret as a char index into `buffer`. `usize::MAX` is the end.
    caret: usize,
    /// The other end of a selection, also in chars. A rename opens with
    /// its name selected, ready for typing or pasting a replacement.
    anchor: Option<usize>,
    kind: PromptKind,
    target_dir: PathBuf,
    error: Option<String>,
}

/// The unsaved-changes prompt in front of a commit or stash (#1438): `op`
/// waits while `files` (dirty tabs under the repository) are unsaved.
/// `root` is the repository the request was made against: the mouse stays
/// live while the prompt is open, so focus can move Source Control to
/// another root before the choice, and the write must not follow it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingUnsavedScm {
    op: ScmWrite,
    root: PathBuf,
    files: Vec<PathBuf>,
    /// The commit takes only what is staged, so edits saved from the prompt
    /// stay out of it (#3308).
    staged_only: bool,
}

/// A Drop Stash pick waiting on its confirm popup (#1128): a stash is
/// usually work kept nowhere else, and `git stash drop` has no undo. `root`
/// is the repository it was picked in, held in case Source Control moves
/// to another root before the answer. `oid` is the stash's commit, not its
/// index: a stash pushed or dropped while the question is up shifts every
/// `stash@{N}`, and the drop must still hit the stash that was named.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingStashDrop {
    root: PathBuf,
    oid: String,
    label: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingDiscard {
    /// The repository the discard was asked in, which it acts in.
    root: PathBuf,
    rel_path: String,
    untracked: bool,
    staged: bool,
}

/// A revert-hunk request waiting on its confirm popup. Holds the
/// single-hunk patch built when the user pressed R, so the confirm
/// reverse-applies exactly what they were looking at.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingRevertHunk {
    rel_path: String,
    patch: String,
}

/// A save refused because the file's encoding cannot hold the buffer
/// (#1053), waiting on the user's answer: what the write would destroy.
/// Asked in a modal, not the status bar, which trims a long message from the
/// middle and used to cut exactly the warning out of it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct LossySave {
    tab_id: u64,
    /// The tab's file when asked, so the answer never writes another tab.
    path: Option<PathBuf>,
    encoding: &'static str,
    /// The characters `encoding` cannot represent. Empty when the loss is
    /// bytes that were not valid when the file was read, shown as U+FFFD.
    chars: Vec<char>,
}

/// A tour in progress (#377).
pub struct TourRun {
    pub tour: crate::tour::Tour,
    pub scratch: PathBuf,
    pub previous_root: PathBuf,
    /// The current step opened a palette, Quick Open or a picker, whose Esc
    /// then leaves the tour rather than only closing it (#863).
    pub step_opened_modal: bool,
    /// The active terminal pane the tour itself spawned in `scratch` for
    /// `Terminal`, `Run` and `JumpToError`, so the tour never touches a user
    /// pane (idle or running an interactive app).
    terminal_uid: Option<u64>,
    /// Every terminal pane the tour spawned (including an earlier one that
    /// became busy before a later `Run` step), ended on exit so nothing is
    /// left standing in the deleted scratch folder.
    terminal_uids: Vec<u64>,
    /// Terminal panel state captured before the tour started and restored
    /// when the tour finishes or is left.
    previous_active_terminal_uid: Option<u64>,
    previous_show_terminal: bool,
    previous_bottom_panel_tab: BottomPanelTab,
}

/// The live ssh-pane workspace offer (#364): which pane's foreground became
/// `ssh <host>`, the resolved config alias, and when the offer appeared (it
/// expires on its own if neither accepted nor dismissed).
#[derive(Clone, Debug, PartialEq, Eq)]
struct SshOffer {
    pane: u64,
    host: String,
    since: std::time::Instant,
    /// The pane's OSC 7 report when the offer appeared, so accepting can
    /// tell the remote shell's directory from one left by an earlier shell.
    cwd_at_offer: Option<crate::remote::CwdReport>,
}

/// Active quick-select session on the focused terminal pane: the labelled
/// matches overlaid on the viewport, the label prefix typed so far, and
/// whether any typed char was UPPERCASE (commit then pastes the match into
/// the shell as well as copying it, WezTerm's convention).
pub struct QuickSelectState {
    /// Index into `App::terminals` of the pane the labels were scraped
    /// from: hints, pastes and re-pushes are bound to it, and any gesture
    /// that activates a sibling pane closes the mode (the copy-mode rule).
    pane: usize,
    /// Scroll-clock reading the hint lines were captured at (one snapshot
    /// with the lines themselves); every re-push reuses it so the pane's
    /// render-time translation keeps labels on their scrolled matches.
    clock: i64,
    hints: Vec<QuickHint>,
    typed: String,
    shifted: bool,
}

/// One labelled quick-select match: where it sits (absolute grid line plus
/// char span in the spacer-skipped row text), the text a committed label
/// copies, and the label itself.
#[derive(Clone)]
struct QuickHint {
    line: i32,
    start: usize,
    len: usize,
    text: String,
    label: String,
    /// Continuation segments `(absolute line, start, len)` when the match
    /// wraps the pane edge: highlighted alongside the head span, but the
    /// label glyph only ever paints on the head.
    tail: Vec<(i32, usize, usize)>,
}

/// Active copy-mode session on the focused terminal pane (WezTerm / tmux
/// copy mode): a keyboard cursor over the grid plus the selection anchor
/// and kind once v / V / Ctrl+V arms one. The pane paints the cursor and
/// the selection; this state owns the motions.
pub struct CopyModeState {
    /// Pane index the mode opened on. The coordinates and clock below are
    /// meaningless against any other pane (each pane owns an independent
    /// scroll clock), so a gesture that moves `active_terminal` while the
    /// mode is up closes it instead of hijacking the new pane.
    pane: usize,
    /// Cursor cell: absolute grid line + grid column.
    line: i32,
    col: u16,
    /// Selection anchor cell; `None` until v / V / Ctrl+V arms a selection.
    anchor: Option<(i32, u16)>,
    kind: CopySelKind,
    /// Scroll-clock reading the coordinates above are valid against. The
    /// pane re-anchors its painted selection to streaming content between
    /// keypresses; every key handler folds the clock movement into these
    /// coordinates first, or the keystroke would teleport the highlight
    /// back to the stale absolute lines.
    clock: i64,
}

/// A closed editor tab, reopenable via Cmd+K ⇧W (VS Code "Reopen Closed
/// Editor"): the file plus the view state needed to restore the tab as the
/// user left it. Unlike [`ClosedTerminal`] there is no live process to
/// park, so entries never expire; the stack is just bounded.
pub struct ClosedTab {
    pub path: PathBuf,
    pub pinned: bool,
    pub cursor: (usize, usize),
    pub scroll: usize,
}

/// An active asciicast v2 terminal recording (#356, #961), pinned to the
/// terminal pane (`pane_uid`) that started it so focusing or opening another
/// terminal never splices unrelated output into the cast.
pub(super) struct SessionRecording {
    pub(super) rec: crate::asciicast::Recorder,
    pub(super) file: std::fs::File,
    pub(super) started: std::time::Instant,
    pub(super) pane_uid: u64,
}

/// A terminal pane parked by close for the undo-close grace window: the
/// live pane, the slot it occupied (so restore puts it back where it was),
/// and when it was closed (for expiry).
pub struct ClosedTerminal {
    pub term: crate::widgets::terminal::PtyTerminal,
    pub idx: usize,
    pub closed_at: std::time::Instant,
}

/// A "Running …" status an operation put in the status bar (#856), kept
/// until the operation ends so the bar can say how it went instead of
/// claiming it still runs: a test run, a task, a runnable fenced block.
/// All of them end through [`RunningStatus::settle`].
struct RunningStatus {
    /// The status text the operation set; replaced only while the bar
    /// still shows it, so a newer message is never clobbered.
    shown: String,
    /// What ran, as the outcome names it: a test's own name, `suite X`,
    /// `CodeQL tests`, a task's label, a fenced block's pane.
    label: String,
    started: std::time::Instant,
}

/// Receiver carrying off-thread Explorer symlink target probe results:
/// `(path, Some(is_dir))` for live links and `(path, None)` for broken ones.
type TreeSymlinkRx = std::sync::mpsc::Receiver<Vec<(PathBuf, Option<bool>)>>;

/// Finished Search Editor rerun payload: `(hits, truncated_at_limit)`.
type SearchEditorRerun = (Vec<crate::search::SearchHit>, bool);
/// In-flight Search Editor rerun state: `(tab_label, header, rx)`.
type SearchEditorJob = (
    PathBuf,
    crate::search_editor::Header,
    std::sync::mpsc::Receiver<SearchEditorRerun>,
);

pub struct App {
    pub tree: FileTree,
    /// Off-thread `fs::metadata` probe for Explorer symlinks (#985) so a link
    /// pointing to a slow or hung mount never stalls startup or the UI thread.
    tree_symlink_rx: Option<TreeSymlinkRx>,
    pub search: SearchPanel,
    pub remote: RemotePanel,
    pub source_control: SourceControlPanel,
    /// The Source Control COMMITS section: the repo-wide commit graph with
    /// lane rails, stacked under the change list. See [`CommitGraphPanel`].
    pub commit_graph: crate::widgets::commit_graph::CommitGraphPanel,
    /// The COMMITS section's fetch in flight, if one is: background `git log
    /// --topo-order` plus the lane layout. Its reply is tagged by the root it
    /// describes, so a stale reply after a Make Root is ignored on drain.
    /// While it runs, a burst of StatusAndChanges responses spawns no
    /// duplicates; one whose thread crashed is no longer running (#2564).
    graph_fetch: Option<crate::jobs::Job<GraphReply>>,
    /// What the COMMITS panel is currently showing: `None` for the root's
    /// own history, `Some("base..lane")` for a worktree lane's diff (#348).
    ///
    /// The reply tag carries this too, so a history refresh landing while a
    /// lane diff is up is discarded rather than replacing it - the panel
    /// already discarded replies for a since-left ROOT, and this is the same
    /// rule at the resolution the lane diff needs.
    graph_revspec: Option<String>,
    /// A refresh was requested while a fetch was in flight (Make Root, a
    /// newer HEAD): re-fire once the stale reply drains instead of dropping
    /// the request (see [`Self::refresh_commit_graph`]).
    graph_refetch_queued: bool,
    pub run_debug: RunDebugPanel,
    /// The Testing side panel: the suite tree with live pass/fail status.
    pub testing: crate::widgets::testing::TestingPanel,
    /// The CodeQL side bar (#578).
    pub codeql: crate::widgets::codeql::CodeqlPanel,
    /// Background `cargo test` worker feeding the Testing panel.
    test_worker: crate::testing::worker::TestWorker,
    /// The run whose "Running test …" status awaits its outcome (#856).
    test_run_status: Option<RunningStatus>,
    /// The last test run started, for Testing: Rerun Last Run (#1535).
    last_test_run: Option<LastTestRun>,
    /// Tasks and fenced blocks whose "Running …" status awaits their pane's
    /// command-finished report (#856), by pane uid.
    pane_run_statuses: Vec<(u64, RunningStatus)>,
    /// The Extensions side panel: bundled + installed extensions with toggles.
    pub extensions: crate::widgets::extensions::ExtensionsPanel,
    /// Extension ids VS Code reported installed, from the last
    /// "Extensions: Compare with VS Code" (#352). Empty until the user asks,
    /// since listing them spawns `code`. Workspace recommendations are read
    /// from `.vscode/extensions.json` on every refresh instead.
    pub vscode_listed: Vec<String>,
    /// The Explorer's OPEN EDITORS section: the open editor tabs, projected
    /// from the active `editor` group each frame. See [`OpenEditorsPanel`].
    pub open_editors: OpenEditorsPanel,
    /// The Explorer's OUTLINE section, stacked below the file tree: the active
    /// editor's `documentSymbol` tree. See [`OutlinePanel`].
    pub outline: OutlinePanel,
    /// Cached keys for the active editor's breadcrumbs and sticky-scroll
    /// headers so steady-state frames skip rebuilding them (#2062).
    breadcrumbs_cache: Option<language_servers::BreadcrumbCacheKey>,
    sticky_cache: Option<language_servers::StickyCacheKey>,
    /// The Explorer's TIMELINE section: the active file's git history, fetched
    /// off-thread via [`crate::git::file_history`]. See [`TimelinePanel`].
    pub timeline: TimelinePanel,
    /// The Explorer's AGENT LANE section (#345).
    pub agent_lane_panel: crate::widgets::agent_lane::AgentLanePanel,
    /// Per `(agent, path)` lane file, the `+n −m` its row shows and the
    /// baseline/disk state it was counted from.
    lane_change_counts: std::collections::HashMap<(String, PathBuf), LaneChangeEntry>,
    lane_count_job: Option<LaneCountJob>,
    /// The AGENT LANE was drawn without its counts while a launch was still
    /// drawing its first frame; `sync_explorer_panels` asks for the frame
    /// that adds them.
    lane_counts_deferred: bool,
    /// An open tab's last-saved text, kept by the sweep just before it
    /// reloaded an external write, until the write's event is attributed
    /// (#1051): for an agent's first write it is the exact record of what
    /// the file held before. Keyed by [`pre_agent_key`].
    pre_agent_buffers: std::collections::HashMap<PathBuf, Vec<u8>>,
    pre_agent_dirs: Option<AgentDirectories>,
    /// Implicit-baseline reads on jobs (#1051), settled by
    /// `poll_pre_agent_reads`.
    pre_agent_jobs: Vec<PreAgentJob>,
    pending_ledgers: std::collections::HashMap<String, crate::agent_lane::AgentLedger>,
    /// Names each implicit-baseline read, so its result lands only on the
    /// row it was started for.
    pre_agent_token: u64,
    /// The Explorer's DEPENDENCIES section: the workspace's packages, resolved
    /// off-thread per detected ecosystem. See [`DependenciesPanel`].
    pub dependencies: DependenciesPanel,
    /// Package ecosystems detected at the workspace root (by manifest file),
    /// recomputed on every re-root. Empty means no recognised manifest, which
    /// hides the DEPENDENCIES section entirely and drops it from the ⋯ menu —
    /// the rule every reference editor follows. Drives the section's header
    /// label too. Cached so the cheap detection never runs on the render path.
    dep_ecosystems: Vec<Ecosystem>,
    /// Which Explorer sub-views are shown, toggled from the ⋯ menu. Persisted.
    pub explorer_views: ExplorerViewVisibility,
    /// Every file of the layered-settings chain (#251), for hot-reload
    /// matching on save; rebuilt by `remerge_settings`.
    settings_chain: Vec<PathBuf>,
    /// Which layer set each top-level settings key, for the hub's
    /// provenance suffix ("· workspace").
    settings_provenance: std::collections::BTreeMap<String, crate::config_layers::LayerKind>,
    /// The merged settings last applied, at start or by a reload: what a
    /// reload compares against, so a setting read once at start applies
    /// when its value changes and leaves a session toggle alone otherwise
    /// (#2907).
    applied_settings: crate::prefs::Prefs,
    /// Extension ids the user has disabled in the Extensions panel. Loaded once
    /// from prefs at startup and persisted on every toggle, mirroring how
    /// `explorer_views` is held in memory rather than re-read each access. The
    /// gates for the bundled features (PDF/CSV/Vim/LSPs) consult this set.
    disabled_extensions: std::collections::BTreeSet<String>,
    /// Ids of the installed extensions: the bundled ones plus those in the
    /// user extensions dir, read at launch and again whenever the Extensions
    /// panel refreshes. An add-on's feature, such as CodeQL's side bar
    /// (#1842), stays off until it is added.
    installed_extensions: std::collections::BTreeSet<String>,
    /// User key bindings from `~/.config/croft/keybindings.json`, consulted
    /// ahead of the built-in chords so a rebind wins over the default.
    keymap: crate::keymap::Keymap,
    /// Live macro recording (#255), `None` when not recording. Carries the
    /// vim register it will be stored under, or `None` for the palette
    /// recorder, whose macro is the unnamed "last recording".
    macro_recording: Option<crate::macros::Recording>,
    /// The most recent finished recording: what "Replay Last" and vim's `@@`
    /// run, and what a `q` with no register stores into.
    macro_last: Option<crate::macros::Macro>,
    /// Named registers (`qa` … `q`), loaded from macros.json at startup.
    macro_registers: std::collections::HashMap<String, crate::macros::Macro>,
    /// True while a replay is feeding keys back through `handle_key`, so a
    /// replayed key is never recorded and a macro cannot invoke itself.
    macro_replaying: bool,
    /// The store path, held so tests can point saves at a tempdir.
    macros_path: std::path::PathBuf,
    /// croft's own config files, checked for changes made outside croft,
    /// such as a file arriving by config sync (#262).
    config_watch: crate::config_sync::ConfigWatch,
    /// The click a user mouse binding is running for (#259), set only for
    /// the duration of that dispatch. Position-carrying commands read it;
    /// `None` everywhere else, so a keyboard invocation of the same command
    /// can never act on a stale click.
    last_mouse_pos: Option<(u16, u16)>,
    /// Where the mouse pointer last was, for re-deciding its shape after a
    /// redraw that moved things under it with no mouse event (`Ctrl+J`).
    pointer_pos: Option<(u16, u16)>,
    /// The tab a tab-strip mouse binding was clicked on (#1427), set only
    /// for that dispatch and taken by `run_command` as it starts, so only
    /// the directly bound command sees it: a command it runs in turn (an
    /// aborted rebase closing its tab, a replayed macro) acts on the active
    /// tab as it would from the keyboard.
    tab_click_target: Option<usize>,
    /// User snippets from `~/.config/croft/snippets.json`. Typing a snippet's
    /// prefix and pressing Tab expands it with tab-stop navigation.
    snippets: crate::snippets::SnippetSet,
    /// VS Code `editor.formatOnSave`: when true, `Cmd+S` first asks the language
    /// server to format the buffer, then writes once the reply lands. Loaded
    /// from prefs at startup, toggled from the palette / `Cmd+K F`.
    format_on_save: bool,
    code_actions_on_save: crate::prefs::CodeActionsOnSave,
    /// The formatter the settings name for every file and per language
    /// (VS Code's `editor.defaultFormatter`, #1499). Format on save skips a
    /// file whose named formatter croft does not run.
    default_formatter: Option<String>,
    language_formatters: std::collections::BTreeMap<String, String>,
    /// Named formatters whose skipped save has been explained once this
    /// session (#1499); later saves say only "Saved".
    foreign_formatters_noted: std::collections::BTreeSet<String>,
    /// Per-language overrides (#1440), VS Code's `"[python]": { … }`, keyed
    /// by VS Code's language id. Read through the `*_for` helpers, which
    /// fall back to the global setting.
    language_prefs: std::collections::BTreeMap<String, crate::prefs::LanguagePrefs>,
    /// VS Code `terminal.integrated.copyOnSelection`: a finished terminal
    /// mouse selection lands on the clipboard without an explicit Cmd+C.
    /// Loaded from prefs at startup, toggled in the Settings hub.
    copy_on_select: bool,
    /// `multi_cursor_persist`: keep every caret through arrows, Home/End,
    /// word-wise moves and Enter rather than collapsing on the first move.
    /// Loaded from prefs at startup, toggled in the Settings hub.
    multi_cursor_persist: bool,
    /// The project's `files_exclude` globs (#1345), as last applied to the
    /// Explorer, so a settings reload re-lists the tree only on a change.
    files_exclude: Vec<String>,
    /// The `files_associations` in effect (#1574), to tell a change.
    files_associations: std::collections::BTreeMap<String, String>,
    /// The workspace roots `files_associations` were installed for, so a
    /// root added, removed or replaced gets them or loses them (#1574).
    files_associations_roots: Vec<PathBuf>,
    /// The `files_encoding` default (#1432) as last applied, for a folder
    /// added to the workspace later.
    files_encoding: Option<crate::file_encoding::Charset>,
    /// Preformatted fallback label so rendering a Python status item never
    /// stats a file.
    python_interpreter_status: String,
    /// Per-root preformatted status-bar labels for multi-root workspaces (#1373).
    python_interpreter_statuses: std::collections::HashMap<PathBuf, String>,
    /// Discovered/selected Python interpreters cached per workspace root (#1373).
    pub(super) python_interpreters_by_root:
        std::collections::HashMap<PathBuf, Vec<crate::python_env::PythonInterpreter>>,
    /// Off-UI-thread Python interpreter discovery, one job per workspace
    /// folder (#1373).
    python_interpreter_jobs: std::collections::HashMap<
        PathBuf,
        crate::jobs::Job<Vec<crate::python_env::PythonInterpreter>>,
    >,
    /// User-level `python_interpreter` setting as last applied (#1373).
    python_interpreter_setting: Option<String>,
    /// Interpreter paths backing the open `ListPurpose::PythonInterpreter` picker.
    pending_python_interpreters: Vec<PathBuf>,
    /// The workspace folder that picker, or the path prompt it opened, chooses
    /// for: the focused file can change while it is up.
    python_picker_root: Option<PathBuf>,
    /// Folders whose saved interpreter and status label wait for the first
    /// frame, since reading them touches the disk.
    python_roots_deferred: Vec<PathBuf>,
    /// The interpreter each notebook's workspace had when its kernel started.
    /// Once it has another, a restart starts the notebook a new session.
    kernel_pythons: std::collections::HashMap<PathBuf, Option<PathBuf>>,
    /// The kernel picked for a notebook by path, and the Python it was found
    /// with: another one can have a different kernel of that name.
    picked_kernels: std::collections::HashMap<PathBuf, (String, PathBuf)>,
    /// Tailspin highlighting in rendered log views (#466): the inverse of
    /// the `disable_log_highlight` preference. Pushed into `log_view`'s
    /// default for views opened later and into every open view on toggle.
    log_highlight: bool,
    /// Built-in secret redaction rules are in the trigger set (#360).
    /// Settings "Terminal: Redact Secrets"; stored inverted in config.json
    /// as `disable_secret_redaction` so the default is on.
    secret_redaction: bool,
    /// "Terminal: Reveal Redacted Secrets": masks paint as their real text
    /// until this instant, then mask again on the next frame.
    redaction_reveal_until: Option<std::time::Instant>,
    /// VS Code's `files.autoSave: afterDelay`: dirty buffers write
    /// themselves to disk once the delay elapses after the last edit.
    auto_save: bool,
    /// VS Code's `files.autoSave: onFocusChange`: a dirty buffer writes
    /// itself the moment it loses focus. Independent of `auto_save`.
    pub auto_save_on_focus_change: bool,
    /// The focus signature (pane, group, active path) seen by the last
    /// auto-save tick. A change means something lost focus, which is the
    /// only trigger `onFocusChange` fires on. `None` until the first tick
    /// so opening croft never writes anything on its own.
    last_focus_signature: Option<(usize, usize, Option<PathBuf>)>,
    /// Latch set while a save is waiting on a format reply. `drain_lsp_format`
    /// consumes it to write the (now formatted) buffer to disk.
    save_after_format: Option<PathBuf>,
    /// Specific tab instance (`Editor::buffer_id`) that `save_after_format`
    /// targets, so formatting a dirty inactive split never reads or writes a
    /// clean copy of the same file in another split (#1089). `None` falls back
    /// to path lookup.
    save_after_format_buffer: Option<u64>,
    /// True when `save_after_format` was armed by focus-change auto-save rather
    /// than an explicit Cmd+S, so completing it uses auto-save semantics
    /// (#1089, #1455).
    save_after_format_auto: bool,
    /// Additional dirty tabs (buffer, path, automatic) waiting for source
    /// actions and formatting before a focus save or Save All.
    auto_format_save_queue: std::collections::VecDeque<(u64, PathBuf, bool)>,
    /// The project's Prettier formatting the target tab (#1255), whose
    /// reply completes a deferred save like an LSP format reply does.
    prettier_job: Option<crate::prettier::Job>,
    /// Specific tab instance (`Editor::buffer_id`) that `prettier_job` was
    /// started for (#1089).
    prettier_job_buffer: Option<u64>,

    /// When a format-on-save stops waiting on its formatter and writes the
    /// file unformatted (#1491). Set with `save_after_format`.
    format_save_deadline: Option<std::time::Instant>,
    /// The TIMELINE lookup for the active file, while it runs, tagged with
    /// the file and canonical target it describes. Starting another drops it,
    /// so an older list can never replace a newer one (#2575, #983).
    timeline_fetch: Option<crate::jobs::Job<explorer::TimelineFetched>>,
    /// CodeQL's CLI, its running jobs and queue, and what they last reported
    /// (see [`codeql::CodeqlJobs`]); the view is [`Self::codeql`].
    codeql_jobs: codeql::CodeqlJobs,
    /// The file the TIMELINE has been fetched (or is being fetched) for, so the
    /// fetch fires exactly once per active-file change.
    timeline_fetched: Option<PathBuf>,
    /// Canonical target of the currently displayed TIMELINE rows, published
    /// only when a fetch lands so retargeting a symlink cannot bind stale rows
    /// to a new target (#983).
    timeline_target: Option<PathBuf>,
    /// When and for which folder the subfolder-repo scan behind the
    /// Source Control empty state last ran (#1227); rescanned at most
    /// every couple of seconds while that card shows.
    nested_repo_scan: Option<(PathBuf, std::time::Instant)>,
    /// Off-thread per-line git blame for the active editor (GitLens-style
    /// inline annotation). Tagged with a monotonic generation so an older slow
    /// fetch cannot overwrite a newer one (#1079).
    blame_rx: std::sync::mpsc::Receiver<(u64, PathBuf, crate::git::Blame)>,
    blame_tx: std::sync::mpsc::Sender<(u64, PathBuf, crate::git::Blame)>,
    /// Monotonic generation for in-flight blame fetches.
    blame_gen: u64,
    /// Generation of the single currently running blame thread, if any, so
    /// slow repos never pile up overlapping `git blame` processes (#1079).
    blame_in_flight: Option<u64>,
    /// Set when another blame refresh was requested while `blame_in_flight`
    /// was running; drained into one fresh fetch once the active job finishes.
    blame_refetch_queued: bool,
    /// The file blame has been fetched (or is in flight) for; reset to `None`
    /// on HEAD move, save, or external reload so line alignment refreshes.
    blame_fetched: Option<PathBuf>,
    /// The active editor's `edit_seq` when blame was last fetched for
    /// `blame_fetched`, so edits trigger a debounced `--contents -` refresh.
    blame_fetched_seq: Option<u64>,
    /// The commit whose card the pointer, resting on the inline blame, asked
    /// for (#1556), and where `git log` sends it. Kept once the card shows,
    /// so the card stays while the pointer moves along the annotation.
    blame_hover: Option<(String, std::sync::mpsc::Receiver<Result<String, String>>)>,
    /// Off-thread HEAD and index reads shared by the open tabs.
    git_gutter_rx: std::sync::mpsc::Receiver<scm::GutterReply>,
    /// Sender paired with [`Self::git_gutter_rx`].
    git_gutter_tx: std::sync::mpsc::Sender<scm::GutterReply>,
    /// Identity of the most recently dispatched gutter batch.
    git_gutter_gen: u64,
    /// Outstanding gutter reads. A stale read stays registered with
    /// `None` until it returns so another sweep cannot duplicate it.
    git_gutter_in_flight: std::collections::HashMap<(PathBuf, &'static str), Option<u64>>,
    /// The network git operation in flight (push, pull, fetch, clone...),
    /// named for the status line, the folder whose repository Source
    /// Control showed when it started, and where its finisher arrives. One
    /// that lands once another repository is shown (a workspace switch, or
    /// another folder's) leaves the line under the commit box alone (#2901).
    git_net_job: Option<(String, PathBuf, std::sync::mpsc::Receiver<GitNetDone>)>,
    /// Only the live, private terminal can yield its input to a signing worker.
    git_signing: Option<crate::git::signing::Terminal>,
    /// A read-only git view being computed off the UI thread (a TIMELINE
    /// commit diff, a COMMITS patch): a large repo's `git show` or rename
    /// walk froze the editor when run inline. A newer click replaces it.
    git_view_job: Option<std::sync::mpsc::Receiver<GitNetDone>>,
    /// A *Git: … Changes* command waiting on its read of the repository's
    /// changes (#871). A newer one replaces it.
    git_file_lookup: Option<scm::GitFileLookup>,
    /// *Git: … Changes* commands run while one was reading, each with its
    /// open file and folder, waiting their turn in order (#871).
    git_file_queue: std::collections::VecDeque<(scm::GitFileCommand, PathBuf, PathBuf)>,
    /// The `vim_mode` pref as last applied (#1286). A settings reload
    /// changes the live mode only when the pref itself changed, so an
    /// unrelated edit to config.json does not reset the mode in use.
    vim_mode_pref: bool,
    /// User pref: show the current-line inline blame annotation (default on).
    inline_blame_enabled: bool,
    /// The provenance lens (#349): who typed each line, in the gutter and
    /// the blame annotation. Session-only for now; the persisted half of
    /// #349 (the map beside local history) is a later slice. Pushed onto
    /// every editor in every group by `sync_focus_flags`, since the gutter
    /// bar paints in every pane, not only the focused one.
    provenance_overlay: bool,
    /// Indentation guides (#129), VS Code `editor.guides.indentation`: on by
    /// default, copied to every open tab by `apply_view_prefs`.
    indent_guides_enabled: bool,
    /// Home walks back one wrapped row per press (`home_walks_wrapped_rows`).
    home_walks_rows: bool,
    /// Global soft-wrap default, before language and tab overrides.
    word_wrap: crate::prefs::WordWrap,
    /// Bracket-pair colorization (#131): on by default, copied to every
    /// open tab by `apply_view_prefs` like the indent guides.
    bracket_colors_enabled: bool,
    /// Whitespace rendering mode (#133), copied to every open tab (under each
    /// tab's language override) by `apply_view_prefs`;
    /// "selection" by default, the palette command cycles it.
    whitespace_mode: crate::widgets::editor::WhitespaceMode,
    /// Ruler columns (#1524) from the `rulers` setting, copied to every open
    /// tab by `apply_view_prefs` like `whitespace_mode`.
    rulers: Vec<u16>,
    /// Gutter line numbers (#1576): on, relative, interval or off.
    line_numbers: crate::widgets::editor::LineNumbers,
    /// Default ignore-whitespace mode applied to newly opened diffs (#258).
    diff_ws_default: crate::widgets::diff::DiffWhitespace,
    /// Debugger inline values (#135): on by default; rebuilt on every
    /// `InspectionUpdated`, cleared wherever the stop arrow clears.
    inline_values_enabled: bool,
    /// Save unsaved editors before every debug or run launch (#1400), so
    /// the debuggee runs the text its breakpoints were set against. Off
    /// only by `disable_save_before_debug` (`debug.saveBeforeStart: none`).
    save_before_debug: bool,
    /// Open Go to File / Quick Open picks in the preview slot (#1010). Off by
    /// default so Quick Open pins each picked file, matching VS Code's
    /// `workbench.editor.enablePreviewFromQuickOpen`.
    quick_open_preview: bool,
    /// Auto-closing pairs (#121), persisted; synced onto the active editor
    /// beside the blame flag.
    auto_close_pairs: bool,
    /// Re-indent a multi-line paste under the caret line (#1218), on unless
    /// `disable_paste_reindent` is set.
    paste_reindent: bool,
    /// The global on-save clean-ups (#1657), handed to each editor as it
    /// saves. A per-language override or `.editorconfig` property still wins
    /// for its file.
    save_cleanup: crate::widgets::editor::SaveCleanup,
    /// Global indentation defaults (`tab_size`, `insert_spaces`,
    /// `detect_indentation`, #1553), copied onto editors (with each tab's
    /// language override) by `apply_view_prefs`.
    indent_prefs: crate::widgets::editor::IndentPrefs,
    /// LSP inlay hints (inline type / parameter annotations), on by default
    /// like VS Code's `editor.inlayHints.enabled`; toggled from the palette
    /// and persisted as `disable_inlay_hints` in config.json.
    inlay_hints_enabled: bool,
    /// Local-history root (`~/.config/croft/history`), cached so tests can
    /// redirect snapshots to a tempdir.
    history_root: PathBuf,
    /// The snapshot currently shown in a local-history diff, `(live file,
    /// snapshot millis, snapshot contents)`, so "Local History: Restore
    /// Snapshot" can write it back and carry its seats (#349). Cleared when a
    /// non-snapshot diff opens.
    history_restore: Option<(PathBuf, u64, Vec<u8>)>,
    /// Who typed each line of the snapshot in `history_restore`, read with it.
    history_restore_seats: crate::provenance::Provenance,
    /// Canonical target path resolved when `history_restore` was armed so
    /// retargeting a symlink before restoring refuses to overwrite the new
    /// target (#983).
    history_restore_target: Option<PathBuf>,
    /// Completed off-thread history recordings, drained to refresh the
    /// TIMELINE once the snapshot actually exists on disk.
    history_done_rx: std::sync::mpsc::Receiver<PathBuf>,
    history_done_tx: std::sync::mpsc::Sender<PathBuf>,
    /// The whole-project check in flight, if one is (#256, #1105). While it
    /// runs, an explicit invocation says so rather than stacking compilers and
    /// saves coalesce via `project_check_auto_due` into one follow-up run; one
    /// whose thread crashed is no longer running (#2562).
    project_check: Option<crate::jobs::Job<ProjectCheckDone>>,
    /// Whether the in-flight check should announce its outcome on the status
    /// line: true for explicit `Problems: Check Whole Project` asks (including
    /// when asked while an automatic run is already in flight), false for
    /// background auto-runs (#1105).
    project_check_announce: bool,
    /// When the next debounced automatic whole-project check may start
    /// (#1105): armed at workspace open (its thread then looks for a
    /// `tsconfig.json`) and on saving a TypeScript/JavaScript/JSON file under
    /// the root. Multiple saves before firing — or while a check is already
    /// running — coalesce into one follow-up run.
    project_check_auto_due: Option<std::time::Instant>,
    /// Whether the current workspace exceeded `project_check_auto_limit` under
    /// `auto` mode (#1105), so later saves do not re-walk a huge tree until
    /// the workspace changes or the mode leaves `auto`.
    project_check_auto_too_large: bool,
    /// File-count cap for unasked `auto` runs (normally
    /// [`Self::PROJECT_CHECK_AUTO_MAX_FILES`]; overridable in tests).
    project_check_auto_limit: usize,
    /// How many rows the last sweep produced (#256), counted before its
    /// items join a store shared with every other producer.
    project_check_rows: usize,
    /// The last explicit non-TypeScript results. A background TypeScript
    /// refresh replaces its own rows without clearing these.
    project_check_extra: Vec<crate::build_matchers::BuildDiag>,
    /// Whether the sweep may run unasked (#256): `auto`, `on` or `off`.
    /// Only an explicit user setting enables automatic execution.
    problems_project_scope: String,
    /// Optional compiler column override (`build_column_unit`).
    /// Without it, infer the compiler from the finished command.
    build_column_unit: Option<crate::build_matchers::ColumnUnit>,
    /// The PROBLEMS entry Go to Next/Previous Problem last opened, as (its
    /// file, line, column, place in the walked list) plus where that left
    /// the caret (row, column). Repeating the command from that caret steps
    /// from this entry, not from the caret: an entry past its line's end
    /// leaves the caret clamped short of it, which compared as still ahead
    /// and was picked again, and entries sharing a position were skipped.
    last_problem_jump: Option<(PathBuf, u32, u32, usize, usize, usize)>,
    /// Signals that this workspace is too large for `auto` to run the sweep
    /// unasked (#256). Sent from the sweep's worker, since deciding it is a
    /// whole-workspace walk.
    project_hint_rx: std::sync::mpsc::Receiver<()>,
    project_hint_tx: std::sync::mpsc::Sender<()>,
    /// One hint per session, not per run: repeating it every sweep would
    /// train the user to ignore the status line.
    project_check_hinted: bool,
    /// Replies from the background test-source locator (the workspace grep is
    /// too slow for the render thread): the root the search ran under, the
    /// test name, and the hit. A reply from before a re-root is dropped.
    #[allow(clippy::type_complexity)]
    test_jump_rx: std::sync::mpsc::Receiver<(PathBuf, String, Option<(PathBuf, u32)>)>,
    #[allow(clippy::type_complexity)]
    test_jump_tx: std::sync::mpsc::Sender<(PathBuf, String, Option<(PathBuf, u32)>)>,
    /// The DEPENDENCIES lookup for the current root, while it runs. A
    /// re-root replaces it, so a slower lookup for the folder just left can
    /// never land in the new folder's list (#2573).
    deps_fetch: Option<crate::jobs::Job<Vec<Dependency>>>,
    /// The workspace root DEPENDENCIES was detected/fetched for, so detection
    /// and the fetch fire once per root (re-fired by Make Root / re-root or
    /// manifest changes, #1074).
    deps_fetched: Option<PathBuf>,
    /// Debounced deadline to refresh DEPENDENCIES after external manifest or
    /// lockfile writes on disk (#1074).
    deps_refresh_at: Option<std::time::Instant>,
    /// True when a manifest/lockfile refresh arrived while `deps_fetch` was
    /// already running for the current root, so one fresh lookup runs after
    /// the in-flight process finishes instead of stacking concurrent jobs (#1074).
    deps_refetch_queued: bool,
    /// Push-to-talk voice input (Termux OSK mic): the live session, whose
    /// result `drain_voice` reads and which a second mic tap cancels.
    voice_handle: Option<crate::voice::VoiceHandle>,
    /// Set when a mic tap cancels a live session, so the resulting empty result
    /// is reported as "canceled" rather than "no speech detected", and a
    /// transcript is dropped rather than typed.
    voice_canceling: bool,
    /// A finished session's transcript, held from the drain that received it
    /// to the next one so the input queued in between is read first: a mic tap
    /// among it cancels the transcript. `voice_handle` stays set meanwhile, so
    /// that tap counts as a cancel rather than a new session.
    voice_ready: Option<String>,
    pub editor: EditorTabs,
    /// The editor group layout tree. `editor` (above) is ALWAYS the active
    /// (focused) group, hoisted out of the tree's single active leaf, so the
    /// 430-odd `self.editor` call sites keep operating on whichever group has
    /// focus. The tree holds every OTHER group plus the spatial split
    /// structure; a single unsplit leaf is the just-launched state. Splitting,
    /// moving focus, and collapsing all go through [`editor_layout`].
    pub editor_layout: editor_layout::EditorLayout,
    /// One-shot latch armed when a save is refused because the file changed
    /// on disk. The next `save()` overwrites anyway, giving the user a
    /// "press Cmd+S again to overwrite" escape hatch without a modal.
    force_save_armed: bool,
    /// One-shot latch armed when a save failed for want of permission
    /// (#1379): the next Cmd+S of that file saves it with sudo instead.
    sudo_save_armed: Option<PathBuf>,
    /// Saves handed to `sudo tee` in a terminal pane (#1379): each file and
    /// the bytes it should end up holding, settled once it holds them.
    pending_sudo_saves: Vec<(PathBuf, Vec<u8>, Option<i32>)>,
    pub terminals: Vec<PtyTerminal>,
    pub active_terminal: usize,
    perf: PerfHud,
    /// Developer: Toggle Screencast Mode: the keys pressed, shown on screen
    /// for a recording. Off at every launch, as VS Code's is.
    screencast: Screencast,
    /// The workspace's root-folder set (#143). One entry today; the
    /// multi-root slices grow it. Read the primary via `workspace_root()`.
    roots: crate::workspace::WorkspaceRoots,
    sidebar_view: SidebarView,
    sidebar_areas: SidebarAreas,
    /// Active IDE color theme. Drives every explicit-background surface
    /// (baked icon PNGs, editor image/sheet/diff canvases, the `SetColors`
    /// session fill); `Color::Reset` surfaces follow the session bg for free.
    /// Toggled from the activity-bar gear menu; persisted via `crate::prefs`.
    theme: crate::theme::Theme,
    /// The theme active when the Color Theme picker opened (#1036), so live
    /// preview can revert to it on Esc, click outside, or losing window focus.
    theme_preview_origin: Option<crate::theme::Theme>,
    focus: Pane,
    show_tree: bool,
    show_terminal: bool,
    /// `Ctrl+Shift+J` maximizes the terminal pane: the editor / welcome
    /// collapses to zero height and the terminal fills the entire right
    /// column next to the Explorer. Pressing the chord again, or hiding
    /// the terminal entirely with `Ctrl+J`, clears the flag.
    terminal_maximized: bool,
    /// Layout (Customize Layout popup): whether the left activity bar is
    /// shown. Persisted via `crate::prefs`.
    activity_bar_visible: bool,
    /// Layout: whether the bottom status bar is shown. Persisted.
    status_bar_visible: bool,
    /// Layout: which edge the primary side bar (+ activity bar) docks to.
    /// Persisted.
    side_bar_position: SideBarPosition,
    /// Layout: whether the secondary side bar (the active file's Outline) is
    /// shown, on the edge opposite the primary side bar (⌥⌘B). Persisted.
    secondary_side_bar_visible: bool,
    /// Layout: horizontal span/alignment of the bottom panel. Persisted.
    panel_alignment: PanelAlignment,
    /// Layout: where the quick input (command palette / Go to File) anchors.
    /// Persisted.
    quick_input_position: QuickInputPosition,
    /// View: Toggle Centered Layout (#1585), persisted: the editor keeps
    /// `centered_layout_width` columns in the middle of its column.
    centered_layout: bool,
    /// Zen Mode starts centred (`zen_center_layout`, persisted, on by
    /// default), as VS Code's `zenMode.centerLayout`.
    zen_center_layout: bool,
    /// Whether this Zen session is centred: `zen_center_layout` on entry,
    /// until Toggle Centered Layout turns it off.
    zen_centered: bool,
    /// The centred editor's width in columns (#1585).
    centered_layout_width: u16,
    /// `layout.hide_terminal_on_start` (#2951), read once at launch. Kept
    /// only so saving the Customize Layout prefs writes it back unchanged.
    hide_terminal_on_start: bool,
    /// When the last Esc in Zen Mode that did nothing else landed: a
    /// second such Esc inside [`ZEN_ESC_WINDOW`] leaves Zen (#1585).
    zen_esc_at: Option<std::time::Instant>,
    /// Until when the "how to leave Zen" hint shows (#1585). Zen hides the
    /// status bar, so the hint draws on its own.
    zen_hint_until: Option<std::time::Instant>,
    /// Auto-hide the sidebar when focus moves to the editor or a terminal
    /// (#260, `sidebar_auto_hide`). Off by default. The sidebar comes back
    /// on any deliberate sidebar action — Cmd+B, an activity-bar icon, or a
    /// sidebar-targeting command like reveal-in-explorer.
    sidebar_auto_hide: bool,
    /// Set while a focus move is happening for a reason other than the user
    /// asking for it (async results, launch, sidebar-internal activation).
    sidebar_auto_hide_suspended: bool,
    /// One-shot exemption: the next auto-hide collapse is skipped and the
    /// flag consumed. Cmd+B reveals the sidebar WITHOUT moving focus, so a
    /// sticky flag would stay set (focus never lands on the tree to clear
    /// it) and silently disable auto-hide for the rest of the session.
    /// Consuming it on the next attempt keeps the reveal usable while
    /// guaranteeing the feature re-arms itself.
    sidebar_pinned_open: bool,
    /// Grace delay between focus leaving the sidebar and auto-hide collapsing
    /// it (#302), so a click passing through the panel does not take it away
    /// under the pointer.
    sidebar_dwell: SidebarDwell,
    /// Zen Mode (hides the activity bar, both side bars, the panel and the
    /// status bar): the chrome it hid, to restore when it ends. Zen is on
    /// exactly while this is `Some` (`zen_mode()`), so the two cannot
    /// disagree.
    pre_zen: Option<PreZenLayout>,
    /// Hit-test rects for the top-right layout-control icons.
    layout_icon_areas: LayoutIconAreas,
    status: String,
    /// Orange status-bar badge shown for the whole session when this is a
    /// remote (SSH) croft not running under dtach, so it can't survive a
    /// transport drop. Set once at startup; rendered separately from `status`
    /// so transient messages never clobber it. `None` otherwise.
    persistence_warning: Option<&'static str>,
    quit: bool,
    drop_to_local: bool,
    /// Session origin and launcher-exported capabilities (remote SSH, relay
    /// key, persistent wrapper, update-check flags), resolved once at startup.
    session: HostSession,
    context_menu: Option<ContextMenu>,
    /// Editor identity `(active_group_dfs, active_tab_index, active_path)`
    /// captured when an editor-scoped `context_menu` (text/gutter right-click,
    /// location picker, call hierarchy, breadcrumb, or CodeLens menu) opened
    /// (#1025). If the active editor moves, the menu is automatically
    /// dismissed rather than lingering over or acting on a different buffer.
    context_menu_editor_owner: Option<(usize, usize, Option<PathBuf>)>,
    /// The type-to-filter state of an open breadcrumb picker: the typed text
    /// and the picker's full, unfiltered rows. Reset whenever a picker opens
    /// (`show_crumb_picker`) and read only while `context_menu.crumb` is set.
    crumb_filter: (String, Vec<MenuEntry>),
    prompt: Option<Prompt>,
    fs_watch: FsWatch,
    /// One extra watcher per SECONDARY workspace root (#147), sharing the
    /// primary's watch-cap budget. The primary `fs_watch` also owns the
    /// adaptive poll (its dir-mtime snapshot walks the whole tree, all
    /// roots included) and the open-file stats; extras are event-only.
    fs_watch_extra: Vec<FsWatch>,
    /// One git worker per SECONDARY workspace root (#149), keyed by the
    /// root path. `git` stays the primary's worker. Each discovers its
    /// own repo toplevel; replies are root-scoped by construction.
    git_extra: Vec<(PathBuf, GitWorker)>,
    /// The workspace root whose repository the Source Control panel and
    /// the status line follow: the root owning the focused editor's
    /// file, falling back to the primary. Recomputed each drain tick; a
    /// change re-seeds the panel from that worker and re-requests its
    /// change list.
    active_scm_root: PathBuf,
    /// A repositories-overview click pins the panel to that folder's repo
    /// (#161); the pin clears when the FOCUS-derived folder changes, so
    /// the panel resumes following the file the user works in.
    scm_pin: Option<PathBuf>,
    /// The last focus-derived folder, for detecting the change that
    /// releases `scm_pin`.
    scm_follow_root: PathBuf,
    /// The workspace root the Testing panel and worker are bound to —
    /// follows the focused file's folder like the SCM surfaces (#151).
    active_test_root: PathBuf,
    /// The last `followed_test_root` answer and the workspace folder and
    /// focused file it was for (#1520).
    test_root_follow: Option<((PathBuf, Option<PathBuf>), PathBuf)>,
    /// The folder and focused file a `poll_test_root_rebind` thread is
    /// resolving the Testing folder for, and where its answer arrives. With
    /// the CodeQL runner added, the answer walks the workspace four folders
    /// deep, seconds in a home folder (#1973), so it never runs on the UI
    /// thread.
    test_root_pending: Option<PendingTestRoot>,
    /// Incoming root or additional folders (#3121). Esc forgets the job
    /// and its completion without waiting on a blocked filesystem call.
    workspace_loader: workspace_load::Loader,
    workspace_load: Option<workspace_load::WorkspaceLoad>,
    lane_launches: Vec<agents_collab::LaneLaunch>,
    /// Opened explicitly, never inferred by scanning a folder (#1425).
    workspace_file: Option<PathBuf>,
    /// Per-workspace-root last-seen HEAD oid, for gutter-baseline and
    /// commit-graph invalidation per repository (#149).
    git_head_oids: std::collections::BTreeMap<PathBuf, Option<String>>,
    git: GitWorker,
    cursor_blink: CursorBlink,
    /// Overwrite (Replace) mode, toggled by the Insert key. One switch for the
    /// whole app, as in VS Code: it follows you from tab to tab.
    overwrite_mode: bool,
    /// Whether the terminal's caret was last set to the overwrite block, so
    /// the style escape is sent only when the wanted shape changes.
    /// The caret style last sent to the terminal: (block, blinking).
    caret_style_sent: (bool, bool),
    editor_click: ClickTracker,
    tree_click: ClickTracker,
    /// After previewing a file, plain Up/Down follows the selection until
    /// focus leaves the Explorer. A fresh tree stays navigation-only (#1000).
    explorer_preview_on_move: bool,
    terminal_click: ClickTracker,
    /// Modified clicks, so `ctrl+double_click` and friends can be recognised
    /// without arming the unmodified trackers above (see the type's docs).
    /// One tracker, not one per region: it is only ever read by the binding
    /// dispatch, and a double needs both clicks at the same cell, so two
    /// regions cannot be confused for one another.
    modified_click: ModifiedClickTracker,
    /// Double-click tracking for PORTS rows: a second click on the same row
    /// opens that port, the same as pressing Enter on it.
    ports_click: ClickTracker,
    /// The drag a left press started (splitter, scrollbar, minimap,
    /// breakpoint lane, scrubber, Explorer drag, editor line/tab drag,
    /// terminal pane reorder, forwarded terminal press, or terminal
    /// drag-selection with edge auto-scroll), until its release. One value,
    /// so two cannot be under way at once; a new press replaces it (#2859).
    gesture: Option<Gesture>,
    /// The secondary side bar's own view of the Outline (scroll and hit
    /// rects), swapped into `outline` around that bar's render and mouse
    /// handling so the two hosts scroll and click independently (#1326).
    secondary_outline: crate::widgets::outline::OutlineView,
    welcome: WelcomeState,
    /// One-shot background refresh of the remote extension index. Polled in the
    /// main loop; rebuilds the Extensions panel once if the verified cache
    /// changed. `None` once consumed (or on a disarmed build, immediately).
    ext_index_refresh: Option<std::sync::mpsc::Receiver<bool>>,
    /// True when the in-flight refresh was triggered by the user (the ⟳ button),
    /// so its completion reports a status line; the silent startup refresh
    /// doesn't, to avoid clobbering more useful startup messages.
    ext_index_manual_refresh: bool,
    /// Extensions being added or updated from the signed index: a download each, off the
    /// main loop (#3095).
    ext_adds: Vec<commands::ExtensionAdd>,
    /// Why the last add or update of an extension failed, and the ones with a
    /// newer version on offer: the lines their rows show.
    ext_failures: std::collections::BTreeMap<String, String>,
    ext_updates: std::collections::BTreeMap<String, String>,
    /// The extension programs that are running, and what they are being asked
    /// (#3095).
    ext_programs: crate::ext_host::Programs,
    table_asks: Vec<ext_tables::TableAsk>,
    /// The unsaved cells of an extension's tables that croft last ended with,
    /// until those are open again.
    unopened_tables: Vec<ext_tables::UnopenedTables>,
    /// The extensions offered for a file only they can show. Each is once.
    offered_viewers: std::collections::BTreeSet<&'static str>,
    /// Channel to the background search worker. Each keystroke or toggle
    /// flip pushes a `(query, opts)` request here; the worker debounces
    /// and runs `search_workspace` off the UI thread.
    search_query_tx: std::sync::mpsc::Sender<crate::search::SearchRequest>,
    search_refresh: search_refresh::SearchRefresh,
    /// Results coming back from the search worker: `(query, hits)`. The
    /// query is echoed so we can drop stale results when the user has
    /// typed past the query that produced them.
    search_results_rx: std::sync::mpsc::Receiver<crate::search::SearchEvent>,
    /// Pixel size of one terminal cell, captured in `init_graphics`.
    /// Required to bake OSC-1337 images at exact viewport pixel size so
    /// iTerm draws them with no stretching or letterboxing.
    cell_pixel: Option<(u32, u32)>,
    /// The activity-bar icons and panel illustrations `init_graphics` is
    /// baking off the UI thread (#1973); `None` once they are up.
    chrome_bake: Option<std::sync::mpsc::Receiver<(ChromeBakeInput, ChromeImages)>>,
    /// What the activity-bar icons and panel illustrations on screen were
    /// baked for; `None` while none are up.
    chrome_shown: Option<ChromeBakeInput>,
    /// The bake asked for while `chrome_bake` was still running: it runs
    /// when that one lands, in its place.
    chrome_bake_next: Option<ChromeBakeInput>,
    /// The welcome wordmark being baked off the UI thread (#1973), and what
    /// for; `None` once it is up.
    welcome_bake: Option<(WelcomeBakeKey, std::sync::mpsc::Receiver<Option<String>>)>,
    /// Last wheel step applied to a PDF preview (when, in which direction,
    /// and on which document), so a momentum flick's same-direction burst
    /// coalesces instead of queueing one blocking rasteriser run per event.
    /// Keyed by document: switching to another PDF starts fresh - a reader's
    /// first gesture there is not a repeat.
    last_pdf_wheel: Option<(std::time::Instant, i32, Option<PathBuf>)>,
    /// The activity-bar count badges, indexed by [`ActivityIcon`] (VS Code's
    /// `activityBarBadge`): unsaved files on the Explorer, Source Control
    /// changes, forwarded ports on Remote and failed tests on Testing (see
    /// [`ActivityIcon::badge`]). Kept current by `refresh_activity_badges`.
    activity_badges: [CountBadge; ActivityIcon::ALL.len()],
    /// Problem count the cached `overlays.problems_badge` circle was built for;
    /// gates the per-frame rebuild in `refresh_problems_badge`.
    problems_badge_count: usize,
    /// Anchor cell (top-left) where the PROBLEMS-tab circle badge should be
    /// emitted this frame, recorded by `paint_panel_tabs` in images mode. `None`
    /// when the panel strip isn't drawn or the count is zero; the post-frame
    /// `flush_problems_badge_overlay` clears the image when it's `None`.
    problems_badge_cell: Option<(u16, u16)>,
    /// Which inline-image protocol the host terminal speaks, resolved once at
    /// startup (env-fixed). Drives the [`crate::iterm2_inline::build_inline_image`]
    /// dispatch (iTerm2 OSC-1337 vs Kitty graphics) and the Kitty-only
    /// delete-all eviction on the clear chain.
    inline_protocol: crate::iterm2_inline::InlineImageProtocol,
    /// Set once by the runtime DA1 probe (`run`) when the host terminal lacks an
    /// env-advertised protocol (iTerm2/Kitty) but answers DA1 with sixel
    /// support. `init_graphics` promotes `inline_protocol` to `Sixel` when this
    /// is true, and preserves it across the theme-switch re-detect that would
    /// otherwise reset to `None` (sixel has no env signal to re-derive from).
    sixel_supported: bool,
    /// The host terminal draws the pointer shapes croft asks for (OSC 22,
    /// answered `1` to the launch probe). Off until it says so.
    pointer_shapes: bool,
    /// The `pointer_shape_names` setting: which names the shapes go by.
    pointer_shape_names: crate::pointer_shape::PointerShapeNames,
    /// The shape last requested of the terminal, so one is sent only when it
    /// changes.
    pointer_shape: crate::pointer_shape::PointerShape,
    /// One-shot: a WINCH arrived, so the next frame must wipe and repaint every
    /// cell on EVERY protocol. A dtach reattach fires WINCH (`-r winch`) against
    /// a blank physical screen while ratatui's buffer still says everything is
    /// painted, so the diff alone emits nothing; the Kitty path skips the
    /// image-eviction wipe (the typing-blink fix), so resize owns its own.
    resize_repaint_needed: bool,
    /// The editor minimap's side, raster, text strip and hit rect
    /// (see [`inline_images::MinimapState`]).
    minimap: inline_images::MinimapState,
    /// Which pictures a pop-up was drawn over this frame (#2663).
    picture_cover: popups::PictureCover,
    /// What each small chrome image (the PROBLEMS badge, Run and Debug
    /// icon, sidebar illustrations) was last sent over, keyed by overlay,
    /// for [`App::chrome_image_due`]. Keys not checked in a frame (the image
    /// was hidden) are dropped.
    chrome_sent: std::collections::HashMap<&'static str, u64>,
    chrome_seen: std::collections::HashSet<&'static str>,
    /// Clipboard read entrypoint. Production uses the host clipboard; tests
    /// can swap in a deterministic reader for Cmd+V routing assertions.
    clipboard_reader: fn() -> Option<String>,
    remote_launch: Option<RemoteLaunch>,
    pending_remote_launch_host: Option<String>,
    pending_remote_launch_path: Option<String>,
    /// The ssh-pane offer currently shown in the status bar (#364), if any.
    /// Accepted with Cmd+K G, dismissed with Esc, dropped when the pane's
    /// ssh ends or after `SSH_OFFER_TTL`.
    ssh_offer: Option<SshOffer>,
    /// What each pane (by uid) was last seen connected to, so an ssh session
    /// is offered once when it starts rather than on every sample.
    ssh_offer_seen: std::collections::BTreeMap<u64, Option<String>>,
    /// `disable_remote_offer` from prefs (#364).
    remote_offer_disabled: bool,
    /// `remote_offer_excluded_hosts` from prefs (#364).
    remote_offer_excluded: Vec<String>,
    /// `fleet_groups` from prefs (#363): named host sets a fleet run can
    /// expand, so a fleet is named once rather than retyped per run.
    fleet_groups: std::collections::BTreeMap<String, Vec<String>>,
    /// `fleet_timeout_secs` from prefs (#1040): unset uses the 30 s default;
    /// `Some(0)` disables the per-host timeout.
    fleet_timeout_secs: Option<u64>,
    /// The `code_scanning` setting (#577).
    code_scanning: crate::prefs::CodeScanningMode,
    /// The branch (or detached HEAD) code scanning last looked at, so a
    /// checkout of another one is noticed.
    code_scan_seen: Option<String>,
    /// A code scanning lookup in flight: the branch it is for, whether to
    /// load what it finds, and where the chosen analyses arrive.
    code_scan_list: Option<CodeScanList>,
    /// Chosen analyses fetching as SARIF: where their saved files arrive.
    code_scan_fetch: Option<std::sync::mpsc::Receiver<Vec<Result<PathBuf, String>>>>,
    /// Hosts whose provisioning failed recently (#364), loaded from the
    /// cache file at startup and extended when an install fails.
    remote_offer_refused: crate::remote::RefusedHosts,
    /// The `agents.json` row a new worktree lane starts in its pane (#348);
    /// `None` opens a plain shell. From `lane_agent` in settings.json.
    lane_agent: Option<String>,
    /// The colour depth each frame is fitted to before it is written
    /// (#1433): the `color_depth` setting, else what the terminal's
    /// environment advertises.
    pub(crate) color_depth: crate::color_depth::ColorDepth,
    /// Whether the terminal reads underline colours (#2661); when it does
    /// not, each frame drops them before it is written.
    pub(crate) underline_colors: bool,
    /// Which panes are worktree lanes' (#348), by pane uid: saved with the
    /// terminal session so a relaunch seats the agent again, and consulted
    /// when a lane closes so its pane goes with it.
    lane_panes: std::collections::BTreeMap<u64, crate::terminal_session::LaneRecord>,
    /// Explorer-scoped Cut/Copy buffer. Independent from the OS clipboard
    /// (which carries text), this stores filesystem paths and the intent
    /// (move vs. copy) until the next Paste consumes it.
    tree_clipboard: Option<ExplorerClipboard>,
    /// Bounded undo/redo stack for Explorer file operations (#984).
    explorer_undo: explorer_undo::ExplorerUndoStack,
    /// Optional hermetic trash directory override used by tests so delete/undo
    /// tests never mutate the host user's OS Trash (#984).
    #[cfg(test)]
    explorer_trash_dir: Option<PathBuf>,
    /// Explorer type-to-jump buffer. Each printable keystroke within
    /// `TREE_TYPEAHEAD_WINDOW` of the previous one accumulates; a
    /// keystroke after the gap resets the buffer and cycles past the
    /// current selection. Matches VS Code's tree typeahead.
    tree_typeahead: Option<TreeTypeahead>,
    /// File the user picked via the explorer's "Select for Compare" menu
    /// action. None until they pick one; cleared once they invoke
    /// "Compare with Selected" against another file.
    compare_anchor: Option<PathBuf>,
    /// Whole-screen rect captured at the start of every `render`. The
    /// context-menu hit-test reads this to clamp the menu's bounds the
    /// same way the renderer does, so a menu that gets shifted up to fit
    /// on screen still maps clicks to the right item.
    last_frame_area: Rect,
    /// The Explorer/sidebar column rect from the last render (`None` when
    /// the sidebar is collapsed). The zoxide jump popup anchors over this
    /// so it drops from the Explorer rather than centering on the frame.
    last_sidebar_area: Option<Rect>,
    /// Pending SCP uploads queued by a Finder drag-drop onto the Remote
    /// Explorer. These are intentionally NOT run inline — the main loop
    /// drains the queue after suspending the alt-screen so scp can use
    /// the host shell for password / FIDO / known_hosts prompts and the
    /// user actually sees what's happening.
    pending_scp_uploads: Vec<ScpUpload>,
    /// Drops awaiting reverse-pull from the user's local Mac via the
    /// drop-relay launched by the local croft parent. Polled each frame.
    pending_remote_pulls: Vec<PendingRemotePull>,
    /// Copies sent home over the relay whose pump answer is still due; see
    /// `drain_relay_copies`.
    pending_relay_copies: Vec<PendingRelayCopy>,
    /// This croft's `croft view` listener (#362).
    ///
    /// `None` when the bind failed: a croft that cannot offer `croft view`
    /// must still start, so the failure costs the feature and nothing else.
    /// Panes then see no `CROFT_VIEW_SOCK` and the client says so plainly,
    /// which is the same message a pane outside croft gets.
    ///
    /// No path is kept alongside it. The doc used to promise "the socket path
    /// to unlink when it goes away" and nothing unlinked it: there is no
    /// `Drop for App`, both readers discarded the second element, and the
    /// launch-time sweep is what actually reclaims a dead croft's socket -
    /// deliberately, since an unclean exit leaves no `Drop` to run either.
    /// A field carrying a promise the code does not keep is worse than no
    /// field.
    view_listener: Option<std::os::unix::net::UnixListener>,
    /// Agent edit approvals (#347): this workspace's hook socket, the
    /// proposals waiting on the user in arrival order, and the popup's
    /// state for the one at the head (`Some` exactly while one waits).
    hook_listener: Option<std::os::unix::net::UnixListener>,
    /// The workspace the hook socket was bound for: an approval
    /// notification's links name it, so `croft decide` finds this croft
    /// (#359).
    hook_root: PathBuf,
    approvals: std::collections::VecDeque<crate::agent_approval::Pending>,
    approval_ui: Option<crate::agent_approval::ApprovalUi>,
    /// The language server's check of the proposal at the head of the
    /// queue (#347): its diagnostics show in the popup before approval.
    approval_check: Option<crate::agent_approval::ProposalCheck>,
    /// A proposal being edited before approval (#347): its token, and the
    /// scratch file whose save approves the edited text. The popup stays
    /// down while it lasts.
    approval_edit: Option<(String, PathBuf)>,
    /// When that edit is a three-way merge with a dirty tab's unsaved
    /// edits, the tab's file: once approved, the tab takes the merged text.
    approval_merge_into: Option<PathBuf>,
    /// One Jupyter kernel per notebook that has run a cell (#355), by path.
    /// Dropping one (the map entry going) shuts its kernel down.
    notebook_kernels: std::collections::HashMap<PathBuf, crate::notebook_kernel::NotebookRun>,
    /// The notebook, interpreter and exact command offered when its project
    /// environment needs ipykernel. Rechecked before opening a terminal.
    notebook_install: Option<(PathBuf, PathBuf, String)>,
    /// Notebook: Select Kernel asking for the installed kernels (#1377):
    /// the notebook it is for and the bridge listing them.
    kernel_listing: Option<(PathBuf, crate::notebook_kernel::KernelSession)>,
    /// The kernel picker's notebook, the kernelspecs its rows name, and
    /// the kernel the notebook asked for that is not installed, if that is
    /// why it opened.
    kernel_choice: Option<(
        PathBuf,
        Vec<crate::notebook_kernel::KernelSpec>,
        Option<String>,
    )>,
    /// When the shown coverage report was taken, the file its editor lens
    /// was built for, and the install command a missing coverage tool
    /// needs (#263).
    coverage_at: Option<std::time::SystemTime>,
    coverage_lens_path: Option<PathBuf>,
    /// The missing tool and the install command for the active test root.
    coverage_install: Option<(&'static str, String)>,
    /// How long one frame may spend serving `croft view` clients (see
    /// `drain_view_requests`). A field so a test on a loaded machine can
    /// stretch it: the fixed 20ms is shorter than one file open there.
    view_drain_budget: std::time::Duration,
    /// URL awaiting the user's local-browser confirmation (remote-
    /// launched croft only). When `Some`, a modal asks Y/A/N and all
    /// other keys are swallowed.
    pending_local_open: Option<String>,
    /// Source Control entry awaiting Y/N confirmation for destructive
    /// `Discard Changes`. Holds the relative path and whether it was an
    /// Untracked entry (Untracked discard deletes the file from disk;
    /// tracked discard runs `git checkout HEAD -- <path>`). Both paths
    /// destroy uncommitted work, so the modal must always run first.
    pending_discard: Option<PendingDiscard>,
    /// A commit or stash asked for while tabs under the repository held
    /// unsaved edits (#1438). The write records the files on disk, so the
    /// modal asks first: save them all, go ahead without them, or cancel.
    pending_unsaved_scm: Option<PendingUnsavedScm>,
    /// The repository the remote or tag picker listed (#1582), so a push
    /// or deletion stays bound to it if Source Control moves.
    remote_tag_root: Option<PathBuf>,
    /// Set for the one call that runs a write the prompt already cleared.
    scm_unsaved_cleared: bool,
    /// A write waiting on a format-on-save reply: Save All armed the
    /// active tab's deferred write, and the commit runs once it lands.
    scm_after_format_save: Option<(ScmWrite, PathBuf)>,
    /// Armed by R in a Source-Control diff; reverting a hunk destroys
    /// uncommitted work, so the confirm modal always runs first.
    pending_revert_hunk: Option<PendingRevertHunk>,
    /// An unsaved-changes prompt (#862) waiting on S / D / Esc, holding what
    /// it goes on to do. While `Some`, the modal eats every key and click.
    pending_unsaved: Option<UnsavedExit>,
    /// An exit that goes ahead once extensions have saved the tables they show
    /// (#3095). Work goes on meanwhile.
    exit_after_saves: Option<save_restore::ExitAfterSaves>,
    /// A save that would lose characters or bytes to the file's encoding
    /// (#1053), waiting on S / Esc. While `Some`, the modal eats every key
    /// and click, so a second Cmd+S can no longer write it.
    pending_lossy_save: Option<LossySave>,
    /// The unsaved state (see [`App::unsaved_stamp`]) the user chose to
    /// leave behind when asked about a remote connect (#862): the handoff
    /// that ends this croft later goes without asking again only while
    /// nothing has changed since.
    remote_handoff_ok: Option<u64>,
    /// Hot exit (#862): the directory this croft backs its unsaved buffers
    /// up under (`~/.local/state/croft/hot-exit`, see [`user_data_dir`]).
    /// `None` keeps no backups, as
    /// under test unless a test points it at a tempdir.
    pub hot_exit_dir: Option<PathBuf>,
    /// The [`App::unsaved_stamp`] this croft's backup on disk was written
    /// at, `None` while it has none: the tick writes only when they differ.
    /// A write that fails leaves it alone, so a later tick tries again.
    hot_exit_written: Option<u64>,
    /// When a failed hot-exit write may be tried again (#862): a full disk
    /// is retried every [`App::HOT_EXIT_DELAY`], not every frame. `None`
    /// once a write lands.
    hot_exit_retry_at: Option<std::time::Instant>,
    /// When a failed `afterDelay` auto-save may be tried again: backs off by
    /// [`App::AUTO_SAVE_DELAY`] so a disk error leaves `next_idle_wait` bounded
    /// rather than spinning on an expired edit deadline.
    auto_save_retry_at: Option<std::time::Instant>,
    /// When a watched test rerun blocked by an unavailable runner may probe
    /// for a runner again, keeping `next_idle_wait` off a 0 ms spin without
    /// discarding the queued rerun.
    test_watch_runner_retry_at: Option<std::time::Instant>,
    /// Backups of crofts that are gone whose text this croft restored
    /// (#862). Removed once its own backup holds that text, so a write that
    /// fails never leaves the text in memory only.
    hot_exit_consumed: Vec<PathBuf>,
    /// Consumed backups that could not be removed once this croft's own
    /// backup landed (#862 review). They may still hold text, so the quit
    /// tries them again and says which are left.
    hot_exit_unremoved: Vec<PathBuf>,
    /// Lines for stderr once the terminal is the shell's again, about what
    /// the user must still hear after croft has gone: a hot-exit backup a
    /// quit could not remove (#862).
    exit_notes: Vec<String>,
    /// Where each clean exit saves the session for the next launch, one
    /// file per workspace (`~/.local/state/croft/sessions`, see
    /// [`crate::session_state::saved_path`]). `None` saves none, as under
    /// test unless a test points it at a tempdir.
    pub session_dir: Option<PathBuf>,
    /// Normal startup only. Crash recovery and update handoffs are independent.
    restore_editors: bool,
    saved_folders: Option<SavedFolders>,
    /// The saved session being read off the UI thread once the first frame
    /// is up, and whether its tabs may come back (hot exit brought none) or
    /// only its bookmarks.
    saved_session: Option<(
        std::sync::mpsc::Receiver<crate::session_state::SessionState>,
        bool,
    )>,
    /// The bookmarks of files no tab holds marks for any more, on their
    /// saved lines: what the last tab holding them left when it closed
    /// (see [`Self::settle_bookmarks`]).
    closed_bookmarks: std::collections::HashMap<PathBuf, std::collections::BTreeSet<usize>>,
    /// The breakpoints of files no tab holds breakpoints for any more, on
    /// their saved lines (#1049).
    closed_breakpoints:
        std::collections::HashMap<PathBuf, Vec<crate::session_state::SavedBreakpoint>>,
    /// Coalesce rapid edits into one private workspace state write (#1049).
    marks_save_due: Option<std::time::Instant>,
    marks_writer: Option<crate::jobs::Job<anyhow::Result<()>>>,
    /// Hangs up when the last write started is over: a read of the same file
    /// waits for it.
    marks_written: Option<std::sync::mpsc::Receiver<()>>,
    marks_base: saved_marks::MarksBase,
    early_clears: saved_marks::EarlyClears,
    /// A debug launch asked for while the saved session was being read.
    launch_after_marks: Option<saved_marks::ParkedLaunch>,
    /// The tasks backing the open Run Task picker; the picker row `id`
    /// indexes into this list.
    run_tasks: Vec<crate::tasks::Task>,
    /// The most recently run task, for "Tasks: Rerun Last Task".
    last_task: Option<crate::tasks::Task>,
    /// The workspace folder `last_task` ran in.
    last_task_root: PathBuf,
    /// Set on startup (after `init_graphics` resolves the inline-image
    /// protocol) when the host terminal can't render croft's icons/images
    /// and the user hasn't silenced the nudge. Drawn as a dismissible modal
    /// recommending iTerm2 (macOS) / Ghostty (macOS/Linux).
    pending_terminal_warning: bool,
    /// A message shown whole in a centred card (see `message_card.rs`).
    message_card: Option<crate::widgets::message_card::MessageCard>,
    /// Cached default-branch name (e.g. "main" / "master"), refreshed
    /// when the workspace root changes. Surfaced in the commit dropdown's
    /// "View Changes vs <name>" label so users know which branch the
    /// diff compares against. `None` until the resolver succeeds.
    default_branch_label: Option<String>,
    /// The resolver running off the UI thread for the repository at the
    /// path (#1973): it runs up to five `git` processes, and on macOS each
    /// goes through the Xcode shim.
    default_branch_ask: Option<(PathBuf, std::sync::mpsc::Receiver<Option<String>>)>,
    /// Last HEAD oid the git-gutter baselines were synced against. When the
    /// git worker reports a different oid (commit, checkout, pull), the cached
    /// per-tab HEAD snapshots are invalidated so the gutter refetches.
    /// True after the user has chosen "Always for this session" on the
    /// local-browser confirmation. Subsequent link clicks dispatch to
    /// the relay silently.
    trust_local_browser: bool,
    /// Width in cells of the sidebar (Explorer / Search / Remote pane).
    /// Defaults to 32 cells; user can drag the splitter between sidebar
    /// and editor to widen or narrow.
    sidebar_width: u16,
    /// Height in cells of the bottom terminal pane. `None` = use the
    /// default 35% split; Some = a user-specified pinned height. Stored
    /// in cells (not percent) so it doesn't drift on window resize.
    terminal_height: Option<u16>,
    /// Last-rendered geometry of the vertical splitter column (between
    /// sidebar and editor) and the horizontal splitter row (between
    /// editor and terminal). Used by the mouse handler to hit-test cleanly
    /// without recomputing layout outside of `render`.
    sidebar_splitter_x: Option<u16>,
    terminal_splitter_y: Option<u16>,
    /// Last rendered outer rect of the bottom panel (for splitter hit-testing
    /// when Left/Right/Justify extends the panel under a side bar, #1429).
    last_panel_area: Option<Rect>,
    /// Every draggable seam between editor groups, as laid out by the most
    /// recent render. Empty when unsplit. Drives both the focus-on-click guard
    /// (a press on a seam must not steal focus) and the seam-drag hit-test, for
    /// a grid of any depth.
    editor_seams: Vec<editor_layout::Seam>,
    /// The whole editor area (every group) as the most recent render laid
    /// it out: what `leaf_rects` splits into the groups' rects. The active
    /// group's own `last_full_area` is only its share once the editor is
    /// split, so a geometric hit-test must start from this instead.
    editor_layout_area: Rect,
    /// First terminal shown in the rail when there are more terminals than
    /// rows. Clamped during paint, so nothing else has to keep it honest.
    terminal_rail_scroll: usize,
    /// Which terminal the rail last scrolled into view, so the reveal fires
    /// when the active pane changes and never fights a deliberate wheel.
    terminal_rail_revealed: Option<usize>,
    /// Extensions whose programs the user has allowed to run (the MCP
    /// consent set, loaded once from prefs and kept current when a consent
    /// is granted here), so a viewer's gate is a set lookup rather than a
    /// prefs read per click, and a test can seed it without a prefs file.
    consented_extensions: std::collections::BTreeSet<String>,
    /// The programs that color code are yet to be handed to the editors: that
    /// waits for the first frame.
    coloring_due: bool,
    /// The extension an open consent, argument or uninstall prompt is about,
    /// and the sha256 of the manifest it was made from: the answer is for that
    /// one alone (`prompt_was_about`).
    prompted_manifest: Option<(String, String)>,
    /// The sha256 of the manifest each of those consents is about
    /// (`has_extension_consent`); none for an id the user put in the file.
    consented_manifests: std::collections::BTreeMap<String, String>,
    /// The config dir this app reads extensions and consent from. Carried
    /// rather than re-derived so a test can point one app at a scratch dir
    /// instead of mutating the process-wide environment, which this repo
    /// has twice seen take an unrelated test down.
    config_dir: PathBuf,
    /// The profile whose settings this croft started with (#1587), whose
    /// `config.json` under `config_dir` is the user layer the Settings
    /// editor reads and writes. `None` for the Default profile, and always
    /// under test, so a developer's own profile never steers the suite.
    settings_profile: Option<String>,
    /// Where "open scrollback in an editor tab" writes the pane's coloured
    /// scrollback so the rendered log view can index it from disk (#257).
    /// `~/.cache/croft/scrollback` normally; a test points it at a temp dir.
    scrollback_dir: PathBuf,
    /// True while one terminal pane fills the panel's width and the others
    /// are listed in the right-side rail (the per-pane `⛶` button / Cmd+K M).
    /// Distinct from `terminal_maximized`, which grows the panel vertically
    /// over the editor. Only meaningful with 2+ terminals; closing down to
    /// one resets it.
    terminal_pane_maximized: bool,
    /// Which tab the bottom panel group is showing (TERMINAL or PROBLEMS).
    bottom_panel_tab: BottomPanelTab,
    /// The PROBLEMS view: aggregated workspace diagnostics, projected from
    /// `lsp_diagnostics`. Rendered into the panel content when its tab is active.
    problems: crate::widgets::problems::ProblemsPanel,
    /// The OUTPUT view: a read-only per-channel log viewer over the in-process
    /// `crate::output` bus. Rendered into the panel content when its tab active.
    output: crate::widgets::output::OutputPanel,
    /// The PORTS view: the registry of detected loopback ports, fed by the
    /// terminal output scrape and the periodic socket poll. Rendered into the
    /// panel content when its tab is active.
    ports: crate::widgets::ports::PortsPanel,
    /// Each optional renderer follows its scratch tab across editor groups.
    web_previews: Vec<web_preview::WebPreview>,
    storybook: Option<web_preview::StoryIndex>,
    preview_setup: Option<web_preview::doctor::Check>,
    /// The CAPTURES view: output lines collected by `capture` triggers
    /// (iTerm2's Capture Output); Enter / click jumps back to the line.
    pub captures: crate::widgets::captures::CapturesPanel,
    /// Transient click-only notification for a freshly detected browsable port,
    /// offering forward / open. `None` when nothing is pending.
    port_toast: Option<PortToast>,
    /// Adaptive socket scan cadence and the last complete observation.
    /// Activity resets backoff; quiet background servers remain discoverable.
    port_poll_cadence: crate::port_detect::PollCadence,
    /// Last complete socket-poll snapshot, compared against the next one to
    /// decide whether the cadence can back off.
    port_poll_previous: Option<PortPoll>,
    /// Cached shell PIDs across open terminals; changes reset the poll cadence
    /// without allocating on steady-state idle passes.
    port_poll_pids: Vec<i32>,
    /// Last observed wrapping sum of monotonic PTY output bytes across open
    /// terminals, so redraws draining `pty_pending_bytes` cannot hide activity
    /// from the adaptive port-poll cadence.
    port_poll_output_bytes: u64,
    /// The socket poll in flight, if one is: a one-shot background job (one
    /// complete listener set per cycle), so the blocking `lsof`/`ps` never
    /// runs on the event loop (keeps input at 0ms). A full set, not
    /// individual hits, so the app can reconcile ports that stopped
    /// listening. While one runs, cadence ticks start no overlapping `lsof`;
    /// one whose thread crashed is no longer running (#2568).
    port_poll: Option<crate::jobs::Job<PortPoll>>,
    /// The fleet command in flight (#363), if one is, run off the event
    /// loop. A fleet run waits until its deadline or explicit cancellation, and
    /// blocking the loop for that would freeze the editor — the user could
    /// not scroll, type, or cancel while their fleet answered. While it
    /// runs, a second invocation says so rather than starting a competing
    /// fleet against the same hosts; one whose thread crashed is no longer
    /// running (#2566).
    fleet_run: Option<crate::jobs::Job<Vec<crate::fleet::HostResult>>>,
    /// The command the fleet run in flight is running, for its tab (#363).
    fleet_command: String,
    /// Hosts targeted by the fleet run in flight, so reopening a closed
    /// running tab preserves its grid and cancellation path (#1040).
    fleet_hosts: Vec<String>,
    /// Per-host timeout of the fleet run in flight (`None` = no limit).
    fleet_timeout: Option<std::time::Duration>,
    /// When the terminal panes' labels were last looked up.
    last_label_refresh: std::time::Instant,
    /// The pane-label lookup in flight, if one is: each pane's foreground
    /// process resolved off the event loop (see [`terminal_panes::LabelPass`]).
    /// While it runs, cadence ticks start no other; one whose thread crashed
    /// is no longer running (#2569).
    label_pass: Option<crate::jobs::Job<terminal_panes::LabelPass>>,
    /// Where the panel's tabs and buttons are this frame. The frame resets it
    /// whole before it draws the panel, so a tab or button not drawn this
    /// frame has no area and a click there does nothing.
    panel_hits: PanelHitAreas,
    /// Last pointer cell reported by a `Moved` event. Render-time hover
    /// hit-testing (the Black theme's teal pill behind the terminal `-`/`+`
    /// buttons) reads this instead of tracking enter/leave transitions.
    pointer_cell: Option<(u16, u16)>,
    /// Which activity-bar icon the pointer is currently over, if any. Drives
    /// the hover variant of the icon (brightened glyph, no selection pill).
    /// Changing it arms `overlays.activity.mark_dirty()` so the swapped
    /// pre-baked image is re-emitted; it never triggers a re-bake.
    hovered_activity_icon: Option<ActivityIcon>,
    /// Which layout toolbar icon the pointer is over (0 = side bar, 1 = panel,
    /// 2 = customize), so a hover change can re-emit the brighter image variant
    /// like [`Self::hovered_activity_icon`] does for the activity bar.
    hovered_layout_icon: Option<usize>,
    /// On-screen keyboard for touch-only environments (Termux). `Some`
    /// while the bottom keyboard band is visible; taps on its keys
    /// synthesize `KeyEvent`s through `handle_key`, so they reach the
    /// editor, terminal PTY, and modals exactly like hardware keystrokes.
    osk: Option<crate::widgets::osk::Osk>,
    /// True when taps in editable areas (editor text, terminal panes, the
    /// Search input) auto-raise the on-screen keyboard. Armed on Termux,
    /// where active mouse tracking permanently suppresses the native soft
    /// keyboard; `CROFT_FORCE_OSK=1` arms it elsewhere for testing.
    osk_auto: bool,
    /// Total width / height of the right-hand content area, captured on
    /// every render so a splitter drag can clamp to the live viewport.
    last_content_width: u16,
    last_content_height: u16,
    /// The language servers: manager, sync, diagnostics, progress, questions
    /// (see [`language_servers::LspState`]).
    lsp: language_servers::LspState,
    /// Whether this session already looked for shellcheck when a shell
    /// script was opened (#1511), so its notice is shown at most once.
    shell_lint_notice_shown: bool,
    /// The PATH the helper tools servers shell out to are looked up in
    /// (#1511): croft's own, which its servers inherit.
    tool_search_path: Option<std::ffi::OsString>,
    /// Open-buffer paths as of the last PROBLEMS rebuild. Open Files scope
    /// filters on this set, so the panel must refresh when the set changes —
    /// not only when diagnostics do, or opening a file with stored
    /// diagnostics would show nothing until unrelated churn happened by.
    problems_open_set: std::collections::BTreeSet<PathBuf>,
    /// Markdown-lint's own edit-seq cursor, mirroring `lsp_last_seen` but
    /// independent of the LSP: `.md` files get linted whether or not any
    /// language server is running (there is none for Markdown), so this
    /// cannot share the LSP's cursor map. Keyed by path; a path's entry is
    /// removed when its tab closes so a later re-open re-lints instead of
    /// trusting a stale seq (a different file could reuse a `PathBuf` after
    /// a rename-in-place on disk). Each entry holds the lines that were
    /// linted as well as their seq, because two split panes count edits
    /// separately and can share a seq while holding different text.
    markdown_lint_last_seen: std::collections::HashMap<PathBuf, (u64, Vec<String>)>,
    /// Live Run (`crate::live_run`): the files armed to run as they are
    /// edited. Per file, never global, so no script runs unasked.
    live_run_files: std::collections::HashSet<PathBuf>,
    /// The buffer text last sent per armed file, so an unchanged buffer is
    /// not re-run on every tick.
    live_run_sent: std::collections::HashMap<PathBuf, Vec<String>>,
    /// The background runner, spawned on the first toggle.
    live_run_runner: Option<crate::live_run::Runner>,
    /// The last position [`App::sync_markdown_scroll`] pushed across split
    /// panes: (path, whether the preview led, source line), so a still
    /// viewport costs nothing per tick.
    md_scroll_synced: Option<(PathBuf, bool, usize)>,
    /// Code lenses on or off (#608, `Editor: Toggle CodeLens`), and the
    /// edit seq last requested per path, so a still buffer asks once.
    code_lens_enabled: bool,
    code_lens_requested: std::collections::HashMap<PathBuf, u64>,
    /// Function breakpoints (#611), handed to each session as it launches.
    function_breakpoints: Vec<String>,
    /// Screen reader mode (#621), its speech command, the announcer, and
    /// where the status bar drew the announcement this frame (the cursor's
    /// resting place when no text has focus).
    screen_reader: bool,
    /// `software_cursor_blink`: croft blinks the caret itself.
    software_cursor_blink: bool,
    screen_reader_command: Option<String>,
    announcer: crate::a11y::Announcer,
    announce_pos: Option<(u16, u16)>,
    /// Hardware cursor position placed during the latest [`Self::render`] pass,
    /// forwarded to [`crate::ansi_backend::CroftScreen::draw_with_scroll`].
    pub(super) last_frame_cursor: Option<ratatui::layout::Position>,
    /// The latest event screen reader mode reads out whatever has focus
    /// (#1547), numbered so a repeat is still read.
    a11y_event: Option<(u64, String)>,
    /// Run and Debug's sessions, configs, console and what a stop last
    /// reported (see [`debugger::DebugState`]); the view is [`Self::run_debug`].
    debug: debugger::DebugState,
    /// Terminal command suggestions (#614): on or off, and the one painted
    /// this frame as (pane index, the text Right arrow would type).
    term_suggest_enabled: bool,
    term_suggestion: Option<(usize, String, String)>,
    /// A new shortcut being recorded in the Keyboard Shortcuts editor
    /// (#612), in whichever of its two phases it is.
    shortcut_capture: Option<ShortcutCapture>,
    /// Inline AI suggestions (#607): off until the user turns them on, since
    /// they send code to a model. The worker, the backend it was started
    /// for, the request in flight (id plus what it answers for), and the
    /// last request's key so a still caret asks once.
    inline_enabled: bool,
    inline_worker: Option<crate::inline_complete::Worker>,
    inline_config: Option<crate::inline_complete::Config>,
    inline_job: Option<(u64, PathBuf, u64, usize, usize)>,
    /// The language server's inline completion in flight, keyed like
    /// `inline_job`: a server that offers them answers for its files.
    inline_lsp: Option<(u64, PathBuf, u64, usize, usize)>,
    inline_asked: Option<(PathBuf, u64, usize, usize)>,
    /// Pause model requests until this instant after a connection-refused
    /// failure, cleared on the next toggle or successful answer (#1045).
    inline_backoff_until: Option<std::time::Instant>,
    inline_next_id: u64,
    /// Where recorded shortcuts are written: the user's keybindings.json,
    /// or under test a scratch file, so a test run never edits the real one.
    keybindings_file: PathBuf,
    /// A Search Editor rerun in flight (#615): the tab it lands in, the
    /// header it ran, and where its hits (plus hit-limit truncation flag) arrive.
    search_editor_job: Option<SearchEditorJob>,
    /// The open SARIF logs (path, disk stamp) the published diagnostics were
    /// built from (#577); a different set means publish again.
    sarif_diag_signature: Vec<(PathBuf, Option<(std::time::SystemTime, u64)>)>,
    /// When the SARIF viewers' added logs were last checked for changes.
    sarif_added_polled: Option<std::time::Instant>,
    /// The selection and open files the SARIF step marks were drawn for.
    sarif_step_signature: Option<SarifStepSignature>,
    /// Every (file, source key) SARIF diagnostics were published under, so a
    /// closed log's results can be withdrawn exactly.
    sarif_published: Vec<(PathBuf, String)>,
    /// Code completion's popup, request, re-asks and resolve
    /// (see [`completion::CompletionState`]).
    completion: completion::CompletionState,
    /// `disable_quick_suggestions` unset: a word begun opens completion.
    quick_suggestions: bool,
    /// `word_based_suggestions`: which open documents word completion
    /// draws on (#1566).
    pub word_suggestions: crate::word_suggest::WordSuggestions,
    /// Signature Help (parameter hints) popup, anchored to the caret while the
    /// user is inside a call. Populated by `drain_lsp_signature_help`.
    pub signature_help_popup: Option<crate::widgets::signature_help_popup::SignatureHelpPopup>,
    signature_help_request_id: Option<u64>,
    /// (cursor_row, cursor_col, edit_seq) at the last signatureHelp request, so
    /// the tick can re-query when the caret moves or the buffer changes while
    /// the popup is open and close it once the caret leaves the call.
    signature_help_anchor: Option<(usize, usize, u64)>,
    /// The editor's word hover: dwell, popup, request and what it was asked about
    /// (see [`mouse_input::HoverState`]).
    hover: mouse_input::HoverState,
    /// The rust-analyzer request a `Rust:` command is waiting on (#1626);
    /// a reply to any other id is stale and dropped.
    rust_analyzer_request: Option<(u64, crate::lsp::rust_analyzer::RaRequest)>,
    /// Separate dwell timer for the editor tab strip. Hovering a tab for
    /// `HOVER_DELAY` surfaces `tab_tooltip` with the tab's full path so
    /// same-named files can be told apart. Kept distinct from `hover.dwell`
    /// (which drives LSP word hover in the editor body) so the two never
    /// fight over the same timer.
    tab_hover: HoverDwell,
    tab_tooltip: Option<crate::widgets::hover_popup::HoverPopup>,
    tab_hover_idx: Option<usize>,
    /// Shared dwell + popup for chrome button hints (search-panel actions and
    /// toggles, activity-bar icons, …). One timer for all chrome controls,
    /// keyed on the label so the dwell only restarts when the pointer crosses
    /// to a different control; extending coverage to a new surface is one arm
    /// in `ui_tooltip_at`.
    ui_hover: HoverDwell,
    ui_tooltip: Option<crate::widgets::hover_popup::HoverPopup>,
    ui_tooltip_label: Option<std::borrow::Cow<'static, str>>,
    /// The Search list's `(scroll, hits, shown)` when the hint was last read
    /// against it: [`Self::reread_ui_tooltip`] reads it again on a change.
    search_hint_view: (usize, usize, bool),
    /// Last Problems row-hint state (`hint_state`, Problems tab visible) read
    /// by [`Self::reread_ui_tooltip`] (#1104).
    problems_hint_view: ((u64, usize, usize, u16, u16), bool),
    /// Last painted debugger rows used to validate a value tooltip.
    debug_hint_view: (u64, usize, usize, u16, bool),
    /// The chrome tooltip's final on-screen rect from the most recent render
    /// (after the activity-bar shift / viewport clamp), or `None` when no
    /// tooltip is showing. Read by the post-draw flush so the box can be
    /// re-painted on top of any sidebar illustration it overlaps, since
    /// OSC-1337 images composite above ratatui's text layer.
    ui_tooltip_area: Option<Rect>,
    /// Where the update card sat on the last frame, `None` while it is
    /// folded, gone or too big for the screen. The activity bar's gear and
    /// heart and the side bar's illustrations are inline images, which land
    /// above text, so they hold back wherever the card is (#1958).
    update_card_rect: Option<Rect>,
    definition_request_id: Option<u64>,
    /// In-flight Peek Definition request (#115): same LSP request as the
    /// jump, different consumer — the response opens the peek popup at the
    /// caret instead of moving it.
    peek_definition_request_id: Option<u64>,
    /// The open peek popup, rendered beside `hover.popup` against the whole
    /// frame; `peek_target` is where Enter jumps.
    peek_popup: Option<crate::widgets::hover_popup::HoverPopup>,
    /// **Navigator: Show Thinking**: the reasoning popup. Unlike a hover it
    /// stays open (Esc or the command again closes it) and follows the
    /// text as it streams in.
    thinking_popup: Option<crate::widgets::hover_popup::HoverPopup>,
    peek_target: Option<(PathBuf, u32, u32)>,
    /// Peek References (#616): every reference and the one the popup shows.
    /// Up / Down step through them; any close of the popup clears this.
    peek_refs: Option<(Vec<PeekLocation>, usize)>,
    /// Set when the in-flight references request came from Peek References,
    /// so its reply opens the popup instead of the picker.
    references_want_peek: bool,
    declaration_request_id: Option<u64>,
    type_definition_request_id: Option<u64>,
    /// What the OUTLINE was last synced to, so `sync_outline` re-requests symbols
    /// exactly once per tab switch or edit batch.
    outline_synced: Option<OutlineKey>,
    /// A large buffer's syntax outline being parsed off the UI thread
    /// (#1150): the `outline_synced` key its snapshot was taken at, and
    /// where the symbols land. One at a time; typing meanwhile coalesces
    /// into one fresh parse when it lands.
    outline_parse: Option<(OutlineKey, OutlineParse)>,
    /// The `outline_synced` key the last off-thread parse was started for.
    outline_parsed_for: Option<OutlineKey>,
    /// The file and edit seq whose language-server outline last landed: a
    /// syntax parse of that same buffer finishing later must not replace
    /// the richer symbols.
    outline_lsp_landed: Option<(PathBuf, u64)>,
    implementation_request_id: Option<u64>,
    references_request_id: Option<u64>,
    call_hierarchy_request_id: Option<u64>,
    /// In-flight documentHighlight request, with the caret spot it was
    /// fired for so a reply for a caret or buffer state the editor has
    /// since left is dropped.
    occurrences_request: Option<CaretRequest>,
    /// In-flight linkedEditingRange request (#254), with the file and edit
    /// seq it was asked for.
    linked_request: Option<FileRequest>,
    /// Last observed caret spot for the linked-editing debounce, and when
    /// it settled — occurrences' idle pattern.
    linked_observed: Option<CaretSpot>,
    linked_observed_at: std::time::Instant,
    /// A request already went out for `linked_observed` (#1299). Kept
    /// apart from `linked_request`, which the reply clears: a `null`
    /// answer left nothing to say the position was asked, so every UI
    /// wake asked again while the caret stayed put.
    linked_asked: bool,
    /// In-flight Expand Selection request (#254). Extra Shift+Alt+Right
    /// presses while the chains are in flight stack up and apply
    /// together on drain; an `unsupported` verdict resolves them via
    /// tree-sitter instead. The reply is gated on id + path + edit_seq
    /// AND the exact cursor positions the request was fired for — a
    /// caret move without an edit leaves `edit_seq` unchanged, and a
    /// chain computed for the old caret must not apply at the new one.
    selection_range_request: Option<PendingSelectionRanges>,
    /// The caret state `tick_occurrences` last observed, and when it changed.
    /// A caret resting on one spot for `OCCURRENCES_IDLE` fires one request.
    occ_observed: Option<CaretSpot>,
    occ_observed_at: std::time::Instant,
    rename_request_id: Option<u64>,
    /// The open buffers' `edit_seq`s when the in-flight rename went out
    /// (#1151): a reply for a buffer edited since is refused.
    rename_baseline: Vec<(PathBuf, u64)>,
    /// Multi-file workspace edits (Rename Symbol, multi-file code actions)
    /// retained for workspace-wide Undo/Redo (#990).
    workspace_undo_stack: Vec<language_servers::WorkspaceEditBatch>,
    workspace_redo_stack: Vec<language_servers::WorkspaceEditBatch>,
    /// An Explorer rename or move waiting on the servers' `willRenameFiles`
    /// edit (#610); it runs when the answer lands or its deadline passes.
    pending_file_move: Option<PendingFileMove>,
    /// In-flight prepareRename (#254), with the caret spot that is the
    /// deferred rename prompt's context.
    prepare_rename_request: Option<CaretRequest>,
    format_request_id: Option<u64>,
    /// True when the in-flight format request is Format Selection (#254)
    /// — the drain words its statuses accordingly.
    format_request_selection: bool,
    /// The `edit_seq` of the tab the in-flight format request was computed
    /// against (#1127): a reply for a buffer typed into since is dropped.
    format_request_seq: Option<u64>,
    /// Specific tab instance (`Editor::buffer_id`) that the in-flight LSP
    /// format request targets (#1089).
    format_request_buffer: Option<u64>,
    /// File whose LSP text was temporarily overridden by a non-primary split's
    /// in-flight formatting request (#1089); held back from `sync_lsp` until
    /// that request settles so the primary split cannot overwrite the server
    /// mid-format.
    format_request_held_path: Option<PathBuf>,
    /// VS Code's `editor.formatOnType` (#254): typing a server trigger
    /// character runs onTypeFormatting at the spot. Off by default.
    format_on_type: bool,
    /// `column_select_mode`: which chords select a column, expand the
    /// selection and copy a line.
    pub(super) column_select_mode: crate::prefs::ColumnSelectMode,
    /// In-flight on-type request, with the tab's path and the edit_seq it
    /// was computed against. The reply applies only while that same tab is
    /// active and its buffer has not moved since — `edit_seq` is per-tab,
    /// so the seq alone cannot tell tabs apart.
    on_type_request: Option<FileRequest>,
    code_action_request_id: Option<u64>,
    /// Resolve and execute on the document that offered the action, even
    /// if a tab switch happened while the server was working (#1001).
    code_action_path: Option<PathBuf>,
    action_menu: ActionMenu,
    source_save: Option<SourceSave>,
    /// True when the in-flight code-action request is a `codeAction/resolve`
    /// (the reply is one resolved action to apply directly) rather than the
    /// initial `textDocument/codeAction` (whose reply opens the picker).
    code_action_pending_resolve: bool,
    /// The open buffers' `edit_seq`s at the original code-action request.
    /// Resolving later must not move this baseline (#1151).
    code_action_baseline: Vec<(PathBuf, u64)>,
    /// The actions from the in-flight `textDocument/codeAction` reply, indexed
    /// by the row `id` the Quick Fix [`ListPicker`] presents.
    pending_code_actions: Vec<crate::lsp::manager::CodeActionItem>,
    /// Pull-request review's comment boxes, jobs and `gh` reads and writes
    /// (see [`review::ReviewState`]).
    review: review::ReviewState,
    /// Sticky notes (#367): every note in the workspace, where the owner
    /// keeps them (`None` under test), and which box id is which note.
    notes: crate::sticky_notes::Notes,
    notes_path: Option<PathBuf>,
    note_box_ids: std::collections::HashMap<u64, String>,
    notes_shown_gen: u64,
    /// An open asciicast recording (#356, #961), pinned to the pane that
    /// started it. `None` when nothing is being recorded.
    recording: Option<SessionRecording>,
    /// The terminal size the open recording last wrote (#356). A resize is
    /// an `r` event, and a player that never receives one keeps rendering
    /// the header's size — so a session resized mid-recording plays back
    /// with every later frame wrapped at the wrong width.
    recorded_size: (u16, u16),
    /// The history scrubber's position, view, slider and caches
    /// (see [`diff_merge::ScrubState`]).
    scrub: diff_merge::ScrubState,
    /// `a` in the approval popup (#347): the agent whose edits are
    /// approved without asking, until when.
    auto_approve: Option<(String, std::time::Instant)>,
    /// The running `croft demo` tour (#377), with its scratch project and
    /// the workspace to return to.
    pub tour: Option<TourRun>,
    /// The tour was finished or skipped once (#377), so the welcome panel
    /// no longer offers it.
    pub tour_done: bool,
    /// The welcome panel's Take the Tour button, from the last frame.
    pub welcome_tour_button: Rect,
    /// The `gh` executable GitHub features run; tests point it at a stand-in.
    gh_program: PathBuf,
    /// How long one code scanning `gh` call may take (#2786); tests shorten it.
    gh_limit: std::time::Duration,
    /// Code scanning's asks of GitHub in flight (#2786): the analyses to
    /// offer, the alert behind a result, a dismissal, an analysis to open.
    code_scan_asks: Vec<crate::jobs::Job<code_scanning::CodeScanAnswer>>,
    /// The SARIF result a code scanning dismissal is for (#577): its log's
    /// path and its run and result indices, marked suppressed on success.
    dismiss_target: Option<code_scanning::DismissTarget>,
    /// The workspace folder the code scanning analysis picker was filled
    /// from, which the analysis picked is fetched from (#2786).
    code_scan_picker_root: Option<PathBuf>,
    /// The SARIF location a Locate prompt is open for (#577): its URI and
    /// the 1-based line and column to land on.
    sarif_locate_pending: Option<(String, i64, i64)>,
    /// A SARIF source download in flight (#577): the location's URI, its
    /// 1-based line and column, and the body or why it failed.
    sarif_download: Option<std::sync::mpsc::Receiver<SarifDownload>>,
    /// Fetches a URL's body; a field so tests can stand in for the network.
    sarif_fetch: fn(&str) -> Result<Vec<u8>, String>,
    /// Per-agent ledger of files changed while an agent was working (#345),
    /// and the review baselines that decide which of them still need a
    /// look.
    pub agent_ledger: crate::agent_lane::AgentLedger,
    /// Where the ledger is saved per workspace (#345); `None` keeps it in
    /// memory only (tests, unless one sets it).
    agent_ledger_store: Option<PathBuf>,
    /// The ledger generation last saved, and when.
    agent_ledger_saved: (u64, std::time::Instant),
    /// The (agent, file) behind each row of the lane-file picker.
    pending_lane_picks: Vec<(String, PathBuf)>,
    /// The tab and line behind each row of Bookmarks: View Bookmarks.
    pending_bookmarks: Vec<BookmarkTarget>,
    /// When the running Fix with Navigator turn started (#374): the clock
    /// its PROBLEMS-row spinner runs on, and the flag that keeps the main
    /// loop repainting while it runs. `None` when no fix is streaming.
    problems_fix_started: Option<std::time::Instant>,
    /// The in-flight `.http` request's handle (#370, #1086). One at a time:
    /// the worker owns the socket, the drain owns the tab, and a second send
    /// while one runs is refused rather than queued.
    http_run: Option<HttpRun>,
    /// Default timeout in seconds for `.http`/`.rest` requests (#1086):
    /// `None` uses the 30 s built-in default, `Some(0)` disables the timeout.
    http_request_timeout_secs: Option<u64>,
    /// The `.http` env files' named environment whose values requests use
    /// (#924), picked with HTTP: Switch Environment; `None` uses only
    /// `$shared` and flat values, as REST Client's "No Environment" does.
    http_environment: Option<String>,
    /// The presentation edits behind the open Change Color Presentation
    /// picker (#254), indexed by row id; cleared after a pick.
    pending_color_presentations: Vec<(String, Vec<crate::widgets::editor::TextSpanEdit>)>,
    /// The (path, edit_seq) the pending presentations were computed
    /// against; a pick is refused when either moved while the picker was
    /// open (an FS-sync reload bumps the seq without user edits).
    pending_color_context: Option<(PathBuf, u64)>,
    /// In-flight colorPresentation request: (id, path, edit_seq).
    color_presentations_request: Option<(u64, PathBuf, u64)>,
    nav: NavHistory,
    editor_vim_chord: EditorVimChord,
    /// `Cmd+K` leader: armed when the user presses the prefix, holding the
    /// instant it started so the next key within `CMD_K_LEADER_TIMEOUT`
    /// completes a `Cmd+K`-prefixed chord (VS Code's two-key model), and the
    /// leader's name for the status bar's "Waiting for second key" line.
    /// `None` when no chord is in flight.
    cmd_k_leader: Option<CmdKLeader>,
    /// VS Code's "The key combination (Ctrl+K, X) is not a command." note:
    /// when it comes off the bar, and its text, so a message that replaced
    /// it in the meantime stays.
    cmd_k_miss_note: Option<(std::time::Instant, String)>,
    /// Whether croft asked the terminal for the kitty keyboard protocol at
    /// startup (what `croft keys` reports as `kitty=`). A terminal that
    /// honours it reports `Shift` held with `Ctrl` explicitly, so
    /// `Ctrl+Shift+S` can be told from `Ctrl+S` (#857); one that ignores it
    /// sends the same control byte for both, never a `Shift`. False until
    /// `run` asks.
    kitty_keys: bool,
    /// Whether the host terminal confirmed kitty keyboard protocol support in
    /// the startup probe AND pushing enhancement flags succeeded. Unlike
    /// `kitty_keys`, this stays false on legacy terminals that ignore
    /// `PushKeyboardEnhancementFlags`.
    kitty_keyboard_supported: bool,
    /// The terminal answered the startup probe but not its kitty keyboard
    /// query, so Ctrl+\, Ctrl+] and Ctrl+/ arrive as the bytes crossterm
    /// reads as Ctrl+4, Ctrl+5 and Ctrl+7 (#1007): see `legacy_ctrl_punct`.
    legacy_ctrl_punct: bool,
    /// Native modal (vim-style) editing for the editor pane. When enabled it
    /// supersedes the always-on `editor_vim_chord` convenience layer.
    vim: crate::vim::VimState,
    /// Last `f`/`t`/`F`/`T` target, replayed by `;` and `,`.
    vim_last_find: Option<(crate::vim::FindKind, char)>,
    /// Whether the active visual selection is linewise (`V`), so the pending
    /// visual operator deletes/yanks whole lines.
    vim_visual_line: bool,
    /// Extended Vim state (registers, marks, `gv` selection, untitled jumps).
    vim_extra: vim_ops::VimAppState,
    shortcuts_modal: Option<crate::widgets::shortcuts::ShortcutsModal>,
    /// The Settings editor (#612).
    settings_editor: Option<crate::widgets::settings_editor::SettingsEditor>,
    /// Where the status bar's clickable items are this frame. The status bar
    /// resets it whole before it draws, so an item not drawn this frame has no
    /// area and a click there does nothing.
    status_hits: StatusHitAreas,
    /// The last status message logged to the Messages channel, so each one
    /// is logged once, when it first shows (#1609).
    status_logged: String,
    /// A new status message is showing and nothing has been pressed since,
    /// so a message too long for the room left by the right-hand cluster
    /// (Ln/Col, encoding, language) takes the whole bar (#1609). The next
    /// key or click hands the room back.
    status_wide: bool,
    connect_dialog: Option<crate::widgets::connect_dialog::ConnectDialog>,
    connect_auth: Option<crate::remote_connect::SshAuth>,
    install_session: Option<crate::install_session::InstallSession>,
    /// Background self-update watcher, present only on a remote-launched
    /// croft (gated by `CROFT_REMOTE_AUTOUPDATE`). Polls the install-stamp
    /// the local cross-build writes when it finishes shipping a newer
    /// binary, so the running croft can re-exec into it in place.
    update_watch: Option<crate::update_watch::UpdateWatch>,
    /// When the build marker was last checked: it is a file read, so at
    /// most once a second rather than every loop iteration.
    build_marker_checked: Option<std::time::Instant>,
    /// One-shot startup probe (#242): does the repo this binary was built
    /// from now sit at a different commit/dirty state than the binary has
    /// baked in? Local-only — a remote-launched croft is re-stamped by its
    /// launcher instead. Dropped once its verdict is drained.
    drift_probe: Option<crate::update_watch::DriftProbe>,
    /// The repo's current hash label when the probe found drift ("def456",
    /// "def456-dirty"). Arms the "Ctrl+Shift+F9 to rebuild" status-bar
    /// hint. Kept through a running rebuild — the Idle guards hide the hint
    /// while it runs, and a failure then re-arms the updater for a retry
    /// instead of silently dropping the offer.
    local_drift: Option<String>,
    /// Background `cargo install --path <repo>` reinstalling the local
    /// croft after the user took the drift hint's offer. Reported through
    /// the same UpdateEvent lifecycle as the remote watcher.
    self_install: Option<crate::update_watch::SelfInstall>,
    /// One-shot startup check (#333): is a newer release published than
    /// the version this binary carries? Local-only, throttled to a daily
    /// network request by its cache file. Dropped once its verdict lands.
    update_check: Option<crate::update_check::UpdateCheck>,
    /// A check the user asked for with Help: Update croft when nothing was
    /// on offer (#1844), and how it asks the network (stubbed in tests).
    manual_update_check: Option<crate::update_check::ManualCheck>,
    update_fetch: fn() -> Result<Option<crate::update_check::Release>, String>,
    /// The "vX available" popup, present from the offer landing until the
    /// user picks Update, Skip, or (once staged) Relaunch; Later only folds
    /// it into its status-bar pill.
    update_toast: Option<UpdateToast>,
    /// Whether this binary may update itself, or belongs to a package
    /// manager that must do it (#375). Read once at startup.
    install_source: crate::update_check::InstallSource,
    /// A background `cargo install --root <cache>/staged` of the offered
    /// release. Reported through the same UpdateEvent lifecycle as the
    /// remote watcher; the binary on PATH is untouched until Relaunch.
    staged_install: Option<crate::update_check::StagedInstall>,
    /// The staged release build's own lifecycle (#333). `update_status`
    /// belongs to the remote watcher and the drift rebuild; the two cells
    /// are never written by the other's producer, so a rebuild starting or
    /// failing after the release landed cannot disarm Relaunch, and the
    /// reverse. Readers that mean "any update" consult both.
    staged_status: UpdateStatus,
    update_status: UpdateStatus,
    /// When a background self-update is in progress, the instant it started.
    /// Drives the spinning update glyph in the status bar (and the redraw
    /// cadence that animates it). `None` whenever no update is running.
    update_spinner_start: Option<std::time::Instant>,
    /// Set when an update landed and croft should re-exec after the main
    /// loop unwinds and the alt-screen is surrendered. Read by `run`.
    pending_reexec: bool,
    overlays: OverlayManager,
    /// VS Code-style Cmd+F in-editor find overlay. None when closed.
    pub editor_find: Option<crate::widgets::editor_find::EditorFind>,
    /// Mode toggles (`Aa`, `ab`, `.*`, `AB`) owned by the editor find bar,
    /// kept separate from the Search sidebar so workspace regex mode never
    /// silently breaks in-file Ctrl+F (#947).
    pub editor_find_opts: crate::search::SearchOpts,
    /// Cmd+F find-in-terminal overlay: searches the active pane's grid +
    /// scrollback (like iTerm2 / Ghostty scrollback search). Reuses the
    /// editor find widget; the replace row is never shown. None when closed.
    pub terminal_find: Option<crate::widgets::editor_find::EditorFind>,
    /// Mode toggles (`Aa`, `ab`, `.*`) owned by the terminal find bar (#947).
    pub terminal_find_opts: crate::search::SearchOpts,
    /// The pane index `terminal_find` opened on. Find is bound to that pane
    /// like quick-select and copy mode: a gesture that activates a sibling
    /// closes it (per-frame invariant in `sync_focus_flags`), so its
    /// highlight and jump anchor never stray onto another pane's grid.
    terminal_find_pane: usize,
    /// The active terminal-find match as `(clock, abs_grid_line, col, len)`,
    /// the anchor next/prev navigation walks from — the line is stamped with
    /// the scroll-clock reading of the snapshot it was found in, and every
    /// use re-bases it first, so output streaming under an open find bar
    /// cannot leave navigation walking from a phantom row. None until the
    /// first match.
    terminal_find_match: Option<(i64, i32, usize, usize)>,
    /// Ctrl+Shift+Space quick-select hint mode on the active terminal pane
    /// (WezTerm's quick-select): every labelled match on the viewport plus
    /// the label prefix typed so far. None when the mode is off.
    pub terminal_quick_select: Option<QuickSelectState>,
    /// Durable cross-session command history (atuin's model): every
    /// finished command from a shell-integrated pane, with cwd / exit /
    /// duration / timestamp, persisted as JSONL under the config dir.
    pub command_history: crate::command_history::CommandHistory,
    /// Ctrl+Shift+H search popup over [`Self::command_history`]. None when
    /// closed.
    pub command_history_popup: Option<crate::widgets::history_popup::HistoryPopup>,
    /// Where the terminal-session snapshot lives
    /// (`terminal_sessions.json`); a field so tests point it at a tempdir.
    pub terminal_session_path: PathBuf,
    /// Whether a restore brings back plain panes whose shells have ended as
    /// fresh shells (#1458): only over SSH, where a dropped connection should
    /// come back to its panel. Locally they would return empty, so they stay
    /// closed.
    pub terminal_restore_respawns: bool,
    /// The most recent terminal-session persistence failure, latched by
    /// `save_terminal_session` and cleared by a later success; composed
    /// into structural-change statuses by `terminal_status` so a corrupt
    /// store is never silently ignored (#157/#158).
    terminal_store_error: Option<String>,
    /// The persisted folder-set store (#153); a field so tests redirect it.
    pub workspace_folders_path: PathBuf,
    /// A pane reorder is pending a session write. `move_terminal` runs once
    /// per motion report during a drag, and the write is a full
    /// read-modify-write of the session file plus a cwd syscall per pane, so
    /// it is marked here and flushed once per tick instead of inline.
    pub terminal_session_dirty: bool,
    /// True when startup skipped restoring the terminal session (e.g. `--zen`)
    /// and the user has not yet revealed, restored, or replaced the terminal
    /// panel; prevents quit or workspace re-root from pruning the saved record
    /// with the single deferred placeholder.
    pub(super) terminal_session_unrestored: bool,
    /// Ctrl+Shift+Y copy mode on the active terminal pane (WezTerm / tmux):
    /// vi keys walk a cursor through the scrollback, v / V / Ctrl+V select,
    /// y copies. None when the mode is off.
    pub terminal_copy_mode: Option<CopyModeState>,
    /// The user's terminal trigger set (`triggers.json`), pushed into every
    /// pane on the drain tick and swapped wholesale on config reload.
    pub triggers: std::sync::Arc<crate::triggers::TriggerSet>,
    /// The agents croft recognises in a pane's foreground (#344): built in
    /// plus `agents.json`, reloaded on save.
    agents: crate::agents::AgentTable,
    /// Agent transitions from the last sample, drained on the tick.
    agent_events: std::collections::VecDeque<crate::agents::AgentEvent>,
    /// User-defined problem matchers (#252): `matchers.json` (user config
    /// dir + workspace `.croft/`), batch-scanned at the FinishedCommand
    /// boundary alongside the built-in table. Swapped wholesale on reload.
    pub matchers: std::sync::Arc<crate::problem_matchers::MatcherSet>,
    /// The background-capable subset of `matchers`, pushed into every pane
    /// on the drain tick exactly like the trigger set.
    pub watch_set: std::sync::Arc<crate::problem_matchers::WatchSet>,
    /// tasks.json `problemMatcher` assignments: pane uid → the matcher the
    /// task running there declared. Exclusive for that pane's batch scans
    /// (VS Code's model: an explicit matcher replaces the defaults).
    task_matcher_by_pane:
        std::collections::HashMap<u64, std::sync::Arc<crate::problem_matchers::CompiledMatcher>>,
    /// Panes whose PROBLEMS batch a watch matcher currently owns. The
    /// watcher eventually exiting fires a FinishedCommand whose whole-
    /// history rescan would resurrect every error of every past cycle, so
    /// that one scan is skipped (the flag clears with it — the pane's next
    /// ordinary command scans normally).
    watch_published_panes: std::collections::HashSet<u64>,
    /// Problem batches whose `fileLocation` paths a worker is resolving
    /// (#1065), as they come back. See [`App::install_scanned_diags`].
    problem_paths: (
        std::sync::mpsc::Sender<bottom_panel::ResolvedProblems>,
        std::sync::mpsc::Receiver<bottom_panel::ResolvedProblems>,
    ),
    /// Each pane whose latest batch is still resolving, with that batch's
    /// ticket. Any install for the pane retires it, so a result that comes
    /// back late never replaces newer problems.
    problem_paths_pending: std::collections::HashMap<u64, u64>,
    /// The last ticket handed out.
    problem_paths_ticket: u64,
    /// The problem-paths worker's queue, started with its first batch.
    problem_paths_jobs: Option<std::sync::mpsc::Sender<bottom_panel::ProblemPathsJob>>,
    /// Broadcast input (Cmd+K I, iTerm2's Cmd+Opt+I): while on, shell-bound
    /// keystrokes and pastes in the terminal go to every pane instead of
    /// just the focused one. Session-scoped; never persisted.
    pub broadcast_input: bool,
    /// True while the "enable broadcast?" confirm popup is up (enabling is
    /// gated: the classic footgun is typing into panes you forgot were
    /// listening).
    pub pending_broadcast_enable: bool,
    /// A multi-line paste waiting on its confirm popup (#1274): written to
    /// the pane only once the user picks Paste or Paste as one line.
    pub pending_terminal_paste: Option<Vec<u8>>,
    /// Stable [`PtyTerminal::uid`] that requested `pending_terminal_paste`
    /// when it arrived asynchronously over the remote relay (#2967), so
    /// confirming after switching panes still writes to the requesting pane.
    pending_terminal_paste_target: Option<u64>,
    /// The `terminal_multiline_paste_warning` setting (#1274).
    pub multiline_paste_warning: crate::prefs::MultilinePasteWarning,
    /// A runnable fence waiting on the confirm popup (#353): destructive-
    /// looking blocks and `{confirm}` fences ask before they type.
    pending_run_block: Option<PendingRunBlock>,
    /// A command re-run waiting on explicit user confirmation before typing
    /// into the terminal pane.
    pending_rerun_command: Option<PendingRerunCommand>,
    /// Blocks whose output croft is still waiting for (#354).
    pending_captures: Vec<PendingCapture>,
    /// Captured output per fence, keyed by the pane name (which already
    /// encodes the document's path under the workspace) and the fence
    /// opener's source line. In memory for the session unless the fence
    /// said `{persist}`.
    block_outputs: std::collections::HashMap<(String, usize), crate::markdown::BlockOutput>,
    /// Paint the terminal panes' right-edge arrival-time gutter ("Terminal:
    /// Toggle Timestamps"). Session-scoped, off by default.
    pub show_terminal_timestamps: bool,
    /// Notification sinks from config.json `notifications` (#358).
    notifier: crate::notifications::Notifier,
    /// Compiled per-host pane accent rules from config.json `host_accents`.
    /// First match wins.
    host_accents: Vec<HostAccent>,
    /// Recently closed terminal panes parked for the undo-close grace window
    /// (Ghostty's undo, iTerm2's Undo Close Session): the PTY and child stay
    /// alive but hidden until Cmd+K ⇧T restores the newest or the tick reaps
    /// entries older than [`UNDO_CLOSE_GRACE`]. Newest last.
    pub closed_terminals: Vec<ClosedTerminal>,
    /// Panes being ended on background jobs ([`App::end_terminal`]): their
    /// shell's hang-up grace and the wait for their reader never stop the
    /// UI. The tick clears the finished ones; quitting waits for them all.
    ending_terminals: Vec<crate::jobs::Job<()>>,
    /// Recently closed editor tabs (VS Code "Reopen Closed Editor"): the
    /// path plus enough view state (pin, cursor, scroll) to restore the tab
    /// as it was. Newest last; Cmd+K ⇧W pops. Bounded at
    /// [`CLOSED_TAB_STACK_CAP`]; entries whose file has since vanished are
    /// skipped at reopen time.
    pub closed_tabs: Vec<ClosedTab>,
    /// VS Code-style Cmd+P / Ctrl+P quick-open file finder. None when
    /// the modal is closed.
    pub file_finder: Option<crate::widgets::file_finder::FileFinder>,
    /// Shared across picker lifetimes to cap outstanding directory reads.
    path_loader: crate::widgets::file_finder::PathLoader,
    /// Most-recently-used workspace folders and files (`recent.json`, #1498).
    pub(super) recent: crate::recent::RecentList,
    /// Writes `recent.json` off the UI thread.
    pub(super) recent_saver: crate::recent::Saver,
    /// Targets backing the currently open **File: Open Recent…** picker
    /// (`(is_folder, path)`), indexed by row `id`.
    pending_recent: Vec<(bool, PathBuf)>,
    /// The range the last hinted quick-open pick installed, and the file it
    /// was installed in: the next pick clears it if it is still the
    /// selection there, and nothing else, so a selection the user made by
    /// hand (or extended from it) survives a re-pick of the same file.
    quick_open_range: Option<(PathBuf, crate::widgets::editor::EditorSelection)>,
    /// VS Code-style Cmd+Shift+P / Ctrl+Shift+P command palette. None when
    /// the modal is closed.
    pub command_palette: Option<crate::widgets::command_palette::CommandPalette>,
    /// VS Code-style Cmd+Shift+O / Ctrl+Shift+O "Go to Symbol in Editor"
    /// picker (also Go to Line via a `:` prefix). None when the modal is closed.
    pub go_to_symbol: Option<crate::widgets::symbol_picker::SymbolPicker>,
    /// "Go to Symbol in Workspace" (`#` in Quick Open): query + merged
    /// `workspace/symbol` results across every running language server.
    pub workspace_symbols: Option<crate::widgets::workspace_symbols::WorkspaceSymbolPicker>,
    /// The newest `workspace/symbol` request id; stale replies are dropped.
    ws_symbols_request_id: Option<u64>,
    /// Armed by a picker keystroke; `workspace_symbols_dispatch_due` fires
    /// the request once the query has been still for the debounce window.
    ws_symbols_pending: Option<std::time::Instant>,
    /// Receiver for an in-flight MCP sidecar command's result (the off-thread
    /// worker delivers one [`crate::mcp::McpOutcome`] then disconnects). `None`
    /// when no extension command is running; polled each frame by `poll_mcp`.
    mcp_rx: Option<std::sync::mpsc::Receiver<crate::mcp::McpOutcome>>,
    /// While an extension command runs: when it started (drives the status-bar
    /// spinner frame) and its human label (the animated badge text). Both `None`
    /// when idle; set in `spawn_mcp_command`, cleared in `poll_mcp`.
    mcp_started: Option<std::time::Instant>,
    mcp_busy_label: Option<String>,
    /// "Debug: Attach to Python Process" picker (PEP 768). None when closed.
    /// Lists running CPython 3.14+ processes; selecting one spawns
    /// `pdb -p <pid>` in a PTY.
    pub process_picker: Option<crate::widgets::process_picker::ProcessPicker>,
    /// Name of the launch.json configuration F5 starts. `None` = the
    /// zero-config "Debug active file" behavior.
    selected_debug_config: Option<String>,
    /// Name of the compound F5 starts, when the last picker launch was a
    /// compound. Exclusive with `selected_debug_config`: a compound and a
    /// configuration may share a name, so one string cannot say which (#567).
    selected_debug_compound: Option<String>,
    /// A config launch parked behind its `preLaunchTask`: the task runs in
    /// its pane, and the FinishedCommand sweep launches (exit 0) or aborts
    /// (non-zero) when the matching command completes. Replaced by a newer
    /// F5, so only one launch can be pending.
    pending_debug_launch: Option<PendingDebugLaunch>,
    /// Active tasks.json `dependsOn` chains waiting for dependency tasks to
    /// finish before starting dependent tasks (#967).
    pending_task_chains: Vec<PendingTaskChain>,
    /// The `${input:…}` values a launch or task is asking for (#1424).
    input_run: Option<InputRun>,
    /// An attach launch waiting for the user to pick its process (#250):
    /// the resolved config and where it launches once `processId` is known.
    pending_attach: Option<(crate::dap::configs::ResolvedConfig, LaunchSlot)>,
    /// In-flight background `cargo test --no-run` for debug-a-test: the
    /// receiver yields the picked binary (or the build error) and the test
    /// name rides along for the launch. Drained per tick; a second request
    /// while one is pending is refused with a status line.
    pending_test_debug: Option<PendingTestDebug>,
    /// CodeLLDB and .NET launches building their programs on background
    /// threads (#1392): each receiver yields the executable (or the build
    /// error), and its config launches into its slot when it lands. One per
    /// compound member that builds; Stop Debugging drops them all.
    pending_program_launches: Vec<PendingProgramLaunch>,
    /// Debugger watch expressions (#112), in display order. Session-scoped.
    pub watch_exprs: Vec<String>,
    /// Latest evaluate result per expression: `(value, success)`.
    pub watch_vals: std::collections::HashMap<String, (String, bool)>,
    /// Non-zero `variablesReference` returned by the latest `evaluate` for
    /// structured watch results (#1405). Frame/stop-scoped.
    pub watch_refs: std::collections::HashMap<String, i64>,
    /// Watch expressions the user has expanded (#1405), keyed by expression so
    /// an expanded watch stays open and re-fetches children across stops even
    /// when the adapter mints a fresh `variablesReference`.
    pub watch_expanded: std::collections::HashSet<String>,
    /// The previous stop's values, for the changed-value highlight.
    watch_prev: std::collections::HashMap<String, String>,
    /// Armed by every `Stopped` event, consumed by the first
    /// `InspectionUpdated` that follows: the baseline rotates exactly once
    /// per stop. `InspectionUpdated` also fires for frame switches and
    /// variable expansions within the same stop, and rotating on those
    /// clobbered the baseline with the stop's own values — the changed
    /// highlight never fired (#112).
    watch_baseline_pending: bool,
    /// zoxide-backed Explorer jump popup (Cmd+Z). None when closed. Opens
    /// only from the Explorer pane, so it never collides with the editor's
    /// Cmd+Z undo.
    pub zoxide_jump: Option<crate::widgets::zoxide_jump::ZoxideJump>,
    /// True while the zoxide popup is picking a folder to ADD to the
    /// workspace (#147) rather than re-rooting; reset on close.
    pub zoxide_add_folder: bool,
    /// Lists the folder a path typed into the popup names (#949), for the
    /// newest query: a mount that does not answer holds up only the
    /// listing stuck on it, without a thread per key piling on.
    zoxide_path_lister: PathLister,
    /// Checks the folder an Enter in the popup takes, the highlighted row
    /// or a typed path, off the input thread (#949), for the newest Enter.
    zoxide_path_checker: PathChecker,
    /// The Enter waiting on [`Self::zoxide_path_checker`] (#949); closing
    /// the popup or editing the text lets go of it.
    zoxide_path_check: Option<WaitingEnter>,
    pub branch_picker: Option<crate::widgets::branch_picker::BranchPicker>,
    /// Why the branch picker is open, so its Enter dispatches the right
    /// verb (checkout vs merge vs rebase vs delete vs create-from base).
    pub branch_purpose: BranchPurpose,
    /// The switch local changes blocked (#925), with the repository it is
    /// in and the branch it was refused on (None when detached), while the
    /// Stash & Checkout picker offers a way through.
    blocked_switch: Option<(
        PathBuf,
        Option<String>,
        crate::widgets::branch_picker::BranchAction,
    )>,
    /// Single-line input modal for SCM ops that need a typed value
    /// (clone URL, branch rename, remote name/URL, tag name).
    pub input_prompt: Option<crate::widgets::input_prompt::InputPrompt>,
    /// Single-choice picker for SCM ops that act on one of a git-owned list
    /// (apply/pop/drop a stash, delete a tag, remove/push-to a remote).
    pub list_picker: Option<crate::widgets::list_picker::ListPicker>,
    /// Privileged control channel to this session's host when running under
    /// a persistent multiplayer session (docs/MULTIPLAYER.md); drives the
    /// participants picker's grant/revoke/disconnect actions. None outside
    /// a session host.
    pub session_channel: Option<crate::session_host::InnerChannel>,
    /// Roster last read from the session host's presence sidecar.
    pub session_participants: Vec<crate::session_host::Participant>,
    /// True after all participants have detached from the persistent session
    /// so the next reattach announces `"Reattached to the session"` instead of
    /// showing a stale `"A participant detached (0 attached)"` message (#977).
    session_detached_empty: bool,
    /// Whether the host's stale-image marker (#238) has already been
    /// announced, so the status hint fires once per session, not per poll.
    session_host_stale_seen: bool,
    /// The stale-client notice the current roster warrants (#626, #652), so
    /// it is raised once when it changes, not on every roster churn.
    session_stale_notice: Option<String>,
    /// Multiplayer: the participant whose keystrokes are currently flowing
    /// into this croft (from the host's typing attribution frames).
    session_typist: Option<u64>,
    /// Multiplayer: every participant's last-known caret, stashed when the
    /// typist changes and restored when they type again, so interleaved
    /// input drives per-participant carets in the shared buffer.
    session_carets: std::collections::HashMap<u64, SessionCaret>,
    /// Sidecar mtime at the last roster read, so the poll is a cheap stat.
    session_presence_mtime: Option<std::time::SystemTime>,
    /// Cadence gate for the presence poll (stat every 500ms, not every tick).
    last_session_presence_poll: std::time::Instant,
    /// Last instance metadata snapshot written to `<socket>.meta.json` (with
    /// `updated_unix` zeroed for equality checks so steady-state ticks never
    /// touch disk).
    session_meta_written: Option<crate::session_host::InstanceMeta>,
    /// The multiplayer session: relay, merge bases, peer carets, AI stream
    /// (see [`agents_collab::CollabState`]).
    collab: agents_collab::CollabState,
    /// The AI navigator's seat, pair record, host lock, turn and notes
    /// (see [`agents_collab::PairState`]).
    pair: agents_collab::PairState,
    /// A comment box to scroll into view on the next frame, once the
    /// snapshot that holds its new text has been merged.
    reveal_box: Option<u64>,
    /// The box whose reply the navigator is answering right now; its footer
    /// shows a waiting hint until the turn ends.
    reply_waiting: Option<u64>,
    /// Test seam: the kernel bridge Select Kernel starts, by kernel name
    /// (the real one runs Python).
    #[cfg(test)]
    #[allow(clippy::type_complexity)]
    kernel_start_override: Option<Box<dyn Fn(&str) -> crate::notebook_kernel::KernelSession>>,
    /// Rolling log of git commands croft has run and their summaries, shown
    /// read-only by the "Show Git Output" action (VS Code's Git channel).
    pub git_output_log: Vec<String>,
    /// Build diagnostics from the problem matchers (#119): finished-command
    /// output scanned into PROBLEMS entries, keyed by resolved file path.
    /// Paired with the producer that installed it (the pane uid, or
    /// `PROJECT_CHECK_ID` for the whole-project sweep). Without the pairing
    /// a re-run removed the whole entry and took the OTHER producer's rows
    /// with it, and the second producer to reach a file could not clear its
    /// own rows at all (#532).
    build_diagnostics:
        std::collections::HashMap<PathBuf, Vec<(u64, crate::widgets::problems::ProblemItem)>>,
    /// Which files each terminal pane contributed, keyed by the pane's
    /// STABLE uid (Vec positions shift on close/insert/reorder), so a
    /// pane's next scanned command replaces its previous run's diagnostics
    /// (VS Code clears a task's problems when the task re-runs).
    build_diag_files_by_pane: std::collections::HashMap<u64, Vec<PathBuf>>,
    /// Per-pane map from diagnostic `source` (matcher name) to what last
    /// produced its rows, so an unrelated command (`ls`, `git status`, `cd`)
    /// never wipes an earlier build's PROBLEMS (#948).
    build_diag_producers_by_pane:
        std::collections::HashMap<u64, std::collections::HashMap<String, BuildProducer>>,
    /// The HEAD a warned Undo Last Commit (#1350) is armed for: a commit
    /// already on its upstream is undone on the second ask at that HEAD.
    undo_pushed_commit_armed: Option<String>,
    /// What a warned Reset Current Branch to Here > Hard (#1627) is armed
    /// for: the repo root, the commit, and the working tree's
    /// [`crate::git::worktree_fingerprint`] when it warned. It runs on the
    /// second ask only while all three still match, so work made since the
    /// warning is warned about afresh.
    reset_hard_armed: Option<(PathBuf, String, String)>,
    /// True while the "Discard All Changes" confirmation modal is up.
    pub pending_discard_all: bool,
    /// Drop Stash, picked but not yet confirmed (#1128).
    pending_stash_drop: Option<PendingStashDrop>,
    /// Tabs opened via `croft edit --wait` (`git rebase -i`, `$EDITOR`): maps
    /// the canonicalized path to the waiting terminal pane's uid (when known),
    /// so closing the tab returns focus to that terminal pane (#1039).
    edit_wait_return_pane: std::collections::HashMap<PathBuf, Option<u64>>,
    /// The Replace All confirmation (#123): `(occurrences, files, dirty
    /// files to be skipped)` counted without writing; the modal shows them,
    /// Enter/Y commits, Esc cancels.
    pending_replace_all: Option<(usize, usize, usize)>,
    /// Exact dirty hit files that the pending Replace All will skip (#1052),
    /// named in the confirmation modal before writing.
    pending_replace_all_skipped: Vec<PathBuf>,
    /// Aliases that resolve outside the workspace, read-only for Replace All.
    pending_replace_all_outside: Vec<PathBuf>,
    /// Cached workspace file index. Built lazily on first Cmd+P and
    /// shared across reopens so repeated invocations are instant.
    file_finder_index: Option<std::sync::Arc<Vec<crate::file_index::FileEntry>>>,
    /// The background build of that index: App::new starts one that walks
    /// the workspace, so Cmd+P opens against the hot index instead of
    /// walking on the UI thread, and file changes start rebuilds. None once
    /// the index has landed, or the build's thread died (#2618), or no build
    /// was started.
    file_finder_index_job: Option<crate::jobs::Job<Vec<crate::file_index::FileEntry>>>,
    /// Set when a rebuild was requested while one was already in flight.
    /// poll_file_finder_index starts it once that one ends, landed or
    /// crashed (#2618), so a long-running rebuild (multi-GB monorepo) can
    /// never miss a later FS event that landed mid-walk.
    file_finder_index_dirty: bool,
    /// New files on their way into that index ahead of the rebuild they
    /// started (#3304).
    file_finder_new: search::NewFiles,
}

#[derive(Clone, Copy, Debug, Default)]
struct EditorVimChord {
    op: VimOp,
    count: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditorImageLayout {
    pub cell_x: u16,
    pub cell_y: u16,
    pub cell_w: u16,
    pub cell_h: u16,
    pub path: PathBuf,
    /// Which page of a PDF is baked into this overlay (1 for anything else).
    /// Part of the re-emit key so paging re-bakes on its own: without it the
    /// path and rect are unchanged on a page turn and the stale picture stays
    /// on screen unless every call site remembers to invalidate the layout.
    pub page: u32,
    /// Content stamp of the baked bytes ([`crate::widgets::editor::ImageView::generation`]).
    /// Part of the re-emit key so a file rebuilt on disk re-bakes even when
    /// the path, rect and page are all unchanged (a pdflatex rebuild lands
    /// on the same page the reader was on).
    pub generation: u64,
}

/// Re-emit key for the terminal pane's inline-image overlay: the cell rect
/// the picture occupies plus which image (per-pane `seq`) and pane it is.
/// Scrolling moves the anchor row, changing `cell_y` — a layout mismatch —
/// so the overlay clears and re-emits at the new position.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalImageLayout {
    pub cell_x: u16,
    pub cell_y: u16,
    pub cell_w: u16,
    pub cell_h: u16,
    pub seq: u64,
    pub pane: usize,
}

/// Markdown-preview inline image placement (#176): geometry plus the
/// bake identity (path + mtime), so an externally rewritten picture
/// re-bakes and a pure scroll reuses the payload.
#[derive(Clone, Debug, PartialEq)]
pub struct MarkdownImageLayout {
    pub cell_x: u16,
    pub cell_y: u16,
    pub cell_w: u16,
    pub cell_h: u16,
    pub path: PathBuf,
    pub mtime_ms: u128,
}

/// Cached full-document raster for the minimap. The expensive part (walking
/// every line's syntax spans) runs only when `sig` changes; scrolling reuses
/// `rgba` and just re-composites the viewport box on top.
struct MinimapBase {
    rgba: std::sync::Arc<Vec<u8>>,
    w: u32,
    h: u32,
    /// (path, edit_seq, canvas_w_px, canvas_h_px, bg, lines drawn,
    /// highlight generation) — a change rebakes. The lines drawn tell a
    /// symbol tab (#369) from its file's tab; the highlight generation moves
    /// when a syntax pass lands after its edit (#850).
    sig: MinimapSig,
}

/// Re-emit key for the minimap overlay. Differs from the base sig: the
/// viewport fields move on scroll (recomposite, no rebake), the cell fields
/// move on resize/layout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MinimapLayout {
    cell_x: u16,
    cell_y: u16,
    cell_w: u16,
    cell_h: u16,
    top: usize,
    rows: usize,
    total: usize,
    edit_seq: u64,
    /// The editor's `highlight_generation`: a background syntax pass that
    /// lands after the edit (#850) recolors the strip.
    highlight_generation: u64,
    side: MinimapSide,
    /// Theme editor bg; a change here (theme switch) forces a rebake.
    bg: (u8, u8, u8),
    /// Theme ambient glow + frame size when active; switching between flat
    /// black (Croft Loch) and glowing black (Croft Present) or resizing
    /// the window forces a rebake so the raster matches the editor's glow.
    glow: Option<(crate::theme::AmbientGlow, u16, u16)>,
    /// Active selection `(start_row, end_row)`; a change recomposites the band.
    selection: Option<(usize, usize)>,
    /// Which document and which of its lines the strip draws: a hash of
    /// the path (no per-frame allocation) and the drawn span, so switching
    /// between two tabs whose other fields agree (two same-length symbol
    /// tabs, #369, or two same-length files) still re-emits. A tab without
    /// a path is only ever the empty fallback left by closing the last
    /// tab, whose strip is the same for every one.
    doc: (u64, (usize, usize)),
}

/// One socket-poll result. `hits` is the pane-subtree scan that decides what to
/// surface; `listening` is every loopback port on the box, the only set that can
/// say a port has stopped. `None` when neither probe ran.
#[derive(Clone, PartialEq, Eq)]
struct PortPoll {
    scoped_complete: bool,
    hits: Vec<crate::port_detect::PortHit>,
    preview_servers: Vec<web_preview::Server>,
    listening: Option<std::collections::HashSet<u16>>,
}

/// The per-frame minimap overlays (everything not baked into the raster).
struct MinimapOverlay {
    /// First visible line, and number of visible lines (the viewport box).
    top: usize,
    rows: usize,
    total: usize,
    light: bool,
    /// Active selection `(start_row, end_row)`, marked by a thin left accent.
    selection: Option<(usize, usize)>,
    sel_rgb: (u8, u8, u8),
    /// Pixel height the lines are mapped into (top-aligned); `<= h` for short
    /// files so the viewport box and selection accent track the raster.
    content_h: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WelcomeLayout {
    cell_x: u16,
    cell_y: u16,
    cell_w: u16,
    cell_h: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScpUpload {
    pub alias: String,
    pub src: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingRemotePull {
    pub request_id: String,
    pub src_display: String,
    pub basename: String,
    pub dest_dir: PathBuf,
    pub started_at: std::time::Instant,
    pub kind: RemotePullKind,
    /// When a `Forward` pull was triggered by a loopback URL (e.g.
    /// `https://localhost:8443/docs?x=1#sec`), open this original URL
    /// rewritten to `127.0.0.1:<local_port>` once the tunnel comes up so the
    /// scheme, path, query and fragment are preserved.
    pub open_after_forward: Option<String>,
    /// True when a `Forward` pull targets remote IPv6 loopback (`[::1]`)
    /// rather than IPv4 (`127.0.0.1`).
    pub remote_ipv6: bool,
}

struct RemoteLaunch {
    host: String,
    path: Option<String>,
    adopted: Option<crate::remote::AdoptedMaster>,
}

/// A finished SARIF source download (#577).
struct SarifDownload {
    uri: String,
    /// 1-based position to open at.
    line: i64,
    col: i64,
    body: Result<Vec<u8>, String>,
}

fn split_at_char_count(s: &str, count: usize) -> (String, String) {
    let left: String = s.chars().take(count).collect();
    let right: String = s.chars().skip(count).collect();
    (left, right)
}

fn wrap_cells_variable_width(text: &str, first_width: u16, rest_width: u16) -> Vec<String> {
    let first_width = first_width.max(1) as usize;
    let rest_width = rest_width.max(1) as usize;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return vec![String::new()];
    }

    let mut lines = Vec::new();
    let mut current = String::new();
    for word in trimmed.split_whitespace() {
        let mut remaining = word.to_string();
        while !remaining.is_empty() {
            let width = if lines.is_empty() {
                first_width
            } else {
                rest_width
            };
            let sep = usize::from(!current.is_empty());
            let remaining_len = remaining.chars().count();
            let current_len = current.chars().count();
            if current_len + sep + remaining_len <= width {
                if sep == 1 {
                    current.push(' ');
                }
                current.push_str(&remaining);
                break;
            }
            if !current.is_empty() {
                lines.push(std::mem::take(&mut current));
                continue;
            }
            let (head, tail) = split_at_char_count(&remaining, width);
            lines.push(head);
            remaining = tail;
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    if lines.is_empty() {
        vec![String::new()]
    } else {
        lines
    }
}

/// Where Croft Loch's welcome stack puts each block, in rows from the top of
/// the welcome area. Computed by [`loch_welcome_plan`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LochWelcomePlan {
    /// The logo's first row and its height: one row for the text wordmark,
    /// 4..=14 for the picture.
    logo_y: u16,
    logo_h: u16,
    tagline_y: u16,
    /// The Start list's heading row, when the list shows.
    start_y: Option<u16>,
    /// The Take the Tour chip's row, when the Start list cannot show it.
    chip_y: Option<u16>,
    /// The release card's top row and height, and how many notes it shows
    /// whole (`notes == 0`: no card).
    card_y: u16,
    card_h: u16,
    notes: usize,
}

use crate::gradient::{GRAD_TL, GRAD_TR, POPUP_SEL_BG, paint_gradient_box, rgb_color};

/// A language server's `window/showMessageRequest` waiting for an answer
/// (#1599). Dropping it answers "no action".
struct LspQuestion {
    server: String,
    text: String,
    actions: Vec<lsp_types::MessageActionItem>,
    reply: LspAnswer,
}

/// An accepted completion waiting on the auto-import its server sends only
/// from `completionItem/resolve` (#928).
struct PendingCompletionResolve {
    request_id: u64,
    path: PathBuf,
    /// Where the accepted text begins; the import must end before it.
    start: (usize, usize),
    /// The caret after the accept, and a hash of the text before it.
    upto: (usize, usize),
    text_hash: u64,
    undo: ImportUndo,
}

fn open_url(url: &str) -> Result<()> {
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = std::process::Command::new("open");
        c.arg(url);
        c
    };
    #[cfg(target_os = "linux")]
    let mut cmd = {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(url);
        c
    };
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = std::process::Command::new("cmd");
        c.args(["/C", "start", "", url]);
        c
    };
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    let mut cmd = {
        let mut c = std::process::Command::new("open");
        c.arg(url);
        c
    };
    // Detach the opener's stdio: croft is on the alternate screen in raw
    // mode, and `open`/`xdg-open` chatter ("No application knows how to
    // open URL ...") would land straight on the grid.
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    cmd.spawn().with_context(|| format!("opening {url}"))?;
    Ok(())
}

/// Short label for this machine, shown as the origin of a remote port in the
/// PORTS panel (`⇄ build-box`). Resolved once via `hostname`, falling back to a
/// generic word so the column is never blank.
fn remote_host_label() -> String {
    static HOST: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    HOST.get_or_init(|| {
        std::process::Command::new("hostname")
            .output()
            .ok()
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .map(|s| s.trim().split('.').next().unwrap_or("remote").to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| String::from("remote"))
    })
    .clone()
}

/// The error line of the `Prompt` popup wrapped to a popup `width`: as many
/// rows as it needs, so a long path does not hide the reason after it (#3309).
fn prompt_error_rows(width: u16, error: Option<&str>) -> Vec<String> {
    error.map_or_else(Vec::new, |err| {
        crate::widgets::message_card::wrap(
            &format!("Error: {err}"),
            usize::from(width.saturating_sub(4)),
        )
    })
}

/// Where the single-line `Prompt` popup sits on a screen of `area`: centred,
/// a row taller for each row its error needs.
fn prompt_rect(area: Rect, error: Option<&str>) -> Rect {
    let width = area.width.saturating_sub(8).clamp(40, 80).min(area.width);
    let rows = prompt_error_rows(width, error).len();
    let height = 5u16.saturating_add(rows as u16).min(area.height);
    let x = (area.width.saturating_sub(width)) / 2 + area.x;
    let y = (area.height.saturating_sub(height)) / 2 + area.y;
    Rect {
        x,
        y,
        width,
        height,
    }
    .intersection(area)
}

/// The resize pointer for an editor seam: a vertical line between side-by-side
/// groups drags left and right.
fn seam_shape(dir: editor_layout::SplitDir) -> crate::pointer_shape::PointerShape {
    use crate::pointer_shape::PointerShape;
    match dir {
        editor_layout::SplitDir::Horizontal => PointerShape::ResizeCols,
        editor_layout::SplitDir::Vertical => PointerShape::ResizeRows,
    }
}

/// Set by [`run`] immediately before [`App::new`] on `--zen` launches so the
/// hidden startup terminal pane starts deferred without moving socket/pane
/// initialization out of `App::new`.
#[cfg(not(test))]
static DEFER_STARTUP_TERMINAL: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

impl App {
    pub fn new(root: PathBuf) -> Result<Self> {
        #[cfg(not(test))]
        let zen = DEFER_STARTUP_TERMINAL.swap(false, std::sync::atomic::Ordering::AcqRel);
        #[cfg(test)]
        let zen = false;
        // Reap any js-debug adapter tree a previous croft left orphaned (a
        // crash or force-quit skips `DapTransport`'s `Drop`, so the server +
        // its detached watchdog get reparented to init and linger). Runs on a
        // detached thread to stay off the time-to-first-frame critical path,
        // and is safe even while another croft session is live: only processes
        // reparented to init are touched. See `crate::dap::reaper`.
        crate::dap::reaper::reap_orphaned_js_debug_async(std::time::Duration::ZERO);
        let tree = FileTree::new_deferred_symlinks(root.clone());
        let tree_symlink_rx = Self::spawn_tree_symlink_probe(tree.take_pending_symlinks());
        let search = SearchPanel::new(root.clone());
        let remote = RemotePanel::new();
        let source_control = SourceControlPanel::new();
        let run_debug = RunDebugPanel::new();
        let extensions = crate::widgets::extensions::ExtensionsPanel::new();
        let outline = OutlinePanel::new();
        let open_editors = OpenEditorsPanel::new();
        let timeline = TimelinePanel::new();
        let mut dependencies = DependenciesPanel::new();
        // Detect the workspace's package ecosystems up front so the DEPENDENCIES
        // section's visibility, ⋯-menu entry, and header are correct before the
        // first sync tick. Re-detected on every re-root (see sync_explorer_panels).
        let dep_ecosystems = crate::dependencies::detect_ecosystems(&root);
        dependencies.set_header(crate::widgets::dependencies::header_label(&dep_ecosystems));
        // The active profile (#618) decides which settings, keybindings and
        // snippets files are read below, so it is chosen first. Never under
        // test: a developer's own profile choice must not leak into the suite.
        if !cfg!(test) {
            crate::profiles::activate_for_workspace(&root);
        }
        // Layered settings (#251): defaults ← user ← user-local ← workspace
        // layers of the primary root, one merged view. Warnings (refused
        // workspace keys, parse errors) land in the Settings OUTPUT channel.
        let merged_settings = crate::config_layers::load_merged(Some(&root));
        for w in &merged_settings.warnings {
            crate::output::push("Settings", crate::output::OutputLevel::Warn, w);
        }
        let loaded_prefs = merged_settings.prefs.clone();
        // Built with the defaults, then given the loaded settings by the one
        // apply step a reload also runs, at the end of this function: a
        // setting read here and missed on reload would show at once
        // (#2062 settings card step 2). `settings_to_build_with` names the
        // few that hold their loaded value while the App is built, and why.
        let built = settings_to_build_with(&loaded_prefs);
        // Before the first pane opens below: it takes its settings from here,
        // reading no settings file of its own (#2905).
        crate::widgets::terminal::publish_pane_settings(&loaded_prefs);
        let data_dir =
            (!cfg!(test)).then(|| user_data_dir(&croft_cache_dir(), &crate::paths::state_dir()));
        let notes_path = data_dir
            .as_deref()
            .map(|dir| crate::sticky_notes::Notes::store_path(dir, &root));
        if !cfg!(test) {
            crate::i18n::init(loaded_prefs.locale.as_deref());
        }
        // Seed the log view's opening default from the saved preference
        // BEFORE any log can be opened (#466): the toggle keeps the two in
        // step afterwards, but a startup that set only `App::log_highlight`
        // opened the first log highlighted despite a saved opt-out. Test-
        // inert like the keymap and matcher loads below: the suite builds
        // hundreds of apps on parallel threads, and an unguarded write to
        // the process-wide default from each would race the tests that
        // read it; those call `seed_log_highlight_default` explicitly.
        seed_log_highlight_default_at_startup(!built.disable_log_highlight);
        // Same treatment for keybindings: a row croft refused (an unknown
        // command id, a gesture that can never fire, a reserved bare click)
        // used to vanish silently, which reads as croft being broken rather
        // than the binding being wrong (#259).
        // Under test an empty keymap, exactly like the matcher set below: the
        // developer's real keybindings.json must never steer app tests. That
        // mattered less when a user keymap only rebound key chords, which no
        // test dispatches; a mouse row now gates an early return at the top
        // of `handle_mouse` that every mouse test flows through, so one line
        // in a file the suite does not control could redirect thousands of
        // tests. Tests that want a keymap assign `app.keymap` themselves.
        let loaded_keymap = if cfg!(test) {
            crate::keymap::Keymap::default()
        } else {
            crate::keymap::Keymap::load(&crate::keymap::keybindings_path())
        };
        // `Keymap::load` already reports its own warnings to OUTPUT ·
        // Keybindings, so nothing to do here.
        // Problem matchers (#252). Under test an empty set: the developer's
        // real matchers.json must never steer app tests; tests inject their
        // own. Compile warnings surface once, in OUTPUT · Matchers.
        let matchers = std::sync::Arc::new(if cfg!(test) {
            crate::problem_matchers::MatcherSet::default()
        } else {
            crate::problem_matchers::MatcherSet::load(
                &crate::problem_matchers::matchers_path(),
                Some(&crate::problem_matchers::workspace_matchers_path(&root)),
            )
        });
        for w in &matchers.warnings {
            crate::output::push("Matchers", crate::output::OutputLevel::Warn, w);
        }
        let watch_set = std::sync::Arc::new(matchers.watch_set());
        crate::startup_trace::mark("settings, keymap and matchers loaded");
        let explorer_views = ExplorerViewVisibility::from_prefs(built.explorer_views);
        let disabled_extensions = loaded_prefs.disabled_extensions.clone();
        // Under test only the bundled set: an extension the developer added
        // must never steer app tests; a test adds what it needs.
        let installed_extensions = if cfg!(test) {
            crate::mcp::catalog::bundled_ids()
        } else {
            crate::mcp::catalog::installed_ids(&crate::ext_manifest::user_extensions_dir())
        };
        let (history_done_tx, history_done_rx) = std::sync::mpsc::channel();
        let (project_hint_tx, project_hint_rx) = std::sync::mpsc::channel();
        let (test_jump_tx, test_jump_rx) = std::sync::mpsc::channel();
        let (blame_tx, blame_rx) = std::sync::mpsc::channel();
        let (git_gutter_tx, git_gutter_rx) = std::sync::mpsc::channel();
        let editor = EditorTabs::new();
        // Bound before the first pane, so that pane's shell carries the
        // socket like every later one. `spawn_with_preamble` reads
        // `view_ipc::SOCK_PATH` at spawn time, so this ordering is what
        // decides whether the startup pane can use `croft view` at all (#362).
        let view_listener = Self::bind_view_socket();
        // A second croft on the same workspace finds the socket live and
        // leaves it to the first: one editor answers a workspace's agents.
        let (hook_listener, hook_bind_error) = if cfg!(test) {
            (None, None)
        } else {
            match crate::agent_approval::bind(&root) {
                Ok(listener) => (Some(listener), None),
                Err(e) => (None, hook_bind_status(&e)),
            }
        };
        let view_bind_error = VIEW_BIND_ERROR.lock().unwrap().take();
        crate::startup_trace::mark("sockets bound");
        // Persisted layout preferences (Customize Layout popup). Skipped under
        // test so the suite never reads/writes the developer's ~/.config,
        // mirroring the theme load above.
        let layout_prefs = if cfg!(test) {
            crate::prefs::LayoutPrefs::default()
        } else {
            loaded_prefs.layout
        };
        let term = if (zen || layout_prefs.hide_terminal_on_start) && !cfg!(test) {
            PtyTerminal::deferred(&root)
        } else {
            PtyTerminal::new(&root).context("spawning terminal")?
        };
        crate::startup_trace::mark("terminal shell spawned");

        // Background git worker: every `git status` / `git status
        // --porcelain` shell-out goes through this channel instead of
        // running on the UI thread. The very first request seeds the
        // status-bar badge; subsequent ones come from the FS watcher
        // and from sidebar-icon clicks (see `refresh_source_control`,
        // `refresh_git_status_debounced`). Removes the 15-50 ms
        // input-to-paint stall that used to fire on every Source
        // Control click.
        let git = GitWorker::spawn(root.clone());

        let welcome = WelcomeState::new();
        let ext_index_refresh = Some(crate::mcp::registry_index::spawn_refresh());

        let (search_query_tx, search_query_rx) = std::sync::mpsc::channel();
        let (search_results_tx, search_results_rx) = std::sync::mpsc::channel();
        let search_root = root.clone();
        std::thread::spawn(move || {
            crate::search::search_worker_loop(search_root, search_query_rx, search_results_tx);
        });
        // Pre-build the Cmd+P file index on a background job so the
        // first Cmd+P keystroke does not stall the UI for the length of a
        // workspace walk (a home folder's included), started after the
        // first frame. open_file_finder calls poll_file_finder_index to
        // take it; if no thread can start, the first Cmd+P walks instead.
        let index_root = root.clone();
        let file_finder_index_job = crate::jobs::Job::spawn(
            FILE_INDEX_THREAD,
            crate::jobs::Start::AfterFirstFrame,
            move || crate::file_index::build_file_index(&index_root),
        )
        .ok();
        let fs_watch = FsWatch::spawn(&root, &tree);
        crate::startup_trace::mark("file watcher started");
        let session = HostSession::from_env();
        let persistence_warning = remote_persistence_status(session.is_remote, session.persistent);
        let terminal_restore_respawns = session.is_remote;
        let mut app = Self {
            tree,
            tree_symlink_rx,
            search,
            remote,
            source_control,
            commit_graph: crate::widgets::commit_graph::CommitGraphPanel::new(),
            graph_revspec: None,
            graph_fetch: None,
            graph_refetch_queued: false,
            run_debug,
            testing: crate::widgets::testing::TestingPanel::new(),
            codeql: crate::widgets::codeql::CodeqlPanel::new(),
            test_worker: crate::startup_trace::after(
                "test runner started",
                crate::testing::worker::TestWorker::spawn(root.clone()),
            ),
            test_run_status: None,
            last_test_run: None,
            pane_run_statuses: Vec::new(),
            extensions,
            vscode_listed: Vec::new(),
            disabled_extensions,
            installed_extensions,
            // Built from `loaded_keymap` above, which applies the same
            // cfg!(test) guard main landed here independently: the
            // developer's real keybindings.json must never steer app tests.
            // Hoisted rather than inlined so the parse warnings can be
            // reported once, in OUTPUT · Keybindings.
            keymap: loaded_keymap,
            last_mouse_pos: None,
            pointer_pos: None,
            tab_click_target: None,
            macro_recording: None,
            macro_last: None,
            macro_registers: crate::startup_trace::after(
                "macros loaded",
                crate::macros::load(&crate::macros::macros_path()),
            ),
            macro_replaying: false,
            macros_path: crate::macros::macros_path(),
            config_watch: crate::startup_trace::after(
                "settings watcher set up",
                crate::config_sync::ConfigWatch::new(config_watch_paths(&merged_settings.chain)),
            ),
            snippets: crate::startup_trace::after(
                "snippets loaded",
                load_all_snippets([root.as_path()]),
            ),
            format_on_save: built.format_on_save,
            code_actions_on_save: built.code_actions_on_save.clone(),
            default_formatter: built.default_formatter.clone(),
            language_formatters: built.language_formatters.clone(),
            foreign_formatters_noted: std::collections::BTreeSet::new(),
            language_prefs: built.languages.clone(),
            copy_on_select: built.copy_on_select,
            multi_cursor_persist: built.multi_cursor_persist.0,
            files_exclude: Vec::new(),
            files_associations: std::collections::BTreeMap::new(),
            files_associations_roots: Vec::new(),
            files_encoding: None,
            python_interpreter_status: String::from(" python3 "),
            python_interpreter_statuses: std::collections::HashMap::new(),
            python_interpreters_by_root: std::collections::HashMap::new(),
            python_interpreter_jobs: std::collections::HashMap::new(),
            python_interpreter_setting: None,
            pending_python_interpreters: Vec::new(),
            python_picker_root: None,
            python_roots_deferred: Vec::new(),
            kernel_pythons: std::collections::HashMap::new(),
            picked_kernels: std::collections::HashMap::new(),
            log_highlight: !built.disable_log_highlight,
            secret_redaction: !built.disable_secret_redaction,
            redaction_reveal_until: None,
            auto_save: built.auto_save,
            auto_save_on_focus_change: built.auto_save_on_focus_change,
            last_focus_signature: None,
            save_after_format: None,
            save_after_format_buffer: None,
            save_after_format_auto: false,
            auto_format_save_queue: std::collections::VecDeque::new(),
            prettier_job: None,
            prettier_job_buffer: None,

            format_save_deadline: None,
            outline,
            open_editors,
            timeline,
            agent_lane_panel: crate::widgets::agent_lane::AgentLanePanel::new(),
            lane_change_counts: std::collections::HashMap::new(),
            lane_count_job: None,
            lane_counts_deferred: false,
            pre_agent_buffers: std::collections::HashMap::new(),
            pre_agent_dirs: None,
            pre_agent_jobs: Vec::new(),
            pending_ledgers: std::collections::HashMap::new(),
            pre_agent_token: 0,
            dependencies,
            dep_ecosystems,
            explorer_views,
            settings_chain: merged_settings.chain,
            settings_provenance: merged_settings.provenance,
            applied_settings: built.clone(),
            timeline_fetch: None,
            codeql_jobs: codeql::CodeqlJobs::new(built.codeql_cli_path.clone()),
            history_done_rx,
            history_done_tx,
            project_check: None,
            project_check_announce: false,
            // Armed without looking for a tsconfig.json: that is the check's
            // own thread's job, once it is due, after the first frame.
            project_check_auto_due: Self::startup_project_check_due(&built.problems_project_scope),
            project_check_auto_too_large: false,
            project_check_auto_limit: Self::PROJECT_CHECK_AUTO_MAX_FILES,
            project_check_rows: 0,
            project_check_extra: Vec::new(),
            project_hint_rx,
            project_hint_tx,
            project_check_hinted: false,
            problems_project_scope: Self::project_scope_mode(&built.problems_project_scope)
                .to_string(),
            build_column_unit: crate::build_matchers::ColumnUnit::from_pref(
                &built.build_column_unit,
            ),
            last_problem_jump: None,
            test_jump_rx,
            test_jump_tx,
            timeline_fetched: None,
            timeline_target: None,
            nested_repo_scan: None,
            blame_rx,
            blame_tx,
            blame_gen: 0,
            blame_in_flight: None,
            blame_refetch_queued: false,
            blame_fetched: None,
            blame_fetched_seq: None,
            blame_hover: None,
            git_gutter_rx,
            git_gutter_tx,
            git_gutter_gen: 0,
            git_gutter_in_flight: std::collections::HashMap::new(),
            git_net_job: None,
            git_signing: None,
            git_view_job: None,
            git_file_lookup: None,
            git_file_queue: std::collections::VecDeque::new(),
            vim_mode_pref: false,
            inline_blame_enabled: !built.disable_inline_blame,
            provenance_overlay: false,
            indent_guides_enabled: !built.disable_indent_guides,
            home_walks_rows: built.home_walks_wrapped_rows,
            word_wrap: built.word_wrap,
            bracket_colors_enabled: !built.disable_bracket_colors,
            whitespace_mode: crate::widgets::editor::WhitespaceMode::from_pref(
                &built.render_whitespace,
            ),
            rulers: crate::widgets::editor::normalize_rulers(&built.rulers),
            line_numbers: crate::widgets::editor::LineNumbers::from_pref(&built.line_numbers),
            diff_ws_default: crate::widgets::diff::DiffWhitespace::from_config(
                &built.diff_ignore_whitespace,
            ),
            inline_values_enabled: !built.disable_inline_values,
            save_before_debug: !built.disable_save_before_debug,
            quick_open_preview: built.quick_open_preview,
            auto_close_pairs: !built.disable_auto_close_pairs,
            paste_reindent: !built.disable_paste_reindent,
            save_cleanup: crate::widgets::editor::SaveCleanup::from_prefs(&built),
            indent_prefs: built.indentation,
            inlay_hints_enabled: !built.disable_inlay_hints,
            // Keep the suite off the user's real ~/.config/croft/history: a
            // per-process temp root in test builds, the real dir otherwise.
            history_root: if cfg!(test) {
                std::env::temp_dir().join(format!("croft-test-history-{}", std::process::id()))
            } else {
                crate::history::history_dir()
            },
            history_restore: None,
            history_restore_seats: Default::default(),
            history_restore_target: None,
            deps_fetch: None,
            deps_fetched: None,
            deps_refresh_at: None,
            deps_refetch_queued: false,
            voice_handle: None,
            voice_canceling: false,
            voice_ready: None,
            editor,
            editor_layout: editor_layout::EditorLayout::single(),
            breadcrumbs_cache: None,
            sticky_cache: None,
            force_save_armed: false,
            sudo_save_armed: None,
            pending_sudo_saves: Vec::new(),
            terminals: vec![term],
            active_terminal: 0,
            perf: PerfHud::default(),
            screencast: Screencast::default(),
            roots: crate::workspace::WorkspaceRoots::single(root.clone()),
            sidebar_view: SidebarView::Explorer,
            sidebar_areas: SidebarAreas::default(),
            // Read the persisted theme from the real config only outside tests;
            // under test fall back to the default so the suite stays hermetic
            // and never depends on (nor mutates) the developer's ~/.config. This
            // mirrors the cfg!(test) write-skip in `apply_theme`.
            theme: if cfg!(test) {
                crate::theme::Theme::default()
            } else {
                built.theme()
            },
            theme_preview_origin: None,
            focus: Pane::Tree,
            show_tree: true,
            show_terminal: !layout_prefs.hide_terminal_on_start,
            terminal_maximized: false,
            activity_bar_visible: layout_prefs.activity_bar,
            status_bar_visible: layout_prefs.status_bar,
            side_bar_position: layout_prefs.side_bar_position,
            secondary_side_bar_visible: layout_prefs.secondary_side_bar,
            panel_alignment: layout_prefs.panel_alignment,
            quick_input_position: layout_prefs.quick_input_position,
            centered_layout: layout_prefs.centered_layout,
            zen_center_layout: layout_prefs.zen_center_layout,
            zen_centered: false,
            centered_layout_width: layout_prefs.centered_layout_width,
            hide_terminal_on_start: layout_prefs.hide_terminal_on_start,
            zen_esc_at: None,
            zen_hint_until: None,
            sidebar_auto_hide: built.sidebar_auto_hide,
            sidebar_auto_hide_suspended: false,
            sidebar_pinned_open: false,
            sidebar_dwell: SidebarDwell::default(),
            pre_zen: None,
            layout_icon_areas: LayoutIconAreas::default(),
            status: match (
                merged_settings.user_config_error.as_deref(),
                hook_bind_error,
            ) {
                (Some(error), _) => settings_not_loaded_status(error),
                (None, Some(hook)) if view_bind_error.is_none() => hook,
                _ => view_status(view_bind_error.as_deref()),
            },
            persistence_warning,
            quit: false,
            drop_to_local: false,
            session,
            context_menu: None,
            context_menu_editor_owner: None,
            crumb_filter: (String::new(), Vec::new()),
            prompt: None,
            fs_watch,
            fs_watch_extra: Vec::new(),
            git_extra: Vec::new(),
            active_scm_root: root.clone(),
            scm_pin: None,
            scm_follow_root: root.clone(),
            active_test_root: root.clone(),
            test_root_follow: None,
            test_root_pending: None,
            workspace_loader: workspace_load::loader(),
            lane_launches: Vec::new(),
            workspace_load: None,
            workspace_file: None,
            git_head_oids: std::collections::BTreeMap::new(),
            git,
            cursor_blink: CursorBlink::new(),
            overwrite_mode: false,
            caret_style_sent: (false, false),
            editor_click: ClickTracker::default(),
            tree_click: ClickTracker::default(),
            explorer_preview_on_move: false,
            terminal_click: ClickTracker::default(),
            modified_click: ModifiedClickTracker::default(),
            ports_click: ClickTracker::default(),
            gesture: None,
            secondary_outline: Default::default(),
            welcome,
            ext_index_refresh,
            ext_index_manual_refresh: false,
            ext_adds: Vec::new(),
            ext_failures: Default::default(),
            ext_updates: Default::default(),
            ext_programs: crate::ext_host::Programs::new(
                crate::ext_payload::store_dir().unwrap_or_default(),
            ),
            table_asks: Vec::new(),
            unopened_tables: Vec::new(),
            offered_viewers: Default::default(),
            search_query_tx,
            search_refresh: search_refresh::SearchRefresh::default(),
            search_results_rx,
            cell_pixel: None,
            chrome_bake: None,
            chrome_shown: None,
            chrome_bake_next: None,
            welcome_bake: None,
            last_pdf_wheel: None,
            activity_badges: Default::default(),
            problems_badge_count: 0,
            problems_badge_cell: None,
            inline_protocol: crate::iterm2_inline::detect_inline_image_protocol(),
            sixel_supported: false,
            pointer_shapes: false,
            pointer_shape_names: Default::default(),
            pointer_shape: crate::pointer_shape::PointerShape::Arrow,
            resize_repaint_needed: false,
            minimap: inline_images::MinimapState::new(layout_prefs.minimap),
            picture_cover: popups::PictureCover::default(),
            chrome_sent: std::collections::HashMap::new(),
            chrome_seen: std::collections::HashSet::new(),
            clipboard_reader: read_system_clipboard,
            remote_launch: None,
            pending_remote_launch_host: None,
            pending_remote_launch_path: None,
            ssh_offer: None,
            ssh_offer_seen: std::collections::BTreeMap::new(),
            remote_offer_disabled: built.disable_remote_offer,
            remote_offer_excluded: built.remote_offer_excluded_hosts.clone(),
            fleet_groups: built.fleet_groups.clone(),
            fleet_timeout_secs: built.fleet_timeout_secs,
            code_scanning: built.code_scanning,
            code_scan_seen: None,
            code_scan_list: None,
            code_scan_fetch: None,
            remote_offer_refused: crate::startup_trace::after(
                "refused remote hosts read",
                crate::remote::load_refused_hosts(
                    &crate::remote::refused_hosts_path(&croft_cache_dir()),
                    std::time::SystemTime::now(),
                ),
            ),
            lane_agent: built.lane_agent.clone(),
            color_depth: built
                .color_depth
                .as_deref()
                .and_then(crate::color_depth::ColorDepth::from_setting)
                .unwrap_or_else(|| {
                    crate::color_depth::ColorDepth::detect(|name| std::env::var(name).ok())
                }),
            underline_colors: crate::color_depth::underline_colors_supported(|name| {
                std::env::var(name).ok()
            }),
            lane_panes: std::collections::BTreeMap::new(),
            tree_clipboard: None,
            explorer_undo: explorer_undo::ExplorerUndoStack::default(),
            #[cfg(test)]
            explorer_trash_dir: None,
            tree_typeahead: None,
            compare_anchor: None,
            last_frame_area: Rect::default(),
            last_sidebar_area: None,
            pending_scp_uploads: Vec::new(),
            pending_remote_pulls: Vec::new(),
            pending_relay_copies: Vec::new(),
            view_listener,
            hook_listener,
            hook_root: root.clone(),
            approvals: std::collections::VecDeque::new(),
            approval_check: None,
            approval_ui: None,
            approval_edit: None,
            approval_merge_into: None,
            notebook_kernels: std::collections::HashMap::new(),
            notebook_install: None,
            kernel_listing: None,
            kernel_choice: None,
            coverage_at: None,
            coverage_lens_path: None,
            coverage_install: None,
            view_drain_budget: std::time::Duration::from_millis(20),
            pending_local_open: None,
            pending_discard: None,
            pending_unsaved_scm: None,
            remote_tag_root: None,
            scm_unsaved_cleared: false,
            scm_after_format_save: None,
            pending_revert_hunk: None,
            pending_unsaved: None,
            exit_after_saves: None,
            pending_lossy_save: None,
            remote_handoff_ok: None,
            hot_exit_dir: data_dir.as_deref().map(|dir| dir.join("hot-exit")),
            hot_exit_written: None,
            hot_exit_retry_at: None,
            auto_save_retry_at: None,
            test_watch_runner_retry_at: None,
            hot_exit_consumed: Vec::new(),
            hot_exit_unremoved: Vec::new(),
            exit_notes: Vec::new(),
            session_dir: data_dir.as_deref().map(|dir| dir.join("sessions")),
            restore_editors: !loaded_prefs.disable_editor_restore,
            saved_folders: None,
            saved_session: None,
            closed_bookmarks: std::collections::HashMap::new(),
            closed_breakpoints: std::collections::HashMap::new(),
            marks_save_due: None,
            marks_writer: None,
            marks_written: None,
            marks_base: Default::default(),
            early_clears: Default::default(),
            launch_after_marks: None,
            run_tasks: Vec::new(),
            last_task: None,
            last_task_root: PathBuf::new(),
            pending_terminal_warning: false,
            message_card: None,
            default_branch_label: None,
            default_branch_ask: None,
            trust_local_browser: false,
            sidebar_width: SIDEBAR_WIDTH_DEFAULT,
            terminal_height: None,
            editor_seams: Vec::new(),
            editor_layout_area: Rect::default(),
            sidebar_splitter_x: None,
            terminal_splitter_y: None,
            last_panel_area: None,
            // From the merged settings read above, as a reload takes them
            // (#2920): reading `config.json` again here missed
            // `config.local.json` and cost a second read before the first frame.
            consented_extensions: built.mcp_consented.clone(),
            coloring_due: true,
            prompted_manifest: None,
            consented_manifests: built.mcp_consented_manifests.clone(),
            config_dir: crate::paths::config_dir(),
            settings_profile: if cfg!(test) {
                None
            } else {
                crate::profiles::active()
            },
            scrollback_dir: crate::paths::dirs_cache_croft().join("scrollback"),
            terminal_rail_scroll: 0,
            terminal_rail_revealed: None,
            terminal_pane_maximized: false,
            bottom_panel_tab: BottomPanelTab::Terminal,
            problems: crate::widgets::problems::ProblemsPanel::new(),
            output: crate::widgets::output::OutputPanel::new(),
            ports: crate::widgets::ports::PortsPanel::new(),
            web_previews: Vec::new(),
            storybook: None,
            preview_setup: None,
            captures: crate::widgets::captures::CapturesPanel::new(),
            port_toast: None,
            port_poll_cadence: crate::port_detect::PollCadence::new(std::time::Instant::now()),
            port_poll_previous: None,
            port_poll_pids: Vec::new(),
            port_poll_output_bytes: 0,
            port_poll: None,
            fleet_run: None,
            fleet_command: String::new(),
            fleet_hosts: Vec::new(),
            fleet_timeout: None,
            last_label_refresh: std::time::Instant::now(),
            label_pass: None,
            panel_hits: PanelHitAreas::default(),
            pointer_cell: None,
            hovered_activity_icon: None,
            hovered_layout_icon: None,
            osk: None,
            osk_auto: crate::iterm2_inline::detect_osk_auto(),
            last_content_width: 0,
            last_content_height: 0,
            lsp: language_servers::LspState::new(crate::startup_trace::after(
                "language server manager built",
                match crate::lsp::LspManager::new_with_disabled(
                    root.clone(),
                    &loaded_prefs.disabled_extensions,
                    !cfg!(test),
                ) {
                    Ok(m) => Some(m),
                    Err(e) => {
                        eprintln!("lsp manager init failed: {e}");
                        None
                    }
                },
            )),
            shell_lint_notice_shown: false,
            tool_search_path: std::env::var_os("PATH"),
            problems_open_set: std::collections::BTreeSet::new(),
            markdown_lint_last_seen: std::collections::HashMap::new(),
            live_run_files: std::collections::HashSet::new(),
            live_run_sent: std::collections::HashMap::new(),
            live_run_runner: None,
            md_scroll_synced: None,
            code_lens_enabled: true,
            function_breakpoints: Vec::new(),
            screen_reader: built.screen_reader,
            software_cursor_blink: built.software_cursor_blink,
            screen_reader_command: built.screen_reader_command.clone(),
            announcer: crate::a11y::Announcer::default(),
            announce_pos: None,
            last_frame_cursor: None,
            a11y_event: None,
            debug: debugger::DebugState::new(),
            term_suggest_enabled: true,
            term_suggestion: None,
            shortcut_capture: None,
            inline_enabled: false,
            inline_worker: None,
            inline_config: None,
            inline_job: None,
            inline_lsp: None,
            inline_asked: None,
            inline_backoff_until: None,
            inline_next_id: 0,
            keybindings_file: if cfg!(test) {
                std::env::temp_dir().join(format!(
                    "croft-test-keybindings-{}-{}.json",
                    std::process::id(),
                    TEST_KEYBINDINGS_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                ))
            } else {
                crate::keymap::keybindings_path()
            },
            search_editor_job: None,
            code_lens_requested: std::collections::HashMap::new(),
            sarif_diag_signature: Vec::new(),
            sarif_added_polled: None,
            sarif_step_signature: None,
            sarif_published: Vec::new(),
            completion: completion::CompletionState::new(),
            editor_vim_chord: EditorVimChord::default(),
            cmd_k_leader: None,
            cmd_k_miss_note: None,
            kitty_keys: false,
            kitty_keyboard_supported: false,
            legacy_ctrl_punct: false,
            vim: crate::vim::VimState::new(),
            vim_last_find: None,
            vim_visual_line: false,
            vim_extra: vim_ops::VimAppState::default(),
            shortcuts_modal: None,
            settings_editor: None,
            status_hits: StatusHitAreas::default(),
            status_logged: String::new(),
            status_wide: false,
            connect_dialog: None,
            connect_auth: None,
            install_session: None,
            update_watch: None,
            build_marker_checked: None,
            drift_probe: None,
            local_drift: None,
            self_install: None,
            update_check: None,
            manual_update_check: None,
            update_fetch: if cfg!(test) {
                || Err(String::from("tests never ask the network"))
            } else {
                crate::update_check::fetch_latest_checked
            },
            update_toast: None,
            install_source: crate::update_check::current_install_source(),
            staged_install: None,
            staged_status: UpdateStatus::Idle,
            update_status: UpdateStatus::Idle,
            update_spinner_start: None,
            pending_reexec: false,
            overlays: {
                let mut overlays = OverlayManager::default();
                overlays.welcome.mark_dirty();
                overlays.hero.mark_dirty();
                overlays.activity.mark_dirty();
                overlays
            },
            editor_find: None,
            editor_find_opts: crate::search::SearchOpts::default(),
            terminal_find: None,
            terminal_find_opts: crate::search::SearchOpts::default(),
            terminal_find_pane: 0,
            terminal_find_match: None,
            terminal_quick_select: None,
            // Under test, both durable stores point at per-process scratch
            // files so app tests that run commands or split panes can never
            // touch (or race on) the user's real history / session files;
            // tests that exercise the stores inject their own paths.
            command_history: crate::startup_trace::after(
                "command history read",
                crate::command_history::CommandHistory::load(&if cfg!(test) {
                    std::env::temp_dir().join(format!(
                        "croft-test-command-history-{}.jsonl",
                        std::process::id()
                    ))
                } else {
                    crate::command_history::history_path()
                }),
            ),
            command_history_popup: None,
            terminal_session_dirty: false,
            terminal_session_unrestored: false,
            terminal_store_error: None,
            terminal_restore_respawns,
            terminal_session_path: if cfg!(test) {
                std::env::temp_dir().join(format!(
                    "croft-test-terminal-sessions-{}.json",
                    std::process::id()
                ))
            } else {
                crate::terminal_session::path()
            },
            workspace_folders_path: if cfg!(test) {
                std::env::temp_dir().join(format!(
                    "croft-test-workspace-folders-{}.json",
                    std::process::id()
                ))
            } else {
                crate::workspace::folders_store_path()
            },
            terminal_copy_mode: None,
            triggers: crate::startup_trace::after(
                "triggers loaded",
                load_trigger_set(!built.disable_secret_redaction),
            ),
            agents: crate::startup_trace::after(
                "agents loaded",
                crate::agents::AgentTable::load(&crate::agents::agents_path()),
            ),
            agent_events: std::collections::VecDeque::new(),
            matchers,
            watch_set,
            task_matcher_by_pane: std::collections::HashMap::new(),
            watch_published_panes: std::collections::HashSet::new(),
            problem_paths: std::sync::mpsc::channel(),
            problem_paths_pending: std::collections::HashMap::new(),
            problem_paths_ticket: 0,
            problem_paths_jobs: None,
            broadcast_input: false,
            pending_broadcast_enable: false,
            pending_terminal_paste: None,
            pending_terminal_paste_target: None,
            multiline_paste_warning: built.terminal_multiline_paste_warning,
            pending_run_block: None,
            pending_rerun_command: None,
            pending_captures: Vec::new(),
            block_outputs: std::collections::HashMap::new(),
            show_terminal_timestamps: false,
            notifier: crate::notifications::Notifier::new(&built.notifications),
            host_accents: compile_host_accents(&built.host_accents),
            closed_terminals: Vec::new(),
            ending_terminals: Vec::new(),
            closed_tabs: Vec::new(),
            file_finder: None,
            path_loader: crate::widgets::file_finder::path_loader(),
            recent: crate::recent::RecentList::default(),
            recent_saver: crate::recent::Saver::default(),
            pending_recent: Vec::new(),
            quick_open_range: None,
            command_palette: None,
            go_to_symbol: None,
            workspace_symbols: None,
            ws_symbols_request_id: None,
            ws_symbols_pending: None,
            mcp_rx: None,
            mcp_started: None,
            mcp_busy_label: None,
            process_picker: None,
            selected_debug_config: None,
            selected_debug_compound: None,
            pending_debug_launch: None,
            pending_task_chains: Vec::new(),
            input_run: None,
            pending_attach: None,
            pending_test_debug: None,
            pending_program_launches: Vec::new(),
            watch_exprs: Vec::new(),
            watch_vals: std::collections::HashMap::new(),
            watch_refs: std::collections::HashMap::new(),
            watch_expanded: std::collections::HashSet::new(),
            watch_prev: std::collections::HashMap::new(),
            watch_baseline_pending: false,
            zoxide_jump: None,
            zoxide_add_folder: false,
            zoxide_path_lister: path_lister(),
            zoxide_path_checker: path_checker(),
            zoxide_path_check: None,
            branch_picker: None,
            branch_purpose: BranchPurpose::Checkout,
            blocked_switch: None,
            input_prompt: None,
            list_picker: None,
            session_channel: crate::session_host::InnerChannel::from_env(),
            session_participants: Vec::new(),
            session_detached_empty: false,
            session_host_stale_seen: false,
            session_stale_notice: None,
            session_typist: None,
            session_carets: std::collections::HashMap::new(),
            session_presence_mtime: None,
            last_session_presence_poll: std::time::Instant::now(),
            session_meta_written: None,
            collab: agents_collab::CollabState::new(),
            pair: agents_collab::PairState::new(&root, !built.disable_proactive_navigator),
            reveal_box: None,
            reply_waiting: None,
            #[cfg(test)]
            kernel_start_override: None,
            git_output_log: Vec::new(),
            build_diagnostics: std::collections::HashMap::new(),
            build_diag_files_by_pane: std::collections::HashMap::new(),
            build_diag_producers_by_pane: std::collections::HashMap::new(),
            undo_pushed_commit_armed: None,
            reset_hard_armed: None,
            pending_discard_all: false,
            pending_stash_drop: None,
            edit_wait_return_pane: std::collections::HashMap::new(),
            pending_replace_all: None,
            pending_replace_all_skipped: Vec::new(),
            pending_replace_all_outside: Vec::new(),
            file_finder_index: None,
            file_finder_index_job,
            file_finder_index_dirty: false,
            file_finder_new: search::NewFiles::default(),
            quick_suggestions: !built.disable_quick_suggestions,
            word_suggestions: crate::word_suggest::WordSuggestions::from_pref(
                &built.word_based_suggestions,
            ),
            signature_help_popup: None,
            signature_help_request_id: None,
            signature_help_anchor: None,
            rename_request_id: None,
            rename_baseline: Vec::new(),
            workspace_undo_stack: Vec::new(),
            workspace_redo_stack: Vec::new(),
            pending_file_move: None,
            prepare_rename_request: None,
            format_request_id: None,
            format_request_seq: None,
            format_request_buffer: None,
            format_request_held_path: None,
            format_request_selection: false,
            format_on_type: built.format_on_type,
            column_select_mode: built.column_select_mode,
            on_type_request: None,
            code_action_request_id: None,
            code_action_path: None,
            action_menu: ActionMenu::QuickFix,
            source_save: None,
            code_action_pending_resolve: false,
            code_action_baseline: Vec::new(),
            pending_code_actions: Vec::new(),
            review: review::ReviewState::new(
                built
                    .review_ai_prefix
                    .clone()
                    .unwrap_or_else(|| String::from(crate::review_threads::DEFAULT_AI_PREFIX)),
            ),
            notes: crate::startup_trace::after(
                "sticky notes read",
                notes_path
                    .as_deref()
                    .map(crate::sticky_notes::Notes::load)
                    .unwrap_or_default(),
            ),
            notes_path,
            note_box_ids: std::collections::HashMap::new(),
            notes_shown_gen: 0,
            recording: None,
            recorded_size: (0, 0),
            scrub: diff_merge::ScrubState::new(),
            auto_approve: None,
            tour: None,
            tour_done: loaded_prefs.tour_done,
            welcome_tour_button: Rect::default(),
            gh_program: PathBuf::from("gh"),
            gh_limit: code_scanning::CODE_SCAN_GH_LIMIT,
            code_scan_asks: Vec::new(),
            dismiss_target: None,
            code_scan_picker_root: None,
            sarif_locate_pending: None,
            sarif_download: None,
            sarif_fetch: fetch_sarif_source,
            agent_ledger: crate::agent_lane::AgentLedger::new(),
            agent_ledger_store: (!cfg!(test)).then(agent_ledger_store_path),
            agent_ledger_saved: (0, std::time::Instant::now()),
            pending_lane_picks: Vec::new(),
            pending_bookmarks: Vec::new(),
            problems_fix_started: None,
            http_run: None,
            http_request_timeout_secs: built.http_request_timeout_secs,
            http_environment: None,
            pending_color_presentations: Vec::new(),
            pending_color_context: None,
            color_presentations_request: None,
            hover: mouse_input::HoverState::new(),
            rust_analyzer_request: None,
            tab_hover: HoverDwell::default(),
            tab_tooltip: None,
            tab_hover_idx: None,
            ui_hover: HoverDwell::default(),
            ui_tooltip: None,
            ui_tooltip_label: None,
            search_hint_view: (0, 0, false),
            problems_hint_view: ((0, 0, 0, 0, 0), false),
            debug_hint_view: (0, 0, 0, 0, false),
            ui_tooltip_area: None,
            update_card_rect: None,
            definition_request_id: None,
            peek_definition_request_id: None,
            peek_popup: None,
            thinking_popup: None,
            peek_target: None,
            peek_refs: None,
            references_want_peek: false,
            outline_synced: None,
            outline_parse: None,
            outline_parsed_for: None,
            outline_lsp_landed: None,
            declaration_request_id: None,
            type_definition_request_id: None,
            implementation_request_id: None,
            references_request_id: None,
            call_hierarchy_request_id: None,
            occurrences_request: None,
            linked_request: None,
            linked_observed: None,
            linked_observed_at: std::time::Instant::now(),
            linked_asked: false,
            selection_range_request: None,
            occ_observed: None,
            occ_observed_at: std::time::Instant::now(),
            nav: NavHistory::default(),
        };
        crate::startup_trace::mark("editor state built");
        // The loaded settings, through the one step every reload runs
        // (#2062 settings card step 2): Vim mode when it was saved as the
        // default (#1286), the PROBLEMS scope (#256), the project's excludes,
        // file associations and encoding, and every other live setting.
        app.apply_merged_settings(&loaded_prefs);
        // #578: the Testing view runs CodeQL tests with the same `codeql`
        // as the side bar, from the first tree click on. Tests keep plain
        // `codeql` rather than whatever the machine has installed.
        if cfg!(test) {
            app.test_worker
                .set_codeql_program(app.codeql_jobs.program.clone());
        } else {
            app.resolve_codeql_cli();
        }
        // And finds runners among the extensions the app has added: CodeQL's
        // comes with the CodeQL extension (#1842).
        app.test_worker.set_extensions_dir(app.extensions_dir());
        // Initialise the per-pane focus/gradient flags to match the starting
        // pane (Tree) and persisted theme. Without this, the explorer boots
        // focused-but-not-gradient: the Black-theme gradient border only
        // arms on the first focus change because nothing ran the sync at
        // construction time.
        app.sync_focus_flags();
        // Seed the highlighter with the persisted theme's code palette so a
        // file opened before the first theme switch already highlights in the
        // active theme's colors (not the Base16 default).
        crate::highlight::set_syntax_palette(app.theme.syntax());
        // The agent review queue as this workspace last left it (#345).
        let root = app.workspace_root().to_path_buf();
        app.record_recent_folder(&root);
        app.watch_project_snippets();
        app.restore_python_interpreter_for(&root);
        if !cfg!(test) {
            app.kick_python_interpreter_discovery_for(&root);
        }
        app.agent_ledger = app.load_agent_ledger(&root);
        app.sync_agent_lane_decorations();
        Ok(app)
    }

    /// Post-draw flush of the activity-bar icons. Re-emits the pre-encoded
    /// OSC-1337 image bytes each frame (ratatui doesn't track image cells, so
    /// neighbouring SGR traffic can evict them from iTerm2's cache) — but
    /// first applies the same emit-time move-detection as the run-debug
    /// headline icon: if the icon cells shifted since the last emit (a
    /// terminal resize, or any future layout change that recenters the bar),
    /// a plain re-emit stacks a fresh image on top of the one iTerm2 still
    /// caches at the old cell, the doubled-icon ghost. On a move it arms one
    /// `terminal.clear()` (the proven `\x1b[2J` eviction the main loop folds
    /// into its OR chain), forgets the emit positions, and skips painting
    /// this frame; the next frame clears, full-redraws, and re-emits a single
    /// clean set at the new cells.
    #[cfg(test)]
    pub fn flush_activity_image_overlays(&mut self, around: &[u64]) {
        self.flush_activity_image_overlays_to(around, &mut stdout());
    }

    /// Like [`Self::flush_activity_image_overlays`], writing into `out` so the
    /// synchronized frame buffer carries it in a single syscall.
    pub(super) fn flush_activity_image_overlays_to(
        &mut self,
        around: &[u64],
        out: &mut impl std::io::Write,
    ) {
        // The keepalive re-emit fights iTerm2's image-cache eviction. Neither
        // the sixel cell buffer nor Kitty's image layer evicts, so there the
        // icons re-emit only when dirty: on Kitty the keepalive cost about
        // 13 KB every two seconds, idle, over SSH (#682).
        let dirty = self.overlays.activity.dirty();
        let allow_keepalive = self.activity_keepalive_allowed()
            && (0..around.len()).any(|i| self.overlays.activity.neighbourhood_changed(i, around));
        if !self.overlays.activity.should_refresh(allow_keepalive) {
            return;
        }
        let mut overlays = self.pending_activity_image_overlays();
        let positions: Vec<(u16, u16)> = overlays.iter().map(|(cell, _)| *cell).collect();
        // Checked before the empty return below: an update card over every
        // icon left nothing to send, and Kitty kept the old ones over it.
        if self.overlays.activity.positions_moved(&positions) {
            self.overlays.activity.request_clear();
            self.overlays.activity.forget_positions();
            self.overlays.activity.forget_sent();
            return;
        }
        if overlays.is_empty() {
            return;
        }
        let hashes: Vec<u64> = overlays
            .iter()
            .map(|(_, seq)| {
                use std::hash::{Hash, Hasher};
                let mut h = std::collections::hash_map::DefaultHasher::new();
                seq.hash(&mut h);
                h.finish()
            })
            .collect();
        let sent: Vec<((u16, u16), u64)> = positions.iter().copied().zip(hashes).collect();
        // Everything goes out after a wipe or on the first frame. Otherwise
        // a dirty flush sends only the slots whose cell or image changed,
        // and a keepalive only the icons whose surroundings changed (`around`
        // is in the order of the unchanged positions).
        if !self.overlays.activity.nothing_sent() {
            let same = positions.as_slice() == self.overlays.activity.last_positions();
            let mut i = 0;
            overlays.retain(|_| {
                let keep = if dirty {
                    !self.overlays.activity.was_sent(sent[i].0, sent[i].1)
                } else {
                    same && self.overlays.activity.neighbourhood_changed(i, around)
                };
                i += 1;
                keep
            });
        }
        if overlays.is_empty() {
            self.overlays.activity.mark_emitted();
            self.overlays.activity.store_positions(positions);
            self.overlays.activity.set_neighbourhood(around.to_vec());
            self.overlays.activity.set_sent(sent);
            return;
        }
        let cursor_on = self.cursor_should_be_visible();
        let on_screen = overlays
            .iter()
            .filter(|((x, y), _)| {
                // Same screen bound as the image writers (#513): a raw
                // absolute-CUP write that ratatui cannot repair, so the origin
                // is checked before it is used.
                //
                // 1x1 is NARROWER than some payloads here, and knowingly so.
                // `pending_activity_image_overlays` discards each block's
                // `Rect` and returns only its origin, and a count badge is 2-3
                // cells wide (`count_badge_cells_w`), so a badge whose left
                // edge is on screen and right edge is not would pass this.
                // Not reachable today -- the badges anchor to the left-hand
                // activity bar -- and making it exact means returning the
                // `Rect` from that function, which is a wider change than this
                // guard. Recorded rather than left to be rediscovered.
                self.overlay_fits_on_screen(*x, *y, 1, 1)
            })
            .map(|((x, y), seq)| (*x, *y, seq.as_bytes()));
        write_inline_images(out, on_screen, cursor_on);
        self.overlays.activity.mark_emitted();
        self.overlays.activity.store_positions(positions);
        self.overlays.activity.set_neighbourhood(around.to_vec());
        self.overlays.activity.set_sent(sent);
    }

    /// Reset the blink phase so the caret is solidly visible for the next
    /// 530ms. Call after any edit, cursor movement, or focus change so the
    /// user always sees where the cursor just landed before it starts to
    /// blink off.
    fn poke_cursor(&mut self) {
        self.cursor_blink.poke();
    }

    fn sync_open_file_poll_mtime(&mut self) {
        self.sync_open_file_poll_mtime_with_pending(crate::startup_gate::first_frame_pending());
    }

    pub(super) fn sync_open_file_poll_mtime_with_pending(&mut self, first_frame_pending: bool) {
        let paths = self.polled_open_file_paths();
        self.fs_watch.sync_open_file_mtime(&paths);
        if !first_frame_pending {
            let ec_paths = self.polled_editorconfig_paths();
            self.fs_watch.ensure_editorconfig_baseline(&ec_paths);
        }
        let scope = editor_scope_id(&self.editor);
        self.editor.indent_prefs = indent_prefs_in(&self.language_prefs, self.indent_prefs, scope);
        self.editor.save_cleanup = save_cleanup_in(&self.language_prefs, self.save_cleanup, scope);
        self.sync_run_debug_if_file_changed();
        if !self.editor.scratch
            && self.tour.is_none()
            && let Some(path) = self.editor.path.clone()
        {
            self.record_recent_file(&path);
        }
    }

    pub(super) fn sync_editorconfig_poll_mtimes(&mut self) {
        if !crate::startup_gate::first_frame_pending() {
            let ec_paths = self.polled_editorconfig_paths();
            self.fs_watch.sync_editorconfig_mtimes(&ec_paths);
        }
    }

    /// The repository toplevel owning the workspace, from the git worker's
    /// last status reply — the only correct base for porcelain-derived
    /// paths and `HEAD:<rel>` pathspecs, which git resolves against the
    /// toplevel however `-C` is set (#139). Identical to the workspace
    /// root whenever that root IS the toplevel; falls back to it outside
    /// a repo (where the ops fail with their own message) and before the
    /// first status reply lands.
    /// The primary workspace root — what `workspace_root` the field meant
    /// before the set model (#143). Single-root semantics throughout.
    pub fn workspace_root(&self) -> &Path {
        self.roots.primary()
    }

    fn scm_root(&self) -> PathBuf {
        let ws = self.active_scm_root.clone();
        self.git_worker_for_root(&ws)
            .status()
            .repo_root
            .clone()
            .unwrap_or(ws)
    }

    /// The workspace root the focus-following surfaces resolve against:
    /// the root owning the focused editor's file, else the primary
    /// (#149 git, #151 testing/tasks/run).
    fn active_workspace_root(&self) -> PathBuf {
        self.active_workspace_root_path().to_path_buf()
    }

    /// [`Self::active_workspace_root`], borrowed: what the per-tick checks
    /// compare against, so a pass where focus stayed put copies nothing.
    fn active_workspace_root_path(&self) -> &Path {
        self.editor
            .path
            .as_deref()
            .and_then(|p| self.roots.owning_root(p))
            .unwrap_or_else(|| self.roots.primary())
    }

    /// Reload the launch block and folder names when a command needs
    /// them. A changed file cannot silently switch the running workspace.
    fn workspace_definition(&self) -> Option<crate::workspace::WorkspaceFile> {
        let file = self.workspace_file.as_deref()?;
        crate::workspace::read_workspace_file(file)
            .ok()
            .filter(|w| w.folders[0] == self.workspace_root())
    }

    /// Every workspace folder as `(name, root)`, for a compound member's
    /// `"folder"` and `${workspaceFolder:name}` (#1425).
    fn workspace_folders(&self) -> Vec<(String, PathBuf)> {
        let mut folders = crate::dap::configs::workspace_folders(self.roots.iter());
        if let Some(workspace) = self.workspace_definition() {
            for (name, root) in &mut folders {
                if let Some(alias) = workspace.names.get(root) {
                    name.clone_from(alias);
                }
            }
        }
        folders
    }

    /// The lines of every text buffer open in the active group, by path
    /// (#2127): a Quick Open `:line` query counts these, since a pick opens
    /// into the active group and reuses its tab for the file, unsaved edits
    /// and all. Groups share no buffers, so a file open only in another
    /// group opens from disk, and its saved file is what counts.
    fn open_text_line_counts(&self) -> std::collections::HashMap<PathBuf, usize> {
        self.editor
            .editors
            .iter()
            .filter(|e| !e.has_non_text_view())
            .filter_map(|e| Some((e.path.clone()?, e.lines.len())))
            .collect()
    }

    /// Keep an open Quick Open's buffer line counts current (#2127). A
    /// buffer can change while Quick Open is up (the file watcher reloads
    /// it, an agent or a collab peer edits it), and a `:line` query must
    /// count it as a pick would open it now. Cheap: one entry per tab of the
    /// active group, and the check reruns only when a count changed. True
    /// when the list changed.
    pub(super) fn sync_file_finder_open_lines(&mut self) -> bool {
        if self.file_finder.is_none() {
            return false;
        }
        let open = self.open_text_line_counts();
        self.file_finder
            .as_mut()
            .is_some_and(|f| f.set_open_lines(open))
    }

    /// Every open buffer's path, across the active leaf and every inactive
    /// one. `App::editor` is the hoisted active leaf and `inactive_groups`
    /// walks the rest, so together they cover each leaf exactly once.
    fn open_buffer_paths(&self) -> std::collections::BTreeSet<PathBuf> {
        self.buffer_paths().map(Path::to_path_buf).collect()
    }

    /// [`Self::open_buffer_paths`] in tab order, borrowed, a file once per
    /// tab holding it.
    fn buffer_paths(&self) -> impl Iterator<Item = &Path> + '_ {
        self.editor_layout
            .all_groups(&self.editor)
            .flat_map(|g| g.editors.iter())
            .filter_map(|e| e.path.as_deref())
    }

    fn cycle_focus(&mut self) {
        // Skip hidden panes when cycling.
        let mut next = self.focus;
        for _ in 0..3 {
            next = match next {
                Pane::Tree => Pane::Editor,
                Pane::Editor => Pane::Terminal,
                Pane::Terminal => Pane::Tree,
            };
            if self.pane_visible(next) {
                break;
            }
        }
        // Through `focus_pane`, never a bare assignment: every route into a
        // pane shares its guarantees (terminal find/copy-mode teardown, and
        // restoring the editor from under a maximized terminal).
        self.focus_pane(next);
    }

    fn pane_visible(&self, p: Pane) -> bool {
        match p {
            Pane::Tree => self.show_tree,
            Pane::Terminal => self.show_terminal,
            Pane::Editor => true,
        }
    }

    pub fn terminal(&self) -> &PtyTerminal {
        &self.terminals[self.active_terminal]
    }

    pub fn terminal_mut(&mut self) -> &mut PtyTerminal {
        &mut self.terminals[self.active_terminal]
    }

    /// Identity of the currently active editor tab `(group_dfs, tab_index, path)`
    /// for detecting when an editor-scoped context menu has gone stale (#1025).
    fn current_editor_identity(&self) -> (usize, usize, Option<PathBuf>) {
        (
            self.editor_layout.active_dfs_index(),
            self.editor.active_index(),
            self.editor.path.clone(),
        )
    }

    /// Dismiss any open context menu or editor location picker (#1025).
    pub(super) fn dismiss_context_menu(&mut self) {
        self.context_menu_editor_owner = None;
        if self.context_menu.take().is_some() {
            self.overlays.activity.mark_dirty();
        }
    }

    /// Tie the currently open context menu to the active editor buffer so
    /// switching files, tabs, or split groups automatically dismisses it
    /// (#1025).
    pub(super) fn bind_context_menu_to_active_editor(&mut self) {
        self.context_menu_editor_owner = Some(self.current_editor_identity());
    }

    /// Drop any open context menu that has been superseded by another overlay
    /// or whose owning editor buffer is no longer active (#1025).
    pub(super) fn dismiss_stale_context_menu(&mut self) {
        if self.context_menu.is_none() {
            self.context_menu_editor_owner = None;
            return;
        }
        let superseded_by_overlay = self.file_finder.is_some()
            || self.command_palette.is_some()
            || self.workspace_symbols.is_some()
            || self.go_to_symbol.is_some()
            || self.process_picker.is_some()
            || self.zoxide_jump.is_some()
            || self.command_history_popup.is_some()
            || self.branch_picker.is_some()
            || self.input_prompt.is_some()
            || self.list_picker.is_some()
            || self.prompt.is_some();
        let editor_moved = self
            .context_menu_editor_owner
            .as_ref()
            .is_some_and(|owner| *owner != self.current_editor_identity());
        if superseded_by_overlay || editor_moved {
            self.dismiss_context_menu();
        }
    }

    fn focus_pane(&mut self, p: Pane) {
        // Moving focus to another pane dismisses any open context menu or
        // location list so it never keeps swallowing keys elsewhere (#1025).
        if p != self.focus {
            self.run_debug.dismiss_repl_completions();
            self.dismiss_context_menu();
        }
        // Leaving the terminal closes its find bar so a stale match highlight
        // never lingers on the grid once input goes elsewhere. Quick-select
        // labels are torn down for the same reason.
        if p != Pane::Terminal && self.terminal_find.is_some() {
            self.close_terminal_find();
        }
        if p != Pane::Terminal && self.terminal_quick_select.is_some() {
            self.close_terminal_quick_select();
        }
        if p != Pane::Terminal && self.terminal_copy_mode.is_some() {
            self.close_terminal_copy_mode();
        }
        // A maximized terminal gives the editor zero rows; focusing the
        // editor is always an intent to use it, so restore it (VS Code's
        // convention when a file is revealed over a maximized panel).
        // `terminal_pane_maximized` (width, among terminal panes) is
        // unrelated and stays.
        if p == Pane::Editor && self.terminal_maximized {
            self.terminal_maximized = false;
        }
        // Auto-hide (#260): moving into the editor or a terminal collapses
        // the sidebar; moving INTO the sidebar releases the pin a reveal
        // command took, so the next move out can collapse it again.
        match p {
            Pane::Tree => {
                self.sidebar_pinned_open = false;
                // Focus came back inside the grace window: the click was
                // passing through, or landed here. Cancel the pending
                // collapse (#302) rather than letting it fire under the user.
                self.sidebar_dwell.disarm();
            }
            Pane::Editor | Pane::Terminal => self.maybe_auto_hide_sidebar(),
        }
        self.focus = p;
        self.sync_focus_flags();
        if self.editor.focused {
            self.poke_cursor();
        }
    }

    /// Copy the editor view settings onto every open tab, in every group:
    /// indent guides, bracket-pair colours, rendered whitespace (with each
    /// tab's language override), the Home walk, rulers and line numbers.
    /// Each tab draws from its own copy, and nothing copies them again per
    /// frame, so a settings reload, a toggle and a focus change all come
    /// through here: one that set only the active tab left the rest, and
    /// every tab of another group, on the old look (#2075).
    pub(super) fn apply_view_prefs(&mut self) {
        let (langs, ws_global, indent_global, cleanup_global) = (
            &self.language_prefs,
            self.whitespace_mode,
            self.indent_prefs,
            self.save_cleanup,
        );
        for group in self.editor_layout.all_groups_mut(&mut self.editor) {
            for ed in &mut group.editors {
                let scope = editor_scope_id(ed);
                ed.show_indent_guides = self.indent_guides_enabled;
                ed.show_bracket_colors = self.bracket_colors_enabled;
                ed.whitespace_mode = whitespace_mode_in(langs, ws_global, scope);
                ed.indent_prefs = indent_prefs_in(langs, indent_global, scope);
                ed.save_cleanup = save_cleanup_in(langs, cleanup_global, scope);
                ed.set_wrap_default(
                    langs
                        .get(scope)
                        .and_then(|p| p.word_wrap)
                        .unwrap_or(self.word_wrap),
                );
                ed.home_walks_rows = self.home_walks_rows;
                ed.rulers.clone_from(&self.rulers);
                ed.line_numbers = self.line_numbers;
            }
        }
    }

    fn sync_focus_flags(&mut self) {
        if !self.is_explorer_focused() {
            self.explorer_preview_on_move = false;
        }
        // Focus must never rest on a COLLAPSED pane (#313). A folded pane is
        // one column wide and is never rendered, so it paints no cursor and no
        // focus border: the user would be typing into a pane they cannot see
        // receiving it.
        //
        // Enforced HERE rather than at each gesture. The first attempt guarded
        // `cycle_terminal` alone, which left closing the pane beside a folded
        // one, the maximize rail, and a right-click on a strip - the last of
        // which that same round OPENED, since making a strip right-clickable
        // also made it focusable. A fix at the call site closes the path you
        // were looking at; a fix at the invariant closes the ones you were not.
        //
        // Two things this function does NOT do, contrary to an earlier
        // version of this comment. It is not called per frame - there are
        // eleven call sites, none in a render path - and it is not on every
        // path that moves `active_terminal`: `activate_terminal_pane` and
        // `move_terminal` both assign without calling it. Those two are safe
        // for reasons of their own (the first takes its index from
        // `terminal_at_pos`, which cannot name a folded pane because its
        // `last_area` is cleared; the second keeps the active pane pointed at
        // its own terminal), so the invariant's totality rests on those
        // reasons rather than on this being a universal funnel. A change to
        // what feeds `terminal_at_pos` would break it silently.
        //
        // And this is the rule for focus that DRIFTS. A caller deliberately
        // choosing a pane by index wants it made visible instead, which is
        // `reveal_terminal_pane`.
        //
        // Skipped while a pane is maximized: the flags are deliberately
        // ignored there and the active pane is painted full width whatever it
        // holds, so moving focus would fight the user's own selection. Leaving
        // maximize calls back through here, which is where it is repaired.
        if !self.terminal_pane_maximized
            && self
                .terminals
                .get(self.active_terminal)
                .is_some_and(|t| t.collapsed)
            && let Some(next) = self
                .terminals
                .iter()
                .enumerate()
                .filter(|(_, t)| !t.collapsed)
                .min_by_key(|(candidate, _)| candidate.abs_diff(self.active_terminal))
                .map(|(candidate, _)| candidate)
        {
            self.active_terminal = next;
        }
        // Quick-select is bound to the pane it opened on; this per-frame
        // invariant covers every gesture that can move `active_terminal`
        // (clicks, chords, pane closes shifting indices) in one place, so
        // stale labels never survive a pane switch to hijack the new pane.
        if self
            .terminal_quick_select
            .as_ref()
            .is_some_and(|st| st.pane != self.active_terminal)
        {
            self.close_terminal_quick_select();
        }
        // Terminal find is pane-bound the same way.
        if self.terminal_find.is_some() && self.terminal_find_pane != self.active_terminal {
            self.close_terminal_find();
        }
        self.editor.focused = self.focus == Pane::Editor;
        // Inactive groups are by definition NOT the focused editor group, so
        // their borders never light up even while the editor pane holds focus.
        // `editor` (the active group) carries the highlight.
        for group in self.editor_layout.inactive_groups_mut() {
            group.focused = false;
        }
        let focused_pane = self.focus == Pane::Terminal;
        let active = self.active_terminal;
        for (i, t) in self.terminals.iter_mut().enumerate() {
            t.focused = focused_pane && i == active;
        }
        // Only the Black theme dresses the focused pane in the gradient
        // border; Croft Dark keeps the historical solid-blue highlight.
        let gradient = self.theme.gradient();
        // Every editor in both groups, not just the active one (deref would
        // only hit the active editor): a tab switch or the split group must
        // not resurrect the legacy navy active-tab chip between syncs.
        // The bundled PDF / CSV viewers are gated by the Extensions panel:
        // when disabled, the editor opens those file types as plain text.
        let pdf_on = self.is_extension_enabled("pdf");
        let csv_on = self.is_extension_enabled("csv");
        for ed in self
            .editor_layout
            .all_groups_mut(&mut self.editor)
            .flat_map(|g| g.editors.iter_mut())
        {
            ed.focus_gradient = gradient;
            ed.theme = self.theme;
            ed.pdf_viewer_enabled = pdf_on;
            ed.csv_viewer_enabled = csv_on;
            ed.provenance_overlay = self.provenance_overlay;
            ed.diff_ws_default = self.diff_ws_default;
        }
        self.apply_view_prefs();
        self.refresh_scm_repositories();
        self.problems.fix_glyph = match self.problems_fix_started {
            Some(t) => update_spinner_frame(t.elapsed().as_millis()),
            None => "",
        };
        self.output.sync();
        for t in self.terminals.iter_mut() {
            t.show_timestamps = self.show_terminal_timestamps;
        }
        for t in self.terminals.iter_mut() {
            t.focus_gradient = gradient;
            t.theme = self.theme;
            t.set_palette(self.theme.ansi());
        }
        self.dress_host_accents();
    }

    /// Whether popups/menus/tooltips should wear the orange→green gradient
    /// border and the muted dark-teal selection fill instead of the legacy
    /// bright-blue accent. Gated on the Black theme to mirror the focused-pane
    /// border, so Croft Dark keeps its coherent all-blue look.
    fn popup_gradient(&self) -> bool {
        self.theme.gradient()
    }

    /// Open `url` in the user's browser: through the relay or a detected
    /// URL on a remote session, and never from a test.
    fn open_url_for_user(&mut self, url: &str) {
        self.try_open_url_for_user(url);
    }

    /// `open_url_for_user`, returning false when the browser could not be
    /// started.
    fn try_open_url_for_user(&mut self, url: &str) -> bool {
        self.open_web_url(
            url,
            WebOpenOpts {
                inert_in_tests: true,
                ..WebOpenOpts::default()
            },
        )
    }

    /// A path as typed: `~` expanded, relative to the workspace root.
    fn typed_path(&self, value: &str) -> PathBuf {
        self.typed_path_checked(value).unwrap_or_else(|| {
            let v = value.trim();
            self.workspace_root()
                .join(v.strip_prefix("~/").unwrap_or(v))
        })
    }

    /// As `typed_path`, but `None` for `~/…` when HOME is unset, so the
    /// caller can refuse it rather than write under the workspace.
    fn typed_path_checked(&self, value: &str) -> Option<PathBuf> {
        resolve_typed_path(
            value,
            std::env::var_os("HOME").map(PathBuf::from).as_deref(),
            self.workspace_root(),
        )
    }

    /// True when the active editor tab holds an editable text buffer (not a
    /// read-only diff / spreadsheet / image preview), so text-editing chords
    /// know whether to act.
    fn editor_is_text(&self) -> bool {
        !self.editor.has_non_text_view() && self.editor.markdown_preview.is_none()
    }

    /// Workspace-relative rendering for status transients and prompt
    /// labels: tabs and breadcrumbs already speak root-relative, and an
    /// absolute path under a deep root pushed the one informative part —
    /// the filename — off the visible end of the bar (#100). Paths outside
    /// the root (`~/.ssh/config`, files opened by absolute path) keep
    /// their absolute form.
    fn status_path(&self, path: &Path) -> String {
        // Folder-relative via the OWNING root (#143): identical to a plain
        // primary-root strip while the set holds one entry, and prefixed with
        // the root's display label once it holds more (#1075).
        let Some(owner) = self.roots.owning_root(path) else {
            return path.display().to_string();
        };
        let rel = path.strip_prefix(owner).unwrap_or(path);
        let rel_str = if rel.as_os_str().is_empty() {
            String::from(".")
        } else {
            rel.display().to_string()
        };
        if self.roots.is_multi()
            && let Some(idx) = self
                .roots
                .as_slice()
                .iter()
                .position(|r| r.as_path() == owner)
        {
            let label =
                crate::workspace::root_display_labels(self.roots.as_slice()).swap_remove(idx);
            if rel_str == "." {
                label
            } else {
                format!("{label}/{rel_str}")
            }
        } else {
            rel_str
        }
    }
}

/// Shrink `s` to at most `max` terminal cells by cutting the middle,
/// keeping roughly a third of the head and two thirds of the tail — for
/// path-shaped messages the tail carries the filename, the part worth
/// keeping. Never appends a trailing ellipsis (the cut is interior by
/// construction). Measured in cells, not chars, so a CJK name is not
/// overdrawn by the status bar's right cluster.
fn elide_middle(s: &str, max: usize) -> String {
    use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
    if s.width() <= max {
        return s.to_string();
    }
    if max < 3 {
        let mut out = String::new();
        let mut used = 0;
        for c in s.chars() {
            let w = c.width().unwrap_or(0);
            if used + w > max {
                break;
            }
            used += w;
            out.push(c);
        }
        return out;
    }
    crate::widgets::process_picker::elide_middle_cols(s, max)
}

/// `text` on the status bar's one row (#925): each line break or tab, with
/// the spaces around it, becomes one space. Drawn as is, the control
/// characters were dropped and the words either side ran together
/// ("…switch branches.Aborting"). The Messages channel keeps the lines.
fn one_line<'a>(text: std::borrow::Cow<'a, str>) -> std::borrow::Cow<'a, str> {
    if !text.contains(char::is_control) {
        return text;
    }
    let pieces = text.split(char::is_control).map(str::trim);
    std::borrow::Cow::Owned(
        pieces
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join(" "),
    )
}

/// `text` with each absolute path under `root` written relative to it, for
/// the status bar: `Saved /home/me/proj/src/main.rs` reads `Saved
/// src/main.rs`. A path only counts where it starts a word (after the start,
/// a space, a quote or a bracket), so `root` found inside some other
/// absolute path is left alone; the root on its own is kept as is.
fn workspace_relative<'a>(text: &'a str, root: &Path) -> std::borrow::Cow<'a, str> {
    use std::borrow::Cow;
    let root = root.to_string_lossy();
    let root = root.trim_end_matches('/');
    if root.is_empty() || !text.contains(root) {
        return Cow::Borrowed(text);
    }
    let needle = format!("{root}/");
    if !text.contains(&needle) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find(&needle) {
        let starts_word = rest[..i]
            .chars()
            .next_back()
            .or_else(|| out.chars().next_back())
            .is_none_or(|c| c.is_whitespace() || "'\"`([{<".contains(c));
        out.push_str(&rest[..i]);
        if !starts_word {
            out.push_str(&needle);
        }
        rest = &rest[i + needle.len()..];
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// Milliseconds since the Unix epoch, for stamping local-history snapshots
/// and dating TIMELINE rows.
fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// `n` with the word for one or for many, as screen reader mode reads a
/// count: "1 error", "3 matches".
fn a11y_count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// Whitespace rendering for a file in language `scope` (#1440): its
/// language block's `editor.renderWhitespace`, else `global`. A free fn so
/// the render loops can call it while they hold the editors mutably.
fn whitespace_mode_in(
    langs: &std::collections::BTreeMap<String, crate::prefs::LanguagePrefs>,
    global: crate::widgets::editor::WhitespaceMode,
    scope: &str,
) -> crate::widgets::editor::WhitespaceMode {
    langs
        .get(scope)
        .and_then(|l| l.render_whitespace.as_deref())
        .map_or(global, crate::widgets::editor::WhitespaceMode::from_pref)
}

/// Indentation defaults for a file in language `scope` (#1553): its language
/// block's `tab_size` / `insert_spaces` / `detect_indentation`, else `global`.
fn indent_prefs_in(
    langs: &std::collections::BTreeMap<String, crate::prefs::LanguagePrefs>,
    global: crate::widgets::editor::IndentPrefs,
    scope: &str,
) -> crate::widgets::editor::IndentPrefs {
    let Some(l) = langs.get(scope) else {
        return global;
    };
    crate::widgets::editor::IndentPrefs {
        tab_size: l
            .tab_size
            .filter(|&w| (1..=16).contains(&w))
            .or(global.tab_size),
        insert_spaces: l.insert_spaces.unwrap_or(global.insert_spaces),
        detect_indentation: l.detect_indentation.unwrap_or(global.detect_indentation),
    }
}

/// On-save clean-ups for a file in language `scope` (#1553): its language
/// block's `insert_final_newline` / `trim_trailing_whitespace` /
/// `trim_final_newlines`, else `global`.
fn save_cleanup_in(
    langs: &std::collections::BTreeMap<String, crate::prefs::LanguagePrefs>,
    global: crate::widgets::editor::SaveCleanup,
    scope: &str,
) -> crate::widgets::editor::SaveCleanup {
    let Some(l) = langs.get(scope) else {
        return global;
    };
    crate::widgets::editor::SaveCleanup {
        insert_final_newline: l
            .insert_final_newline
            .unwrap_or(global.insert_final_newline),
        trim_trailing_whitespace: l
            .trim_trailing_whitespace
            .unwrap_or(global.trim_trailing_whitespace),
        trim_final_newlines: l.trim_final_newlines.unwrap_or(global.trim_final_newlines),
    }
}

/// The VS Code language id of the file at `path`, as its tab would have
/// it (#1440: which `languages` block applies).
fn path_scope_id(path: &Path) -> &'static str {
    settings_scope_id(
        crate::widgets::editor::language_scope_id(crate::highlight::lang_for_path(path)),
        Some(path),
    )
}

/// The VS Code language id of `ed`'s buffer for settings lookup (#1440).
fn editor_scope_id(ed: &crate::widgets::editor::Editor) -> &'static str {
    settings_scope_id(ed.scope_id(), ed.path.as_deref())
}

/// Refines the highlighter's language id `base` to the VS Code id the
/// file's extension carries where several ids share one grammar (#1440):
/// `.jsx` is `javascriptreact`, `.jsonc` is `jsonc`, `.scss` is `scss`, so
/// their `"[…]"` blocks apply. A buffer switched to another language keeps
/// that language's id.
fn settings_scope_id(base: &'static str, path: Option<&Path>) -> &'static str {
    let ext_is = |want: &str| {
        path.and_then(|p| p.extension())
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case(want))
    };
    match base {
        "javascript" if ext_is("jsx") => "javascriptreact",
        "json" if ext_is("jsonc") => "jsonc",
        "css" if ext_is("scss") => "scss",
        "css" if ext_is("sass") => "sass",
        _ => base,
    }
}

/// Inlay hints for a file in language `scope` (#1440): its language
/// block's `disable_inlay_hints`, else `global`. A free fn so callers can
/// use it while they hold the editors mutably.
fn inlay_hints_on_in(
    langs: &std::collections::BTreeMap<String, crate::prefs::LanguagePrefs>,
    global: bool,
    scope: &str,
) -> bool {
    langs
        .get(scope)
        .and_then(|l| l.disable_inlay_hints)
        .map_or(global, |off| !off)
}

use crate::proc::info::cwd_is_observable;

/// The cells of `r` that lie inside `buf`, row by row.
fn cells_in(buf: &ratatui::buffer::Buffer, r: Rect) -> Vec<ratatui::buffer::Cell> {
    let r = r.intersection(buf.area);
    r.positions().map(|p| buf[p].clone()).collect()
}

/// Cap a string at `max` characters by inserting an ellipsis in the
/// end so the start (scheme/host) stays visible. No ellipsis marker anywhere in
/// croft, so overflow is cut plainly from the right rather than elided in the
/// middle. `max <= 8` returns the original.
fn truncate_for_display(s: &str, max: usize) -> String {
    if s.chars().count() <= max || max <= 8 {
        return s.to_string();
    }
    s.chars().take(max).collect()
}

/// Whether a process with `pid` exists. Signal 0 delivers nothing and only
/// checks; a process this user may not signal still exists, so `EPERM`
/// reads as alive. Off unix nothing is reaped, on the conservative side.
/// Existence, not liveness, is enough here (unlike `session::is_alive`,
/// which probes by connecting): a pid that was reused reads as alive and
/// only leaks a file, and every wrong answer this can give errs that way.
#[cfg(unix)]
fn process_is_alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return true;
    };
    // SAFETY: `kill` with signal 0 only checks for the process; no signal is
    // delivered and no memory is touched.
    if unsafe { libc::kill(pid, 0) } == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(not(unix))]
fn process_is_alive(_pid: u32) -> bool {
    true
}

fn rect_contains(r: Rect, x: u16, y: u16) -> bool {
    r.width > 0 && r.height > 0 && x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunSpec {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
}

/// Handle for an in-flight `.http`/`.rest` request (#370, #1086).
struct HttpRun {
    rx: std::sync::mpsc::Receiver<HttpRunOutcome>,
    raw_line: String,
    started: std::time::Instant,
    cancel: crate::net::RequestCancel,
}

impl Drop for HttpRun {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// What the `.http` worker hands back (#370): the file it ran from, the
/// RAW request line (variables unresolved, so a secret can never land in a
/// status line, history entry, or response tab through it), and the result.
struct HttpRunOutcome {
    file: PathBuf,
    raw_line: String,
    result: Result<crate::http_file::HttpResponse, String>,
}

/// What fetching a variant analysis's results made (#578): the combined
/// SARIF log and table, how many repositories they hold, and the
/// repositories whose results could not be fetched, with why.
struct VariantResultFiles {
    sarif: Option<PathBuf>,
    csv: Option<PathBuf>,
    repos: usize,
    failed: Vec<(String, String)>,
}

/// Where an export of variant analysis results went (#578).
struct VariantExport {
    /// The summary file of a folder export.
    summary: Option<PathBuf>,
    /// The gist a gist export made.
    gist: Option<String>,
    repos: usize,
    failed: Vec<(String, String)>,
}

/// Hit rects for one terminal pane's header buttons, as laid out by the most
/// recent render. Any may be `None` when the pane is too narrow.
#[derive(Default)]
struct TerminalPaneButtons {
    add: Option<Rect>,
    profile: Option<Rect>,
    close: Option<Rect>,
    collapse: Option<Rect>,
}

#[cfg(test)]
mod tests;

/// One participant's parked caret in a multiplayer session: where they were
/// when someone else took over typing (docs/MULTIPLAYER.md).
#[derive(Clone, Debug, PartialEq, Eq)]
struct SessionCaret {
    path: PathBuf,
    row: usize,
    col: usize,
}

/// A collab peer's last-known caret: where it is, whose it is, and when it
/// last moved (the name tag shows while `last_moved` is inside
/// [`CARET_LABEL_FADE`]). Keyed by site id, which is per-file, so one peer
/// legitimately holds one entry per shared file.
struct CollabCaret {
    file: String,
    row: usize,
    col: usize,
    name: String,
    last_moved: std::time::Instant,
}

/// A live AI stream announced over the relay (`CollabMsg::StreamState`):
/// who is streaming, into which file, and the pilot's site id in that file
/// (keys the pilot's ghost caret for the gutter stop button's row).
struct CollabStreamInfo {
    file: String,
    name: String,
    site: u64,
    /// The undo group the stream's edits share (#1207), so the whole
    /// stream undoes in one step.
    undo_group: u64,
}

/// The stdout wrapper that is ratatui's writer. It counts the bytes each
/// frame ships, to surface the per-frame payload size in the performance HUD
/// (which reads and resets the count once per frame), and holds them until
/// the frame flushes, so the whole frame reaches the terminal in one write.
/// Straight through to stdout, a full repaint went out a kilobyte at a time,
/// tens of writes the terminal could draw between, so a launch's first frame
/// visibly painted in; and every few-byte cursor move or colour change took
/// stdout's lock on its way.
struct CountingWriter {
    inner: Stdout,
    pending: Vec<u8>,
    bytes: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl CountingWriter {
    fn new(inner: Stdout, bytes: std::sync::Arc<std::sync::atomic::AtomicUsize>) -> Self {
        Self {
            inner,
            pending: Vec::with_capacity(64 * 1024),
            bytes,
        }
    }
}

impl std::io::Write for CountingWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.pending.extend_from_slice(buf);
        self.bytes
            .fetch_add(buf.len(), std::sync::atomic::Ordering::Relaxed);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if !self.pending.is_empty() {
            let sent = self.inner.write_all(&self.pending);
            self.pending.clear();
            sent?;
        }
        self.inner.flush()
    }
}

type CroftTerminal = crate::ansi_backend::CroftScreen<CountingWriter>;

/// Queue `sources` for an scp upload to `alias` as a drop on the Remote
/// Explorer does, then run them as the main loop does, on a screen of a
/// fixed size that asks the terminal nothing. For the saved record of every
/// ssh, rsync and scp call (`src/remote/recorded_calls.rs`, #2062): the
/// upload needs an app and croft's own screen, and neither leaves this
/// module.
#[cfg(all(test, target_os = "linux"))]
pub(crate) fn run_scp_uploads_for_record(
    workspace: PathBuf,
    alias: &str,
    sources: &[PathBuf],
) -> Result<()> {
    let mut app = App::new(workspace)?;
    app.remote.targets = vec![crate::remote::RemoteTarget {
        alias: alias.to_string(),
        host_name: None,
        user: None,
    }];
    app.remote.selected = 0;
    app.import_paths_into_remote(sources);
    let backend = crate::ansi_backend::CroftAnsiBackend::new(CountingWriter::new(
        stdout(),
        Default::default(),
    ));
    let mut terminal: CroftTerminal = CroftTerminal::with_options(
        backend,
        ratatui::TerminalOptions {
            viewport: ratatui::Viewport::Fixed(Rect::new(0, 0, 80, 24)),
        },
    )?;
    remote_sessions::run_pending_scp_uploads(&mut app, &mut terminal)
}

pub fn run(
    root: PathBuf,
    restore_session: Option<PathBuf>,
    open_file: Option<PathBuf>,
    open_at: Option<(usize, usize)>,
    zen: bool,
    workspace_file: Option<crate::workspace::WorkspaceFile>,
) -> Result<()> {
    // What building the editor reads that takes real work to make: the
    // built-in secret and agent-prompt regexes (bundled extension manifests
    // are pre-compiled at build time). Starting this off the UI thread keeps
    // it off the critical path to Frame 1.
    std::thread::spawn(crate::triggers::prewarm_builtin_redactions);
    // Every job from here on that the first frame never shows waits for it
    // (see `startup_gate`), so the UI thread has the CPU to itself.
    crate::startup_gate::arm();
    crate::startup_gate::spawn_after_first_frame(crate::agents::prewarm_builtin);
    crate::startup_gate::spawn_after_first_frame(recover_interrupted_replacements);
    // Termux ships no font with codicon glyphs, so the activity-bar glyph
    // fallback renders blank cells out of the box. Install the Meslo Nerd
    // Font Mono into ~/.termux/font.ttf in the background (no-op on every
    // other host, and when the user already has a font.ttf).
    crate::termux::ensure_codicon_font_in_background();
    // Build the tree-sitter highlight configurations on a background thread so
    // the first file open paints its syntax (keywords, strings, comments)
    // instantly without the per-tab query-compilation snap. That compile is
    // hundreds of milliseconds of CPU, so it starts once the first frame is
    // up rather than competing with it. The configs land in a process-wide
    // cache, so the UI thread reads the finished build straight out of it on
    // first open (or builds on demand if the user opens a file before the
    // prewarm finishes).
    let prewarm_root = root.clone();
    let prewarm_file = open_file.clone();
    crate::startup_gate::spawn_after_first_frame(move || {
        crate::highlight::prewarm_configs_for_workspace(&prewarm_root, prewarm_file.as_deref());
    });
    // Hand the heap a large file's parse passes freed back to the OS
    // (#1707), so croft doesn't stay resident at the parse's peak.
    crate::mem_relief::start();
    let title = build_title(&root);
    crate::startup_trace::mark("background work started");
    // Raw mode, and the host terminal's capability questions sent, before
    // the editor is built: the answers travel while App::new runs instead of
    // after it, which over SSH is a network round trip off the first frame.
    enable_raw_mode().context("enable raw mode")?;
    #[cfg(unix)]
    let mut host_probe = StartupProbe(Some(crate::iterm2_inline::ask_host()));
    #[cfg(not(test))]
    DEFER_STARTUP_TERMINAL.store(zen, std::sync::atomic::Ordering::Release);
    let mut app = App::new(root.clone())?;
    crate::startup_trace::mark("editor built");
    // Resurrect this workspace's terminal panel from the last session
    // (pane layout, cwds, names, focus) before the first frame paints.
    if zen {
        app.terminal_session_unrestored = true;
    } else {
        app.restore_terminal_session();
        // A hosted default pane (#694) is recorded at once, restored or not.
        app.save_terminal_session_if_hosted();
    }
    // A launch from a .code-workspace file (#163) defines the folder set
    // exactly; otherwise the automatic per-primary store restores.
    match workspace_file {
        None => app.restore_workspace_folders(),
        Some(file) => {
            app.workspace_file = Some(file.path);
            let folders: Vec<PathBuf> = file.folders.into_iter().skip(1).collect();
            if !folders.is_empty() {
                app.load_workspace(workspace_load::Request::Launch(folders), true, None);
            }
        }
    }
    // Restore the tabs / layout carried across a self-update re-exec, then
    // delete the handoff file so a later normal launch starts clean.
    let mut handoff = None;
    let mut defer_recovery = false;
    if let Some(session_path) = restore_session.as_ref() {
        match crate::session_state::SessionState::load(session_path) {
            Ok(state) => {
                handoff = Some((session_path, state));
            }
            // Kept: it may hold the only copy of unsaved text.
            Err(e) => {
                app.status = format!(
                    "Could not restore the session ({e:#}); it is kept at {}",
                    session_path.display()
                );
            }
        }
    } else {
        // A normal launch brings back what hot exit kept of this workspace
        // when croft last ended without a clean quit (#862). The session
        // the last clean exit saved brings back its tabs when hot exit had
        // none, and its bookmarks either way; it is read once the first
        // frame is up, off this thread.
        // An orphan can contain a workbook. Do not parse its worksheet
        // styles or consume the backup until the first frame is visible.
        defer_recovery = app
            .hot_exit_dir
            .as_deref()
            .is_some_and(|dir| !crate::hot_exit::orphaned(dir, app.workspace_root()).is_empty());
        if !defer_recovery {
            app.read_saved_session(true);
        }
    }
    crate::startup_trace::mark("session restored");
    // A ZIP signature can identify a workbook under any extension, and a file
    // its name says nothing about has its first line matched against the
    // languages' patterns (#1066), which compile on first use. Do not add a
    // pre-frame read to decide which files need deferral. Apply the file,
    // link and tour in order after restoring the launch workspace.
    let launch_focus = std::env::var("CROFT_FOCUS").ok();
    let defer_file = open_file.is_some() || launch_focus.is_some();
    // Its open folders go into the saved session, which is read and written.
    let defer_handoff = handoff.as_ref().is_some_and(|(_, state)| {
        !state.explorer.is_empty()
            || state
                .tabs
                .iter()
                .any(|tab| tab.path.is_some() || !tab.sheet_cells.is_empty())
    });
    let mut launch = Some(|app: &mut App| {
        if let Some((session_path, state)) = handoff {
            let left = app.apply_session_state(&state);
            let folders_saved = app.save_pending_folders();
            let held = app.hold_unrestored_tabs(left);
            let spent = held && folders_saved.is_ok();
            app.adopt_handoff_marks(session_path.clone(), &state, !spent);
            if let Err(e) = folders_saved {
                if held {
                    // The tabs are back, so only the layout is still owed.
                    let _ = state.without_unsaved_text().save(session_path);
                }
                app.status = format!(
                    "Could not save the open folders ({e:#}); the session is kept at {}",
                    session_path.display()
                );
            }
            if !held {
                // Kept: it holds the only copy of cells not put back.
                app.status = format!(
                    "Some unsaved cells could not be restored; the session is kept at {}",
                    session_path.display()
                );
            }
            // The hot-exit backup follows what the relaunch brought
            // back (#862), at once rather than after the first edit.
            let _ = app.write_hot_exit();
        }
        if defer_recovery {
            let restored = app.restore_hot_exit();
            app.read_saved_session(!restored);
        }
        // `--zen`: hide the Explorer sidebar and terminal so the editor fills the
        // window. "Move/Copy into New Window" launches the new window this way so it
        // opens focused on just the handed-off file. Toggle back with Cmd+B / Cmd+J.
        if zen {
            app.show_tree = false;
            app.show_terminal = false;
        }
        // `croft <root> --open-file <path>`: open the handed-off file (used by the
        // new window that Move / Copy into New Window spawns).
        if let Some(file) = open_file.as_ref() {
            // `croft file:line[:col]` (#1606).
            if app.open_file_at_launch(file)
                && let Some((row, col)) = open_at
            {
                app.without_auto_hide(|app| app.place_caret_at(row, col));
            }
        }
        // A `croft://` link (#359) names what to land on.
        if let Some(focus) = launch_focus {
            app.land_launch_focus(&focus);
        }
        // A tour switches to its scratch workspace. Finish recovery in
        // the launch workspace first, including deferred workbook edits.
        if crate::tour::take_startup_demo() {
            app.start_demo();
        }
    });
    if !defer_file
        && !defer_handoff
        && !defer_recovery
        && let Some(open) = launch.take()
    {
        open(&mut app);
    }
    app.start_update_watch_if_remote();
    app.start_drift_probe_if_local();
    app.start_update_check_if_local();
    // `croft pr <n>` (#365): open the review once the app is up.
    if let Some(selector) = crate::pr_review::take_startup_pr() {
        app.start_pr_review(selector);
    }
    // Sixel has no env var, and whether the terminal speaks the kitty
    // keyboard protocol or DECLRMM mode 69 has none either, so probe the host:
    // kitty query, DECRQM ?69$p, then DA1. Overlap the round trip with
    // startup. Finish reading before showing the first interactive frame:
    // once the file is visible the next byte may be the user's first key.
    #[cfg(not(unix))]
    let (host_declrmm, host_kitty_keyboard) = (false, false);
    #[cfg(unix)]
    let (host_declrmm, host_kitty_keyboard) = {
        let host = host_probe
            .try_answer_nonblocking()
            .unwrap_or_else(|| host_probe.answer());
        if app.inline_protocol == crate::iterm2_inline::InlineImageProtocol::None {
            app.sixel_supported = host.sixel && !crate::iterm2_inline::detect_tmux();
            crate::widgets::terminal::SIXEL_HOST
                .store(app.sixel_supported, std::sync::atomic::Ordering::Relaxed);
        }
        app.legacy_ctrl_punct = host.answered && !host.kitty_keyboard;
        app.pointer_shapes = host.pointer_shapes;
        (host.declrmm, host.kitty_keyboard)
    };
    crate::startup_trace::mark("host terminal answered");
    let mut out = stdout();
    // Alt screen + mouse + bracketed paste + SteadyBar cursor (thin vertical
    // line; the first draw's `sync_caret_style` makes it a blinking bar that
    // the terminal blinks, unless `software_cursor_blink` is set). The
    // shared takeover block keeps this list identical to the dtach-reattach
    // re-assert; add new modes in takeover_mode_seq, not here.
    {
        use std::io::Write;
        out.write_all(&takeover_mode_seq())
            .and_then(|()| out.flush())
            .context("enter alt screen")?;
    }
    // From here the tty is in raw mode + alt-screen + mouse + bracketed
    // paste. The normal teardown below restores all of it, but a panic
    // unwinds straight past it and would drop the user back to a shell
    // with mouse-tracking still on (stray `^[[<35;…M` on every mouse
    // move). Install a hook that restores the tty first, then chains to
    // the original so the panic message + backtrace still print.
    install_terminal_restore_panic_hook();
    // Best-effort: terminals that don't speak the kitty keyboard protocol just
    // ignore this; ones that do (iTerm2 >=3.5, Ghostty, kitty, WezTerm) start
    // delivering Cmd/Super as a real modifier so cmd+s reaches the app.
    let kbd_enhanced = execute!(
        out,
        PushKeyboardEnhancementFlags(keyboard_enhancement_flags())
    )
    .is_ok();
    app.kitty_keys = kbd_enhanced;
    app.kitty_keyboard_supported = kbd_enhanced && host_kitty_keyboard;
    {
        use std::io::Write;
        out.write_all(&set_title_seq(&title)).ok();
        // Force iTerm2's session bg to sRGB(EDITOR_BG_RGB). Combined with
        // `Color::Reset` on welcome-pane cells and the same sRGB hex baked
        // into the OSC-1337 PNG canvas, both surfaces flow through iTerm2's
        // sRGB → display path and the welcome image bg matches the
        // surrounding pane bg pixel-for-pixel
        // (https://gitlab.com/gnachman/iterm2/-/issues/12529).
        out.write_all(theme_host_colors_seq(app.theme).as_bytes())
            .ok();
        out.flush().ok();
    }
    // Env-var-only iTerm2 detection: no stdin queries, so this can't
    // contend with the crossterm event reader.
    app.init_graphics();
    // With the inline-image protocol fully resolved (env detection + the sixel
    // DA1 probe above), decide whether to nudge the user toward a terminal that
    // can render croft's icons and images. Runs identically on the local Mac
    // and the remote Linux box (GOLDEN RULE): both reach `run`, and `croft
    // remote` forwards the local terminal's identity so an SSH session from
    // iTerm2/Ghostty is never falsely warned.
    app.arm_terminal_warning();

    // Wrap stdout so we can count exactly how many bytes ratatui's diff
    // ships per frame — over SSH that byte count, alongside the per-frame
    // render time, is the signal that tells a fat repaint from a slow
    // remote CPU. Toggled by Developer: Toggle Performance HUD.
    let perf_bytes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    app.perf.attach_counter(perf_bytes.clone());
    let backend = crate::ansi_backend::CroftAnsiBackend::new(CountingWriter::new(out, perf_bytes));
    let mut terminal: CroftTerminal = CroftTerminal::new(backend).context("create terminal")?;
    // A persistent session sends one byte stream to all attached
    // clients. The original client's horizontal margins are not a
    // capability guarantee for a future attach.
    terminal.set_declrmm(
        host_declrmm
            && app.session_channel.is_none()
            && std::env::var_os("CROFT_SESSION_SOCKET").is_none(),
    );
    crate::startup_trace::mark("screen set up");

    let mut result = main_loop(&mut app, &mut terminal, launch);
    if crate::idle_wait::ending() {
        // First what there is, in case the terminal gives trouble.
        app.keep_unsaved_for_next_launch();
        take_last_input(&mut app);
    }
    if crate::idle_wait::ending() || result.is_err() {
        // The window was closed, or croft was told to end: nobody is there to
        // be asked, so what is unsaved is kept for the next launch.
        app.keep_unsaved_for_next_launch();
    }
    if crate::idle_wait::ending() {
        // Reading a terminal that is gone fails, too.
        result = Ok(());
    }
    // An owner's goodbye goes out now (#1147): the drop-to-local and
    // self-update exits below never drop the App.
    drop(app.collab.session.take());

    // Snapshot the terminal panel for the next launch (cwds are read live
    // here, so plain `cd`s during the session are captured at quit).
    app.save_terminal_session();
    // A test run still in flight ends with croft (#1534): its runner was
    // left running under PID 1.
    if app.testing.is_busy() {
        app.test_worker.cancel();
    }

    // Quitting mid-debug ends the program as Stop Debugging does (#1536):
    // nothing sent `disconnect` here, and the debuggee outlived croft.
    // The teardowns run while the terminal is restored and are joined
    // below, before any exit path.
    if !app.debug.sessions.is_empty() {
        app.debug_stop();
    }

    disable_raw_mode().ok();
    {
        use std::io::Write;
        let mut out = stdout();
        out.write_all(&set_title_seq("")).ok();
        // Give the pointer back: an arrow set here would stay over the shell.
        if app.pointer_shapes {
            out.write_all(crate::pointer_shape::RESET_SEQUENCE).ok();
        }
        // Revert the host terminal's default colors (OSC 110/111, plus the
        // iTerm2 sRGB override where present) so the user's shell after
        // croft exits doesn't keep our forced theme colours.
        out.write_all(crate::host_colors::reset_host_colors_seq().as_bytes())
            .ok();
        if crate::iterm2_inline::detect_iterm2_inline_support() {
            out.write_all(crate::host_colors::reset_session_bg_seq().as_bytes())
                .ok();
        }
        out.flush().ok();
    }
    // A frame cut short by an error never sent its end; the shell must not
    // inherit a terminal still holding its updates back.
    {
        use std::io::Write;
        let backend = terminal.backend_mut();
        backend.abort_frame();
        let _ = backend.write_all(crate::ansi_backend::END_SYNC_UPDATE);
        let _ = backend.flush();
    }
    if kbd_enhanced {
        execute!(terminal.backend_mut(), PopKeyboardEnhancementFlags).ok();
    }
    execute!(
        terminal.backend_mut(),
        crossterm::cursor::SetCursorStyle::DefaultUserShape,
        LeaveAlternateScreen,
        DisableMouseCapture,
        DisableBracketedPaste,
        DisableFocusChange,
    )
    .ok();
    terminal.show_cursor().ok();

    // Reap the navigator's claude child before any exit: drop-to-local
    // (process::exit) and self-update (exec) below both bypass Drop, and even
    // a normal return races the detached Drop thread against process exit.
    // shutdown_blocking reverts, hangs up, and grace-kills synchronously.
    if let Some(host) = app.pair.host.take() {
        host.shutdown_blocking();
    }
    // And every teardown a recent unseat DETACHED (toggle off, record
    // disabled, pilot death): those threads race process exit, and a thread
    // that dies mid-grace-kill leaves the claude child running.
    crate::pair_host::join_teardowns();
    crate::dap::transport::join_teardowns();
    app.shutdown_web_previews();

    if let Err(error) = app.recent_saver.finish(Duration::from_secs(2)) {
        app.exit_notes
            .push(format!("could not save Open Recent: {error}"));
    }

    // What croft could not do on the way out, said once the shell is the
    // user's again (#862).
    for note in app.exit_notes.drain(..) {
        eprintln!("croft: {note}");
    }
    result?;
    if app.drop_to_local {
        crate::widgets::editor::delete_own_gunzip_copies();
        // `exit` skips dropping the app: finish ending the panes already
        // closed, or a shell that ignores hang-up outlives croft (#2831).
        app.wait_for_ending_terminals();
        std::process::exit(crate::remote::DROP_TO_LOCAL_EXIT_CODE);
    }
    // A background self-update landed: serialize the session and replace
    // this process image with the freshly-installed binary. The unix
    // process-image swap keeps the same controlling tty (the ssh PTY), so
    // there is no reconnect - the user sees a redraw, not a dropped
    // session. No shell is involved; args are passed as an argv vector.
    if app.pending_reexec {
        let state = app.capture_handoff();
        let session_path = crate::session_state::handoff_path();
        // Saved once already when the relaunch was armed; this refresh is
        // best-effort, and a failure leaves that copy in place.
        let _ = state.save(&session_path);
        use std::os::unix::process::CommandExt;
        // A staged release (#333) is swapped over the installed binary
        // only now, on the user's Relaunch: until this line PATH still
        // held the old version.
        let target = reexec_binary_path(app.self_install.as_ref());
        if let Some(staged) = app.staged_update_binary()
            && let Err(err) = crate::update_check::apply_staged(&staged, &target)
        {
            // The installed binary is untouched (copy-beside + rename), so
            // relaunching it is still right: the editor must never simply
            // exit because an update could not be applied.
            eprintln!(
                "croft update failed: could not replace {} with {}: {err} - relaunching the current version",
                target.display(),
                staged.display()
            );
        }
        let mut cmd = std::process::Command::new(target);
        cmd.arg(app.workspace_root())
            .arg("--restore-session")
            .arg(&session_path);
        // The relaunched croft reopens each archive from the saved session.
        crate::widgets::editor::delete_own_gunzip_copies();
        // Replacing the process skips dropping the app too. Only the panes
        // already closed are waited for: the live ones stay, and a hosted
        // pane is found again by the relaunched croft (#2831).
        app.wait_for_ending_terminals();
        let err = CommandExt::exec(&mut cmd);
        eprintln!("croft self-relaunch failed: {err}");
        return Ok(());
    }
    if let Some(remote) = app.remote_launch.take() {
        app.fs_watch.disable();
        let launch_result = if let Some(adopted) = remote.adopted {
            crate::remote::launch_only(adopted, remote.path.as_deref())
        } else {
            crate::remote::launch_croft_with(&remote.host, remote.path.as_deref(), None, false)
        };
        restore_host_terminal_state();
        match launch_result? {
            crate::remote::RemoteOutcome::ReturnToLocal => {
                return run(root, None, None, None, false, None);
            }
            crate::remote::RemoteOutcome::Exited => return Ok(()),
        }
    }
    // A clean exit: what the next launch of this workspace opens with.
    if let Err(e) = app.save_session_for_next_launch() {
        eprintln!("croft: could not save the session: {e:#}");
    }
    Ok(())
}

/// The host probe `run` sent before building the editor. Should building it
/// fail, the replies are still read off the tty, so they never land at the
/// shell's prompt, and raw mode is undone before the error prints.
#[cfg(unix)]
struct StartupProbe(Option<crate::iterm2_inline::PendingHostProbe>);

#[cfg(unix)]
impl StartupProbe {
    fn try_answer_nonblocking(&mut self) -> Option<crate::iterm2_inline::HostProbe> {
        let probe = self.0.as_mut()?.try_answer_nonblocking()?;
        self.0 = None;
        Some(probe)
    }

    fn answer(mut self) -> crate::iterm2_inline::HostProbe {
        self.0
            .take()
            .map(crate::iterm2_inline::PendingHostProbe::answer)
            .unwrap_or_default()
    }
}

#[cfg(unix)]
impl Drop for StartupProbe {
    fn drop(&mut self) {
        if let Some(pending) = self.0.take() {
            let _ = pending.answer();
            disable_raw_mode().ok();
        }
    }
}

/// Fingerprints of the text cells under each large post-frame image this
/// frame (see [`overlay::ImageOverlay::needs_emit`]).
struct ImageUnderlays {
    /// Around each activity-bar and toolbar icon, for iTerm2's keepalive.
    activity: Vec<u64>,
    editor: [u64; 2],
    terminal: u64,
    markdown: u64,
    minimap: u64,
}

impl App {
    /// Collect zero-allocation hardware scroll hints from any editor or
    /// terminal pane that vertically scrolled during the just-rendered frame.
    fn take_scroll_hints(&mut self) -> [Option<crate::ansi_backend::ScrollHint>; 4] {
        let mut out = [None; 4];
        let mut idx = 0usize;
        for group in self.editor_layout.all_groups_mut(&mut self.editor) {
            if let Some(hint) = group.take_scroll_hint()
                && idx < out.len()
            {
                out[idx] = Some(hint);
                idx += 1;
            }
        }
        for pane in &mut self.terminals {
            if let Some(hint) = pane.take_scroll_hint()
                && idx < out.len()
            {
                out[idx] = Some(hint);
                idx += 1;
            }
        }
        out
    }

    /// Compute the maximum time `idle_wait::poll` may sleep before servicing
    /// periodic timers. When quiescent (no spinners, recent edits, hover dwells,
    /// armed timers, or non-notifying jobs) keep a one-second ceiling. SIGWINCH
    /// can be queued by crossterm without making stdin or the wake pipe readable.
    pub(super) fn next_idle_wait(&self, spinner_phase: u128) -> Duration {
        let now = std::time::Instant::now();
        let mut deadline: Option<std::time::Instant> = None;
        let mut cap = |at: std::time::Instant| {
            deadline = Some(deadline.map_or(at, |cur| cur.min(at)));
        };
        for preview in &self.web_previews {
            if let Some(at) = preview.pending_plot_deadline() {
                cap(at);
            }
        }
        if let Some(until) = self.redaction_reveal_until {
            cap(until);
        }
        if self.saved_session.is_none()
            && self.marks_writer.is_none()
            && let Some(due) = self.marks_save_due
        {
            cap(due);
        }
        if let Some(due) = self.next_hot_exit_deadline(now) {
            cap(due);
        }
        if let Some(due) = self.next_auto_save_deadline() {
            cap(due);
        }
        if let Some(until) = self.zen_hint_until {
            cap(until);
        }
        if let Some(due) = self.next_search_refresh() {
            cap(due);
        }
        if let Some(leader) = &self.cmd_k_leader {
            cap(leader.at + CMD_K_LEADER_TIMEOUT);
        }
        if let Some((until, _)) = &self.cmd_k_miss_note {
            cap(*until);
        }
        if let Some(until) = self.screencast.next_expiry() {
            cap(until);
        }
        if let Some(toast) = &self.port_toast {
            cap(toast.shown_at + PORT_TOAST_TTL);
        }
        if self.testing.watch.scope().is_some()
            && !self.testing.is_busy()
            && let Some(due) = self.testing.watch.due_at()
        {
            cap(self
                .test_watch_runner_retry_at
                .map_or(due, |retry| due.max(retry)));
        }
        if self.agent_ledger_store.is_some()
            && self.agent_ledger.generation() != self.agent_ledger_saved.0
        {
            cap(self.agent_ledger_saved.1 + Duration::from_secs(1));
        }
        if self.pair.proactive_navigator_enabled
            && self.pair.host.as_ref().is_some_and(|h| !h.is_busy())
            && self.editor.comment_focus.is_none()
            && self.input_prompt.is_none()
            && let (Some(edited), Some(path)) =
                (self.editor.last_edit_at, self.editor.path.as_ref())
            && self.pair.proactive_scanned.get(path) != Some(&self.editor.edit_seq)
        {
            cap(edited + PROACTIVE_PAUSE);
        }
        let remaining = deadline.map_or(Duration::MAX, |at| at.saturating_duration_since(now));
        let fast = Duration::from_millis(64);
        #[cfg(not(test))]
        let lsp_decor_pending = !self.lsp.pending_decorations.is_empty();
        #[cfg(test)]
        let lsp_decor_pending = false;
        if spinner_phase != 0
            || lsp_decor_pending
            || self.minimap.edit_pending
            || self.minimap.glow_deferred
            || self.hover.dwell.is_armed()
            || self.tab_hover.is_armed()
            || self.ui_hover.is_armed()
            || self.sidebar_dwell.armed()
            || self.ws_symbols_pending.is_some()
            || self.pending_file_move.is_some()
            || (self.occ_observed.is_some()
                && self.occurrences_request.is_none()
                && now.saturating_duration_since(self.occ_observed_at) < Duration::from_millis(250))
            || (self.linked_observed.is_some()
                && !self.linked_asked
                && now.saturating_duration_since(self.linked_observed_at)
                    < Duration::from_millis(250))
            || self.blame_in_flight.is_some()
            || self.blame_hover.is_some()
            || self.git_net_job.is_some()
            || self.git_view_job.is_some()
            || self.git_file_lookup.is_some()
            || self.prettier_job.is_some()
            || self.format_save_deadline.is_some()
            || self.timeline_fetch.is_some()
            || self.file_finder.is_some()
            || self.install_session.is_some()
            || self.connect_dialog.is_some()
            || self.update_watch.is_some()
            || self.inline_job.is_some()
            || self
                .zoxide_jump
                .as_ref()
                .is_some_and(|j| j.install_state == crate::zoxide::InstallState::Running)
            || self.testing.is_busy()
            || self
                .editor
                .last_edit_at
                .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(2))
        {
            return fast.min(remaining);
        }
        let ceiling = Duration::from_secs(1);
        let fs_due = self.fs_watch.time_until_poll();
        ceiling.min(fs_due.max(fast)).min(remaining)
    }
}

/// Settle file replacements a croft that ended halfway left behind, and say in
/// the Output panel which files got a version back (#983, #990). One that
/// another program still has open is named too, and tried again until that
/// program is done with it.
fn recover_interrupted_replacements() {
    const RETRY: Duration = Duration::from_secs(10);
    let history = crate::history::history_dir();
    let warn = |text: String| {
        crate::output::push(
            crate::output::CHANNEL_MESSAGES,
            crate::output::OutputLevel::Warn,
            &text,
        );
    };
    let mut told = std::collections::HashSet::new();
    loop {
        let recovered = crate::guarded_replace::recover(|path, theirs| {
            let millis = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as u64);
            crate::history::record_kept_in(&history, path, theirs, millis).is_ok()
        });
        for path in recovered.back {
            warn(format!(
                "{} was being replaced when croft ended. Its last save is back, or in its Timeline",
                path.display()
            ));
        }
        if recovered.waiting.is_empty() {
            return;
        }
        for (path, at) in recovered.waiting {
            if told.insert(at.clone()) {
                warn(format!(
                    "{} was being replaced when croft ended. The version it had before is in {} \
                     and may be in use. croft settles it once no program has it open",
                    path.display(),
                    at.display()
                ));
            }
        }
        std::thread::sleep(RETRY);
    }
}

/// Consume every overlay's one-shot image-clear latch; true when any fired.
/// Shared by the pre-draw and post-draw eviction checks in [`main_loop`].
fn consume_any_image_clear(app: &mut App) -> bool {
    let fired = [
        app.consume_welcome_image_clear(),
        app.consume_editor_image_clear(),
        app.consume_terminal_image_clear(),
        app.consume_markdown_image_clear(),
        app.consume_run_debug_image_clear(),
        app.consume_problems_badge_image_clear(),
        app.consume_no_repo_hero_image_clear(),
        app.consume_popup_image_clear(),
        app.consume_ssh_empty_state_image_clear(),
        app.consume_minimap_image_clear(),
        app.consume_activity_image_clear(),
    ];
    fired.into_iter().any(|f| f)
}

/// The first frame sampled a placeholder pane. Opening files and restoring
/// dirty tabs is still startup, so the next tick establishes a new baseline.
fn finish_deferred_launch(app: &mut App, open: impl FnOnce(&mut App)) {
    open(app);
    app.last_focus_signature = None;
}

/// Take in what was typed before croft was told to end: those keys may arrive
/// in the same moment, and the signal overtakes the ones the kernel is still
/// passing on, hence the short waits. Nothing is drawn, and a terminal that
/// keeps sending holds croft up for half a second at most.
fn take_last_input(app: &mut App) {
    use std::io::Write;

    let until = std::time::Instant::now() + Duration::from_millis(500);
    let mut asked = false;
    while !app.quit && std::time::Instant::now() < until {
        let wait = Duration::from_millis(if asked { 100 } else { 25 });
        match event::poll(wait) {
            Ok(true) => {}
            Ok(false) if !asked && crate::idle_wait::input_is_waiting() => {
                // A resize in the same moment has crossterm leave keys unread
                // until more input comes (crossterm-rs/crossterm#1126). The
                // answer to a question is more input.
                asked = true;
                let mut out = std::io::stdout();
                let _ = out.write_all(b"\x1b[c").and_then(|()| out.flush());
                continue;
            }
            _ => return,
        }
        match event::read() {
            Ok(Event::Key(key)) => {
                if app.handle_key(key).is_err() {
                    return;
                }
            }
            Ok(Event::Mouse(m)) => app.handle_mouse(m),
            Ok(Event::Paste(s)) => app.handle_paste(&s),
            Ok(_) => {}
            Err(_) => return,
        }
    }
}

fn main_loop(
    app: &mut App,
    terminal: &mut CroftTerminal,
    mut launch: Option<impl FnOnce(&mut App)>,
) -> Result<()> {
    use std::os::fd::AsFd;

    crate::idle_wait::init();
    crate::idle_wait::watch_for_the_end();
    let mut signing_requests: Option<std::sync::mpsc::Receiver<crate::git::signing::Request>> =
        None;
    // Force the very first frame to render so the user sees the UI even
    // before the first event arrives or any timer fires.
    let mut needs_redraw = true;
    let mut first_frame = true;
    let mut last_blink_visible = app.cursor_visible_phase();
    // Advances every UPDATE_SPINNER_FRAME_MS while a background update runs;
    // forces a status-bar redraw so the spinner animates. Constant otherwise.
    let mut last_spinner_phase = app.update_spinner_phase();
    // Frame-rate accounting for the performance HUD: count draws over a rolling 1s
    // window so a high idle FPS (always-dirty redraw loop saturating the
    // SSH link) is visible at a glance.
    let mut fps_window_start = std::time::Instant::now();
    let mut frames_in_window: u32 = 0;
    let mut keys_in_window: u32 = 0;
    let mut iters_in_window: u32 = 0;
    let mut work_max_us: u128 = 0;
    let mut poll_max_us: u128 = 0;
    // PTY-only redraws are capped so a chatty embedded shell (Claude Code,
    // npm install, log streams) cannot saturate stdout and starve mouse /
    // key events on the same thread. Input + FS + search + git + remote
    // signals always bypass the cap, so clicks and keystrokes stay at 0ms.
    // Over SSH the user's link is the bottleneck, so we drop further to
    // ~20 Hz; locally ~30 Hz is plenty for shell text.
    let pty_min_interval = if app.session.is_remote {
        Duration::from_millis(50)
    } else {
        Duration::from_millis(33)
    };
    // A keystroke echo, a shell line-rewrite, or an input-box update
    // advances only a handful of bytes into the grid; a bulk stream (cat,
    // build logs, a full-pane scroll, a TUI's streaming output) advances
    // many. We let small updates redraw immediately so echo feels native
    // even when croft itself is the remote end of an SSH link, and keep
    // the cap on large updates so a flood can't saturate the pipe and
    // starve input. A full-pane repaint runs tens of KB; interactive
    // echo stays well under this, so the two never alias.
    const PTY_SMALL_UPDATE_BYTES: usize = 4096;
    let mut last_pty_redraw = std::time::Instant::now()
        .checked_sub(pty_min_interval)
        .unwrap_or_else(std::time::Instant::now);
    let mut post_overlay_buf: Vec<u8> = Vec::with_capacity(4096);
    let mut input_driven = false;
    let mut last_term_input: Option<std::time::Instant> = None;

    while !app.quit && !crate::idle_wait::ending() {
        iters_in_window += 1;
        if fps_window_start.elapsed() >= Duration::from_secs(1) {
            app.perf.record_window(
                frames_in_window,
                keys_in_window,
                iters_in_window,
                work_max_us,
                poll_max_us,
            );
            frames_in_window = 0;
            keys_in_window = 0;
            iters_in_window = 0;
            work_max_us = 0;
            poll_max_us = 0;
            fps_window_start = std::time::Instant::now();
        }
        let iter_start = std::time::Instant::now();
        if let Some(requests) = &signing_requests
            && let Ok(request) = requests.try_recv()
        {
            yield_to_pinentry(app, terminal, request)?;
            needs_redraw = true;
        }
        // If the user dropped files onto the Remote Explorer, suspend the
        // alt-screen and run scp in the host shell so the user sees its
        // progress, can answer password / FIDO / known_hosts prompts,
        // and gets explicit success / failure output before we resume.
        if !app.pending_scp_uploads.is_empty() {
            run_pending_scp_uploads(app, terminal)?;
            needs_redraw = true;
        }
        // Latency-first path: when interactive input just arrived, paint the
        // updated frame immediately and run `tick_background` right after the
        // bytes hit the wire so 100+ background polls never add keystroke lag.
        let deferred_tick = std::mem::take(&mut input_driven) && !first_frame;
        let (mut pty_pending, blink_visible, mut spinner_phase, do_redraw) = if deferred_tick {
            app.sync_symbol_views();
            app.sync_markdown_side_previews();
            app.sync_markdown_scroll();
            (
                app.peek_terminals_dirty(),
                app.cursor_visible_phase(),
                last_spinner_phase,
                true,
            )
        } else {
            // What the background work finished this tick, collected before
            // anything is drawn (#2062).
            let pass = tick_background(app);
            let pty_pending = pass.pty_pending;
            let blink_visible = pass.blink_visible;
            let blink_changed = blink_visible != last_blink_visible;
            let spinner_phase = pass.spinner_phase;
            let spinner_changed = spinner_phase != last_spinner_phase;

            let non_pty_dirty = needs_redraw || pass.changed || blink_changed || spinner_changed;
            let interactive_echo =
                last_term_input.is_some_and(|t| t.elapsed() < Duration::from_millis(120));
            let pty_eligible = pty_pending
                && ((interactive_echo
                    && app.peek_terminals_pending_bytes() <= PTY_SMALL_UPDATE_BYTES)
                    || last_pty_redraw.elapsed() >= pty_min_interval);
            (
                pty_pending,
                blink_visible,
                spinner_phase,
                non_pty_dirty || pty_eligible,
            )
        };
        // Consume the PTY dirty flags only when we are actually redrawing.
        // Skipping a frame must leave them set so the next eligible tick
        // emits the deferred output.
        let pty_changed = if do_redraw {
            app.drain_terminals_dirty()
        } else {
            false
        };

        if do_redraw {
            if pty_changed {
                last_pty_redraw = std::time::Instant::now();
            }
            // Everything this frame sends — `?2026h`, ratatui's diff, caret
            // style, inline pictures, tooltips, and `?2026l` — is staged into
            // the backend's reusable buffer and emitted in one syscall.
            terminal.backend_mut().begin_frame();
            // If the welcome OSC-1337 image was painted earlier and the
            // user has just opened a file, wipe the screen so iTerm drops
            // its cached image cells AND ratatui repaints every cell on
            // the next draw (its diff alone misses cells whose content
            // didn't change between welcome and editor buffers).
            // A resize/WINCH is not image eviction: it invalidated the text on
            // screen (dtach reattach repaints into a blank terminal), so it
            // wipes unconditionally, Kitty included. It never fires while the
            // user merely types, so the blink fix below is untouched.
            let resize_repaint = app.consume_resize_repaint();
            if consume_any_image_clear(app) || resize_repaint {
                // iTerm2/sixel image cells live in the normal cell buffer, so
                // evicting them takes a full `2J` + repaint. Kitty images are
                // deleted on their own layer below - wiping the text there
                // blanks the whole app for an SSH round trip per latch (the
                // every-keystroke blink), so Kitty skips the screen clear.
                if resize_repaint || app.image_eviction_needs_screen_wipe() {
                    terminal.clear()?;
                }
                app.evict_inline_images_on_clear_to(terminal.backend_mut());
                // Activity-bar icons live outside ratatui too; re-emit
                // them on the next post-draw flush. The welcome wordmark
                // and the source-control hero also live in iTerm's image
                // cache that just got wiped - re-arm them so the next
                // render re-emits whichever one is currently visible.
                app.overlays.activity.mark_dirty();
                app.overlays.welcome.mark_dirty();
                app.overlays.hero.mark_dirty();
                app.forget_sent_images();
            }
            crate::startup_trace::mark("loop work done");
            let draw_start = std::time::Instant::now();
            // The frame ratatui just drew, read in place by the picture
            // flushes below rather than copied (#2062).
            let mut drawn = terminal.draw_with_scroll(|f| {
                app.render_for_terminal(f);
                (
                    app.take_scroll_hints().into_iter().flatten(),
                    app.last_frame_cursor,
                )
            })?;
            app.resync_pointer_shape();
            crate::startup_trace::mark("frame drawn");
            let mut underlays = app.image_underlays(drawn);
            frames_in_window += 1;
            if consume_any_image_clear(app) {
                if app.image_eviction_needs_screen_wipe() {
                    terminal.clear()?;
                }
                app.evict_inline_images_on_clear_to(terminal.backend_mut());
                app.overlays.activity.mark_dirty();
                app.overlays.welcome.mark_dirty();
                app.overlays.hero.mark_dirty();
                app.forget_sent_images();
                drawn = terminal.draw_with_scroll(|f| {
                    app.render_for_terminal(f);
                    (
                        app.take_scroll_hints().into_iter().flatten(),
                        app.last_frame_cursor,
                    )
                })?;
                underlays = app.image_underlays(drawn);
            }
            post_overlay_buf.clear();
            app.sync_caret_style_to(&mut post_overlay_buf);
            // After ratatui flushes its diff, paint the activity-bar icons
            // directly via OSC-1337 on every redraw. We previously gated
            // this on a `dirty` flag and only re-emitted on resize / view
            // change, but the icons would intermittently vanish: iTerm2
            // can drop cached OSC-1337 image cells under heavy SGR traffic
            // on adjacent cells (cursor-blink redraws, search updates,
            // mouse motion bursts) and the dirty gate had no way to detect
            // that. Since `render_activity_bar` writes nothing to the
            // buffer in image-mode, ratatui's diff produces zero per-cell
            // writes here — re-emitting the pre-encoded OSC bytes every
            // frame is cheap and locks the images in.
            app.flush_activity_image_overlays_to(&underlays.activity, &mut post_overlay_buf);
            // Active editor image preview: baked once, and sent after
            // ratatui's diff only when it could be missing from the screen
            // (`ImageOverlay::needs_emit`), never on every frame: a picture
            // is megabytes, and over SSH resending it per keystroke stalls
            // the session (#682). One slot per editor split column (0 =
            // left, 1 = right); when not split only slot 0 has a payload.
            for side in 0..2 {
                if let Some((osc, layout)) = app.editor_image_payload(side)
                    && app.overlay_fits_on_screen(
                        layout.cell_x,
                        layout.cell_y,
                        layout.cell_w,
                        layout.cell_h,
                    )
                {
                    if !app.overlays.editor[side].needs_emit(underlays.editor[side]) {
                        continue;
                    }
                    write_inline_image(
                        &mut post_overlay_buf,
                        layout.cell_x,
                        layout.cell_y,
                        osc.as_bytes(),
                        app.cursor_should_be_visible(),
                    );
                    app.mark_editor_image_displayed(side);
                    app.overlays.editor[side].mark_sent_over(underlays.editor[side]);
                } else {
                    app.overlays.editor[side].forget_sent();
                }
            }
            // Terminal-pane inline image (captured imgcat output): same
            // bake-once / send-when-missing overlay, anchored to its grid row.
            if let Some((osc, layout)) = app.terminal_image_payload()
                && app.overlay_fits_on_screen(
                    layout.cell_x,
                    layout.cell_y,
                    layout.cell_w,
                    layout.cell_h,
                )
            {
                if app.overlays.terminal_image.needs_emit(underlays.terminal) {
                    write_inline_image(
                        &mut post_overlay_buf,
                        layout.cell_x,
                        layout.cell_y,
                        osc.as_bytes(),
                        app.cursor_should_be_visible(),
                    );
                    app.mark_terminal_image_displayed();
                    app.overlays
                        .terminal_image
                        .mark_sent_over(underlays.terminal);
                }
            } else {
                app.overlays.terminal_image.forget_sent();
            }
            // Markdown-preview inline image (#176): same bake-once /
            // send-when-missing overlay, anchored at its reserved rows.
            if let Some((osc, layout)) = app.markdown_image_payload()
                && app.overlay_fits_on_screen(
                    layout.cell_x,
                    layout.cell_y,
                    layout.cell_w,
                    layout.cell_h,
                )
            {
                if app.overlays.markdown_image.needs_emit(underlays.markdown) {
                    write_inline_image(
                        &mut post_overlay_buf,
                        layout.cell_x,
                        layout.cell_y,
                        osc.as_bytes(),
                        app.cursor_should_be_visible(),
                    );
                    app.mark_markdown_image_displayed();
                    app.overlays
                        .markdown_image
                        .mark_sent_over(underlays.markdown);
                }
            } else {
                app.overlays.markdown_image.forget_sent();
            }
            // Editor minimap: same bake-once / send-when-missing overlay,
            // painted after ratatui's diff so the raster lands on the strip.
            if let Some((osc, layout)) = app.minimap_image_payload()
                && app.overlay_fits_on_screen(
                    layout.cell_x,
                    layout.cell_y,
                    layout.cell_w,
                    layout.cell_h,
                )
            {
                if app.overlays.minimap.needs_emit(underlays.minimap) {
                    write_inline_image(
                        &mut post_overlay_buf,
                        layout.cell_x,
                        layout.cell_y,
                        osc.as_bytes(),
                        app.cursor_should_be_visible(),
                    );
                    app.mark_minimap_image_displayed();
                    app.overlays.minimap.mark_sent_over(underlays.minimap);
                }
            } else {
                app.overlays.minimap.forget_sent();
            }
            // The small chrome pictures: the Run-and-Debug headline icon,
            // the PROBLEMS badge and the source-control and SSH
            // illustrations. The icon only fires while the sidebar is on
            // the Run-Debug view and the panel reserved a cell for it on
            // its last render. On view change the
            // `consume_run_debug_image_clear` gate above already armed
            // `terminal.clear()`, evicting the cached image cells before
            // the next sidebar paints.
            app.flush_chrome_images_to(drawn, &mut post_overlay_buf);
            // Welcome-screen logo: same OSC-1337 trick, gated by its own
            // dirty flag and only emitted while the editor pane is in its
            // blank initial state.
            if let Some((img, layout)) = app.welcome_image_emit_payload()
                && app.overlay_fits_on_screen(
                    layout.cell_x,
                    layout.cell_y,
                    layout.cell_w,
                    layout.cell_h,
                )
            {
                write_inline_image(
                    &mut post_overlay_buf,
                    layout.cell_x,
                    layout.cell_y,
                    img.as_bytes(),
                    app.cursor_should_be_visible(),
                );
                app.mark_welcome_image_emitted();
            }
            // Last of all: re-paint the chrome tooltip on top of any sidebar
            // illustration it overlaps. Must run after every inline-image flush
            // above so the box wins those cells (last writer per cell wins).
            app.flush_tooltip_over_image_to(&mut post_overlay_buf);
            {
                let backend = terminal.backend_mut();
                let tracking_cursor = app.last_frame_cursor.filter(|_| app.screen_reader);
                backend.write_overlays(&post_overlay_buf, tracking_cursor)?;
                backend.end_frame_and_flush()?;
            }
            // Record complete render+overlay+flush time and true wire bytes
            // (including inline images and sync framing) so the performance HUD shows
            // accurate remote latency and bandwidth.
            app.perf.record_draw(draw_start.elapsed().as_micros());
            needs_redraw = false;
            if std::mem::take(&mut first_frame) {
                crate::startup_trace::mark("first frame on screen");
                // The work held back for the frame starts now.
                crate::startup_gate::open();
                // TTY validation reads device metadata. Do it only once the
                // frame is visible, and never for a shared session's PTY.
                if app.session_channel.is_none()
                    && let Some((signing, requests)) = crate::git::signing::Terminal::current()
                {
                    app.git_signing = Some(signing);
                    signing_requests = Some(requests);
                }
                // Pre-warm the workspace's evident language servers
                // (Cargo.toml -> rust-analyzer, and so on), VS Code's
                // `workspaceContains` activation: the cold indexing overlaps
                // with the user browsing the tree instead of starting only at
                // the first file open (#27). Asked now rather than while the
                // editor was built, so a server's start never competes with
                // the first frame.
                if let Some(lsp) = app.lsp.manager.as_ref() {
                    lsp.prewarm_workspace();
                }
                crate::startup_trace::finish();
                // A GUI launch asks the login shell for its PATH again, for
                // the next launch (#1973), only now that the frame is up:
                // the shell runs the user's whole rc, which would otherwise
                // compete for the CPU with the frame and the pane's shell.
                crate::gui_path::refresh_in_background();
            }
            if let Some(open) = launch.take() {
                finish_deferred_launch(app, open);
                needs_redraw = true;
                // Paint the restored editor before polling or dispatching
                // queued keys against a screen the user has not seen.
                continue;
            }
            last_blink_visible = blink_visible;
            last_spinner_phase = spinner_phase;
        }

        // On latency-first input frames we painted the keystroke/scroll before
        // running `tick_background`; run it now so background replies, LSP sync,
        // and timers stay completely up to date and trigger an immediate
        // follow-up draw whenever anything landed.
        if deferred_tick {
            let post = tick_background(app);
            pty_pending = post.pty_pending;
            spinner_phase = post.spinner_phase;
            let post_pty_eligible = pty_pending
                && ((last_term_input.is_some_and(|t| t.elapsed() < Duration::from_millis(120))
                    && app.peek_terminals_pending_bytes() <= PTY_SMALL_UPDATE_BYTES)
                    || last_pty_redraw.elapsed() >= pty_min_interval);
            if post.changed
                || post.blink_visible != last_blink_visible
                || post.spinner_phase != last_spinner_phase
                || post_pty_eligible
            {
                needs_redraw = true;
                continue;
            }
        }

        // Wake for periodic work and resizes even when all workers are quiet.
        let mut wait = app.next_idle_wait(spinner_phase);
        if !do_redraw && pty_pending {
            wait = wait.min(pty_min_interval.saturating_sub(last_pty_redraw.elapsed()));
        }
        if !app.screen_reader && app.software_cursor_blink {
            wait = wait.min(app.cursor_blink.until_next_phase());
        }
        if matches!(
            app.gesture,
            Some(
                Gesture::TerminalForwarded {
                    autoscroll: Some(_),
                    ..
                } | Gesture::TerminalSelect {
                    autoscroll: Some(_)
                }
            )
        ) {
            wait = wait.min(Duration::from_millis(8));
        }
        let sources = [
            app.collab
                .session
                .as_ref()
                .and_then(crate::collab::CollabSession::read_fd),
            app.session_channel
                .as_ref()
                .and_then(crate::session_host::InnerChannel::read_fd),
            app.view_listener.as_ref().map(AsFd::as_fd),
            app.hook_listener.as_ref().map(AsFd::as_fd),
        ];
        work_max_us = work_max_us.max(iter_start.elapsed().as_micros());
        let poll_start = std::time::Instant::now();
        if crate::idle_wait::poll(wait, sources)? {
            // Drain every event already queued so a click burst (Down + zero-
            // movement Drag + Up, all delivered in <50ms by the terminal)
            // coalesces into a single redraw. Otherwise each event triggers
            // its own terminal.draw cycle, which Hides+Shows the hardware
            // caret each time and the user sees the cursor blink twice
            // rapidly before settling into the normal 530ms blink.
            loop {
                match event::read()? {
                    Event::Key(key) => {
                        if key.kind == KeyEventKind::Press || key.kind == KeyEventKind::Repeat {
                            keys_in_window += 1;
                            if app.focus == Pane::Terminal {
                                last_term_input = Some(std::time::Instant::now());
                            }
                        }
                        app.handle_key(key)?;
                    }
                    Event::Mouse(m) => app.handle_mouse(m),
                    Event::Paste(s) => {
                        if app.focus == Pane::Terminal {
                            last_term_input = Some(std::time::Instant::now());
                        }
                        app.handle_paste(&s);
                    }
                    Event::FocusLost => {
                        app.on_window_focus_lost();
                    }
                    Event::Resize(_, _) => {
                        // Alt-screen reflow blanks the activity bar's SGR cells
                        // but iTerm2's OSC-1337 image layer survives, so a plain
                        // re-emit ghosts a fresh icon over the stale one. Re-mark
                        // dirty AND arm a one-shot terminal.clear() to evict it.
                        app.on_resize();
                        // Under dtach a reattach arrives as a bare WINCH into a
                        // terminal that never saw the startup DECSETs: without
                        // this re-assert the mouse (and bracketed paste, kitty
                        // keyboard flags, alt screen) stays dead until the next
                        // updater relaunch happens to re-exec croft.
                        if app.session.persistent {
                            use std::io::Write;
                            let out = terminal.backend_mut();
                            let _ = out.write_all(&reattach_reassert_seq(app.theme));
                            let _ = out.flush();
                            // The re-assert set the steady bar; resend the
                            // overwrite block on the next draw if wanted.
                            app.caret_style_sent = (false, false);
                        }
                    }
                    _ => {}
                }
                if !event::poll(Duration::ZERO)? {
                    break;
                }
            }
            needs_redraw = true;
            input_driven = true;
        }
        poll_max_us = poll_max_us.max(poll_start.elapsed().as_micros());
        // Drive edge auto-scroll for an in-progress terminal drag-selection
        // even when the pointer is held still (no fresh events): the poll
        // above wakes us every 8 ms during the drag, advancing the selection while
        // the pointer stays pinned past the pane edge.
        if app.tick_terminal_autoscroll() {
            needs_redraw = true;
        }
    }
    Ok(())
}

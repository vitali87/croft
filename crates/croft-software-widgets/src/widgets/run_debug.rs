mod repl;

use crate::widgets::drawn_rows::follow;
use crate::widgets::scrollbar;
use crate::widgets::surface::put_clipped;
use crate::widgets::view_cx::ViewCx;
use ratatui::{
    buffer::Buffer,
    layout::{Alignment, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Paragraph, Widget, Wrap},
};
use std::path::PathBuf;

const BODY_FG_RGB: (u8, u8, u8) = (0xb0, 0xb8, 0xc8);
const TITLE_FG_RGB: (u8, u8, u8) = (0xff, 0xff, 0xff);
const FOCUS_BORDER_RGB: (u8, u8, u8) = (0x4e, 0x9a, 0xff);

// --- Debug-panel (Variant A "Darcula") palette. Fixed darks chosen to read
// well on both the Black (#000) and Dark Blue (#1e222e) theme backgrounds. ---
const DBG_BAR_BG: Color = Color::Rgb(0x1c, 0x27, 0x33); // section-header bar fill
const DBG_BAR_FG: Color = Color::Rgb(0x8f, 0xd9, 0xcf); // section-header text
const DBG_FRAME_BG: Color = Color::Rgb(0x20, 0x2a, 0x37); // selected-frame fill
const DBG_ACCENT: Color = Color::Rgb(0x5c, 0xd6, 0xc8); // brand teal stripe / caret
const DBG_SCOPE: Color = Color::Rgb(0xc8, 0xa0, 0x6a); // Locals / Globals (gold)
const DBG_NAME: Color = Color::Rgb(0xbc, 0xbe, 0xc4); // identifiers / var names
const DBG_EQ: Color = Color::Rgb(0x6b, 0x72, 0x80); // "="
const DBG_TYPE: Color = Color::Rgb(0x78, 0x7c, 0x80); // ": type"
const DBG_STR: Color = Color::Rgb(0x6a, 0xab, 0x73); // strings / collections
const DBG_NUM: Color = Color::Rgb(0x2a, 0xac, 0xb8); // numbers
const DBG_KW: Color = Color::Rgb(0xcf, 0x8e, 0x6d); // None / bool
const DBG_CHEV: Color = Color::Rgb(0x5c, 0x66, 0x75); // expand chevrons
const DBG_LOC: Color = Color::Rgb(0x6b, 0x76, 0x89); // file:line / dim console
const DBG_PILL_BG: Color = Color::Rgb(0x0e, 0x7e, 0x76); // status pill
const DBG_PILL_FG: Color = Color::Rgb(0xdf, 0xfd, 0xf7);
const DBG_FRAME_SEL_FG: Color = Color::Rgb(0xff, 0xff, 0xff);
/// The keyboard's row (#2748): Source Control's list selection colour.
const DBG_CURSOR_BG: Color = Color::Rgb(0x26, 0x4f, 0x78);
const DBG_FIELD_BG: Color = Color::Rgb(0x0d, 0x11, 0x17); // REPL input field fill
const DBG_PLACEHOLDER: Color = Color::Rgb(0x4b, 0x55, 0x63); // ghost hint text

/// One button of the debug toolbar (#1545): VS Code's debug toolbar,
/// docked at the top of the Run and Debug panel while a session is live,
/// so a session can be driven by mouse when the F-keys never arrive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DebugControl {
    Continue,
    Pause,
    StepOver,
    StepInto,
    StepOut,
    Restart,
    Stop,
}

impl DebugControl {
    /// The toolbar left to right: Continue while paused, Pause while
    /// running, then the steps, Restart and Stop.
    pub fn toolbar(paused: bool) -> [DebugControl; 6] {
        [
            if paused {
                DebugControl::Continue
            } else {
                DebugControl::Pause
            },
            DebugControl::StepOver,
            DebugControl::StepInto,
            DebugControl::StepOut,
            DebugControl::Restart,
            DebugControl::Stop,
        ]
    }

    /// The codicon VS Code draws for it (`debug-continue`, `debug-pause`,
    /// `debug-step-over`, `debug-step-into`, `debug-step-out`,
    /// `debug-restart`, `debug-stop`).
    pub fn glyph(self) -> char {
        match self {
            DebugControl::Continue => '\u{eacf}',
            DebugControl::Pause => '\u{ead1}',
            DebugControl::StepOver => '\u{ead6}',
            DebugControl::StepInto => '\u{ead4}',
            DebugControl::StepOut => '\u{ead5}',
            DebugControl::Restart => '\u{ead2}',
            DebugControl::Stop => '\u{ead7}',
        }
    }

    /// The button's name and key, shown while the pointer is over it.
    pub fn tooltip(self) -> &'static str {
        match self {
            DebugControl::Continue => "Continue (F5)",
            DebugControl::Pause => "Pause (F6)",
            DebugControl::StepOver => "Step Over (F10)",
            DebugControl::StepInto => "Step Into (F11)",
            DebugControl::StepOut => "Step Out (Shift+F11)",
            DebugControl::Restart => "Restart (Ctrl+Shift+F5)",
            DebugControl::Stop => "Stop (Shift+F5)",
        }
    }

    /// Whether it acts in this state: the steps need a paused thread.
    pub fn enabled(self, paused: bool) -> bool {
        paused
            || !matches!(
                self,
                DebugControl::StepOver | DebugControl::StepInto | DebugControl::StepOut
            )
    }
}

/// Add a background colour to `style` when `bg` is `Some` (so a selected frame's
/// segments share its highlight fill).
fn with_bg(style: Style, bg: Option<Color>) -> Style {
    match bg {
        Some(c) => style.bg(c),
        None => style,
    }
}

/// Word-wrap the panel's feedback line to rows at most `width` display
/// columns wide (#944): a launch error is the message most worth reading and
/// is usually far wider than the sidebar, so it gets as many rows as it
/// needs instead of running across the border into the editor. A word wider
/// than a row is split at the row's edge.
fn wrap_feedback(text: &str, width: usize) -> Vec<String> {
    use unicode_width::UnicodeWidthChar;
    let width = width.max(1);
    let mut rows = Vec::new();
    let mut row = String::new();
    let mut used = 0;
    for word in text.split_whitespace() {
        let w: usize = word.chars().map(|c| c.width().unwrap_or(0)).sum();
        if used > 0 && used + 1 + w > width {
            rows.push(std::mem::take(&mut row));
            used = 0;
        }
        if used > 0 {
            row.push(' ');
            used += 1;
        }
        for c in word.chars() {
            let cw = c.width().unwrap_or(0);
            if used + cw > width && used > 0 {
                rows.push(std::mem::take(&mut row));
                used = 0;
            }
            row.push(c);
            used += cw;
        }
    }
    if !row.is_empty() {
        rows.push(row);
    }
    rows
}

/// One wrapped console row: runs of text, each in the style its program
/// output set (#1501).
type ConsoleRow = Vec<(String, crate::ansi_text::AnsiStyle)>;

/// Soft-wrap one console line into rows at most `width` display columns
/// wide, the way a terminal wraps (#867): whitespace is kept, so a
/// traceback's indentation survives, a wide glyph never straddles two rows,
/// and a tab is four spaces. An empty line is one empty row. Each character
/// keeps the colour its span gives it, so a coloured word wrapped across two
/// rows is coloured on both (#1501).
///
/// Only the last `keep` rows are returned, oldest first, and only they are
/// built: a row that scrolls out of the kept tail lends its buffer to the
/// next, so a program printing one enormous line costs a scan of it per
/// frame but never a string per row (#867 review).
fn wrap_console_line_tail(
    line: &crate::ansi_text::AnsiLine,
    width: usize,
    keep: usize,
) -> Vec<ConsoleRow> {
    use unicode_width::UnicodeWidthChar;
    if keep == 0 {
        return Vec::new();
    }
    let width = width.max(1);
    let mut rows: std::collections::VecDeque<ConsoleRow> = std::collections::VecDeque::new();
    let mut row = ConsoleRow::new();
    let mut used = 0;
    let mut span = 0;
    for (at, c) in line.text.char_indices() {
        while line.spans.get(span).is_some_and(|s| s.end <= at) {
            span += 1;
        }
        let style = line
            .spans
            .get(span)
            .filter(|s| s.start <= at)
            .map(|s| s.style)
            .unwrap_or_default();
        // A tab is four spaces.
        let (c, n) = if c == '\t' { (' ', 4) } else { (c, 1) };
        let w = c.width().unwrap_or(0);
        for _ in 0..n {
            if used + w > width && !row.is_empty() {
                rows.push_back(std::mem::take(&mut row));
                // With the row in progress, `keep` rows are kept: once the
                // finished ones reach `keep`, the oldest one's buffer becomes
                // the next row instead of a fresh allocation.
                if rows.len() >= keep {
                    row = rows.pop_front().unwrap_or_default();
                    row.clear();
                }
                used = 0;
            }
            match row.last_mut() {
                Some((text, st)) if *st == style => text.push(c),
                _ => row.push((c.to_string(), style)),
            }
            used += w;
        }
    }
    rows.push_back(row);
    rows.into()
}

/// Paint one wrapped console row at (`x`, `y`), at most `width` columns,
/// each run in `base` overlaid with its own colours.
fn put_console_row(
    cx: &ViewCx,
    buf: &mut Buffer,
    x: u16,
    y: u16,
    row: &ConsoleRow,
    width: u16,
    base: Style,
) {
    let right = x.saturating_add(width);
    let mut at = x;
    for (text, st) in row {
        if at >= right {
            break;
        }
        let style = console_run_style(base, *st, cx.theme);
        let (end, _) = buf.set_stringn(at, y, text, (right - at) as usize, style);
        at = end;
    }
}

/// The style a console run paints in: `base` (the line's own colour), with
/// whatever the program's colour sequences set on top (#1501). Inverse is
/// left to the terminal, which knows the pair it swaps.
fn console_run_style(
    base: Style,
    st: crate::ansi_text::AnsiStyle,
    theme: crate::theme::Theme,
) -> Style {
    use crate::ansi_text::ansi_color_to_tui;
    let mut style = base;
    if let Some(c) = st.fg {
        style = style.fg(ansi_color_to_tui(c, theme));
    }
    if let Some(c) = st.bg {
        style = style.bg(ansi_color_to_tui(c, theme));
    }
    for (on, m) in [
        (st.bold, Modifier::BOLD),
        (st.dim, Modifier::DIM),
        (st.italic, Modifier::ITALIC),
        (st.underline, Modifier::UNDERLINED),
        (st.inverse, Modifier::REVERSED),
        (st.strikeout, Modifier::CROSSED_OUT),
    ] {
        if on {
            style = style.add_modifier(m);
        }
    }
    style
}

/// Colour a Python value by its `type_name` (PyCharm/Darcula-ish): strings and
/// collections green, numbers cyan, None/bool orange, everything else (objects)
/// the neutral name grey.
fn value_color(type_name: &str, theme: crate::theme::Theme) -> Color {
    match type_name {
        "str" => theme.ui(DBG_STR),
        "int" | "float" | "complex" => theme.ui(DBG_NUM),
        "bool" | "NoneType" => theme.ui(DBG_KW),
        "list" | "tuple" | "dict" | "set" | "frozenset" | "bytes" | "bytearray" => {
            theme.ui(DBG_STR)
        }
        _ => theme.ui(DBG_NAME),
    }
}

/// Cells reserved above the headline for the OSC-1337 debug-alt icon
/// overlay. Six cells wide × three cells tall lands a roughly 60×60-pixel
/// codicon at typical iTerm2 cell sizes (10×20 px), matching the VS Code
/// empty-state proportions the user supplied. The image is painted post-
/// frame by `App::flush_run_debug_icon_overlay`; on view change away from
/// Run-Debug the App's `terminal.clear()` evicts the cached image cells
/// (the same pipeline the welcome wordmark and editor preview use).
pub const RUN_DEBUG_ICON_CELLS_W: u16 = 6;
pub const RUN_DEBUG_ICON_CELLS_H: u16 = 3;

/// What a [`DebugRow`] represents, so a click can act on it (navigate to a
/// frame, expand a variable) and so the renderer can colour each part. Each
/// variant carries the structured pieces the renderer styles independently
/// (name vs value vs type), PyCharm-style.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DebugRowKind {
    /// A section header ("CALL STACK", "VARIABLES") drawn as a filled bar.
    Header { title: String },
    /// A call-stack frame; `name` is the function, `location` is `file:line`.
    Frame {
        id: i64,
        selected: bool,
        name: String,
        location: String,
    },
    /// A thread (a goroutine, under delve) in the CALL STACK when the
    /// debuggee has more than one (#264); `selected` is the one whose frames
    /// are listed and that stepping applies to.
    Thread {
        id: i64,
        name: String,
        selected: bool,
    },
    /// A scope container row ("Locals", "Globals"). `open` is `Some` for an
    /// expensive scope (#1421), which opens on click and shows a chevron;
    /// `None` for one that is always open. `index` is its position in the
    /// session's scopes.
    Scope {
        name: String,
        index: usize,
        open: Option<bool>,
    },
    /// A variable. `reference > 0` means expandable; `value`/`type_name` are
    /// coloured by type.
    Variable {
        reference: i64,
        /// Container that supplied this row. A leaf's own reference is zero.
        parent_ref: i64,
        expandable: bool,
        expanded: bool,
        name: String,
        value: String,
        type_name: String,
        /// The adapter's `evaluateName`, for Copy as Expression and Add to
        /// Watch (#1546).
        evaluate_name: Option<String>,
    },
    /// A watch expression (#112). `available` false renders `<not available>`
    /// (the adapter rejected it); `changed` highlights a value that differs
    /// from the previous stop; `pending` shows a placeholder until the
    /// evaluate response lands; `reference > 0` (`expandable`) draws a chevron
    /// and expands its children like a variable (#1405).
    Watch {
        /// Index into the App's expression list — carried IN the row so the
        /// remove `✕` maps to the right expression even when `debug_scroll`
        /// has skipped earlier Watch rows (a render-order counter restarted
        /// at the first VISIBLE row and removed the wrong one).
        index: usize,
        expression: String,
        value: String,
        available: bool,
        changed: bool,
        pending: bool,
        reference: i64,
        expandable: bool,
        expanded: bool,
    },
    /// An expandable structured REPL evaluation result in the Debug Console (#1405).
    ReplResult {
        reference: i64,
        expanded: bool,
        expression: String,
        value: String,
    },
    /// The trailing "+ Add Expression" affordance row of the WATCH section.
    WatchAdd,
    /// A breakpoint (#250): `index` into [`RunDebugPanel::breakpoints`].
    /// Clicking the row jumps to it; the `✕` removes it. `path` and `line`
    /// (1-based) say which breakpoint it is, so the keyboard's row follows
    /// it when one above it goes (#2748).
    Breakpoint {
        index: usize,
        path: PathBuf,
        line: usize,
    },
    /// A checkable exception-breakpoint filter under BREAKPOINTS (#975).
    /// Clicking or pressing Enter/Space toggles the filter.
    ExceptionFilter {
        id: String,
        label: String,
        enabled: bool,
    },
}

/// One checkable exception-breakpoint filter under BREAKPOINTS (#975).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExceptionFilterItem {
    /// Adapter filter id (`"raised"`, `"uncaught"`, `"all"`, `"userUnhandled"`, …).
    pub id: String,
    /// Human-readable label shown beside the checkbox.
    pub label: String,
    pub enabled: bool,
}

/// One breakpoint as the BREAKPOINTS list shows it (#250), filled by the app
/// from the editor's breakpoints on every refresh, running or not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BreakpointItem {
    pub path: PathBuf,
    /// 1-based, as the editor stores breakpoint lines.
    pub line: usize,
    /// `file.rs:12`.
    pub label: String,
    /// `if <condition>` or `log <message>` for a conditional breakpoint or a
    /// logpoint; `None` for a plain one.
    pub detail: Option<String>,
}

/// What names a breakpoint for a click: its file and 1-based line.
type BreakpointKey = (PathBuf, usize);

/// One rendered line of the paused-state debug tree. The app builds these from
/// the session; the panel renders them and maps clicks back to them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DebugRow {
    pub indent: u8,
    pub kind: DebugRowKind,
}

/// What makes a row the same row across a rebuild (#2748): what it shows,
/// not where. A variable has no id of its own (every leaf's reference is
/// 0), so its name, expression and depth stand for it; its parents and its
/// place among same-keyed siblings ([`row_chain`]) tell apart the rest.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RowKey<'a> {
    Header(&'a str),
    Frame(i64),
    Thread(i64),
    Scope(&'a str, usize),
    Variable(&'a str, Option<&'a str>, u8),
    Watch(&'a str),
    ReplResult(&'a str, i64),
    WatchAdd,
    Breakpoint(&'a std::path::Path, usize),
    ExceptionFilter(&'a str),
}

fn row_key(row: &DebugRow) -> RowKey<'_> {
    use DebugRowKind as K;
    match &row.kind {
        K::Header { title } => RowKey::Header(title),
        K::Frame { id, .. } => RowKey::Frame(*id),
        K::Thread { id, .. } => RowKey::Thread(*id),
        K::Scope { name, index, .. } => RowKey::Scope(name, *index),
        K::Variable {
            name,
            evaluate_name,
            ..
        } => RowKey::Variable(name, evaluate_name.as_deref(), row.indent),
        K::Watch { expression, .. } => RowKey::Watch(expression),
        K::ReplResult {
            expression,
            reference,
            ..
        } => RowKey::ReplResult(expression, *reference),
        K::WatchAdd => RowKey::WatchAdd,
        K::Breakpoint { path, line, .. } => RowKey::Breakpoint(path, *line),
        K::ExceptionFilter { id, .. } => RowKey::ExceptionFilter(id),
    }
}

/// Each row's parent (#2748): the closest row above it with less indent,
/// `None` for a section header. One pass, so a rebuild of a long list of
/// variables stays linear.
fn row_parents(rows: &[DebugRow]) -> Vec<Option<usize>> {
    let mut open: Vec<usize> = Vec::new();
    rows.iter()
        .enumerate()
        .map(|(i, row)| {
            while open.last().is_some_and(|&j| rows[j].indent >= row.indent) {
                open.pop();
            }
            let parent = if row.indent == 0 {
                None
            } else {
                open.last().copied()
            };
            open.push(i);
            parent
        })
        .collect()
}

/// Row `at` as the steps down to it from its section header (#2748): each
/// step is a row's [`RowKey`] and how many earlier siblings share that
/// key. VS Code ids its variables the same way: the parent's id, the name,
/// and a count of same-named siblings before it. So two same-named fields
/// under different objects differ by their parents, and an adapter's two
/// same-named siblings by their count, at every depth.
fn row_chain<'a>(
    rows: &'a [DebugRow],
    parents: &[Option<usize>],
    at: usize,
) -> Vec<(RowKey<'a>, usize)> {
    let mut chain = Vec::new();
    let mut here = Some(at);
    while let Some(y) = here {
        let key = row_key(&rows[y]);
        let from = parents[y].map_or(0, |p| p + 1);
        let twin = (from..y)
            .filter(|&j| parents[j] == parents[y] && row_key(&rows[j]) == key)
            .count();
        chain.push((key, twin));
        here = parents[y];
    }
    chain.reverse();
    chain
}

/// The row `chain` names in `rows` (#2748), found top-down: each step looks
/// only among the children of the row the step before found, and stops at
/// its match, so a rebuild of a long variable list stays linear.
fn find_chain(
    rows: &[DebugRow],
    parents: &[Option<usize>],
    chain: &[(RowKey<'_>, usize)],
) -> Option<usize> {
    let mut found: Option<usize> = None;
    for &(key, twin) in chain {
        let parent = found;
        let from = parent.map_or(0, |p| p + 1);
        found = Some(
            (from..rows.len())
                .take_while(|&i| parent.is_none_or(|p| rows[i].indent > rows[p].indent))
                .filter(|&i| parents[i] == parent && row_key(&rows[i]) == key)
                .nth(twin)?,
        );
    }
    found
}

pub struct RunDebugPanel {
    pub active_file: Option<PathBuf>,
    /// Whether the active file is something croft can run or debug. When false
    /// (e.g. an extensionless `.git/config`) the empty state shows a "can't run
    /// this file" note instead of an actionable button. Set by the app.
    pub runnable: bool,
    /// Whether the button's action is debug (compiled source: build + lldb)
    /// rather than run-in-terminal (scripts / executables). Drives both the
    /// button verb ("Debug" vs "Run") and the click dispatch. Set by the app.
    pub run_is_debug: bool,
    pub last_area: Rect,
    pub last_button_area: Rect,
    /// How many launch.json configurations the workspace declares (#250) and
    /// which one F5 starts (`None` = zero-config active file). Set by the
    /// app's `refresh_run_debug` sync; drives the config row under the button.
    pub config_count: usize,
    pub selected_config: Option<String>,
    /// Hit area of the config row painted this frame; clicking it opens the
    /// Debug Configuration picker. Default when no row was painted.
    pub last_config_area: Rect,
    /// When a debug session is paused, the app fills these rows (call stack +
    /// variables) and sets `debug_active`; the panel then renders the tree
    /// instead of the empty-state Run button.
    pub debug_active: bool,
    /// A selected configuration is running without debugger controls (#1404).
    pub no_debug: bool,
    /// Remove-`✕` hit cells for Watch rows painted this frame: `(y, x,
    /// index into the app's expressions, expression)`. Cleared at every tree
    /// render. A click follows the expression (#2753): a remove read before
    /// the next frame may have moved it up.
    watch_remove_rects: Vec<(u16, u16, usize, String)>,
    /// Every breakpoint, for the BREAKPOINTS list (#250).
    pub breakpoints: Vec<BreakpointItem>,
    /// Checkable exception-breakpoint filters under BREAKPOINTS (#975).
    pub exception_filters: Vec<ExceptionFilterItem>,
    /// Idle checkbox rows this frame (active sessions use the row tree): `(y, filter id)`.
    exception_filter_rects: Vec<(u16, String)>,
    /// Painted breakpoint rows this frame: `(y, index, file and line)`, and
    /// their remove `✕` cells `(y, x, index, file and line)`. Cleared at
    /// every render. A click follows the breakpoint it was drawn for
    /// (#2753), as it does the watch.
    breakpoint_row_rects: Vec<(u16, usize, BreakpointKey)>,
    breakpoint_remove_rects: Vec<(u16, u16, usize, BreakpointKey)>,
    pub debug_status: String,
    /// Whether the live session is paused (set by the app with the rows),
    /// which decides Continue vs Pause and whether the steps act (#1545).
    pub debug_paused: bool,
    /// The debug toolbar's buttons this frame: `(y, x, control)`, each
    /// button three cells wide from `x`. Cleared at every render.
    debug_control_rects: Vec<(u16, u16, DebugControl)>,
    pub debug_rows: Vec<DebugRow>,
    pub debug_scroll: usize,
    /// The row the keyboard is on (#2748), an index into `debug_rows`, or
    /// `None` while the expression prompt has the keys. Never a section
    /// header: [`Self::settle_row_cursor`] keeps it off them.
    pub row_cursor: Option<usize>,
    /// Screen y of the first rendered debug row and how many rows were drawn,
    /// recorded each frame so a click can be mapped to a row index.
    pub last_debug_row_y0: u16,
    pub last_debug_rows_shown: usize,
    /// The scroll those rows were drawn with (#2751). A click is matched
    /// against it: the screen shows it until the next frame, while a key or
    /// wheel step read in the same burst has already moved `debug_scroll`.
    pub last_debug_scroll: usize,
    /// Changes only when a rebuilt row is actually painted. A stationary
    /// pointer can now be over a different object or an updated value.
    pub hint_revision: u64,
    /// The tree's scrollbar lane, empty while the rows fit (#962).
    pub last_scrollbar: Rect,
    /// The rows those were, when a rebuild has replaced them since (#2751):
    /// a click read before the next frame follows the row it was drawn on to
    /// where the rebuild put it, as the keyboard does, since a click on a
    /// scope or a watch's remove button in the same burst may have moved it.
    replaced_debug_rows: Option<Vec<DebugRow>>,
    /// Tail of the debug console (program output + REPL echoes/results), set by
    /// the app each refresh; rendered below the variables tree.
    pub console_tail: Vec<crate::ansi_text::AnsiLine>,
    /// Current REPL input line, rendered as a `❯` prompt at the panel bottom.
    pub repl_input: String,
    repl: repl::ReplState,
    /// Caret inside `repl_input` as a char index; `None` follows the end (#2009).
    repl_caret: Option<usize>,
    /// The `❯` prompt's row painted this frame (#2748): a click there gives
    /// the prompt the keys back from the rows. Default when none was drawn.
    pub last_prompt_area: Rect,
    /// Top-left cell of the OSC-1337 icon overlay block. The post-draw
    /// flush in `App` reads this to emit the rasterised debug-alt PNG
    /// above the headline. `None` when the panel hasn't been laid out,
    /// or when the panel is too short for the icon to fit alongside
    /// the rest of the cluster.
    pub last_icon_cell: Option<(u16, u16)>,
    pub feedback: Option<String>,
    pub feedback_is_error: bool,
    /// True from when a debug session ends until the next one starts. While set
    /// (and `console_tail` is non-empty) the idle panel keeps the just-ended
    /// session's console output on screen instead of wiping straight back to the
    /// Run button, so a fast-exiting program's output/errors stay readable.
    pub session_ended: bool,
}

impl RunDebugPanel {
    pub fn new() -> Self {
        Self {
            active_file: None,
            runnable: false,
            run_is_debug: false,
            last_area: Rect::default(),
            last_button_area: Rect::default(),
            config_count: 0,
            selected_config: None,
            last_config_area: Rect::default(),
            debug_active: false,
            no_debug: false,
            watch_remove_rects: Vec::new(),
            breakpoints: Vec::new(),
            exception_filters: Vec::new(),
            exception_filter_rects: Vec::new(),
            breakpoint_row_rects: Vec::new(),
            breakpoint_remove_rects: Vec::new(),
            debug_status: String::new(),
            debug_paused: false,
            debug_control_rects: Vec::new(),
            debug_rows: Vec::new(),
            debug_scroll: 0,
            row_cursor: None,
            last_debug_row_y0: 0,
            last_debug_rows_shown: 0,
            last_debug_scroll: 0,
            hint_revision: 0,
            last_scrollbar: Rect::default(),
            replaced_debug_rows: None,
            console_tail: Vec::new(),
            repl_input: String::new(),
            repl: repl::ReplState::default(),
            repl_caret: None,
            last_prompt_area: Rect::default(),
            last_icon_cell: None,
            feedback: None,
            feedback_is_error: false,
            session_ended: false,
        }
    }

    /// Caret position in `repl_input`, as a char index.
    pub fn repl_caret(&self) -> usize {
        crate::widgets::line_edit::opt_caret(&self.repl_input, self.repl_caret)
    }

    /// Move the REPL caret with `step(input, caret)`.
    pub fn move_repl_caret(&mut self, step: impl FnOnce(&str, usize) -> usize) {
        self.dismiss_repl_completions();
        crate::widgets::line_edit::walk_opt(&self.repl_input, &mut self.repl_caret, step);
    }

    /// Insert `c` at the REPL caret.
    pub fn push_repl_char(&mut self, c: char) {
        self.insert_repl(c.encode_utf8(&mut [0u8; 4]));
    }

    /// Delete one cluster (or word) before the REPL caret.
    pub fn backspace_repl(&mut self, word: bool) {
        self.dismiss_repl_completions();
        crate::widgets::line_edit::edit_opt(&mut self.repl_input, &mut self.repl_caret, |t, at| {
            crate::widgets::line_edit::delete_before(t, at, word)
        });
    }

    /// Delete one cluster (or word) at the REPL caret.
    pub fn delete_repl(&mut self, word: bool) {
        self.dismiss_repl_completions();
        crate::widgets::line_edit::edit_opt(&mut self.repl_input, &mut self.repl_caret, |t, at| {
            crate::widgets::line_edit::delete_at(t, at, word)
        });
    }

    /// Clear the REPL prompt and reset its caret.
    pub fn clear_repl(&mut self) {
        self.dismiss_repl_completions();
        self.repl.recall = None;
        self.repl_input.clear();
        self.repl_caret = None;
    }

    /// Map a click to the watch whose remove `✕` the last frame drew at
    /// `(x, y)`: its index in `watches`, the app's expressions as they are
    /// now, or `None` once it is gone (#2753).
    pub fn watch_remove_at(&self, x: u16, y: u16, watches: &[String]) -> Option<usize> {
        let (_, _, at, expression) = self
            .watch_remove_rects
            .iter()
            .find(|&&(ry, rx, ..)| ry == y && (x == rx || x == rx + 1))?;
        follow(*at, expression, watches.len(), |i, e| watches[i] == *e)
    }

    /// The debug toolbar button painted at `(x, y)`, if it acts in the
    /// session's state; a greyed-out step button is not one (#1545).
    pub fn debug_control_at(&self, x: u16, y: u16) -> Option<DebugControl> {
        self.debug_control_painted_at(x, y)
            .filter(|c| c.enabled(self.debug_paused))
    }

    /// The debug toolbar button painted at `(x, y)`, greyed out or not: the
    /// one whose name and key the pointer's tooltip shows.
    pub fn debug_control_painted_at(&self, x: u16, y: u16) -> Option<DebugControl> {
        self.debug_control_rects
            .iter()
            .find(|&&(ry, rx, _)| ry == y && (rx..rx + 3).contains(&x))
            .map(|&(_, _, c)| c)
    }

    /// Map a click to a painted breakpoint (#250): the index into
    /// `breakpoints` of the one the last frame drew there, where it is now
    /// (#2753), and whether it landed on the remove `✕`. `None` once that
    /// breakpoint is gone.
    pub fn breakpoint_at(&self, x: u16, y: u16) -> Option<(usize, bool)> {
        let now = |at: usize, (path, line): &BreakpointKey| {
            follow(at, &(path, *line), self.breakpoints.len(), |i, &(p, l)| {
                self.breakpoints[i].path == *p && self.breakpoints[i].line == l
            })
        };
        if let Some((_, _, at, key)) = self
            .breakpoint_remove_rects
            .iter()
            .find(|&&(ry, rx, ..)| ry == y && (x == rx || x == rx + 1))
        {
            return now(*at, key).map(|i| (i, true));
        }
        let (_, at, key) = self
            .breakpoint_row_rects
            .iter()
            .find(|&&(ry, ..)| ry == y)?;
        now(*at, key).map(|i| (i, false))
    }

    /// Map a click at screen row `y` to a painted exception-filter checkbox
    /// under BREAKPOINTS (#975), returning its filter id.
    pub fn exception_filter_at(&self, y: u16) -> Option<String> {
        self.exception_filter_rects
            .iter()
            .find(|&&(ry, _)| ry == y)
            .map(|(_, id)| id.clone())
    }

    /// Paint one checkable exception-filter row on `y` between `x0` and `right` (#975).
    fn put_exception_filter(
        cx: &ViewCx,
        buf: &mut Buffer,
        label: &str,
        enabled: bool,
        x0: u16,
        y: u16,
        right: u16,
    ) {
        let box_str = if enabled { "[x] " } else { "[ ] " };
        let box_style = if enabled {
            Style::default().fg(cx.theme.ui(Color::Rgb(0xa3, 0xbe, 0x8c)))
        } else {
            Style::default().fg(cx.theme.ui(DBG_TYPE))
        };
        let x = put_clipped(buf, x0, y, right, box_str, box_style);
        put_clipped(
            buf,
            x,
            y,
            right,
            label,
            Style::default().fg(cx.theme.ui(DBG_NAME)),
        );
    }

    /// Paint one breakpoint on row `y` between `x0` and `right`, recording
    /// its click cells.
    fn put_breakpoint(
        &mut self,
        cx: &ViewCx,
        buf: &mut Buffer,
        index: usize,
        x0: u16,
        y: u16,
        right: u16,
    ) {
        let Some(bp) = self.breakpoints.get(index).cloned() else {
            return;
        };
        let text_right = right.saturating_sub(3);
        let mut x = put_clipped(
            buf,
            x0,
            y,
            text_right,
            "\u{25cf} ",
            Style::default().fg(cx.theme.ui(Color::Rgb(0xe5, 0x14, 0x00))),
        );
        x = put_clipped(
            buf,
            x,
            y,
            text_right,
            &bp.label,
            Style::default().fg(cx.theme.ui(DBG_NAME)),
        );
        if let Some(detail) = &bp.detail {
            put_clipped(
                buf,
                x + 1,
                y,
                text_right,
                detail,
                Style::default()
                    .fg(cx.theme.ui(DBG_TYPE))
                    .add_modifier(Modifier::ITALIC),
            );
        }
        let key = (bp.path.clone(), bp.line);
        self.breakpoint_row_rects.push((y, index, key.clone()));
        if right > x0 + 2 {
            let rx = right - 2;
            put_clipped(
                buf,
                rx,
                y,
                right,
                "\u{2715}",
                Style::default().fg(cx.theme.ui(DBG_TYPE)),
            );
            self.breakpoint_remove_rects.push((y, rx, index, key));
        }
    }

    /// Map a click at screen row `y` to the index of the debug row drawn there,
    /// or `None` if the click missed the rendered rows.
    pub fn debug_row_at(&self, y: u16) -> Option<usize> {
        if !self.debug_active || self.last_debug_rows_shown == 0 || y < self.last_debug_row_y0 {
            return None;
        }
        let offset = (y - self.last_debug_row_y0) as usize;
        if offset >= self.last_debug_rows_shown {
            return None;
        }
        let at = self.last_debug_scroll + offset;
        let Some(drawn) = &self.replaced_debug_rows else {
            return (at < self.debug_rows.len()).then_some(at);
        };
        if at >= drawn.len() {
            return None;
        }
        let chain = row_chain(drawn, &row_parents(drawn), at);
        find_chain(&self.debug_rows, &row_parents(&self.debug_rows), &chain)
    }

    /// Whether the keyboard cursor can rest on row `idx`: any row but a
    /// section header (#2748).
    fn takes_cursor(&self, idx: usize) -> bool {
        self.debug_rows
            .get(idx)
            .is_some_and(|row| !matches!(row.kind, DebugRowKind::Header { .. }))
    }

    /// The nearest row the cursor can rest on from `from` on, looking down
    /// (or up), `from` itself included.
    fn cursor_row_from(&self, from: usize, down: bool) -> Option<usize> {
        if down {
            (from..self.debug_rows.len()).find(|&i| self.takes_cursor(i))
        } else {
            (0..=from.min(self.debug_rows.len().saturating_sub(1)))
                .rev()
                .find(|&i| self.takes_cursor(i))
        }
    }

    /// Give the rows the keys (#2748): the cursor on the first row, or the
    /// last with `last`. False, and the prompt keeps the keys, when no row
    /// can take the cursor.
    pub fn enter_rows(&mut self, last: bool) -> bool {
        let row = if last {
            self.debug_rows
                .len()
                .checked_sub(1)
                .and_then(|end| self.cursor_row_from(end, false))
        } else {
            self.cursor_row_from(0, true)
        };
        self.row_cursor = row;
        if !last {
            // Keep the leading CALL STACK heading when going Home.
            self.debug_scroll = 0;
        }
        self.scroll_row_cursor_into_view();
        row.is_some()
    }

    /// Whether a click at `(x, y)` landed on the `❯` prompt (#2748).
    pub fn prompt_at(&self, x: u16, y: u16) -> bool {
        self.debug_active && crate::widgets::hover::contains(self.last_prompt_area, Some((x, y)))
    }

    /// Put the row cursor on row `idx`, a row a click landed on, when the
    /// cursor can rest there: mouse and keyboard agree on the row, as in VS
    /// Code's lists.
    pub fn put_row_cursor(&mut self, idx: usize) {
        if self.takes_cursor(idx) {
            self.row_cursor = Some(idx);
        }
    }

    /// Move the row cursor `by` rows, down for a positive count, past the
    /// headers, stopping at the first and last rows.
    pub fn move_row_cursor(&mut self, by: isize) {
        let Some(at) = self.row_cursor else {
            return;
        };
        let target = at
            .saturating_add_signed(by)
            .min(self.debug_rows.len().saturating_sub(1));
        let down = by > 0;
        self.row_cursor = self
            .cursor_row_from(target, down)
            .or_else(|| self.cursor_row_from(target, !down))
            .or(Some(at));
        self.scroll_row_cursor_into_view();
    }

    /// How many rows one PageUp / PageDown moves: the rows drawn last frame.
    pub fn row_page(&self) -> isize {
        self.last_debug_rows_shown.max(1) as isize
    }

    /// Scroll the tree independently of the console. If the keyboard was
    /// on a row, keep it on the nearest visible non-header. Otherwise the
    /// next rebuild would scroll straight back to the old cursor (#962).
    fn scroll_to(&mut self, target: usize) {
        let shown = self.last_debug_rows_shown;
        if !self.debug_active || shown == 0 {
            return;
        }
        let start = target.min(self.debug_rows.len().saturating_sub(shown));
        self.debug_scroll = start;
        let end = (start + shown).min(self.debug_rows.len());
        if let Some(at) = self.row_cursor {
            if at < start {
                self.row_cursor = (start..end).find(|&i| self.takes_cursor(i));
            } else if at >= end {
                self.row_cursor = (start..end).rev().find(|&i| self.takes_cursor(i));
            }
        }
    }

    /// Mouse wheel and PageUp / PageDown from the prompt.
    pub fn scroll_by(&mut self, rows: isize) {
        self.scroll_to(self.debug_scroll.saturating_add_signed(rows));
    }

    /// A click or drag in the scrollbar lane, limited to complete pages.
    pub fn scroll_to_bar_y(&mut self, y: u16) {
        if let Some(bar) = scrollbar::vertical_metrics(
            self.last_scrollbar,
            self.debug_rows.len(),
            self.last_debug_rows_shown,
            self.debug_scroll,
        ) {
            self.scroll_to(scrollbar::scroll_for_y(bar, y));
        }
    }

    /// Scroll so the cursor row is among the rows drawn.
    pub fn scroll_row_cursor_into_view(&mut self) {
        let Some(at) = self.row_cursor else {
            return;
        };
        let shown = self.last_debug_rows_shown.max(1);
        if at < self.debug_scroll {
            self.debug_scroll = at;
        } else if at >= self.debug_scroll + shown {
            self.debug_scroll = at + 1 - shown;
        }
    }

    /// Swap in rebuilt rows (#2748), the keyboard staying on the row it was
    /// on: the same frame, thread, variable, watch or breakpoint, wherever
    /// the rebuild moved it ([`row_chain`]). Rows come and go above it
    /// (another thread's frames, a variable opened), so the index alone
    /// would land on an unrelated row for the next Enter or Delete. When
    /// its row is gone, the prompt has the keys again. A click read before
    /// the next frame follows the row it was drawn on the same way
    /// ([`Self::debug_row_at`]).
    pub fn replace_rows(&mut self, rows: Vec<DebugRow>) {
        let old = std::mem::replace(&mut self.debug_rows, rows);
        self.row_cursor = self.row_cursor.filter(|&at| at < old.len()).and_then(|at| {
            let chain = row_chain(&old, &row_parents(&old), at);
            find_chain(&self.debug_rows, &row_parents(&self.debug_rows), &chain)
        });
        self.settle_row_cursor();
        // The first rows replaced since the frame are the ones on screen.
        self.replaced_debug_rows.get_or_insert(old);
    }

    /// After the rows are rebuilt (#2748): a cursor past the end, or on a
    /// row that became a header, moves to the nearest row that takes it,
    /// and with no such row the prompt has the keys again.
    pub fn settle_row_cursor(&mut self) {
        if !self.debug_active {
            self.row_cursor = None;
            return;
        }
        let Some(at) = self.row_cursor else {
            return;
        };
        let at = at.min(self.debug_rows.len().saturating_sub(1));
        self.row_cursor = self
            .cursor_row_from(at, false)
            .or_else(|| self.cursor_row_from(at, true));
        self.scroll_row_cursor_into_view();
    }

    /// The screen row the cursor row was drawn on last frame, if it was.
    pub fn row_cursor_y(&self) -> Option<u16> {
        let at = self.row_cursor?;
        let offset = at.checked_sub(self.debug_scroll)?;
        (offset < self.last_debug_rows_shown).then(|| self.last_debug_row_y0 + offset as u16)
    }

    pub fn set_active_file(&mut self, path: Option<PathBuf>) {
        self.active_file = path;
    }

    pub fn click_button(&self, x: u16, y: u16) -> bool {
        let r = self.last_button_area;
        r.width > 0
            && r.height > 0
            && x >= r.x
            && x < r.x + r.width
            && y >= r.y
            && y < r.y + r.height
    }

    /// Whether a click lands on the config row under the button (#250).
    pub fn click_config(&self, x: u16, y: u16) -> bool {
        let r = self.last_config_area;
        r.width > 0
            && r.height > 0
            && x >= r.x
            && x < r.x + r.width
            && y >= r.y
            && y < r.y + r.height
    }

    /// The config row's text: the selected configuration's name, or an
    /// invitation when configs exist but none is selected.
    fn config_row_label(&self) -> Option<String> {
        match (&self.selected_config, self.config_count) {
            (Some(name), _) => Some(format!("⚙ {name} ▾")),
            (None, 0) => None,
            // "entries" rather than "configs": the count covers compounds too
            // since #250, and the singular case read "1 debug configs".
            (None, 1) => Some(String::from("⚙ 1 debug entry ▾")),
            (None, n) => Some(format!("⚙ {n} debug entries ▾")),
        }
    }

    /// The newest `max_rows` rows of the console tail, each line soft-wrapped
    /// to `width` columns (#867), oldest first so they paint top-down with
    /// the newest last. Each row says whether its line is a REPL echo
    /// (`❯ expr`), drawn in the accent colour down all its rows.
    fn console_rows(&self, width: usize, max_rows: usize) -> Vec<(ConsoleRow, bool)> {
        let mut rows = Vec::new();
        for line in self.console_tail.iter().rev() {
            let echo = line.text.starts_with('❯');
            let keep = max_rows.saturating_sub(rows.len());
            for row in wrap_console_line_tail(line, width, keep).into_iter().rev() {
                if rows.len() == max_rows {
                    rows.reverse();
                    return rows;
                }
                rows.push((row, echo));
            }
        }
        rows.reverse();
        rows
    }

    /// Render the paused-state tree (Variant A / Darcula): a status pill, the
    /// call-stack + variables tree with type-coloured values, then the console
    /// and a REPL bar pinned to the bottom. Records `last_debug_row_y0` /
    /// `last_debug_rows_shown` for click mapping.
    fn render_debug_tree(&mut self, cx: &ViewCx, inner: Rect, buf: &mut Buffer) {
        self.watch_remove_rects.clear();
        self.breakpoint_row_rects.clear();
        self.breakpoint_remove_rects.clear();
        self.exception_filter_rects.clear();
        self.debug_control_rects.clear();
        let right = inner.x + inner.width;
        let mut y = inner.y;

        // The debug toolbar (#1545): Continue / Pause, Step Over, Step Into,
        // Step Out, Restart, Stop, then the status pill, e.g.
        // " Paused (breakpoint) ". Each button's name and key is its tooltip.
        // A sidebar too narrow for all six wraps them onto further rows, so
        // Stop and the rest stay clickable at the minimum width.
        if !self.debug_status.is_empty() {
            let bottom = inner.y + inner.height;
            let mut x = inner.x + 1;
            for control in DebugControl::toolbar(self.debug_paused) {
                if self.no_debug && !matches!(control, DebugControl::Stop | DebugControl::Restart) {
                    continue;
                }
                if x + 3 > right && x > inner.x + 1 {
                    x = inner.x + 1;
                    y += 1;
                }
                if x + 3 > right || y >= bottom {
                    break;
                }
                let fg = if control.enabled(self.debug_paused) {
                    cx.theme.ui(DBG_PILL_FG)
                } else {
                    cx.theme.ui(DBG_PLACEHOLDER)
                };
                let bg = cx.theme.ui(DBG_BAR_BG);
                buf.set_string(
                    x,
                    y,
                    format!(" {} ", control.glyph()),
                    Style::default().fg(fg).bg(bg),
                );
                self.debug_control_rects.push((y, x, control));
                x += 3;
            }
            let text = format!(" {} ", self.debug_status);
            put_clipped(
                buf,
                x + 1,
                y,
                right,
                &text,
                Style::default()
                    .fg(cx.theme.ui(DBG_PILL_FG))
                    .bg(cx.theme.ui(DBG_PILL_BG))
                    .add_modifier(Modifier::BOLD),
            );
            y += 2;
        }
        if y >= inner.y + inner.height {
            return;
        }

        // Reserve the bottom for the console + the REPL input area. The input
        // area is 2 rows: a "DEBUG CONSOLE" label and the filled input field.
        // The console is sized to its actual row count (capped at 6) so the
        // newest line sits directly above the label and output grows UPWARD,
        // like a terminal — never floating at the top of a fixed-height box.
        // Lines wrap to the panel's width rather than clip at its edge (#867).
        let bottom = inner.y + inner.height;
        let input_h: u16 = 2;
        let console_avail = bottom.saturating_sub(y).saturating_sub(input_h + 2);
        let console_w = inner.width.saturating_sub(2);
        // Completion choices temporarily take the console rows. They never
        // cover debug controls or become click targets in the tree.
        let choices = self.repl.items.len().min(6).min(console_avail as usize);
        let console_rows = if choices > 0 {
            Vec::new()
        } else {
            self.console_rows(console_w as usize, console_avail.min(6) as usize)
        };
        let console_h = console_rows.len().max(choices) as u16;
        let rows_bottom = bottom.saturating_sub(input_h + console_h);
        let rows_area_h = rows_bottom.saturating_sub(y) as usize;
        // A resize, arriving console output or a collapsed subtree can
        // change the last page without any navigation (#962).
        self.last_debug_row_y0 = y;
        self.last_debug_rows_shown = rows_area_h.min(self.debug_rows.len());
        self.debug_scroll = self
            .debug_scroll
            .min(self.debug_rows.len().saturating_sub(rows_area_h));
        self.scroll_row_cursor_into_view();
        self.last_debug_scroll = self.debug_scroll;
        if self
            .replaced_debug_rows
            .take()
            .is_some_and(|old| old != self.debug_rows)
        {
            self.hint_revision = self.hint_revision.wrapping_add(1);
        }

        let bar = scrollbar::vertical_metrics(
            Rect::new(right - 1, y, u16::from(inner.width > 1), rows_area_h as u16),
            self.debug_rows.len(),
            rows_area_h,
            self.debug_scroll,
        );
        // Breakpoint rows paint after the loop: `put_breakpoint` needs
        // `&mut self` while the loop holds `debug_rows`.
        let mut breakpoint_rows: Vec<(usize, u16, u16, u16)> = Vec::new();
        for (shown, row) in self
            .debug_rows
            .iter()
            .skip(self.debug_scroll)
            .take(rows_area_h)
            .enumerate()
        {
            let right = right - u16::from(bar.is_some());
            let row_y = y + shown as u16;
            match &row.kind {
                DebugRowKind::Header { title } => {
                    // Filled bar across the full width, title in teal.
                    buf.set_style(
                        Rect {
                            x: inner.x,
                            y: row_y,
                            width: inner.width,
                            height: 1,
                        },
                        Style::default().bg(cx.theme.ui(DBG_BAR_BG)),
                    );
                    let t: String = title
                        .chars()
                        .take(inner.width.saturating_sub(2) as usize)
                        .collect();
                    buf.set_string(
                        inner.x + 1,
                        row_y,
                        &t,
                        Style::default()
                            .fg(cx.theme.ui(DBG_BAR_FG))
                            .bg(cx.theme.ui(DBG_BAR_BG))
                            .add_modifier(Modifier::BOLD),
                    );
                }
                DebugRowKind::Frame {
                    selected,
                    name,
                    location,
                    ..
                } => {
                    if *selected {
                        buf.set_style(
                            Rect {
                                x: inner.x,
                                y: row_y,
                                width: inner.width,
                                height: 1,
                            },
                            Style::default().bg(cx.theme.ui(DBG_FRAME_BG)),
                        );
                        buf.set_string(
                            inner.x,
                            row_y,
                            "▌",
                            Style::default()
                                .fg(cx.theme.ui(DBG_ACCENT))
                                .bg(cx.theme.ui(DBG_FRAME_BG)),
                        );
                    }
                    let bg = if *selected {
                        Some(cx.theme.ui(DBG_FRAME_BG))
                    } else {
                        None
                    };
                    let mut x = inner.x + 2;
                    let name_style = if *selected {
                        Style::default()
                            .fg(cx.theme.ui(DBG_FRAME_SEL_FG))
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(cx.theme.ui(DBG_NAME))
                    };
                    let display_name = display_frame_name(name);
                    x = put_clipped(buf, x, row_y, right, &display_name, with_bg(name_style, bg));
                    x = put_clipped(buf, x, row_y, right, " ", with_bg(Style::default(), bg));
                    put_clipped(
                        buf,
                        x,
                        row_y,
                        right,
                        location,
                        with_bg(Style::default().fg(cx.theme.ui(DBG_LOC)), bg),
                    );
                }
                DebugRowKind::Thread { name, selected, .. } => {
                    // Open chevron on the thread whose frames follow.
                    let text = format!("{} {name}", if *selected { "▾" } else { "▸" });
                    let style = if *selected {
                        Style::default()
                            .fg(cx.theme.ui(DBG_FRAME_SEL_FG))
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(cx.theme.ui(DBG_SCOPE))
                    };
                    put_clipped(buf, inner.x + 1, row_y, right, &text, style);
                }
                DebugRowKind::Scope { name, open, .. } => {
                    let text = match open {
                        Some(true) => format!("\u{25be} {name}"),
                        Some(false) => format!("\u{25b8} {name}"),
                        None => name.clone(),
                    };
                    put_clipped(
                        buf,
                        inner.x + 1,
                        row_y,
                        right,
                        &text,
                        Style::default()
                            .fg(cx.theme.ui(DBG_SCOPE))
                            .add_modifier(Modifier::BOLD),
                    );
                }
                DebugRowKind::Variable {
                    expandable,
                    expanded,
                    name,
                    value,
                    type_name,
                    ..
                } => {
                    let indent = (row.indent as u16) * 2;
                    let mut x = inner.x + indent;
                    let chev = if *expandable {
                        if *expanded { "▾ " } else { "▸ " }
                    } else {
                        "  "
                    };
                    x = put_clipped(
                        buf,
                        x,
                        row_y,
                        right,
                        chev,
                        Style::default().fg(cx.theme.ui(DBG_CHEV)),
                    );
                    x = put_clipped(
                        buf,
                        x,
                        row_y,
                        right,
                        name,
                        Style::default().fg(cx.theme.ui(DBG_NAME)),
                    );
                    x = put_clipped(
                        buf,
                        x,
                        row_y,
                        right,
                        " = ",
                        Style::default().fg(cx.theme.ui(DBG_EQ)),
                    );
                    x = put_clipped(
                        buf,
                        x,
                        row_y,
                        right,
                        value,
                        Style::default().fg(value_color(type_name, cx.theme)),
                    );
                    if !type_name.is_empty() {
                        put_clipped(
                            buf,
                            x,
                            row_y,
                            right,
                            &format!(" : {type_name}"),
                            Style::default()
                                .fg(cx.theme.ui(DBG_TYPE))
                                .add_modifier(Modifier::ITALIC),
                        );
                    }
                }
                DebugRowKind::Watch {
                    index,
                    expression,
                    value,
                    available,
                    changed,
                    pending,
                    expandable,
                    expanded,
                    ..
                } => {
                    let indent = (row.indent as u16) * 2;
                    let mut x = inner.x + indent;
                    // Text clips three cells early: the remove `\u{2715}` owns
                    // the right edge, and a long value ran under it.
                    let right = right.saturating_sub(3);
                    let chev = if *expandable {
                        if *expanded { "▾ " } else { "▸ " }
                    } else {
                        "  "
                    };
                    x = put_clipped(
                        buf,
                        x,
                        row_y,
                        right,
                        chev,
                        Style::default().fg(cx.theme.ui(DBG_CHEV)),
                    );
                    x = put_clipped(
                        buf,
                        x,
                        row_y,
                        right,
                        expression,
                        Style::default().fg(cx.theme.ui(DBG_NAME)),
                    );
                    x = put_clipped(
                        buf,
                        x,
                        row_y,
                        right,
                        " = ",
                        Style::default().fg(cx.theme.ui(DBG_EQ)),
                    );
                    let (text, style) = if *pending {
                        ("\u{2026}", Style::default().fg(cx.theme.ui(DBG_TYPE)))
                    } else if !*available {
                        (
                            "<not available>",
                            Style::default()
                                .fg(cx.theme.ui(DBG_TYPE))
                                .add_modifier(Modifier::ITALIC),
                        )
                    } else if *changed {
                        (
                            value.as_str(),
                            Style::default()
                                .fg(cx.theme.ui(Color::Rgb(0xb6, 0xee, 0xc4)))
                                .add_modifier(Modifier::BOLD),
                        )
                    } else {
                        (
                            value.as_str(),
                            Style::default().fg(value_color("", cx.theme)),
                        )
                    };
                    put_clipped(buf, x, row_y, right, text, style);
                    // Per-row remove ✕ pinned at the right edge, recorded for
                    // the click map (cleared at render start — hit rects
                    // always describe the painted frame).
                    let right = right + 3;
                    if right > inner.x + 2 {
                        let rx = right - 2;
                        put_clipped(
                            buf,
                            rx,
                            row_y,
                            right,
                            "\u{2715}",
                            Style::default().fg(cx.theme.ui(DBG_TYPE)),
                        );
                        self.watch_remove_rects
                            .push((row_y, rx, *index, expression.clone()));
                    }
                }
                DebugRowKind::ReplResult {
                    expanded,
                    expression,
                    value,
                    ..
                } => {
                    let indent = (row.indent as u16) * 2;
                    let mut x = inner.x + indent;
                    let chev = if *expanded { "▾ " } else { "▸ " };
                    x = put_clipped(
                        buf,
                        x,
                        row_y,
                        right,
                        chev,
                        Style::default().fg(cx.theme.ui(DBG_CHEV)),
                    );
                    x = put_clipped(
                        buf,
                        x,
                        row_y,
                        right,
                        "❯ ",
                        Style::default().fg(cx.theme.ui(DBG_ACCENT)),
                    );
                    x = put_clipped(
                        buf,
                        x,
                        row_y,
                        right,
                        expression,
                        Style::default().fg(cx.theme.ui(DBG_NAME)),
                    );
                    x = put_clipped(
                        buf,
                        x,
                        row_y,
                        right,
                        " = ",
                        Style::default().fg(cx.theme.ui(DBG_EQ)),
                    );
                    put_clipped(
                        buf,
                        x,
                        row_y,
                        right,
                        value,
                        Style::default().fg(value_color("", cx.theme)),
                    );
                }
                DebugRowKind::Breakpoint { index, .. } => {
                    let indent = (row.indent as u16) * 2;
                    breakpoint_rows.push((*index, inner.x + indent, row_y, right));
                }
                DebugRowKind::ExceptionFilter { label, enabled, .. } => {
                    let x = inner.x + (row.indent as u16) * 2;
                    Self::put_exception_filter(cx, buf, label, *enabled, x, row_y, right);
                }
                DebugRowKind::WatchAdd => {
                    let indent = (row.indent as u16) * 2;
                    put_clipped(
                        buf,
                        inner.x + indent,
                        row_y,
                        right,
                        "+ Add Expression",
                        Style::default()
                            .fg(cx.theme.ui(DBG_TYPE))
                            .add_modifier(Modifier::ITALIC),
                    );
                }
            }
        }
        for (index, x, row_y, right) in breakpoint_rows {
            self.put_breakpoint(cx, buf, index, x, row_y, right);
        }
        // The keyboard's row (#2748), lit as Source Control lights its list's
        // while the panel has focus.
        if cx.focused
            && let Some(cursor_y) = self.row_cursor_y()
        {
            buf.set_style(
                Rect {
                    x: inner.x,
                    y: cursor_y,
                    width: inner.width,
                    height: 1,
                },
                Style::default().bg(cx.theme.ui(DBG_CURSOR_BG)),
            );
        }

        if let Some(bar) = bar {
            self.last_scrollbar = bar.area;
            scrollbar::render_vertical_on_chrome(buf, bar, cx.focused, cx.theme);
        }

        // Bottom-up: the input field is the last row, the "DEBUG CONSOLE" label
        // the row above it, and any console output sits above that.
        let field_y = bottom - 1;
        self.last_prompt_area = Rect {
            x: inner.x,
            y: field_y,
            width: inner.width,
            height: 1,
        };
        let label_y = bottom - 2;

        // Console: program output + REPL echoes, above the label.
        let console_y0 = label_y.saturating_sub(console_h);
        for (i, (row, echo)) in console_rows.iter().enumerate() {
            let style = if *echo {
                Style::default().fg(cx.theme.ui(DBG_ACCENT))
            } else {
                Style::default().fg(cx.theme.ui(DBG_LOC))
            };
            put_console_row(
                cx,
                buf,
                inner.x + 1,
                console_y0 + i as u16,
                row,
                console_w,
                style,
            );
        }

        let label = if choices > 0 {
            self.render_repl_completions(
                cx,
                buf,
                Rect::new(inner.x, console_y0, inner.width, console_h),
            );
            format!(
                "COMPLETIONS  {}/{}",
                self.repl.selected + 1,
                self.repl.items.len()
            )
        } else {
            String::from("DEBUG CONSOLE")
        };
        // "DEBUG CONSOLE" label above the field.
        put_clipped(
            buf,
            inner.x + 1,
            label_y,
            right,
            &label,
            Style::default()
                .fg(cx.theme.ui(DBG_LOC))
                .add_modifier(Modifier::BOLD),
        );

        // The input field: a subtle full-width fill makes it read as a text box.
        // A teal caret, then the input (or a dim-italic placeholder when empty),
        // with a teal block cursor marking the insertion point.
        buf.set_style(
            Rect {
                x: inner.x,
                y: field_y,
                width: inner.width,
                height: 1,
            },
            Style::default().bg(cx.theme.ui(DBG_FIELD_BG)),
        );
        let bg = Some(cx.theme.ui(DBG_FIELD_BG));
        let caret_end = put_clipped(
            buf,
            inner.x + 1,
            field_y,
            right,
            "❯ ",
            with_bg(
                Style::default()
                    .fg(cx.theme.ui(DBG_ACCENT))
                    .add_modifier(Modifier::BOLD),
                bg,
            ),
        );
        // The block cursor marks the insertion point while the prompt has
        // the keys; while a row has them (#2748) the field shows none.
        let caret = if self.row_cursor.is_none() {
            Style::default().bg(cx.theme.ui(DBG_ACCENT))
        } else {
            with_bg(Style::default(), bg)
        };
        if self.repl_input.is_empty() {
            // Block cursor at the insertion point, then the ghost placeholder.
            let after_cursor = put_clipped(buf, caret_end, field_y, right, " ", caret);
            put_clipped(
                buf,
                after_cursor,
                field_y,
                right,
                "Evaluate expression",
                with_bg(
                    Style::default()
                        .fg(cx.theme.ui(DBG_PLACEHOLDER))
                        .add_modifier(Modifier::ITALIC),
                    bg,
                ),
            );
        } else {
            let avail = usize::from(right.saturating_sub(caret_end));
            if avail > 0 {
                let caret_idx = self.repl_caret();
                // Keep pasted line breaks and tabs in the adapter input. Each
                // is shown by one visible character on the single prompt row.
                let display = self.repl_display();
                let win = crate::widgets::line_edit::window(&display, caret_idx, avail);
                let shown = crate::widgets::line_edit::visible_slice(&display, win);
                put_clipped(
                    buf,
                    caret_end,
                    field_y,
                    right,
                    shown,
                    with_bg(Style::default().fg(cx.theme.ui(DBG_NAME)), bg),
                );
                let cx_col = caret_end.saturating_add(win.caret_cell as u16);
                if cx_col < right {
                    if caret_idx >= crate::widgets::line_edit::char_len(&self.repl_input) {
                        put_clipped(buf, cx_col, field_y, right, " ", caret);
                    } else if self.row_cursor.is_none() {
                        buf[(cx_col, field_y)].set_style(
                            Style::default()
                                .fg(cx.theme.ui(Color::Black))
                                .bg(cx.theme.ui(DBG_ACCENT)),
                        );
                    }
                }
            }
        }
    }

    pub fn button_label(&self) -> String {
        if let Some(name) = &self.selected_config {
            return format!("Run {name}");
        }
        match self.active_file.as_ref().and_then(|p| p.file_name()) {
            Some(name) => {
                // Compiled source builds + launches the debugger; scripts and
                // executables run in a terminal.
                let verb = if self.run_is_debug { "Debug" } else { "Run" };
                format!("{verb} {}", name.to_string_lossy())
            }
            None => String::from("Run and Debug"),
        }
    }
}

impl Default for RunDebugPanel {
    fn default() -> Self {
        Self::new()
    }
}

impl RunDebugPanel {
    /// Draw the view into `area` with this frame's [`ViewCx`].
    pub fn draw(&mut self, cx: &ViewCx, area: Rect, buf: &mut Buffer) {
        let border_style = if cx.focused {
            Style::default().fg(Color::Rgb(
                FOCUS_BORDER_RGB.0,
                FOCUS_BORDER_RGB.1,
                FOCUS_BORDER_RGB.2,
            ))
        } else {
            Style::default().fg(Color::DarkGray)
        };
        let block = crate::widgets::surface::view_block(cx.theme, true, border_style);
        let inner = block.inner(area);
        block.render(area, buf);
        // Black theme: replace the solid focus border with the brand gradient.
        // This panel has no border title, so nothing needs re-stamping.
        crate::widgets::surface::paint_view_focus(
            buf,
            area,
            cx.theme,
            cx.focused,
            cx.theme.gradient(),
        );
        self.last_area = area;
        self.last_button_area = Rect::default();
        self.last_config_area = Rect::default();
        self.last_icon_cell = None;
        self.last_debug_rows_shown = 0;
        self.repl.area = Rect::default();
        self.last_scrollbar = Rect::default();
        if inner.height == 0 || inner.width == 0 {
            return;
        }

        // Paused at a breakpoint: render the call-stack + variables tree instead
        // of the empty-state Run button.
        if self.debug_active {
            self.render_debug_tree(cx, inner, buf);
            return;
        }

        // Vertical cluster, top-to-bottom: icon, gap, headline, gap, body, gap, button.
        // Centre the cluster vertically so the panel feels balanced like the mockup.
        const GAP_AFTER_ICON: u16 = 2;
        const TITLE_H: u16 = 1;
        const GAP_AFTER_TITLE: u16 = 1;
        const BODY_MAX_H: u16 = 3;
        const GAP_AFTER_BODY: u16 = 2;
        const BUTTON_H: u16 = 3;

        let show_button =
            self.selected_config.is_some() || self.active_file.is_none() || self.runnable;
        let action_h = if show_button {
            BUTTON_H
        } else {
            u16::from(self.config_row_label().is_some())
        };
        let icon_w = RUN_DEBUG_ICON_CELLS_W.min(inner.width);
        let icon_h_full = RUN_DEBUG_ICON_CELLS_H;
        let cluster_full = icon_h_full
            + GAP_AFTER_ICON
            + TITLE_H
            + GAP_AFTER_TITLE
            + BODY_MAX_H
            + GAP_AFTER_BODY
            + action_h;

        // If the panel is too short for the full cluster, drop the icon
        // first (it's decorative) before sacrificing the body or button.
        let (icon_h, gap_after_icon, cluster) = if inner.height >= cluster_full {
            (icon_h_full, GAP_AFTER_ICON, cluster_full)
        } else {
            (
                0,
                0,
                TITLE_H + GAP_AFTER_TITLE + BODY_MAX_H + GAP_AFTER_BODY + action_h,
            )
        };

        // After a session ends with output, anchor the cluster to the top so the
        // retained console (rendered below the button) gets the lower region;
        // otherwise centre it like the resting state.
        let show_ended_console = self.session_ended && !self.console_tail.is_empty();
        self.breakpoint_row_rects.clear();
        self.breakpoint_remove_rects.clear();
        self.exception_filter_rects.clear();
        self.debug_control_rects.clear();
        let has_bp_section = !self.breakpoints.is_empty() || !self.exception_filters.is_empty();
        let top_pad = if show_ended_console || has_bp_section {
            0
        } else if inner.height > cluster {
            (inner.height - cluster) / 2
        } else {
            0
        };
        let mut y = inner.y + top_pad;

        if icon_h > 0 && y + icon_h <= inner.y + inner.height {
            let icon_x = inner.x + (inner.width.saturating_sub(icon_w)) / 2;
            self.last_icon_cell = Some((icon_x, y));
            // Glyph fallback: paint the cod-debug-alt codicon centred
            // inside the reserved icon block so terminals without
            // OSC-1337 image support still see a recognisable shape.
            // On iTerm2 the post-draw `flush_run_debug_icon_overlay`
            // overwrites these cells with the proper rasterised PNG.
            let glyph_style = Style::default()
                .fg(Color::Rgb(BODY_FG_RGB.0, BODY_FG_RGB.1, BODY_FG_RGB.2))
                .add_modifier(Modifier::BOLD);
            let glyph_x = icon_x + icon_w / 2;
            let glyph_y = y + icon_h / 2;
            buf.set_span(
                glyph_x,
                glyph_y,
                &Span::styled(crate::icons::ACTIVITY_RUN_DEBUG.to_string(), glyph_style),
                1,
            );
            y += icon_h + gap_after_icon;
        }

        if y + TITLE_H > inner.y + inner.height {
            return;
        }
        let title = Paragraph::new(Line::from("RUN AND DEBUG"))
            .alignment(Alignment::Center)
            .style(
                Style::default()
                    .fg(Color::Rgb(TITLE_FG_RGB.0, TITLE_FG_RGB.1, TITLE_FG_RGB.2))
                    .add_modifier(Modifier::BOLD),
            );
        title.render(
            Rect {
                x: inner.x,
                y,
                width: inner.width,
                height: TITLE_H,
            },
            buf,
        );
        y += TITLE_H + GAP_AFTER_TITLE;

        if y >= inner.y + inner.height {
            return;
        }
        let body_text = if self.selected_config.is_some() {
            "Press the button below to run the selected configuration without debugging, or press F5 to debug it."
        } else {
            match self.active_file.as_ref() {
                Some(_) if self.runnable => {
                    "Press the button below to run the active file in a new terminal."
                }
                Some(_) => {
                    "This file can't be run or debugged. Open a Python, Rust, C/C++, or script file."
                }
                None => "Open a file that can be run or debugged, then press the button below.",
            }
        };
        let body_h = BODY_MAX_H.min(inner.y + inner.height - y);
        let body_x_pad = (inner.width / 12).clamp(1, 4);
        let body_area = Rect {
            x: inner.x + body_x_pad,
            y,
            width: inner.width.saturating_sub(body_x_pad * 2).max(1),
            height: body_h,
        };
        let body = Paragraph::new(body_text)
            .style(Style::default().fg(Color::Rgb(BODY_FG_RGB.0, BODY_FG_RGB.1, BODY_FG_RGB.2)))
            .alignment(Alignment::Center)
            .wrap(Wrap { trim: true });
        body.render(body_area, buf);
        y += BODY_MAX_H + GAP_AFTER_BODY;

        // A file is open but croft can't run/debug it directly: omit the
        // primary Run/Debug button (`last_button_area` stays default), while
        // still rendering the workspace's launch.json config row, feedback,
        // breakpoints, and any retained session console below (#2943).
        let mut next_y = y;
        if show_button {
            if y + BUTTON_H > inner.y + inner.height {
                return;
            }
            let label = self.button_label();
            let label_chars = label.chars().count() as u16;
            // Pin the button to the panel's interior so it can never be wider
            // than the available space; without this clamp `inner.width -
            // button_w` underflowed at narrow sidebar widths and ratatui
            // panicked indexing the buffer at a wrapped-u16 column.
            let button_w = (label_chars + 8).min(inner.width.saturating_sub(2));
            if button_w < 4 {
                return;
            }
            let button_x = inner.x + inner.width.saturating_sub(button_w) / 2;
            let button_area = Rect {
                x: button_x,
                y,
                width: button_w,
                height: BUTTON_H,
            };
            self.last_button_area = button_area;
            // Black theme: brand-teal button fill; Croft Dark keeps VS Code blue;
            // Croft Loch draws the shared pill, lifted under the pointer.
            let (button_bg, button_fg) = crate::widgets::source_control::primary_button_colors(
                cx.theme,
                cx.theme.gradient(),
            );
            crate::widgets::source_control::render_button(
                buf,
                button_area,
                label.as_str(),
                button_bg,
                button_fg,
                cx.theme,
                crate::widgets::hover::contains(button_area, cx.pointer),
            );
            next_y = button_area.y + button_area.height + 1;
        }
        // The launch.json config row (#250): which configuration F5 starts,
        // clickable to open the Debug Configuration picker.
        if let Some(label) = self.config_row_label()
            && next_y < inner.y + inner.height
        {
            let shown: String = label
                .chars()
                .take(inner.width.saturating_sub(2) as usize)
                .collect();
            let w = shown.chars().count() as u16;
            let x = inner.x + inner.width.saturating_sub(w) / 2;
            let style = Style::default().fg(cx.theme.ui(Color::Rgb(0x8f, 0xd9, 0xcf)));
            buf.set_string(x, next_y, &shown, style);
            self.last_config_area = Rect {
                x,
                y: next_y,
                width: w,
                height: 1,
            };
            next_y = next_y.saturating_add(1);
        }
        if let Some(msg) = self.feedback.as_ref()
            && next_y < inner.y + inner.height
        {
            let style = if self.feedback_is_error {
                Style::default().fg(cx.theme.ui(Color::Rgb(0xe7, 0x70, 0x70)))
            } else {
                Style::default().fg(cx.theme.ui(Color::Rgb(0xa3, 0xbe, 0x8c)))
            };
            let room = inner.width.saturating_sub(2) as usize;
            for row in wrap_feedback(msg, room) {
                if next_y >= inner.y + inner.height {
                    break;
                }
                buf.set_stringn(inner.x + 1, next_y, &row, room, style);
                next_y = next_y.saturating_add(1);
            }
        }
        // BREAKPOINTS (#250, #975): listed at rest too, so exception filters
        // and line breakpoints can be toggled or cleared before starting F5.
        if has_bp_section && next_y + 1 < inner.y + inner.height {
            next_y = next_y.saturating_add(1);
            buf.set_string(
                inner.x + 1,
                next_y,
                "BREAKPOINTS",
                Style::default()
                    .fg(Color::Rgb(TITLE_FG_RGB.0, TITLE_FG_RGB.1, TITLE_FG_RGB.2))
                    .add_modifier(Modifier::BOLD),
            );
            next_y = next_y.saturating_add(1);
            let right = inner.x + inner.width;
            for item in &self.exception_filters {
                if next_y >= inner.y + inner.height {
                    break;
                }
                self.exception_filter_rects.push((next_y, item.id.clone()));
                Self::put_exception_filter(
                    cx,
                    buf,
                    &item.label,
                    item.enabled,
                    inner.x + 2,
                    next_y,
                    right,
                );
                next_y = next_y.saturating_add(1);
            }
            for i in 0..self.breakpoints.len() {
                if next_y >= inner.y + inner.height {
                    break;
                }
                self.put_breakpoint(cx, buf, i, inner.x + 2, next_y, right);
                next_y = next_y.saturating_add(1);
            }
        }
        // Retained console from the just-ended session: program output / errors
        // stay readable after the run instead of being wiped to the Run button.
        if show_ended_console && next_y + 1 < inner.y + inner.height {
            next_y = next_y.saturating_add(1);
            buf.set_string(
                inner.x + 1,
                next_y,
                "DEBUG CONSOLE",
                Style::default()
                    .fg(Color::Rgb(TITLE_FG_RGB.0, TITLE_FG_RGB.1, TITLE_FG_RGB.2))
                    .add_modifier(Modifier::BOLD),
            );
            next_y = next_y.saturating_add(1);
            let bottom = inner.y + inner.height;
            let avail = bottom.saturating_sub(next_y) as usize;
            let max_w = inner.width.saturating_sub(2) as usize;
            let line_style = Style::default().fg(cx.theme.ui(Color::Rgb(0x9d, 0xa5, 0xb4)));
            for (row, _) in self.console_rows(max_w, avail) {
                put_console_row(cx, buf, inner.x + 1, next_y, &row, max_w as u16, line_style);
                next_y = next_y.saturating_add(1);
            }
        }
        let _ = next_y;
    }
}

/// Strip rustc's 16-hex-digit symbol disambiguator hash (`::h0123456789abcdef`)
/// from a call-stack frame name (at end of name or before `(`) so Rust stack
/// traces read cleanly like CodeLLDB (#998). The suffix is looked up with
/// `str::get`, so a name whose candidate suffix would start inside a
/// multi-byte character (any adapter's Unicode function name) is left as it
/// is instead of panicking.
fn display_frame_name(name: &str) -> std::borrow::Cow<'_, str> {
    /// `::h` and 16 lowercase hex digits.
    const HASH_LEN: usize = 19;
    let end = name.find('(').unwrap_or(name.len());
    let Some(start) = end.checked_sub(HASH_LEN) else {
        return std::borrow::Cow::Borrowed(name);
    };
    let is_hash = name.get(start..end).is_some_and(|s| {
        s.strip_prefix("::h")
            .is_some_and(|hex| hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
    });
    if !is_hash {
        return std::borrow::Cow::Borrowed(name);
    }
    if end == name.len() {
        return std::borrow::Cow::Borrowed(&name[..start]);
    }
    let mut out = String::with_capacity(name.len() - HASH_LEN);
    out.push_str(&name[..start]);
    out.push_str(&name[end..]);
    std::borrow::Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ansi_text::AnsiLine;

    /// Every row of `line` wrapped to `width`.
    fn wrap_console_line(line: &str, width: usize) -> Vec<String> {
        wrap_console_line_tail(&AnsiLine::plain(line), width, usize::MAX)
            .iter()
            .map(row_text)
            .collect()
    }

    /// A wrapped row's text, its runs joined.
    fn row_text(row: &ConsoleRow) -> String {
        row.iter().map(|(t, _)| t.as_str()).collect()
    }

    /// Console lines with no colour in them.
    fn plain_lines<S: Into<String>>(lines: impl IntoIterator<Item = S>) -> Vec<AnsiLine> {
        lines.into_iter().map(AnsiLine::plain).collect()
    }

    fn buffer_to_string(buf: &Buffer) -> String {
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(buf.area.x + x, buf.area.y + y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    /// #2748: `replace_rows` keeps `row_cursor` on its thread, frame, or
    /// breakpoint when rows shift above it, and hands keys back to the prompt
    /// (`None`) when the row disappears or the previous cursor was out of bounds.
    #[test]
    fn the_row_cursor_follows_its_row_across_a_rebuild() {
        let row = |indent, kind| DebugRow { indent, kind };
        let thread = |id, selected| DebugRowKind::Thread {
            id,
            name: format!("t{id}"),
            selected,
        };
        let frame = |id| DebugRowKind::Frame {
            id,
            selected: false,
            name: format!("f{id}"),
            location: String::from("s.py:1"),
        };
        let header = |title: &str| {
            row(
                0,
                DebugRowKind::Header {
                    title: String::from(title),
                },
            )
        };

        let mut panel = RunDebugPanel::new();
        panel.debug_active = true;
        panel.debug_rows = vec![
            header("CALL STACK"),
            row(1, thread(1, true)),
            row(2, frame(11)),
            row(2, frame(12)),
            row(2, frame(13)),
            row(1, thread(2, false)),
            row(1, DebugRowKind::WatchAdd),
        ];
        panel.row_cursor = Some(5);
        panel.replace_rows(vec![
            header("CALL STACK"),
            row(1, thread(1, false)),
            row(1, thread(2, true)),
            row(2, frame(21)),
            row(1, DebugRowKind::WatchAdd),
        ]);
        assert_eq!(panel.row_cursor, Some(2), "still on thread 2");

        // Frame vanishes on next stop -> keys return to prompt.
        panel.row_cursor = Some(3);
        panel.replace_rows(vec![
            header("CALL STACK"),
            row(1, thread(2, true)),
            row(2, frame(31)),
            row(1, DebugRowKind::WatchAdd),
        ]);
        assert_eq!(panel.row_cursor, None, "gone frame returns keys to prompt");

        // Breakpoint cursor follows path+line when an earlier breakpoint is removed.
        let breakpoints = |lines: &[usize]| {
            let mut rows = vec![header("BREAKPOINTS")];
            rows.extend(lines.iter().enumerate().map(|(index, &line)| {
                row(
                    1,
                    DebugRowKind::Breakpoint {
                        index,
                        path: PathBuf::from("/w/s.py"),
                        line,
                    },
                )
            }));
            rows
        };
        panel.debug_rows = breakpoints(&[3, 7, 9]);
        panel.row_cursor = Some(2);
        panel.replace_rows(breakpoints(&[7, 9]));
        assert_eq!(panel.row_cursor, Some(1), "still on line 7, now first");
        panel.replace_rows(breakpoints(&[9]));
        assert_eq!(panel.row_cursor, None, "deleted breakpoint clears cursor");

        // Out-of-bounds cursor from a stale list safely hands keys back.
        panel.debug_rows = vec![header("WATCH")];
        panel.row_cursor = Some(4);
        panel.replace_rows(vec![header("WATCH"), row(1, DebugRowKind::WatchAdd)]);
        assert_eq!(panel.row_cursor, None, "out-of-bounds cursor clears");
    }

    /// #2748: `replace_rows` disambiguates same-named variables by parent chain
    /// and sibling index, including twin siblings and twin parents whose
    /// children arrive lazily.
    #[test]
    fn same_named_fields_under_different_parents_stay_apart() {
        let variable = |indent, name: &str, reference| DebugRow {
            indent,
            kind: DebugRowKind::Variable {
                parent_ref: 1,
                reference,
                expandable: reference != 0,
                expanded: reference != 0,
                name: name.into(),
                value: String::from("1"),
                type_name: String::from("int"),
                evaluate_name: None,
            },
        };
        let top = || {
            vec![
                DebugRow {
                    indent: 0,
                    kind: DebugRowKind::Header {
                        title: String::from("VARIABLES"),
                    },
                },
                DebugRow {
                    indent: 1,
                    kind: DebugRowKind::Scope {
                        name: String::from("Locals"),
                        index: 0,
                        open: None,
                    },
                },
            ]
        };

        // Same field name under distinct parents.
        let diff_parents = || {
            vec![
                DebugRow {
                    indent: 0,
                    kind: DebugRowKind::Header {
                        title: String::from("VARIABLES"),
                    },
                },
                variable(2, "first", 7),
                variable(3, "value", 0),
                variable(2, "second", 8),
                variable(3, "value", 0),
            ]
        };
        let mut panel = RunDebugPanel::new();
        panel.debug_active = true;
        panel.debug_rows = diff_parents();
        panel.row_cursor = Some(4);
        panel.replace_rows(diff_parents());
        assert_eq!(panel.row_cursor, Some(4), "stays on second's `value`");

        // Same-named twin siblings stay distinct by order.
        let twin_siblings = || {
            let mut r = top();
            r.extend([
                variable(2, "x", 0),
                variable(2, "x", 0),
                variable(2, "y", 0),
            ]);
            r
        };
        panel.debug_rows = twin_siblings();
        panel.row_cursor = Some(3);
        panel.replace_rows(twin_siblings());
        assert_eq!(panel.row_cursor, Some(3), "stays on second twin `x`");

        // Twin parents: loading children under the first keeps cursor under the second.
        let mut loading = top();
        loading.extend([
            variable(2, "p", 7),
            variable(2, "p", 7),
            variable(3, "x", 0),
        ]);
        let mut loaded = top();
        loaded.extend([
            variable(2, "p", 7),
            variable(3, "x", 0),
            variable(2, "p", 7),
            variable(3, "x", 0),
        ]);
        panel.debug_rows = loading;
        panel.row_cursor = Some(4);
        panel.replace_rows(loaded);
        assert_eq!(panel.row_cursor, Some(5), "stays under second twin `p`");
    }

    /// #2751: clicks arriving before the next frame still hit the rows drawn on
    /// screen after keyboard scrolling (`last_debug_scroll`) and follow rebuilt
    /// rows to their new index or `None` once removed (`replaced_debug_rows`).
    #[test]
    fn a_click_before_the_next_frame_meets_the_drawn_rows() {
        let header = DebugRow {
            indent: 0,
            kind: DebugRowKind::Header {
                title: String::from("VARIABLES"),
            },
        };
        let var = |name: String| DebugRow {
            indent: 1,
            kind: DebugRowKind::Variable {
                parent_ref: 1,
                reference: 0,
                expandable: false,
                expanded: false,
                name: name.clone(),
                value: String::from("1"),
                type_name: String::from("int"),
                evaluate_name: Some(name),
            },
        };
        let area = Rect::new(0, 0, 40, 16);

        // Keyboard scroll in the same burst before redraw.
        let mut panel = RunDebugPanel::new();
        panel.debug_active = true;
        panel.debug_rows = std::iter::once(header.clone())
            .chain((0..30).map(|i| var(format!("v{i}"))))
            .collect();
        panel.draw(&ViewCx::default(), area, &mut Buffer::empty(area));
        let shown = panel.last_debug_rows_shown;
        assert!(shown > 1 && shown < panel.debug_rows.len());
        let y0 = panel.last_debug_row_y0;
        let top = panel.debug_row_at(y0).expect("row drawn at top");
        panel.row_cursor = Some(top + shown - 1);
        let before = panel.debug_scroll;
        panel.move_row_cursor(1);
        assert!(panel.debug_scroll > before, "key scrolled the rows");
        assert_eq!(
            panel.debug_row_at(y0),
            Some(top),
            "click matches last-drawn scroll, not new scroll"
        );

        // Multiple rebuilds in the same burst before redraw.
        let rows = |names: &[&str]| -> Vec<DebugRow> {
            std::iter::once(header.clone())
                .chain(names.iter().map(|n| var((*n).to_string())))
                .collect()
        };
        let name_at = |p: &RunDebugPanel, y| {
            p.debug_row_at(y).map(|i| match &p.debug_rows[i].kind {
                DebugRowKind::Variable { name, .. } => name.clone(),
                _ => String::from("not a variable"),
            })
        };
        let mut panel = RunDebugPanel::new();
        panel.debug_active = true;
        panel.replace_rows(rows(&["v0", "v1", "v2", "v3"]));
        panel.draw(&ViewCx::default(), area, &mut Buffer::empty(area));
        let y = (panel.last_debug_row_y0..area.height)
            .find(|&y| name_at(&panel, y).as_deref() == Some("v2"))
            .expect("v2 is drawn");

        panel.replace_rows(rows(&["w", "v0", "v1", "v2", "v3"]));
        assert_eq!(name_at(&panel, y).as_deref(), Some("v2"), "shifted down");
        panel.replace_rows(rows(&["w", "v0", "v1", "v3"]));
        assert_eq!(name_at(&panel, y), None, "v2 removed -> click misses");
    }

    /// #867: console soft-wrapping respects display width (wide CJK, 4-space
    /// tabs, empty/fit/exact/zero-width bounds), tail-only wrapping matches
    /// full wrapping across widths and caps, huge lines stay bounded, and
    /// `console_rows` keeps newest rows and REPL echo styling across wraps.
    #[test]
    fn wrapping_a_lines_tail_matches_the_tail_of_wrapping_it_whole() {
        // Display width, tabs, exact fit, and zero-width edge cases.
        let wide = "界".repeat(20);
        let wide_rows = wrap_console_line(&wide, 25);
        assert_eq!(
            wide_rows
                .iter()
                .map(|r| r.chars().count())
                .collect::<Vec<_>>(),
            [12, 8]
        );
        assert_eq!(wide_rows.concat(), wide);
        let wrap_cases: &[(&str, &str, usize, &[&str])] = &[
            ("tab indent", "\tif x:", 8, &["    if x", ":"]),
            ("empty", "", 8, &[""]),
            ("fits", "short", 26, &["short"]),
            ("exact fit", "12345678", 8, &["12345678"]),
            ("zero width", "ab", 0, &["a", "b"]),
        ];
        for &(label, input, width, expected) in wrap_cases {
            assert_eq!(wrap_console_line(input, width), expected, "{label}");
        }

        // Tail-only wrapping matches slicing full wrap across widths and keep counts.
        let lines = [
            String::new(),
            String::from("short"),
            String::from("\tif x:\n"),
            "y".repeat(30) + "END",
            "界".repeat(9) + "x",
            format!("\t{}\t{}", "a".repeat(17), "界b".repeat(7)),
        ];
        for line in &lines {
            for width in [0, 1, 3, 8, 25] {
                let whole = wrap_console_line(line, width);
                for keep in 0..=whole.len() + 2 {
                    let tail = &whole[whole.len().saturating_sub(keep)..];
                    assert_eq!(
                        wrap_console_line_tail(&AnsiLine::plain(line.as_str()), width, keep)
                            .iter()
                            .map(row_text)
                            .collect::<Vec<_>>(),
                        tail,
                        "{line:?} at {width} keeping {keep}"
                    );
                }
            }
        }

        // `console_rows` caps to newest rows (including a 2M-char line) and propagates REPL echo.
        let mut panel = RunDebugPanel {
            console_tail: plain_lines([String::from("older"), "y".repeat(30) + "END"]),
            ..Default::default()
        };
        let rows = panel.console_rows(10, 3);
        assert_eq!(rows.len(), 3);
        assert_eq!(row_text(&rows[2].0), "END");
        assert!(!rows.iter().any(|(r, _)| row_text(r).contains("older")));

        panel.console_tail =
            plain_lines([String::from("before"), "a".repeat(2_000_000) + "THE END"]);
        let rows = panel.console_rows(10, 3);
        assert_eq!(rows.len(), 3);
        assert_eq!(row_text(&rows[2].0), "THE END");
        assert_eq!(row_text(&rows[1].0), "a".repeat(10));

        panel.console_tail = plain_lines([format!("❯ {}", "e".repeat(20))]);
        let rows = panel.console_rows(10, 6);
        assert!(rows.len() > 1 && rows.iter().all(|(_, echo)| *echo));
    }

    #[test]
    fn repl_history_is_bounded_deduplicated_and_scoped_to_the_workspace() {
        let mut panel = RunDebugPanel::new();
        let root = std::path::Path::new("/project/a");
        let other = std::path::Path::new("/other/a");
        for i in 0..105 {
            panel.remember_repl(root, &format!("x{i}"));
        }
        panel.remember_repl(root, "x100");
        panel.recall_repl(other, true);
        assert!(panel.repl_input.is_empty());
        panel.recall_repl(root, true);
        assert_eq!(panel.repl_input, "x100");
        panel.recall_repl(root, true);
        assert_eq!(panel.repl_input, "x104");
        for _ in 0..110 {
            panel.recall_repl(root, true);
        }
        assert_eq!(panel.repl_input, "x5");
        panel.clear_repl();
        panel.remember_repl(other, "y");
        panel.recall_repl(other, true);
        assert_eq!(panel.repl_input, "y");
    }

    /// #867 / #1501: debug console and REPL rendering — empty ghost placeholder,
    /// bottom-anchored console hugging `DEBUG CONSOLE`, full wrapping in both
    /// paused and post-session retained states, and ANSI SGR colours surviving wrap.
    #[test]
    fn paused_state_renders_console_tail_and_repl_prompt() {
        let row_at = |buf: &Buffer, y: u16, xs: std::ops::Range<u16>| -> String {
            xs.map(|x| buf[(x, y)].symbol()).collect()
        };
        let area = Rect::new(0, 0, 40, 24);

        // Empty REPL shows placeholder; populated REPL + bottom-anchored console.
        let mut panel = RunDebugPanel::new();
        panel.debug_active = true;
        panel.debug_status = String::from("Paused (breakpoint)");
        panel.debug_rows = vec![DebugRow {
            indent: 0,
            kind: DebugRowKind::Header {
                title: "CALL STACK".into(),
            },
        }];
        let mut buf = Buffer::empty(area);
        panel.draw(&ViewCx::default(), area, &mut buf);
        assert!(
            buffer_to_string(&buf).contains("Evaluate expression"),
            "empty REPL shows ghost placeholder"
        );

        panel.console_tail = plain_lines(["hello from program", "42"]);
        panel.repl_input = String::from("x + 1");
        let mut buf = Buffer::empty(area);
        panel.draw(&ViewCx::default(), area, &mut buf);
        let dump = buffer_to_string(&buf);
        assert!(dump.contains("hello from program"), "{dump}");
        assert!(dump.contains("❯ x + 1"), "{dump}");
        let label_y = (0..area.height)
            .find(|&y| row_at(&buf, y, 0..area.width).contains("DEBUG CONSOLE"))
            .expect("DEBUG CONSOLE label present");
        assert!(
            row_at(&buf, label_y - 1, 0..area.width).contains("42"),
            "newest console line hugs label"
        );

        // Long wrapped line keeps every character visible above the label.
        let long = "ValueError: 12345 is not one of the permitted choices \
                    (alpha, beta, gamma, delta) - END";
        let narrow = Rect::new(0, 0, 30, 24);
        panel.console_tail = plain_lines(["short", long]);
        let mut buf = Buffer::empty(narrow);
        panel.draw(&ViewCx::default(), narrow, &mut buf);
        let label_y = (0..narrow.height)
            .find(|&y| row_at(&buf, y, 0..narrow.width).contains("DEBUG CONSOLE"))
            .expect("label present");
        let wrapped_rows = long.chars().count().div_ceil(26) as u16;
        let wrapped: String = (label_y - wrapped_rows..label_y)
            .map(|y| row_at(&buf, y, 2..28))
            .collect();
        assert_eq!(wrapped.trim_end(), long, "every wrapped char visible");
        assert!(row_at(&buf, label_y - wrapped_rows - 1, 0..narrow.width).contains("short"));

        // ANSI SGR colours paint over console base and survive wrapping.
        let mut style = crate::ansi_text::AnsiStyle::default();
        panel.console_tail = vec![crate::ansi_text::parse_line(
            "\x1b[31mFAILED\x1b[0m ok \x1b[32mgreen-run-that-is-too-long-for-the-panel-TAIL\x1b[0m",
            &mut style,
        )];
        let mut buf = Buffer::empty(area);
        panel.draw(&ViewCx::default(), area, &mut buf);
        let find = |text: &str| {
            (0..area.height)
                .find_map(|y| {
                    let row = row_at(&buf, y, 0..area.width);
                    row.find(text).map(|i| (row[..i].chars().count() as u16, y))
                })
                .unwrap_or_else(|| panic!("{text:?} missing:\n{}", buffer_to_string(&buf)))
        };
        let ansi = |i: usize| {
            let (r, g, b) = crate::theme::Theme::default().ansi()[i];
            Color::Rgb(r, g, b)
        };
        let (x, y) = find("FAILED");
        assert_eq!(buf[(x, y)].fg, ansi(1), "red");
        assert_eq!(
            buf[(x + 7, y)].fg,
            crate::theme::Theme::default().ui(DBG_LOC),
            "reset back to console colour"
        );
        let (gx, gy) = find("green");
        let (tx, ty) = find("TAIL");
        assert_eq!(buf[(gx, gy)].fg, ansi(2));
        assert!(ty > gy, "green run wrapped");
        assert_eq!(buf[(tx, ty)].fg, ansi(2), "wrapped tail stays green");

        // Idle retained console after session exit wraps too.
        let mut ended = RunDebugPanel::new();
        ended.session_ended = true;
        ended.console_tail = plain_lines(["x".repeat(60) + "END"]);
        let tall = Rect::new(0, 0, 30, 30);
        let mut buf = Buffer::empty(tall);
        ended.draw(&ViewCx::default(), tall, &mut buf);
        let dump = buffer_to_string(&buf);
        assert!(dump.contains("END"), "retained tail visible:\n{dump}");
        assert_eq!(dump.matches('x').count(), 60, "{dump}");
    }

    /// Paused debug tree renders call-stack/variables headers, frame location,
    /// expandable chevrons, hides the empty-state button, and maps row clicks.
    #[test]
    fn paused_state_renders_call_stack_and_variables_and_maps_clicks() {
        let mut panel = RunDebugPanel::new();
        panel.debug_active = true;
        panel.debug_status = String::from("Paused (breakpoint)");
        panel.debug_rows = vec![
            DebugRow {
                indent: 0,
                kind: DebugRowKind::Header {
                    title: "CALL STACK".into(),
                },
            },
            DebugRow {
                indent: 1,
                kind: DebugRowKind::Frame {
                    id: 1000,
                    selected: true,
                    name: "isValid".into(),
                    location: "app.py:12".into(),
                },
            },
            DebugRow {
                indent: 0,
                kind: DebugRowKind::Header {
                    title: "VARIABLES".into(),
                },
            },
            DebugRow {
                indent: 1,
                kind: DebugRowKind::Scope {
                    name: "Locals".into(),
                    index: 0,
                    open: None,
                },
            },
            DebugRow {
                indent: 2,
                kind: DebugRowKind::Variable {
                    parent_ref: 1,
                    reference: 0,
                    expandable: false,
                    expanded: false,
                    name: "x".into(),
                    value: "1".into(),
                    type_name: "int".into(),
                    evaluate_name: None,
                },
            },
            DebugRow {
                indent: 2,
                kind: DebugRowKind::Variable {
                    parent_ref: 1,
                    reference: 9,
                    expandable: true,
                    expanded: false,
                    name: "obj".into(),
                    value: "<Foo>".into(),
                    type_name: "Foo".into(),
                    evaluate_name: None,
                },
            },
        ];
        let area = Rect::new(0, 0, 40, 24);
        let mut buf = Buffer::empty(area);
        panel.draw(&ViewCx::default(), area, &mut buf);
        let dump = buffer_to_string(&buf);
        for expected in [
            "CALL STACK",
            "VARIABLES",
            "isValid",
            "app.py:12",
            "x = 1",
            "▸ obj = <Foo>",
        ] {
            assert!(dump.contains(expected), "{expected} missing:\n{dump}");
        }
        assert_eq!(panel.last_button_area, Rect::default());
        let y0 = panel.last_debug_row_y0;
        assert_eq!(panel.debug_row_at(y0), Some(0));
        assert_eq!(panel.debug_row_at(y0 + 1), Some(1));
        assert_eq!(panel.debug_row_at(y0.saturating_sub(1)), None);
    }

    /// #250: the BREAKPOINTS list shows at rest (no session) under the
    /// button, and a click maps to the row or to its remove `✕`.
    #[test]
    fn idle_panel_lists_breakpoints_and_maps_row_and_remove_clicks() {
        let mut panel = RunDebugPanel::new();
        panel.breakpoints = vec![
            BreakpointItem {
                path: PathBuf::from("/w/a.rs"),
                line: 3,
                label: "a.rs:3".into(),
                detail: None,
            },
            BreakpointItem {
                path: PathBuf::from("/w/b.rs"),
                line: 9,
                label: "b.rs:9".into(),
                detail: Some("if x > 1".into()),
            },
        ];
        let area = Rect::new(0, 0, 44, 30);
        let mut buf = Buffer::empty(area);
        panel.draw(&ViewCx::default(), area, &mut buf);
        let dump = buffer_to_string(&buf);
        assert!(dump.contains("BREAKPOINTS"), "header:\n{dump}");
        assert!(dump.contains("a.rs:3"), "first row:\n{dump}");
        assert!(dump.contains("b.rs:9 if x > 1"), "detail shown:\n{dump}");
        assert_eq!(panel.breakpoint_row_rects.len(), 2);
        let (y, idx, _) = panel.breakpoint_row_rects[1].clone();
        assert_eq!(idx, 1);
        assert_eq!(panel.breakpoint_at(3, y), Some((1, false)), "a row click");
        let (ry, rx, ridx, _) = panel.breakpoint_remove_rects[0].clone();
        assert_eq!(panel.breakpoint_at(rx, ry), Some((ridx, true)), "the ✕");
        assert_eq!(panel.breakpoint_at(3, y + 10), None);
    }

    /// #113 / #2753: WATCH renders changed, unavailable, pending, and add rows,
    /// preserves true expression indices when scrolled, and follows expressions
    /// across sequential remove clicks before the next frame.
    #[test]
    fn watch_section_renders_states_and_maps_remove_clicks() {
        let watch = |index: usize,
                     expression: &str,
                     value: &str,
                     available: bool,
                     changed: bool,
                     pending: bool| DebugRow {
            indent: 1,
            kind: DebugRowKind::Watch {
                index,
                expression: expression.into(),
                value: value.into(),
                available,
                changed,
                pending,
                reference: 0,
                expandable: false,
                expanded: false,
            },
        };
        let mut panel = RunDebugPanel::new();
        panel.debug_active = true;
        panel.debug_status = String::from("Paused (breakpoint)");
        panel.debug_rows = vec![
            DebugRow {
                indent: 0,
                kind: DebugRowKind::Header {
                    title: "WATCH".into(),
                },
            },
            watch(0, "t", "9.99", true, true, false),
            watch(1, "self.missing", "NameError", false, false, false),
            watch(2, "len(cart)", "", true, false, true),
            DebugRow {
                indent: 1,
                kind: DebugRowKind::WatchAdd,
            },
        ];
        let area = Rect::new(0, 0, 44, 20);
        let mut buf = Buffer::empty(area);
        panel.draw(&ViewCx::default(), area, &mut buf);
        let dump = buffer_to_string(&buf);
        assert!(dump.contains("WATCH"), "{dump}");
        assert!(dump.contains("t = 9.99"), "{dump}");
        assert!(dump.contains("self.missing = <not available>"), "{dump}");
        assert!(
            !dump.contains("NameError"),
            "raw adapter error must not leak"
        );
        assert!(dump.contains("+ Add Expression"), "{dump}");

        assert_eq!(panel.watch_remove_rects.len(), 3);
        let watches = ["t", "self.missing", "len(cart)"].map(String::from);
        let (y0, x0, ..) = panel.watch_remove_rects[0];
        let (y1, x1, idx1, ..) = panel.watch_remove_rects[1];
        assert_eq!(idx1, 1);
        assert_eq!(panel.watch_remove_at(x1, y1, &watches), Some(1));
        assert_eq!(panel.watch_remove_at(x1, y1 + 5, &watches), None);

        // #2753: after first watch is removed in same burst, second ✕ still resolves to its watch.
        let after_first_removed = ["self.missing", "len(cart)"].map(String::from);
        assert_eq!(
            panel.watch_remove_at(x1, y1, &after_first_removed),
            Some(0),
            "second ✕ follows `self.missing` to index 0"
        );
        assert_eq!(
            panel.watch_remove_at(x0, y0, &after_first_removed),
            None,
            "removed first watch misses"
        );

        // #113: scrolling past the first watch keeps the first visible row's true index.
        let area = Rect::new(0, 0, 44, 9);
        panel.draw(&ViewCx::default(), area, &mut Buffer::empty(area));
        panel.scroll_by(2);
        panel.draw(&ViewCx::default(), area, &mut Buffer::empty(area));
        let (sy, sx, sidx, ..) = panel.watch_remove_rects[0];
        assert_eq!(sidx, 1);
        assert_eq!(panel.watch_remove_at(sx, sy, &watches), Some(1));
    }

    #[test]
    fn button_label_and_visibility_follow_selected_config() {
        let mut panel = RunDebugPanel::new();
        panel.set_active_file(Some(PathBuf::from("/work/README.md")));
        panel.runnable = false;
        panel.selected_config = Some(String::from("App (dev)"));
        assert_eq!(panel.button_label(), "Run App (dev)");

        let area = Rect {
            x: 0,
            y: 0,
            width: 40,
            height: 24,
        };
        let mut buf = Buffer::empty(area);
        panel.draw(&ViewCx::default(), area, &mut buf);
        assert!(
            panel.last_button_area.width > 0 && panel.last_button_area.height > 0,
            "selected launch.json config must show the Run button even on a non-runnable file"
        );
    }

    /// Button labels follow active file and debug mode, config row labels track
    /// selection/pluralisation, and `click_button` checks recorded bounds.
    #[test]
    fn labels_and_button_hit_area_follow_active_file_and_configs() {
        for (file, is_debug, expected) in [
            (None, false, "Run and Debug"),
            (Some("/work/script.py"), false, "Run script.py"),
            (Some("/work/main.rs"), true, "Debug main.rs"),
        ] {
            let mut panel = RunDebugPanel::new();
            panel.set_active_file(file.map(PathBuf::from));
            panel.run_is_debug = is_debug;
            assert_eq!(panel.button_label(), expected);
        }

        let mut panel = RunDebugPanel::new();
        assert_eq!(panel.config_row_label(), None);
        panel.config_count = 1;
        assert_eq!(
            panel.config_row_label().as_deref(),
            Some("⚙ 1 debug entry ▾")
        );
        panel.config_count = 2;
        assert_eq!(
            panel.config_row_label().as_deref(),
            Some("⚙ 2 debug entries ▾")
        );
        panel.selected_config = Some(String::from("Run API"));
        assert_eq!(panel.config_row_label().as_deref(), Some("⚙ Run API ▾"));

        panel.last_button_area = Rect::new(10, 5, 12, 3);
        assert!(panel.click_button(10, 5));
        assert!(panel.click_button(21, 7));
        assert!(!panel.click_button(22, 5));
        assert!(!panel.click_button(15, 8));
    }

    /// Idle empty state lays out headline, body, chunky button inside panel
    /// bounds, OSC-1337 icon cell with codicon fallback above the button, and
    /// collapses the icon on short panels to keep the button visible.
    #[test]
    fn empty_state_renders_icon_title_button_and_collapses_icon_when_short() {
        let area = Rect::new(0, 0, 36, 24);
        let mut panel = RunDebugPanel::new();
        let mut buf = Buffer::empty(area);
        panel.draw(&ViewCx::default(), area, &mut buf);
        let dump = buffer_to_string(&buf);
        assert!(dump.contains("RUN AND DEBUG"), "{dump}");
        assert!(dump.contains("Open a file"), "{dump}");
        assert!(!dump.lines().next().unwrap().contains("RUN AND DEBUG"));

        let b = panel.last_button_area;
        assert!(b.height >= 3 && b.width > 0);
        assert!(b.x >= area.x && b.x + b.width <= area.x + area.width);
        assert!(b.y >= area.y && b.y < area.y + area.height);

        let (ix, iy) = panel.last_icon_cell.expect("icon overlay reserved");
        assert!(b.y > iy, "button sits below icon");
        assert_eq!(
            buf[(
                ix + RUN_DEBUG_ICON_CELLS_W / 2,
                iy + RUN_DEBUG_ICON_CELLS_H / 2
            )]
                .symbol(),
            crate::icons::ACTIVITY_RUN_DEBUG.to_string(),
            "codicon glyph fallback centred in icon block"
        );

        // Runnable active file lays out button inside panel bounds.
        panel.set_active_file(Some(PathBuf::from("/work/run_me.rs")));
        panel.runnable = true;
        let wide_area = Rect::new(0, 0, 40, 24);
        panel.draw(&ViewCx::default(), wide_area, &mut Buffer::empty(wide_area));
        assert!(panel.last_button_area.width > 0 && panel.last_button_area.height >= 3);

        // Short panel drops icon first so the button stays visible.
        let mut short_panel = RunDebugPanel::new();
        let short = Rect::new(0, 0, 30, 12);
        short_panel.draw(&ViewCx::default(), short, &mut Buffer::empty(short));
        assert!(short_panel.last_icon_cell.is_none());
        assert!(short_panel.last_button_area.height >= 3);
    }

    /// #2943: a non-runnable file hides the primary Run button and explains why,
    /// while still rendering a clickable `launch.json` config row when present.
    #[test]
    fn non_runnable_file_hides_button_but_keeps_note_and_config_row() {
        let area = Rect::new(0, 0, 40, 24);
        let mut panel = RunDebugPanel::new();
        panel.set_active_file(Some(PathBuf::from("/repo/.git/config")));
        panel.runnable = false;
        let mut buf = Buffer::empty(area);
        panel.draw(&ViewCx::default(), area, &mut buf);
        assert_eq!(panel.last_button_area, Rect::default());
        assert_eq!(panel.last_config_area, Rect::default());
        let dump = buffer_to_string(&buf);
        assert!(
            dump.contains("can't be run") && dump.contains("debugged"),
            "{dump}"
        );

        panel.set_active_file(Some(PathBuf::from("/repo/README.md")));
        panel.config_count = 2;
        let mut buf = Buffer::empty(area);
        panel.draw(&ViewCx::default(), area, &mut buf);
        assert_eq!(panel.last_button_area, Rect::default());
        let cfg = panel.last_config_area;
        assert!(cfg.width > 0 && cfg.height == 1);
        assert!(panel.click_config(cfg.x, cfg.y));
        assert!(buffer_to_string(&buf).contains("2 debug entries"));
    }

    /// Primary button chrome: boxed themes draw rounded `╭╮╰╯` corners, while
    /// Croft Loch draws a one-row half-block pill that lifts under hover.
    #[test]
    fn button_chrome_matches_boxed_and_croft_loch_themes() {
        let area = Rect::new(0, 0, 36, 24);

        let mut panel = RunDebugPanel::new();
        let mut cx = ViewCx {
            theme: crate::theme::Theme::BLACK,
            ..ViewCx::default()
        };
        let mut buf = Buffer::empty(area);
        panel.draw(&cx, area, &mut buf);
        let b = panel.last_button_area;
        assert!(b.height >= 3 && b.width >= 4);
        assert_eq!(buf[(b.x, b.y)].symbol(), "╭");
        assert_eq!(buf[(b.x + b.width - 1, b.y)].symbol(), "╮");
        assert_eq!(buf[(b.x, b.y + b.height - 1)].symbol(), "╰");
        assert_eq!(buf[(b.x + b.width - 1, b.y + b.height - 1)].symbol(), "╯");

        cx.theme = crate::theme::Theme::LOCH;
        let mut buf = Buffer::empty(area);
        panel.draw(&cx, area, &mut buf);
        let b = panel.last_button_area;
        assert!(b.height == 3 && b.width >= 4);
        let teal = crate::gradient::rgb_color(crate::gradient::PRIMARY_BTN_BG);
        let face_y = b.y + 1;
        assert_eq!(buf[(b.x, face_y)].symbol(), "\u{2590}");
        assert_eq!(buf[(b.x, face_y)].fg, teal);
        assert_eq!(buf[(b.right() - 1, face_y)].symbol(), "\u{258c}");
        assert_eq!(buf[(b.x + b.width / 2, face_y)].bg, teal);
        for y in [b.y, b.bottom() - 1] {
            for x in b.x..b.right() {
                assert_eq!(buf[(x, y)].symbol(), " ", "no band at ({x}, {y})");
                assert_ne!(buf[(x, y)].bg, teal, "no slab at ({x}, {y})");
            }
        }
        cx.pointer = Some((b.x + 1, b.y));
        let mut buf = Buffer::empty(area);
        panel.draw(&cx, area, &mut buf);
        assert_ne!(buf[(b.x + b.width / 2, face_y)].bg, teal, "the face lifts");
    }

    /// #944: `wrap_feedback` breaks on words and splits over-wide tokens, and
    /// rendered feedback wraps cleanly inside the panel without bleeding right.
    #[test]
    fn long_feedback_wraps_inside_the_panel() {
        assert_eq!(wrap_feedback("aa bb cc", 5), ["aa bb", "cc"]);
        assert_eq!(wrap_feedback("abcdefgh", 3), ["abc", "def", "gh"]);
        assert_eq!(wrap_feedback("", 10), Vec::<String>::new());

        let msg =
            "config \"Run server\": a go launch needs a \"program\" (a package directory or file)";
        let mut panel = RunDebugPanel::new();
        panel.set_active_file(Some(PathBuf::from("/work/run_me.py")));
        panel.runnable = true;
        panel.feedback = Some(String::from(msg));
        panel.feedback_is_error = true;
        let panel_area = Rect::new(0, 0, 28, 40);
        let mut buf = Buffer::empty(Rect::new(0, 0, 60, 40));
        panel.draw(&ViewCx::default(), panel_area, &mut buf);
        let slice_row = |y: u16, xs: std::ops::Range<u16>| -> String {
            xs.map(|x| buf[(x, y)].symbol()).collect()
        };
        for y in 0..40 {
            assert_eq!(slice_row(y, 28..60).trim(), "", "row {y} bled past panel");
        }
        let shown: Vec<String> = (0..40)
            .map(|y| slice_row(y, 0..28))
            .filter(|r| r.contains("config") || r.contains("launch") || r.contains("file)"))
            .collect();
        assert!(shown.len() >= 2, "feedback wraps: {shown:?}");
        let words: String = (0..40)
            .map(|y| slice_row(y, 1..27).trim().to_string())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(words.contains("directory or file)"), "{words}");
    }

    /// Guard against width/height underflow panics when the sidebar is squeezed
    /// across every small dimension from 1x1 up to 39x29.
    #[test]
    fn rendering_at_narrow_widths_does_not_panic() {
        for width in 1u16..40 {
            for height in 1u16..30 {
                let mut panel = RunDebugPanel::new();
                panel.set_active_file(Some(PathBuf::from("/work/run_me.rs")));
                let area = Rect::new(0, 0, width, height);
                panel.draw(&ViewCx::default(), area, &mut Buffer::empty(area));
            }
        }
    }

    #[test]
    fn display_frame_name_strips_rust_symbol_hash_suffix() {
        assert_eq!(
            display_frame_name("rdbg::total::h5047910c54b25c1a"),
            "rdbg::total"
        );
        assert_eq!(
            display_frame_name("rdbg::total::h5047910c54b25c1a(o=0x1)"),
            "rdbg::total(o=0x1)"
        );
        assert_eq!(display_frame_name("main::total"), "main::total");
        assert_eq!(display_frame_name("foo::h1234"), "foo::h1234");
    }

    /// A Unicode frame name whose last 19 bytes start inside a character
    /// is shown as it is, from any adapter, instead of crashing the editor;
    /// a real hash after a Unicode name is still stripped.
    #[test]
    fn display_frame_name_leaves_unicode_names_whole() {
        for name in [
            "app.日本語の長い関数",
            "éééééééééé",
            "éééééééééé(x=1)",
            "mod::日本語の長い関数(n=2)",
        ] {
            assert_eq!(display_frame_name(name), name);
        }
        assert_eq!(
            display_frame_name("crate::日本::h5047910c54b25c1a"),
            "crate::日本"
        );
        assert_eq!(
            display_frame_name("crate::日本::h5047910c54b25c1a(o=0x1)"),
            "crate::日本(o=0x1)"
        );
    }
}

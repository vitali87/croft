//! The Explorer "jump" popup (Cmd+Z): a zoxide-backed fuzzy directory
//! jumper. The user types keywords, sees zoxide's frecency-ranked
//! matches, and Enter re-roots the workspace there (and `cd`s the
//! terminal — see `App::change_workspace_root`).
//!
//! This widget is deliberately pure: it owns the query text, the result
//! list, and the selection, but never spawns zoxide itself. The app
//! layer runs `crate::zoxide::query` and feeds results in via
//! `set_results`, which keeps every behaviour here unit-testable without
//! a zoxide binary and concentrates the one subprocess call off the
//! render path.

use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph, Widget, Wrap},
};
use std::path::{Path, PathBuf};

use crate::widgets::picker_colours;
use crate::widgets::picker_query;
use crate::zoxide::InstallState;

pub struct ZoxideJump {
    pub query: String,
    pub cursor: usize,
    pub results: Vec<PathBuf>,
    pub selected: usize,
    pub scroll: usize,
    pub last_rect: Rect,
    pub last_inner_height: u16,
    /// False once a `set_results(None)` reports the zoxide binary could
    /// not be found on this host; drives the "unavailable" message.
    pub available: bool,
    /// The full frecency-ranked database, captured once when the popup
    /// opens (`zoxide query -l`). The app layer reads this to run the
    /// typo-tolerant fuzzy fallback without re-spawning zoxide on every
    /// keystroke that misses.
    pub all_dirs: Vec<PathBuf>,
    /// True when `results` came from the fuzzy fallback rather than a
    /// strict zoxide match; drives the "no exact match" hint so an
    /// approximate result is never mistaken for a real frecency hit.
    pub approximate: bool,
    /// Lifecycle of the background zoxide install, injected by the app
    /// layer (`crate::zoxide::install_state()`) whenever results are
    /// refreshed, so the "unavailable" message reports what actually
    /// happened instead of a perpetual "installing".
    pub install_state: InstallState,
    /// True on Termux, injected at popup open; selects the platform's
    /// install hint (`pkg install zoxide` vs the manual route).
    pub termux: bool,
    /// The rc file an install would add the shell hook to (`~/.bashrc`),
    /// injected at popup open so the install offer names it up front;
    /// `None` when the shell is unsupported and no rc would be touched.
    pub rc_hint: Option<String>,
    /// What the last finished install came to (`crate::zoxide::install_outcome`),
    /// injected with `install_state`; a failure's reason is shown in the popup.
    pub install_note: Option<String>,
    /// The rc file to offer zoxide's `j` hook to (`~/.bashrc`) when zoxide
    /// is installed but no hook feeds its database (#926), injected at
    /// popup open; `None` when there is nothing to offer.
    pub hook_offer: Option<String>,
    /// True when opened from "Workspaces: Add Folder to Workspace" rather
    /// than Explorer's Cmd+Z Jump: changes the popup title and empty-state
    /// guidance so the user knows Enter adds a workspace folder (#949).
    pub add_folder: bool,
    /// A job is listing the folder a typed path names (#949): the results
    /// show once it answers.
    pub listing: bool,
}

impl Default for ZoxideJump {
    fn default() -> Self {
        Self {
            query: String::new(),
            cursor: 0,
            results: Vec::new(),
            selected: 0,
            scroll: 0,
            last_rect: Rect::default(),
            last_inner_height: 0,
            available: true,
            all_dirs: Vec::new(),
            approximate: false,
            install_state: InstallState::Idle,
            termux: false,
            rc_hint: None,
            install_note: None,
            hook_offer: None,
            add_folder: false,
            listing: false,
        }
    }
}

/// The empty list's text when zoxide is installed but `rc` has no hook
/// feeding it (#926), one `\n` per line: what is missing, and the offer.
pub fn hook_offer_message(rc: &str) -> String {
    format!(
        "No directories yet: {rc} has no zoxide hook, so no terminal `cd` adds one.\nAdd its `j` hook there? [y/N]\n\ny appends a block marked \"croft zoxide (managed)\"."
    )
}

/// The text shown when the zoxide binary cannot be found, one `\n` per line
/// (#926). Nothing is installed until the user says so: before any attempt
/// it offers the install, naming the verified release or command and the rc file
/// it edits; while that install runs it says so; once it has failed it gives
/// the reason and the platform's own install route, and `y` tries again.
pub fn unavailable_message(jump: &ZoxideJump) -> String {
    let Some(offer) = crate::zoxide::install_offer(jump.termux) else {
        return "No verified zoxide build for this host. Install zoxide with your package manager."
            .into();
    };
    let hook = match &jump.rc_hint {
        Some(rc) => format!("Add the `j` hook to {rc} marked \"croft zoxide (managed)\"."),
        None => String::from("No shell rc file is changed."),
    };
    match jump.install_state {
        InstallState::Running => String::from(
            "Installing zoxide in the background; the list appears here when it is done.",
        ),
        InstallState::Failed => {
            let manual = if jump.termux {
                "Run `pkg install zoxide` in the terminal pane"
            } else if cfg!(target_os = "macos") {
                "Install it yourself (e.g. `brew install zoxide`)"
            } else {
                "Install it with your package manager (e.g. `apt install zoxide`)"
            };
            let reason = jump.install_note.as_deref().unwrap_or("no reason given");
            format!(
                "zoxide install failed: {reason}\n{manual}, or press y to try again.\n{offer}\n{hook}"
            )
        }
        InstallState::Idle | InstallState::Done => {
            format!("zoxide is not installed on this host. Install it? [y/N]\n\n{offer}\n{hook}")
        }
    }
}

impl ZoxideJump {
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether the popup is asking `[y/N]` rather than taking a query: the
    /// install offer when zoxide is missing (and the user hasn't started
    /// typing a path), or the hook offer (#926, #949).
    pub fn asks_yes_no(&self) -> bool {
        (!self.available && self.query.is_empty() && crate::zoxide::install_available(self.termux))
            || self.hook_offer_shown()
    }

    /// Whether the list shows the hook offer: zoxide is installed, nothing
    /// is typed, and its database is empty with no hook to feed it.
    pub fn hook_offer_shown(&self) -> bool {
        self.available
            && self.hook_offer.is_some()
            && self.query.is_empty()
            && self.results.is_empty()
    }

    /// Replace the result list after the app re-queries zoxide. `None`
    /// means the binary is unavailable; `Some(paths)` is zoxide's ranked
    /// output (possibly empty). Selection/scroll reset because the list
    /// just changed shape.
    pub fn set_results(&mut self, results: Option<Vec<PathBuf>>) {
        match results {
            Some(paths) => {
                self.available = true;
                self.results = paths;
            }
            None => {
                self.available = false;
                self.results = Vec::new();
            }
        }
        self.approximate = false;
        self.selected = 0;
        self.scroll = 0;
    }

    /// Cache the full frecency database so the fuzzy fallback can rank
    /// against it without re-querying zoxide. Called once at popup open.
    pub fn set_all_dirs(&mut self, dirs: Vec<PathBuf>) {
        self.all_dirs = dirs;
    }

    /// Install fuzzy-fallback results, marking the list approximate so the
    /// UI flags that no strict match existed. Selection/scroll reset.
    pub fn set_approximate_results(&mut self, paths: Vec<PathBuf>) {
        self.available = true;
        self.results = paths;
        self.approximate = true;
        self.selected = 0;
        self.scroll = 0;
    }

    /// Install filesystem directory-path completions while preserving whether
    /// zoxide itself is installed, so typing `/path`, `~/dir`, `./` or `../`
    /// works even without zoxide and clearing the query still restores any
    /// zoxide offer (#949).
    pub fn set_path_results(&mut self, paths: Vec<PathBuf>) {
        self.results = paths;
        self.approximate = false;
        self.selected = 0;
        self.scroll = 0;
    }

    pub fn push_char(&mut self, c: char) {
        picker_query::insert(&mut self.query, &mut self.cursor, c);
    }

    pub fn pop_char(&mut self) {
        picker_query::backspace(&mut self.query, &mut self.cursor);
    }

    pub fn delete_char(&mut self) {
        picker_query::delete(&mut self.query, self.cursor);
    }

    pub fn move_cursor_left(&mut self) {
        picker_query::left(&mut self.cursor);
    }

    pub fn move_cursor_right(&mut self) {
        picker_query::right(&self.query, &mut self.cursor);
    }

    pub fn move_cursor_home(&mut self) {
        self.cursor = 0;
    }

    pub fn move_cursor_end(&mut self) {
        picker_query::end(&self.query, &mut self.cursor);
    }

    pub fn select_next(&mut self) {
        if self.results.is_empty() {
            return;
        }
        if self.selected + 1 < self.results.len() {
            self.selected += 1;
        }
    }

    pub fn select_prev(&mut self) {
        if self.selected > 0 {
            self.selected -= 1;
        }
    }

    pub fn selected_path(&self) -> Option<&Path> {
        self.results.get(self.selected).map(|p| p.as_path())
    }

    /// The result index at screen row `y`, if `y` lands on a visible row.
    /// The list body starts three rows below `last_rect.y` (top border, the
    /// query prompt, then the separator or approximate-match hint) and runs
    /// `last_inner_height` rows, so this stays in lock-step with
    /// [`render_zoxide_jump`]. Used to map a mouse click to a result row.
    pub fn row_index_at(&self, y: u16) -> Option<usize> {
        let list_top = self.last_rect.y.saturating_add(3);
        if y < list_top || y - list_top >= self.last_inner_height {
            return None;
        }
        let idx = self.scroll + (y - list_top) as usize;
        (idx < self.results.len()).then_some(idx)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn selected_index(&self) -> usize {
        self.selected
    }
}

/// Collapse a leading `$HOME` to `~` for display, so the result list
/// reads like the shell (`~/Documents/croft`) instead of a long absolute
/// path. Purely cosmetic; the jump still uses the absolute `PathBuf`.
pub fn display_path(path: &Path) -> String {
    match std::env::var_os("HOME") {
        Some(home) => collapse_home(path, &home.to_string_lossy()),
        None => path.to_string_lossy().into_owned(),
    }
}

/// Whether `query` looks like a filesystem path (`/…`, `~`, `~/…`, `.`, `..`,
/// `./…`, `../…`, or any relative path containing `/`) rather than zoxide
/// frecency keywords (#949).
pub fn looks_like_path(query: &str) -> bool {
    let q = query.trim();
    if q.is_empty() {
        return false;
    }
    q.starts_with('/')
        || q == "~"
        || q.starts_with("~/")
        || q == "."
        || q == ".."
        || q.starts_with("./")
        || q.starts_with("../")
        || q.contains('/')
}

/// `path` with every `..` meaning what the filesystem makes of it, as for
/// any program handed the path (#949): the part up to the last `..` is
/// resolved on disk, symlinks included, so `link/..` is the parent of where
/// `link` points rather than the folder holding `link`. When that part is
/// not there, the path stays as typed and the filesystem says so. A `.` is
/// dropped.
fn resolve_parent_segments(path: &Path) -> PathBuf {
    use std::path::Component;
    let comps: Vec<Component> = path.components().collect();
    let Some(last_up) = comps.iter().rposition(|c| *c == Component::ParentDir) else {
        return comps.iter().collect();
    };
    let head: PathBuf = comps[..=last_up].iter().collect();
    let Ok(real) = head.canonicalize() else {
        return path.to_path_buf();
    };
    let rest: PathBuf = comps[last_up + 1..].iter().collect();
    if rest.as_os_str().is_empty() {
        real
    } else {
        real.join(rest)
    }
}

/// Expand a typed path query against `base` (for relative paths) and `home`
/// (for `~` / `~/…`) without consulting zoxide (#949). A `..` is resolved
/// on disk ([`resolve_parent_segments`]).
pub fn expand_path_query(query: &str, base: &Path, home: Option<&Path>) -> Option<PathBuf> {
    let q = query.trim();
    if q.is_empty() {
        return None;
    }
    let raw = if q == "~" {
        home?.to_path_buf()
    } else if let Some(rest) = q.strip_prefix("~/") {
        home?.join(rest)
    } else if Path::new(q).is_absolute() {
        PathBuf::from(q)
    } else {
        base.join(q)
    };
    Some(resolve_parent_segments(&raw))
}

/// Complete existing directory paths matching a typed filesystem path query
/// (`/` / `~` / `./` / `../` / `a/b`) directly from the filesystem (#949).
/// Exact directory matches sort first so typing a full path and pressing
/// Enter selects it immediately. It reads a whole folder, which can be huge
/// or on a slow mount, so it runs on a job: it gives up, listing nothing,
/// once `unwanted` says a newer query replaced it.
pub fn complete_directory_paths(
    query: &str,
    base: &Path,
    home: Option<&Path>,
    unwanted: &std::sync::atomic::AtomicBool,
) -> Vec<PathBuf> {
    const MAX_RESULTS: usize = 64;
    if !looks_like_path(query) {
        return Vec::new();
    }
    let q = query.trim();
    let Some(expanded) = expand_path_query(q, base, home) else {
        return Vec::new();
    };
    let browse_children = q.ends_with('/') || q == "~" || q == "." || q == "..";
    let exact_dir = expanded.is_dir().then(|| expanded.clone());

    let (parent_dir, prefix) = if browse_children {
        (expanded.as_path(), String::new())
    } else if let (Some(parent), Some(name)) = (expanded.parent(), expanded.file_name()) {
        (parent, name.to_string_lossy().into_owned())
    } else {
        (expanded.as_path(), String::new())
    };

    let show_hidden = prefix.starts_with('.');
    let prefix_lower = prefix.to_lowercase();
    let mut exact_case: Vec<(String, PathBuf)> = Vec::new();
    let mut folded_case: Vec<(String, PathBuf)> = Vec::new();

    if let Ok(entries) = std::fs::read_dir(parent_dir) {
        for entry in entries.flatten() {
            if unwanted.load(std::sync::atomic::Ordering::Relaxed) {
                return Vec::new();
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if !show_hidden && name.starts_with('.') {
                continue;
            }
            let path = entry.path();
            // The entry's own type comes with the listing; only a symlink
            // needs a look at where it points.
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if !(kind.is_dir() || (kind.is_symlink() && path.is_dir())) {
                continue;
            }
            if exact_dir.as_ref().is_some_and(|e| e == &path) {
                continue;
            }
            if prefix.is_empty() || name.starts_with(&prefix) {
                exact_case.push((name, path));
            } else if name.to_lowercase().starts_with(&prefix_lower) {
                folded_case.push((name, path));
            }
        }
    }
    exact_case.sort_by(|a, b| {
        a.0.to_lowercase()
            .cmp(&b.0.to_lowercase())
            .then(a.0.cmp(&b.0))
    });
    folded_case.sort_by(|a, b| {
        a.0.to_lowercase()
            .cmp(&b.0.to_lowercase())
            .then(a.0.cmp(&b.0))
    });

    let mut out = Vec::new();
    if let Some(dir) = exact_dir {
        out.push(dir);
    }
    for (_, path) in exact_case.into_iter().chain(folded_case) {
        if out.len() >= MAX_RESULTS {
            break;
        }
        out.push(path);
    }
    out
}

/// The collapsing itself, with `home` passed in. Split out from
/// [`display_path`] so its test needs no `$HOME`: the env var is
/// process-global, and repointing it at a directory that cannot be created
/// broke unrelated tests running in parallel that resolve `$HOME` to reach
/// the cache dir.
fn collapse_home(path: &Path, home: &str) -> String {
    let full = path.to_string_lossy();
    if !home.is_empty() {
        if full == home {
            return String::from("~");
        }
        if let Some(rest) = full.strip_prefix(&format!("{home}/")) {
            return format!("~/{rest}");
        }
    }
    full.into_owned()
}

/// Draw the popup into `rect` exactly as given. Placement (anchoring over
/// the Explorer column vs. a centered fallback) is decided by the caller
/// in `App::render_zoxide_jump`, which knows the pane layout; this widget
/// just fills the box it is handed.
pub fn render_zoxide_jump(
    jump: &mut ZoxideJump,
    rect: Rect,
    buf: &mut Buffer,
    theme: crate::theme::Theme,
) {
    jump.last_rect = rect;

    Widget::render(Clear, rect, buf);
    let title_text = if jump.add_folder {
        " Add Folder to Workspace — type path or pick, Enter to add "
    } else {
        " Jump (zoxide) — Esc to close, ↑/↓ to navigate, Enter to jump "
    };
    let title = Span::styled(
        title_text,
        Style::default()
            .fg(theme.ui(Color::Rgb(0xff, 0xff, 0xff)))
            .add_modifier(Modifier::BOLD),
    );
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.ui(picker_colours::BORDER)))
        .title(title.clone())
        .style(Style::default().bg(theme.ui(picker_colours::BODY)));
    let inner = Rect {
        x: rect.x + 1,
        y: rect.y + 1,
        width: rect.width.saturating_sub(2),
        height: rect.height.saturating_sub(2),
    };
    Widget::render(block, rect, buf);
    // Black theme: gradient border over the solid one, then re-stamp the title.
    if theme.framed_overlays() {
        crate::widgets::surface::paint_overlay_frame(buf, rect, theme);
        let max_w = (title.width() as u16).min(rect.width.saturating_sub(2));
        buf.set_span(rect.x + 1, rect.y, &title, max_w);
    }
    let sel_bg = if theme.gradient() {
        let (r, g, b) = crate::gradient::POPUP_SEL_BG;
        Color::Rgb(r, g, b)
    } else {
        theme.ui(picker_colours::SELECTION)
    };
    let tones = crate::theme::tones(theme);

    if inner.height == 0 || inner.width == 0 {
        return;
    }

    let query_style = Style::default()
        .fg(theme.ui(picker_colours::TEXT))
        .add_modifier(Modifier::BOLD);
    let caret_style = Style::default()
        .fg(theme.ui(picker_colours::BODY))
        .bg(theme.ui(picker_colours::TEXT))
        .add_modifier(Modifier::SLOW_BLINK);
    let cursor = jump.cursor.min(jump.query.chars().count());
    let before: String = jump.query.chars().take(cursor).collect();
    let at: String = jump.query.chars().skip(cursor).take(1).collect();
    let after: String = jump.query.chars().skip(cursor + 1).collect();
    let caret_glyph = if at.is_empty() { String::from(" ") } else { at };
    let prompt_line = Line::from(vec![
        Span::styled("> ", Style::default().fg(theme.ui(picker_colours::PROMPT))),
        Span::styled(before, query_style),
        Span::styled(caret_glyph, caret_style),
        Span::styled(after, query_style),
    ]);
    let prompt_rect = Rect {
        x: inner.x,
        y: inner.y,
        width: inner.width,
        height: 1,
    };
    Widget::render(Paragraph::new(prompt_line), prompt_rect, buf);

    let separator_rect = Rect {
        x: inner.x,
        y: inner.y + 1,
        width: inner.width,
        height: 1,
    };
    let sep_line = if jump.approximate {
        Line::from(Span::styled(
            "≈ no exact match — closest by spelling",
            Style::default()
                .fg(theme.ui(Color::Rgb(0xe5, 0xc0, 0x7b)))
                .add_modifier(Modifier::ITALIC),
        ))
    } else {
        Line::from(Span::styled(
            "─".repeat(separator_rect.width as usize),
            Style::default().fg(theme.ui(Color::Rgb(0x3b, 0x42, 0x52))),
        ))
    };
    Widget::render(Paragraph::new(sep_line), separator_rect, buf);

    let list_rect = Rect {
        x: inner.x,
        y: inner.y + 2,
        width: inner.width,
        height: inner.height.saturating_sub(2),
    };
    jump.last_inner_height = list_rect.height;
    if list_rect.height == 0 {
        return;
    }

    if !jump.available && jump.query.trim().is_empty() {
        let style = Style::default().fg(theme.ui(Color::Rgb(0xe5, 0xc0, 0x7b)));
        let mut msg: Vec<Line<'static>> = Vec::new();
        if jump.add_folder {
            msg.push(Line::from(Span::styled(
                "Type a directory path (/path, ~/dir, ../other) and press Enter.",
                Style::default().fg(theme.ui(picker_colours::TEXT)),
            )));
            msg.push(Line::from(""));
        }
        msg.extend(
            unavailable_message(jump)
                .lines()
                .map(|line| Line::from(Span::styled(line.to_string(), style))),
        );
        // Wrapped, not clipped: the popup is as narrow as the Explorer
        // column (phone-width on Termux), and the install hint's tail is
        // the actionable part. Inset two cells so wrapped lines align.
        let text_rect = Rect {
            x: list_rect.x + 2,
            width: list_rect.width.saturating_sub(2),
            ..list_rect
        };
        Widget::render(
            Paragraph::new(msg).wrap(Wrap { trim: false }),
            text_rect,
            buf,
        );
        return;
    }

    let visible = list_rect.height as usize;
    let total = jump.results.len();
    if jump.selected >= jump.scroll + visible {
        jump.scroll = jump.selected + 1 - visible;
    }
    if jump.selected < jump.scroll {
        jump.scroll = jump.selected;
    }
    let end = (jump.scroll + visible).min(total);

    if let Some(rc) = jump
        .hook_offer
        .as_deref()
        .filter(|_| jump.hook_offer_shown())
    {
        let style = Style::default().fg(theme.ui(Color::Rgb(0xe5, 0xc0, 0x7b)));
        let msg: Vec<Line<'static>> = hook_offer_message(rc)
            .lines()
            .map(|line| Line::from(Span::styled(line.to_string(), style)))
            .collect();
        let text_rect = Rect {
            x: list_rect.x + 2,
            width: list_rect.width.saturating_sub(2),
            ..list_rect
        };
        Widget::render(
            Paragraph::new(msg).wrap(Wrap { trim: false }),
            text_rect,
            buf,
        );
        return;
    }
    if total == 0 {
        let empty = if jump.query.trim().is_empty() {
            Line::from(Span::styled(
                "  (no directories in the zoxide database yet)",
                Style::default().fg(theme.ui(picker_colours::DIM)),
            ))
        } else if looks_like_path(&jump.query) && jump.listing {
            Line::from(Span::styled(
                "  Listing\u{2026}",
                Style::default().fg(theme.ui(picker_colours::DIM)),
            ))
        } else if looks_like_path(&jump.query) {
            Line::from(Span::styled(
                format!("  No directory matching '{}'", jump.query.trim()),
                Style::default().fg(theme.ui(picker_colours::DIM)),
            ))
        } else if !jump.available {
            Line::from(Span::styled(
                format!(
                    "  No zoxide — type a path (/, ~/, ./, ../) instead of '{}'",
                    jump.query.trim()
                ),
                Style::default().fg(theme.ui(picker_colours::DIM)),
            ))
        } else {
            Line::from(Span::styled(
                format!("  No matches for '{}'", jump.query),
                Style::default().fg(theme.ui(picker_colours::DIM)),
            ))
        };
        Widget::render(Paragraph::new(empty), list_rect, buf);
        return;
    }

    let mut lines: Vec<Line<'static>> = Vec::with_capacity(end - jump.scroll);
    for (offset, path) in jump.results[jump.scroll..end].iter().enumerate() {
        let row_idx = jump.scroll + offset;
        let is_selected = row_idx == jump.selected;
        // A `surfaces` row carries only its ink; the band and bar follow.
        let row_style = match tones {
            Some(t) => Style::default().fg(if is_selected { t.strong() } else { t.text() }),
            None if is_selected => Style::default().bg(sel_bg).fg(theme.ui(Color::White)),
            None => Style::default().fg(theme.ui(picker_colours::TEXT)),
        };
        let prefix = if is_selected && tones.is_none() {
            "> "
        } else {
            "  "
        };
        let spans: Vec<Span<'static>> = vec![
            Span::styled(prefix.to_string(), row_style),
            Span::styled(display_path(path), row_style),
        ];
        lines.push(Line::from(spans));
    }
    Widget::render(Paragraph::new(lines), list_rect, buf);
    if let Some(t) = tones {
        crate::widgets::symbol_picker::paint_selected(
            buf,
            rect,
            list_rect,
            jump.selected,
            jump.scroll,
            t,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(rels: &[&str]) -> Vec<PathBuf> {
        rels.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn set_results_some_marks_available_and_resets_selection() {
        let mut j = ZoxideJump::new();
        j.set_results(Some(paths(&["/a", "/b", "/c"])));
        j.select_next();
        j.select_next();
        assert_eq!(j.selected_index(), 2);
        j.set_results(Some(paths(&["/x"])));
        assert!(j.available);
        assert_eq!(
            j.selected_index(),
            0,
            "new result list must reset selection"
        );
        assert_eq!(j.results.len(), 1);
    }

    #[test]
    fn approximate_flag_tracks_fallback_vs_strict_results() {
        let mut j = ZoxideJump::new();
        j.set_approximate_results(paths(&["/a/pr-split"]));
        assert!(
            j.approximate,
            "fallback results must mark the list approximate"
        );
        assert!(j.available);
        assert_eq!(j.selected_index(), 0);
        // A subsequent strict result must clear the approximate flag.
        j.set_results(Some(paths(&["/a/exact"])));
        assert!(
            !j.approximate,
            "a strict result must reset the approximate flag"
        );
    }

    fn missing(state: InstallState, termux: bool) -> ZoxideJump {
        let mut j = ZoxideJump::new();
        j.set_results(None);
        j.install_state = state;
        j.termux = termux;
        j
    }

    #[test]
    fn unavailable_message_reflects_install_state_and_platform() {
        assert!(
            unavailable_message(&missing(InstallState::Running, true))
                .to_lowercase()
                .contains("installing"),
            "while the installer runs, saying so is the truth"
        );
        assert!(
            unavailable_message(&missing(InstallState::Failed, true))
                .contains("pkg install zoxide"),
            "a failed install on Termux must hand the user the pkg command"
        );
        let failed_elsewhere = unavailable_message(&missing(InstallState::Failed, false));
        assert!(
            !failed_elsewhere.contains("pkg install"),
            "pkg is Termux-only; never suggest it on macOS/Linux"
        );
        assert!(
            failed_elsewhere.contains(if cfg!(target_os = "macos") {
                "brew install zoxide"
            } else {
                "apt install zoxide"
            }),
            "the non-Termux failed message must name this platform's install route"
        );
        for termux in [false, true] {
            for state in [InstallState::Idle, InstallState::Done] {
                assert!(
                    !unavailable_message(&missing(state, termux))
                        .to_lowercase()
                        .contains("installing"),
                    "must not claim an install is happening when none is running"
                );
            }
        }
    }

    /// #926: with zoxide missing and nothing asked yet, the popup asks before
    /// installing, and shows the source and the rc file it would edit.
    #[test]
    fn a_missing_zoxide_is_offered_with_the_exact_release_and_rc_file() {
        let mut j = missing(InstallState::Idle, false);
        j.rc_hint = Some(String::from("~/.bashrc"));
        let offer = unavailable_message(&j);
        if let Some(release) = crate::zoxide::install_offer(false) {
            assert!(offer.contains("Install it? [y/N]"), "asks first: {offer}");
            assert!(
                offer.contains(&release)
                    && offer.contains("SHA-256")
                    && offer.contains("~/.croft/bin/zoxide")
            );
        } else {
            assert!(!j.asks_yes_no());
            j.termux = true;
        }
        let offer = unavailable_message(&j);
        assert!(
            offer.contains("~/.bashrc") && offer.contains("croft zoxide (managed)"),
            "says which rc file gets the hook and how the block is marked: {offer}"
        );
        j.rc_hint = None;
        assert!(
            unavailable_message(&j).contains("No shell rc file is changed"),
            "an unsupported shell's rc is left alone, and the offer says so"
        );
        j.termux = true;
        assert!(unavailable_message(&j).contains("y runs: pkg install -y zoxide"));
    }

    /// #926: an installed zoxide with no hook is offered the hook only over
    /// an empty list with nothing typed, naming the rc and the block.
    #[test]
    fn an_unhooked_zoxide_is_offered_the_hook_over_an_empty_list() {
        let mut j = ZoxideJump::new();
        j.set_results(Some(Vec::new()));
        j.hook_offer = Some(String::from("~/.zshrc"));
        assert!(j.hook_offer_shown() && j.asks_yes_no());
        let offer = hook_offer_message("~/.zshrc");
        assert!(
            offer.contains("~/.zshrc") && offer.contains("[y/N]"),
            "{offer}"
        );
        assert!(offer.contains("croft zoxide (managed)"), "{offer}");
        j.push_char('p');
        assert!(!j.asks_yes_no(), "a typed query is a query");
        j.query.clear();
        j.set_results(Some(paths(&["/a"])));
        assert!(!j.hook_offer_shown(), "a list that has entries is shown");
    }

    #[test]
    fn a_failed_install_shows_its_reason_and_offers_a_retry() {
        let mut j = missing(InstallState::Failed, false);
        j.install_note = Some(String::from(
            "Error: zoxide has not yet been packaged for your architecture (x86_64-unknown-linux-musl)",
        ));
        let msg = unavailable_message(&j);
        assert!(
            msg.contains("zoxide install failed: Error: zoxide has not yet been packaged"),
            "the installer's own reason is shown, not just a log line: {msg}"
        );
        assert!(msg.contains("press y to try again"), "{msg}");
    }

    #[test]
    fn unavailable_message_tail_stays_visible_in_a_narrow_popup() {
        let mut j = missing(InstallState::Failed, true);
        let rect = Rect::new(0, 0, 30, 12);
        let mut buf = Buffer::empty(rect);
        render_zoxide_jump(&mut j, rect, &mut buf, crate::theme::Theme::default());
        let screen: String = (0..rect.height)
            .map(|y| {
                (0..rect.width)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            screen.contains("zoxide"),
            "message must render at all: {screen}"
        );
        assert!(
            screen.contains("again"),
            "the end of the message must wrap into view instead of being \
             truncated by the popup's right edge (phone-width Explorer): {screen}"
        );
    }

    #[test]
    fn set_results_none_marks_unavailable() {
        let mut j = ZoxideJump::new();
        j.set_results(None);
        assert!(
            !j.available,
            "None from query means the zoxide binary is missing"
        );
        assert!(j.results.is_empty());
        assert!(j.selected_path().is_none());
    }

    #[test]
    fn selected_path_tracks_navigation() {
        let mut j = ZoxideJump::new();
        j.set_results(Some(paths(&["/one", "/two", "/three"])));
        assert_eq!(j.selected_path(), Some(Path::new("/one")));
        j.select_next();
        assert_eq!(j.selected_path(), Some(Path::new("/two")));
        j.select_prev();
        assert_eq!(j.selected_path(), Some(Path::new("/one")));
    }

    #[test]
    fn select_next_caps_at_last_and_prev_caps_at_zero() {
        let mut j = ZoxideJump::new();
        j.set_results(Some(paths(&["/a", "/b"])));
        j.select_next();
        j.select_next();
        j.select_next();
        assert_eq!(j.selected_index(), 1, "select_next must not overshoot");
        j.select_prev();
        j.select_prev();
        j.select_prev();
        assert_eq!(j.selected_index(), 0, "select_prev must not underflow");
    }

    #[test]
    fn cursor_supports_mid_string_insert_and_delete() {
        let mut j = ZoxideJump::new();
        for c in "abc".chars() {
            j.push_char(c);
        }
        assert_eq!((j.query.as_str(), j.cursor), ("abc", 3));
        j.move_cursor_left();
        j.move_cursor_left();
        assert_eq!(j.cursor, 1);
        j.push_char('X');
        assert_eq!((j.query.as_str(), j.cursor), ("aXbc", 2));
        j.pop_char();
        assert_eq!((j.query.as_str(), j.cursor), ("abc", 1));
        j.delete_char();
        assert_eq!((j.query.as_str(), j.cursor), ("ac", 1));
        j.move_cursor_home();
        assert_eq!(j.cursor, 0);
        j.move_cursor_end();
        assert_eq!(j.cursor, 2);
        j.move_cursor_right();
        assert_eq!(
            j.cursor, 2,
            "cursor must not move past the end of the query"
        );
    }

    #[test]
    fn display_path_collapses_home_to_tilde() {
        // `collapse_home`, not `display_path`: taking the home directory as an
        // argument keeps this test off the process-global $HOME that every
        // other test in the binary reads concurrently.
        assert_eq!(
            collapse_home(Path::new("/Users/v/Documents/croft"), "/Users/v"),
            "~/Documents/croft"
        );
        assert_eq!(collapse_home(Path::new("/Users/v"), "/Users/v"), "~");
        assert_eq!(
            collapse_home(Path::new("/etc/hosts"), "/Users/v"),
            "/etc/hosts"
        );
        // A prefix that only looks like home must not be collapsed.
        assert_eq!(
            collapse_home(Path::new("/Users/vitali/x"), "/Users/v"),
            "/Users/vitali/x"
        );
        // No home at all leaves the path untouched.
        assert_eq!(collapse_home(Path::new("/Users/v"), ""), "/Users/v");
    }

    /// #949: filesystem path detection, expansion, directory completion,
    /// non-empty query suppression of `[y/N]`, and Add Folder popup title.
    #[test]
    fn filesystem_path_completion_and_add_folder_title_work_without_zoxide() {
        let tmp = tempfile::tempdir().unwrap();
        let webproj = tmp.path().join("webproj");
        let goproj = tmp.path().join("goproj");
        let goproj_old = tmp.path().join("goproj-old");
        let nested = goproj.join("nested");
        let hidden = tmp.path().join(".hidden");
        std::fs::create_dir_all(&webproj).unwrap();
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir_all(&goproj_old).unwrap();
        std::fs::create_dir_all(&hidden).unwrap();
        std::fs::write(tmp.path().join("gofile.txt"), "not a dir").unwrap();

        assert!(looks_like_path("/tmp/goproj"));
        assert!(looks_like_path("~/goproj"));
        assert!(looks_like_path("~"));
        assert!(looks_like_path("../goproj"));
        assert!(looks_like_path("./sub"));
        assert!(!looks_like_path("goproj"));
        assert!(!looks_like_path(""));

        let wanted = std::sync::atomic::AtomicBool::new(false);
        // Partial prefix completes matching sibling dirs and skips files/dotfiles.
        let prefix_query = format!("{}/go", tmp.path().display());
        let matches = complete_directory_paths(&prefix_query, &webproj, Some(tmp.path()), &wanted);
        assert_eq!(matches, vec![goproj.clone(), goproj_old.clone()]);

        // Exact dir sorts first even when sibling prefixes also match.
        let exact_query = goproj.display().to_string();
        let exact = complete_directory_paths(&exact_query, &webproj, Some(tmp.path()), &wanted);
        assert_eq!(exact.first(), Some(&goproj));

        // Relative `../` and `~/` expand against base and home respectively;
        // a `..` is the parent on disk, so the names come out resolved.
        let real = tmp.path().canonicalize().unwrap();
        let rel = complete_directory_paths("../gopr", &webproj, Some(tmp.path()), &wanted);
        assert_eq!(rel, vec![real.join("goproj"), real.join("goproj-old")]);
        let tilde = complete_directory_paths("~/goproj/", &webproj, Some(tmp.path()), &wanted);
        assert_eq!(tilde, vec![goproj.clone(), nested.clone()]);
        // A listing a newer query replaced gives up.
        let unwanted = std::sync::atomic::AtomicBool::new(true);
        assert!(
            complete_directory_paths("../gopr", &webproj, Some(tmp.path()), &unwanted).is_empty()
        );

        // Typing a path when zoxide is missing suppresses `[y/N]` and shows results.
        let mut j = missing(InstallState::Failed, false);
        j.add_folder = true;
        assert!(j.asks_yes_no(), "empty query still offers [y/N]");
        for c in exact_query.chars() {
            j.push_char(c);
        }
        assert!(
            !j.asks_yes_no(),
            "typing a path must not let 'y'/'n' trigger install or close"
        );
        j.set_path_results(exact);
        let rect = Rect::new(0, 0, 72, 10);
        let mut buf = Buffer::empty(rect);
        render_zoxide_jump(&mut j, rect, &mut buf, crate::theme::Theme::BLACK);
        let screen: String = (0..rect.height)
            .map(|y| {
                (0..rect.width)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            screen.contains("Add Folder to Workspace"),
            "add-folder mode should title the popup clearly: {screen}"
        );
        assert!(
            screen.contains("goproj"),
            "path completion results must render even without zoxide: {screen}"
        );
    }

    /// #949 review: a `..` after a symlink is the parent of where the link
    /// points, as the filesystem has it, not the folder holding the link:
    /// `/work/link/..` with `link` -> `/external/child` is `/external`.
    #[cfg(unix)]
    #[test]
    fn a_parent_segment_after_a_symlink_is_resolved_on_disk() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let work = root.join("work");
        let external = root.join("external");
        std::fs::create_dir_all(external.join("child")).unwrap();
        std::fs::create_dir_all(external.join("repo")).unwrap();
        std::fs::create_dir_all(work.join("repo")).unwrap();
        std::os::unix::fs::symlink(external.join("child"), work.join("link")).unwrap();
        let typed = |rest: &str| format!("{}/link/{rest}", work.display());

        assert_eq!(
            expand_path_query(&typed(".."), &root, None),
            Some(external.clone())
        );
        assert_eq!(
            expand_path_query(&typed("../repo"), &root, None),
            Some(external.join("repo"))
        );
        // Completing under it lists the real parent's folders.
        let wanted = std::sync::atomic::AtomicBool::new(false);
        assert_eq!(
            complete_directory_paths(&typed("../re"), &root, None, &wanted),
            vec![external.join("repo")]
        );
        // A part that is not there stays as typed, so it is not a folder.
        let missing = format!("{}/nope/../repo", work.display());
        let kept = expand_path_query(&missing, &root, None).unwrap();
        assert!(!kept.is_dir(), "{kept:?}");
        // Without a `..`, the path keeps its spelling.
        assert_eq!(
            expand_path_query(&typed("./"), &root, None),
            Some(work.join("link"))
        );
    }
}

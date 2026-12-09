//! VS Code "Go to Symbol in Workspace" (`#` in Quick Open, or the Command
//! Palette entry): a query box whose text is sent to every running language
//! server as a `workspace/symbol` request; the merged results list project
//! symbols across files. Selecting one opens its file at the definition.
//! Unlike the in-file symbol picker the matching happens server-side, so the
//! widget owns only the query, the latest result rows, and the selection;
//! the app re-queries on every keystroke and replaces the rows when the
//! newest reply lands.

use std::path::{Path, PathBuf};

use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph, Widget},
};

use crate::icons::for_outline_kind;
use crate::lsp::manager::WorkspaceSymbolItem;
use crate::widgets::file_finder::fuzzy_score;
use crate::widgets::picker_colours;
use crate::widgets::picker_query;

pub struct WorkspaceSymbolPicker {
    pub query: String,
    pub cursor: usize,
    /// The workspace root, for rendering result paths relative to it.
    pub root: PathBuf,
    pub results: Vec<WorkspaceSymbolItem>,
    pub selected: usize,
    pub scroll: usize,
    /// True while a request is in flight and no reply has landed yet.
    pub loading: bool,
    /// True when no running server supports `workspace/symbol`.
    pub unsupported: bool,
    pub last_inner_height: u16,
    /// The popup's screen rect from the last render, for click-outside-to-close.
    pub last_rect: Rect,
}

impl WorkspaceSymbolPicker {
    pub fn new(root: PathBuf, initial_query: &str) -> Self {
        Self {
            query: initial_query.to_string(),
            cursor: initial_query.chars().count(),
            root,
            results: Vec::new(),
            selected: 0,
            scroll: 0,
            loading: false,
            unsupported: false,
            last_inner_height: 0,
            last_rect: Rect::default(),
        }
    }

    /// Install the newest reply's rows, ranked against the active query (#1120)
    /// so exact, prefix, word-boundary, substring, and subsequence matches
    /// appear in relevance order regardless of the order language servers
    /// returned them, and non-matching rows are dropped. Every reply answers a
    /// different query (stale ones are dropped upstream), so the selection
    /// restarts at the top: keeping row 5 of the previous set would hand Enter
    /// a symbol the user never picked.
    pub fn set_results(&mut self, results: Vec<WorkspaceSymbolItem>) {
        self.results = rank_workspace_symbols(&self.query, results);
        self.loading = false;
        self.selected = 0;
        self.scroll = 0;
    }

    /// The selected row's jump target.
    pub fn selected_item(&self) -> Option<&WorkspaceSymbolItem> {
        self.results.get(self.selected)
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
        if !self.results.is_empty() && self.selected + 1 < self.results.len() {
            self.selected += 1;
        }
    }

    pub fn select_prev(&mut self) {
        self.selected = self.selected.saturating_sub(1);
    }

    /// The result index at screen row `y`, if `y` lands on a visible row.
    /// The list body starts three rows below `last_rect.y` (top border, the
    /// query prompt, then the separator) and runs `last_inner_height` rows,
    /// so this stays in lock-step with [`render_workspace_symbols`]. Used to
    /// map a mouse click to a result row.
    pub fn row_index_at(&self, y: u16) -> Option<usize> {
        let list_top = self.last_rect.y.saturating_add(3);
        if y < list_top || y - list_top >= self.last_inner_height {
            return None;
        }
        let idx = self.scroll + (y - list_top) as usize;
        (idx < self.results.len()).then_some(idx)
    }
}

/// Match quality tier for [`rank_workspace_symbols`] (#1120), ordered from
/// weakest to strongest so `Ord` puts better matches higher.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum SymbolTier {
    /// Fuzzy/substring match against `"<container>.<name>"` when `name` alone
    /// did not match (e.g. `#Session.get`).
    Qualified,
    /// Ordered fuzzy subsequence match on `name` (e.g. `digest_auth_algo` for `get`).
    Subsequence,
    /// Contiguous substring match inside `name` not starting on a word boundary
    /// (e.g. `target` for `get`).
    Substring,
    /// Contiguous substring match starting on a separator (`_`, `-`, `.`, `:`,
    /// `/`, space) or camelCase boundary (e.g. `test_get_x` or `httpGet`).
    WordBoundary,
    /// Prefix match on `name` (e.g. `get_adapter` for `get`).
    Prefix,
    /// Exact case-insensitive match on `name` (e.g. `GET` for `get`).
    ExactCaseFold,
    /// Exact case-sensitive match on `name` (e.g. `get` for `get`).
    Exact,
}

/// Whether byte offset `byte_idx` in `original` begins on a word or camelCase
/// boundary (`_`, `-`, `.`, `:`, `/`, whitespace, or lowercase→uppercase).
fn is_symbol_boundary(original: &str, byte_idx: usize) -> bool {
    if byte_idx == 0 {
        return true;
    }
    let Some(prev) = original[..byte_idx].chars().next_back() else {
        return true;
    };
    if matches!(prev, '_' | '-' | '.' | ':' | '/' | ' ') {
        return true;
    }
    let Some(curr) = original[byte_idx..].chars().next() else {
        return false;
    };
    prev.is_lowercase() && curr.is_uppercase()
}

/// Find whether `needle_lower` appears as a contiguous substring in
/// `name_lower`, returning `Some((at_boundary, exact_case, match_char_pos))`
/// preferring a word/camelCase-boundary hit over a mid-word hit.
fn find_substring_hit(
    original: &str,
    name_lower: &str,
    query: &str,
    needle_lower: &str,
) -> Option<(bool, bool, usize)> {
    // Map lowercase match byte offset back to char index so boundary/case
    // checks stay UTF-8 safe even when `to_lowercase()` changes byte widths.
    let orig_chars: Vec<(usize, char)> = original.char_indices().collect();
    let lower_chars: Vec<char> = name_lower.chars().collect();
    let needle_chars: Vec<char> = needle_lower.chars().collect();
    let query_chars: Vec<char> = query.chars().collect();
    if needle_chars.is_empty() || needle_chars.len() > lower_chars.len() {
        return None;
    }
    let mut best: Option<(bool, bool, usize)> = None;
    let same_len = orig_chars.len() == lower_chars.len();
    for start in 0..=lower_chars.len() - needle_chars.len() {
        if lower_chars[start..start + needle_chars.len()] != needle_chars[..] {
            continue;
        }
        let at_boundary = if same_len {
            is_symbol_boundary(original, orig_chars[start].0)
        } else {
            start == 0 || matches!(lower_chars[start - 1], '_' | '-' | '.' | ':' | '/' | ' ')
        };
        let exact_case = same_len
            && query_chars.len() == needle_chars.len()
            && orig_chars[start..start + needle_chars.len()]
                .iter()
                .zip(query_chars.iter())
                .all(|((_, a), b)| a == b);
        let cand = (at_boundary, exact_case, start);
        let better = match best {
            None => true,
            Some((b_bnd, b_case, b_pos)) => {
                (at_boundary, exact_case, std::cmp::Reverse(start))
                    > (b_bnd, b_case, std::cmp::Reverse(b_pos))
            }
        };
        if better {
            best = Some(cand);
        }
    }
    best
}

/// Score one workspace symbol against `query` (`needle` already lower-cased),
/// returning `None` when the symbol does not match at all (#1120).
fn score_workspace_symbol(
    query: &str,
    needle: &str,
    item: &WorkspaceSymbolItem,
) -> Option<(SymbolTier, i32, std::cmp::Reverse<usize>)> {
    let name_lower = item.name.to_lowercase();
    let name_len = item.name.chars().count();
    if item.name == query {
        return Some((SymbolTier::Exact, 0, std::cmp::Reverse(name_len)));
    }
    if name_lower == needle {
        return Some((SymbolTier::ExactCaseFold, 0, std::cmp::Reverse(name_len)));
    }
    if name_lower.starts_with(needle) {
        let case_bonus = if item.name.starts_with(query) { 1 } else { 0 };
        return Some((SymbolTier::Prefix, case_bonus, std::cmp::Reverse(name_len)));
    }
    if let Some((at_boundary, exact_case, pos)) =
        find_substring_hit(&item.name, &name_lower, query, needle)
    {
        let tier = if at_boundary {
            SymbolTier::WordBoundary
        } else {
            SymbolTier::Substring
        };
        let bonus = if exact_case { 100 } else { 0 } - (pos as i32).min(99);
        return Some((tier, bonus, std::cmp::Reverse(name_len)));
    }
    if let Some(score) = fuzzy_score(needle, &name_lower, 0) {
        return Some((SymbolTier::Subsequence, score, std::cmp::Reverse(name_len)));
    }
    if let Some(container) = item.container.as_deref().filter(|c| !c.is_empty()) {
        let qualified = format!("{container}.{}", item.name);
        let q_lower = qualified.to_lowercase();
        let name_start = container.to_lowercase().len() + 1;
        if let Some(score) = fuzzy_score(needle, &q_lower, name_start) {
            return Some((SymbolTier::Qualified, score, std::cmp::Reverse(name_len)));
        }
        if needle.contains(' ') {
            let spaced = format!("{container} {}", item.name).to_lowercase();
            if let Some(score) = fuzzy_score(needle, &spaced, name_start) {
                return Some((SymbolTier::Qualified, score, std::cmp::Reverse(name_len)));
            }
        }
    }
    None
}

type ScoredSymbol = (
    (SymbolTier, i32, std::cmp::Reverse<usize>),
    usize,
    WorkspaceSymbolItem,
);

/// Filter and rank workspace symbol results against `query` (#1120): exact
/// matches first, then prefixes, word-boundary substrings, inner substrings,
/// fuzzy subsequences, and qualified `container.name` matches; ties keep
/// original server order. Empty queries pass through untouched.
pub(crate) fn rank_workspace_symbols(
    query: &str,
    results: Vec<WorkspaceSymbolItem>,
) -> Vec<WorkspaceSymbolItem> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return results;
    }
    let needle = trimmed.to_lowercase();
    let mut scored: Vec<ScoredSymbol> = results
        .into_iter()
        .enumerate()
        .filter_map(|(idx, item)| {
            let score = score_workspace_symbol(trimmed, &needle, &item)?;
            Some((score, idx, item))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    scored.into_iter().map(|(_, _, item)| item).collect()
}

/// A result path shown workspace-relative when possible, absolute otherwise.
fn display_path(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .display()
        .to_string()
}

pub fn render_workspace_symbols(
    picker: &mut WorkspaceSymbolPicker,
    area: Rect,
    buf: &mut Buffer,
    theme: crate::theme::Theme,
    center: bool,
) {
    let width = area.width.saturating_mul(7) / 10;
    let width = width.clamp(40, 110).min(area.width);
    let height = area.height.saturating_mul(6) / 10;
    let height = height.max(10).min(area.height);
    let x = area.x + (area.width.saturating_sub(width)) / 2;
    let y = if center {
        area.y + (area.height.saturating_sub(height)) / 2
    } else {
        area.y + (area.height.saturating_sub(height)) / 4
    };
    let rect = Rect {
        x,
        y,
        width,
        height,
    };

    picker.last_rect = rect;
    Widget::render(Clear, rect, buf);
    let title = Span::styled(
        " Go to Symbol in Workspace — Esc to close, ↑/↓ to navigate, Enter to go, Alt+Enter to open as its own tab ",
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
    if theme.framed_overlays() {
        crate::widgets::surface::paint_overlay_frame(buf, rect, theme);
        buf.set_span(rect.x + 1, rect.y, &title, title.width() as u16);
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
    let cursor = picker.cursor.min(picker.query.chars().count());
    let before: String = picker.query.chars().take(cursor).collect();
    let at: String = picker.query.chars().skip(cursor).take(1).collect();
    let after: String = picker.query.chars().skip(cursor + 1).collect();
    let caret_glyph = if at.is_empty() { String::from(" ") } else { at };
    let prompt_line = Line::from(vec![
        Span::styled("# ", Style::default().fg(theme.ui(picker_colours::PROMPT))),
        Span::styled(before, query_style),
        Span::styled(caret_glyph, caret_style),
        Span::styled(after, query_style),
    ]);
    Widget::render(
        Paragraph::new(prompt_line),
        Rect {
            x: inner.x,
            y: inner.y,
            width: inner.width,
            height: 1,
        },
        buf,
    );

    let sep_line = Line::from(Span::styled(
        "─".repeat(inner.width as usize),
        Style::default().fg(theme.ui(Color::Rgb(0x3b, 0x42, 0x52))),
    ));
    Widget::render(
        Paragraph::new(sep_line),
        Rect {
            x: inner.x,
            y: inner.y + 1,
            width: inner.width,
            height: 1,
        },
        buf,
    );

    let list_rect = Rect {
        x: inner.x,
        y: inner.y + 2,
        width: inner.width,
        height: inner.height.saturating_sub(2),
    };
    picker.last_inner_height = list_rect.height;
    if list_rect.height == 0 {
        return;
    }

    let visible = list_rect.height as usize;
    let total = picker.results.len();
    if picker.selected >= picker.scroll + visible {
        picker.scroll = picker.selected + 1 - visible;
    }
    if picker.selected < picker.scroll {
        picker.scroll = picker.selected;
    }
    let end = (picker.scroll + visible).min(total);

    if total == 0 {
        let msg = if picker.unsupported {
            "  No running language server supports workspace symbols"
        } else if picker.loading {
            "  Searching workspace symbols"
        } else if picker.query.trim().is_empty() {
            "  Type to search every symbol in the workspace"
        } else {
            "  No symbols match"
        };
        Widget::render(
            Paragraph::new(Line::from(Span::styled(
                msg.to_string(),
                Style::default().fg(theme.ui(picker_colours::DIM)),
            ))),
            list_rect,
            buf,
        );
        return;
    }

    let mut lines: Vec<Line<'static>> = Vec::with_capacity(end - picker.scroll);
    for (offset, item) in picker.results[picker.scroll..end].iter().enumerate() {
        let row_idx = picker.scroll + offset;
        let is_selected = row_idx == picker.selected;
        let icon = for_outline_kind(item.kind);
        let (row_style, detail_style, icon_style) = match tones {
            // The band and bar are painted after the rows.
            Some(t) => (
                Style::default().fg(if is_selected { t.strong() } else { t.text() }),
                Style::default().fg(t.muted()),
                Style::default().fg(theme.icon_fg(icon.color)),
            ),
            None if is_selected => (
                Style::default().bg(sel_bg).fg(theme.ui(Color::White)),
                Style::default()
                    .bg(sel_bg)
                    .fg(theme.ui(picker_colours::DETAIL_BRIGHT)),
                Style::default().bg(sel_bg).fg(theme.icon_fg(icon.color)),
            ),
            None => (
                Style::default().fg(theme.ui(picker_colours::TEXT)),
                Style::default().fg(theme.ui(picker_colours::DETAIL)),
                Style::default().fg(theme.icon_fg(icon.color)),
            ),
        };
        let prefix = if is_selected && tones.is_none() {
            "> "
        } else {
            "  "
        };
        // Right-align the workspace-relative path + line, like the in-file
        // picker right-aligns the line number.
        let path_label = format!(
            "{}:{} ",
            display_path(&picker.root, &item.path),
            item.line + 1
        );
        let name = match &item.container {
            Some(c) if !c.is_empty() => format!("{} — {c}", item.name),
            _ => item.name.clone(),
        };
        let used = prefix.chars().count() + 2 + name.chars().count() + path_label.chars().count();
        let pad = (list_rect.width as usize).saturating_sub(used).max(1);
        lines.push(Line::from(vec![
            Span::styled(prefix.to_string(), row_style),
            Span::styled(format!("{} ", icon.glyph), icon_style),
            Span::styled(name, row_style),
            Span::styled(" ".repeat(pad), row_style),
            Span::styled(path_label, detail_style),
        ]));
    }
    Widget::render(Paragraph::new(lines), list_rect, buf);
    if let Some(t) = tones {
        crate::widgets::symbol_picker::paint_selected(
            buf,
            rect,
            list_rect,
            picker.selected,
            picker.scroll,
            t,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lsp::manager::OutlineKind;

    fn item(name: &str, path: &str) -> WorkspaceSymbolItem {
        WorkspaceSymbolItem {
            name: name.to_string(),
            kind: OutlineKind::Function,
            path: PathBuf::from(path),
            line: 3,
            character: 0,
            container: None,
        }
    }

    #[test]
    fn a_new_result_set_resets_the_selection_to_the_top() {
        // Arrow to row 5, type another character: the reply is a different
        // result set, and Enter must not land on row 5 of it.
        let mut p = WorkspaceSymbolPicker::new(PathBuf::from("/w"), "");
        p.set_results((0..10).map(|i| item(&format!("a{i}"), "a.rs")).collect());
        p.selected = 5;
        p.set_results((0..10).map(|i| item(&format!("b{i}"), "b.rs")).collect());
        assert_eq!(p.selected, 0, "a fresh reply starts at the top");
    }

    #[test]
    fn set_results_clamps_a_stale_selection() {
        let mut p = WorkspaceSymbolPicker::new(PathBuf::from("/w"), "");
        p.set_results(vec![item("a", "/w/a.rs"), item("b", "/w/b.rs")]);
        p.selected = 1;
        p.set_results(vec![item("a", "/w/a.rs")]);
        assert_eq!(p.selected, 0, "selection clamps to the shrunk result set");
        assert_eq!(p.selected_item().unwrap().name, "a");
    }

    #[test]
    fn display_path_is_workspace_relative() {
        assert_eq!(
            display_path(Path::new("/w"), Path::new("/w/src/main.rs")),
            "src/main.rs"
        );
        assert_eq!(
            display_path(Path::new("/w"), Path::new("/elsewhere/x.rs")),
            "/elsewhere/x.rs",
            "paths outside the root stay absolute"
        );
    }

    /// #1120: Go to Symbol in Workspace ranks exact, prefix, word-boundary,
    /// substring, and subsequence matches in relevance order regardless of the
    /// order language servers returned them, drops non-matching rows, and
    /// supports qualified `Container.member` queries.
    #[test]
    fn workspace_symbols_rank_exact_prefix_boundary_and_subsequence() {
        let mut p = WorkspaceSymbolPicker::new(PathBuf::from("/w"), "get");
        let mut session_get = item("get", "/w/src/requests/sessions.py");
        session_get.container = Some(String::from("Session"));
        p.set_results(vec![
            item("unrelated_fn", "/w/src/other.py"),
            item("digest_auth_algo", "/w/src/auth.py"),
            item("target", "/w/src/utils.py"),
            item("test_get_x", "/w/tests/test_requests.py"),
            item("get_adapter", "/w/src/sessions.py"),
            session_get,
        ]);
        let names: Vec<&str> = p.results.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "get",
                "get_adapter",
                "test_get_x",
                "target",
                "digest_auth_algo"
            ],
            "exact > prefix > word-boundary > substring > subsequence; unrelated dropped"
        );

        // Qualified `Container.member` query still matches via container + name.
        let mut q = WorkspaceSymbolPicker::new(PathBuf::from("/w"), "Session.get");
        let mut s_get = item("get", "/w/src/sessions.py");
        s_get.container = Some(String::from("Session"));
        let mut other_get = item("get", "/w/src/api.py");
        other_get.container = Some(String::from("Api"));
        q.set_results(vec![other_get, s_get]);
        assert_eq!(q.results.len(), 1);
        assert_eq!(q.results[0].container.as_deref(), Some("Session"));
    }
}

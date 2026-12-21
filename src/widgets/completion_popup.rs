use std::path::PathBuf;

use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, List, ListItem, ListState, StatefulWidget, Widget},
};

use crate::lsp::CompletionItem;
use crate::widgets::{popup_docs, surface};

const MAX_VISIBLE_ITEMS: usize = 10;
const MIN_WIDTH: u16 = 24;
const MAX_WIDTH: u16 = 60;
/// The details pane beside the list (#1527): narrower than this it is not
/// worth drawing, and wider reads as a page rather than a note.
const DETAILS_MIN_WIDTH: u16 = 24;
const DETAILS_MAX_WIDTH: u16 = 60;
/// Rows of text the details pane shows before it cuts the documentation.
const DETAILS_MAX_LINES: u16 = 12;

/// Display width of `s` in cells.
fn cells(s: &str) -> u16 {
    unicode_width::UnicodeWidthStr::width(s).min(u16::MAX as usize) as u16
}

/// `s` cut to `max` cells, ending in `…` when anything was cut.
fn fit(s: &str, max: u16) -> String {
    if cells(s) <= max {
        return s.to_string();
    }
    let mut out = String::new();
    let mut used = 0u16;
    for c in s.chars() {
        let w = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0) as u16;
        if used + w + 1 > max {
            break;
        }
        out.push(c);
        used += w;
    }
    out.push('…');
    out
}

/// Only parse the selected item. A list can contain thousands of items.
struct Details {
    item: usize,
    theme: crate::theme::Theme,
    rows: Vec<popup_docs::Row>,
}

pub struct CompletionPopup {
    pub items: Vec<CompletionItem>,
    pub prefix: String,
    pub selected: usize,
    /// Compute ranking only when a list arrives or the typed word changes.
    visible: Vec<usize>,
    pub anchor: (u16, u16),
    pub path: PathBuf,
    pub request_id: u64,
    /// Black theme: gradient border + muted dark-teal selection instead of the
    /// legacy bright-blue. Set by the app before render from `popup_gradient`.
    pub theme: crate::theme::Theme,
    docs: std::cell::RefCell<Option<Details>>,
}

impl CompletionPopup {
    pub fn new(
        items: Vec<CompletionItem>,
        prefix: String,
        anchor: (u16, u16),
        path: PathBuf,
        request_id: u64,
    ) -> Self {
        let mut popup = Self {
            items,
            prefix,
            visible: Vec::new(),
            selected: 0,
            anchor,
            path,
            request_id,
            theme: crate::theme::Theme::default(),
            docs: Default::default(),
        };
        popup.refilter();
        popup
    }

    pub fn set_prefix(&mut self, prefix: String) {
        self.prefix = prefix;
        self.refilter();
    }

    fn refilter(&mut self) {
        let mut matches: Vec<_> = self
            .items
            .iter()
            .enumerate()
            .filter_map(|(i, item)| {
                let text = filter_haystack(item, &self.prefix);
                let score = match_score(text, &self.prefix, |_| {})?;
                // rust-analyzer gives trim() and trim_matches(…) the same
                // sortText in varying order. On a tie prefer less to type.
                let sort = item.sort_text.as_deref().map(|key| {
                    (
                        key,
                        if self.prefix.is_empty() {
                            0
                        } else {
                            text.chars().count()
                        },
                    )
                });
                Some((item.deprecated, score, sort.is_none(), sort, i))
            })
            .collect();
        // Original index is the last tie-break, including for local words
        // which already arrive in proximity order.
        matches.sort_unstable();
        self.visible.clear();
        self.visible
            .extend(matches.into_iter().map(|(_, _, _, _, i)| i));
        self.selected = self
            .visible
            .iter()
            .position(|&i| self.items[i].preselect && !self.items[i].deprecated)
            .unwrap_or(0);
    }

    pub fn visible_indices(&self) -> &[usize] {
        &self.visible
    }

    pub fn visible_is_empty(&self) -> bool {
        self.visible.is_empty()
    }

    pub fn move_up(&mut self) {
        let visible = self.visible_indices();
        if visible.is_empty() {
            return;
        }
        if self.selected == 0 {
            self.selected = visible.len() - 1;
        } else {
            self.selected -= 1;
        }
    }

    pub fn move_down(&mut self) {
        let visible = self.visible_indices();
        if visible.is_empty() {
            return;
        }
        self.selected = (self.selected + 1) % visible.len();
    }

    pub fn selected_item(&self) -> Option<&CompletionItem> {
        let visible = self.visible_indices();
        visible.get(self.selected).and_then(|&i| self.items.get(i))
    }

    /// Full insertion text for the selected item. The caller is expected
    /// to first backspace `prefix.chars().count()` chars from the editor
    /// so that an already-typed prefix is replaced (handles the typo case
    /// `calX` -> `calc_n_gram` correctly, where simply appending would
    /// leave the X behind).
    pub fn selected_label(&self) -> Option<String> {
        // The edit's text first: when an item has a `textEdit`, LSP says
        // `insertText` is ignored (rust-analyzer sends a snippet only there,
        // and the label alone dropped its `($0)`).
        self.selected_item().map(|item| {
            item.text_edit
                .as_ref()
                .map(|e| e.new_text.clone())
                .or_else(|| item.insert_text.clone())
                .unwrap_or_else(|| item.label.clone())
        })
    }

    /// Whether the selected item's insertion text is a snippet body (tab stops)
    /// the caller must expand rather than insert verbatim.
    pub fn selected_is_snippet(&self) -> bool {
        self.selected_item().is_some_and(|item| item.is_snippet)
    }

    pub fn area_for(&self, viewport: Rect) -> Rect {
        let visible = self.visible_indices();
        let count = visible.len().clamp(1, MAX_VISIBLE_ITEMS);
        // Each row is its label and its detail (#1527): sized from the
        // labels alone, every signature was cut at the border.
        let max_row = visible
            .iter()
            .map(|&i| {
                let item = &self.items[i];
                let detail = item
                    .detail
                    .as_deref()
                    .map_or(0, |d| cells(d).saturating_add(2));
                cells(&item.label).saturating_add(detail)
            })
            .max()
            .unwrap_or(MIN_WIDTH);
        let width = max_row.saturating_add(6).clamp(MIN_WIDTH, MAX_WIDTH);
        let height = (count as u16).saturating_add(2);
        let (cx, cy) = self.anchor;
        let mut x = cx;
        let mut y = cy.saturating_add(1);
        if x.saturating_add(width) > viewport.right() {
            x = viewport.right().saturating_sub(width);
        }
        // Floor at the pane's own edges (#42): a popup wider than the pane
        // was pushed left past `viewport.x` and painted over the Explorer —
        // the trailing width clamp cannot repair an x already left of the
        // pane. Same floors the hover and signature-help popups carry.
        if x < viewport.x {
            x = viewport.x;
        }
        if y.saturating_add(height) > viewport.bottom() {
            y = cy.saturating_sub(height);
        }
        if y < viewport.y {
            y = viewport.y;
        }
        Rect {
            x,
            y,
            width: width.min(viewport.width.saturating_sub(x.saturating_sub(viewport.x))),
            height: height.min(viewport.height.saturating_sub(y.saturating_sub(viewport.y))),
        }
    }
}

impl CompletionPopup {
    /// What the details pane says about the selected item (#1527): its
    /// full detail (the signature a row may have cut), then its
    /// documentation. Empty when the item carries neither.
    fn details_lines(&self, inner_w: u16) -> Vec<Line<'static>> {
        let Some(&index) = self.visible_indices().get(self.selected) else {
            return Vec::new();
        };
        let item = &self.items[index];
        let mut cache = self.docs.borrow_mut();
        if let Some(c) = cache.as_ref()
            && c.item == index
            && c.theme == self.theme
        {
            return c.rows.iter().map(|r| r.line(self.theme, inner_w)).collect();
        }
        let mut rows = Vec::new();
        if let Some(detail) = item.detail.as_deref().map(str::trim)
            && !detail.is_empty()
        {
            let style = match crate::theme::tones(self.theme) {
                Some(t) => Style::default().fg(t.strong()),
                None => Style::default()
                    .fg(self.theme.ui(Color::Rgb(0xd0, 0xd6, 0xe0)))
                    .add_modifier(Modifier::BOLD),
            };
            rows.push(popup_docs::Row::Body(Line::styled(
                detail.to_string(),
                style,
            )));
        }
        if let Some(doc) = &item.documentation {
            let body = popup_docs::parse(doc, self.theme, None);
            if !rows.is_empty() && !body.is_empty() {
                rows.push(popup_docs::Row::Rule);
            }
            rows.extend(body);
        }
        let lines = rows.iter().map(|r| r.line(self.theme, inner_w)).collect();
        *cache = Some(Details {
            item: index,
            theme: self.theme,
            rows,
        });
        lines
    }

    /// Where the details pane goes beside the list drawn at `list`, as VS
    /// Code places it (#1527): to the right, else to the left, else below
    /// or above the list; `None` when the selected item has nothing to show
    /// or there is no room.
    pub fn details_area_for(&self, list: Rect, viewport: Rect) -> Option<Rect> {
        let lines = self.details_lines(1);
        if lines.is_empty() || list.width == 0 {
            return None;
        }
        let content =
            u16::try_from(lines.iter().map(Line::width).max().unwrap_or(0)).unwrap_or(u16::MAX);
        let want = content
            .saturating_add(2)
            .clamp(DETAILS_MIN_WIDTH, DETAILS_MAX_WIDTH);
        let rows_at = |width: u16| -> u16 {
            let inner = width.saturating_sub(2).max(1);
            let rows = ratatui::widgets::Paragraph::new(lines.clone())
                .wrap(ratatui::widgets::Wrap { trim: false })
                .line_count(inner);
            let rows = u16::try_from(rows).unwrap_or(u16::MAX);
            rows.clamp(1, DETAILS_MAX_LINES).saturating_add(2)
        };
        let right_room = viewport.right().saturating_sub(list.right());
        let left_room = list.x.saturating_sub(viewport.x);
        let side = if right_room >= DETAILS_MIN_WIDTH {
            Some((list.right(), want.min(right_room)))
        } else if left_room >= DETAILS_MIN_WIDTH {
            let w = want.min(left_room);
            Some((list.x - w, w))
        } else {
            None
        };
        if let Some((x, width)) = side {
            let height = rows_at(width);
            // Level with the list, growing away from the caret's line.
            return Some(if list.y > self.anchor.1 {
                Rect {
                    x,
                    y: list.y,
                    width,
                    height: height.min(viewport.bottom().saturating_sub(list.y)),
                }
            } else {
                let y = list.bottom().saturating_sub(height).max(viewport.y);
                Rect {
                    x,
                    y,
                    width,
                    height: list.bottom() - y,
                }
            });
        }
        // No room at either side: on the far side of the list from the
        // caret, so the line being typed stays in view.
        let width = want.min(viewport.width);
        let x = list
            .x
            .min(viewport.right().saturating_sub(width))
            .max(viewport.x);
        let height = rows_at(width);
        if list.y > self.anchor.1 {
            let below = viewport.bottom().saturating_sub(list.bottom());
            (below >= 3).then(|| Rect {
                x,
                y: list.bottom(),
                width,
                height: height.min(below),
            })
        } else {
            let above = list.y.saturating_sub(viewport.y);
            let h = height.min(above);
            (above >= 3).then(|| Rect {
                x,
                y: list.y - h,
                width,
                height: h,
            })
        }
    }

    /// The details pane, for rendering at [`Self::details_area_for`].
    pub fn details(&self) -> CompletionDetails<'_> {
        CompletionDetails {
            popup: self,
            list: Rect::default(),
        }
    }
}

/// The selected completion's details pane (#1527).
pub struct CompletionDetails<'a> {
    popup: &'a CompletionPopup,
    /// Where the list it describes was drawn, when the caller says
    /// ([`CompletionDetails::beside`]), so a pane stacked just above the
    /// list keeps its shadow off the list's edge.
    list: Rect,
}

impl CompletionDetails<'_> {
    /// The pane for a list drawn at `list`.
    pub fn beside(self, list: Rect) -> Self {
        Self { list, ..self }
    }

    /// The row a `surfaces` card's shadow must leave alone: the list's top
    /// edge when the pane sits right on top of it, else the caret's line,
    /// which a pane level with a list above the caret would otherwise dim.
    fn spare_row(&self, area: Rect) -> u16 {
        let over_list = self.list.width > 0
            && area.bottom() == self.list.y
            && area.x < self.list.right()
            && self.list.x < area.right();
        if over_list {
            self.list.y
        } else {
            self.popup.anchor.1
        }
    }
}

impl Widget for CompletionDetails<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let theme = self.popup.theme;
        let tones = crate::theme::tones(theme);
        let lines = self.popup.details_lines(area.width.saturating_sub(2));
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(theme.ui(Color::Rgb(0x4e, 0x9a, 0xff))))
            .style(Style::default().bg(theme.ui(Color::Rgb(0x1e, 0x21, 0x2a))));
        Widget::render(Clear, area, buf);
        ratatui::widgets::Paragraph::new(lines)
            .block(block)
            .wrap(ratatui::widgets::Wrap { trim: false })
            .render(area, buf);
        if tones.is_some() {
            // Quiet like the list it describes: neither takes the caret
            // from the editor, so neither wears the accent lip.
            surface::paint_anchored_frame(buf, area, theme, self.spare_row(area), true);
        } else if theme.framed_overlays() {
            surface::paint_overlay_frame(buf, area, theme);
        }
    }
}

/// The ink of a completion kind's glyph on a `surfaces` theme, from the
/// syntax palette role the kind is drawn in, so a row's glyph matches how
/// the same name looks in the code: callables as functions, types as types,
/// modules and keywords as keywords, constants as constants, values in the
/// plain foreground, and the rest (snippets, files, words) muted.
fn kind_ink(kind: Option<lsp_types::CompletionItemKind>, theme: crate::theme::Theme) -> Color {
    use lsp_types::CompletionItemKind as K;
    let syn = theme.syntax();
    let rgb = match kind {
        Some(K::FUNCTION) | Some(K::METHOD) | Some(K::CONSTRUCTOR) => syn.function,
        Some(K::CLASS)
        | Some(K::STRUCT)
        | Some(K::INTERFACE)
        | Some(K::ENUM)
        | Some(K::ENUM_MEMBER)
        | Some(K::TYPE_PARAMETER) => syn.type_,
        Some(K::MODULE) | Some(K::KEYWORD) => syn.keyword,
        Some(K::CONSTANT) => syn.constant,
        Some(K::VARIABLE) | Some(K::FIELD) | Some(K::PROPERTY) => syn.fg,
        _ => return crate::theme::tones(theme).map_or(Color::Reset, |t| t.muted()),
    };
    crate::gradient::rgb_color(rgb)
}

/// Emphasise matching letters at their actual positions. A match on a
/// distinct filter text may have no corresponding letters in the label.
fn label_spans(
    label: &str,
    prefix: &str,
    ink: Color,
    t: crate::theme::Tones,
) -> Vec<Span<'static>> {
    let mut matched = Vec::new();
    let normal = Style::default().fg(ink);
    if prefix.is_empty() || match_score(label, prefix, |at| matched.push(at)).is_none() {
        return vec![Span::styled(label.to_string(), normal)];
    }
    let accent = Style::default().fg(t.accent()).add_modifier(Modifier::BOLD);
    let mut spans = Vec::new();
    let mut start = 0;
    let mut end = 0;
    for at in matched {
        if at > end {
            if start < end {
                spans.push(Span::styled(label[start..end].to_string(), accent));
            }
            spans.push(Span::styled(label[end..at].to_string(), normal));
            start = at;
        }
        end = at + label[at..].chars().next().unwrap().len_utf8();
    }
    spans.push(Span::styled(label[start..end].to_string(), accent));
    if end < label.len() {
        spans.push(Span::styled(label[end..].to_string(), normal));
    }
    spans
}

impl Widget for &CompletionPopup {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let visible = self.visible_indices();
        let tones = crate::theme::tones(self.theme);
        // A server can return thousands of rows. Materialise the slice
        // the list actually shows, keeping the chosen item in view.
        let shown = usize::from(area.height.saturating_sub(2));
        let start = self.selected.saturating_add(1).saturating_sub(shown);
        // Inside the borders, after the kind glyph: what a row has for its
        // label and detail.
        let row_room = area.width.saturating_sub(2 + 3);
        let items: Vec<ListItem> = visible
            .iter()
            .enumerate()
            .skip(start)
            .take(shown)
            .map(|(row, &i)| {
                let item = &self.items[i];
                let kind_glyph = kind_glyph(item.kind);
                let mut spans = match tones {
                    Some(t) => {
                        let ink = if row == self.selected {
                            t.strong()
                        } else {
                            t.text()
                        };
                        let mut s = vec![Span::styled(
                            format!(" {kind_glyph} "),
                            Style::default().fg(kind_ink(item.kind, self.theme)),
                        )];
                        s.extend(label_spans(&item.label, &self.prefix, ink, t));
                        s
                    }
                    None => vec![
                        Span::styled(
                            format!(" {kind_glyph} "),
                            Style::default().fg(self.theme.ui(Color::Rgb(0x6c, 0x88, 0xb0))),
                        ),
                        Span::raw(item.label.clone()),
                    ],
                };
                if item.deprecated {
                    for span in spans.iter_mut().skip(1) {
                        span.style = span.style.add_modifier(Modifier::CROSSED_OUT);
                    }
                }
                // A detail too long for the row ends in `…` rather than at
                // the border (#1527); the details pane has it whole.
                let room = row_room.saturating_sub(cells(&item.label) + 2);
                if let Some(detail) = item.detail.as_ref().filter(|_| room >= 2) {
                    // DIM renders differently in every terminal; a
                    // `surfaces` theme says "secondary" with its muted ink,
                    // and steps the chosen row's detail up to body text so
                    // the row about to be inserted is the easiest to read
                    // (muted sinks to about 3:1 on the band).
                    let style = match tones {
                        Some(t) if row == self.selected => Style::default().fg(t.text()),
                        Some(t) => Style::default().fg(t.muted()),
                        None => Style::default()
                            .fg(self.theme.ui(Color::Rgb(0x70, 0x78, 0x88)))
                            .add_modifier(Modifier::DIM),
                    };
                    spans.push(Span::styled(format!("  {}", fit(detail, room)), style));
                }
                ListItem::new(Line::from(spans))
            })
            .collect();

        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(self.theme.ui(Color::Rgb(0x4e, 0x9a, 0xff))))
            .style(Style::default().bg(self.theme.ui(Color::Rgb(0x1e, 0x21, 0x2a))));

        let sel_bg = if self.theme.gradient() {
            let (r, g, b) = crate::gradient::POPUP_SEL_BG;
            Color::Rgb(r, g, b)
        } else {
            self.theme.ui(Color::Rgb(0x09, 0x67, 0xb8))
        };
        let list = List::new(items).block(block);
        // A `surfaces` theme paints its selected row after the frame (the
        // band and the accent bar on the card's edge); the boxed themes keep
        // the List's own highlight.
        let list = if tones.is_some() {
            list
        } else {
            list.highlight_style(
                Style::default()
                    .bg(sel_bg)
                    .fg(self.theme.ui(Color::Rgb(0xff, 0xff, 0xff)))
                    .add_modifier(Modifier::BOLD),
            )
        };

        Widget::render(Clear, area, buf);
        let mut state = ListState::default();
        state.select(Some(self.selected.saturating_sub(start)));
        StatefulWidget::render(list, area, buf, &mut state);
        if tones.is_some() {
            // The list never takes the caret from the editor (typing goes
            // on into the buffer), so it wears the quiet card like the
            // hover: an accent lip here would claim focus, and stacked
            // right under the details pane's rim it read as two heavy
            // lines. Its selected row's bar still marks the choice.
            // Flipped above the caret, the list's shadow would fall on the
            // line being typed, so the anchored frame spares that row.
            surface::paint_anchored_frame(buf, area, self.theme, self.anchor.1, true);
        } else if self.theme.framed_overlays() {
            surface::paint_overlay_frame(buf, area, self.theme);
        }
        if let Some(t) = tones {
            let row = self.selected.checked_sub(start + state.offset());
            if let Some(row) = row.filter(|&r| r < shown && self.selected < visible.len()) {
                let rect = Rect {
                    x: area.x,
                    y: area.y + 1 + row as u16,
                    width: area.width.saturating_sub(1),
                    height: 1,
                };
                surface::paint_selected_row(buf, rect, t, t.raised, true);
            }
        }
    }
}

/// Only an item carrying the edit for its punctuation may skip it
/// (#1472). A snippet like `!html` still needs the leading `!`.
fn filter_haystack<'a>(item: &'a CompletionItem, prefix: &str) -> &'a str {
    let text = item.filter_text.as_deref().unwrap_or(&item.label);
    if item.text_edit.is_some() && prefix.starts_with(|c: char| c.is_alphanumeric() || c == '_') {
        text.trim_start_matches(|c: char| !(c.is_alphanumeric() || c == '_'))
    } else {
        text
    }
}

/// Match at a word boundary, then in order. Lower scores are better:
/// exact and prefix, a contiguous word, then a subsequence with few gaps.
/// Evaluates every matching word-boundary start so an incidental earlier letter
/// (e.g. `s` in `super_start` for `sta`) cannot shadow a better word-start
/// match (`_start`). `mark` takes byte offsets so only painted rows keep them.
fn match_score(text: &str, prefix: &str, mut mark: impl FnMut(usize)) -> Option<(u8, usize)> {
    let mut needle = prefix.chars();
    let Some(first_wanted) = needle.next() else {
        return Some((0, 0));
    };
    let same = |a: char, b: char| {
        a.eq_ignore_ascii_case(&b)
            || (!a.is_ascii() || !b.is_ascii()) && a.to_lowercase().eq(b.to_lowercase())
    };
    if let Some((_, first_ch)) = text.char_indices().next()
        && !first_ch.is_alphanumeric()
        && first_ch != '_'
        && !same(first_ch, first_wanted)
    {
        return None;
    }

    let score_from =
        |start: usize, mut on_match: Option<&mut dyn FnMut(usize)>| -> Option<(u8, usize)> {
            let mut needle = prefix.chars();
            let mut wanted = needle.next()?;
            let mut gaps = 0usize;
            let mut chars = text[start..].char_indices().peekable();
            while let Some((rel, c)) = chars.next() {
                if !same(c, wanted) {
                    gaps += 1;
                    continue;
                }
                if let Some(cb) = on_match.as_deref_mut() {
                    cb(start + rel);
                }
                let Some(next) = needle.next() else {
                    return Some(if gaps > 0 {
                        (3, gaps)
                    } else if start > 0 {
                        (2, 0)
                    } else if chars.peek().is_some() {
                        (1, 0)
                    } else {
                        (0, 0)
                    });
                };
                wanted = next;
            }
            None
        };

    let mut previous: Option<char> = None;
    let mut chars = text.char_indices().peekable();
    let mut best: Option<((u8, usize), usize)> = None;
    while let Some((i, c)) = chars.next() {
        let boundary = previous.is_none_or(|p| {
            !p.is_alphanumeric()
                || (c.is_uppercase()
                    && (!p.is_uppercase()
                        || chars.peek().is_some_and(|(_, next)| next.is_lowercase())))
                || (c.is_numeric() != p.is_numeric())
        });
        previous = Some(c);
        if !boundary || !same(c, first_wanted) {
            continue;
        }
        if let Some(score) = score_from(i, None)
            && best.is_none_or(|(best_score, _)| score < best_score)
        {
            best = Some((score, i));
            if score <= (1, 0) {
                break;
            }
        }
    }
    let (score, best_start) = best?;
    score_from(best_start, Some(&mut mark));
    Some(score)
}

fn kind_glyph(kind: Option<lsp_types::CompletionItemKind>) -> char {
    use lsp_types::CompletionItemKind as K;
    match kind {
        Some(K::FUNCTION) | Some(K::METHOD) => 'ƒ',
        Some(K::CONSTRUCTOR) => 'c',
        Some(K::VARIABLE) | Some(K::FIELD) | Some(K::PROPERTY) => 'v',
        Some(K::CLASS) | Some(K::STRUCT) => 'C',
        Some(K::INTERFACE) => 'I',
        Some(K::MODULE) => 'M',
        Some(K::ENUM) | Some(K::ENUM_MEMBER) => 'E',
        Some(K::KEYWORD) => 'K',
        Some(K::SNIPPET) => '✄',
        Some(K::FILE) => 'F',
        Some(K::FOLDER) => 'D',
        Some(K::CONSTANT) => 'k',
        Some(K::TYPE_PARAMETER) => 'T',
        _ => '·',
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(label: &str) -> CompletionItem {
        CompletionItem {
            label: label.to_string(),
            ..Default::default()
        }
    }

    fn popup(items: Vec<CompletionItem>, prefix: &str) -> CompletionPopup {
        CompletionPopup::new(items, prefix.to_string(), (0, 0), PathBuf::new(), 1)
    }

    /// An item whose filter text starts with punctuation the typed word
    /// cannot hold: vtsls's member of a possibly-undefined object
    /// (`.?.name`, its edit turns the `.` into `?.`) or a quoted key
    /// (`.content-type`).
    fn punctuated(label: &str, filter: &str) -> CompletionItem {
        CompletionItem {
            label: label.to_string(),
            filter_text: Some(filter.to_string()),
            text_edit: Some(crate::widgets::editor::TextSpanEdit {
                start: (0, 0),
                end: (0, 1),
                new_text: label.to_string(),
                utf16: true,
            }),
            ..Default::default()
        }
    }

    /// A method as rust-analyzer sends it for `s.tri`: a signature and
    /// Markdown documentation with a code fence.
    fn documented(label: &str, detail: &str, doc: &str) -> CompletionItem {
        CompletionItem {
            label: label.to_string(),
            detail: Some(detail.to_string()),
            documentation: Some(lsp_types::MarkupContent {
                kind: lsp_types::MarkupKind::Markdown,
                value: doc.to_string(),
            }),
            ..Default::default()
        }
    }

    const TRIM_DOC: &str = "Returns a string slice with leading and trailing whitespace removed.\n\n\n# Examples\n\n```rust\nlet s = \"\\n Hello\\tworld\\t\\n\";\n```\n";

    const VIEW: Rect = Rect {
        x: 0,
        y: 0,
        width: 140,
        height: 30,
    };

    fn screen(p: &CompletionPopup, vp: Rect) -> (Rect, Option<Rect>, String) {
        let list = p.area_for(vp);
        let mut buf = Buffer::empty(vp);
        Widget::render(p, list, &mut buf);
        let details = p.details_area_for(list, vp);
        if let Some(d) = details {
            p.details().render(d, &mut buf);
        }
        let mut text = String::new();
        for y in 0..vp.height {
            for x in 0..vp.width {
                text.push_str(buf[(x, y)].symbol());
            }
            text.push('\n');
        }
        (list, details, text)
    }

    /// Prefix filtering shows all items when empty, matches case-insensitively,
    /// honours `filter_text` over `label`, and reports empty when nothing matches.
    #[test]
    fn prefix_filtering_case_insensitivity_and_filter_text() {
        let p = popup(vec![item("a"), item("b"), item("c")], "");
        assert_eq!(p.visible_indices(), [0, 1, 2]);
        assert!(!p.visible_is_empty());

        let p = popup(
            vec![item("False"), item("calc_n_gram"), item("candidate")],
            "calc",
        );
        assert_eq!(p.visible_indices(), [1]);

        let p = popup(vec![item("Calc"), item("calc"), item("CALC")], "ca");
        assert_eq!(p.visible_indices(), [0, 1, 2]);

        let p = popup(
            vec![CompletionItem {
                label: "displayed".into(),
                filter_text: Some("matchme".into()),
                ..Default::default()
            }],
            "match",
        );
        assert_eq!(p.visible_indices(), [0]);

        let p = popup(vec![item("foo"), item("bar")], "z");
        assert!(p.visible_is_empty());
        assert!(p.visible_indices().is_empty());
    }

    /// #1472: leading punctuation in `filter_text` (optional chaining, quoted
    /// keys) is skipped only for items carrying a `text_edit`. Subwords
    /// like the name in x_name now count as word starts (#1528).
    #[test]
    fn punctuated_filter_text_requires_text_edit_and_matches_word_start() {
        // Optional-chaining member (`.?.name`) matches typed word after punctuation.
        let p = popup(
            vec![
                punctuated("email", ".?.email"),
                punctuated("name", ".?.name"),
            ],
            "n",
        );
        assert_eq!(p.visible_indices(), [1], "`n` matches `.?.name` only");
        assert!(!p.visible_is_empty());

        // Quoted key (`.content-type`) matches its first letter.
        let p = popup(
            vec![
                punctuated("accept", ".accept"),
                punctuated("content-type", ".content-type"),
            ],
            "c",
        );
        assert_eq!(p.visible_indices(), [1]);

        // Past the punctuation, non-matching letters and mid-word substrings fail.
        let p = popup(
            vec![
                punctuated("email", ".?.email"),
                punctuated("name", ".?.name"),
            ],
            "x",
        );
        assert!(p.visible_is_empty());
        assert!(p.visible_indices().is_empty());

        let p = popup(vec![punctuated("x_name", ".x_name")], "na");
        assert_eq!(p.visible_indices(), [0]);
        let p = popup(vec![punctuated("xname", ".xname")], "na");
        assert!(p.visible_is_empty());

        // Without a `text_edit` (e.g. user snippet `!html`), punctuation is NOT skipped.
        let snippet = CompletionItem {
            label: "!html".to_string(),
            filter_text: Some("!html".to_string()),
            is_snippet: true,
            ..Default::default()
        };
        let p = popup(vec![snippet], "h");
        assert!(p.visible_is_empty());
        assert!(p.visible_indices().is_empty());
    }

    /// #1528: rust-analyzer's input order can have an obsolete API first.
    /// Prefer live methods, use sortText to break ties and keep the right
    /// insertion and detail associated across re-filtering.
    #[test]
    fn ranking_respects_deprecation_server_order_preselection_and_word_boundaries() {
        let ranked = |label: &str, key: &str| CompletionItem {
            sort_text: Some(key.into()),
            ..item(label)
        };
        let equal = popup(
            vec![
                ranked("trim_start_matches", "7ffffffa"),
                ranked("trim_matches", "7ffffffa"),
                ranked("trim_end", "7ffffffa"),
                ranked("trim_start", "7ffffffa"),
                ranked("trim", "7ffffffa"),
            ],
            "tri",
        );
        assert_eq!(equal.visible_indices(), [4, 2, 3, 1, 0]);
        let local = popup(vec![item("long_nearby"), item("loft")], "lo");
        assert_eq!(local.visible_indices(), [0, 1], "local proximity order");
        let mut old = ranked("trim_right", "0000");
        old.deprecated = true;
        old.preselect = true;
        let mut p = popup(
            vec![
                old,
                ranked("trim_start", "1001"),
                ranked("trim", "1000"),
                ranked("starts_with", "9000"),
                ranked("trim_ascii_start", "1001"),
                ranked("getStartTime", "1002"),
                ranked("try_into", "0001"),
            ],
            "tri",
        );
        assert_eq!(p.visible_indices(), [2, 1, 4, 6, 0]);
        assert_eq!(p.selected_label().as_deref(), Some("trim"));
        for theme in [
            crate::theme::Theme::BLACK,
            crate::theme::Theme::from_id("loch"),
        ] {
            p.theme = theme;
            let list = p.area_for(VIEW);
            let mut buf = Buffer::empty(VIEW);
            p.render(list, &mut buf);
            assert!(
                buf[(list.x + 4, list.y + 5)]
                    .modifier
                    .contains(Modifier::CROSSED_OUT)
            );
            assert!(
                !buf[(list.x + 4, list.y + 1)]
                    .modifier
                    .contains(Modifier::CROSSED_OUT)
            );
        }
        p.set_prefix("sta".into());
        assert_eq!(p.visible_indices(), [3, 1, 4, 5]);
        p.move_down();
        assert_eq!(p.selected_label().as_deref(), Some("trim_start"));
        p.set_prefix("gst".into());
        assert_eq!(p.visible_indices(), [5]);
        let mut specific = ranked("load_one", "b");
        specific.preselect = true;
        let mut p = popup(vec![specific, ranked("load_two", "a")], "lo");
        assert_eq!(p.selected, 1);
        assert_eq!(p.selected_label().as_deref(), Some("load_one"));
        p.set_prefix("load_t".into());
        assert_eq!(p.selected_label().as_deref(), Some("load_two"));
    }

    /// #1528: decoration uses UTF-8 boundaries, and a high preselection is
    /// visible without rendering every suggestion.
    #[test]
    fn subword_accents_and_offscreen_preselection_follow_the_matching_row() {
        let t = crate::theme::tones(crate::theme::Theme::from_id("loch")).unwrap();
        let spans = label_spans("read_Étage", "ét", t.text(), t);
        assert_eq!(spans[1].content, "Ét");
        assert_eq!(spans[1].style.fg, Some(t.accent()));
        assert!(match_score("getHTTPResponse", "res", |_| {}).is_some());
        let mut many: Vec<_> = (0..120).map(|i| item(&format!("value_{i}"))).collect();
        many[113].preselect = true;
        let p = popup(many, "value");
        let (_, _, text) = screen(&p, VIEW);
        assert!(text.contains("value_113"));
        assert!(!text.contains("value_0"));

        // Best word-boundary alignment: `super_start` matches `_start`
        // contiguously with score (2, 0), matching `getStartTime` so server
        // sort_text breaks ties and highlights `sta` in `_start`.
        let mut marks = Vec::new();
        assert_eq!(
            match_score("super_start", "sta", |i| marks.push(i)),
            Some((2, 0))
        );
        assert_eq!(marks, vec![6, 7, 8]);
        assert_eq!(match_score("getStartTime", "sta", |_| {}), Some((2, 0)));
        let mut a = item("super_start");
        a.sort_text = Some("0".into());
        let mut b = item("getStartTime");
        b.sort_text = Some("1".into());
        let p = popup(vec![b, a], "sta");
        assert_eq!(p.selected_label().as_deref(), Some("super_start"));
    }

    /// Selection wraps over filtered visible items only, `set_prefix` resets
    /// selection to 0, and `selected_label` prefers `insert_text` over `label`.
    #[test]
    fn selection_wrapping_prefix_reset_and_insertion_text() {
        let mut p = popup(
            vec![item("aardvark"), item("calc_one"), item("calc_two")],
            "calc",
        );
        assert_eq!(p.selected, 0);
        assert_eq!(
            p.selected_item().map(|i| i.label.as_str()),
            Some("calc_one")
        );
        p.move_up();
        assert_eq!(p.selected, 1, "move_up wraps to last visible");
        p.move_down();
        assert_eq!(p.selected, 0, "move_down wraps back to first visible");
        p.move_down();
        assert_eq!(p.selected, 1);

        // set_prefix resets selection to 0.
        let mut p = popup(vec![item("alpha"), item("beta"), item("calc")], "");
        p.move_down();
        p.move_down();
        assert_eq!(p.selected, 2);
        p.set_prefix(String::from("c"));
        assert_eq!(p.selected, 0);

        // selected_label returns full label or insert_text when present.
        let p = popup(vec![item("calc_n_gram")], "calc_");
        assert_eq!(p.selected_label(), Some(String::from("calc_n_gram")));

        let p = popup(
            vec![CompletionItem {
                label: "os.getcwd".into(),
                insert_text: Some("getcwd".into()),
                ..Default::default()
            }],
            "",
        );
        assert_eq!(p.selected_label(), Some(String::from("getcwd")));
    }

    /// #42: `area_for` clamps right-edge anchors, keeps popups wider than a
    /// pane inside `viewport.x..viewport.right()` (never leaking into Explorer),
    /// and floors popups flipped above a top anchor at `viewport.y`.
    #[test]
    fn area_for_clamps_within_viewport_horizontally_and_vertically() {
        // Anchor near right edge stays inside viewport.
        let mut p = popup(vec![item("aaaaaaaaaaaaaaaaaaaaaaaaa")], "");
        p.anchor = (70, 5);
        let vp = Rect::new(0, 0, 80, 24);
        let area = p.area_for(vp);
        assert!(area.right() <= vp.right());
        assert!(area.x >= vp.x);

        // Popup wider than the editor pane floors at viewport.x and shrinks to fit.
        let mut p = popup(
            vec![item(
                "a_very_long_completion_label_that_overflows_the_pane_x",
            )],
            "",
        );
        p.anchor = (44, 6);
        let pane = Rect::new(32, 0, 40, 24);
        let area = p.area_for(pane);
        assert!(
            area.x >= pane.x && area.right() <= pane.right(),
            "popup escaped pane horizontally: {area:?} vs {pane:?}"
        );
        assert_eq!(area.width, pane.width);

        // Flipped above a bottom anchor in a short pane floors at viewport.y.
        let items: Vec<CompletionItem> = (0..10).map(|i| item(&format!("it{i}"))).collect();
        let mut p = popup(items, "");
        p.anchor = (40, 13);
        let short = Rect::new(32, 4, 40, 10);
        let area = p.area_for(short);
        assert!(
            area.y >= short.y && area.bottom() <= short.bottom(),
            "popup escaped pane vertically: {area:?} vs {short:?}"
        );
    }

    /// Rendering clears the popup's interior before painting the list so editor
    /// glyphs underneath never bleed through past short labels.
    #[test]
    fn render_paints_opaque_popup_background_over_editor_text_so_buffer_does_not_bleed_through() {
        let area = Rect::new(0, 0, 30, 6);
        let mut buf = Buffer::empty(area);
        let sentinel = '#';
        let editor_bg = Color::Rgb(0x1a, 0x1c, 0x22);
        let editor_fg = Color::Rgb(0xd0, 0xd0, 0xd0);
        for y in area.top()..area.bottom() {
            for x in area.left()..area.right() {
                let cell = &mut buf[(x, y)];
                cell.set_char(sentinel);
                cell.set_style(Style::default().fg(editor_fg).bg(editor_bg));
            }
        }
        let p = popup(vec![item("alpha"), item("beta")], "");
        (&p).render(area, &mut buf);
        let inner = Rect::new(
            area.left() + 1,
            area.top() + 1,
            area.width.saturating_sub(2),
            area.height.saturating_sub(2),
        );
        for y in inner.top()..inner.bottom() {
            for x in inner.left()..inner.right() {
                let ch = buf[(x, y)].symbol().chars().next().unwrap_or(' ');
                assert_ne!(
                    ch, sentinel,
                    "popup inner cell ({x},{y}) leaked sentinel '{sentinel}'"
                );
            }
        }
    }

    /// #1527: list width grows to fit row signatures and truncates signatures
    /// wider than `MAX_WIDTH` with `…`.
    #[test]
    fn rows_size_for_signatures_and_truncate_overflow_with_ellipsis() {
        let p = popup(
            vec![
                documented("trim", "fn(&self) -> &str", TRIM_DOC),
                documented("trim_start", "fn(&self) -> &str", ""),
            ],
            "tri",
        );
        let list = p.area_for(VIEW);
        assert_eq!(
            list.width,
            "trim_start".len() as u16 + 2 + "fn(&self) -> &str".len() as u16 + 6
        );
        let (_, _, text) = screen(&p, VIEW);
        assert!(text.contains("trim_start  fn(&self) -> &str"), "{text}");

        let long = format!("fn({}) -> bool", "a: usize, ".repeat(10));
        let p = popup(vec![documented("check", &long, "")], "");
        let list = p.area_for(VIEW);
        assert_eq!(list.width, MAX_WIDTH);
        let (_, _, text) = screen(&p, VIEW);
        let row = text.lines().nth(list.y as usize + 1).unwrap();
        assert!(row.contains("check  fn(a: usize"), "{row}");
        assert!(row.contains("…"), "{row}");
    }

    /// #1527: documentation strips Markdown fences and folds blank runs,
    /// undocumented items omit the details pane at `MIN_WIDTH`, and documented
    /// items show the selected entry's docs beside the list as selection moves.
    #[test]
    fn details_pane_renders_selected_docs_and_omits_empty_items() {
        let bare = popup(vec![item("alpha"), item("beta")], "");
        let bare_list = bare.area_for(VIEW);
        assert_eq!(bare_list.width, MIN_WIDTH);
        assert_eq!(bare.details_area_for(bare_list, VIEW), None);
        assert!(bare.details_lines(1).is_empty());

        let mut p = popup(
            vec![
                documented("trim", "fn(&self) -> &str", TRIM_DOC),
                documented(
                    "trim_ascii",
                    "const fn(&self) -> &str",
                    "Returns a string slice with ASCII whitespace removed.",
                ),
            ],
            "tri",
        );
        p.anchor = (10, 4);
        let (list, details, text) = screen(&p, VIEW);
        let details = details.expect("a details pane");
        assert_eq!(details.x, list.right(), "beside the list, to its right");
        assert_eq!(details.y, list.y);
        assert!(text.contains("leading and trailing"), "{text}");
        assert!(
            text.contains("Examples") && !text.contains("# Examples"),
            "{text}"
        );
        assert!(!text.contains("```"), "{text}");

        p.move_down();
        let (_, _, text) = screen(&p, VIEW);
        assert!(text.contains("ASCII whitespace removed"), "{text}");
        assert!(!text.contains("leading and trailing"), "{text}");
    }

    /// #1527: with no room at the right, the pane goes to the left of the
    /// list; with none at either side, under it, clear of the caret.
    #[test]
    fn the_details_pane_finds_room_away_from_the_caret() {
        let mut p = popup(vec![documented("trim", "fn(&self) -> &str", TRIM_DOC)], "");
        p.anchor = (110, 4);
        let (list, details, _) = screen(&p, VIEW);
        let details = details.unwrap();
        assert_eq!(
            details.right(),
            list.x,
            "to the left of a list at the right edge"
        );

        let narrow = Rect::new(0, 0, 40, 30);
        p.anchor = (2, 4);
        let (list, details, _) = screen(&p, narrow);
        let details = details.unwrap();
        assert_eq!(details.y, list.bottom(), "under the list");
        assert!(details.y > 4, "the caret's line stays in view");

        // A list drawn above the caret puts the pane above it too.
        p.anchor = (2, 28);
        let (list, details, _) = screen(&p, narrow);
        let details = details.unwrap();
        assert_eq!(details.bottom(), list.y);
    }

    /// Croft Loch renders a quiet rimmed card with right/bottom shadows,
    /// highlights the typed prefix in accent bold, tints kind glyphs by syntax
    /// role, marks the chosen row with the accent bar/band and >=4.5 contrast
    /// body-text detail, and keeps the details card quiet; boxed themes keep
    /// their gradient box.
    #[test]
    fn croft_loch_rows_selection_contrast_and_quiet_frame() {
        let theme = crate::theme::Theme::from_id("loch");
        let t = crate::theme::tones(theme).unwrap();
        let mut fun = documented("trim_start", "fn(&self) -> &str", TRIM_DOC);
        fun.kind = Some(lsp_types::CompletionItemKind::FUNCTION);
        let mut p = popup(
            vec![documented("trim", "fn(&self) -> &str", ""), fun],
            "tri",
        );
        p.theme = theme;
        p.selected = 1;
        let list = p.area_for(VIEW);
        assert!(list.y > p.anchor.1, "drawn below the caret");
        let mut buf = Buffer::empty(VIEW);
        buf.set_style(VIEW, Style::default().bg(t.chrome()));
        Widget::render(&p, list, &mut buf);

        // Quiet rim across top edge (no accent lip) + right and bottom shadows.
        for x in list.x..list.right() {
            assert_eq!(buf[(x, list.y)].symbol(), "\u{2594}", "({x}) top edge");
            assert_eq!(buf[(x, list.y)].fg, t.raised(), "({x}) no accent lip");
        }
        assert_ne!(
            buf[(list.right(), list.y + 1)].bg,
            t.chrome(),
            "shadow falls to the right"
        );
        assert_ne!(buf[(list.x + 1, list.bottom())].bg, t.chrome(), "and below");

        let (y0, y1) = (list.y + 1, list.y + 2);
        let label_x = list.x + 4;
        // Row 0, unselected: no bar, prefix accent+bold, detail muted without DIM.
        assert_ne!(buf[(list.x, y0)].symbol(), surface::ROW_BAR);
        assert_eq!(buf[(label_x, y0)].symbol(), "t");
        assert_eq!(buf[(label_x, y0)].fg, t.accent());
        assert!(buf[(label_x, y0)].modifier.contains(Modifier::BOLD));
        assert_eq!(buf[(label_x + 3, y0)].fg, t.text(), "past the prefix");
        let detail0_x = label_x + "trim  ".len() as u16;
        assert_eq!(buf[(detail0_x, y0)].symbol(), "f");
        assert_eq!(buf[(detail0_x, y0)].fg, t.muted());
        assert!(!buf[(detail0_x, y0)].modifier.contains(Modifier::DIM));

        // Row 1, selected: accent bar, band, strong label, syntax-role glyph,
        // and detail stepped up to body text with >= 4.5 contrast on the band.
        assert_eq!(buf[(list.x, y1)].symbol(), surface::ROW_BAR);
        assert_eq!(buf[(list.x, y1)].fg, t.accent());
        assert_eq!(buf[(label_x + 5, y1)].bg, t.band());
        assert_eq!(buf[(label_x + 5, y1)].fg, t.strong());
        assert_eq!(
            buf[(list.x + 2, y1)].fg,
            crate::gradient::rgb_color(theme.syntax().function)
        );
        let detail1_x = label_x + "trim_start  ".len() as u16;
        assert_eq!(buf[(detail1_x, y1)].symbol(), "f");
        assert_eq!(buf[(detail1_x, y1)].fg, t.text(), "chosen row's detail");
        assert_eq!(buf[(detail1_x, y1)].bg, t.band());
        let Color::Rgb(r, g, b) = t.band() else {
            panic!("an RGB band");
        };
        assert!(crate::theme::contrast_ratio(t.text, (r, g, b)) >= 4.5);

        // Details card beside it is quiet too, with signature leading strong.
        let d = p.details_area_for(list, VIEW).unwrap();
        p.details().render(d, &mut buf);
        assert_eq!(buf[(d.x, d.y)].fg, t.raised());
        assert_eq!(
            buf[(d.x + 1, d.y + 1)].fg,
            t.strong(),
            "the signature leads"
        );

        // A boxed theme still draws its gradient box.
        let mut boxed = popup(vec![item("alpha"), item("beta")], "");
        boxed.theme = crate::theme::Theme::BLACK;
        let mut buf = Buffer::empty(VIEW);
        Widget::render(&boxed, list, &mut buf);
        assert_eq!(
            buf[(list.x, list.y)].symbol(),
            "\u{256d}",
            "the gradient box"
        );
    }

    /// Croft Loch: flipped above the caret, the list and the pane level
    /// with it keep their shadows off the caret's line, the one being
    /// typed; a pane stacked right on top of the list keeps its shadow off
    /// the list's edge.
    #[test]
    fn croft_loch_cards_never_shadow_the_caret_line_or_the_list() {
        let theme = crate::theme::Theme::from_id("loch");
        let t = crate::theme::tones(theme).unwrap();
        let lit = |vp: Rect| {
            let mut buf = Buffer::empty(vp);
            buf.set_style(vp, Style::default().bg(t.chrome()));
            buf
        };
        let mut p = popup(vec![documented("trim", "fn(&self) -> &str", TRIM_DOC)], "");
        p.theme = theme;
        p.anchor = (10, 28);
        let list = p.area_for(VIEW);
        assert_eq!(list.bottom(), 28, "flipped above the caret");
        let details = p.details_area_for(list, VIEW).unwrap();
        assert_eq!(details.bottom(), 28, "level with the list");
        let mut buf = lit(VIEW);
        Widget::render(&p, list, &mut buf);
        p.details().beside(list).render(details, &mut buf);
        for x in 0..VIEW.width {
            assert_eq!(buf[(x, 28)].bg, t.chrome(), "({x}, 28) not shaded");
        }
        assert_ne!(buf[(details.right(), details.y + 1)].bg, t.chrome());

        let narrow = Rect::new(0, 0, 40, 30);
        p.anchor = (2, 28);
        let list = p.area_for(narrow);
        let details = p.details_area_for(list, narrow).unwrap();
        assert_eq!(details.bottom(), list.y, "stacked on the list");
        let mut buf = lit(narrow);
        Widget::render(&p, list, &mut buf);
        let edge = buf[(list.x + 2, list.y)].clone();
        p.details().beside(list).render(details, &mut buf);
        assert_eq!(
            buf[(list.x + 2, list.y)],
            edge,
            "the list's edge is not dimmed"
        );
    }
}

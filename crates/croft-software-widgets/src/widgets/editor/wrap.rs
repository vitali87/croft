//! Soft wrap and comment boxes: the rows each line takes on screen, and drawing and
//! clicking the comment boxes shown between lines.

use super::*;

/// The navigator's identity color: its comment boxes and its caret (the
/// same orange its note ◆ wore). Fixed like the git decoration colors —
/// legible on every dark background.
pub const NAVIGATOR_ACCENT: Color = Color::Rgb(0xff, 0x9d, 0x2f);

/// Columns of the comment-box footer tail ` ✕ Ignore ╯`.
pub(super) const IGNORE_TAIL_COLS: usize = 11;

/// One comment box: the AI pair programmer's voice, anchored below a buffer
/// line. Rendered as an unnumbered block (title, body, reply field + Ignore
/// button); it never touches the buffer text and is never saved. The App
/// feeds these per tick from the pair host's note snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommentBox {
    /// The note's stable id in the pilot's state (Ignore removes it, a
    /// reply appends to it).
    pub id: u64,
    /// 0-based buffer line the box hangs under.
    pub line: usize,
    /// The navigator's caret name, shown in the title row.
    pub author: String,
    /// Body text; replies append as further lines.
    pub body: String,
}

/// What a click inside a comment box landed on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommentHit {
    /// The title or body area: focus the box.
    Body,
    /// The footer's reply field: focus and place the caret.
    Reply,
    /// The footer's ✕ Ignore button: dismiss the box.
    Ignore,
}

/// The reply draft in the focused box's footer field. While set, typing goes
/// here instead of the buffer (the App routes keys).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommentFocus {
    /// Which box is focused (its [`CommentBox::id`]).
    pub id: u64,
    /// The draft text.
    pub reply: String,
    /// Caret position in chars within `reply`.
    pub cursor: usize,
}

/// One visual row of the painted layout: a buffer line's wrap segment
/// (`Text`), or one row of a comment box, which belongs to no buffer line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VisRow {
    /// `line`'s chars `[start, end)` (the whole visible span when not
    /// wrapping).
    Text {
        line: usize,
        start: usize,
        end: usize,
    },
    /// Row `box_row` (0-based within the block) of `comment_boxes[box_idx]`.
    Box { box_idx: usize, box_row: usize },
    /// Line `index` (1-based; line 0 is the ghost text at the caret) of the
    /// live inline suggestion (#1625), shown under the caret's line so a
    /// multi-line suggestion is read before Tab takes it.
    Ghost { index: usize },
}

impl Editor {
    /// Update the inherited mode. Reapplying unrelated preferences or
    /// switching focus must leave the user's per-tab Alt+Z choice alone.
    pub fn set_wrap_default(&mut self, mode: crate::prefs::WordWrap) {
        if self.wrap_default != mode {
            let wrapped = self.wrap_enabled();
            self.wrap_default = mode;
            self.wrap_override = None;
            self.show_caret_after_wrap(wrapped);
        }
    }

    /// Alt+Z takes precedence over language and global settings. Auto
    /// keeps soft wrapping on for Markdown and off elsewhere.
    pub fn wrap_enabled(&self) -> bool {
        use crate::prefs::WordWrap;
        self.wrap_override.unwrap_or(match self.wrap_default {
            WordWrap::Auto => matches!(self.lang, Some(LangKind::Markdown)),
            WordWrap::On => true,
            WordWrap::Off => false,
        })
    }

    /// Widest line as a horizontal extent in char columns for a text column
    /// `width` cells wide (tabs are Tab Size cells, see below), cached until the
    /// buffer, the width or the Tab Size changes. Drives the horizontal
    /// scrollbar's content extent and the `scroll_col` clamp. `&mut self` so the lazy recompute can populate the cache.
    pub(super) fn content_cols(&mut self, width: usize) -> usize {
        use unicode_segmentation::UnicodeSegmentation;
        self.sync_tab_cells();
        let tab = char_cells('\t');
        for slot in self.hscroll_content_cols {
            if let Some((w, t, cols)) = slot
                && w == width
                && t == tab
            {
                return cols;
            }
        }
        let has_inlays = !self.inlay_spans.is_empty();
        let cols = self
            .lines
            .iter()
            .enumerate()
            .map(|(i, l)| {
                // Spliced hint cells widen the line's display, so the
                // horizontal extent must include them or the tail of a long
                // hinted line could never scroll into view.
                let extra: usize = if has_inlays {
                    self.inlay_spans
                        .get(&i)
                        .map(|hs| hs.iter().map(|(_, label, _)| label.chars().count()).sum())
                        .unwrap_or(0)
                } else {
                    0
                };
                if !l.contains('\t') {
                    let chars = if l.is_ascii() {
                        l.len()
                    } else {
                        l.chars().count()
                    };
                    return chars + extra;
                }
                // A tab is Tab Size cells, but `scroll_col` counts chars. The
                // extent is in the same char columns: how far the line must
                // scroll for its tail to fit `width` cells, plus `width`, so
                // that `extent - width` is exactly that scroll.
                // Tab stops count from the line's left edge, so the tail from
                // char `first` takes `col - start(first)` cells, which shrinks
                // as `first` grows: the scroll is the first grapheme cluster
                // starting at or past the `col + extra - width` cells that must
                // scroll off. A whole cluster, never a char inside one: the row
                // scrolled to `👍🏽`'s skin tone draws the tone on its own, two
                // cells wider than the tail measured here. Two passes and no
                // table per char, which on a huge one-line file was hundreds of
                // MB before the first frame.
                let (col, len) =
                    char_cells_from(l, 0).fold((0, 0), |(col, n), (_, w)| (col + w, n + 1));
                if col + extra <= width {
                    return len + extra;
                }
                let off = col + extra - width;
                let (mut at, mut first) = (0, 0);
                for cluster in l.graphemes(true) {
                    if at >= off {
                        return first + width;
                    }
                    at += cluster_cells_at(cluster, at);
                    first += cluster.chars().count();
                }
                len + width
            })
            .max()
            .unwrap_or(0);
        self.hscroll_content_cols[1] = self.hscroll_content_cols[0];
        self.hscroll_content_cols[0] = Some((width, tab, cols));
        cols
    }

    // -- Comment-box geometry ----------------------------------------------
    // Comment boxes are unnumbered blocks rendered between a buffer line and
    // the next. They add visual rows without owning buffer positions; every
    // helper here is O(#boxes) and short-circuits to zero when no box is
    // present, so the hot path pays nothing.

    /// The layout entry at visual index `i` when it is a buffer-text row
    /// (None = out of range or a comment-box row). The one funnel every
    /// visual-row inversion goes through.
    pub(super) fn text_row(&self, i: usize) -> Option<(usize, usize, usize)> {
        match self.last_wrap_rows.get(i)? {
            VisRow::Text { line, start, end } => Some((*line, *start, *end)),
            VisRow::Box { .. } | VisRow::Ghost { .. } => None,
        }
    }

    /// The wrapped display lines of a box body at `bw` columns (its inner
    /// text width). Bodies are short; this allocates only while boxes exist.
    pub(super) fn comment_body_lines(body: &str, bw: usize) -> Vec<String> {
        let bw = bw.max(8);
        let mut out = Vec::new();
        for line in body.split('\n') {
            let chars: Vec<char> = line.chars().collect();
            for &(s, e) in &wrap_segments(line, bw) {
                out.push(chars[s..e].iter().collect());
            }
        }
        if out.is_empty() {
            out.push(String::new());
        }
        out
    }

    /// Total rows `comment_boxes[idx]` occupies at text width `tw`:
    /// title + wrapped body + footer.
    pub(super) fn comment_box_height(&self, idx: usize, tw: usize) -> usize {
        let body = &self.comment_boxes[idx].body;
        2 + Self::comment_body_lines(body, tw.saturating_sub(4)).len()
    }

    /// Rows contributed by the boxes anchored under `line` at width `tw`.
    pub(super) fn box_rows_at_line(&self, line: usize, tw: usize) -> usize {
        if self.comment_boxes.is_empty() {
            return 0;
        }
        (0..self.comment_boxes.len())
            .filter(|&i| self.comment_boxes[i].line == line)
            .map(|i| self.comment_box_height(i, tw))
            .sum()
    }

    /// Rows contributed by boxes anchored under lines `[from, to)`.
    pub(super) fn box_rows_between(&self, from: usize, to: usize, tw: usize) -> usize {
        if self.comment_boxes.is_empty() {
            return 0;
        }
        (0..self.comment_boxes.len())
            .filter(|&i| {
                let l = self.comment_boxes[i].line;
                // A box on a line hidden inside a collapsed fold is never
                // painted (the layout skips hidden lines wholesale), so it
                // must not count toward any scroll geometry either - it
                // kept a scrollbar alive for invisible content and let the
                // wheel walk the viewport into blank space.
                l >= from && l < to && !self.is_line_hidden(l)
            })
            .map(|i| self.comment_box_height(i, tw))
            .sum()
    }

    /// Paint one row of a comment box: blank unnumbered gutter, then the
    /// block chrome. Rows: 0 = title (author), middle = body, last = footer
    /// (reply field left, ✕ Ignore right).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn paint_comment_box_row(
        &self,
        buf: &mut ratatui::buffer::Buffer,
        inner: Rect,
        y: u16,
        gutter_width: u16,
        text_x: u16,
        text_width: u16,
        box_idx: usize,
        box_row: usize,
    ) {
        // The whole gutter goes blank: no number, no glyphs, no git bar.
        buf.set_line(
            inner.x,
            y,
            &Line::from(" ".repeat(gutter_width as usize + 1)),
            gutter_width + 1,
        );
        let w = text_width as usize;
        if w < 8 {
            return;
        }
        let b = &self.comment_boxes[box_idx];
        let accent = Style::default()
            .fg(NAVIGATOR_ACCENT)
            .bg(self.theme.sticky_scroll_bg());
        let body_st = Style::default().bg(self.theme.sticky_scroll_bg());
        let dim = Style::default()
            .fg(Color::DarkGray)
            .bg(self.theme.sticky_scroll_bg());
        let height = self.comment_box_height(box_idx, w);
        let pad = |s: &str, n: usize| -> String {
            let mut out: String = s.chars().take(n).collect();
            while out.chars().count() < n {
                out.push(' ');
            }
            out
        };
        let line = if box_row == 0 {
            let head = format!("\u{256d}\u{2500} \u{25c6} {} ", b.author);
            let fill = w.saturating_sub(head.chars().count() + 1);
            Line::from(Span::styled(
                format!("{head}{}\u{256e}", "\u{2500}".repeat(fill)),
                accent,
            ))
        } else if box_row + 1 < height {
            let body_lines = Self::comment_body_lines(&b.body, w.saturating_sub(4));
            let text = body_lines.get(box_row - 1).cloned().unwrap_or_default();
            // The driver's own replies are echoed as `you: ...`; the label
            // gets its own colour so the thread reads as a conversation.
            let mut spans = vec![Span::styled("\u{2502} ", accent)];
            let padded = pad(&text, w - 4);
            match padded.strip_prefix("you:") {
                Some(rest) => {
                    spans.push(Span::styled(
                        "you:",
                        Style::default()
                            .fg(Color::Cyan)
                            .bg(self.theme.sticky_scroll_bg()),
                    ));
                    spans.push(Span::styled(rest.to_string(), body_st));
                }
                None => spans.push(Span::styled(padded, body_st)),
            }
            spans.push(Span::styled(" \u{2502}", accent));
            Line::from(spans)
        } else {
            // Footer: `╰ ❯ <reply>            ✕ Ignore ╯`
            let focus = self.comment_focus.as_ref().filter(|f| f.id == b.id);
            let field_w = w.saturating_sub(4 + IGNORE_TAIL_COLS);
            // Window the draft around the caret: a reply longer than the
            // field otherwise froze at its first field_w chars and the
            // user typed blind, with no caret drawn anywhere.
            let win = focus.map_or(0, |f| f.cursor.saturating_sub(field_w.saturating_sub(1)));
            let (draft, style) = match focus {
                Some(f) => {
                    let visible: String = f.reply.chars().skip(win).take(field_w).collect();
                    (pad(&visible, field_w), body_st)
                }
                // A kept draft shows (dimmed) so leaving the field never
                // looks like losing it.
                None => match self.reply_drafts.get(&b.id) {
                    Some(d) => (pad(d, field_w), dim),
                    // The "Reply" hint comes back once the answer has: while
                    // the navigator is still working the footer says so.
                    None if self.comment_waiting == Some(b.id) => {
                        (pad("waiting for the answer\u{2026}", field_w), dim)
                    }
                    None => (pad("Reply", field_w), dim),
                },
            };
            if let Some(f) = focus {
                // `╰ ❯ ` is 4 cells; the caret sits where the next typed
                // character lands, inside the windowed field.
                let col = f.cursor.saturating_sub(win).min(field_w);
                self.comment_caret.set(Some((text_x + 4 + col as u16, y)));
            }
            let mut spans = vec![
                Span::styled("\u{2570} ", accent),
                Span::styled("\u{276f} ", accent),
            ];
            // The terminal's own caret marks the position (see
            // `comment_caret`); painting a block as well drew two.
            spans.push(Span::styled(draft, style));
            // Ignore is destructive (it closes the thread): red, so it reads
            // as the odd one out beside the accent-coloured chrome.
            spans.push(Span::styled(
                " \u{2715} Ignore ",
                Style::default()
                    .fg(Color::Red)
                    .bg(self.theme.sticky_scroll_bg()),
            ));
            spans.push(Span::styled("\u{256f}", accent));
            Line::from(spans)
        };
        buf.set_line(text_x, y, &line, text_width);
        // Ensure the block's background reaches the right edge even when a
        // span fell short (padding already covers the normal case).
        for x in text_x..text_x + text_width {
            if buf[(x, y)].symbol() == " " && buf[(x, y)].style().bg.is_none() {
                buf[(x, y)].set_style(body_st);
            }
        }
    }

    /// What a click at screen `(col, row)` hits inside a comment box:
    /// Ignore on the footer's ✕ Ignore cells, Reply on the rest of the
    /// footer, Body anywhere else in the block. None = not a box row.
    pub fn comment_box_hit(&self, col: u16, row: u16) -> Option<(u64, CommentHit)> {
        if self.comment_boxes.is_empty() {
            return None;
        }
        let inner = self.last_inner;
        if row < inner.y || col < inner.x {
            return None;
        }
        let VisRow::Box { box_idx, box_row } =
            *self.last_wrap_rows.get((row - inner.y) as usize)?
        else {
            return None;
        };
        let b = &self.comment_boxes[box_idx];
        let text_x = inner.x + self.last_gutter_width + 1;
        let w = self.visible_text_width();
        if box_row + 1 == self.comment_box_height(box_idx, w) {
            // Footer: the ` ✕ Ignore ╯` tail owns its cells.
            let rel = (col.saturating_sub(text_x)) as usize;
            if rel + IGNORE_TAIL_COLS >= w && rel < w {
                return Some((b.id, CommentHit::Ignore));
            }
            return Some((b.id, CommentHit::Reply));
        }
        Some((b.id, CommentHit::Body))
    }

    // -- Soft-wrap visual-row geometry ------------------------------------
    // In wrap mode a logical line maps to one or more visual rows. These
    // helpers convert between logical positions and the flattened visual-row
    // space the viewport scrolls over. They are only called on the wrap path;
    // the non-wrap path keeps its cheap one-row-per-line arithmetic.

    /// Wrap segments of a single logical line at the given text width.
    pub(super) fn line_segments(&self, line: usize, width: usize) -> Vec<(usize, usize)> {
        wrap_segments(self.lines.get(line).map_or("", String::as_str), width)
    }

    /// Number of visual rows a logical line occupies. Avoids allocating the
    /// segment vector for the common case of a line that already fits.
    pub(super) fn line_visual_rows(&self, line: usize, width: usize) -> usize {
        // A line inside a collapsed fold is not drawn: no rows. Counted, it
        // put Down/Up onto the hidden line (which then unfolded) and threw
        // the scrollbar and wheel off by the hidden rows.
        if self.is_line_hidden(line) {
            return 0;
        }
        if width == 0 {
            return 1;
        }
        let Some(text) = self.lines.get(line) else {
            return 1;
        };
        if text.is_ascii() && text.len() <= width && !text.as_bytes().contains(&b'\t') {
            return 1;
        }
        self.line_segments(line, width).len()
    }

    /// Fingerprint of the current collapsed-fold state so `WrapFenwick` and
    /// the sticky headers are rebuilt whenever folds open or close.
    pub fn wrap_fold_sig(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        if self.hidden_ranges.is_empty() {
            return 0;
        }
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.hidden_ranges.hash(&mut h);
        h.finish().max(1)
    }

    /// Ensure `self.wrap_fenwick` holds an up-to-date O(log N) Fenwick tree of
    /// per-line visual row counts for `width`, returning its cache slot (`0` or
    /// `1`). Keeps up to two active widths (`W` and `W - 1`) so scrollbar-probe
    /// frames never thrash each other.
    pub(super) fn ensure_wrap_fenwick(&self, width: usize) -> usize {
        let fold_sig = self.wrap_fold_sig();
        let n = self.lines.len();
        {
            let slots = self.wrap_fenwick.borrow();
            for (idx, slot) in slots.iter().enumerate() {
                if slot.as_ref().is_some_and(|wf| {
                    wf.width == width
                        && wf.edit_seq == self.edit_seq
                        && wf.fold_sig == fold_sig
                        && wf.counts.len() == n
                }) {
                    return idx;
                }
            }
        }
        let mut slots = self.wrap_fenwick.borrow_mut();
        // Reuse an empty or stale slot first; if both slots are fresh for
        // other widths, rotate slot 0 -> slot 1 and rebuild into slot 0.
        let target = if slots[0]
            .as_ref()
            .is_none_or(|wf| wf.edit_seq != self.edit_seq || wf.fold_sig != fold_sig)
        {
            0
        } else if slots[1]
            .as_ref()
            .is_none_or(|wf| wf.edit_seq != self.edit_seq || wf.fold_sig != fold_sig)
        {
            1
        } else {
            slots.swap(0, 1);
            0
        };
        let mut wf = slots[target].take().unwrap_or_default();
        wf.rebuild(n, width, self.edit_seq, fold_sig, |l| {
            self.line_visual_rows(l, width)
        });
        slots[target] = Some(wf);
        target
    }

    /// Update a single logical line in every fresh `self.wrap_fenwick` slot in
    /// O(log N) time after an in-place single-line edit (typing, backspace,
    /// delete). Only updates slots whose sequence matches `prev_seq` (the
    /// immediately preceding `edit_seq`), leaving stale trees untouched so
    /// structural or multi-step edits always trigger a full rebuild.
    pub(super) fn update_wrap_fenwick_line(&mut self, row: usize, prev_seq: u64) {
        let fold_sig = self.wrap_fold_sig();
        let n = self.lines.len();
        let widths: [Option<usize>; 2] = {
            let slots = self.wrap_fenwick.borrow();
            std::array::from_fn(|i| {
                slots[i].as_ref().and_then(|wf| {
                    (wf.edit_seq == prev_seq
                        && wf.fold_sig == fold_sig
                        && wf.counts.len() == n
                        && row < n)
                        .then_some(wf.width)
                })
            })
        };
        let new_rows: [Option<usize>; 2] =
            std::array::from_fn(|i| widths[i].map(|w| self.line_visual_rows(row, w)));
        let mut slots = self.wrap_fenwick.borrow_mut();
        for i in 0..2 {
            if let (Some(rows), Some(wf)) = (new_rows[i], slots[i].as_mut()) {
                wf.update_line(row, rows, self.edit_seq);
            }
        }
    }

    /// Visual rows of `line`'s whole group: its wrap segments plus the
    /// comment-box rows hanging under it. All flattened visual-row math
    /// (totals, viewport top, cursor row, decomposition) speaks group rows
    /// so boxes shift everything below them consistently.
    pub(super) fn group_visual_rows(&self, line: usize, width: usize) -> usize {
        if self.is_line_hidden(line) {
            return 0;
        }
        self.line_visual_rows(line, width) + self.box_rows_at_line(line, width)
    }

    /// Total visual rows across the whole buffer. Uses the O(log N)-maintained
    /// Fenwick tree total plus any comment boxes.
    pub(super) fn total_visual_rows(&mut self, width: usize) -> usize {
        let slot = self.ensure_wrap_fenwick(width);
        let text = self.wrap_fenwick.borrow()[slot]
            .as_ref()
            .map_or(0, |wf| wf.total);
        text + self.box_rows_between(0, self.lines.len(), width)
    }

    /// Visual-row index of the current viewport top `(scroll, scroll_sub)`.
    pub(super) fn top_visual_row(&self, width: usize) -> usize {
        let slot = self.ensure_wrap_fenwick(width);
        let text_before = self.wrap_fenwick.borrow()[slot]
            .as_ref()
            .map_or(0, |wf| wf.prefix_sum(self.scroll));
        text_before + self.box_rows_between(0, self.scroll, width) + self.scroll_sub
    }

    /// Visual-row index of the segment containing the cursor. A box under
    /// the cursor's own line renders below its segments, so only boxes on
    /// earlier lines shift the cursor.
    pub(super) fn cursor_visual_row(&self, width: usize) -> usize {
        let slot = self.ensure_wrap_fenwick(width);
        let text_before = self.wrap_fenwick.borrow()[slot]
            .as_ref()
            .map_or(0, |wf| wf.prefix_sum(self.cursor_row));
        let before = text_before + self.box_rows_between(0, self.cursor_row, width);
        before + self.segment_index_of_col(self.cursor_row, self.cursor_col, width)
    }

    /// Which segment of `line` holds character column `col`. A column sitting
    /// exactly on a wrap boundary belongs to the *next* segment (its start),
    /// matching where `cursor_screen_pos` paints the caret; only the true line
    /// end maps to the final segment. Keeping this predicate identical to the
    /// one in `cursor_screen_pos` is what keeps vertical motion consistent with
    /// where the caret actually renders.
    pub(super) fn segment_index_of_col(&self, line: usize, col: usize, width: usize) -> usize {
        let segs = self.line_segments(line, width);
        let line_len = self.line_char_len(line);
        segs.iter()
            .position(|&(s, e)| col >= s && (col < e || (col == e && e == line_len)))
            .unwrap_or(segs.len().saturating_sub(1))
    }

    /// Locate `(line, row_within_group)` for global visual row `target` in
    /// O(log N) using the Fenwick tree (falling back to box-aware search when
    /// comment boxes are present). Returns `None` if `target` is past the end.
    fn locate_visual_row(&self, target: usize, width: usize) -> Option<(usize, usize)> {
        let slot = self.ensure_wrap_fenwick(width);
        let n = self.lines.len();
        if n == 0 {
            return None;
        }
        if self.comment_boxes.is_empty() {
            let slots = self.wrap_fenwick.borrow();
            let wf = slots[slot].as_ref()?;
            return wf.find_line(target);
        }
        // Binary search over logical line index using O(log N) Fenwick prefix
        // sums + comment-box rows (comment boxes are sparse, typically < 10).
        let slots = self.wrap_fenwick.borrow();
        let wf = slots[slot].as_ref()?;
        let total = wf.total + self.box_rows_between(0, n, width);
        if target >= total {
            return None;
        }
        let mut lo = 0usize;
        let mut hi = n;
        while lo + 1 < hi {
            let mid = lo + (hi - lo) / 2;
            let start = wf.prefix_sum(mid) + self.box_rows_between(0, mid, width);
            if start <= target {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        // If `lo` is hidden (0 rows) and sits at the exact boundary `start == target`,
        // advance to the first visible line with group rows > 0.
        let mut line = lo;
        while line < n {
            let start = wf.prefix_sum(line) + self.box_rows_between(0, line, width);
            let group = wf.counts[line] as usize + self.box_rows_at_line(line, width);
            if group > 0 && start + group > target {
                return Some((line, target - start));
            }
            line += 1;
        }
        None
    }

    /// Point the viewport top at a global visual-row index, decomposing it back
    /// into `(scroll, scroll_sub)`. Parks at the last segment when `target`
    /// runs past the end of the buffer.
    pub(super) fn set_top_to_visual_row(&mut self, target: usize, width: usize) {
        if let Some((line, sub)) = self.locate_visual_row(target, width) {
            self.scroll = line;
            self.scroll_sub = sub;
            return;
        }
        self.scroll = self.lines.len().saturating_sub(1);
        self.scroll_sub = self.group_visual_rows(self.scroll, width).saturating_sub(1);
    }

    /// Logical `(line, char_col)` at the start of a global visual row -
    /// the inverse of `cursor_visual_row` for the row's first column. A
    /// target inside a line's comment-box region snaps to that line's last
    /// segment (a box row has no buffer position of its own).
    pub(super) fn logical_pos_at_visual_row(&self, target: usize, width: usize) -> (usize, usize) {
        if let Some((line, sub)) = self.locate_visual_row(target, width) {
            let segs = self.line_segments(line, width);
            let idx = sub.min(segs.len().saturating_sub(1));
            return (line, segs[idx].0);
        }
        (self.lines.len().saturating_sub(1), 0)
    }

    /// True when global visual row `target` falls inside a comment-box
    /// region (no buffer position). Cursor motion steps over these.
    pub(super) fn visual_row_is_box(&self, target: usize, width: usize) -> bool {
        if self.comment_boxes.is_empty() {
            return false;
        }
        let Some((line, sub)) = self.locate_visual_row(target, width) else {
            return false;
        };
        sub >= self.line_visual_rows(line, width)
    }

    /// Move the wrap viewport so the given visual row is at the top, clamped to
    /// the document, then pull the cursor into the new viewport so the render's
    /// cursor-visibility clamp doesn't immediately undo the scroll. Used by the
    /// wheel and the vertical scrollbar in wrap mode.
    pub(super) fn wrap_set_top(&mut self, top_target: usize) {
        let width = self.visible_text_width();
        let viewport = self.text_rows();
        if width == 0 || viewport == 0 {
            return;
        }
        let total = self.total_visual_rows(width);
        let new_top = top_target.min(total.saturating_sub(viewport));
        self.set_top_to_visual_row(new_top, width);
        let cursor_vrow = self.cursor_visual_row(width);
        let target_row = if cursor_vrow < new_top {
            Some(new_top)
        } else if cursor_vrow >= new_top + viewport {
            Some(new_top + viewport - 1)
        } else {
            None
        };
        if let Some(vrow) = target_row {
            let (line, col) = self.logical_pos_at_visual_row(vrow, width);
            self.cursor_row = line;
            self.cursor_col = col.min(self.line_char_len(line));
        }
        self.end_caret_action();
    }

    /// Land the caret inside the wrapped segment starting at `(line, seg_start)`
    /// at visual column `goal_col`, staying inside a non-final segment so the
    /// caret never hops onto the next screen row, and record `goal_col` as the
    /// carried vertical goal.
    fn wrap_land_on_goal(&mut self, line: usize, seg_start: usize, width: usize, goal_col: usize) {
        let Some(text) = self.lines.get(line) else {
            self.cursor_row = 0;
            self.cursor_col = 0;
            self.vertical_goal = Some((0, 0, goal_col));
            return;
        };
        let (s, e) = self
            .line_segments(line, width)
            .into_iter()
            .find(|&(s, _)| s == seg_start)
            .unwrap_or((seg_start, seg_start));
        self.cursor_row = line;
        // A non-final segment ends where the next begins: stay on its last
        // grapheme, or the caret would hop onto the next screen row.
        let limit = if e < self.line_char_len(line) {
            e.saturating_sub(1).max(s)
        } else {
            e
        };
        self.cursor_col = floor_grapheme_col(text, s.saturating_add(goal_col).min(limit));
        self.vertical_goal = Some((self.cursor_row, self.cursor_col, goal_col));
    }

    /// Page the wrap viewport to `top_target` while carrying the caret's
    /// visual column (matching non-wrap Page Up / Page Down). Wheel and
    /// scrollbar scrolling keep using [`Self::wrap_set_top`], which clears
    /// the carried column.
    pub(super) fn wrap_page_to(&mut self, top_target: usize) {
        let width = self.visible_text_width();
        let viewport = self.text_rows();
        if width == 0 || viewport == 0 {
            return;
        }
        let segs = self.line_segments(self.cursor_row, width);
        let seg_idx = self.segment_index_of_col(self.cursor_row, self.cursor_col, width);
        let seg_start = segs.get(seg_idx).map_or(0, |&(s, _)| s);
        let goal_col = self.vertical_goal_from(self.cursor_col.saturating_sub(seg_start));
        let total = self.total_visual_rows(width);
        let new_top = top_target.min(total.saturating_sub(viewport));
        self.set_top_to_visual_row(new_top, width);
        let cursor_vrow = self.cursor_visual_row(width);
        let target_row = if cursor_vrow < new_top {
            Some(new_top)
        } else if cursor_vrow >= new_top + viewport {
            Some(new_top + viewport - 1)
        } else {
            None
        };
        if let Some(vrow) = target_row {
            let (line, seg_start) = self.logical_pos_at_visual_row(vrow, width);
            self.wrap_land_on_goal(line, seg_start, width, goal_col);
        } else {
            self.vertical_goal = Some((self.cursor_row, self.cursor_col, goal_col));
        }
        self.last_edit_kind = None;
    }

    /// Move the cursor one visual row up (`dir = -1`) or down (`dir = 1`) in
    /// wrap mode, preserving the visual column within the row. Unlike the
    /// logical `move_up`/`move_down`, this steps through wrapped segments of a
    /// paragraph rather than skipping the whole logical line.
    pub(super) fn wrap_move_vertical(&mut self, dir: isize) {
        let width = self.visible_text_width().max(1);
        let segs = self.line_segments(self.cursor_row, width);
        let seg_idx = self.segment_index_of_col(self.cursor_row, self.cursor_col, width);
        let seg_start = segs.get(seg_idx).map_or(0, |&(s, _)| s);
        let goal_col = self.vertical_goal_from(self.cursor_col.saturating_sub(seg_start));
        let current = self.cursor_visual_row(width) as isize;
        let total = self.total_visual_rows(width) as isize;
        let mut target = current + dir;
        // Step over comment-box rows: the caret never enters a box.
        while target >= 0 && target < total && self.visual_row_is_box(target as usize, width) {
            target += dir;
        }
        if target < 0 || target >= total {
            return;
        }
        let (line, seg_start) = self.logical_pos_at_visual_row(target as usize, width);
        self.wrap_land_on_goal(line, seg_start, width, goal_col);
    }

    /// VS Code "View: Toggle Word Wrap" (Alt+Z): flip this buffer's soft-wrap
    /// state, overriding the language default until the file is reopened.
    pub fn toggle_wrap(&mut self) {
        let now = self.wrap_enabled();
        self.wrap_override = Some(!now);
        self.show_caret_after_wrap(now);
    }

    /// Wrapped lines have no sideways scroll, so when wrapping has just gone
    /// off (`wrapped` is how it was before), the view starts at column 0 and
    /// a caret far along a long line would be out of sight (#3312).
    fn show_caret_after_wrap(&mut self, wrapped: bool) {
        if wrapped && !self.wrap_enabled() {
            self.ensure_cursor_col_visible();
        }
    }

    /// Start of the wrapped row above the one that starts at `row_start`
    /// (a char column of the caret's line), on a grapheme boundary. `None`
    /// on the line's top row.
    pub(super) fn wrapped_row_above(&self, row_start: usize) -> Option<usize> {
        let width = self.visible_text_width().max(1);
        let segs = self.line_segments(self.cursor_row, width);
        let idx = segs.iter().position(|&(s, _)| s == row_start)?;
        let above = segs.get(idx.checked_sub(1)?)?.0;
        Some(floor_grapheme_col(&self.lines[self.cursor_row], above))
    }

    /// The `(start, end)` columns of the wrapped row holding the caret, or
    /// `None` with wrap off.
    pub(super) fn wrapped_row_of_cursor(&self) -> Option<(usize, usize)> {
        if !self.wrap_enabled() {
            return None;
        }
        let width = self.visible_text_width().max(1);
        let segs = self.line_segments(self.cursor_row, width);
        let idx = self.segment_index_of_col(self.cursor_row, self.cursor_col, width);
        segs.get(idx).copied()
    }
}

/// A character VS Code breaks a wrapped line *after* (a subset of its default
/// `editor.wordWrapBreakAfterCharacters` that matters for Latin/Markdown
/// prose): whitespace plus trailing punctuation, so the next word starts a
/// fresh visual row.
pub(super) fn is_wrap_break_after(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            ')' | ']' | '}' | '-' | '/' | ',' | '.' | ';' | ':' | '?' | '!'
        )
}

/// Soft-wrap a logical line into visual segments for word-wrap mode.
///
/// Each segment is a half-open `(start_char, end_char)` range over the chars
/// of `line`; the segments tile the line with no gaps or overlaps, so the
/// inverse maps (cursor -> screen, click -> cursor) stay exact. Breaks after
/// the last break-after character at or before `width` when one exists (word
/// wrap), and hard-breaks a single token longer than `width` at the column. A
/// line that already fits, an empty line, or `width == 0` yields one segment
/// so the line still occupies a row. Mirrors VS Code's monospace wrap: pick
/// the rightmost break opportunity within the column, else split the
/// over-long token.
pub(in crate::widgets) fn wrap_segments(line: &str, width: usize) -> Vec<(usize, usize)> {
    if width == 0 {
        return vec![(
            0,
            if line.is_ascii() {
                line.len()
            } else {
                line.chars().count()
            },
        )];
    }
    // Fast path for printable ASCII without tabs: every byte is 1 char and 1
    // display cell, skipping UAX #29 grapheme segmentation entirely.
    if line.is_ascii() && !line.bytes().any(|b| b == b'\t' || b < 0x20 || b == 0x7f) {
        let bytes = line.as_bytes();
        if bytes.len() <= width {
            return vec![(0, bytes.len())];
        }
        let mut segs = Vec::with_capacity(bytes.len() / width + 2);
        let mut start = 0usize;
        while start < bytes.len() {
            if bytes.len() - start <= width {
                segs.push((start, bytes.len()));
                return segs;
            }
            let hard_end = start + width;
            // Scan backwards from the hard limit for the rightmost break-after
            // byte (strictly past `start`, matching `end > start + 1`).
            let mut brk = None;
            let mut i = hard_end;
            while i > start + 1 {
                let b = bytes[i - 1];
                if b.is_ascii_whitespace()
                    || matches!(
                        b,
                        b')' | b']' | b'}' | b'-' | b'/' | b',' | b'.' | b';' | b':' | b'?' | b'!'
                    )
                {
                    brk = Some(i);
                    break;
                }
                i -= 1;
            }
            let end = brk.unwrap_or(hard_end);
            segs.push((start, end));
            start = end;
        }
        if segs.is_empty() {
            segs.push((0, 0));
        }
        return segs;
    }
    let mut segs = Vec::new();
    let (mut start, mut start_byte) = (0, 0);
    loop {
        // A wrapped row counts tab stops from its own left edge, so each row
        // is measured as text of its own ([`char_cells_from`]). One pass per
        // row and nothing kept per char: a huge one-line file wraps without
        // a table the size of the file.
        let row = &line[start_byte..];
        let (mut end, mut end_byte, mut used) = (start, start_byte, 0);
        // The rightmost break-after char so far, as the `(char, byte)` just
        // past it; never right at the row's start, so a row is never one
        // char by a break (or stalls).
        let mut brk = None;
        let mut fits = true;
        // The hard limit counts CELLS, as the renderer clips: counted in
        // chars, a row of wide (CJK) characters was twice as wide as the
        // pane and its second half was never shown on any row. At least one
        // char per row, so a char wider than the pane cannot stall.
        for ((at, c), (_, w)) in row.char_indices().zip(char_cells_from(row, 0)) {
            if used + w > width && end > start {
                fits = false;
                break;
            }
            used += w;
            end += 1;
            end_byte = start_byte + at + c.len_utf8();
            if end > start + 1 && is_wrap_break_after(c) {
                brk = Some((end, end_byte));
            }
        }
        if fits {
            segs.push((start, end));
            return segs;
        }
        (end, end_byte) = brk.unwrap_or((end, end_byte));
        segs.push((start, end));
        (start, start_byte) = (end, end_byte);
    }
}

/// Binary Indexed Tree (Fenwick tree) of wrapped visual-row counts per logical
/// line. Built in linear O(N) time on open/resize, updated in O(log N) on
/// single-line typing, and queried in O(log N) for prefix sums and binary-
/// lifting visual-row-to-line lookup.
#[derive(Debug, Default)]
pub(super) struct WrapFenwick {
    pub(super) width: usize,
    pub(super) edit_seq: u64,
    pub(super) fold_sig: u64,
    pub(super) total: usize,
    pub(super) counts: Vec<u32>,
    /// 1-indexed Fenwick tree (`bit.len() == counts.len() + 1`).
    bit: Vec<usize>,
}

impl WrapFenwick {
    pub(super) fn rebuild(
        &mut self,
        n: usize,
        width: usize,
        edit_seq: u64,
        fold_sig: u64,
        mut row_count: impl FnMut(usize) -> usize,
    ) {
        self.width = width;
        self.edit_seq = edit_seq;
        self.fold_sig = fold_sig;
        self.counts.clear();
        self.counts.reserve(n);
        self.bit.clear();
        self.bit.resize(n + 1, 0);
        let mut total = 0usize;
        for i in 0..n {
            let c = row_count(i);
            self.counts.push(c as u32);
            self.bit[i + 1] = c;
            total += c;
        }
        // Linear O(N) Fenwick construction.
        for i in 1..=n {
            let parent = i + (i & i.wrapping_neg());
            if parent <= n {
                self.bit[parent] += self.bit[i];
            }
        }
        self.total = total;
    }

    pub(super) fn update_line(&mut self, row: usize, new_count: usize, edit_seq: u64) {
        self.edit_seq = edit_seq;
        let old = self.counts[row] as usize;
        if old == new_count {
            return;
        }
        self.counts[row] = new_count as u32;
        let delta = new_count as isize - old as isize;
        self.total = self.total.wrapping_add_signed(delta);
        let n = self.counts.len();
        let mut i = row + 1;
        while i <= n {
            self.bit[i] = self.bit[i].wrapping_add_signed(delta);
            i += i & i.wrapping_neg();
        }
    }

    /// Total visual rows of logical lines `0..end_exclusive` in O(log N).
    pub(super) fn prefix_sum(&self, end_exclusive: usize) -> usize {
        let mut i = end_exclusive.min(self.counts.len());
        let mut sum = 0usize;
        while i > 0 {
            sum += self.bit[i];
            i &= i - 1;
        }
        sum
    }

    /// Find the first logical line whose cumulative visual-row span strictly
    /// exceeds `target`, returning `(line, target - prefix_sum(line))` in
    /// O(log N) via Fenwick binary lifting.
    pub(super) fn find_line(&self, target: usize) -> Option<(usize, usize)> {
        if target >= self.total || self.counts.is_empty() {
            return None;
        }
        let n = self.counts.len();
        let mut idx = 0usize;
        let mut acc = 0usize;
        let mut step = 1usize << (usize::BITS - 1 - n.leading_zeros());
        while step > 0 {
            let next = idx + step;
            if next <= n && acc + self.bit[next] <= target {
                acc += self.bit[next];
                idx = next;
            }
            step >>= 1;
        }
        if idx < n {
            Some((idx, target - acc))
        } else {
            None
        }
    }
}

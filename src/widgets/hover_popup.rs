use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Style},
    text::{Line, Span, Text},
    widgets::{Block, Borders, Clear, Paragraph, Widget, Wrap},
};

use std::cell::OnceCell;

use crate::highlight::{HiSpan, LangKind};
use crate::widgets::{popup_docs, surface};

const MIN_WIDTH: u16 = 20;
/// Compact tooltips (single-label button hints) shrink to fit their text
/// instead of reserving the 20-cell minimum an LSP type signature wants, so a
/// one-word hint like "Refresh" reads as a snug chip rather than a wide box.
const COMPACT_MIN_WIDTH: u16 = 3;
const MAX_WIDTH: u16 = 80;
/// The body's row floor. A taller screen lends a long hover up to half its
/// height (#1254); past that the popup scrolls and its border counts the
/// rows it hides.
const MAX_HEIGHT: u16 = 16;

pub struct HoverPopup {
    pub lines: Vec<String>,
    pub anchor: (u16, u16),
    /// Black theme: wear the orange→green gradient border instead of the
    /// legacy bright-blue. Set by the app before render from `popup_gradient`.
    pub theme: crate::theme::Theme,
    /// Shrink-to-fit width for short button hints. Cleared (false) for the
    /// LSP/diagnostic hover, which wants the wider minimum for readability.
    pub compact: bool,
    /// Wrapped rows scrolled off the top (#1254).
    pub scroll: u16,
    /// Where the popup last painted, so the mouse can tell it is over it.
    pub last_area: Rect,
    /// Whether the hover's last section is a language server's account of
    /// a symbol (see [`HoverPopup::about_symbol`]).
    symbol: bool,
    /// The code language the symbol's signature is coloured in; `None` for
    /// a file croft has no grammar for, whose signature takes the body ink.
    lang: Option<LangKind>,
    /// Only the server's Markdown is replaced with formatted rows.
    /// A diagnostic above it keeps all its original punctuation.
    markdown: Option<(usize, Vec<popup_docs::Row>)>,
    /// What each line is on a `surfaces` card, read the first time one is
    /// painted, so a frame neither re-reads the hover nor re-highlights its
    /// signature (and a boxed theme never pays for either).
    card: OnceCell<Vec<CardLine>>,
}

impl HoverPopup {
    pub fn new(text: String, anchor: (u16, u16)) -> Self {
        Self {
            lines: text.lines().map(|s| s.to_string()).collect(),
            anchor,
            theme: crate::theme::Theme::default(),
            compact: false,
            scroll: 0,
            last_area: Rect::default(),
            symbol: false,
            lang: None,
            markdown: None,
            card: OnceCell::new(),
        }
    }

    /// Attach the symbol description to the literal diagnostic prefix.
    pub fn about_symbol(mut self, lang: Option<LangKind>, doc: &lsp_types::MarkupContent) -> Self {
        self.symbol = true;
        self.lang = lang;
        if doc.kind == lsp_types::MarkupKind::Markdown {
            let start = self.lines.len().saturating_sub(doc.value.lines().count());
            self.markdown = Some((start, popup_docs::parse(doc, self.theme, lang)));
        }
        self
    }

    /// Scroll by `delta` wrapped rows, held between the first row and the
    /// one that puts the last line on the bottom row of `last_area`.
    pub fn scroll_by(&mut self, delta: i32) {
        let max = self.max_scroll(self.last_area);
        // A popup following its tail holds `u16::MAX`; count from the row
        // it really shows.
        let at = i32::from(self.scroll.min(max));
        self.scroll = (at + delta).clamp(0, i32::from(max)) as u16;
    }

    /// Where the `↓ N more lines` note sits on the bottom border, as painted
    /// last; `None` when the text ends in view. It is a button in a popup
    /// that follows its tail: clicking it jumps to the last line.
    pub fn more_note_rect(&self) -> Option<Rect> {
        let area = self.last_area;
        let max = self.max_scroll(area);
        let scroll = self.scroll.min(max);
        if max <= scroll {
            return None;
        }
        let width = note_label(area, '↓', max - scroll)?.chars().count() as u16;
        Some(Rect {
            x: area.right() - 2 - width,
            y: area.bottom().saturating_sub(1),
            width,
            height: 1,
        })
    }

    /// Where the `↑ N more lines` note sits on the top border; `None` at the
    /// first row. A button too: clicking it jumps to the first line.
    pub fn earlier_note_rect(&self) -> Option<Rect> {
        let area = self.last_area;
        let scroll = self.scroll.min(self.max_scroll(area));
        if scroll == 0 {
            return None;
        }
        let width = note_label(area, '↑', scroll)?.chars().count() as u16;
        Some(Rect {
            x: area.right() - 2 - width,
            y: area.y,
            width,
            height: 1,
        })
    }

    /// Scroll to the first line (and so stop following the end).
    pub fn jump_to_top(&mut self) {
        self.scroll = 0;
    }

    /// Scroll to the last line and keep following the end of the text.
    pub fn follow_tail(&mut self) {
        self.scroll = u16::MAX;
    }

    /// Replace the text while the popup is open (a streaming reasoning
    /// view). A popup scrolled to its last row keeps following the end;
    /// one the reader scrolled up stays where it is.
    pub fn set_text(&mut self, text: &str) {
        let following = self.scroll >= self.max_scroll(self.last_area);
        self.lines = text.lines().map(str::to_string).collect();
        self.markdown = None;
        self.card = OnceCell::new();
        if following {
            self.scroll = u16::MAX;
        }
    }

    /// Style the diagnostic and the symbol independently, at the final
    /// inner width for rule placement.
    fn body_lines(&self, inner_w: u16) -> Vec<Line<'_>> {
        let plain = match &self.markdown {
            Some((start, _)) => &self.lines[..*start],
            None => &self.lines,
        };
        let mut lines = if let Some(t) = crate::theme::tones(self.theme) {
            let roles = self.card.get_or_init(|| {
                read_card(plain, self.symbol && self.markdown.is_none(), self.lang)
            });
            card_lines(plain, roles, t, inner_w)
        } else {
            plain.iter().map(|l| Line::from(l.as_str())).collect()
        };
        if let Some((_, rows)) = &self.markdown {
            lines.extend(rows.iter().map(|r| r.line(self.theme, inner_w)));
        }
        lines
    }

    /// The body, wrapped as it is drawn; `area_for` measures this same
    /// paragraph, so the box always has the rows the text takes.
    fn paragraph(&self, inner_w: u16) -> Paragraph<'_> {
        Paragraph::new(Text::from(self.body_lines(inner_w))).wrap(Wrap { trim: false })
    }

    /// Rows the text takes once wrapped to `inner_w` cells.
    fn wrapped_rows(&self, inner_w: u16) -> u16 {
        let rows = self.paragraph(inner_w).line_count(inner_w.max(1));
        u16::try_from(rows).unwrap_or(u16::MAX)
    }

    /// How far a popup painted in `area` can scroll.
    fn max_scroll(&self, area: Rect) -> u16 {
        if area.width < 3 || area.height < 3 {
            return 0;
        }
        let shown = area.height - 2;
        self.wrapped_rows(area.width - 2).saturating_sub(shown)
    }

    /// A button-hint tooltip: same bordered box, but width hugs the label.
    pub fn new_compact(text: String, anchor: (u16, u16)) -> Self {
        Self {
            compact: true,
            ..Self::new(text, anchor)
        }
    }

    fn content_width(&self) -> u16 {
        self.body_lines(1)
            .iter()
            .map(|l| u16::try_from(l.width()).unwrap_or(u16::MAX))
            .max()
            .unwrap_or(0)
    }

    pub fn area_for(&self, viewport: Rect) -> Rect {
        let min_width = if self.compact {
            COMPACT_MIN_WIDTH
        } else {
            MIN_WIDTH
        };
        let width = self
            .content_width()
            .saturating_add(2)
            .clamp(min_width, MAX_WIDTH)
            .min(viewport.width);
        let inner_w = width.saturating_sub(2).max(1);
        let max_body = (viewport.height / 2).max(MAX_HEIGHT);
        let body = self.wrapped_rows(inner_w).clamp(1, max_body);
        let height = body.saturating_add(2);
        let (cx, cy) = self.anchor;
        let mut x = cx;
        let mut y = if cy >= height {
            cy - height
        } else {
            cy.saturating_add(1)
        };
        if x.saturating_add(width) > viewport.right() {
            x = viewport.right().saturating_sub(width);
        }
        if x < viewport.x {
            x = viewport.x;
        }
        if y.saturating_add(height) > viewport.bottom() {
            y = viewport.bottom().saturating_sub(height);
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

impl Widget for &HoverPopup {
    fn render(self, area: Rect, buf: &mut Buffer) {
        if let Some(t) = crate::theme::tones(self.theme) {
            if self.compact && self.lines.len() == 1 && area.height == 3 {
                paint_pill(buf, area, &self.lines[0], t);
            } else {
                self.render_card(area, buf, t);
            }
            return;
        }
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(self.theme.ui(Color::Rgb(0x4e, 0x9a, 0xff))))
            .style(Style::default().bg(self.theme.ui(Color::Rgb(0x1e, 0x21, 0x2a))));
        let max = self.max_scroll(area);
        let scroll = self.scroll.min(max);
        let para = self
            .paragraph(area.width.saturating_sub(2))
            .block(block)
            .style(Style::default().fg(self.theme.ui(Color::Rgb(0xd0, 0xd6, 0xe0))))
            .scroll((scroll, 0));
        Widget::render(Clear, area, buf);
        para.render(area, buf);
        if self.theme.framed_overlays() {
            crate::widgets::surface::paint_overlay_frame(buf, area, self.theme);
        }
        // Painted after the gradient, which redraws the border glyphs.
        let marker = Style::default().fg(self.theme.ui(Color::Rgb(0xd0, 0xd6, 0xe0)));
        if scroll > 0 {
            paint_border_note(buf, area, area.y, '↑', scroll, marker);
        }
        if max > scroll {
            let y = area.bottom().saturating_sub(1);
            paint_border_note(buf, area, y, '↓', max - scroll, marker);
        }
    }
}

impl HoverPopup {
    /// The hover as a `surfaces` theme draws it: a quiet card (a hover never
    /// takes the keyboard, so its edge carries no accent lip) on the raised
    /// tone, with a type ramp instead of one grey (see [`CardLine`]), and
    /// the section divider a rule in the rim across the whole card. One
    /// styled line per text line, so the wrapping `area_for` measures is
    /// the wrapping drawn. The card's shadow keeps off the anchor's row: a
    /// hover placed just above a symbol must not dim the symbol.
    fn render_card(&self, area: Rect, buf: &mut Buffer, t: crate::theme::Tones) {
        let inner_w = area.width.saturating_sub(2);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(t.rim()))
            .style(Style::default().bg(t.raised()));
        let max = self.max_scroll(area);
        let scroll = self.scroll.min(max);
        let para = self
            .paragraph(inner_w)
            .block(block)
            .style(Style::default().fg(t.text()))
            .scroll((scroll, 0));
        Widget::render(Clear, area, buf);
        para.render(area, buf);
        surface::paint_anchored_frame(buf, area, self.theme, self.anchor.1, true);
        // A divider row carries on through the card's side edges, so the
        // rule meets the rim instead of stopping a cell short of it.
        if area.width >= 3 {
            let (left, right) = (area.x, area.right() - 1);
            for y in area.y + 1..area.bottom().saturating_sub(1) {
                let rule = (left + 1..right).all(|x| {
                    let cell = &buf[(x, y)];
                    cell.symbol() == "─" && cell.fg == t.rim()
                });
                if rule {
                    for x in [left, right] {
                        buf[(x, y)].set_symbol("─").set_fg(t.rim());
                    }
                }
            }
        }
        let marker = Style::default().fg(t.muted());
        if scroll > 0 {
            paint_border_note(buf, area, area.y, '↑', scroll, marker);
        }
        if max > scroll {
            let y = area.bottom().saturating_sub(1);
            paint_border_note(buf, area, y, '↓', max - scroll, marker);
        }
    }
}

/// The rule the app puts between a diagnostic and the language hover
/// (`compose_hover`); a `surfaces` card draws it across its whole width.
const DIVIDER: &str = "────────";

/// Body prose on a `surfaces` card: between the body ink and the muted one,
/// so the signature above it leads and the docs still read at length.
pub(crate) fn prose_ink(t: crate::theme::Tones) -> Color {
    crate::gradient::rgb_color(crate::gradient::lerp_rgb(t.muted, t.text, 0.5))
}

/// What one line of a `surfaces` hover card is, and so which ink it takes.
#[derive(Debug, Clone)]
enum CardLine {
    /// A section's first line outside a code fence (a problem's message,
    /// a debug value): the strong ink.
    Headline,
    /// Documentation and other running text: the prose ink.
    Prose,
    /// A Markdown code fence's marker line: faint.
    Fence,
    /// Code: a fenced block, or a symbol's signature, coloured by `spans`
    /// over the line's bytes; with none, the body ink.
    Code(Vec<HiSpan>),
    /// The module or crate a symbol lives in, above its signature: muted,
    /// so the signature leads.
    Path,
    /// The rule between a problem and the symbol's hover, across the card
    /// and into its edges.
    Divider,
    /// A blank line between a symbol's signature and its docs (or a
    /// Markdown `---`) drawn as a hairline of `glyph` in the rim, inset from
    /// the edges so it reads as a pause inside the card, not a seam.
    Rule(&'static str),
}

/// Whether `line` opens or closes a Markdown code fence.
fn is_fence(line: &str) -> bool {
    line.trim_start().starts_with("```")
}

/// Whether `line` is blank (a paragraph break).
fn is_blank(line: &str) -> bool {
    line.trim().is_empty()
}

/// Whether `line` reads as the module path a language server puts above a
/// signature (`wordcount`, `core::str`, `std::collections::hash_map`): one
/// word of identifier characters joined by `::`, `.` or `/`. A signature
/// always has a space or a bracket, so it never passes.
pub(super) fn is_path_line(line: &str) -> bool {
    let l = line.trim();
    !l.is_empty()
        && l.chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | ':' | '.' | '/' | '-' | '@'))
}

/// How the lines of a hover read on a `surfaces` card. Every section but a
/// symbol's (a problem's message, a debug value, a note) is a headline and
/// prose, its fenced code in the body ink; with `symbol`, the last section
/// (after the last divider) is read by [`read_plain_symbol`].
fn read_card(lines: &[String], symbol: bool, lang: Option<LangKind>) -> Vec<CardLine> {
    let symbol_from = if symbol {
        lines
            .iter()
            .rposition(|l| l == DIVIDER)
            .map_or(0, |i| i + 1)
    } else {
        lines.len()
    };
    let mut out = Vec::with_capacity(lines.len());
    let mut in_fence = false;
    let mut headline = true;
    for l in &lines[..symbol_from] {
        out.push(if l == DIVIDER {
            headline = true;
            CardLine::Divider
        } else if is_fence(l) {
            in_fence = !in_fence;
            headline = false;
            CardLine::Fence
        } else if in_fence {
            CardLine::Code(Vec::new())
        } else if headline && !is_blank(l) {
            headline = false;
            CardLine::Headline
        } else {
            CardLine::Prose
        });
    }
    out.extend(read_plain_symbol(&lines[symbol_from..], lang));
    out
}

/// A plain-text symbol hover. Servers lay it out as paragraphs: an
/// optional one-line module path, the signature, then the docs. Where a
/// server's Markdown had a `---` rule (rust-analyzer between signature and
/// docs), its plain text leaves two blank lines, so the paragraphs before
/// the first double gap are the header; without one, the header is the
/// first paragraph, or a path-like line and the paragraph after it. The
/// gap after the header becomes the hairline, centred in it.
fn read_plain_symbol(lines: &[String], lang: Option<LangKind>) -> Vec<CardLine> {
    let mut roles = vec![CardLine::Prose; lines.len()];
    // Paragraphs as (first line, end, blank lines before it).
    let mut paras: Vec<(usize, usize, usize)> = Vec::new();
    let mut blanks = 0;
    for (i, l) in lines.iter().enumerate() {
        if is_blank(l) {
            blanks += 1;
            continue;
        }
        match paras.last_mut() {
            Some(p) if p.1 == i => p.1 = i + 1,
            _ => paras.push((i, i + 1, blanks)),
        }
        blanks = 0;
    }
    let Some(&(first, first_end, _)) = paras.first() else {
        return roles;
    };
    let one_line = first_end - first == 1;
    let header = match paras.iter().skip(1).position(|p| p.2 >= 2) {
        Some(k) => k + 1,
        None if one_line && paras.len() > 1 && paras[1].2 == 1 && is_path_line(&lines[first]) => 2,
        None => 1,
    };
    let path = header > 1 && one_line;
    for (n, &(start, end, _)) in paras[..header].iter().enumerate() {
        if n == 0 && path {
            roles[start] = CardLine::Path;
            continue;
        }
        for (i, spans) in (start..end).zip(highlight_block(&lines[start..end], lang)) {
            roles[i] = CardLine::Code(spans);
        }
    }
    if let Some(&(docs, _, gap)) = paras.get(header).filter(|p| p.2 > 0) {
        // An odd gap has a middle row for a centred line; an even one puts
        // a bottom-hugging eighth block on the row above the middle, so the
        // line sits on the boundary halfway between signature and docs.
        let (row, glyph) = if gap % 2 == 1 {
            (docs - gap + gap / 2, "\u{2500}")
        } else {
            (docs - gap + gap / 2 - 1, "\u{2581}")
        };
        roles[row] = CardLine::Rule(glyph);
    }
    roles
}

/// Syntax spans for a block of code lines in `lang`, one list per line;
/// all empty when the language is unknown, so the block keeps the body ink.
/// A hover's block is a few lines, so one grammar pass is cheap, and the
/// card caches the result.
fn highlight_block(lines: &[String], lang: Option<LangKind>) -> Vec<Vec<HiSpan>> {
    let Some(kind) = lang else {
        return vec![Vec::new(); lines.len()];
    };
    let text = lines.join("\n");
    let starts = crate::highlight::compute_line_starts(text.as_bytes());
    let mut registry = crate::highlight::LangRegistry::new();
    let mut spans = crate::highlight::highlight_text(&mut registry, kind, text.as_bytes(), &starts);
    spans.resize(lines.len(), Vec::new());
    spans
}

/// The hover's `lines` styled for a `surfaces` card `inner_w` cells wide,
/// each as its [`CardLine`] says. A divider grows to the card's width and a
/// hairline to one cell short of it, so each still takes exactly one row.
fn card_lines(
    lines: &[String],
    roles: &[CardLine],
    t: crate::theme::Tones,
    inner_w: u16,
) -> Vec<Line<'static>> {
    let ink = |l: &str, fg: Color| Line::from(Span::styled(l.to_string(), Style::default().fg(fg)));
    lines
        .iter()
        .zip(roles)
        .map(|(l, role)| match role {
            CardLine::Divider => ink(&"─".repeat(usize::from(inner_w.max(1))), t.rim()),
            CardLine::Rule(glyph) => ink(
                &glyph.repeat(usize::from(inner_w.saturating_sub(1))),
                t.rim(),
            ),
            CardLine::Fence => ink(l, t.faint()),
            CardLine::Code(spans) if !spans.is_empty() => {
                Line::from(crate::markdown::code_line_spans(l, spans, t.text()))
            }
            CardLine::Code(_) => ink(l, t.text()),
            CardLine::Headline => ink(l, t.strong()),
            CardLine::Path => ink(l, t.muted()),
            CardLine::Prose => ink(l, prose_ink(t)),
        })
        .collect()
}

/// A one-line tooltip on a `surfaces` theme: a pill on the raised tone with
/// half-block caps, on the middle row of the 3-row `area` that placement and
/// the hit tests measure. The rows above and below are left as they are, so
/// a hint reads as a label beside what it names rather than a boxed card.
fn paint_pill(buf: &mut Buffer, area: Rect, label: &str, t: crate::theme::Tones) {
    let area = area.intersection(buf.area);
    if area.width < 3 || area.height < 2 {
        return;
    }
    let y = area.y + 1;
    let fill = t.raised();
    let body = Rect::new(area.x + 1, y, area.width - 2, 1);
    Widget::render(Clear, body, buf);
    buf.set_style(body, Style::default().bg(fill));
    buf.set_stringn(
        body.x,
        y,
        label,
        usize::from(body.width),
        Style::default().fg(t.text()).bg(fill),
    );
    // The caps keep the background beneath them, so the pill's ends round
    // off against whatever surface the hint floats over.
    for (x, cap) in [(area.x, "\u{2590}"), (area.right() - 1, "\u{258c}")] {
        let cell = &mut buf[(x, y)];
        cell.set_symbol(cap);
        cell.set_fg(fill);
        cell.modifier = ratatui::style::Modifier::empty();
    }
}

/// Write ` arrow count more lines ` into the border row `y`, right-aligned
/// inside the corners, falling back to ` arrow count ` on a narrow popup.
fn paint_border_note(buf: &mut Buffer, area: Rect, y: u16, arrow: char, count: u16, style: Style) {
    let Some(label) = note_label(area, arrow, count) else {
        return;
    };
    let x = area.right() - 2 - label.chars().count() as u16;
    buf.set_string(x, y, label, style);
}

/// The text of a border note that fits `area`: the long form, else the short.
fn note_label(area: Rect, arrow: char, count: u16) -> Option<String> {
    let long = format!(" {arrow} {count} more lines ");
    let short = format!(" {arrow} {count} ");
    [long, short]
        .into_iter()
        .find(|l| area.width >= l.chars().count() as u16 + 4)
}

#[cfg(test)]
mod tests {
    use super::*;

    const VP: Rect = Rect {
        x: 0,
        y: 0,
        width: 80,
        height: 24,
    };

    /// rust-analyzer's plain-text hover: the crate, a blank line, the
    /// signature, two blank lines where its Markdown had a `---`, the docs.
    const RA_HOVER: &str =
        "wordcount\n\nfn word_counts(text: &str) -> usize\n\n\nCount how often each word appears.";

    fn numbered(n: usize) -> String {
        (1..=n)
            .map(|i| format!("line {i} of the hover docs"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn row_text(buf: &Buffer, area: Rect, y: u16) -> String {
        (area.left()..area.right())
            .map(|x| buf[(x, y)].symbol())
            .collect()
    }

    fn painted(p: &HoverPopup, vp: Rect) -> (Rect, Buffer) {
        let area = p.area_for(vp);
        let mut buf = Buffer::empty(vp);
        p.render(area, &mut buf);
        (area, buf)
    }

    fn loch() -> crate::theme::Theme {
        crate::theme::Theme::from_id("loch")
    }

    fn lines(text: &str) -> Vec<String> {
        text.lines().map(str::to_string).collect()
    }

    /// `area_for` respects compact vs default width floors, flips above/below
    /// the anchor, clamps to the right edge, and scales height between
    /// `MAX_HEIGHT` and half the viewport (#1254).
    #[test]
    fn area_for_placement_sizing_and_clamping() {
        let wide = HoverPopup::new("Refresh".into(), (10, 12)).area_for(VP);
        let compact = HoverPopup::new_compact("Refresh".into(), (10, 12)).area_for(VP);
        assert_eq!(
            wide.width, MIN_WIDTH,
            "default hover keeps the 20-cell floor"
        );
        assert_eq!(
            compact.width,
            "Refresh".len() as u16 + 2,
            "compact hint hugs the label plus its two border cells"
        );
        assert!(compact.width < wide.width);

        // Above anchor when room exists, and always non-empty within viewport.
        let tall_vp = Rect::new(0, 0, 80, 40);
        let above = HoverPopup::new("fn foo(x: i32) -> i32".into(), (10, 15)).area_for(tall_vp);
        assert!(above.width > 0 && above.height > 0);
        assert!(above.x >= tall_vp.x && above.right() <= tall_vp.right());
        assert!(above.y >= tall_vp.y && above.bottom() <= 15);

        // Near top edge: flips below anchor; multi-line input splits lines.
        let multi = HoverPopup::new("a\nb\nc\nd".into(), (10, 0));
        assert_eq!(multi.lines, ["a", "b", "c", "d"]);
        let below = multi.area_for(tall_vp);
        assert!(below.y >= 1, "flips below row 0, got y {}", below.y);

        // Near right edge: clamps inside viewport.
        let right = HoverPopup::new(
            "a very long signature line that would overflow the viewport".into(),
            (78, 10),
        )
        .area_for(VP);
        assert!(
            right.right() <= VP.right(),
            "must not spill past the right edge"
        );

        // Short screen keeps MAX_HEIGHT floor; tall screen grows up to vp.height / 2.
        let short_screen = HoverPopup::new(numbered(40), (10, 23)).area_for(VP);
        assert_eq!(short_screen.height - 2, MAX_HEIGHT);
        let big_vp = Rect::new(0, 0, 160, 45);
        let tall_screen = HoverPopup::new(numbered(40), (10, 44)).area_for(big_vp);
        assert!(
            tall_screen.height - 2 > MAX_HEIGHT && tall_screen.height - 2 <= big_vp.height / 2,
            "half of a 45-row screen is more than {MAX_HEIGHT} rows, got {}",
            tall_screen.height - 2
        );
    }

    /// #1526: `area_for` reserves the exact rows word-wrap needs (keeping trailing
    /// words and long debug value types in view) without adding extra rows when
    /// text breaks evenly or exceeds the viewport height cap.
    #[test]
    fn area_for_word_wrap_sizing() {
        let vp = Rect::new(0, 0, 120, 40);
        let line = format!("{} {} {}", "a".repeat(60), "b".repeat(60), "c".repeat(30));
        let p = HoverPopup::new(line, (10, 30));
        let (a, buf) = painted(&p, vp);
        assert_eq!(a.width, MAX_WIDTH);
        assert_eq!(a.height, 3 + 2, "three wrapped rows plus the border");
        let text: String = (a.y..a.bottom())
            .map(|y| row_text(&buf, a, y))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text.contains(&"c".repeat(30)),
            "the last word is shown:\n{text}"
        );

        let value = format!("eyJhbGciOiJIUzI1NiJ9.{}", "a".repeat(117));
        let dbg = HoverPopup::new(format!("token = '{value}': str"), (10, 30));
        let (da, dbuf) = painted(&dbg, vp);
        let last_row = row_text(&dbuf, da, da.bottom() - 2);
        assert!(last_row.contains("': str"), "{last_row:?}");

        // Negative: even wrap, short lines, and capped long docs take no extra rows.
        let tall = Rect::new(0, 0, 120, 60);
        assert_eq!(
            HoverPopup::new("x".repeat(156), (10, 50))
                .area_for(tall)
                .height,
            2 + 2,
            "156 chars in 78-wide rows"
        );
        assert_eq!(
            HoverPopup::new("fn a()\nfn b()\nfn c()".into(), (10, 50))
                .area_for(tall)
                .height,
            3 + 2
        );
        assert_eq!(
            HoverPopup::new(["word"; 40].join("\n"), (10, 50))
                .area_for(tall)
                .height,
            (tall.height / 2).max(MAX_HEIGHT) + 2
        );
    }

    /// Boxed hover rendering clears underlying cells, omits scroll markers when
    /// content fits, clamps scrolling across the full range, and shortens the
    /// hidden-line count on narrow popups (#1254).
    #[test]
    fn boxed_render_clears_underlay_and_handles_scrolling_markers() {
        // Clears editor cells underneath the popup.
        let area = Rect::new(0, 0, 30, 6);
        let mut buf = Buffer::empty(area);
        for y in area.top()..area.bottom() {
            for x in area.left()..area.right() {
                buf[(x, y)].set_char('#');
            }
        }
        let simple = HoverPopup::new("fn foo()".into(), (0, 0));
        simple.render(area, &mut buf);
        for y in area.top()..area.bottom() {
            for x in area.left()..area.right() {
                assert_ne!(
                    buf[(x, y)].symbol().chars().next().unwrap_or(' '),
                    '#',
                    "cell ({x},{y}) still shows editor text"
                );
            }
        }

        // Hover that fits does not scroll and draws no markers.
        let mut fits = HoverPopup::new(numbered(5), (10, 23));
        fits.last_area = fits.area_for(VP);
        assert_eq!(fits.last_area.height, 7, "five lines and two borders");
        fits.scroll_by(3);
        assert_eq!(fits.scroll, 0, "nothing to scroll to");
        let (fa, fbuf) = painted(&fits, VP);
        for y in fa.top()..fa.bottom() {
            assert!(!row_text(&fbuf, fa, y).contains("more lines"));
        }

        // Overflowing hover shows bottom count, scrolls down/to-end/to-top cleanly.
        let mut p = HoverPopup::new(numbered(40), (10, 23));
        p.last_area = p.area_for(VP);
        let shown = p.last_area.height - 2;
        let (a0, buf0) = painted(&p, VP);
        let bottom0 = row_text(&buf0, a0, a0.bottom() - 1);
        assert!(
            bottom0.contains(&format!("↓ {} more lines", 40 - shown)),
            "the bottom border must count the cut lines, got {bottom0:?}"
        );

        p.scroll_by(5);
        assert_eq!(p.scroll, 5);
        let (a5, buf5) = painted(&p, VP);
        let first = row_text(&buf5, a5, a5.y + 1);
        assert!(
            first.contains("line 6 "),
            "row one shows line 6, got {first:?}"
        );
        let top = row_text(&buf5, a5, a5.y);
        assert!(top.contains("↑ 5 more lines"), "got {top:?}");

        p.scroll_by(1000);
        assert_eq!(p.scroll, 40 - shown, "the last line sits on the bottom row");
        let (ae, bufe) = painted(&p, VP);
        let last = row_text(&bufe, ae, ae.bottom() - 2);
        assert!(last.contains("line 40 "), "got {last:?}");
        assert!(!row_text(&bufe, ae, ae.bottom() - 1).contains("more lines"));

        p.scroll_by(-1000);
        assert_eq!(p.scroll, 0);

        // Narrow overflowing hover keeps the count without the words.
        let narrow = (1..=40)
            .map(|i| i.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        let np = HoverPopup::new(narrow, (10, 23));
        let (na, nbuf) = painted(&np, VP);
        assert_eq!(na.width, MIN_WIDTH);
        let nbottom = row_text(&nbuf, na, na.bottom() - 1);
        assert!(nbottom.contains(" ↓ 24 "), "got {nbottom:?}");
    }

    /// `read_card` classifies plain-text symbol hovers into
    /// path, highlighted signature, hairline rule, and prose, while keeping
    /// non-symbol sections (and diagnostics above a divider) on the plain ramp.
    #[test]
    fn read_card_classifies_plain_symbol_hovers_and_literal_tooltips() {
        let roles = read_card(&lines(RA_HOVER), true, Some(LangKind::Rust));
        assert!(matches!(roles[0], CardLine::Path));
        assert!(matches!(roles[1], CardLine::Prose));
        assert!(matches!(&roles[2], CardLine::Code(spans) if !spans.is_empty()));
        assert!(matches!(roles[3], CardLine::Rule("\u{2581}")));
        assert!(matches!(roles[4], CardLine::Prose));
        assert!(matches!(roles[5], CardLine::Prose));

        // One blank line between signature and docs: centred rule; first paragraph
        // has spaces so it is the signature, not a module path.
        let roles = read_card(
            &lines("def count(s: str) -> int\n\nCount words."),
            true,
            Some(LangKind::Python),
        );
        assert!(matches!(&roles[0], CardLine::Code(_)));
        assert!(matches!(roles[1], CardLine::Rule("\u{2500}")));
        assert!(matches!(roles[2], CardLine::Prose));

        // Path-like line straight above signature, with no docs and no grammar.
        let roles = read_card(
            &lines("core::str\n\npub fn len(&self) -> usize"),
            true,
            None,
        );
        assert!(matches!(roles[0], CardLine::Path));
        assert!(
            matches!(&roles[2], CardLine::Code(spans) if spans.is_empty()),
            "no grammar: the body ink"
        );

        // Keyword hover before a double gap is code, not a path.
        let roles = read_card(&lines("fn\n\n\nA function."), true, Some(LangKind::Rust));
        assert!(matches!(&roles[0], CardLine::Code(_)), "not a path");
        assert!(matches!(roles[3], CardLine::Prose));

        // Fenced Markdown symbol hover with a diagnostic above the divider.
        let fenced = format!(
            "Error: bad\n{DIVIDER}\n```rust\nwordcount\n```\n\n```rust\nfn f() -> u8\n```\n---\nDocs."
        );
        // Without `about_symbol` the same text keeps the plain ramp.
        let roles = read_card(&lines(&fenced), false, None);
        assert!(matches!(roles[2], CardLine::Fence));
        assert!(matches!(&roles[7], CardLine::Code(spans) if spans.is_empty()));
        assert!(matches!(roles[10], CardLine::Prose));
    }

    /// Croft Loch: a hover card uses a quiet rim (no accent lip), strong headlines
    /// with prose ink and a full-width divider into its edges, and keeps its drop
    /// shadow off the hovered anchor row while still casting a side shadow.
    #[test]
    fn croft_loch_card_type_ramp_and_anchor_shadow() {
        let theme = loch();
        let t = crate::theme::tones(theme).unwrap();
        let text = format!("Error: bad\n{DIVIDER}\nfn foo() -> u8\ndocs here");
        let mut p = HoverPopup::new(text, (10, 20));
        p.theme = theme;
        let (area, buf) = painted(&p, VP);
        assert_eq!(buf[(area.x, area.y)].symbol(), "\u{2594}");
        assert_eq!(buf[(area.x, area.y)].fg, t.raised(), "no accent lip");
        assert_eq!(buf[(area.x + 1, area.y + 1)].fg, t.strong(), "headline");
        assert_eq!(buf[(area.x + 1, area.y + 1)].bg, t.raised());
        for x in area.x..area.right() {
            assert_eq!(buf[(x, area.y + 2)].symbol(), "─", "({x}) the rule spans");
            assert_eq!(buf[(x, area.y + 2)].fg, t.rim());
        }
        assert_eq!(
            buf[(area.x + 1, area.y + 3)].fg,
            t.strong(),
            "a new section"
        );
        assert_eq!(buf[(area.x + 1, area.y + 4)].fg, prose_ink(t));

        // Shadow keeps off the hovered line directly beneath the card.
        let mut anchored = HoverPopup::new("fn foo() -> u8\nDocs.".into(), (10, 12));
        anchored.theme = theme;
        let a = anchored.area_for(VP);
        assert_eq!(a.bottom(), 12, "the card ends right above its line");
        let mut lit = Buffer::empty(VP);
        lit.set_style(VP, Style::default().fg(t.text()).bg(t.chrome()));
        anchored.render(a, &mut lit);
        for x in VP.left()..VP.right() {
            assert_eq!(lit[(x, 12)].bg, t.chrome(), "({x}, 12) not shaded");
            assert_eq!(lit[(x, 12)].fg, t.text());
        }
        assert_ne!(
            lit[(a.right(), a.y + 1)].bg,
            t.chrome(),
            "the side shadow still falls"
        );
    }

    /// Croft Loch: a one-line tooltip is a pill on the middle row of the
    /// same 3-row area (placement and hit tests unchanged), with half-block
    /// caps and nothing drawn above or below it.
    #[test]
    fn croft_loch_compact_tooltip_is_a_one_row_pill() {
        let theme = loch();
        let t = crate::theme::tones(theme).unwrap();
        let mut p = HoverPopup::new_compact("Refresh".into(), (10, 12));
        p.theme = theme;
        let area = p.area_for(VP);
        assert_eq!((area.width, area.height), (9, 3));
        let mut buf = Buffer::empty(VP);
        buf.set_string(area.x, area.y, "#########", Style::default());
        p.render(area, &mut buf);
        let y = area.y + 1;
        assert_eq!(buf[(area.x, y)].symbol(), "\u{2590}");
        assert_eq!(buf[(area.x, y)].fg, t.raised());
        assert_eq!(buf[(area.right() - 1, y)].symbol(), "\u{258c}");
        assert_eq!(row_text(&buf, area, y), "\u{2590}Refresh\u{258c}");
        assert_eq!(buf[(area.x + 1, y)].bg, t.raised());
        assert_eq!(buf[(area.x + 1, y)].fg, t.text());
        assert_eq!(row_text(&buf, area, area.y), "#########", "row above kept");
    }

    /// #1027: the rows measured for both the box and the card are the
    /// rendered rows. Only the Markdown part loses its punctuation.
    #[test]
    fn markdown_signature_and_jsdoc_share_the_rendered_height_on_both_themes() {
        use ratatui::style::Modifier;
        let doc = lsp_types::MarkupContent {
            kind: lsp_types::MarkupKind::Markdown,
            value: "```typescript\nclass Cart {}\n```\n\n*@param* `lines` **items** [docs](https://example.org)".into(),
        };
        for theme in [loch(), crate::theme::Theme::from_id("black")] {
            let mut p = HoverPopup::new(format!("Error: `*a*`\n{DIVIDER}\n{}", doc.value), (3, 12));
            p.theme = theme;
            let p = p.about_symbol(None, &doc);
            let (area, buf) = painted(&p, VP);
            assert_eq!(area.height, 7);
            assert_eq!(p.max_scroll(area), 0);
            let (x, y) = (area.x + 1, area.y + 1);
            assert!(row_text(&buf, area, y).contains("Error: `*a*`"));
            assert!(row_text(&buf, area, y + 2).contains("class Cart {}"));
            assert_ne!(
                buf[(x, y + 2)].fg,
                buf[(x + 6, y + 2)].fg,
                "use the fence grammar"
            );
            assert!(row_text(&buf, area, y + 3).contains("────────"));
            let y = y + 4;
            let docs = row_text(&buf, area, y);
            assert!(docs.contains("@param lines items docs"), "{docs:?}");
            for (word, modifier) in [
                ("@param", Modifier::ITALIC),
                ("lines", Modifier::BOLD),
                ("items", Modifier::BOLD),
                ("docs", Modifier::UNDERLINED),
            ] {
                let col = docs[..docs.find(word).unwrap()].chars().count() as u16;
                assert!(buf[(area.x + col, y)].modifier.contains(modifier), "{word}");
            }
        }
    }

    /// Croft Loch: a symbol hover's card inks the path muted, colours the
    /// signature as code, rules a hairline in the rim one cell short of the
    /// card's width, and sets the docs in the prose ink; its size is what
    /// the plain text measures.
    #[test]
    fn croft_loch_symbol_hover_is_typeset() {
        let theme = loch();
        let t = crate::theme::tones(theme).unwrap();
        let mut p = HoverPopup::new(RA_HOVER.into(), (10, 20)).about_symbol(
            Some(LangKind::Rust),
            &lsp_types::MarkupContent {
                kind: lsp_types::MarkupKind::PlainText,
                value: RA_HOVER.into(),
            },
        );
        p.theme = theme;
        let plain = HoverPopup::new(RA_HOVER.into(), (10, 20));
        let (area, buf) = painted(&p, VP);
        assert_eq!(area, plain.area_for(VP), "sized as before");
        let (x, y) = (area.x + 1, area.y + 1);
        assert_eq!(buf[(x, y)].fg, t.muted(), "path");
        assert!(row_text(&buf, area, y + 2).contains("fn word_counts(text: &str) -> usize"));
        assert_ne!(
            buf[(x, y + 2)].fg,
            buf[(x + 3, y + 2)].fg,
            "`fn` and `word_counts` in their own colours"
        );
        let inner_w = area.width - 2;
        for i in 0..inner_w - 1 {
            assert_eq!(buf[(x + i, y + 3)].symbol(), "\u{2581}");
            assert_eq!(buf[(x + i, y + 3)].fg, t.rim());
        }
        assert_eq!(buf[(x + inner_w - 1, y + 3)].symbol(), " ", "inset");
        assert_eq!(
            buf[(area.x, y + 3)].symbol(),
            "\u{258f}",
            "the edge is whole"
        );
        assert_eq!(buf[(x, y + 5)].fg, prose_ink(t), "docs");
    }
}

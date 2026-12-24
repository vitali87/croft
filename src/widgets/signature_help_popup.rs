//! LSP parameter hints. The active argument stays visible while long
//! signatures wrap. Up and Down cycle overloads without moving the caret.

use std::cell::OnceCell;
use std::path::PathBuf;

use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph, Widget, Wrap},
};

use super::popup_docs;
use crate::lsp::manager::{SignatureInfo, SignatureSource};
use unicode_width::UnicodeWidthStr;

const MIN_WIDTH: u16 = 20;
const MAX_WIDTH: u16 = 100;
const LABEL_ROWS: usize = 4;
const DOC_ROWS: u16 = 5;

pub struct SignatureHelpPopup {
    pub signatures: Vec<SignatureInfo>,
    pub active_signature: usize,
    pub source: Option<SignatureSource>,
    chosen: bool,
    docs: OnceCell<Vec<popup_docs::Row>>,
    pub anchor: (u16, u16),
    pub path: PathBuf,
    pub request_id: u64,
    /// Black theme: gradient border instead of the legacy bright-blue. Set by
    /// the app before render from `popup_gradient`.
    pub theme: crate::theme::Theme,
}

impl SignatureHelpPopup {
    pub fn new(
        signatures: Vec<SignatureInfo>,
        active_signature: usize,
        anchor: (u16, u16),
        path: PathBuf,
        request_id: u64,
    ) -> Self {
        Self {
            signatures,
            active_signature,
            source: None,
            chosen: false,
            docs: OnceCell::new(),
            anchor,
            path,
            request_id,
            theme: crate::theme::Theme::default(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.signatures.is_empty()
    }

    fn active(&self) -> Option<&SignatureInfo> {
        self.signatures.get(self.active_signature)
    }

    /// Return false for one signature so normal caret motion still works.
    pub fn cycle(&mut self, backwards: bool) -> bool {
        let len = self.signatures.len();
        if len < 2 {
            return false;
        }
        let delta = if backwards { len - 1 } else { 1 };
        self.active_signature = (self.active_signature + delta) % len;
        self.chosen = true;
        self.docs.take();
        true
    }

    /// A server may reorder the overloads or ignore the selected index in
    /// a retrigger. Preserve a manual choice only while it still exists.
    pub fn keep_choice(&mut self, previous: &Self) {
        if previous.chosen
            && self.path == previous.path
            && let Some(old) = previous.active()
            && let Some(index) = self.signatures.iter().position(|s| s.label == old.label)
        {
            self.active_signature = index;
            self.chosen = true;
            self.docs.take();
        }
    }

    fn docs(&self) -> &[popup_docs::Row] {
        self.docs.get_or_init(|| {
            let Some(sig) = self.active() else {
                return Vec::new();
            };
            let mut rows = Vec::new();
            for doc in [sig.parameter_doc.as_ref(), sig.documentation.as_ref()]
                .into_iter()
                .flatten()
            {
                let body = popup_docs::parse(doc, self.theme, None);
                if !rows.is_empty() && !body.is_empty() {
                    rows.push(popup_docs::Row::Rule);
                }
                rows.extend(body);
            }
            rows
        })
    }

    fn docs_paragraph(&self, inner: u16) -> Paragraph<'static> {
        let lines = self
            .docs()
            .iter()
            .map(|r| r.line(self.theme, inner))
            .collect::<Vec<_>>();
        Paragraph::new(lines).wrap(Wrap { trim: false })
    }

    /// Prefer the space above a call so the completion list below stays
    /// usable. In a short pane use the larger side and clip the docs first.
    pub fn area_for(&self, viewport: Rect) -> Rect {
        let Some(sig) = self.active() else {
            return Rect::default();
        };
        let label = sig.label.width().saturating_add(4);
        let docs = self
            .docs()
            .iter()
            .map(|r| r.line(self.theme, 1).width())
            .max()
            .unwrap_or(0);
        let width = label
            .max(docs.saturating_add(2).min(72))
            .clamp(MIN_WIDTH as usize, MAX_WIDTH as usize) as u16;
        let width = width.min(viewport.width);
        let inner = width.saturating_sub(2).max(1);
        let lines = signature_segments(sig, width).len().min(LABEL_ROWS);
        let docs = if docs > 0 {
            self.docs_paragraph(inner)
                .line_count(inner)
                .min(DOC_ROWS as usize)
        } else {
            0
        };
        let height = (2 + lines + docs) as u16;
        let (cx, cy) = self.anchor;
        let x = cx
            .min(viewport.right().saturating_sub(width))
            .max(viewport.x);
        let cy = cy.max(viewport.y).min(viewport.bottom().saturating_sub(1));
        let above = cy.saturating_sub(viewport.y);
        let below = viewport.bottom().saturating_sub(cy.saturating_add(1));
        if above >= height || above >= below {
            let h = height.min(above);
            Rect::new(x, cy.saturating_sub(h), width, h)
        } else {
            Rect::new(x, cy.saturating_add(1), width, height.min(below))
        }
    }

    /// Keep the complete active parameter when it fits. If it alone
    /// exceeds the row budget, show its name first.
    fn label_lines(&self, sig: &SignatureInfo, area: Rect) -> Vec<Line<'static>> {
        let segments = signature_segments(sig, area.width);
        let limit = LABEL_ROWS.min(area.height.saturating_sub(2) as usize);
        let chars: Vec<_> = sig.label.chars().collect();
        let active = sig.active_param.filter(|&(a, b)| a < b && b <= chars.len());
        let start = active.map_or(0, |(a, b)| {
            let first = segments.partition_point(|&(_, end)| end <= a);
            let last = segments.partition_point(|&(begin, _)| begin < b);
            last.saturating_sub(limit).min(first)
        });
        let name_end = chars.iter().position(|&c| c == '(').unwrap_or(chars.len());
        let tones = crate::theme::tones(self.theme);
        let base = Style::default()
            .fg(tones.map_or_else(|| self.theme.ui(Color::Rgb(0xc8, 0xce, 0xda)), |t| t.text()));
        let muted = tones.map_or(base, |t| Style::default().fg(t.muted()));
        let hot = Style::default()
            .fg(tones.map_or_else(|| self.theme.ui(Color::White), |t| t.accent()))
            .add_modifier(Modifier::BOLD);
        segments
            .iter()
            .enumerate()
            .skip(start)
            .take(limit)
            .map(|(i, &(a, b))| {
                let (s, e) = active.map_or((b, b), |(s, e)| (s.clamp(a, b), e.clamp(a, b)));
                let name = name_end.clamp(a, s);
                let part = |lo: usize, hi: usize| chars[lo..hi].iter().collect::<String>();
                let left = if i == start && i > 0 { "…" } else { " " };
                let right = if i + 1 == start + limit && i + 1 < segments.len() {
                    "…"
                } else {
                    " "
                };
                Line::from(vec![
                    Span::styled(format!("{left}{}", part(a, name)), base),
                    Span::styled(part(name, s), muted),
                    Span::styled(part(s, e), hot),
                    Span::styled(format!("{}{right}", part(e, b)), muted),
                ])
            })
            .collect()
    }
}

fn signature_segments(sig: &SignatureInfo, width: u16) -> Vec<(usize, usize)> {
    super::editor::wrap_segments(&sig.label, width.saturating_sub(4).max(1) as usize)
}

impl Widget for &SignatureHelpPopup {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let Some(sig) = self.active() else { return };
        if area.width < 3 || area.height < 3 {
            return;
        }
        let tones = crate::theme::tones(self.theme);
        let bg = tones.map_or_else(
            || self.theme.ui(Color::Rgb(0x1e, 0x21, 0x2a)),
            |t| t.raised(),
        );
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(self.theme.ui(Color::Rgb(0x4e, 0x9a, 0xff))))
            .style(Style::default().bg(bg));
        Widget::render(Clear, area, buf);
        let lines = self.label_lines(sig, area);
        let y = area.y + 1 + lines.len() as u16;
        Paragraph::new(lines).block(block).render(area, buf);
        if y < area.bottom() - 1 && !self.docs().is_empty() {
            let docs = Rect::new(area.x + 1, y, area.width - 2, area.bottom() - 1 - y);
            self.docs_paragraph(docs.width).render(docs, buf);
        }
        if tones.is_some() {
            crate::widgets::surface::paint_anchored_frame(
                buf,
                area,
                self.theme,
                self.anchor.1,
                true,
            );
        } else if self.theme.framed_overlays() {
            crate::widgets::surface::paint_overlay_frame(buf, area, self.theme);
        }
        // Frames replace border cells, so paint the counter last.
        if self.signatures.len() > 1 {
            let count = format!(" {}/{} ", self.active_signature + 1, self.signatures.len());
            let fg = tones.map_or_else(
                || self.theme.ui(Color::Rgb(0x88, 0xc0, 0xd0)),
                |t| t.strong(),
            );
            if count.len() + 2 <= area.width as usize {
                buf.set_string(area.x + 1, area.y, count, Style::default().fg(fg).bg(bg));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sig(label: &str, active: Option<(usize, usize)>) -> SignatureInfo {
        SignatureInfo {
            label: label.to_string(),
            active_param: active,
            ..Default::default()
        }
    }

    /// #1531: keeping an active argument visible takes priority over the
    /// start of the label, even in a narrow split at the bottom of a pane.
    #[test]
    fn a_long_wrapped_signature_includes_the_active_parameter() {
        let prefix = format!("configure({}", "database_connection_url: str, ".repeat(7));
        let label = format!("{prefix}enable_statement_logging: bool)");
        let mut p = SignatureHelpPopup::new(
            vec![sig(&label, Some((prefix.len(), label.len() - 1)))],
            0,
            (115, 30),
            "f.py".into(),
            1,
        );
        for width in [92, 39] {
            let vp = Rect::new(32, 1, width, 32);
            p.theme = crate::theme::Theme::BLACK;
            let area = p.area_for(vp);
            assert!(area.height > 3 && area.bottom() <= 30);
            assert!(area.x >= vp.x && area.right() <= vp.right());
            let mut buf = Buffer::empty(vp);
            p.render(area, &mut buf);
            let hot: String = buf
                .content()
                .iter()
                .filter(|c| c.modifier.contains(Modifier::BOLD))
                .map(|c| c.symbol())
                .collect();
            assert!(hot.contains("enable_statement_logging"), "{hot}");
        }
    }

    /// #1531: docs, counters and their updates survive both frame styles.
    #[test]
    fn overloads_cycle_keep_selection_and_refresh_their_documentation() {
        for theme in [crate::theme::Theme::BLACK, crate::theme::Theme::LOCH] {
            let mut one = sig("sum(numbers)", Some((4, 11)));
            one.parameter_doc = Some(lsp_types::MarkupContent {
                kind: lsp_types::MarkupKind::Markdown,
                value: "List of **values**".into(),
            });
            one.documentation = Some(lsp_types::MarkupContent {
                kind: lsp_types::MarkupKind::PlainText,
                value: "Add them up".into(),
            });
            let two = sig("sum(a, b)", Some((4, 5)));
            let mut p = SignatureHelpPopup::new(
                vec![one.clone(), two.clone()],
                0,
                (10, 16),
                "f.py".into(),
                1,
            );
            p.theme = theme;
            let render = |p: &SignatureHelpPopup| {
                let vp = Rect::new(0, 0, 90, 30);
                let mut buf = Buffer::empty(vp);
                let area = p.area_for(vp);
                p.render(area, &mut buf);
                (area.y..area.bottom())
                    .map(|y| {
                        (area.x..area.right())
                            .map(|x| buf[(x, y)].symbol())
                            .collect::<String>()
                    })
                    .collect::<Vec<_>>()
            };
            let lines = render(&p);
            assert!(lines[0].contains("1/2"));
            assert!(lines[2].contains("List of values"));
            assert!(lines.last_chunk::<2>().unwrap()[0].contains("Add them up"));
            assert!(p.cycle(true));
            let next = render(&p);
            assert!(next[0].contains("2/2"));
            assert_eq!(next.len(), 3);
            let mut refresh = SignatureHelpPopup::new(
                vec![one.clone(), two.clone()],
                0,
                (10, 16),
                "f.py".into(),
                2,
            );
            refresh.keep_choice(&p);
            assert_eq!(refresh.active_signature, 1);
            let mut reordered =
                SignatureHelpPopup::new(vec![two, one], 1, (10, 16), "f.py".into(), 3);
            reordered.keep_choice(&refresh);
            assert_eq!(reordered.active_signature, 0);
            assert!(p.cycle(false));
            assert_eq!(p.active_signature, 0);
        }
    }

    /// The overflow clamp pushed `x` left to fit a wide signature, but nothing
    /// clamped it back to the pane's own left edge — and the trailing width
    /// clamp cannot repair it, since `x - viewport.x` saturates to 0 once `x`
    /// is left of the pane. With the sidebar open (or in a split) the popup
    /// painted over the Explorer, outside the editor entirely. `hover_popup`
    /// has the missing clamp; this one, with MAX_WIDTH 100 against the
    /// completion popup's 60, is the one wide enough to hit it.
    #[test]
    fn a_wide_signature_stays_inside_its_pane() {
        let label = format!("fn {}(a: i32, b: i32)", "x".repeat(80)); // 97 chars
        let p = SignatureHelpPopup::new(
            vec![sig(&label, Some((3, 5)))],
            0,
            (60, 20),
            PathBuf::from("f.rs"),
            1,
        );
        // 120-col terminal with the Explorer sidebar open.
        let vp = Rect {
            x: 37,
            y: 1,
            width: 83,
            height: 40,
        };
        let r = p.area_for(vp);
        assert!(
            r.x >= vp.x,
            "popup must not start left of its pane (x {} < {})",
            r.x,
            vp.x
        );
        assert!(
            r.right() <= vp.right(),
            "and must not run past its right edge ({} > {})",
            r.right(),
            vp.right()
        );
    }

    #[test]
    fn area_prefers_above_the_caret() {
        let p = SignatureHelpPopup::new(
            vec![sig("fn foo(a: i32, b: i32)", Some((7, 13)))],
            0,
            (10, 20),
            PathBuf::from("f.rs"),
            1,
        );
        let vp = Rect {
            x: 0,
            y: 0,
            width: 120,
            height: 40,
        };
        let r = p.area_for(vp);
        // height 3, caret row 20 → sits at 17 (above).
        assert_eq!(r.y, 17);
    }

    #[test]
    fn area_flips_below_when_no_room_above() {
        let p = SignatureHelpPopup::new(
            vec![sig("fn foo(a: i32)", Some((7, 13)))],
            0,
            (5, 1),
            PathBuf::from("f.rs"),
            1,
        );
        let vp = Rect {
            x: 0,
            y: 0,
            width: 120,
            height: 40,
        };
        let r = p.area_for(vp);
        // caret row 1 (< height 3) → drop below to row 2.
        assert_eq!(r.y, 2);
    }

    #[test]
    fn renders_active_parameter_in_bold() {
        use ratatui::buffer::Buffer;
        let p = SignatureHelpPopup::new(
            vec![sig("foo(a, b)", Some((4, 5)))], // bold the "a"
            0,
            (0, 5),
            PathBuf::from("f.rs"),
            1,
        );
        let area = Rect {
            x: 0,
            y: 0,
            width: 20,
            height: 3,
        };
        let mut buf = Buffer::empty(area);
        (&p).render(area, &mut buf);
        // Find the 'a' cell on the content row and assert it's bold.
        let row = 1;
        let mut found_bold_a = false;
        for x in area.x..area.right() {
            let cell = &buf[(x, row)];
            if cell.symbol() == "a" && cell.modifier.contains(Modifier::BOLD) {
                found_bold_a = true;
            }
        }
        assert!(found_bold_a, "active parameter 'a' must render bold");
    }

    /// Croft Loch: a quiet card (no accent lip; the hint never takes the
    /// keyboard), the callee in body text, the other parameters muted and
    /// the active one in the accent.
    #[test]
    fn croft_loch_marks_the_active_parameter_in_the_accent_on_a_quiet_card() {
        use ratatui::buffer::Buffer;
        let theme = crate::theme::Theme::from_id("loch");
        let t = crate::theme::tones(theme).unwrap();
        let mut p = SignatureHelpPopup::new(
            vec![sig("foo(a, b)", Some((4, 5)))],
            0,
            (0, 5),
            PathBuf::from("f.rs"),
            1,
        );
        p.theme = theme;
        let area = Rect::new(0, 0, 20, 3);
        let mut buf = Buffer::empty(area);
        (&p).render(area, &mut buf);
        assert_eq!(buf[(0, 0)].fg, t.raised(), "no accent lip");
        assert_eq!(buf[(2, 1)].symbol(), "f");
        assert_eq!(buf[(2, 1)].fg, t.text(), "the callee");
        assert_eq!(buf[(5, 1)].symbol(), "(");
        assert_eq!(buf[(5, 1)].fg, t.muted());
        assert_eq!(buf[(6, 1)].symbol(), "a");
        assert_eq!(buf[(6, 1)].fg, t.accent());
        assert!(buf[(6, 1)].modifier.contains(Modifier::BOLD));
        assert_eq!(buf[(9, 1)].symbol(), "b");
        assert_eq!(buf[(9, 1)].fg, t.muted());
    }

    /// Croft Loch: the hint sits just above the caret, and its shadow
    /// keeps off the caret's line, the one being typed.
    #[test]
    fn croft_loch_hint_never_shadows_the_line_being_typed() {
        use ratatui::buffer::Buffer;
        let theme = crate::theme::Theme::from_id("loch");
        let t = crate::theme::tones(theme).unwrap();
        let mut p = SignatureHelpPopup::new(
            vec![sig("foo(a, b)", Some((4, 5)))],
            0,
            (4, 6),
            PathBuf::from("f.rs"),
            1,
        );
        p.theme = theme;
        let vp = Rect::new(0, 0, 40, 10);
        let area = p.area_for(vp);
        assert_eq!(area.bottom(), 6, "right above the caret's line");
        let mut buf = Buffer::empty(vp);
        buf.set_style(vp, ratatui::style::Style::default().bg(t.chrome()));
        (&p).render(area, &mut buf);
        for x in vp.left()..vp.right() {
            assert_eq!(buf[(x, 6)].bg, t.chrome(), "({x}, 6) not shaded");
        }
        assert_ne!(buf[(area.right(), area.y + 1)].bg, t.chrome());
    }
}

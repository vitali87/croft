//! The message card: a long message, an error above all, shown whole in the
//! middle of the screen instead of cut to fit the status line.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use super::App;
use crate::widgets::confirm_frame::{ConfirmFrame, Inset, confirm_width, draw_confirm};
use crate::widgets::message_card::{MessageCard, wrap};

impl App {
    /// Show `text` whole in a card. The status line gets a short pointer.
    pub(super) fn show_error_card(&mut self, title: &str, text: &str) {
        self.message_card = Some(MessageCard::new(title, text));
    }

    pub(super) fn render_message_card(&self, frame: &mut Frame) {
        let Some(card) = self.message_card.as_ref() else {
            return;
        };
        let area = frame.area();
        let inner_w = confirm_width(area).saturating_sub(4) as usize;
        let rows = wrap(&card.text, inner_w);
        // Borders and a blank row each side of the text, plus the key line.
        let chrome: u16 = 5;
        let room = area.height.saturating_sub(chrome).max(1) as usize;
        let shown = rows.len().min(room);
        card.view.set((shown, rows.len()));
        let start = card.scroll.min(rows.len().saturating_sub(shown));
        let accent = self.theme.ui(Color::Rgb(0xd0, 0x30, 0x30));
        let title_fg = Color::White;
        let title = format!(" {} ", card.title);
        let spec = ConfirmFrame {
            title: &title,
            accent,
            title_fg,
            height: shown as u16 + chrome,
            inset: Inset::Wide,
        };
        draw_confirm(frame, self.theme, spec, |frame, inner| {
            let text = Style::default().fg(self.theme.ui(Color::White));
            let key = Style::default()
                .fg(Color::Green)
                .add_modifier(Modifier::BOLD);
            let mut lines: Vec<Line> = rows[start..start + shown]
                .iter()
                .map(|r| Line::from(Span::styled(r.clone(), text)))
                .collect();
            lines.push(Line::from(""));
            let mut keys = vec![
                Span::styled("[Esc]", key),
                Span::raw(" close   "),
                Span::styled("[C]", key),
                Span::raw("opy"),
            ];
            if rows.len() > shown {
                keys.push(Span::raw(format!(
                    "   ↑↓ scroll  {}–{}/{}",
                    start + 1,
                    start + shown,
                    rows.len()
                )));
            }
            lines.push(Line::from(keys));
            frame.render_widget(Paragraph::new(lines), inner);
        });
    }

    /// Keys of the open card. Every key is taken so nothing types through.
    pub(super) fn handle_message_card_key(&mut self, key: KeyEvent) {
        let Some(card) = self.message_card.as_mut() else {
            return;
        };
        let page = card.view.get().0.max(1) as isize;
        match key.code {
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char(' ' | 'q') => self.message_card = None,
            KeyCode::Up | KeyCode::Char('k') => card.scroll_by(-1),
            KeyCode::Down | KeyCode::Char('j') => card.scroll_by(1),
            KeyCode::PageUp => card.scroll_by(-page),
            KeyCode::PageDown => card.scroll_by(page),
            KeyCode::Home => card.scroll_to(0),
            KeyCode::End => card.scroll_to(usize::MAX),
            KeyCode::Char('c' | 'C') if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                let text = card.text.clone();
                self.copy_where_pasted(&text);
                self.status = String::from("Message copied");
            }
            _ => {}
        }
    }
}

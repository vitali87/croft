//! The Settings editor modal (#612): every setting with its value and the
//! layer that set it, searchable, edited in place and written to the user
//! or the workspace layer.

use crate::config_layers::LayerKind;
use crate::settings_editor::Row;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::{Block, Borders, Clear, Widget};

#[derive(Debug)]
pub struct SettingsEditor {
    pub rows: Vec<Row>,
    pub query: String,
    /// Caret inside `query` as a char index; `None` follows the end (#2009).
    query_caret: Option<usize>,
    /// Index into [`Self::visible`].
    pub selected: usize,
    pub scroll: usize,
    /// The layer edits are written to: `User` or `Workspace`.
    pub target: LayerKind,
    /// The active profile whose `config.json` is the user layer (#1587),
    /// named in the header; `None` for the Default profile.
    pub profile: Option<String>,
    pub last_rect: Rect,
}

impl SettingsEditor {
    pub fn new(rows: Vec<Row>) -> Self {
        Self {
            rows,
            query: String::new(),
            query_caret: None,
            selected: 0,
            scroll: 0,
            target: LayerKind::User,
            profile: None,
            last_rect: Rect::default(),
        }
    }

    /// Indices of the rows matching the query, in order.
    pub fn visible(&self) -> Vec<usize> {
        (0..self.rows.len())
            .filter(|&i| crate::settings_editor::matches(&self.rows[i], &self.query))
            .collect()
    }

    /// The selected row, if any.
    pub fn selected_row(&self) -> Option<&Row> {
        let i = *self.visible().get(self.selected)?;
        self.rows.get(i)
    }

    /// Move the selection by `delta`, clamped.
    pub fn move_selection(&mut self, delta: isize) {
        let len = self.visible().len();
        if len == 0 {
            self.selected = 0;
            return;
        }
        self.selected = self.selected.saturating_add_signed(delta).min(len - 1);
    }

    /// Caret position in `query`, as a char index.
    pub fn query_caret(&self) -> usize {
        crate::widgets::line_edit::opt_caret(&self.query, self.query_caret)
    }

    /// Move the query caret with `step(query, caret)`.
    pub fn move_query_caret(&mut self, step: impl FnOnce(&str, usize) -> usize) {
        crate::widgets::line_edit::walk_opt(&self.query, &mut self.query_caret, step);
    }

    /// Insert `s` at the query caret in a single edit; resets selection when the query changes.
    pub fn type_query_text(&mut self, s: &str) {
        if crate::widgets::line_edit::edit_opt(&mut self.query, &mut self.query_caret, |t, at| {
            crate::widgets::line_edit::insert_at(t, at, s)
        }) {
            self.selected = 0;
            self.scroll = 0;
        }
    }

    /// Insert `c` at the query caret; resets selection when the query changes.
    pub fn type_query_char(&mut self, c: char) {
        let mut buf = [0u8; 4];
        self.type_query_text(c.encode_utf8(&mut buf));
    }

    /// Delete one cluster (or word) before the query caret.
    pub fn backspace_query(&mut self, word: bool) {
        if crate::widgets::line_edit::edit_opt(&mut self.query, &mut self.query_caret, |t, at| {
            crate::widgets::line_edit::delete_before(t, at, word)
        }) {
            self.selected = 0;
            self.scroll = 0;
        }
    }

    /// Replace the query; the selection returns to the top.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn set_query(&mut self, q: String) {
        self.query = q;
        self.query_caret = None;
        self.selected = 0;
        self.scroll = 0;
    }
}

/// Paint the editor centred in `area`.
pub fn render(ed: &mut SettingsEditor, area: Rect, buf: &mut Buffer, theme: crate::theme::Theme) {
    let width = (area.width.saturating_mul(8) / 10).clamp(40.min(area.width), 120.min(area.width));
    let height = (area.height.saturating_mul(8) / 10).clamp(10.min(area.height), area.height);
    let rect = Rect {
        x: area.x + (area.width.saturating_sub(width)) / 2,
        y: area.y + (area.height.saturating_sub(height)) / 4,
        width,
        height,
    };
    ed.last_rect = rect;
    Widget::render(Clear, rect, buf);
    let bg = theme.ui(Color::Rgb(0x16, 0x18, 0x1f));
    let text = Style::default()
        .fg(theme.ui(Color::Rgb(0xec, 0xef, 0xf4)))
        .bg(bg);
    let dim = Style::default()
        .fg(theme.ui(Color::Rgb(0x8a, 0x93, 0xa6)))
        .bg(bg);
    let sel = text.bg(theme.ui(Color::Rgb(0x1e, 0x3a, 0x6e)));
    Widget::render(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(theme.ui(Color::Rgb(0x4e, 0x9a, 0xff))))
            .title(" Settings ")
            .style(Style::default().bg(bg)),
        rect,
        buf,
    );
    let inner = Rect {
        x: rect.x + 2,
        y: rect.y + 1,
        width: rect.width.saturating_sub(4),
        height: rect.height.saturating_sub(2),
    };
    if inner.width == 0 || inner.height < 4 {
        return;
    }
    let w = inner.width as usize;
    if ed.query.is_empty() {
        buf.set_stringn(inner.x, inner.y, "> ", w, text);
    } else {
        buf.set_stringn(inner.x, inner.y, "> ", w, text);
        let avail = w.saturating_sub(2);
        if avail > 0 {
            let caret = ed.query_caret();
            let win = crate::widgets::line_edit::window(&ed.query, caret, avail);
            let shown = crate::widgets::line_edit::visible_slice(&ed.query, win);
            buf.set_stringn(inner.x + 2, inner.y, shown, avail, text);
            let cx = inner.x + 2 + win.caret_cell as u16;
            if cx < inner.x + inner.width {
                buf[(cx, inner.y)].set_style(text.add_modifier(Modifier::REVERSED));
            }
        }
    }
    let target = match (&ed.target, &ed.profile) {
        (LayerKind::Workspace, _) => String::from("workspace (.croft/config.json)"),
        (_, Some(profile)) => format!("user (profile {profile}, config.json)"),
        (_, None) => String::from("user (config.json)"),
    };
    buf.set_stringn(
        inner.x,
        inner.y + 1,
        format!(
            "Writing to {target} \u{b7} Tab switch \u{b7} Enter edit \u{b7} Del reset \u{b7} Esc close"
        ),
        w,
        dim.add_modifier(Modifier::ITALIC),
    );
    let top = inner.y + 3;
    let rows_h = (inner.y + inner.height).saturating_sub(top) as usize;
    let visible = ed.visible();
    if ed.selected < ed.scroll {
        ed.scroll = ed.selected;
    } else if rows_h > 0 && ed.selected >= ed.scroll + rows_h {
        ed.scroll = ed.selected + 1 - rows_h;
    }
    let key_w = (w / 3).max(16).min(w);
    let layer_w = 16usize.min(w);
    let value_w = w.saturating_sub(key_w + layer_w + 4);
    for (n, &i) in visible.iter().enumerate().skip(ed.scroll).take(rows_h) {
        let row = &ed.rows[i];
        let style = if n == ed.selected { sel } else { text };
        let mut value = crate::settings_editor::display(&row.value);
        if value.chars().count() > value_w {
            value = value
                .chars()
                .take(value_w.saturating_sub(1))
                .collect::<String>()
                + "\u{2026}";
        }
        // A dot marks a value changed from croft's default (#1655), as
        // VS Code marks a modified setting.
        let line = format!(
            "{} {:<key_w$} {:<value_w$} {}",
            if row.modified { '\u{2022}' } else { ' ' },
            row.key.replace('_', " "),
            value,
            row.layer.label()
        );
        buf.set_stringn(
            inner.x,
            top + (n - ed.scroll) as u16,
            format!("{line:<w$}"),
            w,
            style,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn editor() -> SettingsEditor {
        let prefs = crate::prefs::Prefs {
            auto_save: true,
            ..Default::default()
        };
        let prov =
            std::collections::BTreeMap::from([(String::from("auto_save"), LayerKind::Workspace)]);
        SettingsEditor::new(crate::settings_editor::rows(&prefs, &prov))
    }

    #[test]
    fn the_query_filters_and_the_selection_stays_inside_it() {
        let mut ed = editor();
        assert_eq!(ed.visible().len(), ed.rows.len());
        ed.set_query(String::from("auto save"));
        assert_eq!(ed.selected_row().map(|r| r.key.as_str()), Some("auto_save"));
        ed.move_selection(100);
        assert_eq!(ed.selected, ed.visible().len() - 1);
        ed.move_selection(-100);
        assert_eq!(ed.selected, 0);
        ed.set_query(String::from("no such setting at all"));
        assert!(ed.selected_row().is_none());
    }

    #[test]
    fn a_row_shows_its_key_value_and_layer_and_the_header_names_the_target() {
        let mut ed = editor();
        ed.set_query(String::from("auto_save"));
        let mut buf = Buffer::empty(Rect::new(0, 0, 120, 30));
        render(
            &mut ed,
            Rect::new(0, 0, 120, 30),
            &mut buf,
            crate::theme::Theme::default(),
        );
        let text: String = (0..30)
            .map(|y| {
                (0..120)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
                    + "\n"
            })
            .collect();
        assert!(text.contains("Settings"), "{text}");
        assert!(text.contains("auto save"), "{text}");
        assert!(text.contains("true"), "{text}");
        assert!(text.contains("workspace"), "the layer that set it: {text}");
        assert!(text.contains("Writing to user"), "{text}");
    }
}

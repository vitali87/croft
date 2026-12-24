//! The Debug Console keeps a draft while browsing history. Completion
//! suggestions belong to one request at a particular caret position.

use super::*;
use crate::dap::session::Completion;
use crate::line_edit;
use crossterm::event::KeyCode;
use std::collections::{HashMap, VecDeque};
use std::path::Path;

#[derive(Default)]
pub(super) struct ReplState {
    // Expressions can contain credentials. Keep them in memory and separate
    // by workspace even when two roots share the same folder name.
    history: HashMap<PathBuf, VecDeque<String>>,
    pub(super) recall: Option<Recall>,
    pending: Option<i64>,
    pub(super) items: Vec<Completion>,
    pub(super) selected: usize,
    pub(super) area: Rect,
    first: usize,
}

pub(super) struct Recall {
    index: usize,
    draft: String,
    caret: Option<usize>,
}

impl RunDebugPanel {
    pub fn remember_repl(&mut self, root: &Path, expr: &str) {
        const HISTORY_LIMIT: usize = 100;
        if expr.is_empty() || expr.len() > 64 * 1024 {
            return;
        }
        let history = self.repl.history.entry(root.to_path_buf()).or_default();
        history.retain(|old| old != expr);
        history.push_front(expr.to_string());
        history.truncate(HISTORY_LIMIT);
    }

    pub fn recall_repl(&mut self, root: &Path, older: bool) {
        let Some(history) = self.repl.history.get(root) else {
            return;
        };
        match self.repl.recall.as_mut() {
            None if !older => return,
            None => {
                self.repl.recall = Some(Recall {
                    index: 0,
                    draft: std::mem::take(&mut self.repl_input),
                    caret: self.repl_caret.take(),
                })
            }
            Some(state) if older => state.index = (state.index + 1).min(history.len() - 1),
            Some(state) if state.index == 0 => {
                self.repl_input = std::mem::take(&mut state.draft);
                self.repl_caret = state.caret;
                self.repl.recall = None;
                return;
            }
            Some(state) => state.index -= 1,
        }
        if let Some(recall) = &self.repl.recall {
            self.repl_input.clone_from(&history[recall.index]);
            self.repl_caret = None;
        }
    }

    pub fn insert_repl(&mut self, text: &str) {
        self.dismiss_repl_completions();
        self.row_cursor = None;
        if text.contains(['\r', '\n', '\t']) {
            let mut pasted = crate::text_edit::normalize_newlines(text);
            pasted.retain(|c| !c.is_control() || matches!(c, '\n' | '\t'));
            let at = self.repl_caret();
            let b = line_edit::byte_of(&self.repl_input, at);
            self.repl_input.insert_str(b, &pasted);
            line_edit::store_opt_caret(
                &self.repl_input,
                &mut self.repl_caret,
                at + pasted.chars().count(),
            );
        } else {
            line_edit::edit_opt(&mut self.repl_input, &mut self.repl_caret, |t, at| {
                line_edit::insert_at(t, at, text)
            });
        }
    }

    pub(super) fn repl_display(&self) -> std::borrow::Cow<'_, str> {
        if !self.repl_input.contains(['\n', '\t']) {
            return self.repl_input.as_str().into();
        }
        self.repl_input.replace('\n', "↵").replace('\t', "⇥").into()
    }

    pub fn await_repl_completions(&mut self, request_seq: i64) {
        self.dismiss_repl_completions();
        self.repl.pending = Some(request_seq);
    }

    pub fn dismiss_repl_completions(&mut self) {
        self.repl.pending = None;
        self.repl.items.clear();
        self.repl.selected = 0;
        self.repl.area = Rect::default();
    }

    /// Return false on a late reply, including one for the previous draft.
    pub fn receive_repl_completions(&mut self, request_seq: i64, items: Vec<Completion>) -> bool {
        if self.repl.pending != Some(request_seq) {
            return false;
        }
        self.repl.pending = None;
        self.repl.items = items;
        true
    }

    fn accept_repl_completion(&mut self, index: usize) {
        if let Some(item) = self.repl.items.get(index)
            && let Some((text, caret)) = item.apply(&self.repl_input, self.repl_caret())
        {
            self.repl_input = text;
            line_edit::store_opt_caret(&self.repl_input, &mut self.repl_caret, caret);
        }
        self.dismiss_repl_completions();
    }

    /// Enter accepts a visible choice. Never execute an expression while
    /// the user is waiting for a suggestion to appear.
    pub fn repl_completion_key(&mut self, key: KeyCode) -> bool {
        if self.repl.pending.is_some() {
            self.dismiss_repl_completions();
            return matches!(key, KeyCode::Esc | KeyCode::Enter);
        }
        let n = self.repl.items.len();
        if n == 0 {
            return false;
        }
        match key {
            KeyCode::Up | KeyCode::BackTab => self.repl.selected = (self.repl.selected + n - 1) % n,
            KeyCode::Down => self.repl.selected = (self.repl.selected + 1) % n,
            KeyCode::PageDown => {
                self.repl.selected =
                    (self.repl.selected + self.repl.area.height as usize).min(n - 1)
            }
            KeyCode::PageUp => {
                self.repl.selected = self
                    .repl
                    .selected
                    .saturating_sub(self.repl.area.height as usize)
            }
            KeyCode::Tab | KeyCode::Enter => self.accept_repl_completion(self.repl.selected),
            KeyCode::Esc => self.dismiss_repl_completions(),
            _ => {
                self.dismiss_repl_completions();
                return false;
            }
        }
        true
    }

    pub fn repl_completion_click(&mut self, col: u16, row: u16) -> bool {
        if self.repl.area.contains((col, row).into()) {
            let index = self.repl.first + usize::from(row - self.repl.area.y);
            self.accept_repl_completion(index);
            return true;
        }
        self.dismiss_repl_completions();
        false
    }

    pub(super) fn render_repl_completions(&mut self, cx: &ViewCx, buf: &mut Buffer, area: Rect) {
        let st = &mut self.repl;
        st.area = area;
        let count = area.height as usize;
        st.first = st
            .selected
            .saturating_sub(count / 2)
            .min(st.items.len() - count);
        for (dy, item) in st.items[st.first..st.first + count].iter().enumerate() {
            let selected = st.first + dy == st.selected;
            let y = area.y + dy as u16;
            let style = if selected {
                Style::default()
                    .fg(cx.theme.ui(DBG_PILL_FG))
                    .bg(cx.theme.ui(DBG_PILL_BG))
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
                    .fg(cx.theme.ui(DBG_NAME))
                    .bg(cx.theme.ui(DBG_BAR_BG))
            };
            buf.set_style(Rect::new(area.x, y, area.width, 1), style);
            let x = put_clipped(
                buf,
                area.x + 1,
                y,
                area.right(),
                if selected { "› " } else { "  " },
                style,
            );
            put_clipped(buf, x, y, area.right(), &item.label, style);
        }
    }
}

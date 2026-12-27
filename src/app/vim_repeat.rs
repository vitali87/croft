//! Vim `.` repeats buffer edits only. Keep the resolved operator and a
//! bounded sequence of literal Insert-mode input, never commands dispatched
//! to the application, prompts, the terminal or a macro register.

use super::*;
use crate::vim::{InsertAt, Op, VimAction, VimMode};

const MAX_INPUT: usize = 16_384;

/// One piece of Insert-mode input that can be replayed.
#[derive(Clone, Debug)]
enum Input {
    Key(KeyCode),
    /// Text that arrived at once, such as an accepted completion.
    Text(String),
}

impl Input {
    fn len(&self) -> usize {
        match self {
            Input::Key(_) => 1,
            Input::Text(text) => text.len(),
        }
    }
}

/// Where Insert mode stood before a key, to see what the key changed.
pub(super) struct InsertSnapshot {
    recorded: usize,
    edit_seq: u64,
    row: usize,
    col: usize,
    line: String,
    lines: usize,
}

#[derive(Clone, Debug)]
struct Change {
    action: VimAction,
    register: Option<char>,
    typed: Vec<Input>,
    before: u64,
}

#[derive(Default, Clone, Debug)]
pub(super) struct RepeatState {
    last: Option<Change>,
    inserting: Option<Change>,
}

impl RepeatState {
    pub(super) fn inserting(&self) -> bool {
        self.inserting.is_some()
    }

    pub(super) fn cancel_input(&mut self) {
        if self.inserting.take().is_some() {
            self.last = None;
        }
    }

    /// Keep only keys with unambiguous buffer-local effects. Moving the
    /// cursor or running a shortcut in Insert mode invalidates the replay.
    pub(super) fn typed(&mut self, key: KeyEvent) {
        if let Some(change) = &mut self.inserting {
            if change.typed.len() < MAX_INPUT
                && (key.modifiers - KeyModifiers::SHIFT).is_empty()
                && matches!(
                    key.code,
                    KeyCode::Char(_) | KeyCode::Enter | KeyCode::Backspace
                )
            {
                change.typed.push(Input::Key(key.code));
            } else {
                self.cancel_input();
            }
        }
    }
}

impl App {
    /// Taken before each key while an Insert change is being recorded.
    pub(super) fn vim_insert_snapshot(&self) -> Option<InsertSnapshot> {
        let change = self.vim_extra.repeat.inserting.as_ref()?;
        let (row, col) = (self.editor.cursor_row, self.editor.cursor_col);
        Some(InsertSnapshot {
            recorded: change.typed.len(),
            edit_seq: self.editor.edit_seq,
            row,
            col,
            line: self.editor.lines.get(row)?.to_string(),
            lines: self.editor.lines.len(),
        })
    }

    /// The completion list, an inline suggestion and editor shortcuts take
    /// their keys before Vim sees them, and a terminal paste is no key at
    /// all. Record what such input changed when
    /// it only replaced text just before the cursor; anything else cannot be
    /// replayed elsewhere, so the change is no longer repeatable.
    pub(super) fn vim_record_unseen_edit(&mut self, key: Option<KeyEvent>, before: InsertSnapshot) {
        let Some(change) = &mut self.vim_extra.repeat.inserting else {
            return;
        };
        if change.typed.len() != before.recorded || self.editor.edit_seq == before.edit_seq {
            return;
        }
        // Typing on while the completion list is open is still typing.
        if let Some(key) = key
            && matches!(key.code, KeyCode::Char(_) | KeyCode::Backspace)
            && !self.editor.has_multi_cursor()
        {
            return self.vim_extra.repeat.typed(key);
        }
        let ed = &self.editor;
        let (row, col) = (ed.cursor_row, ed.cursor_col);
        let old: Vec<char> = before.line.chars().collect();
        let plain = !ed.has_multi_cursor() && !ed.snippet_active() && ed.selection.is_none();
        let new: Option<Vec<char>> = (plain
            && row >= before.row
            && ed.lines.len() == before.lines + (row - before.row)
            && ed.lines[row]
                .chars()
                .skip(col)
                .eq(old[before.col..].iter().copied()))
        .then(|| {
            let mut text = Vec::new();
            for r in before.row..row {
                text.extend(ed.lines[r].chars());
                text.push('\n');
            }
            text.extend(ed.lines[row].chars().take(col));
            text
        });
        let Some(new) = new else {
            return self.vim_extra.repeat.cancel_input();
        };
        let kept = old[..before.col]
            .iter()
            .zip(&new)
            .take_while(|(a, b)| a == b)
            .count();
        let erased = before.col - kept;
        // Backspace takes one character only within a plain word: it can take a
        // whole indent, a bracket pair or a composed character elsewhere.
        let word = old[kept..before.col]
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || *c == '_');
        if !word || change.typed.len() + erased + new.len() > MAX_INPUT {
            return self.vim_extra.repeat.cancel_input();
        }
        change
            .typed
            .extend(std::iter::repeat_n(Input::Key(KeyCode::Backspace), erased));
        if kept < new.len() {
            change.typed.push(Input::Text(new[kept..].iter().collect()));
        }
    }

    /// Capture the edit that actually ran. A missing target or a motion
    /// leaves the last successful change available.
    pub(super) fn vim_run_change(&mut self, action: VimAction) {
        if action == VimAction::ExitInsert {
            if let Some(change) = self.vim_extra.repeat.inserting.take()
                && self.editor.edit_seq != change.before
            {
                self.vim_extra.repeat.last = Some(change);
            }
            self.apply_vim_action(action);
            return;
        }
        let normal_edit = match &action {
            VimAction::Operate { op, .. } | VimAction::Search { op: Some(op), .. } => {
                *op != Op::Yank
            }
            VimAction::Insert(_)
            | VimAction::DeleteChar(_)
            | VimAction::ReplaceChar(..)
            | VimAction::JoinLines(_)
            | VimAction::SubstituteChar(_)
            | VimAction::SwapCaseChar(_)
            | VimAction::Paste(..) => true,
            _ => false,
        };
        let visual_edit = matches!(
            action,
            VimAction::VisualOperate(_)
                | VimAction::VisualReplaceChar(_)
                | VimAction::VisualJoinLines
                | VimAction::BlockInsert { .. }
        ) && action != VimAction::VisualOperate(Op::Yank);
        let before = self.editor.edit_seq;
        let change = normal_edit.then(|| Change {
            register: self.vim_extra.active_register,
            action: action.clone(),
            typed: Vec::new(),
            before,
        });
        self.apply_vim_action(action);
        if let Some(change) = change {
            if self.vim.mode() == VimMode::Insert {
                self.vim_extra.repeat.inserting = Some(change);
            } else if self.editor.edit_seq != before {
                self.vim_extra.repeat.last = Some(change);
            }
        } else if visual_edit {
            self.vim_extra.repeat.last = None;
        }
    }

    pub(super) fn vim_repeat_change(&mut self, count: Option<usize>) {
        let Some(mut change) = self.vim_extra.repeat.last.clone() else {
            self.status = String::from("No repeatable Vim change");
            return;
        };
        let mut times = 1;
        if let Some(n) = count {
            match &mut change.action {
                VimAction::Operate { count, .. }
                | VimAction::Search { count, .. }
                | VimAction::DeleteChar(count)
                | VimAction::ReplaceChar(_, count)
                | VimAction::JoinLines(count)
                | VimAction::SubstituteChar(count)
                | VimAction::SwapCaseChar(count)
                | VimAction::Paste(_, count) => *count = n,
                VimAction::Insert(_) => times = n,
                _ => return,
            }
        }
        if times.saturating_mul(change.typed.iter().map(Input::len).sum::<usize>().max(1))
            > MAX_INPUT
        {
            self.status = String::from("Vim repeat count is too large");
            return;
        }
        self.vim_extra.active_register = change.register;
        if matches!(
            change.action,
            VimAction::Insert(_) | VimAction::SubstituteChar(_)
        ) {
            self.vim.enter_insert_mode();
        }
        let opened = match change.action {
            VimAction::Insert(at @ (InsertAt::Below | InsertAt::Above)) => Some(at),
            _ => None,
        };
        self.apply_vim_action(change.action);
        if self.vim.mode() == VimMode::Insert {
            for n in 0..times {
                // `3.` after `o` opens three lines, not one line typed thrice.
                if let Some(at) = opened
                    && n > 0
                {
                    self.vim_enter_insert(at);
                }
                for input in &change.typed {
                    match input {
                        Input::Key(KeyCode::Char(c)) => self.editor.insert_char(*c),
                        Input::Key(KeyCode::Enter) => self.editor.insert_newline(),
                        Input::Key(KeyCode::Backspace) => self.editor.backspace(),
                        Input::Text(text) => self.editor.insert_str(text),
                        Input::Key(_) => unreachable!(),
                    }
                }
            }
            self.vim.reset_to_normal();
            self.apply_vim_action(VimAction::ExitInsert);
        }
        self.vim_extra.active_register = None;
    }
}

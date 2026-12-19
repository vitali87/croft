//! Vim `.` repeats buffer edits only. Keep the resolved operator and a
//! bounded sequence of literal Insert-mode keys, never commands dispatched
//! to the application, prompts, the terminal or a macro register.

use super::*;
use crate::vim::{Op, VimAction, VimMode};

const MAX_INPUT: usize = 16_384;

#[derive(Clone, Debug)]
struct Change {
    action: VimAction,
    register: Option<char>,
    typed: Vec<KeyCode>,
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
                change.typed.push(key.code);
            } else {
                self.cancel_input();
            }
        }
    }
}

impl App {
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
        if times.saturating_mul(change.typed.len().max(1)) > MAX_INPUT {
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
        self.apply_vim_action(change.action);
        if self.vim.mode() == VimMode::Insert {
            for _ in 0..times {
                for input in &change.typed {
                    match input {
                        KeyCode::Char(c) => self.editor.insert_char(*c),
                        KeyCode::Enter => self.editor.insert_newline(),
                        KeyCode::Backspace => self.editor.backspace(),
                        _ => unreachable!(),
                    }
                }
            }
            self.vim.reset_to_normal();
            self.apply_vim_action(VimAction::ExitInsert);
        }
        self.vim_extra.active_register = None;
    }
}

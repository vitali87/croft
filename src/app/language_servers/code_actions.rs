//! Quick Fix (Cmd+.): the range and diagnostics it asks about, the picker of actions, and
//! applying the chosen one's edit and command, resolving it first when the server sent it
//! bare.

use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::app) enum ActionMenu {
    QuickFix,
    Source,
    OrganizeImports,
}

impl ActionMenu {
    fn kind(self) -> Option<String> {
        match self {
            Self::QuickFix => None,
            Self::Source => Some("source".into()),
            Self::OrganizeImports => Some("source.organizeImports".into()),
        }
    }
}

pub(super) fn document_end(tab: &crate::widgets::editor::Editor) -> (u32, u32) {
    let last = tab.lines.len().saturating_sub(1);
    (
        last as u32,
        tab.lines.last().map_or(0, |s| s.encode_utf16().count()) as u32,
    )
}

impl App {
    /// The range a Quick Fix asks the server about, as UTF-16 `(line, col)`
    /// start and end, with the diagnostics on its lines as context: the
    /// selection when there is one (VS Code sends it, so selection-scoped
    /// refactors like Extract Function are offered), else the caret point.
    #[allow(clippy::type_complexity)]
    pub(in crate::app) fn code_action_request(
        &self,
    ) -> ((u32, u32), (u32, u32), Vec<crate::lsp::manager::Diagnostic>) {
        let ((sr, sc), (er, ec)) = match self.editor.selection.filter(|s| s.has_area()) {
            Some(sel) => sel.normalised(),
            None => {
                let caret = (self.editor.cursor_row, self.editor.cursor_col);
                (caret, caret)
            }
        };
        let start = self.editor.pos_to_utf16(sr, sc);
        let end = self.editor.pos_to_utf16(er, ec);
        // Rows are plain line numbers, unaffected by the UTF-16 columns.
        let diagnostics = self.editor.diagnostics_in_line_range(start.0, end.0);
        (start, end, diagnostics)
    }

    /// VS Code "Quick Fix" (`Cmd+.`): ask the language server for the code
    /// actions available at the cursor (with the diagnostics on that line as
    /// context) and present them in a picker. No-op on read-only preview tabs.
    /// The reply is handled in [`Self::drain_lsp_code_actions`].
    pub(in crate::app) fn start_code_action(&mut self) {
        self.start_source_action(ActionMenu::QuickFix);
    }

    /// Source actions use the entire file. Quick Fix still sends the caret
    /// or selection, with no context.only filter.
    pub(in crate::app) fn start_source_action(&mut self, menu: ActionMenu) {
        if self.source_save.is_some() {
            self.status = "Code actions are running for a save".into();
            return;
        }
        if self.editor.has_non_text_view() {
            return;
        }
        // A merge conflict at the cursor takes the Quick Fix over LSP code
        // actions, like VS Code's Accept Current / Incoming / Both lenses:
        // resolving markers is what the user wants there, and it needs no
        // server round-trip.
        let cursor_row = self.editor.cursor_row;
        if menu == ActionMenu::QuickFix
            && crate::merge::conflict_containing(self.editor.conflicts(), cursor_row).is_some()
        {
            self.open_merge_conflict_picker();
            return;
        }
        let Some(path) = self.editor.path.clone() else {
            self.status = String::from("No file open");
            return;
        };
        let (start, end, diagnostics) = if menu == ActionMenu::QuickFix {
            self.code_action_request()
        } else {
            self.sync_lsp();
            let end = document_end(&self.editor);
            ((0, 0), end, self.editor.diagnostics_in_line_range(0, end.0))
        };
        let Some(lsp) = self.lsp.manager.as_mut() else {
            self.status = String::from("No language server for this file");
            return;
        };
        self.code_action_path = Some(path.clone());
        self.action_menu = menu;
        let id = lsp.request_code_action(path, start, end, diagnostics, menu.kind());
        self.code_action_request_id = Some(id);
        self.code_action_pending_resolve = false;
        self.code_action_baseline = self.edit_seqs_in_every_group();
        self.status = match menu {
            ActionMenu::QuickFix => "Finding quick fixes",
            ActionMenu::Source => "Finding source actions",
            ActionMenu::OrganizeImports => "Organizing imports",
        }
        .into();
    }

    pub fn drain_lsp_code_actions(&mut self) -> bool {
        let Some(lsp) = self.lsp.manager.as_ref() else {
            return false;
        };
        let Some(reply) = take_reply(
            &mut self.code_action_request_id,
            || lsp.drain_code_action(),
            |r| r.request_id,
        ) else {
            return false;
        };
        let (items, unsupported) = (reply.items, reply.unsupported);
        let was_resolve = std::mem::take(&mut self.code_action_pending_resolve);
        if let Some(pending) = self.source_save.take() {
            self.land_save_action(pending, items, was_resolve);
            return true;
        }
        if self
            .code_action_path
            .as_ref()
            .is_some_and(|p| Some(p) != self.editor.path.as_ref())
        {
            self.status = String::from("Quick fix cancelled: active file changed");
            return true;
        }
        if self.action_menu != ActionMenu::QuickFix {
            let mut items = items.unwrap_or_default();
            if was_resolve {
                if let Some(item) = items.pop() {
                    self.apply_resolved_code_action(item);
                } else {
                    self.status = "Source action could not be resolved".into();
                }
            } else if items.is_empty() {
                self.status = if self.action_menu == ActionMenu::OrganizeImports {
                    "No Organize Imports action available"
                } else {
                    "No source actions available"
                }
                .into();
            } else if self.action_menu == ActionMenu::OrganizeImports && items.len() == 1 {
                self.apply_code_action(items.pop().unwrap());
            } else {
                self.open_code_action_picker(items);
            }
            return true;
        }
        if unsupported {
            // No code-action server, but a seated navigator can still take
            // the diagnostic under the caret (#374).
            if self.navigator_fix_candidate().is_some() {
                self.open_code_action_picker(Vec::new());
            } else {
                self.status = String::from("No quick fixes: no code-action server for this file");
            }
            return true;
        }
        // A resolve reply carries the one action the user already chose, now with
        // its edit filled in: apply it directly instead of re-opening a menu.
        if was_resolve {
            match items.and_then(|mut v| v.pop()) {
                Some(item) => self.apply_resolved_code_action(item),
                None => self.status = String::from("Quick fix could not be resolved"),
            }
            return true;
        }
        match items {
            Some(items) if items.len() == 1 && items[0].needs_resolve => {
                // A single resolve-only action (e.g. a deferred auto-import):
                // resolve it straight away rather than popping a one-row menu.
                self.resolve_and_apply_code_action(items.into_iter().next().unwrap());
            }
            Some(items) if !items.is_empty() => self.open_code_action_picker(items),
            // Nothing from the server: the navigator entry alone, when a
            // diagnostic sits under the caret (#374).
            _ if self.navigator_fix_candidate().is_some() => {
                self.open_code_action_picker(Vec::new());
            }
            _ => self.status = String::from("No quick fixes available here"),
        }
        true
    }

    /// Present the available code actions in the shared list picker, tagging
    /// each row with its index into `pending_code_actions`. When a diagnostic
    /// sits under the caret, one more row follows the server's: Fix with
    /// Navigator (#374), at index `items.len()`, offered whether or not a
    /// navigator is seated (the action says so if none is).
    pub(in crate::app) fn open_code_action_picker(
        &mut self,
        items: Vec<crate::lsp::manager::CodeActionItem>,
    ) {
        use crate::widgets::list_picker::{ListPicker, ListPurpose, ListRow};
        let mut rows: Vec<ListRow> = items
            .iter()
            .enumerate()
            .map(|(i, item)| ListRow {
                id: i.to_string(),
                label: if item.is_preferred {
                    format!("{} (preferred)", item.title)
                } else {
                    item.title.clone()
                },
            })
            .collect();
        if self.action_menu == ActionMenu::QuickFix && self.navigator_fix_candidate().is_some() {
            rows.push(ListRow {
                id: String::from("navigator"),
                label: String::from("Fix with Navigator"),
            });
        }
        self.pending_code_actions = items;
        let (title, empty) = match self.action_menu {
            ActionMenu::QuickFix => ("Quick Fix", "No quick fixes available here"),
            ActionMenu::Source => ("Source Action", "No source actions available"),
            ActionMenu::OrganizeImports => {
                ("Organize Imports", "No Organize Imports action available")
            }
        };
        self.open_list_picker(ListPicker::new(ListPurpose::CodeAction, title, rows), empty);
    }

    /// Apply the chosen code action: edits first (as one undo step, like rename),
    /// then any command. A resolve-only action is sent for resolution first; its
    /// resolved edit/command arrives back through [`Self::drain_lsp_code_actions`].
    pub(in crate::app) fn apply_code_action(&mut self, item: crate::lsp::manager::CodeActionItem) {
        if item.needs_resolve {
            self.resolve_and_apply_code_action(item);
            return;
        }
        self.apply_resolved_code_action(item);
    }

    /// Apply an action that already carries its edit / command (the leaf of both
    /// the direct and the post-resolve paths). Never re-resolves, so a server
    /// that returns a still-edit-less action after resolve can't loop.
    pub(in crate::app) fn apply_resolved_code_action(
        &mut self,
        item: crate::lsp::manager::CodeActionItem,
    ) {
        self.submit_server_edit(
            item.server,
            Some(item.title),
            item.edits,
            EditOrigin::Action {
                path: self
                    .code_action_path
                    .clone()
                    .or_else(|| self.editor.path.clone()),
                command: item.command,
            },
        );
    }

    /// Send a resolve-only action for `codeAction/resolve`; the resolved item
    /// comes back as a single-item reply that the drain applies.
    pub(in crate::app) fn resolve_and_apply_code_action(
        &mut self,
        item: crate::lsp::manager::CodeActionItem,
    ) {
        let Some(action) = item.resolve_action else {
            self.status = format!("Quick fix cannot be resolved: {}", item.title);
            return;
        };
        let Some(path) = self.editor.path.clone() else {
            return;
        };
        let Some(lsp) = self.lsp.manager.as_mut() else {
            return;
        };
        let id = lsp.request_code_action_resolve(path, item.server, action);
        self.code_action_request_id = Some(id);
        self.code_action_pending_resolve = true;
        self.status = String::from("Resolving quick fix");
    }
}

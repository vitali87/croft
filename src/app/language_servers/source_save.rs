//! Source actions on save (#1396). Send each kind the buffer produced by
//! the last one. The existing deferred-save deadline covers the entire
//! chain and its optional formatter, including background tabs.

use super::code_actions::document_end;
use super::format::paths_match;
use super::*;
use crate::lsp::manager::{CodeActionItem, WorkspaceEditOp};
use crate::widgets::editor::Editor;
use std::collections::VecDeque;

pub(in crate::app) struct SourceSave {
    path: PathBuf,
    tab_id: u64,
    seq: u64,
    remaining: VecDeque<String>,
    format: bool,
}

impl App {
    /// Merge kinds independently, so a language can turn off just one of
    /// the globally enabled actions. Fixes run before import cleanup.
    pub(in crate::app) fn save_action_kinds(
        &self,
        tab: &Editor,
        automatic: bool,
    ) -> VecDeque<String> {
        if self.lsp.manager.is_none() || tab.scratch || tab.has_non_text_view() {
            return VecDeque::new();
        }
        let local = self
            .language_prefs_for(editor_scope_id(tab))
            .map(|l| &l.code_actions_on_save);
        if self.code_actions_on_save.is_empty() && local.is_none_or(|actions| actions.is_empty()) {
            return VecDeque::new();
        }
        let mut settings = self.code_actions_on_save.clone();
        if let Some(actions) = local {
            settings.extend(actions.clone());
        }
        let mut kinds: Vec<_> = settings
            .into_iter()
            .filter_map(|(kind, when)| {
                let enabled = when.as_str() == Some("always")
                    || (!automatic
                        && (when.as_str() == Some("explicit") || when.as_bool() == Some(true)));
                (enabled && kind.starts_with("source.") && kind.len() > "source.".len())
                    .then_some(kind)
            })
            .collect();
        kinds.sort_by_key(|kind| match kind.as_str() {
            "source.organizeImports" => 2,
            k if k == "source.fixAll" || k.starts_with("source.fixAll.") => 0,
            _ => 1,
        });
        kinds.into()
    }

    pub(in crate::app) fn start_save_actions(
        &mut self,
        path: &Path,
        tab_id: u64,
        automatic: bool,
        format: bool,
    ) -> bool {
        let Some(tab) = self.find_open_tab_for_format(path, Some(tab_id)) else {
            return false;
        };
        let remaining = self.save_action_kinds(tab, automatic);
        if remaining.is_empty()
            || self
                .approval_check
                .as_ref()
                .is_some_and(|check| check.path == path)
        {
            return false;
        }
        let save = SourceSave {
            path: path.to_path_buf(),
            tab_id,
            seq: tab.edit_seq,
            remaining,
            format,
        };
        self.next_save_action(save);
        true
    }

    fn next_save_action(&mut self, mut save: SourceSave) {
        let target = Some(save.tab_id);
        if let Some(kind) = save.remaining.pop_front() {
            let Some(tab) = self.find_open_tab_for_format(&save.path, target) else {
                self.complete_pending_save();
                return;
            };
            let end = document_end(tab);
            let diagnostics = tab.diagnostics_in_line_range(0, end.0);
            let text = tab.document_text();
            save.seq = tab.edit_seq;
            self.send_format_target_text(&save.path, target, text, save.seq);
            if let Some(lsp) = self.lsp.manager.as_mut() {
                self.status = format!("Running {kind} before saving");
                self.code_action_request_id = Some(lsp.request_code_action(
                    save.path.clone(),
                    (0, 0),
                    end,
                    diagnostics,
                    Some(kind),
                ));
                self.code_action_pending_resolve = false;
                self.source_save = Some(save);
                return;
            }
        }
        self.format_request_held_path = None;
        if !save.format || !self.start_format_document_for(save.path, target) {
            self.complete_pending_save();
        }
    }

    /// Apply only edits to the requested file. A workspace setting must
    /// never invoke an opaque server command or a multi-file refactor.
    /// Those remain available through the interactive Source Action picker.
    pub(super) fn land_save_action(
        &mut self,
        save: SourceSave,
        items: Option<Vec<CodeActionItem>>,
        resolved: bool,
    ) {
        let target = Some(save.tab_id);
        if !self.pending_format_save_matches(&save.path, target) {
            self.format_request_held_path = None;
            return;
        }
        if self.format_target_seq_for(&save.path, target) != Some(save.seq) {
            self.save_without_formatting("the file changed while applying source actions");
            return;
        }
        let Some(item) = items.and_then(|items| items.into_iter().next()) else {
            self.next_save_action(save);
            return;
        };
        if !resolved
            && item.needs_resolve
            && let Some(action) = item.resolve_action
            && let Some(lsp) = self.lsp.manager.as_mut()
        {
            self.code_action_request_id =
                Some(lsp.request_code_action_resolve(save.path.clone(), item.server, action));
            self.code_action_pending_resolve = true;
            self.source_save = Some(save);
            return;
        }

        if let Ok(ops) = item.edits {
            // A non-primary split holds its document on the server at the
            // sentinel sequence used by send_format_target_text. Its own
            // editor sequence was checked above, including after resolve.
            let sent_seq = if self.format_request_held_path.as_ref() == Some(&save.path) {
                u64::MAX
            } else {
                save.seq
            };
            let mut spans = Vec::new();
            let mut valid = true;
            for op in ops {
                match op {
                    WorkspaceEditOp::TextEdits {
                        path,
                        version,
                        edits,
                    } if paths_match(&path, &save.path)
                        && self.lsp.manager.as_ref().is_some_and(|lsp| match version {
                            Some(v) => lsp.document_version_matches(&save.path, v, sent_seq),
                            None => !lsp.has_pending_doc_sync(&save.path, sent_seq),
                        }) =>
                    {
                        spans.extend(edits)
                    }
                    // Some servers send an inert create for every target.
                    WorkspaceEditOp::CreateFile {
                        path,
                        ignore_if_exists: true,
                        overwrite: false,
                    } if paths_match(&path, &save.path) && path.is_file() => {}
                    _ => {
                        valid = false;
                        break;
                    }
                }
            }
            if valid
                && !spans.is_empty()
                && self
                    .find_open_tab_for_format(&save.path, target)
                    .is_some_and(|tab| {
                        super::server_edits::validate(&tab.lines, tab.sends_final_newline(), &spans)
                            .is_ok()
                    })
            {
                self.apply_format_edits_to_open_tab(&save.path, target, &spans);
            }
        }
        self.next_save_action(save);
    }
}

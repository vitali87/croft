//! Source actions on save (#1396). Send each kind the buffer produced by
//! the last one. The existing deferred-save deadline covers the entire
//! chain and its optional formatter, including background tabs.

use super::code_actions::document_end;
use super::format::paths_match;
use super::*;
use crate::lsp::manager::{CodeActionItem, WorkspaceEditOp};
use crate::widgets::editor::Editor;
use std::collections::{HashSet, VecDeque};

/// Safety bound on repeated action passes within a single save kind so a
/// server that keeps synthesizing new titles cannot loop forever.
const MAX_SAVE_ACTIONS_PER_KIND: usize = 16;

type ActionKey = (String, Option<String>, String);

fn action_key(item: &CodeActionItem) -> ActionKey {
    (item.server.clone(), item.kind.clone(), item.title.clone())
}

fn can_produce_save_edits(item: &CodeActionItem) -> bool {
    (item.needs_resolve && item.resolve_action.is_some())
        || item.edits.as_ref().is_ok_and(|ops| !ops.is_empty())
}

pub(in crate::app) struct SourceSave {
    path: PathBuf,
    tab_id: u64,
    seq: u64,
    remaining: VecDeque<String>,
    current_kind: Option<String>,
    pending_actions: VecDeque<CodeActionItem>,
    attempted: HashSet<ActionKey>,
    applied_in_kind: usize,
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
        // Asking would open a Plain Text buffer on the server its name
        // suggests (#1066).
        if let Some(path) = tab.path.as_deref()
            && self.format_target_refusal(path, Some(tab.tab_id)).is_some()
        {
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
            current_kind: None,
            pending_actions: VecDeque::new(),
            attempted: HashSet::new(),
            applied_in_kind: 0,
            format,
        };
        self.next_save_action(save);
        true
    }

    fn next_save_action(&mut self, mut save: SourceSave) {
        save.current_kind = None;
        save.pending_actions.clear();
        save.attempted.clear();
        save.applied_in_kind = 0;
        if let Some(kind) = save.remaining.pop_front() {
            save.current_kind = Some(kind.clone());
            self.request_save_action_kind(save, kind);
            return;
        }
        self.finish_save_actions(save);
    }

    fn request_save_action_kind(&mut self, mut save: SourceSave, kind: String) {
        let target = Some(save.tab_id);
        let Some(tab) = self.find_open_tab_for_format(&save.path, target) else {
            self.complete_pending_save();
            return;
        };
        // The last action can have rewritten the line that names the language.
        if self.format_target_refusal(&save.path, target).is_some() {
            self.finish_save_actions(save);
            return;
        }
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
        self.finish_save_actions(save);
    }

    fn finish_save_actions(&mut self, save: SourceSave) {
        let target = Some(save.tab_id);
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
        mut save: SourceSave,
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
        if resolved {
            let applied = items
                .and_then(|mut v| v.pop())
                .is_some_and(|item| self.try_apply_save_action(&save, &item));
            if applied {
                self.after_save_action_applied(save);
                return;
            }
            self.process_pending_save_actions(save);
            return;
        }
        save.pending_actions = items
            .unwrap_or_default()
            .into_iter()
            .filter(|item| {
                !save.attempted.contains(&action_key(item)) && can_produce_save_edits(item)
            })
            .collect();
        self.process_pending_save_actions(save);
    }

    fn process_pending_save_actions(&mut self, mut save: SourceSave) {
        while let Some(item) = save.pending_actions.pop_front() {
            save.attempted.insert(action_key(&item));
            if item.needs_resolve {
                if let Some(action) = item.resolve_action
                    && let Some(lsp) = self.lsp.manager.as_mut()
                {
                    self.code_action_request_id = Some(lsp.request_code_action_resolve(
                        save.path.clone(),
                        item.server,
                        action,
                    ));
                    self.code_action_pending_resolve = true;
                    self.source_save = Some(save);
                    return;
                }
                continue;
            }
            if self.try_apply_save_action(&save, &item) {
                self.after_save_action_applied(save);
                return;
            }
        }
        self.next_save_action(save);
    }

    fn after_save_action_applied(&mut self, mut save: SourceSave) {
        save.applied_in_kind += 1;
        if !save.pending_actions.is_empty()
            && save.applied_in_kind < MAX_SAVE_ACTIONS_PER_KIND
            && let Some(kind) = save.current_kind.clone()
        {
            // Remaining actions were computed against the pre-edit buffer;
            // re-sync and re-request this kind so their edits and resolve
            // payloads see the updated document.
            save.pending_actions.clear();
            self.request_save_action_kind(save, kind);
            return;
        }
        self.next_save_action(save);
    }

    fn try_apply_save_action(&mut self, save: &SourceSave, item: &CodeActionItem) -> bool {
        let target = Some(save.tab_id);
        let Ok(ops) = &item.edits else {
            return false;
        };
        // A non-primary split holds its document on the server at the
        // sentinel sequence used by send_format_target_text. Its own
        // editor sequence was checked above, including after resolve.
        let sent_seq = if self.format_request_held_path.as_ref() == Some(&save.path) {
            u64::MAX
        } else {
            save.seq
        };
        let mut spans = Vec::new();
        for op in ops {
            match op {
                WorkspaceEditOp::TextEdits {
                    path,
                    version,
                    edits,
                } if paths_match(path, &save.path)
                    && self.lsp.manager.as_ref().is_some_and(|lsp| match version {
                        Some(v) => lsp.document_version_matches(&save.path, *v, sent_seq),
                        None => !lsp.has_pending_doc_sync(&save.path, sent_seq),
                    }) =>
                {
                    spans.extend(edits.iter().cloned());
                }
                // Some servers send an inert create for every target.
                WorkspaceEditOp::CreateFile {
                    path,
                    ignore_if_exists: true,
                    overwrite: false,
                } if paths_match(path, &save.path) && path.is_file() => {}
                _ => return false,
            }
        }
        if spans.is_empty()
            || !self
                .find_open_tab_for_format(&save.path, target)
                .is_some_and(|tab| {
                    super::server_edits::validate(&tab.lines, tab.sends_final_newline(), &spans)
                        .is_ok()
                })
        {
            return false;
        }
        self.apply_format_edits_to_open_tab(&save.path, target, &spans)
            .is_some_and(|applied| applied > 0)
    }
}

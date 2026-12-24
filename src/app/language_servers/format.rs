//! Format Document and Format Selection: the server's reply or Prettier's run applied to
//! the tab it formats, and format-on-save, which writes the file unformatted once its
//! formatter has taken too long.

use super::*;

/// Why a Format Document or Format Selection is not sent (#1089).
const FORMAT_WAITS_FOR_SAVE: &str =
    "Formatting waits: another tab's format on save is still running";
const FORMAT_WAITS_FOR_CHECK: &str = "Formatting waits: an approval check is reading this file";

/// Why a file two splits hold under different languages is not formatted.
const FORMAT_OTHER_LANGUAGE: &str =
    "Formatting skipped: another split has this file open in a different language";

/// Compare two paths for identity, falling back to canonical paths when one
/// side went through a symlink (such as macOS `/var` vs `/private/var`).
pub(super) fn paths_match(a: &std::path::Path, b: &std::path::Path) -> bool {
    a == b
        || a.canonicalize()
            .ok()
            .is_some_and(|ca| b.canonicalize().ok().as_deref() == Some(ca.as_path()))
}

/// The Prettier that formats `tab` (#1255), or `None` when its project has
/// none, or when the Language Mode picked for the tab is not the one the
/// file's name gives (#1066): Prettier goes by the name alone, so it would
/// format a Plain Text tab as what the user said it isn't.
pub(in crate::app) fn prettier_for_tab(tab: &crate::widgets::editor::Editor) -> Option<PathBuf> {
    let path = tab.path.as_deref()?;
    let by_name = || {
        let first_line = tab.lines.first().map(String::as_str);
        crate::highlight::lang_for_path_and_first_line(path, first_line)
    };
    if tab.language_picked_by_hand() && tab.language() != by_name() {
        return None;
    }
    crate::prettier::for_file(path)
}

impl App {
    /// Locate the buffer tab holding `path` across the active group and all
    /// inactive split groups (#1089). When `buffer_id` is `Some`, matches only
    /// that specific tab instance so a clean copy in another split cannot
    /// shadow a dirty one.
    pub(in crate::app) fn find_open_tab_for_format(
        &self,
        path: &std::path::Path,
        buffer_id: Option<u64>,
    ) -> Option<&crate::widgets::editor::Editor> {
        if let Some(id) = buffer_id {
            for group in self.editor_layout.all_groups(&self.editor) {
                if let Some(ed) = group.editors.iter().find(|e| {
                    e.tab_id == id
                        && e.diff.is_none()
                        && e.path.as_deref().is_some_and(|p| paths_match(p, path))
                }) {
                    return Some(ed);
                }
            }
            return None;
        }
        if let Some(idx) = self.editor.find_buffer_tab(path) {
            return Some(&self.editor.editors[idx]);
        }
        for group in self.editor_layout.inactive_groups() {
            if let Some(idx) = group.find_buffer_tab(path) {
                return Some(&group.editors[idx]);
            }
        }
        None
    }

    /// Apply format edits to the buffer tab holding `path` in either the
    /// active group or an inactive split group (#1089). When `buffer_id` is
    /// `Some`, applies only to that exact tab instance.
    pub(in crate::app) fn apply_format_edits_to_open_tab(
        &mut self,
        path: &std::path::Path,
        buffer_id: Option<u64>,
        edits: &[crate::widgets::editor::TextSpanEdit],
    ) -> Option<usize> {
        if let Some(id) = buffer_id {
            if let Some(ed) = self.editor.editors.iter_mut().find(|e| {
                e.tab_id == id
                    && e.diff.is_none()
                    && e.path.as_deref().is_some_and(|p| paths_match(p, path))
            }) {
                let applied = ed.apply_span_edits(edits);
                self.editor.clamp_cursor();
                return Some(applied);
            }
            for group in self.editor_layout.inactive_groups_mut() {
                if let Some(ed) = group.editors.iter_mut().find(|e| {
                    e.tab_id == id
                        && e.diff.is_none()
                        && e.path.as_deref().is_some_and(|p| paths_match(p, path))
                }) {
                    let applied = ed.apply_span_edits(edits);
                    group.clamp_cursor();
                    return Some(applied);
                }
            }
            return None;
        }
        if let Some(applied) = self.editor.apply_rename_to_open_tab(path, edits) {
            self.editor.clamp_cursor();
            return Some(applied);
        }
        for group in self.editor_layout.inactive_groups_mut() {
            if let Some(applied) = group.apply_rename_to_open_tab(path, edits) {
                group.clamp_cursor();
                return Some(applied);
            }
        }
        None
    }

    /// Whether an arriving format reply for `(path, buffer_id)` belongs to the
    /// currently armed deferred save (#1089). Prevents a stale or unrelated
    /// format job from completing a later queued file's save.
    pub(in crate::app) fn pending_format_save_matches(
        &self,
        path: &std::path::Path,
        buffer_id: Option<u64>,
    ) -> bool {
        self.save_after_format
            .as_deref()
            .is_some_and(|pending| paths_match(pending, path))
            && match (self.save_after_format_buffer, buffer_id) {
                (Some(a), Some(b)) => a == b,
                _ => true,
            }
    }

    /// VS Code "Format Document" (Cmd+Opt+Shift+F): ask the language server to
    /// reformat the active buffer. No-op on read-only diff / sheet / image
    /// tabs. The reply is applied in [`drain_lsp_format`].
    pub(in crate::app) fn start_format_document(&mut self) {
        if self.editor.has_non_text_view() {
            return;
        }
        let Some(path) = self.editor.path.clone() else {
            self.status = String::from("No file open");
            return;
        };
        let buffer_id = self.editor.tab_id;
        if self.format_on_save_in_flight_elsewhere(&path, Some(buffer_id)) {
            self.status = String::from(FORMAT_WAITS_FOR_SAVE);
            return;
        }
        self.start_format_document_for(path, Some(buffer_id));
    }

    /// Forget the LSP format request in flight, if any, with everything
    /// that rides on it: its reply will not be applied, so the hold it put
    /// on its file's server text ends with it (#1089). Returns whether one
    /// was in flight.
    pub(in crate::app) fn abandon_format_request(&mut self) -> bool {
        self.format_request_seq = None;
        self.format_request_buffer = None;
        self.format_request_held_path = None;
        self.format_request_selection = false;
        let pending = self.format_request_id.take().is_some();
        if self.source_save.take().is_some() {
            self.code_action_request_id = None;
            self.code_action_pending_resolve = false;
            return true;
        }
        pending
    }

    /// Whether a format-on-save is waiting on the LSP reply for another tab
    /// than `(path, buffer_id)` (#1089). A Format Document or Format
    /// Selection sent now would replace that request, and the save would
    /// lose its formatting, so it waits instead.
    fn format_on_save_in_flight_elsewhere(&self, path: &Path, buffer_id: Option<u64>) -> bool {
        self.source_save.is_some()
            || self.format_request_id.is_some()
                && self.save_after_format.is_some()
                && !self.pending_format_save_matches(path, buffer_id)
    }

    /// Put the target tab's own text on the server right before a format
    /// request for it (#1089). `sync_lsp` sends only a file's primary tab
    /// and tells tabs apart by edit count alone, so the text it last sent
    /// can be another split's: an answer computed from that would land in
    /// this tab. A target that is not the primary tab holds its file back
    /// from `sync_lsp` until the reply lands, and the primary's text goes
    /// back then. A request still in flight is replaced by the new one, so
    /// its hold ends here.
    pub(super) fn send_format_target_text(
        &mut self,
        path: &Path,
        buffer_id: Option<u64>,
        text: String,
        seq: u64,
    ) {
        self.abandon_format_request();
        self.sync_lsp();
        let primary = self
            .lsp_doc_tabs()
            .find(|(t, _)| t.path.as_deref() == Some(path))
            .map(|(t, _)| t.tab_id);
        let held = buffer_id.is_some() && primary != buffer_id;
        let Some(lsp) = self.lsp.manager.as_mut() else {
            return;
        };
        let seen = if held { u64::MAX } else { seq };
        if self.lsp.last_seen.contains_key(path) {
            lsp.change_doc_seq(path.to_path_buf(), text, seen);
        } else {
            lsp.open_doc_seq(path.to_path_buf(), text, seen);
        }
        self.lsp.last_seen.insert(path.to_path_buf(), seen);
        if held {
            self.lsp.last_seen_tab.remove(path);
        } else if let Some(tab_id) = buffer_id.or(primary) {
            self.lsp.last_seen_tab.insert(path.to_path_buf(), tab_id);
        } else {
            self.lsp.last_seen_tab.remove(path);
        }
        self.format_request_held_path = held.then(|| path.to_path_buf());
    }

    /// Why the tab `(path, buffer_id)` may not be sent to a language server
    /// for formatting (#1066), or `None` when it may: its Language Mode has no
    /// server (Plain Text), or the file is open there under another tab's.
    /// Sending it anyway would open it on the server its name suggests.
    pub(super) fn format_target_refusal(
        &self,
        path: &Path,
        buffer_id: Option<u64>,
    ) -> Option<&'static str> {
        let tab = self.find_open_tab_for_format(path, buffer_id)?;
        let Some(lang) = tab_lsp_language(tab) else {
            return Some("No formatter available for this file");
        };
        let primary = self
            .lsp_doc_tabs()
            .find(|(t, _)| t.path.as_deref() == Some(path))
            .map(|(_, lang)| lang);
        primary
            .is_some_and(|primary| primary != lang)
            .then_some(FORMAT_OTHER_LANGUAGE)
    }

    /// Request formatting (Prettier or LSP) for an open buffer tab at `path`
    /// (and optional `buffer_id`), whether it is active, a background tab, or
    /// in an inactive split (#1089). Returns true if a format job/request was
    /// started, or the save waiting on it was settled without one.
    pub(in crate::app) fn start_format_document_for(
        &mut self,
        path: PathBuf,
        buffer_id: Option<u64>,
    ) -> bool {
        let Some((has_non_text, sent, indent, seq, prettier)) =
            self.find_open_tab_for_format(&path, buffer_id).map(|tab| {
                (
                    tab.has_non_text_view(),
                    tab.document_text(),
                    tab.indent_preference(),
                    tab.edit_seq,
                    prettier_for_tab(tab),
                )
            })
        else {
            return false;
        };
        if has_non_text {
            return false;
        }
        // A Prettier project formats with its own Prettier and config, as
        // VS Code's Prettier extension does; tsserver's formatter knows
        // neither (#1255).
        if let Some(bin) = prettier {
            self.prettier_job = Some(crate::prettier::Job::spawn(bin, path, sent));
            self.prettier_job_buffer = buffer_id;
            self.status = String::from("Formatting document with Prettier");
            return true;
        }
        if self.lsp.manager.is_none() {
            self.status = String::from("No language server for this file");
            return false;
        }
        // The server holds a proposal's text for this file while an approval
        // check reads it (#347): a request now would format the proposal, and
        // sending this tab's text would pull it out from under the check. A
        // save waiting on the format goes to disk as typed instead.
        if self.approval_check.as_ref().is_some_and(|c| c.path == path) {
            if self.pending_format_save_matches(&path, buffer_id) {
                self.save_without_formatting("an approval check is reading its text");
                return true;
            }
            self.status = String::from(FORMAT_WAITS_FOR_CHECK);
            return false;
        }
        if let Some(why) = self.format_target_refusal(&path, buffer_id) {
            if self.pending_format_save_matches(&path, buffer_id) {
                self.abandon_format_request();
                self.complete_pending_save();
                return true;
            }
            self.status = String::from(why);
            return false;
        }
        // Mirror the editor's indentation preference; servers that carry their
        // own config (rustfmt, ruff) ignore these but the fields are
        // required by the LSP request.
        let (tab_size, insert_spaces) = indent;
        self.send_format_target_text(&path, buffer_id, sent, seq);
        let Some(lsp) = self.lsp.manager.as_mut() else {
            return false;
        };
        let id = lsp.request_formatting(path, tab_size, insert_spaces);
        self.format_request_id = Some(id);
        self.format_request_seq = Some(seq);
        self.format_request_buffer = buffer_id;
        self.format_request_selection = false;
        self.status = String::from("Formatting document");
        true
    }

    /// The `edit_seq` of the tab a format reply for `path` lands in (active
    /// group or inactive split), or `None` when no tab holds it.
    #[cfg(test)]
    pub(in crate::app) fn format_target_seq(&self, path: &std::path::Path) -> Option<u64> {
        self.format_target_seq_for(path, None)
    }

    /// The `edit_seq` of the tab `(path, buffer_id)` identifies, or `None`
    /// when no matching tab holds it.
    pub(in crate::app) fn format_target_seq_for(
        &self,
        path: &std::path::Path,
        buffer_id: Option<u64>,
    ) -> Option<u64> {
        self.find_open_tab_for_format(path, buffer_id)
            .map(|e| e.edit_seq)
    }

    /// "Format Selection" (#254): `textDocument/rangeFormatting` over the
    /// primary selection, applied through the same reply path as
    /// whole-document formatting.
    pub(in crate::app) fn format_selection(&mut self) {
        if self.editor.has_non_text_view() {
            return;
        }
        let Some(sel) = self.editor.selection.filter(|s| s.has_area()) else {
            self.status = String::from("Select something to format");
            return;
        };
        let Some(path) = self.editor.path.clone() else {
            self.status = String::from("No file open");
            return;
        };
        let ((sr, sc), (er, ec)) = sel.normalised();
        let start = self.editor.pos_to_utf16(sr, sc);
        let end = self.editor.pos_to_utf16(er, ec);
        let (tab_size, insert_spaces) = self.editor.indent_preference();
        let buffer_id = self.editor.tab_id;
        let seq = self.editor.edit_seq;
        if self.lsp.manager.is_none() {
            self.status = String::from("No language server for this file");
            return;
        }
        // A range reply cannot complete a whole-document save, even
        // when both requests target the same tab.
        if (self.source_save.is_some() || self.format_request_id.is_some())
            && self.save_after_format.is_some()
        {
            self.status = String::from(FORMAT_WAITS_FOR_SAVE);
            return;
        }
        if self.approval_check.as_ref().is_some_and(|c| c.path == path) {
            self.status = String::from(FORMAT_WAITS_FOR_CHECK);
            return;
        }
        if let Some(why) = self.format_target_refusal(&path, Some(buffer_id)) {
            self.status = String::from(why);
            return;
        }
        let text = self.editor.document_text();
        self.send_format_target_text(&path, Some(buffer_id), text, seq);
        let Some(lsp) = self.lsp.manager.as_mut() else {
            return;
        };
        let id = lsp.request_range_formatting(path, start, end, tab_size, insert_spaces);
        self.format_request_id = Some(id);
        self.format_request_seq = Some(seq);
        self.format_request_buffer = Some(buffer_id);
        self.format_request_selection = true;
        self.status = String::from("Formatting selection");
    }

    /// Apply a finished Prettier run to the tab it formatted, then let the
    /// save it held go ahead. A buffer edited while Prettier ran keeps the
    /// edit: the result only fits the text that was sent.
    pub fn drain_prettier_format(&mut self) -> bool {
        let Some(reply) = self
            .prettier_job
            .as_ref()
            .and_then(|job| job.poll(std::time::Instant::now()))
        else {
            return false;
        };
        let Some(job) = self.prettier_job.take() else {
            return false;
        };
        let job_buf = self.prettier_job_buffer.take();
        let matches_pending = self.pending_format_save_matches(&job.path, job_buf);
        let formatted = match reply {
            Ok(formatted) => formatted,
            Err(e) => {
                // Said after the save, which would otherwise cover it with
                // "Saved".
                if matches_pending {
                    self.complete_pending_save();
                }
                self.status = match matches_pending {
                    true => format!("Prettier failed: {e}; saved without formatting"),
                    false => format!("Prettier failed: {e}"),
                };
                return true;
            }
        };
        let buffer = self.find_open_tab_for_format(&job.path, job_buf).map(|e| {
            (
                e.document_text(),
                e.lines.clone(),
                e.has_final_newline(),
                prettier_for_tab(e).is_some(),
            )
        });
        self.status = match buffer {
            Some((.., false)) => {
                String::from("Prettier result dropped: the Language Mode changed while it ran")
            }
            Some((text, lines, final_newline, _)) if text == job.sent => {
                if formatted == job.sent {
                    String::from("Document already formatted")
                } else {
                    // The buffer keeps no line for a final newline it already
                    // has; one Prettier adds becomes the empty last line that
                    // writes it.
                    let body = match final_newline {
                        true => formatted.strip_suffix('\n').unwrap_or(&formatted),
                        false => &formatted,
                    };
                    let edits = crate::prettier::edits_for(&lines, body);
                    self.apply_format_edits_to_open_tab(&job.path, job_buf, &edits);
                    String::from("Formatted document with Prettier")
                }
            }
            Some(_) => String::from("Prettier result dropped: the file changed while it ran"),
            None => String::from("Format failed: document not open"),
        };
        if matches_pending {
            self.complete_pending_save();
        }
        true
    }

    pub fn drain_lsp_format(&mut self) -> bool {
        self.drain_lsp_format_at(std::time::Instant::now())
    }

    /// Apply a formatter reply that has arrived, or, once a format-on-save
    /// has waited `FORMAT_ON_SAVE_TIMEOUT` with none, write its file
    /// unformatted: a busy, hung or unreachable server left it unsaved for
    /// good (#1491). Returns true when the next frame should redraw.
    pub(in crate::app) fn drain_lsp_format_at(&mut self, now: std::time::Instant) -> bool {
        let reply = match self.lsp.manager.as_ref() {
            Some(lsp) => take_reply(
                &mut self.format_request_id,
                || lsp.drain_formatting(),
                |r| r.request_id,
            ),
            None => None,
        };
        let Some(reply) = reply else {
            let overdue = self.save_after_format.is_some()
                && self
                    .format_save_deadline
                    .is_some_and(|deadline| now >= deadline);
            if overdue {
                let secs = FORMAT_ON_SAVE_TIMEOUT.as_secs();
                let who = if self.source_save.is_some() {
                    "a source action"
                } else {
                    "the formatter"
                };
                self.save_without_formatting(&format!("{who} did not answer in {secs} s"));
            }
            return overdue;
        };
        self.land_format(
            reply.edits,
            reply.unsupported,
            Some(reply.path),
            reply.server.as_deref(),
        );
        true
    }

    /// Write a format-on-save's file now, unformatted, and drop the reply
    /// it was waiting on, which would otherwise land on the saved text.
    pub(in crate::app) fn save_without_formatting(&mut self, reason: &str) {
        let Some(path) = self.save_after_format.clone() else {
            return;
        };
        let buffer_id = self.save_after_format_buffer;
        self.abandon_format_request();
        self.prettier_job = None;
        self.prettier_job_buffer = None;
        self.complete_pending_save();
        // A refused write (a disk conflict, a lossy encoding) or a skipped
        // one (the tab was closed meanwhile) keeps the status it set.
        if self.tab_is_saved(&path, buffer_id) {
            self.status = format!(
                "Saved {} without formatting: {reason}",
                self.status_path(&path)
            );
        }
    }

    /// Whether the specific tab `(path, buffer_id)` (or all tabs for `path`
    /// when `buffer_id` is `None`) is open and clean.
    fn tab_is_saved(&self, path: &Path, buffer_id: Option<u64>) -> bool {
        match buffer_id {
            Some(id) => self
                .find_open_tab_for_format(path, Some(id))
                .is_some_and(|e| !e.dirty),
            None => self.path_is_saved(path),
        }
    }

    /// Whether `path` is open in some tab, in any split, and none of its
    /// tabs has unsaved edits. A closed file was not written, so it is not
    /// saved either.
    pub(in crate::app) fn path_is_saved(&self, path: &Path) -> bool {
        let mut tabs = self
            .editor_layout
            .all_groups(&self.editor)
            .flat_map(|g| g.editors.iter())
            .filter(|e| e.path.as_deref() == Some(path))
            .peekable();
        tabs.peek().is_some() && tabs.all(|e| !e.dirty)
    }

    /// Apply a formatter's reply to the request in flight, then finish a
    /// format-on-save. Split from [`Self::drain_lsp_format`] so tests can
    /// deliver a reply without a server.
    pub(in crate::app) fn land_format(
        &mut self,
        edits: Option<Vec<crate::widgets::editor::TextSpanEdit>>,
        unsupported: bool,
        path: Option<PathBuf>,
        server: Option<&str>,
    ) {
        let selection = std::mem::take(&mut self.format_request_selection);
        let requested_at = self.format_request_seq.take();
        let req_buf = self.format_request_buffer.take();
        self.format_request_held_path = None;
        let matches_pending = match path.as_deref() {
            Some(p) => self.pending_format_save_matches(p, req_buf),
            None => self.save_after_format.is_some(),
        };
        // bash-language-server formats only through shfmt; without it, it
        // answers every request with no edits (#1511), which is not "already
        // formatted". Another formatter's empty reply is its own answer.
        let shfmt_missing = server == Some(BASH_SERVER)
            && path.as_deref().is_some_and(|path| {
                self.lsp_doc_tabs()
                    .find(|(tab, _)| tab.path.as_deref() == Some(path))
                    .map_or_else(
                        || is_shell_script(path),
                        |(_, lang)| lang == crate::lsp::Language::BASH,
                    )
            })
            && !tool_on_path("shfmt", self.tool_search_path.as_deref());
        if unsupported {
            self.status = if selection {
                String::from("No range formatter available for this file")
            } else {
                String::from("No formatter available for this file")
            };
            if matches_pending {
                self.complete_pending_save();
            }
            return;
        }
        match (edits, path) {
            // The edits are positions in the text the server was sent; typed
            // into since, they land on the wrong lines (#1127). Drop them, as
            // VS Code does, and let a format-on-save write what is there.
            (Some(edits), Some(path))
                if !edits.is_empty()
                    && self.format_target_seq_for(&path, req_buf) != requested_at =>
            {
                let file = self.status_path(&path);
                if matches_pending {
                    self.complete_pending_save();
                }
                self.status = if matches_pending {
                    format!(
                        "Saved {file} without formatting: it changed while the formatter was running"
                    )
                } else {
                    format!(
                        "Format skipped: {file} changed while the formatter was running; format again"
                    )
                };
                return;
            }
            (Some(edits), Some(path)) if !edits.is_empty() => {
                match self.apply_format_edits_to_open_tab(&path, req_buf, &edits) {
                    Some(_) => {
                        self.status = if selection {
                            String::from("Formatted selection")
                        } else {
                            String::from("Formatted document")
                        };
                    }
                    None => self.status = String::from("Format failed: document not open"),
                }
            }
            _ if shfmt_missing => self.status = String::from(SHFMT_MISSING),
            _ => {
                self.status = if selection {
                    String::from("Selection already formatted")
                } else {
                    String::from("Document already formatted")
                }
            }
        }
        // A format-on-save write is deferred until now so the disk file gets the
        // formatted text in one go.
        if matches_pending {
            self.complete_pending_save();
        }
    }
}

//! Expand and Shrink Selection by the server's selection ranges, and highlighting the
//! other occurrences of the symbol under a resting caret.

use super::*;

impl App {
    /// Expand Selection (#254): grow every cursor to the next
    /// semantically meaningful range. Cached chain steps apply
    /// instantly; otherwise the LSP `selectionRange` chains are fetched
    /// (one request, all cursors), with tree-sitter node ancestry as the
    /// serverless fallback — so the gesture works with no LSP at all. For a
    /// language of an extension's program (#3095), that is who knows the nodes.
    pub(in crate::app) fn expand_selection(&mut self) {
        if !self.editor_is_text() {
            return;
        }
        self.editor.validate_expand_stacks();
        if self.editor.expand_selection_from_stack() {
            return;
        }
        // Reuse the pending request only when it was fired for these
        // exact cursors; a caret move re-fires for the new spot.
        if let Some(mut pending) = self.selection_range_request.take() {
            let same = self.still_expanding(&pending);
            pending.presses += usize::from(same);
            self.selection_range_request = Some(pending);
            if same {
                return;
            }
        }
        let lang_known = self.editor_language().is_some();
        if lang_known
            && self.lsp.manager.is_some()
            && let Some(path) = self.editor.path.clone()
        {
            let seq = self.editor.edit_seq;
            let positions = self.editor.cursor_positions_utf16();
            let selections = self.editor.selections_in_bytes();
            if let Some(lsp) = self.lsp.manager.as_mut() {
                let id = lsp.request_selection_ranges(path.clone(), positions);
                self.selection_range_request = Some(PendingSelectionRanges {
                    id,
                    path,
                    seq,
                    presses: 1,
                    selections,
                    program: None,
                });
            }
            return;
        }
        if !self.expand_with_program(1) && !self.editor.expand_selection_syntax() {
            self.status = String::from("No larger range to select");
        }
    }

    /// Ask the program that reads the active buffer's language, if one does, for
    /// the parts around each selection, to grow them by as many as `presses`.
    fn expand_with_program(&mut self, presses: usize) -> bool {
        let Some(crate::highlight::LangKind::Custom(language)) = self.editor.language() else {
            return false;
        };
        let kind = crate::highlight::LangKind::Custom(language);
        let (Some(program), Some(path)) = (
            crate::highlight::program_for(kind),
            self.editor.path.clone(),
        ) else {
            return false;
        };
        let lines = self.editor.lines.clone();
        let selections = self.editor.selections_in_bytes();
        let asked = selections.clone();
        let ask = move || program.parts_around(language, &lines.join("\n"), &asked);
        let job = crate::jobs::Job::spawn("expand-selection", crate::jobs::Start::Now, ask);
        let Ok(job) = job else {
            return false;
        };
        self.selection_range_request = Some(PendingSelectionRanges {
            id: u64::MAX,
            path,
            seq: self.editor.edit_seq,
            presses,
            selections,
            program: Some(job),
        });
        true
    }

    /// Whether `pending` was asked for what the editor still shows. A click leaves
    /// `edit_seq` unchanged, but ranges for the old selection must not apply to the
    /// new one, also when only its anchor changed.
    fn still_expanding(&self, pending: &PendingSelectionRanges) -> bool {
        self.editor.path.as_deref() == Some(pending.path.as_path())
            && self.editor.edit_seq == pending.seq
            && self.editor.selections_in_bytes() == pending.selections
    }

    /// Grow the selections by what the program answered. Without an answer, and
    /// past its largest part, to the line and then the whole buffer.
    fn drain_program_selection_ranges(&mut self) -> bool {
        let job = (self.selection_range_request.as_ref()).and_then(|p| p.program.as_ref());
        let around = match job.map(crate::jobs::Job::poll) {
            None | Some(crate::jobs::Poll::Pending) => return false,
            Some(crate::jobs::Poll::Done(around)) => around,
            Some(crate::jobs::Poll::Died) => None,
        };
        let Some(pending) = self.selection_range_request.take() else {
            return false;
        };
        if !self.still_expanding(&pending) {
            return false;
        }
        if let Some(around) = around {
            self.editor.install_selection_ranges(&around.ranges);
        }
        for _ in 0..pending.presses {
            if !self.editor.expand_selection_from_stack() && !self.editor.expand_selection_syntax()
            {
                self.status = String::from("No larger range to select");
                break;
            }
        }
        true
    }

    /// Shrink Selection: retrace the expand stack one step. Purely
    /// local — the stack already remembers the exact ranges.
    pub(in crate::app) fn shrink_selection(&mut self) {
        if !self.editor_is_text() {
            return;
        }
        self.editor.shrink_selection_step();
    }

    /// Drain `selectionRange` replies (#254): triple-gated like
    /// occurrences (id + path + edit_seq), then either install the
    /// server's chains or resolve the queued presses via tree-sitter
    /// when the request came back unsupported/empty.
    pub(in crate::app) fn drain_lsp_selection_ranges(&mut self) -> bool {
        let mut changed = self.drain_program_selection_ranges();
        let Some(lsp) = self.lsp.manager.as_ref() else {
            return changed;
        };
        let mut results = Vec::new();
        while let Some(r) = lsp.drain_selection_ranges() {
            results.push(r);
        }
        for r in results {
            let asked = |p: &mut PendingSelectionRanges| p.id == r.request_id;
            let Some(pending) = self.selection_range_request.take_if(asked) else {
                continue;
            };
            if !self.still_expanding(&pending) {
                continue;
            }
            let presses = pending.presses;
            if r.unsupported || r.chains.is_empty() {
                if self.expand_with_program(presses) {
                    continue;
                }
                for _ in 0..presses {
                    if !self.editor.expand_selection_syntax() {
                        break;
                    }
                }
                changed = true;
                continue;
            }
            self.editor.install_selection_chains(r.chains);
            for _ in 0..presses {
                if !self.editor.expand_selection_from_stack() {
                    break;
                }
            }
            changed = true;
        }
        changed
    }

    /// Idle-caret occurrences trigger, run once per frame: when the caret has
    /// rested on one buffer position for `OCCURRENCES_IDLE`, fire ONE
    /// `documentHighlight` request for it; the moment it moves (or the buffer
    /// edits), drop the painted set. Mirrors VS Code's word highlight, which
    /// follows the cursor with a small debounce rather than every keystroke.
    pub fn tick_occurrences(&mut self) -> bool {
        const OCCURRENCES_IDLE: std::time::Duration = std::time::Duration::from_millis(250);
        let eligible = self.editor.diff.is_none()
            && self.editor.sheet.is_none()
            && self.editor.image.is_none()
            && self.lsp.manager.is_some();
        if !eligible || self.editor.path.is_none() {
            self.occ_observed = None;
            self.occurrences_request = None;
            return self.editor.clear_occurrences();
        }
        // A caret that has not moved is the usual pass: compared in place,
        // so it copies nothing (#2062).
        let unmoved = self
            .occ_observed
            .as_ref()
            .is_some_and(|spot| spot.is_caret_of(&self.editor));
        if !unmoved {
            self.occ_observed = CaretSpot::of(&self.editor);
            self.occ_observed_at = std::time::Instant::now();
            // The old symbol's tints are stale the moment the caret leaves it
            // (an edit already cleared them via mark_buffer_changed), and an
            // in-flight reply for the old spot must never paint late.
            self.occurrences_request = None;
            return self.editor.clear_occurrences();
        }
        let already_requested = self
            .occurrences_request
            .as_ref()
            .is_some_and(|request| request.at.is_caret_of(&self.editor));
        if already_requested || self.occ_observed_at.elapsed() < OCCURRENCES_IDLE {
            return false;
        }
        let Some(cur) = self.occ_observed.clone() else {
            return false;
        };
        let (uline, uchar) = self.editor.pos_to_utf16(cur.row, cur.col);
        let Some(lsp) = self.lsp.manager.as_mut() else {
            return false;
        };
        let id = lsp.request_document_highlights(cur.path.clone(), uline, uchar);
        self.occurrences_request = Some(CaretRequest { id, at: cur });
        false
    }

    /// Apply a documentHighlight reply to the editor, dropping it unless it
    /// answers the in-flight request AND the editor still shows that file at
    /// that edit seq (the columns were computed against that text).
    pub fn drain_lsp_document_highlights(&mut self) -> bool {
        let mut results = Vec::new();
        {
            let Some(lsp) = self.lsp.manager.as_ref() else {
                return false;
            };
            while let Some(r) = lsp.drain_document_highlights() {
                results.push(r);
            }
        }
        let mut changed = false;
        for result in results {
            let Some(CaretRequest {
                id,
                at: CaretSpot { path, seq, .. },
            }) = self.occurrences_request.as_ref()
            else {
                continue;
            };
            if result.request_id != *id
                || self.editor.path.as_deref() != Some(path.as_path())
                || self.editor.edit_seq != *seq
            {
                continue;
            }
            self.editor.apply_occurrences(result.items);
            changed = true;
        }
        changed
    }
}

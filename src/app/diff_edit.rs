//! In-place editing of a comparison's right column (#1604). A diff owns
//! display rows only. Edits, undo, hot exit and saves use one real text tab.

use super::*;
use crate::widgets::diff::DiffSide;
use crate::widgets::editor::{Editor, EditorSelection};

impl App {
    pub(super) fn diff_read_only_hint(&mut self) {
        self.status = if self
            .editor
            .diff
            .as_ref()
            .is_some_and(|d| d.right_is_editable())
        {
            "This side is read-only. Click the right column to edit or press Enter to open the file."
        } else {
            "This diff is read-only. Press Enter to open the file at this line."
        }
        .into();
    }

    pub(super) fn handle_diff_edit_key(&mut self, key: KeyEvent) -> bool {
        if !self
            .editor
            .diff
            .as_ref()
            .is_some_and(|d| d.is_editing_right())
        {
            return false;
        }
        if key.code == KeyCode::Esc {
            self.editor.diff.as_mut().unwrap().clear_selection();
            self.status = "Reviewing changes".into();
        } else if is_editor_paste_key(key) {
            if let Some(text) = self.clipboard_text() {
                self.paste_diff_text(&text);
            }
        } else if is_editor_cut_key(key) {
            let mut cut_text = String::new();
            self.edit_right(|ed| {
                if ed.selection.is_some_and(|sel| sel.has_area()) {
                    cut_text = ed.selection_text();
                    ed.delete_selection();
                }
            });
            if !cut_text.is_empty() {
                self.deliver_copied_text(&cut_text);
            }
        } else if is_editor_undo_key(key) {
            self.edit_right(|ed| {
                ed.undo();
            });
        } else if is_editor_redo_key(key) {
            self.edit_right(|ed| {
                ed.redo();
            });
        } else if is_editor_select_all_key(key) {
            self.edit_right(Editor::select_all);
        } else if matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT) {
            match key.code {
                KeyCode::Char(c) => self.edit_right(|ed| ed.insert_char(c)),
                KeyCode::Enter => self.edit_right(Editor::insert_newline),
                KeyCode::Backspace => self.edit_right(Editor::backspace),
                KeyCode::Delete => self.edit_right(Editor::delete_forward),
                KeyCode::Tab => self.edit_right(Editor::indent_at_cursor),
                code => {
                    let motion: fn(&mut Editor) = match code {
                        KeyCode::Left => Editor::move_left,
                        KeyCode::Right => Editor::move_right,
                        KeyCode::Up => Editor::move_up,
                        KeyCode::Down => Editor::move_down,
                        KeyCode::Home => Editor::home_key,
                        KeyCode::End => Editor::end_key,
                        _ => return false,
                    };
                    self.edit_right(|ed| {
                        let extend = key.modifiers.contains(KeyModifiers::SHIFT);
                        if !extend {
                            ed.clear_selection();
                        } else if ed.selection.is_none() {
                            ed.start_selection_at_cursor();
                        }
                        motion(ed);
                        if extend {
                            ed.extend_selection_to_cursor();
                        }
                    });
                }
            }
        } else {
            return false;
        }
        true
    }

    pub(super) fn paste_diff_text(&mut self, text: &str) {
        if self
            .editor
            .diff
            .as_ref()
            .is_some_and(|d| d.is_editing_right())
        {
            let reindent = self.paste_reindent;
            self.edit_right(|ed| ed.paste_str(text, reindent));
        } else {
            self.diff_read_only_hint();
        }
    }

    /// Locate the buffer once, including aliases and other groups. Once
    /// bound use the stable tab id, never a tab index a reorder can change.
    pub(super) fn right_tab(&self) -> Result<Option<(usize, usize)>, &'static str> {
        let diff = self.editor.diff.as_ref().unwrap();
        let mut best = None;
        let mut unsaved = None;
        for (group, tabs) in self.editor_layout.all_groups(&self.editor).enumerate() {
            for (tab, ed) in tabs.editors.iter().enumerate() {
                if ed.has_non_text_view() || ed.symbol_view.is_some() {
                    continue;
                }
                let bound = diff.right_buffer.is_some_and(|(id, _)| ed.tab_id == id);
                if ed.path.as_ref() != Some(&diff.right_path)
                    && ((!bound && diff.right_buffer.is_some())
                        || !ed.matches_open_path(&diff.right_path))
                {
                    continue;
                }
                if ed.dirty {
                    if unsaved.is_some_and(|other: &Editor| {
                        other.lines != ed.lines || other.content_for_disk() != ed.content_for_disk()
                    }) {
                        return Err(
                            "Conflicting unsaved tabs. Resolve the two file buffers before editing this diff.",
                        );
                    }
                    unsaved = Some(ed);
                    best = Some((group, tab));
                } else if best.is_none() || (bound && unsaved.is_none()) {
                    best = Some((group, tab));
                }
            }
        }
        Ok(best)
    }

    fn edit_right(&mut self, edit: impl FnOnce(&mut Editor)) {
        let diff = self.editor.diff.as_ref().unwrap();
        let Some(s) = diff.selection else { return };
        let (Some(anchor), Some(head)) = (
            diff.right_position(s.anchor_row, s.anchor_col),
            diff.right_position(s.head_row, s.head_col),
        ) else {
            self.status = "Deletion gap. Click a line of text in the right column to edit.".into();
            return;
        };
        let (group, tab) = match self.right_tab() {
            Ok(Some(loc)) => loc,
            Ok(None) => {
                let mut ed = Editor::new();
                if let Err(err) = ed.open(&diff.right_path) {
                    self.status = format!("Cannot edit {}: {err}", diff.right_path.display());
                    return;
                }
                if ed.has_non_text_view() {
                    self.status =
                        "This comparison is read-only. The right file is a preview.".into();
                    return;
                }
                ed.focused = false;
                let tab = self.editor.editors.len();
                self.editor.editors.push(ed);
                (0, tab)
            }
            Err(msg) => {
                self.status = msg.into();
                return;
            }
        };

        let (right_path, collab_gen) = {
            let diff = self.editor.diff.as_ref().unwrap();
            let ed = &self
                .editor_layout
                .all_groups(&self.editor)
                .nth(group)
                .unwrap()
                .editors[tab];
            (diff.right_path.clone(), ed.collab_doc_gen)
        };
        if self.buffer_blocked_by_collab(&right_path, collab_gen) {
            return;
        }

        let diff = self.editor.diff.as_ref().unwrap();
        let expected = diff.right_buffer;
        let ed = &self
            .editor_layout
            .all_groups(&self.editor)
            .nth(group)
            .unwrap()
            .editors[tab];
        if expected != Some((ed.tab_id, ed.edit_seq))
            && ed.lines != diff.right_lines
            && !(diff.right_lines.is_empty() && ed.lines == [""])
        {
            // A disk write, or an edit in another group, raced the click.
            // Never apply the keystroke at an unverified offset.
            let id = ed.tab_id;
            self.draw_right_buffer(id, false);
            self.status = "The file changed. Click again in the updated comparison.".into();
            return;
        }
        let scope = editor_scope_id(ed);
        let auto_close = self.auto_close_pairs_for(scope);
        let overwrite = self.overwrite_mode;
        let ws_mode = whitespace_mode_in(&self.language_prefs, self.whitespace_mode, scope);
        let ed = &mut self
            .editor_layout
            .all_groups_mut(&mut self.editor)
            .nth(group)
            .unwrap()
            .editors[tab];
        if expected.is_none() || (ed.cursor_row, ed.cursor_col) != head {
            ed.break_undo_coalescing();
        }
        ed.auto_close_pairs = auto_close;
        ed.overwrite = overwrite;
        ed.whitespace_mode = ws_mode;
        ed.collapse_carets();
        ed.preview = false;
        (ed.cursor_row, ed.cursor_col) = head;
        ed.selection = (anchor != head).then_some(EditorSelection { anchor, head });
        edit(ed);
        let id = ed.tab_id;
        self.draw_right_buffer(id, true);
        self.poke_cursor();
    }

    /// A save, undo or edit elsewhere also updates this view. Closing a
    /// buffer after discarding edits must drop the unsaved comparison.
    pub(super) fn sync_active_diff_buffer(&mut self) -> bool {
        let Some((id, seq)) = self.editor.diff.as_ref().and_then(|d| d.right_buffer) else {
            return false;
        };
        let diff = self.editor.diff.as_ref().unwrap();
        let ed = self
            .editor_layout
            .all_groups(&self.editor)
            .flat_map(|tabs| &tabs.editors)
            .find(|ed| {
                ed.tab_id == id && !ed.has_non_text_view() && ed.matches_open_path(&diff.right_path)
            });
        if let Some(ed) = ed {
            if ed.edit_seq == seq && ed.dirty == diff.right_is_unsaved {
                return false;
            }
            self.draw_right_buffer(id, false);
        } else {
            let path = diff.right_path.clone();
            self.editor.diff.as_mut().unwrap().right_buffer = None;
            self.refresh_open_diff_views(false, &[], &[path].into_iter().collect());
        }
        true
    }

    fn draw_right_buffer(&mut self, id: u64, follow: bool) {
        let diff = self.editor.diff.as_ref().unwrap();
        let Some(ed) = self
            .editor_layout
            .all_groups(&self.editor)
            .flat_map(|tabs| &tabs.editors)
            .find(|ed| ed.tab_id == id)
        else {
            return;
        };
        let rev = (id, ed.edit_seq);
        let dirty = ed.dirty;
        let changed = diff.right_buffer != Some(rev) || diff.right_is_unsaved != dirty;
        let text = changed.then(|| (ed.lines.clone(), ed.content_for_disk()));
        let head = (ed.cursor_row, ed.cursor_col);
        let anchor = ed.selection.map_or(head, |s| s.anchor);
        let area = self.editor.last_inner;
        let diff = self.editor.diff.as_mut().unwrap();
        if let Some((lines, raw)) = text {
            let selection = diff.selection;
            let same = diff.right_lines == lines;
            diff.replace_right(lines, &raw, dirty);
            diff.right_buffer = Some(rev);
            diff.right_is_unsaved = dirty;
            if same {
                diff.selection = selection;
            }
            if diff.group_by_seat && !dirty {
                Self::reload_seats_for(&self.history_root, diff);
            }
        }
        if follow {
            let row = diff.right_display_row(head.0);
            let start = if anchor.0 == head.0 {
                row
            } else {
                diff.right_display_row(anchor.0)
            };
            diff.start_selection(DiffSide::Right, start, anchor.1);
            diff.extend_selection_to(row, head.1);
            diff.nav_anchor = Some(row);
            let height = usize::from(area.height.saturating_sub(2).max(1));
            let width = usize::from(
                (area.width / 2)
                    .saturating_sub(diff.right_gutter_width() + 3)
                    .max(1),
            );
            if area.height > 2 {
                diff.scroll = diff.scroll.clamp((row + 1).saturating_sub(height), row);
                diff.scroll_x = diff
                    .scroll_x
                    .clamp((head.1 + 1).saturating_sub(width), head.1);
            }
        }
        if changed
            && self
                .editor_find
                .as_ref()
                .is_some_and(|s| !s.query.is_empty())
        {
            self.diff_find_apply(self.diff_find_current_pos());
        }
    }

    /// The active group is first in all_groups. The rest are in layout
    /// order, skipping that leaf.
    fn focus_right_group(&mut self, group: usize) {
        let here = self.editor_layout.active_dfs_index();
        if group != 0 {
            let target = if group <= here { group - 1 } else { group };
            self.editor = self
                .editor_layout
                .refocus_to_dfs(std::mem::take(&mut self.editor), target);
        }
    }

    /// Opening the file beside a comparison should also reuse a dirty
    /// text tab in another split instead of opening the disk version.
    pub(super) fn focus_diff_file(&mut self, path: &Path) -> bool {
        if self
            .editor
            .diff
            .as_ref()
            .is_some_and(|d| d.right_is_editable() && d.right_path == path)
            && let Ok(Some((group, tab))) = self.right_tab()
        {
            self.focus_right_group(group);
            self.editor.select(tab);
            self.editor.preview = false;
            return true;
        }
        false
    }

    /// Save via the normal text path, including formatting, permissions,
    /// encoding and disk-conflict confirmation. A failed save leaves the
    /// text in front so a second Save targets exactly that same buffer.
    pub(super) fn save_diff_buffer(&mut self) -> bool {
        let Some(diff) = self.editor.diff.as_ref().filter(|d| d.right_is_editable()) else {
            return false;
        };
        if diff.right_buffer.is_none() && !diff.right_is_unsaved {
            self.status = "No edits to save in this comparison".into();
            return true;
        }
        let (group, tab) = match self.right_tab() {
            Ok(Some(loc)) => loc,
            Ok(None) => {
                self.status = "Open the right file again before saving".into();
                return true;
            }
            Err(msg) => {
                self.status = msg.into();
                return true;
            }
        };
        let here = self.editor_layout.active_dfs_index();
        self.focus_right_group(group);
        let previous = self.editor.active_index();
        self.editor.select(tab);
        let id = self.editor.tab_id;
        self.save();
        if !self.editor.dirty
            || self
                .save_after_format
                .as_ref()
                .is_some_and(|p| self.pending_format_save_matches(p, Some(id)))
        {
            self.editor.select(previous);
            if group != 0 {
                self.editor = self
                    .editor_layout
                    .refocus_to_dfs(std::mem::take(&mut self.editor), here);
            }
            self.draw_right_buffer(id, false);
        }
        self.sync_open_file_poll_mtime();
        true
    }
}

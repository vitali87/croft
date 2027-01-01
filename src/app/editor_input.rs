//! Editor keys, vim mode, macros, multi-cursor and line commands, typing toggles,
//! copy, cut and paste routing and the clipboard, and reading dropped file paths out
//! of a paste.

use super::*;
use crate::widgets::picker_query::QueryField;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum VimOp {
    #[default]
    None,
    G,
    Y,
}

impl EditorVimChord {
    pub(super) fn reset(&mut self) {
        self.op = VimOp::None;
        self.count = 0;
    }
}

impl App {
    /// VS Code "Change All Occurrences" (Cmd/Ctrl+F2): select every textual
    /// match of the word under the cursor in the current file as multi-cursor
    /// carets so the next keystrokes edit them all at once.
    pub(super) fn start_change_all_occurrences(&mut self) {
        if self.editor.has_non_text_view() {
            return;
        }
        let n = self.editor.select_all_occurrences_of_word_at_cursor();
        if n == 0 {
            self.status = String::from("No symbol under cursor");
        } else {
            self.status = format!("Selected {n} occurrences (type to replace, Esc to cancel)");
        }
    }

    /// VS Code "Select All Occurrences of Find Match" (`Cmd+Shift+L`,
    /// #1558): a selection on every match of the selection, or of the word
    /// at the caret.
    pub(super) fn select_all_occurrences(&mut self) {
        if self.editor.has_non_text_view() {
            return;
        }
        let n = self.editor.select_all_occurrences();
        self.status = if n == 0 {
            String::from("Nothing to select: select text on one line, or put the caret on a word")
        } else {
            format!("Selected {n} occurrences (type to replace, Esc to cancel)")
        };
    }

    /// VS Code "Add Cursors to Line Ends" (`Shift+Alt+I`, #1558): a caret at
    /// the end of each selected line.
    pub(super) fn add_cursors_to_line_ends(&mut self) {
        if self.editor.has_non_text_view() {
            return;
        }
        let n = self.editor.add_cursors_to_line_ends();
        self.status = if n == 0 {
            String::from("Select the lines to put cursors at the ends of")
        } else {
            format!("{n} cursors at line ends")
        };
    }

    /// VS Code "Expand Line Selection" (`Cmd+L` / `Ctrl+L`, #1570): select
    /// the caret's whole line, and one more line on each further press.
    pub(super) fn expand_line_selection(&mut self) {
        if self.editor_is_text() {
            self.editor.expand_line_selection();
        }
    }

    /// VS Code "Add Selection to Next Find Match" (`Cmd+D`): select the word
    /// under the cursor, then grow the multi-cursor one occurrence per press.
    pub(super) fn start_select_next_occurrence(&mut self) {
        if self.editor.has_non_text_view() {
            return;
        }
        let n = self.editor.select_next_occurrence();
        if n == 0 {
            self.status = String::from("No symbol under cursor");
        } else if n > 1 {
            self.status = format!("Selected {n} occurrences (type to replace, Esc to cancel)");
        }
    }

    /// VS Code "Delete Line" (`Cmd+Shift+K`): delete the cursor's line, or
    /// every line a selection touches, yanking the removed text to the
    /// clipboard. Replaces the old `Cmd+d d` convenience, whose leader now
    /// belongs to Add Selection to Next Match.
    pub(super) fn delete_current_line(&mut self) {
        if self.editor.has_non_text_view() {
            return;
        }
        let yanked = self.editor.delete_caret_lines();
        let n = yanked.lines().count();
        let lines = if n == 1 { "line" } else { "lines" };
        self.status = if yanked.is_empty() {
            format!("Deleted {n} {lines}")
        } else {
            let landing = self.copy_where_pasted(&yanked);
            format!("Deleted {n} {lines}{}", landing.note())
        };
    }

    /// Kill from the caret to the end of its line, yanking the text to the
    /// clipboard (emacs `kill-line`). `Ctrl+K` in the editor on macOS and in
    /// vim mode; elsewhere `Ctrl+K` leads the `Cmd+K` chords (#843), and the
    /// palette's "Kill to End of Line" is the way here.
    pub(super) fn kill_to_end_of_line(&mut self) {
        if self.editor.has_non_text_view() {
            return;
        }
        let killed = self.editor.kill_to_eol();
        if !killed.is_empty() {
            let n = killed.chars().count();
            self.status = format!("Killed {n} chars{}", self.copy_where_pasted(&killed).note());
        }
    }

    /// Hand a paste to the pop-up that takes the keys, the way typing its
    /// characters would reach it: into the field of a pop-up that has one,
    /// at once and without the line breaks, and dropped by one that has
    /// none. True when a pop-up was open, so the paste never reaches the
    /// file, the shell or the panel the pop-up hides (#2665). The pop-ups
    /// are asked in the order `handle_key_inner` answers them, except that
    /// the input box and the four search pickers keep the order they had
    /// here. A paste is never replayed as keys: in a confirm, a typed `d`
    /// or `y` answers it.
    fn paste_into_popup(&mut self, s: &str) -> bool {
        let text: String = s.chars().filter(|c| !c.is_control()).collect();
        if self.pending_terminal_warning || self.message_card.is_some() {
            return true;
        }
        if let Some(ui) = self.approval_ui.as_mut() {
            // The reason for refusing an edit, once `r` has opened it.
            ui.paste_reason(&text);
            return true;
        }
        if let Some(dialog) = self.connect_dialog.as_mut() {
            // A password, passphrase or code; ignored while none is asked.
            dialog.push_input_str(&text);
            return true;
        }
        if let Some(modal) = self.shortcuts_modal.as_mut() {
            if modal.editing {
                modal.type_filter_text(&text);
            }
            return true;
        }
        if self.input_prompt.is_none()
            && self.list_picker.is_none()
            && let Some(ed) = self.settings_editor.as_mut()
        {
            ed.type_query_text(&text);
            return true;
        }
        if let Some(prompt) = self.input_prompt.as_mut() {
            // Line breaks become spaces: dropping them glued the last word
            // of one line to the first of the next.
            let flat: String = s
                .chars()
                .map(|c| {
                    if matches!(c, '\n' | '\r' | '\t') {
                        ' '
                    } else {
                        c
                    }
                })
                .filter(|c| !c.is_control())
                .collect();
            prompt.push_str(&flat);
            return true;
        }
        if let Some(palette) = self.command_palette.as_mut() {
            text.chars().for_each(|c| palette.push_char(c));
            return true;
        }
        if let Some(picker) = self.go_to_symbol.as_mut() {
            text.chars().for_each(|c| picker.push_char(c));
            return true;
        }
        if let Some(picker) = self.workspace_symbols.as_mut() {
            text.chars().for_each(|c| picker.push_char(c));
            self.workspace_symbols_requery();
            return true;
        }
        if let Some(finder) = self.file_finder.as_mut() {
            finder.push_str(&text);
            self.follow_quick_open_prefix();
            return true;
        }
        if self.process_picker.is_some() {
            return true;
        }
        if let Some(jump) = self.zoxide_jump.as_mut() {
            text.chars().for_each(|c| jump.push_char(c));
            self.refresh_zoxide_results();
            return true;
        }
        if let Some(history) = self.command_history_popup.as_mut() {
            text.chars().for_each(|c| history.push_char(c));
            self.refresh_command_history_results();
            return true;
        }
        if let Some(picker) = self.branch_picker.as_mut() {
            text.chars().for_each(|c| picker.push_char(c));
            return true;
        }
        if let Some(picker) = self.list_picker.as_mut() {
            text.chars().for_each(|c| picker.push_char(c));
            return true;
        }
        // The confirms answered before the single-line prompt.
        if self.pending_lossy_save.is_some()
            || self.pending_unsaved.is_some()
            || self.pending_replace_all.is_some()
            || self.pending_unsaved_scm.is_some()
            || self.pending_stash_drop.is_some()
            || self.pending_discard_all
            || self.pending_run_block.is_some()
            || self.pending_rerun_command.is_some()
        {
            return true;
        }
        if self.pending_terminal_paste.is_some() {
            // It holds the first paste, which this one neither replaces
            // nor slips past into the shell.
            self.status = String::from("Resolve the pending paste before pasting again");
            return true;
        }
        if self.pending_broadcast_enable {
            return true;
        }
        // New File, Rename and the other single-line prompts take it at the
        // caret, as the find bar does.
        if let Some(prompt) = self.prompt.as_mut() {
            prompt.insert(&text);
            return true;
        }
        // The confirms answered after it, then a right-click menu, which
        // takes every key while it is open and has no field (Codex).
        self.pending_local_open.is_some()
            || self.pending_discard.is_some()
            || self.pending_revert_hunk.is_some()
            || self.context_menu.is_some()
    }

    /// Flip native modal (vim) editing on or off. Driven by the global Cmd+E
    /// shortcut, so it can fire from any pane. Turning it off also dismisses
    /// any lingering `/` `?` search-match highlights, since the modal layer is
    /// the only place that clears them.
    pub(super) fn toggle_vim_mode(&mut self) {
        // The Vim modal layer is a bundled, toggleable extension: when disabled
        // in the Extensions panel, Cmd+E is inert (and any active session is
        // force-ended so a disable can't strand the editor in modal mode).
        if !self.is_extension_enabled("vim") {
            if self.vim.enabled {
                self.vim_clear_block();
                self.vim_extra.repeat.cancel_input();
                self.vim.toggle();
                self.end_vim_undo_groups();
            }
            self.status = String::from("Vim extension is disabled");
            return;
        }
        self.vim_clear_block();
        self.vim_extra.repeat.cancel_input();
        self.vim.toggle();
        // A change left open in Insert mode ends with the mode (#934).
        self.end_vim_undo_groups();
        if self.vim.enabled {
            self.vim_clamp_normal_col();
            self.status = String::from("vim mode on");
        } else {
            self.editor
                .set_search_highlight(None, crate::search::SearchOpts::default());
            self.status = String::from("vim mode off");
        }
        // Saved as the mode the next launch starts in (#1286). Under test
        // only into a config dir the test chose, never the developer's.
        self.vim_mode_pref = self.vim.enabled;
        if !cfg!(test) || self.config_dir != crate::paths::config_dir() {
            self.report_unsaved_setting(crate::prefs::save_vim_mode_in(
                &self.config_dir,
                self.vim.enabled,
            ));
        }
    }

    /// Follow the `vim_mode` pref (#1286) at launch and on a settings
    /// reload: Vim mode on when it is set and the `vim` extension is
    /// enabled. Only a change of the pref moves the live mode, so a reload
    /// for another setting leaves the mode, and Insert or Normal, as it is.
    pub(super) fn follow_vim_mode_pref(&mut self, want: bool) {
        if want == self.vim_mode_pref {
            return;
        }
        self.vim_mode_pref = want;
        let on = want && self.is_extension_enabled("vim");
        if on != self.vim.enabled {
            self.vim_clear_block();
            self.vim_extra.repeat.cancel_input();
            self.vim.toggle();
            self.end_vim_undo_groups();
            if on {
                self.vim_clamp_normal_col();
            } else {
                self.editor
                    .set_search_highlight(None, crate::search::SearchOpts::default());
            }
        }
    }

    /// Flip `multi_cursor_persist`: whether every caret survives ordinary
    /// movement and Enter instead of collapsing to one. Saved as the mode
    /// the next launch starts in, like Vim mode; under test it only writes a
    /// config dir the test chose.
    pub(super) fn toggle_multi_cursor_persist(&mut self) {
        self.multi_cursor_persist = !self.multi_cursor_persist;
        self.status = format!(
            "Multi-Cursor Persistence: {}",
            if self.multi_cursor_persist {
                "on"
            } else {
                "off"
            }
        );
        if !cfg!(test) || self.config_dir != crate::paths::config_dir() {
            self.report_unsaved_setting(crate::prefs::save_multi_cursor_persist_in(
                &self.config_dir,
                self.multi_cursor_persist,
            ));
        }
    }

    /// Increment (`delta` 1) or decrement (`delta` -1) the number under the
    /// cursor, reporting in the status bar when there is nothing to bump so
    /// the keystroke never looks broken.
    pub(super) fn bump_number_under_cursor(&mut self, delta: i64) {
        if !self.editor_is_text() {
            return;
        }
        if !self.editor.bump_number(delta) {
            self.status = String::from("No number at or after the cursor on this line");
        }
    }

    pub(super) fn handle_editor_key(&mut self, key: KeyEvent) {
        let before = self.vim_insert_snapshot();
        self.run_editor_key(key);
        if let Some(before) = before {
            self.vim_record_unseen_edit(Some(key), before);
        }
        self.vim_follow_edits();
    }

    fn run_editor_key(&mut self, key: KeyEvent) {
        let key = editor_erase_key(key, self.kitty_keyboard_supported);
        // Inline find bar (Cmd+F / Ctrl+F) eats every key while open.
        if self.editor_find.is_some() {
            self.handle_editor_find_key(key);
            return;
        }
        if self.web_preview_focused() {
            if is_close_tab_key(key) {
                self.request_close_tab(self.editor.active_index());
            } else {
                self.web_preview_key(key);
            }
            return;
        }
        // F7 / Shift+F7 in a buffer with merge conflicts: jump between the
        // blocks, the same chord the diff view uses for its hunks (VS Code's
        // "Go to Next/Previous Conflict"). Only claimed while conflicts
        // exist, so F7 keeps its normal meaning everywhere else.
        if matches!(key.code, KeyCode::F(7)) && !self.editor.conflicts().is_empty() {
            self.jump_conflict(key.modifiers.contains(KeyModifiers::SHIFT));
            return;
        }
        // F7 / Shift+F7 elsewhere: Go to Next / Previous Change over the
        // gutter's change bars (#1352), as the diff view walks its hunks.
        if matches!(key.code, KeyCode::F(7)) && self.editor.merge.is_none() {
            self.jump_editor_change(!key.modifiers.contains(KeyModifiers::SHIFT));
            return;
        }
        // Merge editor (#253): F7 hops the tracked Result regions (the
        // Result has no markers, so the arm above never claims it) and
        // Alt+Up/Down scrolls the source panes together. Every other key
        // falls through to the ordinary text path — the Result is a real
        // buffer.
        if self.editor.merge.is_some() {
            if matches!(key.code, KeyCode::F(7)) {
                self.merge_jump(key.modifiers.contains(KeyModifiers::SHIFT));
                return;
            }
            if key.modifiers.contains(KeyModifiers::ALT)
                && matches!(key.code, KeyCode::Up | KeyCode::Down)
            {
                let delta = if key.code == KeyCode::Up { -3 } else { 3 };
                if let Some(mv) = self.editor.merge.as_mut() {
                    mv.scroll_panes(delta);
                }
                return;
            }
        }
        if is_editor_find_key(key) && !self.vim_owns_ctrl_key(key) {
            self.open_editor_find();
            return;
        }
        if is_editor_replace_key(key) {
            self.open_editor_replace();
            return;
        }
        // `.http`/`.rest` (#370): Cmd/Ctrl+Enter sends the request under
        // the caret, REST Client's own chord. Checked BEFORE the runnable
        // fence (#353), which claims the same chord: this arm is scoped to
        // request files, so the two compose — a `.http` file sends, and
        // every other file falls through to the fence path with its
        // meaning intact.
        if matches!(key.code, KeyCode::Enter)
            && key
                .modifiers
                .intersects(KeyModifiers::SUPER | KeyModifiers::CONTROL)
            && self
                .editor
                .path
                .as_deref()
                .is_some_and(crate::http_file::is_http_file)
        {
            self.send_http_request_under_caret();
            return;
        }
        // Runnable docs (#353): Cmd+Enter runs the fence under the caret.
        // Outside a runnable fence it falls through to Insert Line Below
        // (#1571).
        if is_run_fence_key(key) && self.focus == Pane::Editor && self.run_fence_at_cursor(false) {
            return;
        }
        // Markdown: Toggle Preview (Cmd/Ctrl+Shift+V, the VS Code default).
        if is_markdown_preview_key(key) {
            self.toggle_markdown_preview();
            return;
        }
        // While the rendered preview is up the buffer is not visible, so
        // navigation scrolls the preview and every other key is swallowed
        // (no invisible edits). Cmd+Shift+V above flips back to the source.
        if self.editor.markdown_preview.is_some() {
            let notebook_editing = self
                .editor
                .markdown_preview
                .as_ref()
                .is_some_and(|m| m.notebook && m.notebook_editing.is_some());
            if !notebook_editing && self.preview_link_key(key) {
                return;
            }
            // Copy Path / Copy Relative Path first: their chords are
            // Cmd+Opt+C and Cmd+Opt+Shift+C, which the looser copy-key
            // predicate below also matches. They are meaningful while a
            // preview is up (the file has a path either way), and this
            // block returns unconditionally, so they must be dispatched
            // here or they never run.
            if is_copy_path_key(key) {
                if let Some(path) = self.editor.path.clone() {
                    self.copy_path_to_clipboard(path);
                }
                return;
            }
            if is_copy_relative_path_key(key) {
                if let Some(path) = self.editor.path.clone() {
                    self.copy_relative_path_to_clipboard(path);
                }
                return;
            }
            // Close Tab (Cmd/Ctrl+W) for the same reason: the close-tab check
            // further down, above the diff / sheet / image guards, is never
            // reached from here, so a rendered Markdown, document or media
            // preview could not be closed from the keyboard (#2069).
            if is_close_tab_key(key) {
                self.request_close_tab(self.editor.active_index());
                return;
            }
            // In-place notebook cell edit mode owns Cmd+C / Esc / typing (#1048).
            if self
                .editor
                .markdown_preview
                .as_ref()
                .is_some_and(|m| m.notebook && m.notebook_editing.is_some())
                && self.handle_notebook_key(key)
            {
                return;
            }
            // Copy the rendered selection (#215): the preview swallows every
            // other key, so without this branch Cmd+C here never copies.
            if is_editor_copy_key(key) {
                self.copy_editor_selection();
                return;
            }
            if matches!(key.code, KeyCode::Esc)
                && let Some(md) = self.editor.markdown_preview.as_mut()
                && md.has_selection()
            {
                md.selection = None;
                md.dragging = false;
                return;
            }
            if self.handle_notebook_key(key) {
                return;
            }
            let page = self.editor.text_rows() as i32;
            match key.code {
                KeyCode::Up => {
                    self.editor.scroll_markdown_preview(-1);
                }
                KeyCode::Down => {
                    self.editor.scroll_markdown_preview(1);
                }
                KeyCode::PageUp => {
                    self.editor.scroll_markdown_preview(-page);
                }
                KeyCode::PageDown | KeyCode::Char(' ') => {
                    self.editor.scroll_markdown_preview(page);
                }
                KeyCode::Home => {
                    self.editor.scroll_markdown_preview(i16::MIN as i32);
                }
                // The render pass clamps to the wrapped height, so jumping
                // far past the end lands exactly on the last page.
                KeyCode::End => {
                    self.editor.scroll_markdown_preview(i16::MAX as i32);
                }
                _ => {}
            }
            return;
        }
        // When both popups are visible, bare arrows belong to completion.
        // Alt+arrows still change the overload without moving a line.
        if matches!(key.code, KeyCode::Up | KeyCode::Down)
            && (key.modifiers == KeyModifiers::ALT
                || (key.modifiers.is_empty() && self.completion.popup.is_none()))
            && let Some(popup) = self.signature_help_popup.as_mut()
            && self.editor.path.as_ref() == Some(&popup.path)
            && popup.cycle(key.code == KeyCode::Up)
        {
            return;
        }
        // Completion popup intercepts navigation / accept / dismiss keys
        // before normal editor handling. Any other key dismisses the popup
        // and falls through so the character lands in the buffer.
        if self.handle_completion_popup_key(key) {
            return;
        }
        // A snippet tab-stop session survives only plain typing, Backspace,
        // Delete, paste, and Tab (which advances it). Any other key ends the
        // session (and collapses mirrored stop carets) so Tab returns to its
        // normal indent role.
        if self.editor.snippet_active() && !snippet_key_continues(key) && !is_editor_paste_key(key)
        {
            self.editor.cancel_snippet();
        }
        // Esc closes the parameter-hints popup first (VS Code parity); a second
        // Esc then falls through to clear the selection / collapse cursors.
        if self.signature_help_popup.is_some() && matches!(key.code, KeyCode::Esc) {
            self.dismiss_signature_help();
            return;
        }
        // F4: focus the active file's next navigator comment box;
        // Shift+F4 ignores the nearest one.
        if matches!(key.code, KeyCode::F(4)) {
            if key.modifiers == KeyModifiers::SHIFT {
                self.ignore_focused_comment();
                return;
            }
            if key.modifiers.is_empty() {
                self.cycle_comment_box();
                return;
            }
        }
        if is_completion_trigger_key(key) {
            self.trigger_completion();
            return;
        }
        // Rename Symbol (F2) and Change All Occurrences (Cmd/Ctrl+F2) are only
        // meaningful on a text buffer, so they sit above the read-only diff /
        // sheet / image guards below. The sheet grid is editable and F2 is its
        // own "edit this cell" key (#1618), so there F2 falls through to it.
        if is_rename_symbol_key(key) && self.editor.sheet.is_none() {
            self.start_rename_symbol();
            return;
        }
        if is_change_all_occurrences_key(key) {
            self.start_change_all_occurrences();
            return;
        }
        if is_select_next_occurrence_key(key) && !self.vim_owns_ctrl_key(key) {
            self.start_select_next_occurrence();
            return;
        }
        if is_select_all_occurrences_key(key) {
            self.select_all_occurrences();
            return;
        }
        if is_add_cursors_to_line_ends_key(key) {
            self.add_cursors_to_line_ends();
            return;
        }
        if is_expand_line_selection_key(key) {
            self.expand_line_selection();
            return;
        }
        if is_delete_line_key(key) {
            self.delete_current_line();
            return;
        }
        // VS Code "Reveal in Finder" (Cmd+Opt+R) for the active file. Works on
        // any tab backed by a real path (text, diff, sheet, image), so it sits
        // above the text-only guards. Local-macOS only, matching the Explorer
        // chord and the tab-menu entry; withheld on remote/headless sessions.
        if !self.session.is_remote && cfg!(target_os = "macos") && is_reveal_in_finder_key(key) {
            if let Some(path) = self.editor.path.clone() {
                self.reveal_in_finder(path);
            }
            return;
        }
        // VS Code "Copy Path" (Cmd+Opt+C): copy the active file's absolute path
        // to the clipboard. Works on any tab with a real path, local or remote;
        // a blank/untitled buffer is a no-op (the keystroke is still swallowed).
        if is_copy_path_key(key) {
            if let Some(path) = self.editor.path.clone() {
                self.copy_path_to_clipboard(path);
            }
            return;
        }
        // VS Code "Copy Relative Path" (Cmd+Opt+Shift+C): copy the active file's
        // path relative to the workspace root. Same path-or-no-op rule as Copy
        // Path; the keystroke is swallowed even on a blank/untitled buffer.
        if is_copy_relative_path_key(key) {
            if let Some(path) = self.editor.path.clone() {
                self.copy_relative_path_to_clipboard(path);
            }
            return;
        }
        // VS Code "Toggle Line Comment" (Cmd+/ / Ctrl+/), "Toggle Block
        // Comment" (Shift+Alt+A), and "View: Toggle Word Wrap" (Alt+Z). All
        // act on a text buffer, so they no-op on read-only diff / sheet /
        // image tabs (the keystroke is still swallowed). Each is also
        // reachable from the Command Palette, which guarantees parity on
        // terminals that don't deliver the Alt+letter chords.
        if is_toggle_line_comment_key(key) {
            // The palette's message too: a key that does nothing because the
            // language has no comment must say so (#1181); a blank line in
            // one that has does nothing quietly.
            if self.editor_is_text()
                && !self.editor.toggle_line_comment()
                && !self.editor.has_line_comment_syntax()
            {
                self.status = String::from("Toggle Line Comment: no comment for this language");
            }
            return;
        }
        if is_toggle_block_comment_key(key) {
            if self.editor_is_text() {
                self.editor.toggle_block_comment();
            }
            return;
        }
        if is_toggle_wrap_key(key) {
            if self.editor_is_text() {
                self.editor.toggle_wrap();
            }
            return;
        }
        // Cursor Align (Alt+A / Alt+F / Ctrl+Alt+A / Ctrl+Alt+L) pads
        // every caret's selection into one column. It needs a real text
        // buffer, so a diff, sheet or image tab swallows the chord untouched,
        // as the comment and wrap chords above do.
        if let Some(cmd) = align_command_for(key) {
            if self.editor_is_text() {
                self.run_command(cmd);
            }
            return;
        }
        // Alt+X: Send Selection/Line to Terminal — send the selection, or the
        // caret's line, to the terminal pane and run it.
        if is_run_selected_text_key(key) {
            self.run_selected_text_in_terminal();
            return;
        }
        // Alt+O: C/C++: Switch Header/Source (#1360), as VS Code's clangd
        // extension binds it. Other files keep the chord.
        if is_switch_header_source_key(key)
            && self
                .editor
                .path
                .as_deref()
                .is_some_and(crate::header_source::is_c_family)
        {
            self.switch_header_source();
            return;
        }
        // VS Code "Go to Bracket" (Cmd+Shift+\): jump the cursor to the
        // matching bracket. Also reachable from the Command Palette.
        if is_goto_bracket_key(key) {
            if self.editor_is_text() {
                self.editor.jump_to_matching_bracket();
            }
            return;
        }
        // VS Code "Select to Bracket" (Cmd+Opt+\): select the region between
        // the matching brackets, including the brackets.
        if is_select_to_bracket_key(key) {
            if self.editor_is_text() {
                self.editor.select_to_matching_bracket();
            }
            return;
        }
        // VS Code "Go Back" (Ctrl+-): the keyboard twin of the
        // Ctrl+Shift+click chord, so navigation history is reachable
        // without depending on the host terminal's mouse delivery (#31).
        if is_navigate_forward_key(key) {
            self.nav_forward();
            return;
        }
        if is_navigate_back_key(key) {
            self.nav_back();
            return;
        }
        if !cfg!(target_os = "macos") && editor_ctrl(key, 't') {
            self.open_workspace_symbols("");
            return;
        }
        if is_transpose_key(key) {
            if self.editor_is_text() {
                self.editor.transpose_chars();
            }
            return;
        }
        // VS Code "Convert Indentation to Spaces" (Cmd+Opt+Shift+S).
        if is_indentation_to_spaces_key(key) {
            if self.editor_is_text() {
                self.editor.indentation_to_spaces();
                self.status = String::from("Converted indentation to spaces");
            }
            return;
        }
        // VS Code "Convert Indentation to Tabs" (Cmd+Opt+Shift+T).
        if is_indentation_to_tabs_key(key) {
            if self.editor_is_text() {
                self.editor.indentation_to_tabs();
                self.status = String::from("Converted indentation to tabs");
            }
            return;
        }
        // VS Code's `files.trimFinalNewlines`, as a command (Cmd+Opt+Shift+N).
        if is_trim_final_newlines_key(key) {
            if self.editor_is_text() && self.editor.trim_final_newlines() {
                self.status = String::from("Trimmed final newlines");
            }
            return;
        }
        // Bookmarks: toggle on the cursor's line, then walk them with
        // Cmd+Opt+. / Cmd+Opt+, (VS Code's Bookmarks extension, nvim marks).
        if is_toggle_bookmark_key(key) {
            self.toggle_bookmark();
            return;
        }
        if is_next_bookmark_key(key) {
            self.goto_bookmark(true);
            return;
        }
        if is_prev_bookmark_key(key) {
            self.goto_bookmark(false);
            return;
        }
        if is_clear_bookmarks_key(key) {
            self.clear_bookmarks();
            return;
        }
        // Formerly palette-only editor commands, now each on a chord so none
        // ships without an accelerator (croft tenet: everything has a shortcut).
        if is_join_lines_key(key) {
            if self.editor_is_text() {
                self.editor.join_lines();
            }
            return;
        }
        if is_transform_upper_key(key) {
            if self.editor_is_text() {
                self.editor
                    .transform_selection_case(crate::widgets::editor::CaseTransform::Upper);
            }
            return;
        }
        if is_transform_lower_key(key) {
            if self.editor_is_text() {
                self.editor
                    .transform_selection_case(crate::widgets::editor::CaseTransform::Lower);
            }
            return;
        }
        if is_sort_lines_asc_key(key) {
            if self.editor_is_text() {
                self.editor.sort_lines(true);
            }
            return;
        }
        if is_sort_lines_desc_key(key) {
            if self.editor_is_text() {
                self.editor.sort_lines(false);
            }
            return;
        }
        if is_trim_trailing_whitespace_key(key) {
            if self.editor_is_text() && self.editor.trim_trailing_whitespace() {
                self.status = String::from("Trimmed trailing whitespace");
            }
            return;
        }
        if is_increment_number_key(key) {
            self.bump_number_under_cursor(1);
            return;
        }
        if is_decrement_number_key(key) {
            self.bump_number_under_cursor(-1);
            return;
        }
        if is_emmet_expand_key(key) {
            self.expand_emmet_abbreviation();
            return;
        }
        // VS Code "Format Document" (Cmd+Opt+Shift+F): reformat the whole buffer
        // through the language server. No-op on read-only diff / sheet / image.
        if is_format_document_key(key) {
            if self.editor_is_text() {
                self.start_format_document();
            }
            return;
        }
        if key.modifiers == KeyModifiers::ALT | KeyModifiers::SHIFT
            && let KeyCode::Char(c @ ('o' | 'O' | 's' | 'S')) = key.code
        {
            if self.editor_is_text() {
                self.start_source_action(if c.eq_ignore_ascii_case(&'o') {
                    ActionMenu::OrganizeImports
                } else {
                    ActionMenu::Source
                });
            }
            return;
        }
        // VS Code "Quick Fix" (Cmd+. / Ctrl+.): code actions at the cursor.
        if is_quick_fix_key(key) {
            if self.editor_is_text() {
                self.start_code_action();
            }
            return;
        }
        // Rebase todo (#620): single-key actions on commit lines.
        if self.rebase_todo_key(key) {
            return;
        }
        // Inline suggestion (#607): Tab accepts, Esc dismisses, Ctrl+Right
        // and Ctrl+Down take a word or a line of it (#1625).
        if self.inline_suggestion_key(key) {
            return;
        }
        // Search Editor (#615): Enter or F12 on a result row opens the match;
        // anywhere else both keep their usual meaning.
        if (key.code == KeyCode::Enter && key.modifiers.is_empty() || is_go_to_definition_key(key))
            && self.open_search_editor_result()
        {
            return;
        }
        // Go to Definition (F12) / References (Shift+F12) / Type Definition
        // (Ctrl+F12) / Implementations (Cmd+F12) / Declaration (Ctrl+Shift+F12),
        // the VS Code F12-family bindings, also need a real text buffer. All are
        // no-ops on read-only diff / sheet / image tabs; the keystroke is still
        // swallowed so it never leaks into the buffer.
        if is_peek_definition_key(key) {
            if self.editor.diff.is_none()
                && self.editor.sheet.is_none()
                && self.editor.image.is_none()
            {
                self.peek_definition_at_cursor();
            }
            return;
        }
        if is_go_to_definition_key(key) {
            if self.editor.diff.is_none()
                && self.editor.sheet.is_none()
                && self.editor.image.is_none()
            {
                self.request_definition_at_cursor();
            }
            return;
        }
        if is_go_to_declaration_key(key) {
            if self.editor.diff.is_none()
                && self.editor.sheet.is_none()
                && self.editor.image.is_none()
            {
                self.request_declaration_at_cursor();
            }
            return;
        }
        if is_go_to_type_definition_key(key) {
            if self.editor.diff.is_none()
                && self.editor.sheet.is_none()
                && self.editor.image.is_none()
            {
                self.request_type_definition_at_cursor();
            }
            return;
        }
        if is_go_to_implementation_key(key) {
            if self.editor.diff.is_none()
                && self.editor.sheet.is_none()
                && self.editor.image.is_none()
            {
                self.request_implementation_at_cursor();
            }
            return;
        }
        if is_peek_references_key(key) {
            if self.editor.diff.is_none()
                && self.editor.sheet.is_none()
                && self.editor.image.is_none()
            {
                self.peek_references_at_cursor();
            }
            return;
        }
        if is_go_to_references_key(key) {
            if self.editor.diff.is_none()
                && self.editor.sheet.is_none()
                && self.editor.image.is_none()
            {
                self.request_references_at_cursor();
            }
            return;
        }
        // Column (box) selection from the keyboard (#1560): VS Code's
        // Cmd+Shift+Opt (Ctrl+Shift+Alt) arrows and PageUp/PageDown, and
        // plain Shift+arrows while Column Selection Mode is on. Ahead of the
        // multi-cursor collapse below, since the box is carets it keeps
        // growing, and of Add Cursor, which used to take the Up/Down chords
        // and leave one caret.
        if let Some((rows, cols)) = self.column_select_key(key) {
            self.editor.column_select(rows, cols);
            return;
        }
        if self.vim_extra.block_insert && key.code == KeyCode::Esc {
            self.editor.collapse_carets();
            self.vim_extra.block_insert = false;
        }
        // Handle vertical line commands before any fall-through can
        // discard carets. Movement and Enter also keep them by default.
        if self.editor.has_multi_cursor() && self.vim_extra.block_anchor.is_none() {
            if self.handle_vertical_line_key(key) {
                return;
            }
            // Vim Normal and Visual modes own their keys (Enter included), so
            // the preference never reaches into them.
            if self.multi_cursor_persist
                && !(self.vim.enabled && self.vim.mode() != crate::vim::VimMode::Insert)
            {
                if let Some((motion, extend)) = multi_caret_motion(key) {
                    self.editor.multi_move(motion, extend);
                    return;
                }
                if key.code == KeyCode::Enter && key.modifiers.is_empty() {
                    self.editor.multi_newline();
                    return;
                }
            }
            if is_editor_paste_key(key) {
                let text = self.clipboard_text();
                self.paste_clipboard_into_editor(text.as_deref());
                return;
            }
            match key.code {
                KeyCode::Tab if key.modifiers.is_empty() && self.editor.snippet_active() => {
                    self.editor.snippet_next();
                    return;
                }
                KeyCode::Esc => {
                    self.editor.collapse_carets();
                    self.status = String::from("Cursors collapsed");
                    return;
                }
                KeyCode::Tab if key.modifiers.is_empty() => {
                    self.editor.multi_tab();
                    return;
                }
                KeyCode::BackTab | KeyCode::Tab if KeyModifiers::SHIFT.contains(key.modifiers) => {
                    self.editor.dedent_lines();
                    return;
                }
                KeyCode::Backspace | KeyCode::Delete if is_word_modifier(key.modifiers) => {
                    self.editor.multi_delete_word(key.code == KeyCode::Delete);
                    return;
                }
                KeyCode::Backspace => {
                    self.editor.multi_backspace();
                    return;
                }
                KeyCode::Delete => {
                    self.editor.multi_delete_forward();
                    return;
                }
                KeyCode::Char(c)
                    if !key.modifiers.contains(KeyModifiers::CONTROL)
                        && !key.modifiers.contains(KeyModifiers::ALT)
                        && !key.modifiers.contains(KeyModifiers::SUPER) =>
                {
                    self.editor.multi_insert_char(c);
                    return;
                }
                _ => self.editor.collapse_carets(),
            }
        }
        // Close-tab (Cmd/Ctrl+W) applies to every tab type, so it sits above
        // the read-only diff / sheet / image guards below. Those guards each
        // short-circuit to a view-specific handler that has no close branch,
        // so without this hoist Cmd+W is silently swallowed on a diff, sheet,
        // or image tab and the tab can never be closed from the keyboard.
        if is_close_tab_key(key) {
            self.request_close_tab(self.editor.active_index());
            return;
        }
        if self.editor.diff.is_some() {
            self.handle_diff_key(key);
            return;
        }
        if self.editor.sheet.is_some() {
            self.handle_sheet_key(key);
            return;
        }
        if self.editor.hex.is_some() {
            self.handle_hex_key(key);
            return;
        }
        if self.editor.tree.is_some() {
            self.handle_tree_view_key(key);
            return;
        }
        if self.editor.pr_review.is_some() {
            self.handle_pr_review_key(key);
            return;
        }
        if self.editor.fleet.is_some() {
            self.handle_fleet_key(key);
            return;
        }
        if self.editor.sarif.is_some() {
            self.handle_sarif_key(key);
            self.refresh_sarif_preview();
            return;
        }
        if self.editor.log.is_some() && self.handle_log_key(key) {
            return;
        }
        // Image preview tabs are read-only. PDF tabs page with every
        // navigation key (arrows, PageUp/PageDown, Space, Home/End) and with
        // the wheel; everything else is swallowed.
        if self.editor.image.is_some() {
            match key.code {
                KeyCode::Right | KeyCode::PageDown | KeyCode::Down | KeyCode::Char(' ') => {
                    self.step_pdf_page(1);
                }
                KeyCode::Left | KeyCode::PageUp | KeyCode::Up => {
                    self.step_pdf_page(-1);
                }
                KeyCode::Home => self.jump_pdf_page(1),
                KeyCode::End => self.jump_pdf_page(u32::MAX),
                _ => {}
            }
            return;
        }
        // When modal editing is on it fully owns the editor pane and the
        // always-on `editor_vim_chord` convenience layer is bypassed. A
        // PassThrough means the key is not claimed by vim (Insert-mode typing,
        // or any Cmd/Ctrl shortcut in Normal mode) and falls through to the
        // editor's normal handling below.
        if self.vim.enabled {
            match self.vim.on_key(key) {
                crate::vim::VimKeyResult::Consumed(actions) => {
                    for action in actions {
                        self.vim_run_change(action);
                    }
                    return;
                }
                crate::vim::VimKeyResult::PassThrough => self.vim_extra.repeat.typed(key),
            }
        } else if self.handle_editor_vim_chord(key) {
            return;
        }
        // macOS keeps the readline keys alongside Cmd+A and Cmd+P.
        // Elsewhere Ctrl+A reaches Select All below. Only the editor
        // takes Ctrl+E as an alias for Quick Open.
        if cfg!(target_os = "macos") && editor_ctrl(key, 'a') {
            self.editor.clear_selection();
            self.editor.home_line();
            return;
        }
        if editor_ctrl(key, 'e') {
            if cfg!(target_os = "macos") {
                self.editor.clear_selection();
                self.editor.end_line();
            } else {
                self.open_file_finder();
            }
            return;
        }
        if is_editor_kill_to_eol_key(key) {
            self.kill_to_end_of_line();
            return;
        }
        if is_editor_kill_to_bol_key(key) {
            let killed = self.editor.kill_to_bol();
            if !killed.is_empty() {
                let n = killed.chars().count();
                self.status = format!("Killed {n} chars{}", self.copy_where_pasted(&killed).note());
            }
            return;
        }
        // Insert Line Below (#1571): VS Code's `Cmd+Enter` (`Ctrl+Enter` off
        // macOS), with `Cmd+O` kept as an alias. A Markdown fence under the
        // caret ran above, so here it only opens a line.
        if is_editor_open_line_below_key(key) || is_run_fence_key(key) {
            self.editor.open_line_below();
            self.status = String::from("Opened line below");
            return;
        }
        if is_editor_open_line_above_key(key) {
            self.editor.open_line_above();
            self.status = String::from("Opened line above");
            return;
        }
        // Clipboard gestures take precedence over text input. They never
        // conflict with normal typing (Ctrl/Cmd + C/X/A) so the order is
        // safe even when the user is in the middle of editing.
        if is_editor_copy_key(key) {
            self.copy_editor_selection();
            return;
        }
        if is_editor_cut_key(key) {
            self.cut_editor_selection();
            return;
        }
        if is_editor_paste_key(key) {
            let text = self.clipboard_text();
            self.paste_clipboard_into_editor(text.as_deref());
            return;
        }
        if is_editor_select_all_key(key) {
            self.editor.select_all();
            self.status = format!(
                "Selected {} chars",
                self.editor.selection_text().chars().count()
            );
            return;
        }
        if is_editor_undo_key(key) {
            self.undo_active_editor();
            return;
        }
        if is_editor_redo_key(key) {
            self.redo_active_editor();
            return;
        }
        if let Some(idx) = jump_to_tab_index(key) {
            if self.editor.select(idx) {
                self.sync_open_file_poll_mtime();
                self.status = format!("Tab {}", idx + 1);
            }
            return;
        }
        if matches!(key.code, KeyCode::Esc) && self.editor.selection.is_some() {
            self.editor.clear_selection();
            return;
        }
        if matches!(key.code, KeyCode::Esc) && key.modifiers.is_empty() && self.http_run.is_some() {
            self.cancel_http_request();
            return;
        }

        // Shift+<motion> extends selection in the motion's direction.
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let is_motion = matches!(
            key.code,
            KeyCode::Up
                | KeyCode::Down
                | KeyCode::Left
                | KeyCode::Right
                | KeyCode::Home
                | KeyCode::End
                | KeyCode::PageUp
                | KeyCode::PageDown
        );
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        // The command modifier: Cmd (SUPER) on macOS, Ctrl on Linux / Termux.
        let cmd = key.modifiers.contains(KeyModifiers::SUPER)
            || key.modifiers.contains(KeyModifiers::CONTROL);
        let word = is_word_modifier(key.modifiers);
        if self.handle_vertical_line_key(key) {
            return;
        }
        // Expand / Shrink Selection (#254): Shift+Alt+Right/Left, VS Code's
        // smart-select chords. This deliberately claims what used to be
        // word-wise selection extension — the same collision VS Code
        // resolves the same way. With `column_select_mode` `shift_alt` the
        // chord is Cmd/Ctrl+Shift+Alt+Right/Left instead.
        let expand_chord = match self.column_select_mode {
            crate::prefs::ColumnSelectMode::VsCode => shift && alt && !cmd,
            crate::prefs::ColumnSelectMode::ShiftAlt => shift && alt && cmd,
        };
        if expand_chord && matches!(key.code, KeyCode::Left | KeyCode::Right) {
            if key.code == KeyCode::Right {
                self.expand_selection();
            } else {
                self.shrink_selection();
            }
            return;
        }
        if is_motion && shift {
            if self.editor.selection.is_none() {
                self.editor.start_selection_at_cursor();
            }
            match key.code {
                KeyCode::Up => self.editor.arrow_up(),
                KeyCode::Down => self.editor.arrow_down(),
                KeyCode::Left if word => self.editor.move_word_left(),
                KeyCode::Right if word => self.editor.move_word_right(),
                KeyCode::Left => self.editor.move_left(),
                KeyCode::Right => self.editor.move_right(),
                KeyCode::Home if cmd => self.editor.cursor_top(),
                KeyCode::End if cmd => self.editor.cursor_bottom(),
                KeyCode::Home => self.editor.home_key(),
                KeyCode::End => self.editor.end_key(),
                KeyCode::PageUp => self.editor.page_up_one_screen(),
                KeyCode::PageDown => self.editor.page_down_one_screen(),
                _ => {}
            }
            self.editor.extend_selection_to_cursor();
            self.editor.ensure_cursor_col_visible();
            return;
        }
        if is_motion {
            // Plain motion clears any prior selection (VS Code / Sublime
            // convention: arrows without Shift collapse the selection).
            self.editor.clear_selection();
        }

        match key.code {
            KeyCode::Up => self.editor.arrow_up(),
            KeyCode::Down => self.editor.arrow_down(),
            KeyCode::Left if word => self.editor.move_word_left(),
            KeyCode::Right if word => self.editor.move_word_right(),
            KeyCode::Left => self.editor.move_left(),
            KeyCode::Right => self.editor.move_right(),
            KeyCode::PageUp => self.editor.page_up_one_screen(),
            KeyCode::PageDown => self.editor.page_down_one_screen(),
            KeyCode::Home if cmd => self.editor.cursor_top(),
            KeyCode::End if cmd => self.editor.cursor_bottom(),
            KeyCode::Home => self.editor.home_key(),
            KeyCode::End => self.editor.end_key(),
            KeyCode::Backspace => {
                if word {
                    self.editor.delete_word_left();
                } else {
                    self.editor.backspace();
                }
                self.note_incomplete_completion_edit();
            }
            KeyCode::Delete if word => self.editor.delete_word_right(),
            KeyCode::Delete => self.editor.delete_forward(),
            // Insert flips between insert and overwrite (Replace) typing.
            KeyCode::Insert if !shift && !cmd && !alt && !word => self.toggle_overwrite_mode(),
            KeyCode::Enter => self.editor.insert_newline(),
            // Tab advances a live snippet, else expands a snippet whose prefix
            // was just typed, else indents (whole block for a multi-line
            // selection, otherwise to the next tab stop).
            KeyCode::Tab => self.handle_editor_tab(),
            // Shift+Tab arrives as BackTab. Outdent the current line, or every
            // line a selection touches, mirroring VS Code's Shift+Tab.
            KeyCode::BackTab => self.editor.dedent_lines(),
            KeyCode::Char(c)
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT)
                    && !key.modifiers.contains(KeyModifiers::SUPER) =>
            {
                self.type_char_in_editor(c);
                // With an incomplete list pending but none of it on screen,
                // typing on still re-asks (#1529).
                self.note_incomplete_completion_edit();
                // The server's trigger characters, and with quick
                // suggestions a word begun, open the list (#929).
                self.note_completion_typed(c);
                // Parameter hints: `(` / `,` open or advance a call. Closing
                // (typing `)`, moving away, deleting) is handled by the tick's
                // re-query, which also covers nested calls.
                if is_signature_help_trigger(c) {
                    self.trigger_signature_help();
                }
            }
            _ => {}
        }
        // Home, End, typing, Backspace, Delete and Enter move the caret
        // sideways too; only ←/→ pulled the view along, so End on a wide
        // line or typing past the edge left the caret off-screen (#1215).
        self.editor.ensure_cursor_col_visible();
    }

    /// Vim-style chord layer for the editor: `cmd+gg` jumps to top, `cmd+G`
    /// jumps to bottom, `cmd+yy` yanks a line. Counts go between the chord
    /// start and the completion key (`cmd+g 12 g` jumps to line 12), and
    /// Enter completes a `cmd+g` holding one, so VS Code's Go to Line
    /// (`ctrl+g 12 Enter`) lands there too (#902). There is no `cmd+dd`:
    /// `cmd+d` is Add Selection to Next Match, and Delete Line moved to
    /// `cmd+shift+k`.
    /// Returns true when the key was consumed; false means the caller
    /// should continue with normal editor handling.
    pub(super) fn handle_editor_vim_chord(&mut self, key: KeyEvent) -> bool {
        if is_vim_goto_bottom(key) {
            let count = self.editor_vim_chord.count;
            self.editor_vim_chord.reset();
            if count > 0 {
                self.editor.goto_line(count);
                self.status = format!("Line {count}");
            } else {
                self.editor.goto_bottom();
                self.status = String::from("Bottom of file");
            }
            return true;
        }

        let count_pending = self.editor_vim_chord.count > 0;
        let op_pending = self.editor_vim_chord.op != VimOp::None;

        if (op_pending || count_pending)
            && let Some(d) = chord_digit_value(key)
        {
            self.editor_vim_chord.count = self
                .editor_vim_chord
                .count
                .saturating_mul(10)
                .saturating_add(d);
            let op = match self.editor_vim_chord.op {
                VimOp::G => 'g',
                VimOp::Y => 'y',
                VimOp::None => ' ',
            };
            self.status = chord_status_text(op, self.editor_vim_chord.count);
            return true;
        }

        if !op_pending {
            if is_vim_chord_g(key) {
                self.editor_vim_chord.op = VimOp::G;
                self.status = chord_status_text('g', self.editor_vim_chord.count);
                return true;
            }
            if is_vim_chord_y(key) {
                self.editor_vim_chord.op = VimOp::Y;
                self.status = chord_status_text('y', self.editor_vim_chord.count);
                return true;
            }
            if !count_pending {
                if let Some(d) = cmd_only_digit_value(key) {
                    self.editor_vim_chord.count = d;
                    self.status = chord_status_text(' ', self.editor_vim_chord.count);
                    return true;
                }
                return false;
            }
            return self.cancel_editor_vim_chord(key);
        }

        let completes = match self.editor_vim_chord.op {
            VimOp::G => {
                is_plain_letter(key, 'g')
                    || is_vim_chord_g(key)
                    || (count_pending && key.code == KeyCode::Enter && key.modifiers.is_empty())
            }
            VimOp::Y => is_plain_letter(key, 'y') || is_vim_chord_y(key),
            VimOp::None => false,
        };

        if completes {
            let count = self.editor_vim_chord.count;
            match self.editor_vim_chord.op {
                VimOp::G => {
                    if count > 0 {
                        self.editor.goto_line(count);
                        self.status = format!("Line {count}");
                    } else {
                        self.editor.goto_top();
                        self.status = String::from("Top of file");
                    }
                }
                VimOp::Y => {
                    let n = count.max(1);
                    let yanked = self.editor.yank_lines(n);
                    let lines = if n == 1 { "line" } else { "lines" };
                    self.status = if yanked.is_empty() {
                        format!("Yanked {n} {lines}")
                    } else {
                        let landing = self.copy_where_pasted(&yanked);
                        format!("Yanked {n} {lines}{}", landing.note())
                    };
                }
                VimOp::None => {}
            }
            self.editor_vim_chord.reset();
            return true;
        }

        self.cancel_editor_vim_chord(key)
    }

    /// Drop the pending chord on a key that completes none, returning whether
    /// that key is consumed. It keeps its normal meaning only when nothing but
    /// the leader was typed: after a count the digits were swallowed, so the
    /// last key alone would edit the buffer with a fragment of what was typed
    /// (`cmd+g 25 Tab` indenting the line). Esc only ever cancels (#902).
    pub(super) fn cancel_editor_vim_chord(&mut self, key: KeyEvent) -> bool {
        let consumed = self.editor_vim_chord.count > 0 || key.code == KeyCode::Esc;
        self.editor_vim_chord.reset();
        self.status = String::from("Chord cancelled");
        consumed
    }

    /// End the vim change's undo group (#934): on the active editor, which
    /// also starts the next edit's own step, and on whichever other tab or
    /// editor group the change was entered on.
    pub(super) fn end_vim_undo_groups(&mut self) {
        self.editor.end_undo_group();
        for group in self.editor_layout.all_groups_mut(&mut self.editor) {
            group.end_open_undo_groups();
        }
    }

    /// Close any open vim undo group while keeping the active editor's carried
    /// vertical column when no group was open (for vertical Vim motions).
    fn end_vim_undo_groups_keeping_goal(&mut self) {
        self.editor.end_undo_group_keeping_goal();
        for group in self.editor_layout.all_groups_mut(&mut self.editor) {
            group.end_open_undo_groups();
        }
    }

    /// True when Vim Normal/Visual mode in an editable text tab owns `key`
    /// (`Ctrl+O/I/V/D/U/F/B/E/Y/R`), so global/editor Ctrl chords do not steal
    /// it (#1042).
    pub(super) fn vim_owns_ctrl_key(&self, key: KeyEvent) -> bool {
        self.focus == Pane::Editor && self.editor_is_text() && self.vim.owns_ctrl_key(key)
    }

    /// Apply one resolved vim intent to the editor. The vim state machine has
    /// already advanced its own mode; this only mutates the buffer/cursor.
    pub(super) fn apply_vim_action(&mut self, action: crate::vim::VimAction) {
        use super::vim_ops::BlockEdit;
        use crate::vim::{Motion, Op, Target, VimAction};
        // Something other than a key here may have changed the text.
        self.vim_follow_edits();
        // A change runs from the command that enters Insert to the next vim
        // command, the `Esc` that leaves it: the operator's delete, the line
        // `o` opens and the typed text undo as one step, as in Vim (#934).
        if matches!(action, VimAction::Move(Motion::Up | Motion::Down, _)) {
            self.end_vim_undo_groups_keeping_goal();
        } else {
            self.end_vim_undo_groups();
        }
        if matches!(
            action,
            VimAction::Insert(_)
                | VimAction::SubstituteChar(_)
                | VimAction::Operate { op: Op::Change, .. }
                | VimAction::VisualOperate(Op::Change)
                | VimAction::BlockInsert { .. }
        ) {
            self.editor.begin_undo_group();
        }
        match action {
            VimAction::UseRegister(reg) => {
                self.vim_extra.active_register = Some(reg);
            }
            VimAction::Move(motion, count) => {
                if matches!(
                    motion,
                    Motion::FileStart | Motion::FileEnd | Motion::GotoLine(_)
                ) {
                    self.vim_record_jump();
                }
                self.vim_apply_motion(motion, count);
                self.vim_sync_visual_selection();
            }
            VimAction::Operate { op, target, count } => match target {
                Target::Lines => self.vim_operate_lines(op, self.editor.cursor_row, count),
                Target::Object(obj) => self.vim_operate_textobject(op, obj, count),
                Target::Motion(m) => self.vim_operate_motion(op, m, count),
            },
            VimAction::DeleteChar(count) => self.vim_delete_chars(count),
            VimAction::ReplaceChar(ch, count) => self.vim_replace_char(ch, count),
            VimAction::VisualOperate(op) if self.vim_extra.block_anchor.is_some() => {
                self.vim_apply_block(BlockEdit::Operate(op));
            }
            VimAction::VisualJoinLines if self.vim_extra.block_anchor.is_some() => {
                self.vim_apply_block(BlockEdit::Join);
            }
            VimAction::VisualReplaceChar(ch) if self.vim_extra.block_anchor.is_some() => {
                self.vim_apply_block(BlockEdit::Replace(ch));
            }
            VimAction::VisualReplaceChar(ch) => self.vim_visual_replace_char(ch),
            VimAction::JoinLines(count) => self.vim_join_lines(count),
            VimAction::VisualJoinLines => self.vim_visual_join_lines(),
            VimAction::SubstituteChar(count) => self.vim_substitute_chars(count),
            VimAction::SwapCaseChar(count) => self.vim_swap_case_chars(count),
            VimAction::Insert(at) => self.vim_enter_insert(at),
            VimAction::Paste(at, count) => self.vim_paste(at, count),
            VimAction::Undo => {
                self.undo_active_editor();
                // The step an operator opened holds the selection it acted
                // on; Normal mode shows none, and `x` must not delete it.
                self.editor.clear_selection();
                self.vim_clamp_normal_col();
            }
            VimAction::Redo => {
                self.redo_active_editor();
                self.editor.clear_selection();
                self.vim_clamp_normal_col();
            }
            VimAction::VisualBlock => {
                if self.vim.visual_anchor().is_none() {
                    self.vim
                        .set_visual_anchor(self.editor.cursor_row, self.editor.cursor_col);
                }
                self.vim_visual_line = false;
                self.vim_sync_visual_selection();
                self.status = String::from("-- VISUAL BLOCK --");
            }
            VimAction::BlockInsert { append } => self.vim_apply_block(BlockEdit::Insert(append)),
            VimAction::EnterVisual { line } => {
                self.editor.break_undo_coalescing();
                self.vim_visual_line = line;
                self.vim
                    .set_visual_anchor(self.editor.cursor_row, self.editor.cursor_col);
                self.vim_sync_visual_selection();
                self.status = String::from(if line {
                    "-- VISUAL LINE --"
                } else {
                    "-- VISUAL --"
                });
            }
            VimAction::SwitchVisual { line } => {
                self.vim_visual_line = line;
                self.vim_sync_visual_selection();
                self.status = String::from(if line {
                    "-- VISUAL LINE --"
                } else {
                    "-- VISUAL --"
                });
            }
            VimAction::ExitVisual => {
                self.vim_save_last_visual();
                self.vim_clear_block();
                self.editor.clear_selection();
                self.vim_visual_line = false;
                self.status.clear();
            }
            VimAction::VisualOperate(op) => self.vim_visual_operate(op),
            VimAction::VisualSelectObject(obj, count) => {
                self.vim_visual_select_object(obj, count);
            }
            VimAction::VisualSwapEnds => self.vim_visual_swap_ends(),
            VimAction::ReselectVisual => self.vim_reselect_visual(),
            VimAction::ExitInsert => {
                if self.editor.cursor_col > 0 {
                    self.editor.cursor_col = self
                        .editor
                        .prev_grapheme_col_at(self.editor.cursor_row, self.editor.cursor_col);
                }
                self.vim_clamp_normal_col();
                self.status.clear();
            }
            VimAction::RunEx(cmd) => self.vim_run_ex(&cmd),
            VimAction::Search {
                dir,
                pattern,
                count,
                op,
            } => self.vim_search(dir, &pattern, count, op),
            VimAction::SearchWord(dir, count) => self.vim_search_word_under_cursor(dir, count),
            VimAction::SetMark(mark) => self.vim_set_mark(mark),
            VimAction::Scroll(kind, count) => self.vim_scroll(kind, count),
            VimAction::JumpBack(count) => self.vim_jump_back(count),
            VimAction::JumpForward(count) => self.vim_jump_forward(count),
            VimAction::ClearPending => {
                self.editor.clear_selection();
                self.vim_visual_line = false;
                self.vim_extra.active_register = None;
            }
            // `q{a-z}` starts, a bare `q` stops. The vim machine reports the
            // gesture; the recording itself lives on App so a macro recorded
            // in vim mode replays from the palette and vice versa (#255).
            // Recording control is inert during replay. `macro_replaying`
            // gates capture, not dispatch, so without this a replayed `q`
            // would reach here and leave the user silently recording after
            // the replay returned — the class of command the issue's
            // exclusion list exists for.
            VimAction::MacroRecord(_) | VimAction::MacroReplay(..) if self.macro_replaying => {}
            VimAction::MacroRecord(register) => match register {
                // A register letter STARTS; a bare `q` stops. The app owns
                // the recording state, so vim never has to track it.
                Some(r) if self.macro_recording.is_none() => self.start_macro_recording(Some(r)),
                _ => self.stop_macro_recording(),
            },
            VimAction::MacroReplay(register, count) => match register {
                Some(r) => self.replay_macro_register(r, count),
                None => self.replay_last_macro(count),
            },
            VimAction::Repeat(count) => self.vim_repeat_change(count),
            VimAction::UnsupportedMsg(msg) => {
                self.status = msg;
            }
        }
    }

    pub(super) fn vim_line_len(&self, row: usize) -> usize {
        self.editor
            .lines
            .get(row)
            .map(|l| l.chars().count())
            .unwrap_or(0)
    }

    /// Maximum column the cursor may occupy in Normal/Visual mode on `row`:
    /// the start of the last extended grapheme cluster, or `0` on an empty
    /// line (#1041).
    pub(super) fn vim_max_normal_col(&self, row: usize) -> usize {
        self.editor.last_grapheme_col(row)
    }

    /// Clamp the cursor column to the Normal/Visual-mode end of line while
    /// preserving any carried vertical goal (`curswant`) (#1041).
    pub(super) fn vim_clamp_normal_col(&mut self) {
        let max_col = self.vim_max_normal_col(self.editor.cursor_row);
        self.editor.clamp_cursor_col_keeping_goal(max_col);
    }

    pub(super) fn vim_first_non_blank(&self, row: usize) -> usize {
        self.editor
            .lines
            .get(row)
            .map(|l| l.chars().take_while(|c| c.is_whitespace()).count())
            .unwrap_or(0)
    }

    pub(super) fn vim_apply_motion(&mut self, motion: crate::vim::Motion, count: usize) {
        self.vim_apply_motion_inner(motion, count, false);
    }

    fn vim_apply_motion_inner(
        &mut self,
        motion: crate::vim::Motion,
        count: usize,
        for_operator: bool,
    ) {
        use crate::vim::Motion;
        let n = count.max(1);
        match motion {
            Motion::Left => {
                let row = self.editor.cursor_row;
                self.editor.cursor_col =
                    self.editor
                        .prev_grapheme_col_n_at(row, self.editor.cursor_col, n);
            }
            Motion::Right => {
                // In Normal/Visual mode `l` stops on the last grapheme
                // cluster, never past it (#1041). Under an operator (`dl`,
                // `d50l`), the exclusive range must reach `len` so the last
                // grapheme can be deleted.
                let row = self.editor.cursor_row;
                let limit = if for_operator {
                    self.vim_line_len(row)
                } else {
                    self.vim_max_normal_col(row)
                };
                (self.editor.cursor_col, _) =
                    self.editor
                        .next_grapheme_col_n_at(row, self.editor.cursor_col, n, limit);
            }
            Motion::Up => {
                for _ in 0..n {
                    let before = (self.editor.cursor_row, self.editor.cursor_col);
                    self.editor.move_up();
                    if before == (self.editor.cursor_row, self.editor.cursor_col) {
                        break;
                    }
                }
            }
            Motion::Down => {
                for _ in 0..n {
                    let before = (self.editor.cursor_row, self.editor.cursor_col);
                    self.editor.move_down();
                    if before == (self.editor.cursor_row, self.editor.cursor_col) {
                        break;
                    }
                }
            }
            Motion::WordForward => {
                for _ in 0..n {
                    let before = (self.editor.cursor_row, self.editor.cursor_col);
                    self.vim_word_forward();
                    if before == (self.editor.cursor_row, self.editor.cursor_col) {
                        break;
                    }
                }
            }
            Motion::WordBackward => {
                for _ in 0..n {
                    let before = (self.editor.cursor_row, self.editor.cursor_col);
                    self.vim_word_backward();
                    if before == (self.editor.cursor_row, self.editor.cursor_col) {
                        break;
                    }
                }
            }
            Motion::WordEnd => {
                for _ in 0..n {
                    let before = (self.editor.cursor_row, self.editor.cursor_col);
                    self.vim_word_end();
                    if before == (self.editor.cursor_row, self.editor.cursor_col) {
                        break;
                    }
                }
            }
            Motion::LineStart => self.editor.cursor_col = 0,
            Motion::FirstNonBlank => {
                self.editor.cursor_col = self.vim_first_non_blank(self.editor.cursor_row);
            }
            Motion::LineEnd => {
                // A count reaches that many lines down, stopping at the last
                // one rather than spinning on it for the rest of the count.
                for _ in 1..n {
                    let before = (self.editor.cursor_row, self.editor.cursor_col);
                    self.editor.move_down();
                    if (self.editor.cursor_row, self.editor.cursor_col) == before {
                        break;
                    }
                }
                self.editor.cursor_col = self.vim_max_normal_col(self.editor.cursor_row);
                // `$` sets a sticky end-of-line column (`curswant = MAX`) so
                // subsequent `j`/`k` motions land on each line's last
                // character (#1041).
                if !for_operator {
                    self.editor.set_vertical_goal(usize::MAX);
                }
            }
            Motion::FileStart => self.editor.goto_top(),
            Motion::FileEnd => self.editor.goto_bottom(),
            Motion::GotoLine(line) => self.editor.goto_line(line),
            Motion::Find(kind, ch) => {
                self.vim_last_find = Some((kind, ch));
                self.vim_find_char(kind, ch, n);
            }
            Motion::RepeatFind => {
                if let Some((kind, ch)) = self.vim_last_find {
                    self.vim_find_char(kind, ch, n);
                }
            }
            Motion::RepeatFindRev => {
                if let Some((kind, ch)) = self.vim_last_find {
                    self.vim_find_char(reverse_find(kind), ch, n);
                }
            }
            Motion::MatchBracket => {
                self.vim_jump_matching_bracket(true);
            }
            Motion::MarkLine(m) => {
                self.vim_goto_mark(m, true);
            }
            Motion::MarkExact(m) => {
                self.vim_goto_mark(m, false);
            }
        }
        if !for_operator {
            self.vim_clamp_normal_col();
        }
        self.editor.ensure_cursor_col_visible();
    }

    pub(super) fn vim_find_char(&mut self, kind: crate::vim::FindKind, ch: char, count: usize) {
        use crate::vim::FindKind;
        let row = self.editor.cursor_row;
        let Some(line) = self.editor.lines.get(row) else {
            return;
        };
        let chars: Vec<char> = line.chars().collect();
        let mut col = self.editor.cursor_col;
        for _ in 0..count.max(1) {
            match kind {
                FindKind::CharForward => match (col + 1..chars.len()).find(|&i| chars[i] == ch) {
                    Some(idx) => col = idx,
                    None => return,
                },
                FindKind::TillForward => match (col + 1..chars.len()).find(|&i| chars[i] == ch) {
                    Some(idx) if idx > 0 => col = idx - 1,
                    _ => return,
                },
                FindKind::CharBackward => match (0..col).rev().find(|&i| chars[i] == ch) {
                    Some(idx) => col = idx,
                    None => return,
                },
                FindKind::TillBackward => match (0..col).rev().find(|&i| chars[i] == ch) {
                    Some(idx) => col = idx + 1,
                    None => return,
                },
            }
        }
        self.editor.cursor_col = col;
    }

    /// Character class for vim word motions: 0 = blank (or past line end),
    /// 1 = keyword (alphanumeric/underscore), 2 = punctuation. A `w`/`b`/`e`
    /// word is a maximal run of one non-blank class.
    pub(super) fn vim_class_at(&self, row: usize, col: usize) -> u8 {
        match self.editor.lines.get(row).and_then(|l| l.chars().nth(col)) {
            None => 0,
            Some(c) if c.is_whitespace() => 0,
            Some(c) if c.is_alphanumeric() || c == '_' => 1,
            Some(_) => 2,
        }
    }

    pub(super) fn vim_next_pos(&self, row: usize, col: usize) -> Option<(usize, usize)> {
        if col < self.vim_line_len(row) {
            Some((row, col + 1))
        } else if row + 1 < self.editor.lines.len() {
            Some((row + 1, 0))
        } else {
            None
        }
    }

    pub(super) fn vim_prev_pos(&self, row: usize, col: usize) -> Option<(usize, usize)> {
        if col > 0 {
            Some((row, col - 1))
        } else if row > 0 {
            Some((row - 1, self.vim_line_len(row - 1)))
        } else {
            None
        }
    }

    pub(super) fn vim_word_forward(&mut self) {
        let mut row = self.editor.cursor_row;
        let mut col = self.editor.cursor_col;
        let start = self.vim_class_at(row, col);
        if start != 0 {
            while self.vim_class_at(row, col) == start {
                match self.vim_next_pos(row, col) {
                    Some((r, c)) => {
                        row = r;
                        col = c;
                    }
                    None => {
                        self.editor.cursor_row = row;
                        self.editor.cursor_col = col;
                        return;
                    }
                }
            }
        }
        while self.vim_class_at(row, col) == 0 {
            match self.vim_next_pos(row, col) {
                Some((r, c)) => {
                    row = r;
                    col = c;
                }
                None => break,
            }
        }
        self.editor.cursor_row = row;
        self.editor.cursor_col = col;
    }

    pub(super) fn vim_word_backward(&mut self) {
        let mut row = self.editor.cursor_row;
        let mut col = self.editor.cursor_col;
        let Some((r, c)) = self.vim_prev_pos(row, col) else {
            return;
        };
        row = r;
        col = c;
        while self.vim_class_at(row, col) == 0 {
            match self.vim_prev_pos(row, col) {
                Some((r, c)) => {
                    row = r;
                    col = c;
                }
                None => {
                    self.editor.cursor_row = row;
                    self.editor.cursor_col = col;
                    return;
                }
            }
        }
        let class = self.vim_class_at(row, col);
        while let Some((pr, pc)) = self.vim_prev_pos(row, col) {
            if self.vim_class_at(pr, pc) != class {
                break;
            }
            row = pr;
            col = pc;
        }
        self.editor.cursor_row = row;
        self.editor.cursor_col = col;
    }

    pub(super) fn vim_word_end(&mut self) {
        let mut row = self.editor.cursor_row;
        let mut col = self.editor.cursor_col;
        let Some((r, c)) = self.vim_next_pos(row, col) else {
            return;
        };
        row = r;
        col = c;
        while self.vim_class_at(row, col) == 0 {
            match self.vim_next_pos(row, col) {
                Some((r, c)) => {
                    row = r;
                    col = c;
                }
                None => {
                    self.editor.cursor_row = row;
                    self.editor.cursor_col = col;
                    return;
                }
            }
        }
        let class = self.vim_class_at(row, col);
        while let Some((nr, nc)) = self.vim_next_pos(row, col) {
            if self.vim_class_at(nr, nc) != class {
                break;
            }
            row = nr;
            col = nc;
        }
        self.editor.cursor_row = row;
        self.editor.cursor_col = col;
    }

    /// Where `{count}cw` from a non-blank ends: `e` `count` times, except
    /// that on a word's last char the first `e` stays put, so `cw` there
    /// changes that char rather than running to the next word's end.
    pub(super) fn vim_change_word_end(&mut self, count: usize) {
        let (row, col) = (self.editor.cursor_row, self.editor.cursor_col);
        let at_word_end = self.vim_class_at(row, col + 1) != self.vim_class_at(row, col);
        for _ in usize::from(at_word_end)..count.max(1) {
            let before = (self.editor.cursor_row, self.editor.cursor_col);
            self.vim_word_end();
            if before == (self.editor.cursor_row, self.editor.cursor_col) {
                break;
            }
        }
    }

    pub(super) fn vim_operate_lines(&mut self, op: crate::vim::Op, start_row: usize, count: usize) {
        use crate::vim::Op;
        // A symbol tab's operator stays inside its symbol (#369): `dgg`
        // from its second line reaches its first line, not the file's.
        let (lo, hi) = self
            .editor
            .symbol_clip()
            .unwrap_or((0, self.editor.lines.len().max(1)));
        let first = start_row.clamp(lo, hi - 1);
        let end = start_row.saturating_add(count.max(1)).clamp(first + 1, hi);
        self.editor.cursor_row = first;
        let n = end - first;
        match op {
            Op::Delete => {
                let text = self.editor.delete_lines(n);
                let landing = self.vim_write_register(&text, false);
                self.status = format!("Deleted {n} line(s){}", landing.note());
            }
            Op::Yank => {
                let text = self.editor.yank_lines(n);
                let landing = self.vim_write_register(&text, true);
                self.status = format!("Yanked {n} line(s){}", landing.note());
            }
            Op::Change => {
                let at_end = end == self.editor.lines.len();
                let empty_after = first == 0 && at_end;
                let text = self.editor.delete_lines(n);
                self.vim_write_register(&text, false);
                if empty_after {
                    // Whole buffer was replaced with the single blank line
                    // `delete_lines` leaves at row 0.
                } else if at_end {
                    self.editor.open_line_below();
                } else {
                    self.editor.open_line_above();
                }
                self.vim.enter_insert_mode();
                self.status = String::from("-- INSERT --");
            }
            Op::Indent => self.vim_indent_lines(first, end - 1, true),
            Op::Dedent => self.vim_indent_lines(first, end - 1, false),
            Op::UpperCase | Op::LowerCase | Op::ToggleCase => {
                let last = end - 1;
                self.editor.selection = Some(crate::widgets::editor::EditorSelection {
                    anchor: (first, 0),
                    head: (last, self.vim_line_len(last)),
                });
                self.vim_transform_case_selection(op, (first, 0));
            }
        }
    }

    pub(super) fn vim_operate_motion(
        &mut self,
        op: crate::vim::Op,
        motion: crate::vim::Motion,
        count: usize,
    ) {
        use crate::vim::{Motion, Op};
        if let Motion::MarkLine(m) = motion {
            let Some((mark_row, _)) = self.vim_lookup_local_mark(m) else {
                self.status = format!("Mark '{m}' not set");
                self.end_vim_undo_groups();
                self.vim_extra.active_register = None;
                return;
            };
            let cur = self.editor.cursor_row;
            let (first, last) = if cur <= mark_row {
                (cur, mark_row)
            } else {
                (mark_row, cur)
            };
            self.vim_operate_lines(op, first, last + 1 - first);
            return;
        }
        if let Motion::MarkExact(m) = motion {
            let Some(mark_pos) = self.vim_lookup_local_mark(m) else {
                self.status = format!("Mark '{m}' not set");
                self.end_vim_undo_groups();
                self.vim_extra.active_register = None;
                return;
            };
            let start = (self.editor.cursor_row, self.editor.cursor_col);
            let (lo, hi) = if start <= mark_pos {
                (start, mark_pos)
            } else {
                (mark_pos, start)
            };
            if matches!(op, Op::Indent | Op::Dedent) {
                self.vim_operate_lines(op, lo.0, hi.0 + 1 - lo.0);
                return;
            }
            self.editor.selection = Some(crate::widgets::editor::EditorSelection {
                anchor: lo,
                head: hi,
            });
            self.vim_apply_operator_to_selection(op, lo);
            return;
        }
        if motion == Motion::MatchBracket {
            let start = (self.editor.cursor_row, self.editor.cursor_col);
            if !self.vim_jump_matching_bracket(false) {
                self.end_vim_undo_groups();
                self.vim_extra.active_register = None;
                return;
            }
            let end = (self.editor.cursor_row, self.editor.cursor_col);
            let (lo, hi) = if start <= end {
                (start, end)
            } else {
                (end, start)
            };
            if matches!(op, Op::Indent | Op::Dedent) {
                self.vim_operate_lines(op, lo.0, hi.0 + 1 - lo.0);
                return;
            }
            let len = self.vim_line_len(hi.0);
            let head = (hi.0, (hi.1 + 1).min(len));
            self.editor.selection =
                Some(crate::widgets::editor::EditorSelection { anchor: lo, head });
            self.vim_apply_operator_to_selection(op, lo);
            return;
        }
        if vim_motion_is_linewise(motion) {
            let (first, last) = self.vim_line_range_for_motion(motion, count);
            self.vim_operate_lines(op, first, last + 1 - first);
            return;
        }
        let start = (self.editor.cursor_row, self.editor.cursor_col);
        // `cw` on a word changes up to its end and keeps the blank after it
        // (Vim's `:help cw`, #934); on a blank it is `dw`'s span.
        let change_word = op == Op::Change
            && motion == Motion::WordForward
            && self.vim_class_at(start.0, start.1) != 0;
        if change_word {
            self.vim_change_word_end(count);
        } else {
            self.vim_apply_motion_inner(motion, count, true);
        }
        let end = (self.editor.cursor_row, self.editor.cursor_col);
        let (lo, hi) = if start <= end {
            (start, end)
        } else {
            (end, start)
        };
        if matches!(op, Op::Indent | Op::Dedent) {
            self.vim_operate_lines(op, lo.0, hi.0 + 1 - lo.0);
            return;
        }
        // Forward-inclusive motions (f/t/e/$) cover the grapheme cluster they land on.
        let head = if start <= end && (change_word || vim_motion_is_forward_inclusive(motion)) {
            (hi.0, self.editor.next_grapheme_col_at(hi.0, hi.1))
        } else {
            hi
        };
        self.editor.selection = Some(crate::widgets::editor::EditorSelection { anchor: lo, head });
        self.vim_apply_operator_to_selection(op, lo);
    }

    /// Delete / yank / change / indent / case-transform whatever the editor
    /// selection currently spans, leaving the cursor at `start` and entering
    /// Insert mode for a change.
    pub(super) fn vim_apply_operator_to_selection(
        &mut self,
        op: crate::vim::Op,
        start: (usize, usize),
    ) {
        use crate::vim::Op;
        // A motion can leave a symbol tab's lines (`db` at its first
        // column); the operator covers only the part inside them (#369).
        let start = self.clamp_to_symbol_clip(start);
        if let Some(sel) = self.editor.selection {
            self.editor.selection = Some(crate::widgets::editor::EditorSelection {
                anchor: self.clamp_to_symbol_clip(sel.anchor),
                head: self.clamp_to_symbol_clip(sel.head),
            });
        }
        if matches!(op, Op::Indent | Op::Dedent) {
            if let Some(sel) = self.editor.selection {
                let ((sr, _), (er, _)) = sel.normalised();
                self.vim_operate_lines(op, sr, er + 1 - sr);
            }
            return;
        }
        if matches!(op, Op::UpperCase | Op::LowerCase | Op::ToggleCase) {
            self.vim_transform_case_selection(op, start);
            return;
        }
        let text = self.editor.selection_text();
        self.vim_write_register(&text, op == Op::Yank);
        match op {
            Op::Yank => {
                self.editor.clear_selection();
                self.editor.cursor_row = start.0;
                self.editor.cursor_col = start.1;
                self.vim_clamp_normal_col();
            }
            Op::Delete => {
                self.editor.delete_selection();
                self.vim_clamp_normal_col();
            }
            Op::Change => {
                self.editor.delete_selection();
                self.vim.enter_insert_mode();
                self.status = String::from("-- INSERT --");
            }
            Op::Indent | Op::Dedent | Op::UpperCase | Op::LowerCase | Op::ToggleCase => {
                unreachable!()
            }
        }
    }

    /// `pos` pulled inside a symbol tab's lines: above them to the first
    /// line's start, below them to the last line's end. Unchanged on an
    /// ordinary tab.
    pub(super) fn clamp_to_symbol_clip(&self, pos: (usize, usize)) -> (usize, usize) {
        match self.editor.symbol_clip() {
            Some((first, _)) if pos.0 < first => (first, 0),
            Some((_, end)) if pos.0 >= end => (end - 1, self.vim_line_len(end - 1)),
            _ => pos,
        }
    }

    pub(super) fn vim_line_range_for_motion(
        &self,
        motion: crate::vim::Motion,
        count: usize,
    ) -> (usize, usize) {
        use crate::vim::Motion;
        let row = self.editor.cursor_row;
        let last = self.editor.lines.len().saturating_sub(1);
        let n = count.max(1);
        match motion {
            Motion::Down => (row, row.saturating_add(n).min(last)),
            Motion::Up => (row.saturating_sub(n), row),
            Motion::FileStart => (0, row),
            Motion::FileEnd => (row, last),
            Motion::GotoLine(line) => {
                let target = line.saturating_sub(1).min(last);
                if target >= row {
                    (row, target)
                } else {
                    (target, row)
                }
            }
            _ => (row, row),
        }
    }

    pub(super) fn vim_delete_chars(&mut self, count: usize) {
        let row = self.editor.cursor_row;
        let Some(line) = self.editor.lines.get(row) else {
            return;
        };
        let chars: Vec<char> = line.chars().collect();
        let col = self.editor.cursor_col;
        // Bounded by the clusters the line really has, so a huge count on a
        // short line does as much work as deleting to its end.
        let (end, _) = self
            .editor
            .next_grapheme_col_n_at(row, col, count.max(1), chars.len());
        if col < end {
            let deleted: String = chars[col..end].iter().collect();
            self.vim_write_register(&deleted, false);
            // The measured span goes in one edit: removing it a cluster at a
            // time re-segments what is left, so what goes could differ from
            // what was copied.
            self.editor.delete_forward_to(end);
        } else {
            self.vim_extra.active_register = None;
        }
        self.vim_clamp_normal_col();
    }

    pub(super) fn vim_enter_insert(&mut self, at: crate::vim::InsertAt) {
        use crate::vim::InsertAt;
        let row = self.editor.cursor_row;
        match at {
            InsertAt::Cursor => {}
            InsertAt::After => {
                self.editor.cursor_col = self
                    .editor
                    .next_grapheme_col_at(row, self.editor.cursor_col);
            }
            InsertAt::LineStart => self.editor.cursor_col = self.vim_first_non_blank(row),
            InsertAt::LineEnd => self.editor.cursor_col = self.vim_line_len(row),
            InsertAt::Below => self.editor.open_line_below(),
            InsertAt::Above => self.editor.open_line_above(),
        }
        self.status = String::from("-- INSERT --");
    }

    pub(super) fn vim_paste(&mut self, at: crate::vim::PasteAt, count: usize) {
        use crate::vim::PasteAt;
        let register = self.vim_extra.active_register;
        let text = match self.vim_read_register() {
            Ok(Some(t)) => t,
            Ok(None) => return,
            Err(msg) => {
                self.status = msg;
                return;
            }
        };
        let n = count.max(1);
        if n > 1 && text.len().saturating_mul(n) > crate::remote::MAX_COPY_PAYLOAD_BYTES {
            self.status = String::from("Vim paste count is too large");
            return;
        }
        if self.vim_register_is_block(register, &text) {
            self.editor.vim_put_block(&text, at == PasteAt::After, n);
        } else if text.ends_with('\n') {
            // Linewise paste: the yank ended on a newline, so it lands on
            // fresh lines rather than inside the current one.
            let mut block = text.repeat(n);
            block.pop();
            match at {
                PasteAt::After => {
                    self.editor.cursor_col = self.vim_line_len(self.editor.cursor_row);
                    self.editor.insert_str(&format!("\n{block}"));
                }
                PasteAt::Before => {
                    self.editor.cursor_col = 0;
                    self.editor.insert_str(&format!("{block}\n"));
                }
            }
        } else {
            let block = text.repeat(n);
            // After the whole cluster under the cursor, so `$p` on a line
            // ending in `e` + combining accent never splits the pair.
            if at == PasteAt::After {
                self.editor.cursor_col = self
                    .editor
                    .next_grapheme_col_at(self.editor.cursor_row, self.editor.cursor_col);
            }
            self.editor.insert_str(&block);
        }
        self.vim_clamp_normal_col();
        self.status = String::from("Pasted");
    }

    pub(super) fn vim_visual_operate(&mut self, op: crate::vim::Op) {
        use crate::vim::Op;
        self.vim_save_last_visual();
        let Some(sel) = self.editor.selection else {
            self.vim_visual_line = false;
            self.vim_extra.active_register = None;
            return;
        };
        if self.vim_visual_line || matches!(op, Op::Indent | Op::Dedent) {
            let ((sr, _), (er, _)) = sel.normalised();
            self.vim_operate_lines(op, sr, er + 1 - sr);
            self.vim_visual_line = false;
            return;
        }
        // Charwise visual selection is already maintained inclusively by
        // `vim_sync_visual_selection`, so operate directly on its span (#1041).
        let ((sr, sc), (er, ec)) = sel.normalised();
        self.editor.selection = Some(crate::widgets::editor::EditorSelection {
            anchor: (sr, sc),
            head: (er, ec),
        });
        self.vim_apply_operator_to_selection(op, (sr, sc));
        self.vim_visual_line = false;
        if !matches!(op, Op::Change) {
            self.status.clear();
        }
    }

    pub(super) fn vim_run_ex(&mut self, cmd: &str) {
        self.vim_run_ex_extended(cmd);
    }

    pub(super) fn vim_search(
        &mut self,
        dir: crate::vim::SearchDir,
        term: &str,
        count: usize,
        op: Option<crate::vim::Op>,
    ) {
        let compiled = match crate::vim::compile_vim_search(term) {
            Ok(c) => c,
            Err(_) => {
                self.editor.active_search_match = None;
                self.editor
                    .set_search_highlight(None, crate::search::SearchOpts::default());
                self.status = format!("Invalid pattern: {term}");
                return;
            }
        };
        let opts = crate::search::SearchOpts {
            case_sensitive: compiled.case_sensitive,
            whole_word: false,
            use_regex: true,
            preserve_case: false,
        };
        self.editor
            .set_search_highlight(Some(compiled.regex_source), opts);
        let start = (self.editor.cursor_row, self.editor.cursor_col);
        match crate::vim::find_vim_match(&self.editor.lines, &compiled.regex, dir, start, count) {
            Some((row, col, match_len)) => {
                if let Some(op) = op {
                    if (row, col) != start {
                        let (lo, hi) = if start < (row, col) {
                            (start, (row, col))
                        } else {
                            ((row, col), start)
                        };
                        self.vim_operate_exclusive(op, lo, hi);
                    }
                    self.editor.active_search_match = None;
                    return;
                }
                self.vim_record_jump();
                self.editor.cursor_row = row;
                self.editor.cursor_col = col;
                self.editor.ensure_cursor_col_visible();
                // In Visual mode the search is a motion: the selection
                // reaches the match, so `v/bar<Enter>d` deletes through it.
                self.vim_sync_visual_selection();
                // Record the hit the cursor jumped to so the renderer paints it
                // in the distinct active colour (orange) while the remaining
                // matches keep the regular yellow.
                self.editor.active_search_match = Some((row, col, match_len));
                self.status = match dir {
                    crate::vim::SearchDir::Forward => format!("/{term}"),
                    crate::vim::SearchDir::Backward => format!("?{term}"),
                };
            }
            None => {
                self.editor.active_search_match = None;
                self.status = format!("Pattern not found: {term}");
            }
        }
    }

    /// Apply `op` over `lo..hi`, the span of an exclusive charwise motion
    /// (`d/foo`), with Vim's rule for one that ends in column 1 of a later
    /// line (`:help exclusive-linewise`): the span stops at the end of the
    /// line before, keeping its line break, and when it starts at or before
    /// the first non-blank it covers those whole lines instead. A change is
    /// one undo step with the text typed after it, as `cw` is (#934).
    fn vim_operate_exclusive(
        &mut self,
        op: crate::vim::Op,
        lo: (usize, usize),
        mut hi: (usize, usize),
    ) {
        if op == crate::vim::Op::Change {
            self.editor.begin_undo_group();
        }
        if hi.1 == 0 && hi.0 > lo.0 {
            if lo.1 <= self.vim_first_non_blank(lo.0) {
                self.vim_operate_lines(op, lo.0, hi.0 - lo.0);
                return;
            }
            hi = (hi.0 - 1, self.vim_line_len(hi.0 - 1));
        }
        self.editor.selection = Some(crate::widgets::editor::EditorSelection {
            anchor: lo,
            head: hi,
        });
        self.vim_apply_operator_to_selection(op, lo);
    }

    pub(super) fn vim_sync_visual_selection(&mut self) {
        if self.vim.mode() == crate::vim::VimMode::VisualBlock {
            // A new untitled tab has no row at all to select.
            if self.editor.lines.is_empty() {
                self.editor.lines.push(String::new());
            }
            if let Some(anchor) = self.vim.visual_anchor() {
                let anchor = self.vim_endpoint(anchor);
                self.vim_extra.block_anchor = Some(anchor);
                let head = self.vim_endpoint((self.editor.cursor_row, self.editor.cursor_col));
                self.editor.cursor_row = head.0;
                self.editor.cursor_col = head.1;
                self.editor.collapse_carets();
                for row in self.editor.vim_block_rows(anchor, head) {
                    if row.head.0 == head.0 {
                        self.editor.selection = Some(row);
                    } else {
                        self.editor.carets.push(row);
                    }
                }
            }
            return;
        }
        if !matches!(
            self.vim.mode(),
            crate::vim::VimMode::Visual | crate::vim::VimMode::VisualLine
        ) {
            return;
        }
        self.vim_clear_block();
        if let Some(anchor) = self.vim.visual_anchor() {
            let anchor = self.vim_endpoint(anchor);
            let cursor = (self.editor.cursor_row, self.editor.cursor_col);
            let sel = if self.vim_visual_line {
                let lo = anchor.0.min(cursor.0);
                let hi = anchor.0.max(cursor.0);
                crate::widgets::editor::EditorSelection {
                    anchor: (lo, 0),
                    head: (hi, self.vim_line_len(hi)),
                }
            } else if cursor >= anchor {
                // Vim charwise Visual mode is inclusive of the grapheme under
                // the cursor, so highlight through its end while keeping the
                // cursor on the grapheme's start (#1041).
                crate::widgets::editor::EditorSelection {
                    anchor,
                    head: (
                        cursor.0,
                        self.editor.next_grapheme_col_at(cursor.0, cursor.1),
                    ),
                }
            } else {
                crate::widgets::editor::EditorSelection {
                    anchor: (
                        anchor.0,
                        self.editor.next_grapheme_col_at(anchor.0, anchor.1),
                    ),
                    head: cursor,
                }
            };
            self.editor.selection = Some(sel);
        }
    }

    /// Remember where a pending command, selection or Insert change started
    /// so moving to a different editor cannot complete it there.
    pub(super) fn vim_command_editor(&self) -> Option<VimCommandEditor> {
        (self.vim.enabled
            && (self.vim.has_half_typed_command()
                || self.vim.visual_anchor().is_some()
                || self.vim_extra.block_insert
                || self.vim_extra.repeat.inserting()))
        .then(|| VimCommandEditor {
            group: self.editor_group_identity(),
            tab: self.editor.active_index(),
            path: self.editor.path.clone(),
            untitled: self.editor.untitled,
        })
    }

    /// Cancel the half-typed Vim command when the key or click that just ran
    /// took the active editor away from `typed_in`, the one it was typed in
    /// (#1043): another tab, a closed tab or another split. Vim's command
    /// line keeps every key, so it never sees this; here the shortcuts that
    /// switch tabs run ahead of it, and `d/foo` finished after one deleted
    /// from a buffer it was never typed in.
    pub(super) fn cancel_vim_command_left_behind(&mut self, typed_in: Option<VimCommandEditor>) {
        let Some(typed_in) = typed_in else {
            return;
        };
        if self.vim_command_editor().is_some_and(|now| now != typed_in) {
            self.vim_extra.repeat.cancel_input();
            if self.vim.visual_anchor().is_some() || self.vim_extra.block_insert {
                // A box is drawn using extra selections. Clear them in the
                // original tab before another visit can type at every caret.
                for group in self.editor_layout.all_groups_mut(&mut self.editor) {
                    if let Some(ed) = group.editors.get_mut(typed_in.tab)
                        && ed.path == typed_in.path
                        && ed.untitled == typed_in.untitled
                    {
                        ed.clear_selection();
                        ed.collapse_carets();
                    }
                }
                self.vim_extra.block_anchor = None;
                self.vim_extra.block_insert = false;
                self.vim_visual_line = false;
                self.vim.reset_to_normal();
            } else {
                self.vim.cancel_half_typed_command();
            }
        }
    }
}

/// Where a half-typed Vim command was typed: the focused editor group, its
/// active tab and that tab's file.
#[derive(PartialEq, Eq)]
pub(super) struct VimCommandEditor {
    group: (usize, usize),
    tab: usize,
    path: Option<std::path::PathBuf>,
    untitled: Option<usize>,
}

impl App {
    /// Copy the terminal pane's current selection to the user's clipboard.
    /// Selection stays visible so the user can verify what was copied.
    ///
    /// A copy that finds NOTHING now says so (#538). Inside a program that has
    /// ASKED for mouse tracking — Claude Code and most full-screen TUIs, but
    /// not a program that never requested it — a plain drag is the child's
    /// gesture and croft deliberately holds no selection of its own (#474), so
    /// the old silent return left the user pressing copy with nothing
    /// happening and no way to learn that Shift+drag selects there. The hint
    /// is keyed on `mouse_reporting`, so a pane whose child is not tracking is
    /// told to drag, which is what works there.
    pub(super) fn copy_terminal_selection(&mut self) {
        if !self.terminal().selection().is_some_and(|s| s.has_area()) {
            self.status = String::from(if self.terminal().mouse_reporting() {
                "Nothing selected: Shift+drag selects inside a program that tracks the mouse"
            } else {
                "Nothing selected: drag to select first"
            });
            return;
        }
        let text = self.terminal_text_for_copy(self.terminal().selection_text());
        if text.is_empty() {
            // A real selection, but over blank cells: saying "nothing
            // selected" here would describe the wrong thing to fix.
            self.status = String::from("Selection has no text to copy");
            return;
        }
        self.deliver_copied_text(&text);
    }

    /// Put copied text where the user can actually paste it.
    ///
    /// "The clipboard" is not always this machine's. On a relay session croft
    /// runs on a remote box while the user types at another machine, and it is
    /// THAT clipboard a paste comes from — so the text goes home over the drop
    /// relay, the same road `request_remote_clipboard` uses to fetch it for a
    /// paste, travelled in the other direction (#538). Writing the remote
    /// box's clipboard instead put the text somewhere nothing could reach, and
    /// an SSH session usually has no clipboard tool to write to at all.
    ///
    /// Everywhere else it is this machine's clipboard, with the OSC 52
    /// fallback [`Self::copy_where_pasted`] keeps for a host terminal that
    /// honours it. That fallback is reported HONESTLY: whether the sequence is
    /// acted on is the host terminal's choice, not something croft can see, so
    /// claiming a copy landed would be a claim croft cannot make.
    pub(super) fn deliver_copied_text(&mut self, text: &str) {
        let n = text.chars().count();
        self.status = self.copy_where_pasted(text).status(&format!("{n} chars"));
    }

    /// The copy `deliver_copied_text` makes, without the status line, for a
    /// caller that words its own. Every copy croft makes goes this way, so a
    /// copy command cannot skip the relay by mistake: terminal copies did
    /// (#1667), and so did the editor's, vim's, Copy Path, Copy Commit Hash
    /// and the rest (#2070), all writing the remote box's clipboard on a
    /// relay session, where pasting at home found the old text.
    ///
    /// Off a relay session, the order of attempts:
    ///   1. **This machine's clipboard** — `clipboard::write_string` posts
    ///      directly to `NSPasteboard.generalPasteboard` on macOS (with
    ///      `pbcopy` as a fall-back inside the same helper), the only path
    ///      that survives every iTerm2 configuration seen in the wild. OSC 52
    ///      is, empirically, silently dropped by iTerm2 in some setups even
    ///      with `AllowClipboardAccess` enabled, and writing escape bytes to
    ///      the alt-screen stdout always risks racing the next frame.
    ///   2. **OSC 52** — only if that write failed (a Linux box with no
    ///      clipboard tool, where the only hand-shake with the user's own
    ///      terminal is escape bytes through the SSH PTY). Best-effort, and
    ///      the landing says so.
    ///
    /// On a relay session the local machine's clipboard comes first, over
    /// the relay. When it has no clipboard to write (a Linux box with no
    /// clipboard tool), its pump says so and `drain_relay_copies` sends the
    /// OSC 52 sequence from here instead, which the user's terminal gets
    /// over the SSH session as it did before the copy went home.
    pub(super) fn copy_where_pasted(&mut self, text: &str) -> CopyLanding {
        crate::clipboard::remember_copy(text);
        if self.session.is_relay_session()
            && let Some(request_id) = self.push_clipboard_via_relay(text)
        {
            self.pending_relay_copies.push(PendingRelayCopy {
                request_id,
                text: text.to_owned(),
                started_at: std::time::Instant::now(),
            });
            CopyLanding::Local
        } else if crate::clipboard::write_string(text) {
            CopyLanding::Clipboard
        } else {
            crate::clipboard::send_osc52(text);
            CopyLanding::Osc52
        }
    }

    /// Follow up the relay copies whose answer is due. The pump answers only
    /// a copy it could not put on the local clipboard, with `.err` in the
    /// request's inbox directory; that copy goes by OSC 52 instead, the
    /// fallback a copy off a relay session gets. Silence means it landed,
    /// so a copy with no answer by [`RELAY_COPY_ANSWER_WAIT`] is let go:
    /// that also covers a local croft too old to answer at all.
    pub fn drain_relay_copies(&mut self) -> bool {
        if self.pending_relay_copies.is_empty() {
            return false;
        }
        let Some(inbox) = self.relay_inbox_path() else {
            self.pending_relay_copies.clear();
            return false;
        };
        let mut changed = false;
        for copy in std::mem::take(&mut self.pending_relay_copies) {
            let request_dir = inbox.join(&copy.request_id);
            if request_dir.join(".err").exists() {
                let _ = std::fs::remove_dir_all(&request_dir);
                crate::clipboard::send_osc52(&copy.text);
                let n = copy.text.chars().count();
                self.status = format!(
                    "The local machine has no clipboard to write: sent {n} chars via OSC 52 (the host terminal decides)"
                );
                changed = true;
            } else if copy.started_at.elapsed() < RELAY_COPY_ANSWER_WAIT {
                self.pending_relay_copies.push(copy);
            }
        }
        changed
    }

    /// Push copied text to the LOCAL machine's clipboard over the drop relay.
    /// Returns the request's id when it was queued.
    ///
    /// The payload goes in a file in the relay INBOX rather than into the
    /// request line: a request is one TAB-SEPARATED LINE, while copied text
    /// carries newlines and tabs of its own and can be megabytes of
    /// scrollback. The line names only the request id — the pump derives
    /// `<inbox>/<id>.txt` from the inbox it already owns, so no path from
    /// this side is ever handed to a remote shell.
    ///
    /// An oversized copy is REFUSED here rather than truncated there. The pump
    /// caps what it will read into the local machine's memory and drops
    /// anything past it, and a selection that pastes back half-formed is worse
    /// than falling through to the ordinary clipboard route and saying so.
    pub(super) fn push_clipboard_via_relay(&mut self, text: &str) -> Option<String> {
        if text.len() > crate::remote::MAX_COPY_PAYLOAD_BYTES {
            return None;
        }
        let (Some(log_path), Some(inbox)) = (self.relay_log_path(), self.relay_inbox_path()) else {
            return None;
        };
        self.ensure_relay_dir();
        let request_id = Self::relay_request_id("copy");
        if std::fs::write(inbox.join(format!("{request_id}.txt")), text).is_err() {
            return None;
        }
        append_to_relay_log(&log_path, &format!("copy\t{request_id}\n"))
            .is_ok()
            .then_some(request_id)
    }

    /// Paste the host clipboard into the terminal: the chord (Cmd+V /
    /// Ctrl+Shift+V) and the pane menu's "Paste" both land here, so
    /// bracketed paste, broadcast fan-out and the remote-clipboard fallback
    /// behave identically whichever one the user reached for.
    ///
    /// The messages name the ACTION rather than the chord: the menu route has
    /// no Cmd+V in it, and a status line quoting a key the user never pressed
    /// reads as a bug report about the wrong thing.
    pub(super) fn paste_clipboard_into_terminal(&mut self) {
        if self.session.is_relay_session() {
            self.request_remote_clipboard();
            return;
        }
        // Without a relay, read the host clipboard and fall back to what croft
        // last copied, as for any other paste inside croft (#933).
        match (self.clipboard_reader)().or_else(crate::clipboard::last_copy) {
            Some(text) if !text.is_empty() => {
                self.paste_terminal_input(text.as_bytes());
            }
            Some(_) => {
                self.status = String::from("Paste: clipboard is empty");
            }
            None => {
                self.status =
                    String::from("Paste: clipboard read failed (no pbpaste / NSPasteboard)");
            }
        }
    }

    pub(super) fn copy_editor_selection(&mut self) {
        // The rendered preview hides the source buffer, so its selection
        // is the only one the user can see (#215).
        if let Some(md) = self.editor.markdown_preview.as_ref() {
            let text = md
                .notebook_editing
                .as_ref()
                .and_then(|ed| ed.selection_text())
                .unwrap_or_else(|| md.selection_text());
            if !text.is_empty() {
                self.deliver_copied_text(&text);
            }
            return;
        }
        // A rendered log likewise hides its own text behind a stub buffer,
        // and the return is unconditional: falling through when there is no
        // selection would run the editor's copy over that stub and put its
        // placeholder content on the clipboard, which is worse than copying
        // nothing.
        if self.editor.log.is_some() {
            self.copy_log_selection();
            return;
        }
        if let Some(diff) = self.editor.diff.as_ref() {
            if let Some(text) = diff.selection_text()
                && !text.is_empty()
            {
                self.deliver_copied_text(&text);
            }
            return;
        }
        let Some(sel) = self.editor.selection else {
            return;
        };
        if !sel.has_area() {
            return;
        }
        let text = self.editor.selection_text();
        if text.is_empty() {
            return;
        }
        self.deliver_copied_text(&text);
    }

    /// Whether the active editor view shows a selection for Copy to take,
    /// read as [`Self::copy_editor_selection`] reads it: a rendered preview's
    /// or log's own selection, a diff's, else the buffer's in a text view.
    pub(super) fn editor_view_has_selection(&self) -> bool {
        if let Some(md) = self.editor.markdown_preview.as_ref() {
            return md
                .notebook_editing
                .as_ref()
                .is_some_and(|ed| ed.normalized_selection().is_some())
                || !md.selection_text().is_empty();
        }
        if let Some(log) = self.editor.log.as_ref() {
            return log.has_selection();
        }
        if let Some(diff) = self.editor.diff.as_ref() {
            return diff.selection_text().is_some_and(|t| !t.is_empty());
        }
        self.editor_is_text() && self.editor.selection.is_some_and(|s| s.has_area())
    }

    pub(super) fn cut_editor_selection(&mut self) {
        if self.editor_blocked_by_history() || self.editor_blocked_by_collab() {
            return;
        }
        if let Some(md) = self.editor.markdown_preview.as_mut()
            && md.notebook
        {
            if let Some(text) = md
                .notebook_editing
                .as_mut()
                .and_then(|ed| ed.cut_selection())
            {
                self.deliver_copied_text(&text);
                self.editor.refresh_notebook_edit();
            }
            return;
        }
        let Some(sel) = self.editor.selection else {
            return;
        };
        if !sel.has_area() {
            return;
        }
        let text = self.editor.selection_text();
        if text.is_empty() {
            self.editor.clear_selection();
            return;
        }
        let n = text.chars().count();
        let landing = self.copy_where_pasted(&text);
        self.editor.delete_selection();
        self.status = match landing {
            CopyLanding::Clipboard => format!("Cut {n} chars to clipboard"),
            _ => format!("Cut {n} chars{}", landing.note()),
        };
    }

    pub(super) fn paste_clipboard_into_search(&mut self, text: Option<&str>) {
        let Some(s) = text else {
            self.status = String::from("Cmd+V: clipboard read failed");
            return;
        };
        if s.is_empty() {
            self.status = String::from("Cmd+V: clipboard is empty");
            return;
        }
        self.paste_str_into_search(s);
        self.status = format!(
            "Cmd+V: pasted into {} field",
            search_field_name(self.search.field)
        );
    }

    /// Paste `s` at the caret of the focused Search field, whichever it is,
    /// for the clipboard key and the bracketed-paste event alike.
    pub(super) fn paste_str_into_search(&mut self, s: &str) {
        self.search.insert_str(s);
        // Replace text doesn't change which files match, so only re-run the
        // scan when the paste landed in a search-affecting field.
        if self.search.field != crate::widgets::search::SearchField::Replace {
            self.submit_search_query();
        }
    }

    fn paste_notebook_source(&mut self, s: &str) -> bool {
        if let Some(ed) = self
            .editor
            .markdown_preview
            .as_mut()
            .and_then(|md| md.notebook_editing.as_mut())
        {
            ed.insert_str(s);
            self.editor.refresh_notebook_edit();
            self.status = format!("Pasted {} chars", s.chars().count());
            true
        } else {
            self.status = String::from("Press Enter to edit a notebook cell before pasting");
            false
        }
    }

    pub(super) fn paste_clipboard_into_editor(&mut self, text: Option<&str>) {
        if self.editor_blocked_by_history() || self.editor_blocked_by_collab() {
            return;
        }
        if self.is_notebook_view()
            && let Some(s) = text
        {
            self.paste_notebook_source(s);
            return;
        }
        let Some(s) = text else {
            self.status = String::from("Cmd+V: clipboard read failed");
            return;
        };
        if s.is_empty() {
            self.status = String::from("Cmd+V: clipboard is empty");
            return;
        }
        self.editor.paste_str(s, self.paste_reindent);
        self.status = format!("Pasted {} chars", s.chars().count());
    }

    /// What a paste inside croft inserts: the host clipboard, or what croft
    /// itself last copied when the host clipboard can't be read (#933), as
    /// on a Linux host with no clipboard tool, where copies go out only by
    /// OSC 52.
    ///
    /// On a relay session croft's last copy comes FIRST. Every copy there
    /// goes home to the clipboard of the machine the user types at and
    /// leaves this box's alone (#2070), so this box's clipboard holds
    /// nothing copied in croft: reading it first made a Cut then Paste, or
    /// vim's `d` then `p`, put back whatever was on it before.
    pub(super) fn clipboard_text(&self) -> Option<String> {
        if self.session.is_relay_session() {
            return crate::clipboard::last_copy().or_else(self.clipboard_reader);
        }
        (self.clipboard_reader)().or_else(crate::clipboard::last_copy)
    }

    /// A terminal paste. While a macro records, a paste into the editor is a
    /// step of it, on the same terms `handle_key` records a key: not while
    /// replaying, and only when the editor had focus before and after and
    /// the text went into it (#1464). Before, the replay silently left the pasted text out.
    #[cold]
    #[inline(never)]
    pub(super) fn handle_paste(&mut self, s: &str) {
        if self.shortcut_capture.take().is_some() {
            self.status = String::from("Shortcut unchanged");
            return;
        }
        let _turn = crate::proc::UiTurn::enter();
        if self.screencast.is_on() {
            self.screencast.pasted(std::time::Instant::now());
        }
        let capture =
            self.macro_recording.is_some() && !self.macro_replaying && self.focus == Pane::Editor;
        let before = self.vim_insert_snapshot();
        let into_editor = self.handle_paste_inner(s);
        if let Some(before) = before
            && into_editor
        {
            self.vim_record_unseen_edit(None, before);
        }
        self.vim_follow_edits();
        #[cfg(test)]
        self.assert_one_view_per_tab();
        if self.macro_recording.is_none() || self.macro_replaying {
            return;
        }
        // A paste the palette, a prompt or the find bar took never reached
        // the document, so replaying it there would insert stray text.
        if capture && into_editor && self.focus == Pane::Editor {
            if let Some(rec) = self.macro_recording.as_mut() {
                rec.recorded.push_paste(s);
            }
        } else if !s.is_empty() {
            // Logged as skipped keys are, by size only: a paste into a
            // terminal can be a password.
            crate::output::push(
                "Macros",
                crate::output::OutputLevel::Info,
                &format!(
                    "skipped a paste of {} chars: recording captures the editor pane only",
                    s.chars().count()
                ),
            );
        }
    }

    /// Route a paste to whatever owns it; true only when it went into the
    /// editor's text, the one place a recording macro can replay it.
    pub(super) fn handle_paste_inner(&mut self, s: &str) -> bool {
        // Pop-ups own a paste entirely while open: it lands in the pop-up's
        // own field, never in the editor, tree or terminal behind it. Without
        // this, hitting Cmd+V right after Cmd+P pastes into whatever pane was
        // last focused instead of into the finder query, which makes the
        // "open + paste a filename" path that the VS Code Quick Open is meant
        // to support unusable.
        if self.paste_into_popup(s) {
            return false;
        }
        if self.web_preview_focused() && self.editor_find.is_none() {
            self.web_preview_paste(s);
            return false;
        }
        // A Debug Console paste is input for the adapter, even when it
        // happens to look like a path. Enter is still required to run it.
        if self.focus == Pane::Tree
            && self.sidebar_view == SidebarView::RunDebug
            && self.run_debug.debug_active
        {
            self.run_debug.insert_repl(s);
            return false;
        }
        // A focused comment-box reply field owns the paste while the editor
        // is focused: it is an input line, and the text must not reach the
        // buffer behind it.
        if self.focus == Pane::Editor && self.editor.comment_focus.is_some() {
            self.comment_reply_insert(s);
            return false;
        }
        // The in-file find bar is a pane-scoped widget, not a modal: it only
        // owns the paste while the editor itself is focused. Without the focus
        // guard, an open find bar would swallow a paste meant for the terminal
        // (or tree) the user has since clicked into — the keystroke path is
        // already focus-gated via `match self.focus`, so paste must match it.
        if self.focus == Pane::Editor && self.editor_find.is_some() {
            // Pasted at the caret (#1729), like typing: the bar is an input
            // line, and a middle-of-query paste must not jump to the end.
            let text = s.to_string();
            self.editor_find_edit_at_caret(|t, c| {
                crate::widgets::editor_find::insert_at(t, c, &text)
            });
            return false;
        }
        // Finder drag-and-drop into croft arrives via the host terminal as
        // a bracketed paste containing absolute filesystem path(s). The
        // drop in iTerm2 does NOT shift mouse focus, so we cannot require
        // `self.focus == Pane::Tree` for the gesture: the user can have
        // last clicked into the editor or the embedded terminal and still
        // expect the drop on the sidebar to import.
        //
        //   * Remote view: any path-shaped paste is an scp upload. There
        //     is no other reasonable thing the user could want, since the
        //     visible UI is a host list.
        //   * Explorer view: a path-shaped paste is an import only when
        //     focus is on the tree, otherwise we keep the current
        //     behaviour (typing a path string into the focused editor or
        //     terminal command line) because that is a legitimate use.
        // iTerm2's inline-image drag artefact ALWAYS short-circuits the
        // paste pipeline: a stray click-and-microdrag on an OSC-1337 cell
        // (activity-bar icon, welcome wordmark, no-repo / run-debug / SSH
        // hero) makes iTerm2 write the decoded PNG to $TMPDIR/iTerm2.<rand>.png
        // and re-inject the path as a bracketed paste. parse_dropped_paths
        // already filters those paths out of the import list, but without
        // an early-return here the fallthrough would still paste the raw
        // path string into the editor body (the user reported this as
        // "Pasted 67 chars" appearing in a freshly-opened CLAUDE.local.md
        // tab while they were trying to resize the sidebar near the
        // Explorer icon). Detect the artefact at the payload level and
        // silently drop the entire paste — no text, no import, no status.
        if parsed_drop_tokens(s)
            .iter()
            .any(|p| p.is_absolute() && is_iterm2_inline_image_drop(p))
        {
            return false;
        }
        let dropped = parse_dropped_paths(s);
        if !dropped.is_empty() {
            match self.sidebar_view {
                SidebarView::Remote if self.focus == Pane::Tree => {
                    self.import_paths_into_remote(&dropped);
                    return false;
                }
                SidebarView::Explorer if self.focus == Pane::Tree => {
                    self.import_paths_into_explorer(&dropped);
                    return false;
                }
                _ => {}
            }
        }
        // Remote-launched croft case: the path the user dragged from
        // their local Finder doesn't exist on this remote box, so the
        // strict parser above returned nothing. If the drop-relay env
        // is plumbed (set by the local-croft parent over the SSH
        // session) and the paste shape is path-like, request a reverse
        // pull through the relay.
        //
        // Two triggers gate the relay pull. Tree focus is the explicit one,
        // matching the strict branch above. The second, `is_pure_path_payload`,
        // recovers a genuine Finder drag: a drop arrives as a bracketed paste
        // and does NOT move keyboard focus to the tree, so a focus-only gate
        // silently dropped every drag where the user had last clicked the
        // terminal or editor. A real drop is nothing but absolute-path tokens,
        // whereas the text pastes the focus guard protects — a shell command or
        // code snippet that merely contains a `/...` token — always carry a
        // non-path token, so they still fall through to a normal paste rather
        // than being hijacked into a relay pull with no local file to fetch
        // (the regression seen on remote sessions opened from Termux).
        if self.drop_relay_active()
            && self.sidebar_view == SidebarView::Explorer
            && (self.focus == Pane::Tree || is_pure_path_payload(s))
        {
            let foreign = parse_foreign_dropped_paths(s);
            if !foreign.is_empty() {
                self.request_remote_pulls(&foreign);
                return false;
            }
        }
        if self.sidebar_view == SidebarView::Search && self.focus == Pane::Tree {
            self.paste_str_into_search(s);
            self.status = format!("Pasted {} chars", s.chars().count());
            return false;
        }
        // Source Control commit message box: bracketed paste must
        // populate it the same way Cmd+V via the key path does
        // (`handle_source_control_key` -> `source_control.insert_str`).
        // Without this branch, in the production setup where iTerm2
        // emits Cmd+V as a bracketed paste rather than a key event,
        // the payload silently vanishes when the user has the SC
        // sidebar focused.
        if self.sidebar_view == SidebarView::SourceControl
            && self.focus != Pane::Editor
            && self.focus != Pane::Terminal
        {
            self.source_control.insert_str(s);
            self.status = format!("Pasted {} chars", s.chars().count());
            return false;
        }
        match self.focus {
            Pane::Editor if self.is_notebook_view() => return self.paste_notebook_source(s),
            Pane::Editor => {
                if self.editor.diff.is_some() {
                    self.paste_diff_text(s);
                    return false;
                }
                self.editor.paste_str(s, self.paste_reindent);
                self.status = format!("Pasted {} chars", s.chars().count());
                return true;
            }
            Pane::Terminal => {
                if self.terminal_find.is_some() {
                    // At the caret, like the clipboard key (#1729).
                    self.terminal_find_edit_at_caret(|t, at| {
                        crate::widgets::line_edit::insert_at(t, at, s)
                    });
                } else {
                    self.paste_terminal_input(s.as_bytes());
                }
            }
            Pane::Tree => {}
        }
        false
    }

    /// Ask the local-croft drop pump to fetch the user's macOS clipboard
    /// and stage it on this remote box. The drained pull resolves to a
    /// `paste_input` call on the embedded terminal — see `drain_remote_pulls`.
    pub(super) fn request_remote_clipboard(&mut self) {
        let Some(log_path) = self.relay_log_path() else {
            self.status = String::from("Cmd+V: drop relay vanished");
            return;
        };
        self.ensure_relay_dir();
        let request_id = Self::relay_request_id("clip");
        let mut line = String::from("clipboard\t");
        line.push_str(&request_id);
        line.push('\n');
        let terminal_uid = self.terminals.get(self.active_terminal).map(|t| t.uid());
        match append_to_relay_log(&log_path, &line) {
            Ok(()) => {
                self.pending_remote_pulls.push(PendingRemotePull {
                    request_id,
                    src_display: String::from("clipboard"),
                    basename: String::from("clipboard.txt"),
                    dest_dir: PathBuf::new(),
                    started_at: std::time::Instant::now(),
                    kind: RemotePullKind::Clipboard { terminal_uid },
                    open_after_forward: None,
                    remote_ipv6: false,
                });
                self.status = String::from("Cmd+V: fetching local Mac clipboard via croft relay");
            }
            Err(e) => {
                self.status = format!("Cmd+V: relay write failed: {e}");
            }
        }
    }

    /// Capture one key into the live recording. Recording control keys are
    /// excluded by the callers that own them (vim's `q`, the palette
    /// commands), so a macro can never contain the gesture that ends it.
    pub(super) fn record_macro_key(&mut self, key: crossterm::event::KeyEvent) {
        if let Some(rec) = self.macro_recording.as_mut() {
            rec.recorded.push_key(key);
        }
    }

    /// Hold back a recorded key that opened or went into the Command Palette
    /// (#952) until the palette closes: it then joins the macro with the rest
    /// of that palette session, so a palette command replays whole. The
    /// session that runs Macro: Start/Stop Recording never gets here with
    /// its Enter, because stopping drops the recording and what it held.
    /// One the palette was opened for without a key (a click) is dropped:
    /// replayed without the chord, its query would be typed into the file.
    /// So is one whose command took focus out of the editor, such as
    /// Terminal: Focus Terminal: the click that brings it back is not
    /// recorded, so a replay would type the keys after it into the shell.
    pub(super) fn hold_palette_macro_key(
        &mut self,
        key: crossterm::event::KeyEvent,
        palette_before: bool,
    ) {
        let open_now = self.command_palette.is_some();
        let in_editor = self.focus == Pane::Editor;
        let Some(rec) = self.macro_recording.as_mut() else {
            return;
        };
        if !palette_before {
            // The key that opened the palette starts a session that
            // replays; whatever an earlier one held was never closed by a
            // key, so it has nothing to replay.
            rec.palette_keys.clear();
            rec.palette_keys.push(key);
        } else if !rec.palette_keys.is_empty() {
            rec.palette_keys.push(key);
        } else {
            crate::output::push(
                "Macros",
                crate::output::OutputLevel::Info,
                &format!("skipped {key:?}: the palette was not opened from the keyboard"),
            );
        }
        if open_now {
            return;
        }
        let held = std::mem::take(&mut rec.palette_keys);
        if in_editor {
            for k in held {
                rec.recorded.push_key(k);
            }
        } else if !held.is_empty() {
            crate::output::push(
                "Macros",
                crate::output::OutputLevel::Info,
                "skipped a palette command that left the editor: recording captures the editor pane only",
            );
        }
    }

    /// Drop what a palette session held for the macro once the palette has
    /// closed without a key, as a click outside it or on a row does (#952):
    /// a session that is never closed from the keyboard has nothing that
    /// replays, and a later session must not pick its keys up.
    pub(super) fn drop_unkeyed_palette_macro_keys(&mut self) {
        if self.command_palette.is_none()
            && let Some(rec) = self.macro_recording.as_mut()
        {
            rec.palette_keys.clear();
        }
    }

    /// Start recording into `register` (vim `q{a-z}`) or into the unnamed
    /// last-recording slot (the palette command). Starting while already
    /// recording stops instead, so one gesture toggles.
    pub(super) fn start_macro_recording(&mut self, register: Option<char>) {
        if self.macro_recording.is_some() {
            self.stop_macro_recording();
            return;
        }
        self.macro_recording = Some(crate::macros::Recording {
            register,
            recorded: crate::macros::Macro::default(),
            palette_keys: Vec::new(),
        });
        // One source of truth: vim's `q` branches on this, and a copy the
        // machine kept for itself drifted whenever the palette was used.
        self.vim.set_recording(true);
        self.status = match register {
            Some(r) => format!("Recording macro into @{r}"),
            None => String::from("Recording macro"),
        };
    }

    /// Finish the live recording: it becomes the last macro either way, and
    /// a named register is also persisted. An empty recording is discarded
    /// rather than replacing a useful macro with a no-op.
    pub(super) fn stop_macro_recording(&mut self) {
        let Some(rec) = self.macro_recording.take() else {
            return;
        };
        self.vim.set_recording(false);
        if rec.recorded.is_empty() {
            self.status = String::from("Macro discarded (nothing recorded)");
            return;
        }
        let len = rec.recorded.len();
        if let Some(r) = rec.register {
            let name = r.to_string();
            self.macro_registers
                .insert(name.clone(), rec.recorded.clone());
            if let Err(e) =
                crate::macros::save_register(&self.macros_path, &name, rec.recorded.clone())
            {
                crate::output::push("Macros", crate::output::OutputLevel::Warn, &e);
            }
            // Written by croft itself: nothing for the config watch to reload.
            self.config_watch.note(&self.macros_path.clone());
            self.status = format!("Recorded {len} keys into @{r}");
        } else {
            self.status = format!("Recorded {len} keys");
        }
        self.macro_last = Some(rec.recorded);
    }

    /// Replay `mac` `count` times by feeding its keys back through
    /// `handle_key`. Guarded three ways: a re-entrancy flag (a macro cannot
    /// invoke itself), a total-key budget (a pathological count cannot spin
    /// the UI), and an abort on the first key that errors, which leaves the
    /// buffer at the abort point with earlier iterations intact.
    pub(super) fn replay_macro(&mut self, mac: crate::macros::Macro, count: usize) {
        const MAX_REPLAY_KEYS: usize = 100_000;
        if self.macro_replaying {
            self.status = String::from("Macro is already replaying");
            return;
        }
        if mac.is_empty() {
            self.status = String::from("Macro is empty");
            return;
        }
        let count = count.max(1);
        // Budget the steps actually fed, not the recorded step count:
        // `replay_steps` drops steps this build cannot replay, so `len()` is
        // an upper bound rather than the real total.
        let keys = mac.replay_steps();
        if keys.is_empty() {
            // Every step was one this build cannot replay (a macro from a
            // newer croft). Say so rather than reporting a successful run
            // of nothing.
            self.status = String::from("Macro has no steps this version can replay");
            return;
        }
        // A paste is one step but inserts all of its text, so its characters
        // count against the budget like typed ones.
        let per_run: usize = keys
            .iter()
            .map(|step| match step {
                crate::macros::Replay::Key(_) => 1,
                crate::macros::Replay::Paste(text) => text.chars().count().max(1),
            })
            .sum();
        let total = per_run.saturating_mul(count);
        if total > MAX_REPLAY_KEYS {
            self.status =
                format!("Macro would run {total} keys (limit {MAX_REPLAY_KEYS}) — refused");
            return;
        }
        self.macro_replaying = true;
        let mut done = 0usize;
        let mut aborted = None;
        'outer: for iteration in 0..count {
            // Break coalescing so a new iteration's opening keystrokes never
            // merge into the previous iteration's typing run. This bounds
            // iterations apart; it does NOT make one iteration one undo step
            // — `push_undo` coalesces only a typing run, so a macro
            // holding a delete plus an insert still undoes in two. Wrapping
            // the iteration in `Editor::begin_undo_group` would not do it
            // either: every vim command the macro runs ends that group (#934).
            self.editor.break_undo_coalescing();
            for step in &keys {
                match step {
                    crate::macros::Replay::Key(k) => {
                        if let Err(e) = self.handle_key(*k) {
                            aborted = Some((iteration + 1, e.to_string()));
                            break 'outer;
                        }
                    }
                    // Pasted, not typed, as it was recorded (#1464).
                    crate::macros::Replay::Paste(text) => self.handle_paste(text),
                }
            }
            done = iteration + 1;
        }
        self.macro_replaying = false;
        self.status = match aborted {
            Some((at, e)) => format!("Macro aborted on iteration {at}: {e}"),
            None if done == 1 => String::from("Macro replayed"),
            None => format!("Macro replayed {done}×"),
        };
    }

    /// Replay the last recording (palette "Macro: Replay Last", vim `@@`).
    pub(super) fn replay_last_macro(&mut self, count: usize) {
        match self.macro_last.clone() {
            Some(m) => self.replay_macro(m, count),
            None => self.status = String::from("No macro recorded yet"),
        }
    }

    /// Replay a named register (vim `@{a-z}`).
    pub(super) fn replay_macro_register(&mut self, register: char, count: usize) {
        match self.macro_registers.get(&register.to_string()).cloned() {
            Some(m) => {
                self.macro_last = Some(m.clone());
                self.replay_macro(m, count);
            }
            None => self.status = format!("Register @{register} is empty"),
        }
    }

    /// Add a cursor or copy/move every selected line block. Column
    /// selection gets first refusal on configurable Shift chords.
    fn handle_vertical_line_key(&mut self, key: KeyEvent) -> bool {
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let cmd = key
            .modifiers
            .intersects(KeyModifiers::SUPER | KeyModifiers::CONTROL);
        let copy = match self.column_select_mode {
            crate::prefs::ColumnSelectMode::VsCode => shift && alt,
            crate::prefs::ColumnSelectMode::ShiftAlt => shift && cmd && !alt,
        };
        match key.code {
            KeyCode::Up if cmd && alt && !shift => self.editor.add_cursor_above(),
            KeyCode::Down if cmd && alt && !shift => self.editor.add_cursor_below(),
            KeyCode::Up if copy => self.editor.duplicate_lines_up(),
            KeyCode::Down if copy => self.editor.duplicate_lines_down(),
            KeyCode::Up if alt && !shift && !cmd => self.editor.move_lines_up(),
            KeyCode::Down if alt && !shift && !cmd => self.editor.move_lines_down(),
            _ => return false,
        }
        true
    }

    /// The `(rows, cols)` a column-select key moves the box head (#1560): an
    /// arrow moves one row or column and PageUp/PageDown one screen, on
    /// Cmd/Ctrl+Shift+Alt (`column_select_mode` `vscode`, the default) or on
    /// Shift+Alt (`shift_alt`), whose Cmd/Ctrl+Shift+Alt Up/Down and
    /// PageUp/PageDown keep working while its Left/Right are Expand / Shrink
    /// Selection. While Column Selection Mode is on, plain Shift does the
    /// same. `None` for every other key.
    pub(super) fn column_select_key(&self, key: KeyEvent) -> Option<(isize, isize)> {
        let m = key.modifiers;
        let shift = m.contains(KeyModifiers::SHIFT);
        let alt = m.contains(KeyModifiers::ALT);
        let cmd = m.contains(KeyModifiers::SUPER) || m.contains(KeyModifiers::CONTROL);
        let shift_alt = self.column_select_mode == crate::prefs::ColumnSelectMode::ShiftAlt;
        let plain = shift_alt && shift && alt && !cmd;
        let chord = cmd && shift && alt;
        let mode = self.editor.column_selection_mode && shift && !cmd && !alt;
        if !plain && !chord && !mode {
            return None;
        }
        if shift_alt && chord && matches!(key.code, KeyCode::Left | KeyCode::Right) {
            return None;
        }
        let page = self.editor.column_select_page();
        Some(match key.code {
            KeyCode::Up => (-1, 0),
            KeyCode::Down => (1, 0),
            KeyCode::Left => (0, -1),
            KeyCode::Right => (0, 1),
            KeyCode::PageUp => (-page, 0),
            KeyCode::PageDown => (page, 0),
            _ => return None,
        })
    }

    /// View: Toggle Column Selection Mode (#1560): while on, Shift+arrows
    /// grow a column selection.
    pub(super) fn toggle_column_selection_mode(&mut self) {
        self.editor.column_selection_mode = !self.editor.column_selection_mode;
        self.status = format!(
            "Column Selection Mode {}",
            if self.editor.column_selection_mode {
                "on"
            } else {
                "off"
            }
        );
    }

    /// Type `c` into the active editor in the app's typing mode. The mode is
    /// copied first: a tab switched to in the same input batch has not had
    /// its `overwrite` flag synced by the draw yet.
    pub(super) fn type_char_in_editor(&mut self, c: char) {
        self.editor.overwrite = self.overwrite_mode;
        self.editor.insert_char(c);
    }

    /// Flip Insert/Overwrite typing (the Insert key).
    pub(super) fn toggle_overwrite_mode(&mut self) {
        self.overwrite_mode = !self.overwrite_mode;
        self.editor.overwrite = self.overwrite_mode;
        // Text typed before and after the switch undo as separate steps.
        self.editor.break_undo_coalescing();
        self.status = format!(
            "{} mode",
            if self.overwrite_mode {
                "Overwrite"
            } else {
                "Insert"
            }
        );
    }

    /// Make the terminal's caret match the typing mode: a block while the
    /// editor has focus in overwrite mode, a bar otherwise, and blinking
    /// unless croft blinks it itself (`software_cursor_blink`) or a screen
    /// reader wants it steady. Emitted only when the wanted style changes.
    pub(super) fn sync_caret_style_to(&mut self, out: &mut impl std::io::Write) {
        let block = (self.overwrite_mode && self.focus == Pane::Editor) || self.find_bar_has_keys();
        let blinking = !self.software_cursor_blink && !self.screen_reader;
        if (block, blinking) == self.caret_style_sent {
            return;
        }
        self.caret_style_sent = (block, blinking);
        let seq: &[u8] = match (block, blinking) {
            (true, true) => b"\x1b[1 q",
            (true, false) => b"\x1b[2 q",
            (false, true) => b"\x1b[5 q",
            (false, false) => b"\x1b[6 q",
        };
        let _ = out.write_all(seq);
    }

    /// Step the gutter's line numbers through on, relative, interval and
    /// off (#1576), on every editor, and save the choice.
    pub(super) fn cycle_line_numbers(&mut self) {
        self.line_numbers = self.line_numbers.next();
        self.apply_view_prefs();
        self.status = format!("Line Numbers: {}", self.line_numbers.pref_id());
        if !cfg!(test) {
            self.report_unsaved_setting(crate::prefs::save_line_numbers(
                self.line_numbers.pref_id(),
            ));
        }
    }

    /// Give every open editor, in every split group, the current line
    /// number mode (#1576). A split beside the active one is on screen
    /// too, and nothing else resyncs it until focus next moves.
    pub(super) fn toggle_render_whitespace(&mut self) {
        self.whitespace_mode = self.whitespace_mode.next();
        self.apply_view_prefs();
        self.status = format!("Render Whitespace: {}", self.whitespace_mode.label());
        if !cfg!(test) {
            self.report_unsaved_setting(crate::prefs::save_render_whitespace(
                self.whitespace_mode.pref_id(),
            ));
        }
    }

    pub(super) fn toggle_bracket_colors(&mut self) {
        self.bracket_colors_enabled = !self.bracket_colors_enabled;
        self.apply_view_prefs();
        self.status = format!(
            "Bracket Pair Colorization: {}",
            if self.bracket_colors_enabled {
                "on"
            } else {
                "off"
            }
        );
        if !cfg!(test) {
            self.report_unsaved_setting(crate::prefs::save_bracket_colors(
                self.bracket_colors_enabled,
            ));
        }
    }

    pub(super) fn toggle_indent_guides(&mut self) {
        self.indent_guides_enabled = !self.indent_guides_enabled;
        self.apply_view_prefs();
        self.status = format!(
            "Indent Guides: {}",
            if self.indent_guides_enabled {
                "on"
            } else {
                "off"
            }
        );
        if !cfg!(test) {
            self.report_unsaved_setting(crate::prefs::save_indent_guides(
                self.indent_guides_enabled,
            ));
        }
    }

    pub(super) fn toggle_auto_close_pairs(&mut self) {
        self.auto_close_pairs = !self.auto_close_pairs;
        self.editor.auto_close_pairs = self.auto_close_pairs;
        self.status = format!(
            "Auto Closing Pairs: {}",
            if self.auto_close_pairs { "on" } else { "off" }
        );
        if !cfg!(test) {
            self.report_unsaved_setting(crate::prefs::save_auto_close_pairs(self.auto_close_pairs));
        }
    }

    /// VS Code's `editor.formatOnType` toggle (#254), persisted like the
    /// other editor preferences.
    pub(super) fn toggle_format_on_type(&mut self) {
        self.format_on_type = !self.format_on_type;
        self.status = if self.format_on_type {
            String::from("Format on Type: on")
        } else {
            String::from("Format on Type: off")
        };
        if !cfg!(test) {
            self.report_unsaved_setting(crate::prefs::save_format_on_type(self.format_on_type));
        }
    }

    /// Flip `editor.formatOnSave`, persist it, and report the new state.
    /// Persistence is skipped under test so the suite never writes the
    /// developer's `~/.config/croft/config.json` (mirrors the layout prefs).
    pub(super) fn toggle_format_on_save(&mut self) {
        self.format_on_save = !self.format_on_save;
        self.status = if self.format_on_save {
            String::from("Format on Save: on")
        } else {
            String::from("Format on Save: off")
        };
        if !cfg!(test) {
            self.report_unsaved_setting(crate::prefs::save_format_on_save(self.format_on_save));
        }
    }
}

/// Read the system clipboard. Used by the search input when Cmd+V arrives as
/// a key event rather than bracketed paste content.
pub(super) fn read_system_clipboard() -> Option<String> {
    crate::clipboard::read_string()
}

/// VS Code "Copy Relative Path" text: `path` relative to the workspace `root`,
/// or the absolute `path` when it lives outside the root (never a `../` walk).
/// Pure so the relativization is unit-tested without touching the clipboard.
pub(super) fn relative_clipboard_text(path: &Path, root: &Path) -> String {
    if path == root {
        return ".".to_owned();
    }
    path.strip_prefix(root)
        .unwrap_or(path)
        .display()
        .to_string()
}

/// How long a relay copy waits for the pump to say the local machine had no
/// clipboard to write. The pump gives up reading a payload after 15 s, and
/// claims and answers each take one more SSH round trip.
pub(super) const RELAY_COPY_ANSWER_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

/// A copy sent home over the relay, kept until the pump's answer is due so
/// it can still go by OSC 52 if the local machine had no clipboard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PendingRelayCopy {
    pub(super) request_id: String,
    pub(super) text: String,
    pub(super) started_at: std::time::Instant,
}

/// Where `App::copy_where_pasted` put a copy.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum CopyLanding {
    /// Queued home over the drop relay, to the machine the user types at.
    /// The relay sends no word back on whether that clipboard took it, so
    /// the status says it was sent, not that it landed.
    Local,
    /// This machine's clipboard.
    Clipboard,
    /// Only an OSC 52 sequence, which the host terminal may ignore.
    Osc52,
}

impl CopyLanding {
    /// What to add to a status line that already says the text was taken
    /// (`Deleted 3 lines`, `Cut 5 chars`) when it did not simply land on
    /// this machine's clipboard: nothing for that, where it went otherwise.
    pub(super) fn note(self) -> &'static str {
        match self {
            CopyLanding::Local => "; sent to the local clipboard",
            CopyLanding::Clipboard => "",
            CopyLanding::Osc52 => "; copied via OSC 52 (the host terminal decides)",
        }
    }

    /// The status line for copying `what`, saying honestly where it went.
    pub(super) fn status(self, what: &str) -> String {
        match self {
            CopyLanding::Local => format!("Sent {what} to the local clipboard"),
            CopyLanding::Clipboard => format!("Copied {what} to clipboard"),
            CopyLanding::Osc52 => format!("Copied {what} via OSC 52 (the host terminal decides)"),
        }
    }
}

pub(super) fn chord_status_text(op: char, count: usize) -> String {
    if count > 0 {
        format!("Pending: {op} (count {count})")
    } else {
        format!("Pending: {op}")
    }
}

pub(super) fn is_vim_chord_letter(key: KeyEvent, letter: char) -> bool {
    let KeyCode::Char(c) = key.code else {
        return false;
    };
    if c != letter {
        return false;
    }
    if key.modifiers.contains(KeyModifiers::SHIFT) || key.modifiers.contains(KeyModifiers::ALT) {
        return false;
    }
    key.modifiers.contains(KeyModifiers::SUPER) || key.modifiers.contains(KeyModifiers::CONTROL)
}

pub(super) fn is_vim_chord_g(key: KeyEvent) -> bool {
    is_vim_chord_letter(key, 'g')
}

pub(super) fn is_vim_chord_y(key: KeyEvent) -> bool {
    is_vim_chord_letter(key, 'y') && !is_editor_redo_key(key)
}

/// `Cmd+Shift+G` / `Ctrl+Shift+G`: the bottom of the file, or the line a
/// pending count names. Opt is rejected: `Cmd+Opt+Shift+G` is Debug: Switch
/// Session, which leaves the caret alone when no session runs (#2647).
pub(super) fn is_vim_goto_bottom(key: KeyEvent) -> bool {
    let KeyCode::Char(c) = key.code else {
        return false;
    };
    if !c.eq_ignore_ascii_case(&'g') {
        return false;
    }
    if !key.modifiers.contains(KeyModifiers::SHIFT) || key.modifiers.contains(KeyModifiers::ALT) {
        return false;
    }
    key.modifiers.contains(KeyModifiers::SUPER) || key.modifiers.contains(KeyModifiers::CONTROL)
}

pub(super) fn chord_digit_value(key: KeyEvent) -> Option<usize> {
    let KeyCode::Char(c) = key.code else {
        return None;
    };
    let d = c.to_digit(10)? as usize;
    if key.modifiers.contains(KeyModifiers::ALT) || key.modifiers.contains(KeyModifiers::SHIFT) {
        return None;
    }
    Some(d)
}

pub(super) fn cmd_only_digit_value(key: KeyEvent) -> Option<usize> {
    let d = chord_digit_value(key)?;
    if !key.modifiers.contains(KeyModifiers::SUPER) {
        return None;
    }
    Some(d)
}

pub(super) fn reverse_find(kind: crate::vim::FindKind) -> crate::vim::FindKind {
    use crate::vim::FindKind;
    match kind {
        FindKind::CharForward => FindKind::CharBackward,
        FindKind::CharBackward => FindKind::CharForward,
        FindKind::TillForward => FindKind::TillBackward,
        FindKind::TillBackward => FindKind::TillForward,
    }
}

/// Vertical / whole-file motions operate linewise under an operator (`dj`,
/// `dG`), unlike the charwise horizontal and word motions.
pub(super) fn vim_motion_is_linewise(motion: crate::vim::Motion) -> bool {
    use crate::vim::Motion;
    matches!(
        motion,
        Motion::Up | Motion::Down | Motion::FileStart | Motion::FileEnd | Motion::GotoLine(_)
    )
}

/// `f`/`t`/`e`/`$` land on a char that the operator should include, so the
/// deletion range needs to extend one past the landing column (#1041).
pub(super) fn vim_motion_is_forward_inclusive(motion: crate::vim::Motion) -> bool {
    use crate::vim::{FindKind, Motion};
    matches!(
        motion,
        Motion::WordEnd
            | Motion::LineEnd
            | Motion::Find(FindKind::CharForward, _)
            | Motion::Find(FindKind::TillForward, _)
    )
}

pub(super) fn is_plain_letter(key: KeyEvent, letter: char) -> bool {
    let KeyCode::Char(c) = key.code else {
        return false;
    };
    if c != letter {
        return false;
    }
    !(key.modifiers.contains(KeyModifiers::CONTROL)
        || key.modifiers.contains(KeyModifiers::SUPER)
        || key.modifiers.contains(KeyModifiers::ALT))
}

/// Option on macOS or Ctrl without Cmd on Linux (#909). Single and
/// multi-caret word deletion use the same modifier.
fn is_word_modifier(modifiers: KeyModifiers) -> bool {
    modifiers.contains(KeyModifiers::ALT)
        || modifiers.contains(KeyModifiers::CONTROL) && !modifiers.contains(KeyModifiers::SUPER)
}

/// The multi-caret motion `key` asks for when `multi_cursor_persist` is on,
/// and whether Shift extends the selection: arrows, PageUp/PageDown,
/// Alt/Ctrl+Left/Right word-wise (Alt is the word modifier on macOS and Linux,
/// as in the single-caret path), Home and End. Chords that mean something else
/// on the way in — Alt+Up/Down moves a line, Cmd+Alt adds a caret,
/// Shift+Alt+Left/Right grows a selection, Cmd+Home/End jumps to the file's
/// ends — are left to their own handlers, so the preference only ever takes
/// plain movement.
fn multi_caret_motion(key: KeyEvent) -> Option<(crate::widgets::editor::CaretMotion, bool)> {
    use crate::widgets::editor::CaretMotion;
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    if key.modifiers.contains(KeyModifiers::SUPER) {
        return None;
    }
    match key.code {
        KeyCode::Up if !ctrl && !alt => Some((CaretMotion::Up, shift)),
        KeyCode::Down if !ctrl && !alt => Some((CaretMotion::Down, shift)),
        KeyCode::PageUp if !ctrl && !alt => Some((CaretMotion::PageUp, shift)),
        KeyCode::PageDown if !ctrl && !alt => Some((CaretMotion::PageDown, shift)),
        KeyCode::Left if !(alt && shift) => Some((
            if alt || ctrl {
                CaretMotion::WordLeft
            } else {
                CaretMotion::Left
            },
            shift,
        )),
        KeyCode::Right if !(alt && shift) => Some((
            if alt || ctrl {
                CaretMotion::WordRight
            } else {
                CaretMotion::Right
            },
            shift,
        )),
        KeyCode::Home if !ctrl && !alt => Some((CaretMotion::Home, shift)),
        KeyCode::End if !ctrl && !alt => Some((CaretMotion::End, shift)),
        _ => None,
    }
}

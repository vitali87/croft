//! Saving (save all, auto save, format on save, sudo save, encoding loss), unsaved
//! prompts, hot exit, session save and restore, Revert, New Untitled, Save As and the
//! launch file.

use super::ext_tables::{CellSave, CellSaveAsk, cells_to_save};
use super::saved_marks::MarkWrite;
use super::*;
use crate::widgets::confirm_frame::{ConfirmFrame, Inset, confirm_width, draw_confirm};

/// The folder set can arrive ahead of the workspace's other roots (#1115).
/// Start the listings only once those sections are present.
pub(super) enum SavedFolders {
    Waiting(crate::session_state::ExplorerState),
    Reading {
        saved: crate::session_state::ExplorerState,
        job: crate::jobs::Job<crate::widgets::file_tree::RestoredFolders>,
        excludes: Vec<String>,
    },
    /// They could not be read. Still the layout to save, for a later launch.
    Unread(crate::session_state::ExplorerState),
}

/// What an unsaved-changes prompt (#862) goes on to do once it is answered.
/// Everything that would drop a dirty buffer asks first: a quit that goes
/// ahead removes the hot-exit backup, so the prompt is the last chance to
/// save.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum UnsavedExit {
    /// Quit croft (Ctrl+Q, vim `:qa`).
    Quit,
    /// Hand a remote croft back to the local one (Cmd+Shift+L), which
    /// ends this process as a quit does.
    DropToLocal,
    /// Leave this croft for a workspace on `host`: the local session ends
    /// and a later return starts a fresh one.
    RemoteLaunch { host: String, path: Option<String> },
    /// The croft on `host` is ready and this one is about to hand it the
    /// terminal, ending here. Asked about edits made since the connect was
    /// asked for, which can be minutes earlier (an install ran between).
    RemoteHandoff { host: String },
    /// Close the focused group's tab at `idx`. `path` is the file it showed
    /// when asked, so an answer never lands on a tab that moved into its
    /// place meanwhile.
    CloseTab { idx: usize, path: Option<PathBuf> },
}

impl UnsavedExit {
    /// The prompt's name for going on: "Save all and quit", "Did not quit".
    pub(super) fn verb(&self) -> &'static str {
        match self {
            Self::Quit => "quit",
            Self::DropToLocal => "return to local",
            Self::RemoteLaunch { .. } | Self::RemoteHandoff { .. } => "connect",
            Self::CloseTab { .. } => "close",
        }
    }
}

/// An exit whose files extensions are still saving (#3095).
pub(super) struct ExitAfterSaves {
    exit: UnsavedExit,
    /// The questions that are out, and the file each is about.
    asks: Vec<(u64, PathBuf)>,
    /// A line per file that could not be saved.
    left: Vec<String>,
}

/// Whether closing `ed` would lose text only it holds (#862): unsaved
/// changes to a file, or an untitled buffer that was typed into and still
/// holds something. Never a scratch tab's edits (#951): croft made its text
/// and no save can write it, so the close prompt would have nothing to offer.
pub(super) fn holds_unsaved(ed: &Editor) -> bool {
    ed.dirty && !ed.scratch && (ed.path.is_some() || ed.lines.iter().any(|l| !l.is_empty()))
}

impl LossySave {
    /// The file's name, as the prompt calls it.
    pub(super) fn name(&self) -> String {
        self.path.as_deref().and_then(Path::file_name).map_or_else(
            || String::from("This file"),
            |n| n.to_string_lossy().into_owned(),
        )
    }

    /// The prompt's lines: what is wrong, what saving does about it, and
    /// how to keep what would be lost.
    pub(super) fn text(&self) -> [String; 3] {
        let name = self.name();
        let enc = self.encoding;
        if self.chars.is_empty() {
            return [
                format!("{name} has bytes that are not valid {enc}, shown as \u{fffd}."),
                String::from(
                    "Saving writes \u{fffd} in their place: the original bytes are lost for good.",
                ),
                String::from(
                    "To keep them, undo your edits (Cmd+Z), then Reopen with Encoding from the status bar.",
                ),
            ];
        }
        let shown: Vec<String> = self.chars.iter().map(char::to_string).collect();
        [
            format!("{enc} cannot represent {} in {name}.", shown.join(" ")),
            String::from(
                "Saving writes them as &#\u{2026}; references: the characters are lost for good.",
            ),
            String::from("Press U to save as UTF-8 and keep every character."),
        ]
    }

    /// [`Self::text`] short enough to be read out whole with the keys, under
    /// `a11y::MAX_LINE`, the recovery hint included.
    pub(super) fn spoken(&self) -> [String; 3] {
        let name = self.name();
        let enc = self.encoding;
        if self.chars.is_empty() {
            return [
                format!("{name} has invalid {enc} bytes"),
                String::from("Saving turns them into \u{fffd} for good"),
                String::from("To keep them, undo, then Reopen with Encoding"),
            ];
        }
        let shown: Vec<String> = self.chars.iter().map(char::to_string).collect();
        [
            format!("{enc} cannot represent {} in {name}", shown.join(" ")),
            String::from("Saving writes &#\u{2026}; references for good"),
            String::from("U saves as UTF-8 without losing characters"),
        ]
    }
}

impl App {
    /// Count of open editors with unsaved edits, across the active group and any
    /// split groups, deduped by path (a file open in two splits is one unsaved
    /// file; each dirty path-less buffer counts once). Drives the Explorer
    /// activity badge, mirroring VS Code, and Save All's "Saved N editors"
    /// (#852).
    pub(super) fn unsaved_count(&self) -> usize {
        let mut paths: std::collections::HashSet<&std::path::Path> =
            std::collections::HashSet::new();
        let mut pathless = 0usize;
        let groups = self.editor_layout.all_groups(&self.editor);
        // A scratch tab's edits are nothing a save writes (#951).
        for ed in groups
            .flat_map(|g| g.editors.iter())
            .filter(|e| e.dirty && !e.scratch)
        {
            match ed.path.as_deref() {
                Some(p) => {
                    paths.insert(p);
                }
                None => pathless += 1,
            }
        }
        paths.len() + pathless
    }

    /// The unsaved-changes prompt's words: its headline, the files, and
    /// what S and D do after their key letter ("ave and close"). Shared by
    /// the modal and what screen reader mode reads out (#1584).
    pub(super) fn unsaved_confirm_text(
        &self,
        exit: &UnsavedExit,
    ) -> (String, String, String, String) {
        match exit {
            UnsavedExit::CloseTab { idx, .. } => (
                crate::i18n::tr("This tab has unsaved changes:").into_owned(),
                self.editor.tab_display_label(*idx),
                String::from("ave and close"),
                String::from("on't save"),
            ),
            other => {
                let files = self.unsaved_files();
                let verb = other.verb();
                (
                    if files.len() == 1 {
                        String::from("1 file has unsaved changes:")
                    } else {
                        format!("{} files have unsaved changes:", files.len())
                    },
                    files.join(", "),
                    format!("ave all and {verb}"),
                    format!("iscard and {verb}"),
                )
            }
        }
    }

    /// The unsaved-changes prompt (#862): what would be lost and the three
    /// ways out. Amber like Replace All's rather than red, since its default
    /// (S / Enter) keeps the edits and only D throws anything away.
    pub(super) fn render_unsaved_confirm(&self, frame: &mut ratatui::Frame) {
        let Some(exit) = self.pending_unsaved.as_ref() else {
            return;
        };
        let (headline, names, save, discard) = self.unsaved_confirm_text(exit);
        let title = format!(" {} ", crate::i18n::tr("UNSAVED CHANGES"));
        let frame_spec = ConfirmFrame {
            title: &title,
            accent: self.theme.ui(Color::Rgb(0xe7, 0xa7, 0x3c)),
            title_fg: Color::Black,
            height: 8,
            inset: Inset::Wide,
        };
        draw_confirm(frame, self.theme, frame_spec, |frame, inner| {
            let key = |k: &'static str, color: Color| {
                Span::styled(k, Style::default().fg(color).add_modifier(Modifier::BOLD))
            };
            let body = ratatui::text::Text::from(vec![
                Line::from(Span::styled(
                    headline,
                    Style::default().fg(self.theme.ui(Color::White)),
                )),
                Line::from(""),
                Line::from(Span::styled(
                    truncate_for_display(&names, inner.width as usize),
                    Style::default().fg(self.theme.ui(Color::Rgb(0xeb, 0xcb, 0x8b))),
                )),
                Line::from(""),
                Line::from(vec![
                    key("[S]", Color::Green),
                    Span::raw(format!("{save}   ")),
                    key("[D]", Color::Red),
                    Span::raw(format!("{discard}   ")),
                    key("[Esc]", self.theme.ui(Color::White)),
                    Span::raw(" cancel"),
                ]),
            ]);
            frame.render_widget(ratatui::widgets::Paragraph::new(body), inner);
        });
    }

    /// The lossy-save prompt (#1053): what the file's encoding would destroy,
    /// and the two answers. Red, since its one action is irreversible, and
    /// tall enough for every wrapped line, so no part of the warning is ever
    /// cut.
    pub(super) fn render_lossy_save_confirm(&self, frame: &mut ratatui::Frame) {
        let Some(asked) = self.pending_lossy_save.as_ref() else {
            return;
        };
        let [what, consequence, keep] = asked.text();
        let inner_w = confirm_width(frame.area()).saturating_sub(4);
        let rows = |s: &str| wrap_cells_variable_width(s, inner_w, inner_w).len() as u16;
        let danger = self.theme.ui(Color::Rgb(0xe7, 0x70, 0x70));
        let frame_spec = ConfirmFrame {
            title: " SAVE WOULD LOSE DATA ",
            accent: danger,
            title_fg: Color::Black,
            // Three texts, a blank line after each, and the keys.
            height: 2 + rows(&what) + rows(&consequence) + rows(&keep) + 4,
            inset: Inset::Wide,
        };
        draw_confirm(frame, self.theme, frame_spec, |frame, inner| {
            let key = |k: &'static str, color: Color| {
                Span::styled(k, Style::default().fg(color).add_modifier(Modifier::BOLD))
            };
            let text = self.theme.ui(Color::White);
            let dim = self.theme.ui(Color::Rgb(0x9a, 0xa4, 0xb8));
            let body = ratatui::text::Text::from(vec![
                Line::from(Span::styled(what, Style::default().fg(text))),
                Line::from(""),
                Line::from(Span::styled(
                    consequence,
                    Style::default().fg(danger).add_modifier(Modifier::BOLD),
                )),
                Line::from(""),
                Line::from(Span::styled(keep, Style::default().fg(dim))),
                Line::from(""),
                Line::from(vec![
                    key("[S]", Color::Red),
                    Span::raw(" save anyway   "),
                    key("[Esc]", text),
                    Span::raw(" keep the file as it is"),
                ]),
            ]);
            frame.render_widget(
                Paragraph::new(body).wrap(ratatui::widgets::Wrap { trim: false }),
                inner,
            );
        });
    }

    /// Open `path` as a pinned editor tab and focus the editor. Used at launch
    /// for `croft <file>` and `croft <root> --open-file <path>` (the new
    /// window spawned by Move / Copy into New Window opens the handed-off file
    /// this way). Best-effort: an unreadable file, or a missing one whose
    /// folder is missing too, leaves the editor on the welcome screen.
    /// A relative `path` is taken under the workspace root, so the tab gets
    /// the absolute path its language server is keyed by; a file that can't
    /// be opened says why instead of opening nothing (#1193). Returns whether
    /// it opened.
    pub fn open_file_at_launch(&mut self, path: &Path) -> bool {
        let path = self.workspace_root().join(path);
        // `croft new.md` for a file not written yet opens an empty buffer
        // that the first save creates (#1157).
        let new = std::fs::symlink_metadata(&path).is_err();
        match self.editor.open_new_pinned(&path) {
            Ok(_) => {
                if new {
                    self.status =
                        format!("New file {}: saving creates it", self.status_path(&path));
                } else if let Some(status) =
                    self.editor.fallback_open_status(self.status_path(&path))
                {
                    self.status = status;
                }
                // Launch is not a user focus gesture: collapsing here would
                // hide the sidebar before the user has interacted at all
                // (#260).
                self.without_auto_hide(|app| app.focus_pane(Pane::Editor));
                self.sync_open_file_poll_mtime();
                true
            }
            Err(e) => {
                self.status = format!("Couldn't open {}: {e}", path.display());
                false
            }
        }
    }

    /// The session an update relaunch hands to the new process: every
    /// unsaved buffer, a merge editor's Result included, since the
    /// relaunch exits at once and the Result exists nowhere else.
    pub fn capture_session_state(&self) -> crate::session_state::SessionState {
        let mut state = self.capture_session_state_with(true);
        self.carry_marks_onto_handoff(&mut state);
        state
    }

    /// `keep_merge_results` false leaves a merge editor's unsaved Result
    /// out (#1588), for hot exit, whose backup outlives the conflict it was
    /// taken from.
    pub(super) fn capture_session_state_with(
        &self,
        keep_merge_results: bool,
    ) -> crate::session_state::SessionState {
        let mut tabs = Vec::new();
        let mut active_tab = 0;
        let mut active_path: Option<PathBuf> = None;
        for (idx, ed) in self.editor.editors.iter().enumerate() {
            // Only plain text file tabs survive a re-exec; diff / sheet /
            // image tabs are derived views with no path to reopen from. A
            // grid with unsaved edits is the exception (#1593): its edits
            // are kept, and the file reopens in the grid under them.
            if ed.has_non_text_view() {
                if let Some(tab) = sheet_tab_state(ed) {
                    if idx == self.editor.active_index() {
                        active_tab = tabs.len();
                    }
                    tabs.push(tab);
                }
                continue;
            }
            // An untitled buffer has no file to reopen, so it is carried only
            // for its unsaved text; a blank one would reappear as clutter. A
            // scratch tab has no file either (#951): carried, it came back as
            // a tab on its label, whose save wrote a file of that name.
            if (ed.path.is_none() && !ed.dirty) || ed.scratch {
                continue;
            }
            let path = ed.path.clone();
            // A symbol tab is a view over its file's tab (#369): the file tab
            // carries the text, so only an orphaned symbol tab is kept, as a
            // plain file tab, to keep its unsaved edits.
            if let Some(path) = path.clone().filter(|_| ed.symbol_view.is_some())
                && (self.editor.find_tab_with_path(&path).is_some()
                    || tabs.iter().any(|t: &crate::session_state::OpenTabState| {
                        t.path.as_ref() == Some(&path)
                    }))
            {
                if idx == self.editor.active_index() {
                    active_path = Some(path);
                }
                continue;
            }
            if idx == self.editor.active_index() {
                active_tab = tabs.len();
            }
            // A merge editor's buffer is its Result pane, not an edit of the
            // file (#1588): kept in a hot-exit backup it came back as a plain
            // tab whose Ctrl+S wrote the Result over the user's own
            // resolution, so there the tab reopens on the file as it is on
            // disk. A relaunch carries it, or the Result would be lost.
            let dirty = ed.dirty && (keep_merge_results || ed.merge.is_none());
            let unsaved_text = if dirty {
                Some(ed.text_with_notebook_edit())
            } else {
                None
            };
            let unapplied_draft = if dirty {
                ed.unapplied_notebook_draft()
            } else {
                None
            };
            tabs.push(crate::session_state::OpenTabState {
                path,
                cursor_row: ed.cursor_row,
                cursor_col: ed.cursor_col,
                scroll: ed.scroll,
                scroll_col: ed.scroll_col,
                dirty,
                unsaved_text,
                sheet_cells: Vec::new(),
                sheet_formulas: Vec::new(),
                workbook_coordinates: false,
                table_viewer: None,
            });
            if let Some(draft) = unapplied_draft {
                tabs.push(crate::session_state::OpenTabState {
                    path: None,
                    cursor_row: 0,
                    cursor_col: 0,
                    scroll: 0,
                    scroll_col: 0,
                    dirty: true,
                    unsaved_text: Some(draft),
                    sheet_cells: Vec::new(),
                    sheet_formulas: Vec::new(),
                    workbook_coordinates: false,
                    table_viewer: None,
                });
            }
        }
        // The other editor groups too: their tabs are not in `self.editor`,
        // and a relaunch dropped the unsaved text of every split but the
        // focused one. Only dirty tabs are carried; a file already captured
        // (the same file open in two splits) keeps the dirty copy.
        for group in self.editor_layout.inactive_groups() {
            for ed in &group.editors {
                if let Some(tab) = sheet_tab_state(ed) {
                    // A clean tab of the same file (the focused split's,
                    // or one reopened as text) gives way to the grid's
                    // unsaved edits rather than drop them.
                    match tabs.iter_mut().find(|t| t.path == tab.path) {
                        Some(existing) if !existing.dirty => *existing = tab,
                        Some(_) => {}
                        None => tabs.push(tab),
                    }
                    continue;
                }
                if ed.has_non_text_view()
                    || !ed.dirty
                    || ed.scratch
                    || (!keep_merge_results && ed.merge.is_some())
                {
                    continue;
                }
                let unsaved = Some(ed.text_with_notebook_edit());
                let unapplied_draft = ed.unapplied_notebook_draft();
                if let Some(existing) = ed
                    .path
                    .as_ref()
                    .and_then(|p| tabs.iter_mut().find(|t| t.path.as_ref() == Some(p)))
                {
                    if !existing.dirty {
                        existing.dirty = true;
                        existing.unsaved_text = unsaved;
                    }
                } else {
                    tabs.push(crate::session_state::OpenTabState {
                        path: ed.path.clone(),
                        cursor_row: ed.cursor_row,
                        cursor_col: ed.cursor_col,
                        scroll: ed.scroll,
                        scroll_col: ed.scroll_col,
                        dirty: true,
                        unsaved_text: unsaved,
                        sheet_cells: Vec::new(),
                        sheet_formulas: Vec::new(),
                        workbook_coordinates: false,
                        table_viewer: None,
                    });
                }
                if let Some(draft) = unapplied_draft {
                    tabs.push(crate::session_state::OpenTabState {
                        path: None,
                        cursor_row: 0,
                        cursor_col: 0,
                        scroll: 0,
                        scroll_col: 0,
                        dirty: true,
                        unsaved_text: Some(draft),
                        sheet_cells: Vec::new(),
                        sheet_formulas: Vec::new(),
                        workbook_coordinates: false,
                        table_viewer: None,
                    });
                }
            }
        }
        if let Some(path) = active_path
            && let Some(i) = tabs.iter().position(|t| t.path.as_ref() == Some(&path))
        {
            active_tab = i;
        }
        crate::session_state::SessionState {
            tabs,
            active_tab,
            explorer: self.folders_to_save(),
            ..self.capture_marks()
        }
    }

    /// Returns the cells (#1593) it could not put back, as the tabs
    /// they belong to: their workbook did not open in the grid, or lacks
    /// their worksheet or row. The caller keeps them for a later launch.
    pub(super) fn apply_session_state(
        &mut self,
        state: &crate::session_state::SessionState,
    ) -> Vec<crate::session_state::OpenTabState> {
        let mut left = Vec::new();
        for tab in &state.tabs {
            let has_cells = tab.dirty && !tab.sheet_cells.is_empty();
            if self.wait_for_tables(tab, None) {
                continue;
            }
            let unapplied = match self.restore_open_tab(tab) {
                Some((_, unapplied)) => unapplied,
                None if has_cells => tab.sheet_cells.clone(),
                None => Vec::new(),
            };
            if has_cells && !unapplied.is_empty() {
                let mut kept = tab.clone();
                kept.sheet_cells = unapplied;
                kept.sheet_formulas.retain(|(sheet, row, col, _)| {
                    kept.sheet_cells
                        .iter()
                        .any(|(s, r, c, _)| s == sheet && r == row && c == col)
                });
                left.push(kept);
            }
        }
        // Every tab is its own editor with its own marks: hand each the saved
        // set once its file is open, trimmed to the lines the file still has.
        self.restore_bookmarks_everywhere(&state.bookmarks);
        self.restore_debug_marks(state);
        // A missing tab before the active one shifts its index. Prefer
        // the identity of the saved file when it is still present.
        let active = state
            .tabs
            .get(state.active_tab)
            .and_then(|tab| tab.path.as_ref())
            .and_then(|path| self.editor.find_tab_with_path(path))
            .unwrap_or(state.active_tab);
        if active < self.editor.tab_count() {
            self.editor.select(active);
        }
        self.queue_saved_folders(&state.explorer);
        if let Some(view) = sidebar_view_from_label(&state.sidebar_view)
            // A CodeQL view saved before the extension was disabled restores
            // to the Explorer rather than to a side bar with no icon.
            && (view != SidebarView::CodeQL || self.is_extension_enabled("codeql"))
        {
            self.set_sidebar_view(view);
        }
        self.sidebar_width = state.sidebar_width;
        self.terminal_height = state.terminal_height;
        self.focus = if state.focus_editor {
            Pane::Editor
        } else {
            Pane::Tree
        };
        // Every pane's focused look follows `focus` only through here: without
        // it a restored editor focus took keys while the editor drew as
        // unfocused and the Explorer kept its focused look (#2068).
        self.sync_focus_flags();
        left
    }

    /// This workspace's session file, saved at each clean exit.
    pub(super) fn saved_session_path(&self) -> Option<PathBuf> {
        let dir = self.session_dir.as_deref()?;
        Some(crate::session_state::saved_path(dir, self.workspace_root()))
    }

    /// Save the session for the next launch of this workspace (a clean
    /// exit): its tabs, layout and bookmarks, without unsaved text.
    pub(super) fn save_session_for_next_launch(&mut self) -> Result<()> {
        let Some(file) = self.saved_session_path() else {
            return Ok(());
        };
        // Finish an earlier checkpoint first, so its older marks cannot
        // overwrite the session after a quick edit and quit.
        self.finish_marks_writer();
        self.marks_save_due = None;
        self.settle_bookmarks();
        let state = self
            .capture_session_state_with(false)
            .without_unsaved_text();
        // Quit before the saved tabs came back: they are still the ones to
        // reopen, not the blank one shown meanwhile.
        let unread = matches!(self.saved_session, Some((_, true)));
        let how = if unread && self.editor.is_blank_initial() {
            MarkWrite::Marks
        } else {
            MarkWrite::Session
        };
        self.mark_snapshot(state).save(&file, how)
    }

    /// Read the session the last clean exit saved on a thread of its own,
    /// once the first frame is up, for [`Self::poll_saved_session`] to
    /// apply. `tabs` false brings back only marks and watches (hot exit
    /// restored the tabs). A file saved for another workspace is ignored,
    /// and so is a missing one: the first launch has none. The file stays,
    /// so a crash before the next clean exit still has it.
    pub(super) fn read_saved_session(&mut self, tabs: bool) {
        let Some(dir) = self.session_dir.clone() else {
            return;
        };
        let root = self.workspace_root().to_path_buf();
        let (tx, rx) = std::sync::mpsc::channel();
        // Back in a workspace just left, its marks may still be on their way
        // to the file. A later read waits for this one, and so for them too.
        let (over, wait_over) = std::sync::mpsc::channel::<()>();
        let written = self.marks_written.replace(wait_over);
        crate::startup_gate::spawn_after_first_frame(move || {
            if let Some(written) = written {
                let _ = written.recv();
            }
            drop(over);
            let path = crate::session_state::saved_path(&dir, &root);
            if let Ok(mut state) = crate::session_state::SessionState::load(&path)
                && state.is_of(&root)
            {
                state.relocate_marks_on_disk();
                let _ = tx.send(state);
            }
        });
        self.saved_session = Some((rx, tabs && self.restore_editors));
    }

    /// Apply the saved session once it is read (see
    /// [`Self::read_saved_session`]). Its tabs come back only into an
    /// editor still showing its blank first tab: a file the launch opened,
    /// or one the user opened first, is not covered over. Returns whether
    /// anything changed, for a redraw.
    pub(super) fn poll_saved_session(&mut self) -> bool {
        if !matches!(self.saved_folders, None | Some(SavedFolders::Unread(_))) {
            return self.poll_saved_folders();
        }
        let Some((rx, tabs)) = self.saved_session.as_ref() else {
            return false;
        };
        let mut state = match rx.try_recv() {
            Ok(state) => state,
            Err(std::sync::mpsc::TryRecvError::Empty) => return false,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.saved_session = None;
                self.early_clears = Default::default();
                return self.launch_with_marks_read();
            }
        };
        let tabs = *tabs;
        self.saved_session = None;
        self.settle_marks_base(&mut state);
        let restore = tabs && self.editor.is_blank_initial();
        let mut early = self.take_early_marks();
        if restore && !state.tabs.is_empty() {
            // No unsaved text, so nothing is left over to keep.
            let _ = self.apply_session_state(&state);
            self.sync_open_file_poll_mtime();
            // The blank tab was replaced, and held none.
            early.tabs.clear();
        } else {
            if restore {
                // An Explorer-only session has no tabs to reopen.
                self.queue_saved_folders(&state.explorer);
            }
            self.restore_bookmarks_everywhere(&state.bookmarks);
            self.restore_debug_marks(&state);
            self.carry_saved_marks_onto_unsaved_tabs(&state.bookmarks, &state.breakpoints);
        }
        self.add_early_marks(early);
        self.launch_with_marks_read();
        true
    }

    fn launch_with_marks_read(&mut self) -> bool {
        let Some(launch) = self.launch_after_marks.take() else {
            return false;
        };
        launch(self);
        true
    }

    fn queue_saved_folders(&mut self, state: &crate::session_state::ExplorerState) {
        self.saved_folders = (!state.is_empty()).then(|| SavedFolders::Waiting(state.clone()));
    }

    /// The Explorer's open folders, or the saved ones it is about to open.
    fn folders_to_save(&self) -> crate::session_state::ExplorerState {
        match &self.saved_folders {
            Some(
                SavedFolders::Waiting(saved)
                | SavedFolders::Reading { saved, .. }
                | SavedFolders::Unread(saved),
            ) if self.tree.can_restore_folders() => saved.clone(),
            _ => self.tree.capture_folders(),
        }
    }

    /// Put the folders a relaunch handed over in the saved session: until
    /// they are open, the handoff file holds the only copy.
    pub(super) fn save_pending_folders(&self) -> Result<()> {
        // Asked first: finding the path reads the disk, before the first frame
        // when the relaunch has no folders to open.
        if self.saved_folders.is_none() {
            return Ok(());
        }
        let Some(path) = self.saved_session_path() else {
            return Ok(());
        };
        // The marks go into the same file, from other crofts too.
        let _turn = crate::session_state::hold_for_update(&path)?;
        let mut state = crate::session_state::SessionState::load(&path)
            .ok()
            .filter(|state| state.is_of(self.workspace_root()))
            .unwrap_or_else(|| {
                self.capture_session_state_with(false)
                    .without_unsaved_text()
                    .without_marks()
            });
        state.explorer = self.folders_to_save();
        state.save(&path)
    }

    fn poll_saved_folders(&mut self) -> bool {
        use crate::jobs::Poll;
        if self.workspace_load.is_some() {
            return false;
        }
        match self.saved_folders.take() {
            Some(SavedFolders::Waiting(state)) => {
                if self.tree.can_restore_folders() {
                    match self.tree.prepare_folders(state.clone()) {
                        Ok(job) => {
                            self.saved_folders = Some(SavedFolders::Reading {
                                saved: state,
                                job,
                                excludes: self.files_exclude.clone(),
                            })
                        }
                        Err(error) => {
                            crate::output::push(
                                "Explorer",
                                crate::output::OutputLevel::Warn,
                                &error.to_string(),
                            );
                            self.saved_folders = Some(SavedFolders::Unread(state));
                        }
                    }
                }
                false
            }
            Some(SavedFolders::Reading {
                saved,
                job,
                excludes,
            }) => {
                match job.poll() {
                    Poll::Pending => {
                        self.saved_folders = Some(SavedFolders::Reading {
                            saved,
                            job,
                            excludes,
                        });
                    }
                    Poll::Done(ready) if excludes == self.files_exclude => {
                        if let Some(stamps) = self.tree.install_folders(ready) {
                            self.fs_watch.seed_restored_folders(&self.tree, stamps);
                            return true;
                        }
                    }
                    // Read with excludes that have changed since.
                    Poll::Done(_) => self.saved_folders = Some(SavedFolders::Waiting(saved)),
                    Poll::Died => self.saved_folders = Some(SavedFolders::Unread(saved)),
                }
                false
            }
            unread_or_none => {
                self.saved_folders = unread_or_none;
                false
            }
        }
    }

    /// The saved marks sit on each file's lines on disk (a clean exit saves
    /// them there), but a tab hot exit brought back holds unsaved edits:
    /// carry its file's marks from the file on disk onto its own lines.
    pub(super) fn carry_saved_marks_onto_unsaved_tabs(
        &mut self,
        marks: &std::collections::HashMap<PathBuf, std::collections::BTreeSet<usize>>,
        breakpoints: &std::collections::HashMap<
            PathBuf,
            Vec<crate::session_state::SavedBreakpoint>,
        >,
    ) {
        let in_splits = self
            .editor_layout
            .inactive_groups_mut()
            .flat_map(|g| g.editors.iter_mut());
        for ed in self.editor.editors.iter_mut().chain(in_splits) {
            let Some(path) = ed.path.clone().filter(|_| ed.dirty) else {
                continue;
            };
            let set = marks.get(&path);
            let bps = breakpoints.get(&path);
            if set.is_none() && bps.is_none() {
                continue;
            }
            let Ok(bytes) = crate::widgets::editor::read_regular_text_bytes(&path) else {
                continue;
            };
            let (text, _, _) = ed.encoding.decode(&bytes);
            let disk = crate::widgets::editor::split_into_lines(&text);
            if let Some(set) = set {
                let carried = crate::widgets::editor::carry_marks(set, &disk, &ed.lines);
                ed.adopt_bookmarks(&path, Some(&carried));
            }
            if let Some(bps) = bps {
                let carried = crate::widgets::editor::carry_breakpoints(bps, &disk, &ed.lines);
                ed.adopt_breakpoints(&path, &carried);
            }
        }
    }

    /// Keep the cells an update relaunch could not put back (#1593)
    /// in a hot-exit backup of their own, which the next launch restores
    /// from as it would a killed croft's. Returns whether they are on disk.
    pub(super) fn hold_unrestored_tabs(
        &mut self,
        tabs: Vec<crate::session_state::OpenTabState>,
    ) -> bool {
        let tabs: Vec<_> = tabs.into_iter().map(|tab| (tab, None)).collect();
        tabs.is_empty() || self.hold_unrestored(tabs).is_some()
    }

    /// Keep `tabs`, each with its file's stamp, in a hot-exit backup of their own.
    /// Returns where that is.
    pub(super) fn hold_unrestored(
        &mut self,
        tabs: Vec<(
            crate::session_state::OpenTabState,
            Option<(std::time::SystemTime, u64)>,
        )>,
    ) -> Option<PathBuf> {
        let own = self.hot_exit_path()?;
        let path = crate::hot_exit::free_path_beside(&own)?;
        let backup = crate::hot_exit::Backup {
            workspace_root: self.workspace_root().to_path_buf(),
            buffers: tabs
                .into_iter()
                .map(|(tab, disk_stamp)| crate::hot_exit::Buffer { tab, disk_stamp })
                .collect(),
        };
        backup.save(&path).is_ok().then_some(path)
    }

    /// Reopen one captured tab, the update relaunch's or hot exit's (#862):
    /// its file at the saved cursor and scroll, with its unsaved text over
    /// what the file holds now. Returns the tab, with the cells of
    /// `tab` it could not put back (#1593), or `None` when there was nothing
    /// to bring back.
    pub(super) fn restore_open_tab(
        &mut self,
        tab: &crate::session_state::OpenTabState,
    ) -> Option<(&mut Editor, Vec<crate::sheet::SheetCellEdit>)> {
        let unsaved = tab.unsaved_text.as_deref().filter(|_| tab.dirty);
        let opened = tab
            .path
            .as_deref()
            .is_some_and(|p| self.editor.open_pinned(p).is_ok());
        let ed = if opened {
            let path = tab.path.as_deref();
            self.editor
                .editors
                .iter_mut()
                .find(|e| e.path.as_deref() == path)?
        } else if unsaved.is_some() {
            // An untitled buffer, or a file that can no longer be read
            // (deleted, permissions changed while the update ran): the
            // unsaved text is the only copy, so it comes back (below) as a
            // dirty tab rather than being dropped.
            self.editor.open_unreadable_tab(tab.path.clone())
        } else {
            return None;
        };
        if tab.table_viewer.is_some() {
            // Only its extension can put them back.
            return Some((ed, tab.sheet_cells.clone()));
        }
        if ed.sheet.is_some() {
            // A grid's edits go back into the grid (#1593); the text side
            // of a sheet tab is never its content.
            if let Some(text) = unsaved {
                ed.restore_sheet_text(text);
            }
            return Some((ed, tab.sheet_cells.clone()));
        }
        if tab.dirty && !tab.sheet_cells.is_empty() {
            // The cells of a workbook, from a croft that read it itself, which
            // `wait_for_tables` could not take.
            return Some((ed, tab.sheet_cells.clone()));
        }
        if let Some(text) = unsaved {
            // As an edit, not a bare assignment: the text is re-highlighted
            // (it kept the disk file's colours) and the LSP and the rest
            // resync to it. It also stamps the edit time auto save keys on.
            ed.restore_unsaved_text(text);
        }
        let max_row = ed.lines.len().saturating_sub(1);
        ed.cursor_row = tab.cursor_row.min(max_row);
        let max_col = ed.lines.get(ed.cursor_row).map_or(0, |l| l.chars().count());
        ed.cursor_col = tab.cursor_col.min(max_col);
        ed.scroll = tab.scroll;
        ed.scroll_col = tab.scroll_col;
        Some((ed, Vec::new()))
    }

    /// Whether formatting the current buffer is supported by an active server.
    /// Gates format-on-save so a file whose server advertises no formatter is
    /// saved directly rather than waiting on a reply that never mutates it.
    pub(super) fn editor_language_supports_formatting(&self) -> bool {
        self.editor_language_supports(crate::lsp::LspManager::language_supports_formatting)
    }

    /// Whether formatting `path` is supported by an active language server (#1089).
    pub(super) fn path_language_supports_formatting(&self, path: &Path) -> bool {
        let Some(lang) = self.lsp_language_for_path(path) else {
            return false;
        };
        self.lsp
            .manager
            .as_ref()
            .and_then(|lsp| lsp.language_supports_formatting(lang))
            .unwrap_or(false)
    }

    /// Whether `tab` should format before writing: the pref is on for its
    /// language scope, a formatter is available, and the tab is a real
    /// editable code file (not a diff/sheet/image preview).
    pub(super) fn tab_format_on_save_eligible(
        &self,
        tab: &crate::widgets::editor::Editor,
        supports_formatting: bool,
    ) -> bool {
        self.format_on_save_for(editor_scope_id(tab))
            && supports_formatting
            && tab.path.is_some()
            && tab.diff.is_none()
            && tab.sheet.is_none()
            && tab.image.is_none()
    }

    /// Whether `Cmd+S` should format before writing: the pref is on, a
    /// formatter is available, and the active tab is a real editable code file
    /// (not a diff/sheet/image preview). `supports_formatting` is passed in so
    /// the decision is pure and unit-testable.
    pub(super) fn format_on_save_eligible(&self, supports_formatting: bool) -> bool {
        self.tab_format_on_save_eligible(&self.editor, supports_formatting)
    }

    /// The formatter the settings name for `path` when croft does not run it
    /// (#1499), e.g. `biomejs.biome` for a TypeScript file.
    pub(super) fn foreign_formatter_for_path(&self, path: &Path, prettier: bool) -> Option<String> {
        let lang = self.lsp_language_for_path(path).map(|l| l.lsp_id());
        crate::default_formatter::foreign(
            self.default_formatter.as_deref(),
            &self.language_formatters,
            lang,
        )
        .filter(|f| !(prettier && f.eq_ignore_ascii_case("esbenp.prettier-vscode")))
        .map(str::to_owned)
    }

    /// The formatter the settings name for the active file when croft does
    /// not run it (#1499), e.g. `biomejs.biome` for a TypeScript file.
    /// `prettier` says croft formats the file with the project's own
    /// Prettier (#1255), so the Prettier extension named for it is not
    /// foreign.
    pub(super) fn foreign_formatter(&self, prettier: bool) -> Option<String> {
        self.editor
            .path
            .as_deref()
            .and_then(|p| self.foreign_formatter_for_path(p, prettier))
    }

    /// Save the active file as typed because the project formats it with
    /// `formatter`, which croft does not run (#1499): formatting it with
    /// the language server instead rewrites lines the project's formatter
    /// laid out. The first such save per formatter says why.
    pub(super) fn save_for_foreign_formatter(&mut self, formatter: String) {
        self.write_current_to_disk();
        let Some(path) = self.editor.path.clone() else {
            return;
        };
        if self.path_is_saved(&path) && self.foreign_formatters_noted.insert(formatter.clone()) {
            self.status = format!(
                "Saved {} without formatting: this project formats with {formatter}, which croft does not run",
                self.status_path(&path)
            );
        }
    }

    /// Arm the deferred write for the active tab, ahead of the format request
    /// whose reply will complete it.
    ///
    /// The latch holds one path because the manager tracks one
    /// `format_request_id`: arming a second file abandons the first reply, so
    /// simply overwriting the latch dropped the first file's save entirely,
    /// leaving it dirty and unwritten with nothing reported. Flush it here
    /// instead. It goes to disk unformatted, which is the honest outcome once
    /// its formatter reply can no longer arrive.
    pub(super) fn arm_deferred_save(&mut self) {
        let Some(path) = self.editor.path.clone() else {
            return;
        };
        let buffer_id = self.editor.tab_id;
        self.arm_deferred_save_for(path, Some(buffer_id), false);
    }

    /// Arm the deferred write for `(path, buffer_id)` ahead of its format
    /// request. When `automatic` is true (focus-change auto-save, #1089),
    /// completing the write uses auto-save semantics.
    pub(super) fn arm_deferred_save_for(
        &mut self,
        path: PathBuf,
        buffer_id: Option<u64>,
        automatic: bool,
    ) {
        self.auto_format_save_queue
            .retain(|(id, p, _)| match buffer_id {
                Some(bid) => *id != bid,
                None => p != &path,
            });
        let prev_auto = std::mem::take(&mut self.save_after_format_auto);
        let prev_buf = self.save_after_format_buffer.take();
        if let Some(pending) = std::mem::take(&mut self.save_after_format)
            && (pending != path
                || (prev_buf.is_some() && buffer_id.is_some() && prev_buf != buffer_id))
        {
            self.abandon_format_request();
            self.prettier_job = None;
            self.prettier_job_buffer = None;
            self.write_tab_to_disk_for(&pending, prev_buf, prev_auto);
        }
        self.save_after_format = Some(path);
        self.save_after_format_buffer = buffer_id;
        self.save_after_format_auto = automatic;
        self.format_save_deadline = Some(std::time::Instant::now() + FORMAT_ON_SAVE_TIMEOUT);
    }

    /// Write the deferred buffer to disk once its format reply has landed.
    /// A no-op unless [`Self::save`] or focus-change auto-save armed
    /// `save_after_format`.
    pub(super) fn complete_pending_save(&mut self) {
        self.format_save_deadline = None;
        let automatic = std::mem::take(&mut self.save_after_format_auto);
        let buffer_id = self.save_after_format_buffer.take();
        let Some(path) = std::mem::take(&mut self.save_after_format) else {
            return;
        };
        if automatic {
            self.write_tab_to_disk_for(&path, buffer_id, true);
        } else if self.editor.path.as_deref() == Some(path.as_path())
            && !self.editor.has_non_text_view()
            && buffer_id.is_none_or(|id| self.editor.tab_id == id)
        {
            // Write the tab the save was ASKED for. The reply can land long
            // after the user moved on, and `write_current_to_disk` targets
            // whatever is active — which wrote an unrequested file and left
            // this one dirty.
            self.write_current_to_disk();
        } else {
            self.write_tab_to_disk_for(&path, buffer_id, false);
        }
        // As in `save`: the file's other tabs hold the text just written.
        self.sync_symbol_views();
        if let Some((op, root)) = self.scm_after_format_save.take() {
            self.finish_scm_after_save(op, &root);
        }
        if self.save_after_format.is_none() {
            self.start_next_auto_format_save();
        }
    }

    /// Start the next queued focus-change save or Save All action, writing directly
    /// if its formatter is no longer available so no dirty buffer is dropped
    /// (#1089). Returns true when any format request or fallback write ran.
    pub(super) fn start_next_auto_format_save(&mut self) -> bool {
        let mut progressed = false;
        while let Some((buffer_id, path, automatic)) = self.auto_format_save_queue.pop_front() {
            let eligible = self
                .find_open_tab_for_format(&path, Some(buffer_id))
                .is_some_and(|e| {
                    e.dirty
                        && !e.scratch
                        && !e.has_non_text_view()
                        && !e.disk_conflict
                        && !e.deleted_on_disk()
                        && !e.encoding_loss
                        && !e.write_protected
                        && !e.merge.as_ref().is_some_and(|m| m.unresolved_count() > 0)
                        && !e.disk_changed_externally()
                });
            if !eligible {
                continue;
            }
            self.arm_deferred_save_for(path.clone(), Some(buffer_id), automatic);
            let prettier = self
                .find_open_tab_for_format(&path, Some(buffer_id))
                .and_then(prettier_for_tab)
                .is_some();
            let format = self
                .find_open_tab_for_format(&path, Some(buffer_id))
                .is_some_and(|tab| {
                    self.tab_format_on_save_eligible(
                        tab,
                        prettier || self.path_language_supports_formatting(&path),
                    ) && self.foreign_formatter_for_path(&path, prettier).is_none()
                });
            if self.start_save_actions(&path, buffer_id, automatic, format)
                || (format && self.start_format_document_for(path.clone(), Some(buffer_id)))
            {
                return true;
            }
            // Formatter stopped between queueing and starting: flush now so
            // the file still saves unformatted rather than hanging dirty.
            self.format_save_deadline = None;
            self.save_after_format = None;
            self.save_after_format_buffer = None;
            self.save_after_format_auto = false;
            self.write_tab_to_disk_for(&path, Some(buffer_id), automatic);
            self.sync_symbol_views();
            progressed = true;
        }
        progressed
    }

    /// The auto-save delay after the last edit, VS Code's
    /// `files.autoSaveDelay` default.
    pub(super) const AUTO_SAVE_DELAY: std::time::Duration = std::time::Duration::from_millis(1000);

    /// Write every dirty, conflict-free buffer whose last edit is older
    /// than the delay — the whole `files.autoSave: afterDelay` feature.
    /// Runs every frame; returns true when anything was saved so the
    /// caller redraws (dirty markers, badges, status).
    pub fn tick_auto_save(&mut self) -> bool {
        // `onFocusChange` fires on the transition, so the signature is
        // sampled every tick regardless of which modes are enabled.
        let focus_changed = self.note_focus_signature();
        let mut changed = false;
        if self.auto_save_on_focus_change && focus_changed {
            changed = self.sweep_auto_save(false);
        }
        if self.auto_save
            && !self
                .auto_save_retry_at
                .is_some_and(|at| std::time::Instant::now() < at)
        {
            changed |= self.sweep_auto_save(true);
        }
        changed
    }

    /// The terminal window croft runs in lost focus (#1622): alt-tab to the
    /// browser, another tmux window. With auto save "onWindowChange" (or
    /// `onFocusChange`) every dirty buffer is written now, the one being
    /// edited included, since the whole window is what lost focus; VS Code
    /// does the same. A `Cmd+K` leader waiting for its second key stops
    /// waiting, as VS Code's does when its window loses focus. Returns true
    /// when anything changed on screen.
    #[cold]
    #[inline(never)]
    pub fn on_window_focus_lost(&mut self) -> bool {
        let left_chord = self.cmd_k_leader.take().is_some();
        let reverted_theme = if self
            .list_picker
            .as_ref()
            .is_some_and(|p| p.purpose == crate::widgets::list_picker::ListPurpose::ColorTheme)
        {
            self.dismiss_list_picker();
            true
        } else {
            false
        };
        if !self.auto_save_on_focus_change {
            return left_chord || reverted_theme;
        }
        // An auto save: the caret lines keep their trailing whitespace,
        // since the user may be mid-word when they alt-tab away (#1455).
        self.sweep_dirty_buffers(false, false, true) || left_chord || reverted_theme
    }

    /// Sample the current focus (pane, active tab, active path) and report
    /// whether it moved since the last sample. The first sample never
    /// counts as a change, so launching croft writes nothing on its own.
    pub(super) fn note_focus_signature(&mut self) -> bool {
        let pane = match self.focus {
            Pane::Tree => 0usize,
            Pane::Editor => 1,
            Pane::Terminal => 2,
        };
        let tab = self.editor.active_index();
        // Compared in place: focus that stayed put copies nothing.
        let moved = match &self.last_focus_signature {
            None => false,
            Some((was_pane, was_tab, was_path)) => {
                (*was_pane, *was_tab) != (pane, tab) || *was_path != self.editor.path
            }
        };
        if moved || self.last_focus_signature.is_none() {
            self.last_focus_signature = Some((pane, tab, self.editor.path.clone()));
        }
        moved
    }

    /// The shared auto-save sweep. `require_delay` selects the mode:
    /// `afterDelay` waits out [`Self::AUTO_SAVE_DELAY`] since the last
    /// edit and writes every dirty buffer; `onFocusChange` writes
    /// immediately but skips the editor that currently HAS focus (it has
    /// not lost it yet). Returns true when anything changed on screen.
    pub(super) fn sweep_auto_save(&mut self, require_delay: bool) -> bool {
        let skip_active = !require_delay && self.focus == Pane::Editor;
        self.sweep_dirty_buffers(require_delay, skip_active, true)
    }

    /// Write every dirty buffer the auto-save rules allow, in every split,
    /// leaving the active tab alone when `skip_active`. Shared by the
    /// auto-save sweep and File: Save All (#852). `automatic` is the
    /// auto-save sweep, whose writes spare the caret lines' trailing
    /// whitespace; Save All's are explicit saves (#1455).
    pub(super) fn sweep_dirty_buffers(
        &mut self,
        require_delay: bool,
        skip_active: bool,
        automatic: bool,
    ) -> bool {
        // Each saved tab's own map rides along (#349): the recorder must not
        // look it up by path afterwards, since a split can hold the same file
        // in a second buffer with a different map.
        let mut saved_paths: Vec<(PathBuf, crate::provenance::Provenance, Option<Vec<u8>>)> =
            Vec::new();
        // And each saved tab's text, for a server whose didSave carries it
        // (#854).
        let mut saved_texts: Vec<String> = Vec::new();
        // The tabs of a file with a symbol tab mirror each other (#369), so
        // they hold one text: the first write saves them all, and writing a
        // second would read the first as an external change. Settle them
        // before the sweep (which may close a symbol tab, so before any tab
        // index is taken) and mark the rest clean after it. A file live in a
        // collab session is not mirrored, so each of its tabs saves itself:
        // on the owner the second write then meets the first one's stamp and
        // reports a disk conflict, as two split panes of a live file do.
        let settled = self.sync_symbol_views();
        let mirrored: Vec<PathBuf> = self
            .shared_buffer_paths()
            .into_iter()
            .filter(|p| !self.symbol_path_is_live(p))
            .collect();
        // The tab that still holds focus is not saved by the focus-change
        // mode: only buffers that LOST focus are written. Save All skips it
        // too, having just saved it the explicit way.
        let keep_focused = skip_active.then(|| self.editor.active_index());
        // Collab guests never write shared (workspace) files; the session
        // owner is the single writer (docs/MULTIPLAYER.md, Phase D).
        let guest = self.is_collab_guest();
        let root = self.tree.root.clone();
        let pending_format = self.save_after_format.clone();
        let pending_format_buf = self.save_after_format_buffer;
        let queued_format = self.auto_format_save_queue.clone();
        let due = |e: &crate::widgets::editor::Editor| {
            e.dirty
                && e.path.is_some()
                // A scratch tab's path is its label (#951): one stray
                // keystroke wrote a file named after the tab.
                && !e.scratch
                // Preview-kind edits (hex bytes, sheet cells) are
                // EXPLICIT-save only: an automatic write mid-edit could
                // land a half-updated byte sequence, and the serialising
                // kinds normalise quoting the user did not ask to touch.
                // (They also never set last_edit_at, so this guard makes
                // an implicit exclusion structural - #191 review.)
                && !e.has_non_text_view()
                && !e.disk_conflict
                // A file deleted on disk stays deleted until the user saves
                // it (#900): a checkout or `git stash` may have meant it.
                && !(automatic && e.markdown_preview.as_ref().is_some_and(|m| m.notebook_editing.is_some()))
                && !(automatic && e.deleted_on_disk())
                // A latched encoding refusal: only an explicit Cmd+S can
                // consent to the lossy write, so retrying here would just
                // re-refuse every tick.
                && !e.encoding_loss
                // A file the user can't write, or protected from writes,
                // is only ever saved on an explicit Cmd+S (#1379).
                && !e.write_protected
                // A merge with conflicts still open: its Result holds only
                // the base text there, and writing it would drop both
                // sides from disk. Complete Merge (or an explicit Cmd+S) is
                // the user's call.
                && !e.merge.as_ref().is_some_and(|m| m.unresolved_count() > 0)
                && !(guest
                    && e.path
                        .as_ref()
                        .is_some_and(|p| collab_file_key(&root, p).is_some()))
                // Do not overwrite a buffer whose format-on-save reply is
                // already in flight or queued (#1089). An automatic write
                // spares the file's other splits too: the deferred write
                // would meet the disk they changed and report a conflict
                // croft caused itself.
                && !(pending_format.as_deref() == e.path.as_deref()
                    && (automatic || pending_format_buf.is_none_or(|id| id == e.tab_id)))
                && !queued_format.iter().any(|(id, p, _)| {
                    *id == e.tab_id || (automatic && e.path.as_ref() == Some(p))
                })
                && (!require_delay
                    || e.last_edit_at
                        .is_some_and(|t| t.elapsed() >= Self::AUTO_SAVE_DELAY))
        };
        // Focus-change (and window-focus-lost) auto-saves run Format on Save
        // when enabled and a formatter is available (#1089), matching VS Code.
        // `afterDelay` (`require_delay == true`) deliberately skips formatting.
        let mut to_format: Vec<(u64, PathBuf)> = Vec::new();
        let mut foreign_notes: Vec<(PathBuf, String)> = Vec::new();
        if !require_delay {
            let mut collect = |editors: &[crate::widgets::editor::Editor], skip: Option<usize>| {
                for (i, e) in editors.iter().enumerate() {
                    if Some(i) == skip || !due(e) {
                        continue;
                    }
                    let Some(path) = e.path.as_ref() else {
                        continue;
                    };
                    if to_format
                        .iter()
                        .any(|(id, p)| *id == e.tab_id || (mirrored.contains(p) && p == path))
                        || e.disk_changed_externally()
                    {
                        continue;
                    }
                    let actions = !self.save_action_kinds(e, automatic).is_empty();
                    if !automatic && !actions {
                        continue;
                    }
                    let prettier = prettier_for_tab(e).is_some();
                    let supports = prettier || self.path_language_supports_formatting(path);
                    if !actions && !self.tab_format_on_save_eligible(e, supports) {
                        continue;
                    }
                    if !actions
                        && let Some(formatter) = self.foreign_formatter_for_path(path, prettier)
                    {
                        if !foreign_notes.iter().any(|(p, _)| p == path) {
                            foreign_notes.push((path.clone(), formatter));
                        }
                        continue;
                    }
                    to_format.push((e.tab_id, path.clone()));
                }
            };
            collect(&self.editor.editors, keep_focused);
            for group in self.editor_layout.inactive_groups() {
                collect(&group.editors, None);
            }
        }
        let mut conflicted: Vec<PathBuf> = Vec::new();
        // "name (encoding)" per refused tab: the refusal message names each
        // tab's OWN encoding, which need not be the active tab's.
        let mut lossy: Vec<String> = Vec::new();
        let mut lossy_paths: Vec<PathBuf> = Vec::new();
        let mut had_error = false;
        let cleanup = self.save_cleanup;
        let langs = &self.language_prefs;
        let mut sweep = |editors: &mut [crate::widgets::editor::Editor], skip: Option<usize>| {
            for (i, e) in editors
                .iter_mut()
                .enumerate()
                .filter(|(i, e)| Some(*i) != skip && due(e))
            {
                let _ = i;
                if to_format.iter().any(|(id, p)| {
                    *id == e.tab_id
                        || (mirrored.contains(p) && e.path.as_deref() == Some(p.as_path()))
                }) {
                    continue;
                }
                if e.path.as_ref().is_some_and(|p| {
                    mirrored.contains(p) && saved_paths.iter().any(|(q, ..)| q == p)
                }) {
                    continue;
                }
                // `save_to_disk` re-checks the disk and flags (never
                // overwrites) an external change; auto save must not
                // arm the force-overwrite path an explicit Cmd+S offers.
                e.save_cleanup = save_cleanup_in(langs, cleanup, editor_scope_id(e));
                let saved = if automatic {
                    e.auto_save_to_disk()
                } else {
                    e.save_to_disk()
                };
                match saved {
                    Ok(crate::widgets::editor::SaveOutcome::Saved) => {
                        if let Some(p) = e.path.clone() {
                            // The bytes this editor just wrote, so the
                            // recorder can tell whether they are still the
                            // ones on disk when its worker reads (#349).
                            saved_paths.push((p, e.provenance_to_record(), e.bytes_for_disk()));
                            saved_texts.push(e.document_text());
                        }
                    }
                    // The latch also removes the tab from `due`, so this is
                    // the ONLY chance to tell the user: the FS sweep's
                    // prompt fires on the transition into disk_conflict,
                    // which this save just consumed.
                    // A mirrored sibling holds the same text and stamp, so it
                    // meets the same outcome: each file is reported once.
                    Ok(crate::widgets::editor::SaveOutcome::DiskConflict) => {
                        if let Some(p) = e.path.clone()
                            && !conflicted.contains(&p)
                        {
                            conflicted.push(p);
                        }
                    }
                    // Same transition-only reporting as the conflict arm:
                    // the latch just set removes the tab from `due`, so
                    // this tick is the one chance to say why it stopped
                    // saving. Never arms the lossy write — consent is the
                    // explicit path's alone.
                    // The refusal set `write_protected`, which keeps the
                    // tab out of `due`: the lock on its tab says why.
                    Ok(crate::widgets::editor::SaveOutcome::WriteProtected) => {}
                    Ok(crate::widgets::editor::SaveOutcome::EncodingLoss) => {
                        if let Some(p) = e.path.as_ref()
                            && !lossy_paths.contains(p)
                            && let Some(name) = p.file_name()
                        {
                            lossy_paths.push(p.clone());
                            lossy.push(format!(
                                "{} ({})",
                                name.to_string_lossy(),
                                e.encoding.name()
                            ));
                        }
                    }
                    Err(_) => {
                        had_error = true;
                    }
                }
            }
        };
        sweep(&mut self.editor.editors, keep_focused);
        for group in self.editor_layout.inactive_groups_mut() {
            sweep(&mut group.editors, None);
        }
        if automatic {
            if had_error {
                self.auto_save_retry_at = Some(std::time::Instant::now() + Self::AUTO_SAVE_DELAY);
            } else if !skip_active {
                self.auto_save_retry_at = None;
            }
        }
        if !saved_paths.is_empty() {
            self.sync_symbol_views();
        }
        let had_conflicts = !conflicted.is_empty();
        if had_conflicts {
            self.prompt_disk_conflict(conflicted);
        }
        let had_lossy = !lossy.is_empty();
        if had_lossy {
            // The status line, not the modal prompt: nothing was lost and
            // nothing is racing, so an auto-save refusal must not steal the
            // keyboard mid-typing burst.
            self.status = format!(
                "Auto save paused for {}: the buffer has characters the encoding cannot represent - open the tab and press Cmd+S to resolve",
                lossy.join(", ")
            );
        }
        for (path, formatter) in foreign_notes {
            if self.path_is_saved(&path) && self.foreign_formatters_noted.insert(formatter.clone())
            {
                self.status = format!(
                    "Saved {} without formatting: this project formats with {formatter}, which croft does not run",
                    self.status_path(&path)
                );
            }
        }
        let mut started_format = false;
        if !to_format.is_empty() {
            for (buf_id, path) in to_format {
                let in_flight = self.pending_format_save_matches(&path, Some(buf_id));
                if !in_flight
                    && !self
                        .auto_format_save_queue
                        .iter()
                        .any(|(id, _, _)| *id == buf_id)
                {
                    self.auto_format_save_queue
                        .push_back((buf_id, path, automatic));
                }
            }
            if self.save_after_format.is_none() {
                started_format = self.start_next_auto_format_save();
            }
        }
        if saved_paths.is_empty() {
            // A conflict-only (or refusal-only) or format-started tick still
            // changed the UI: returning false would defer it to the next
            // incidental redraw.
            return settled || had_conflicts || had_lossy || started_format;
        }
        // Mirror the explicit-save path: a config file written by auto save
        // must take effect exactly like one written by Cmd+S — including one
        // saved in a background tab or an inactive split.
        for (path, ..) in &saved_paths {
            self.reload_config_for_path(path);
            self.check_saved_file(path);
            self.invalidate_blame_for(path);
            self.refresh_dependencies_if_manifest(path);
        }
        if let Some(lsp) = self.lsp.manager.as_ref() {
            for ((path, ..), text) in saved_paths.iter().zip(saved_texts) {
                lsp.save_doc(path.clone(), text);
            }
        }
        for (path, seats, described) in saved_paths {
            self.record_history_snapshot_of(&path, seats, described);
        }
        true
    }

    /// Resolve pending notebook edits before comparing duplicate buffers or
    /// deciding which tabs to write.
    fn commit_notebook_edits(&mut self, only: Option<usize>) {
        if let Some(idx) = only {
            if let Some(ed) = self.editor.editors.get_mut(idx) {
                ed.commit_notebook_edit();
            }
            return;
        }
        let others = self
            .editor_layout
            .inactive_groups_mut()
            .flat_map(|g| g.editors.iter_mut());
        for ed in self.editor.editors.iter_mut().chain(others) {
            ed.commit_notebook_edit();
        }
    }

    /// File: Save All (#852, `Cmd+Opt+S` / `Ctrl+Alt+S`): the active tab
    /// saves with formatting, hex and sheet edits, but cannot confirm a
    /// workbook warning. Every other dirty buffer in every split
    /// is written by the auto-save rules, which leave a tab that must not
    /// be written blind (a disk conflict, a lossy encoding, an unresolved
    /// merge, a hex or sheet edit) to its own `Cmd+S`.
    pub(super) fn save_all(&mut self) {
        self.commit_notebook_edits(None);
        let before = self.unsaved_count();
        if before == 0 {
            self.status = String::from("Save All: nothing to save");
            return;
        }
        // A scratch tab (#951) has nothing to save, nor a refusal to report.
        if self.editor.dirty && !self.editor.scratch {
            self.save_active_tab(false);
            self.sync_symbol_views();
        }
        let active_status = self.status.clone();
        self.sweep_dirty_buffers(false, true, false);
        // A format-on-save write lands with its formatter reply: it is on
        // its way, not left behind.
        let pending = self
            .save_after_format
            .clone()
            .map(|path| self.status_path(&path));
        let left = self
            .unsaved_count()
            .saturating_sub(usize::from(pending.is_some()));
        if self.source_save.is_some() {
            let queued = self.auto_format_save_queue.len().min(left);
            let skipped = left - queued;
            self.status = if skipped == 0 {
                format!(
                    "Save All: running source actions for {} of {before} editors",
                    queued + 1
                )
            } else {
                format!("Save All: running source actions, {skipped} still need a manual save")
            };
            return;
        }
        let active_refusal = if self.editor.dirty && !self.editor.scratch {
            active_status
        } else {
            String::new()
        };
        self.status = save_all_summary(before, left, pending.as_deref(), active_refusal);
    }

    pub(super) fn toggle_auto_save(&mut self) {
        self.auto_save = !self.auto_save;
        self.status = if self.auto_save {
            String::from("Auto Save: on")
        } else {
            String::from("Auto Save: off")
        };
        if !cfg!(test) {
            self.report_unsaved_setting(crate::prefs::save_auto_save(self.auto_save));
        }
    }

    /// Flip `files.autoSave: onFocusChange` and persist it, like
    /// [`Self::toggle_auto_save`] does for the delay mode.
    pub(super) fn toggle_auto_save_on_focus_change(&mut self) {
        self.auto_save_on_focus_change = !self.auto_save_on_focus_change;
        self.status = if self.auto_save_on_focus_change {
            String::from("Auto Save on Focus Change: on")
        } else {
            String::from("Auto Save on Focus Change: off")
        };
        if !cfg!(test) {
            self.report_unsaved_setting(crate::prefs::save_auto_save_on_focus_change(
                self.auto_save_on_focus_change,
            ));
        }
    }

    pub(super) fn save(&mut self) {
        if self.editor.diff.is_some() && self.save_diff_buffer() {
            return;
        }
        self.save_active_tab(true);
        // The saved text is every same-file tab's text: settle them now, so
        // none reads as dirty or as changed on disk before the next tick
        // (#369). A format-on-save write lands later and settles them in
        // `complete_pending_save`.
        self.sync_symbol_views();
    }

    /// Save only the active tab; its same-file siblings are left as they
    /// are. Only the explicit Save command can confirm a warning about it.
    fn save_active_tab(&mut self, direct_save: bool) {
        self.editor.commit_notebook_edit();
        // A hex tab with pending overwrites saves through its own byte
        // path (#173) — never `write_buffer_to_disk`, whose #185 guard
        // refuses every preview kind. Same disk-conflict double-press
        // contract as text saves.
        if self.editor.hex.as_ref().is_some_and(|v| v.has_edits()) {
            use crate::widgets::editor::SaveOutcome;
            let force = std::mem::take(&mut self.force_save_armed);
            match self.editor.hex_save(force) {
                Ok(SaveOutcome::Saved) => {
                    self.status = self.editor.status.clone();
                    self.after_write();
                }
                Ok(SaveOutcome::DiskConflict) => {
                    self.force_save_armed = true;
                    let name = self
                        .editor
                        .path
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_default();
                    let save = Self::save_chord_label();
                    self.status = format!(
                        "{name} changed on disk since you opened it - press {save} again to overwrite the changed bytes"
                    );
                }
                Ok(_) => unreachable!("hex_save reports Saved or DiskConflict"),
                Err(e) => self.status = format!("Save failed: {e}"),
            }
            return;
        }
        // A cell still being typed into is part of the save (#1140): commit
        // it the way Enter does, so it reaches the file.
        self.editor.commit_cell();
        // A CSV/TSV sheet with grid edits saves through its own
        // serialisation path (#177), same shape as the hex branch above.
        if self.editor.sheet.as_ref().is_some_and(|v| v.dirty) {
            use crate::widgets::editor::SaveOutcome;
            let force = std::mem::take(&mut self.force_save_armed) && direct_save;
            let by_program = self
                .editor
                .sheet
                .as_ref()
                .is_some_and(|v| v.program.is_some());
            let saved = if by_program {
                match self.save_table_cells(force, direct_save) {
                    Some(outcome) => outcome,
                    // It is on its way.
                    None => return,
                }
            } else {
                self.editor.sheet_save(force)
            };
            match saved {
                Ok(SaveOutcome::Saved) => {
                    self.status = self.editor.status.clone();
                    self.after_write();
                }
                Ok(SaveOutcome::DiskConflict) => {
                    self.force_save_armed = true;
                    let name = self
                        .editor
                        .path
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_default();
                    let save = Self::save_chord_label();
                    self.status = format!(
                        "{name} changed on disk since you opened it - press {save} again to overwrite"
                    );
                }
                Ok(SaveOutcome::WriteProtected) if direct_save => self.prompt_write_protected(),
                Ok(SaveOutcome::WriteProtected) => {
                    self.status =
                        String::from("It is write-protected. Save it on its own to confirm.");
                }
                Ok(SaveOutcome::EncodingLoss) => unreachable!("sheet saves do not transcode text"),
                Err(e) => self.status = format!("Save failed: {e}"),
            }
            return;
        }
        // A preview tab has nothing to save (and #185: letting the write
        // proceed truncated the previewed file). Friendly no-op here; the
        // choke-point guard in `write_buffer_to_disk` backstops every
        // other path.
        if self.editor.has_non_text_view() {
            // An editable grid or hex view with nothing to write isn't a
            // preview (#1140).
            let editable = self.editor.sheet.as_ref().is_some_and(|v| v.editable())
                || self.editor.hex.is_some();
            self.status = if self
                .editor
                .hex
                .as_ref()
                .is_some_and(|v| v.pending_nibble.is_some())
            {
                String::from("Type the byte's second hex digit, then save")
            } else if editable {
                String::from("No changes to save")
            } else {
                String::from("Nothing to save: this tab is a read-only preview")
            };
            return;
        }
        // An untitled buffer (#1580) has nowhere to go yet: Save is Save As,
        // as in VS Code.
        if self.editor.path.is_none() && self.editor.diff.is_none() {
            self.open_save_as_prompt();
            return;
        }
        // A scratch tab's path is only its label (#951): writing it made a
        // file named `stats.py @ 4affdca` or `Search: mean` in croft's
        // working directory. Pressed from habit, so it says rather than asks.
        if self.editor.scratch {
            self.status = String::from(crate::widgets::editor::SCRATCH_SAVE_REFUSAL);
            return;
        }
        // Guests in a collab session never write shared files: the owner is
        // the single writer, so the FS watcher and history snapshots see one
        // author. The guest's edits already flowed to the owner as ops.
        // Except a file whose bootstrap gave up (no owner answered): the
        // guest is its only author, and refusing meant the work could never
        // persist anywhere. Same when there is NO session at all (relay
        // link down, reconnect pending): with nobody to defer to, blocking
        // strands the offline work in RAM for the whole outage. And when
        // the owner left (#1147): there is nobody to save for this guest.
        if self.owner_saves_active_file() {
            if self.editor.path.as_ref().is_some_and(|p| !p.exists()) {
                self.open_save_as_prompt();
                self.status = String::from(
                    "Shared file no longer exists on disk — use Save As to keep your edits",
                );
            } else if self
                .editor
                .path
                .as_ref()
                .is_some_and(|p| collab_file_key(&self.tree.root, p).is_none())
            {
                // Opened by a link from elsewhere: this tab is not the live
                // copy, so its edits reach nobody.
                self.status = String::from(
                    "Shared file: only the session owner can save it (open it from the shared folder to edit it live)",
                );
            } else {
                self.status = String::from(
                    "Shared file: the session owner saves (your edits are already live)",
                );
            }
            return;
        }
        // A save refused for want of permission arms the sudo route for the
        // next Cmd+S of that file (#1379).
        if self
            .sudo_save_armed
            .take()
            .is_some_and(|p| self.editor.path.as_ref() == Some(&p))
        {
            self.save_with_sudo();
            return;
        }
        // A previously-refused save arms a one-shot override: the very next
        // Cmd+S overwrites the external change. Consume it here so it never
        // lingers past the press it was meant for.
        if std::mem::take(&mut self.force_save_armed) {
            use crate::widgets::editor::SaveOutcome;
            let scope = editor_scope_id(&self.editor);
            self.editor.save_cleanup =
                save_cleanup_in(&self.language_prefs, self.save_cleanup, scope);
            match self.editor.save_to_disk_force() {
                Ok(SaveOutcome::Saved) => self.after_text_save(),
                // Overwriting the external change was consented to; mangling
                // the buffer's characters was not. Route the refusal through
                // the same prompt-and-rearm as a plain save, keeping the
                // overwrite consent so the NEXT Cmd+S resolves both at once.
                Ok(SaveOutcome::EncodingLoss) => {
                    self.force_save_armed = true;
                    self.prompt_encoding_loss();
                }
                Ok(SaveOutcome::WriteProtected) => {
                    self.force_save_armed = true;
                    self.prompt_write_protected();
                }
                Ok(SaveOutcome::DiskConflict) => {
                    unreachable!("force save never reports a conflict")
                }
                Err(e) => self.report_save_error(e),
            }
            return;
        }
        // Saved again while the formatter has still not answered: write now
        // rather than wait on it a second time (#1491).
        if self
            .editor
            .path
            .as_deref()
            .is_some_and(|p| self.pending_format_save_matches(p, Some(self.editor.tab_id)))
        {
            self.save_after_format_auto = false;
            self.save_without_formatting("saved again before the formatter answered");
            return;
        }
        self.format_and_save(self.editor_language_supports_formatting());
    }

    /// The write at the end of a save: with format on save on and a
    /// formatter for the file, defer it until the format reply arrives
    /// (`drain_lsp_format`, or `drain_prettier_format`, calls
    /// `complete_pending_save`), unless the project names a formatter croft
    /// does not run (#1499).
    pub(super) fn format_and_save(&mut self, supports_formatting: bool) {
        let prettier = prettier_for_tab(&self.editor).is_some();
        if !self.save_action_kinds(&self.editor, false).is_empty()
            && let Some(path) = self.editor.path.clone()
        {
            let format = self.format_on_save_eligible(prettier || supports_formatting)
                && self.foreign_formatter(prettier).is_none();
            self.arm_deferred_save();
            if self.start_save_actions(&path, self.editor.tab_id, false, format) {
                return;
            }
            if format {
                self.start_format_document();
            } else {
                self.complete_pending_save();
            }
            return;
        }
        if self.format_on_save_eligible(prettier || supports_formatting) {
            if let Some(formatter) = self.foreign_formatter(prettier) {
                self.save_for_foreign_formatter(formatter);
                return;
            }
            self.arm_deferred_save();
            self.start_format_document();
            return;
        }
        self.write_current_to_disk();
    }

    /// Tell the language servers the focused file hit the disk. rust-analyzer
    /// re-runs its check-on-save (`cargo check`, which produces the Rust
    /// PROBLEMS entries) only on `textDocument/didSave`; without this the
    /// panel never refreshes after a save (issue #37).
    pub(super) fn lsp_notify_saved(&mut self) {
        if let (Some(lsp), Some(path)) = (self.lsp.manager.as_ref(), self.editor.path.clone()) {
            lsp.save_doc(path, self.editor.document_text());
        }
    }

    /// Save the open tab for `(path, buffer_id)` using explicit or auto-save
    /// semantics (#1089, #1455). When `buffer_id` is `Some`, matches only that
    /// exact tab instance so another split's clean copy cannot shadow a dirty
    /// split.
    pub(super) fn write_tab_to_disk_for(
        &mut self,
        path: &std::path::Path,
        buffer_id: Option<u64>,
        automatic: bool,
    ) {
        use crate::widgets::editor::SaveOutcome;
        // The editable buffer, not a diff or preview of the same file, which
        // carries its path but refuses to be saved (#993).
        let found = self
            .editor_layout
            .all_groups_mut(&mut self.editor)
            .flat_map(|g| g.editors.iter_mut())
            .find(|e| match buffer_id {
                Some(id) => {
                    e.tab_id == id
                        && !e.has_non_text_view()
                        && e.path.as_deref().is_some_and(|p| {
                            p == path
                                || p.canonicalize().ok().is_some_and(|cp| {
                                    path.canonicalize().ok().as_deref() == Some(cp.as_path())
                                })
                        })
                }
                None => e.path.as_deref() == Some(path) && !e.has_non_text_view(),
            });
        let Some(editor) = found else {
            // The tab was closed while the formatter was thinking; there is no
            // buffer left to write and the disk file is untouched.
            self.status = String::from("Save skipped: the tab was closed");
            return;
        };
        let scope = editor_scope_id(editor);
        editor.save_cleanup = save_cleanup_in(&self.language_prefs, self.save_cleanup, scope);
        let outcome = if automatic {
            editor.auto_save_to_disk()
        } else {
            editor.save_to_disk()
        };
        match outcome {
            Ok(SaveOutcome::Saved) => {
                let seats = editor.provenance_to_record();
                let described = editor.bytes_for_disk();
                let text = editor.document_text();
                self.status = editor.status.clone();
                self.record_history_snapshot_of(path, seats, described);
                if let Some(lsp) = self.lsp.manager.as_ref() {
                    lsp.save_doc(path.to_path_buf(), text);
                }
                self.reload_config_for_path(path);
                self.check_saved_file(path);
                self.invalidate_blame_for(path);
                self.refresh_dependencies_if_manifest(path);
            }
            Ok(SaveOutcome::DiskConflict) => {
                let save = Self::save_chord_label();
                let compare = Self::compare_saved_chord_label();
                self.status = format!(
                    "{} changed on disk since you opened it - open the tab and press {save} twice to overwrite, or {compare} to compare with saved",
                    path.display()
                );
            }
            Ok(SaveOutcome::EncodingLoss) => {
                // Both callers route a still-focused tab to
                // `write_current_to_disk`, which arms the press-again consent
                // itself; this function only ever runs for a tab the user
                // moved away from, and such a tab never gets lossy consent —
                // resolving needs it back in front of them.
                self.status = format!(
                    "{} not saved: it has characters {} cannot represent - open the tab and press Cmd+S to resolve",
                    path.display(),
                    editor.encoding.name()
                );
            }
            Ok(SaveOutcome::WriteProtected) => {
                self.status = format!(
                    "{} not saved: it is write-protected - open the tab and press Cmd+S twice to overwrite it",
                    path.display()
                );
            }
            Err(e) => self.status = format!("Save failed: {e}"),
        }
    }

    /// Platform-native spelling of the Save shortcut for status messages (#993).
    pub(super) const fn save_chord_label() -> &'static str {
        if cfg!(target_os = "macos") {
            "Cmd+S"
        } else {
            "Ctrl+S"
        }
    }

    /// Platform-native spelling of Compare Active File with Saved for status
    /// messages (#993).
    pub(super) const fn compare_saved_chord_label() -> &'static str {
        if cfg!(target_os = "macos") {
            "Cmd+K Cmd+D"
        } else {
            "Ctrl+K Ctrl+D"
        }
    }

    /// Switch the active buffer's encoding to `enc` and save its current text
    /// to disk (dirty or clean), keeping unsaved edits intact (#1088).
    pub(super) fn save_with_encoding(&mut self, enc: &'static encoding_rs::Encoding) {
        // An override from an earlier Save does not authorize a conversion.
        self.sudo_save_armed = None;
        self.force_save_armed = false;
        self.editor.overwrite_protected_armed = false;
        self.save_with_encoding_inner(enc, false);
    }

    /// Cancel any in-flight format request and deferred save targeting
    /// `(path, buffer_id)` without running an ordinary save (#1088). Prevents
    /// a stale LSP or Prettier reply from rewriting and re-saving a buffer
    /// after Save with Encoding converts it. Returns true if an active
    /// deferred save slot was freed.
    fn cancel_pending_format_save_for(&mut self, path: &Path, buffer_id: u64) -> bool {
        self.auto_format_save_queue
            .retain(|(id, p, _)| *id != buffer_id && p != path);
        let matches_pending = self.pending_format_save_matches(path, Some(buffer_id));
        if matches_pending {
            self.abandon_format_request();
            self.prettier_job = None;
            self.prettier_job_buffer = None;
            self.save_after_format = None;
            self.save_after_format_buffer = None;
            self.save_after_format_auto = false;
            self.format_save_deadline = None;
            self.scm_after_format_save = None;
        } else {
            if self.format_request_id.is_some()
                && (self.format_request_buffer == Some(buffer_id)
                    || (self.format_request_buffer.is_none()
                        && self.format_request_held_path.as_deref() == Some(path)))
            {
                self.abandon_format_request();
            }
            if self.prettier_job.as_ref().is_some_and(|j| {
                j.path == path && self.prettier_job_buffer.is_none_or(|b| b == buffer_id)
            }) {
                self.prettier_job = None;
                self.prettier_job_buffer = None;
            }
        }
        matches_pending
    }

    fn save_with_encoding_inner(&mut self, enc: &'static encoding_rs::Encoding, force: bool) {
        use crate::widgets::editor::SaveOutcome;
        if self.owner_saves_active_file() {
            self.status =
                String::from("Only the session owner can change file encoding on a shared file");
            return;
        }
        if self.editor.has_non_text_view() {
            self.status = String::from("Save with Encoding works on text tabs");
            return;
        }
        let Some(path) = self.editor.path.clone().filter(|_| !self.editor.scratch) else {
            self.editor.set_encoding(enc);
            self.open_save_as_prompt();
            self.status = format!("Encoding set to {} (will apply when saved)", enc.name());
            return;
        };
        let active_buf = self.editor.tab_id;
        match self.editor.save_with_encoding(enc, force) {
            Ok(SaveOutcome::Saved) => {
                let freed_slot = self.cancel_pending_format_save_for(&path, active_buf);
                self.after_text_save();
                if freed_slot && self.save_after_format.is_none() {
                    self.start_next_auto_format_save();
                }
                self.status = format!("Saved {} with {}", self.status_path(&path), enc.name());
            }
            Ok(SaveOutcome::EncodingLoss) => {
                let bad = self.editor.unmappable_chars_for(enc);
                if bad.is_empty() {
                    self.status = String::from(
                        "Not saved: buffer contains replacement characters (\u{fffd}) from a lossy decode",
                    );
                } else {
                    let chars: Vec<String> = bad.iter().map(char::to_string).collect();
                    self.status = format!(
                        "Not saved: {} cannot represent {} — choose UTF-8 or UTF-16",
                        enc.name(),
                        chars.join(" ")
                    );
                }
            }
            Ok(SaveOutcome::DiskConflict) => {
                self.status = format!(
                    "{} changed on disk. Use {} to compare before changing encoding.",
                    self.status_path(&path),
                    Self::compare_saved_chord_label()
                );
            }
            Ok(SaveOutcome::WriteProtected) => {
                self.status = format!(
                    "{} is write-protected. Use Save As to write a copy.",
                    self.status_path(&path)
                );
            }
            // A retry via sudo would write the original encoding after rollback.
            Err(e) => self.status = format!("Could not save as {}: {e}", enc.name()),
        }
        if self.save_after_format.is_none() {
            self.start_next_auto_format_save();
        }
    }

    /// `U` in the lossy-save modal for an unmappable legacy encoding: convert
    /// and save the active buffer as UTF-8 instead of losing characters (#1088).
    pub(super) fn confirm_save_as_utf8(&mut self) {
        if self
            .pending_lossy_save
            .as_ref()
            .is_none_or(|asked| asked.chars.is_empty())
        {
            return;
        }
        if !self.take_lossy_save_for_active_tab() {
            return;
        }
        let force = std::mem::take(&mut self.force_save_armed);
        self.save_with_encoding_inner(encoding_rs::UTF_8, force);
    }

    /// What every save does once the active tab's file is written, whatever
    /// view it was saved from: local history, checks, blame, dependencies.
    fn after_write(&mut self) {
        if let Some(path) = self.editor.path.clone() {
            let seats = self.editor.provenance_to_record();
            let described = self.editor.bytes_for_disk();
            self.after_write_of(&path, seats, described);
        }
    }

    /// [`Self::after_write`] for a tab that may not be the active one.
    pub(super) fn after_write_of(
        &mut self,
        path: &Path,
        seats: crate::provenance::Provenance,
        described: Option<Vec<u8>>,
    ) {
        self.record_history_snapshot_of(path, seats, described);
        self.check_saved_file(path);
        self.invalidate_blame_for(path);
        self.refresh_dependencies_if_manifest(path);
    }

    /// Run the same post-write hooks for ordinary saves, explicit conflict
    /// overrides and changes of encoding. Each has committed the active tab.
    fn after_text_save(&mut self) {
        self.status = self.editor.status.clone();
        if self.editor.path.is_some() {
            let active_buf = self.editor.tab_id;
            self.auto_format_save_queue
                .retain(|(id, _, _)| *id != active_buf);
        }
        self.after_write();
        self.lsp_notify_saved();
        self.reload_config_if_needed();
    }

    pub(super) fn write_current_to_disk(&mut self) {
        use crate::widgets::editor::SaveOutcome;
        let scope = editor_scope_id(&self.editor);
        self.editor.save_cleanup = save_cleanup_in(&self.language_prefs, self.save_cleanup, scope);
        match self.editor.save_to_disk() {
            Ok(SaveOutcome::Saved) => self.after_text_save(),
            Ok(SaveOutcome::DiskConflict) => {
                self.force_save_armed = true;
                let name = self
                    .editor
                    .path
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default();
                let save = Self::save_chord_label();
                let compare = Self::compare_saved_chord_label();
                self.status = format!(
                    "{name} changed on disk since you opened it - press {save} again to overwrite, or {compare} to compare with saved"
                );
            }
            Ok(SaveOutcome::EncodingLoss) => self.prompt_encoding_loss(),
            Ok(SaveOutcome::WriteProtected) => self.prompt_write_protected(),
            Err(e) => self.report_save_error(e),
        }
    }

    /// A save of the user's own write-protected file was refused (#1379).
    /// Arm the one-shot consent and say what the next Cmd+S will do, the
    /// press-again flow a disk conflict uses.
    pub(super) fn prompt_write_protected(&mut self) {
        self.editor.overwrite_protected_armed = true;
        let name = self
            .editor
            .path
            .as_deref()
            .map(|p| self.status_path(p))
            .unwrap_or_default();
        if self.editor.sheet.is_some() {
            // Save As is text-only. What a program writes takes the file's
            // place with its permissions.
            let save = Self::save_chord_label();
            self.status = format!(
                "{name} is write-protected - press {save} again to overwrite and keep it read-only"
            );
            return;
        }
        self.status = format!(
            "{name} is write-protected - press Cmd+S again to overwrite it (its permissions are put back after), or use File: Save As…"
        );
    }

    /// Whether the active tab is a collab-shared file this guest must leave
    /// to the session owner to write (see `save`).
    pub(super) fn owner_saves_active_file(&self) -> bool {
        self.is_collab_guest()
            && self.collab.session.is_some()
            && self
                .editor
                .path
                .as_ref()
                .is_some_and(|path| self.owner_saves(path))
    }

    /// Whether the session owner alone may write the file `path` leads to,
    /// under any name it has: its name in the workspace, a link to it from
    /// elsewhere, or the name another participant opened it by. True while
    /// the link to the session is down.
    fn owner_saves(&self, path: &Path) -> bool {
        let root = &self.tree.root;
        let spelled = collab_file_key(root, path);
        let target = real_path(path);
        let Some(session) = self.collab.session.as_ref() else {
            return spelled.is_some() || target.starts_with(real_path(root));
        };
        if session.owner_gone() {
            return false;
        }
        // A file no owner answered for is this guest's own to write.
        spelled
            .or_else(|| collab_file_key(&real_path(root), &target))
            .is_some_and(|file| !session.is_local_only(&file))
            || self.is_live_in_session(&target)
    }

    /// Whether a file being edited in this session is `target`, a path with
    /// its links followed. Shared files go by the name they were opened by,
    /// which can be a link.
    fn is_live_in_session(&self, target: &Path) -> bool {
        self.collab.session.as_ref().is_some_and(|session| {
            session
                .tracked_files()
                .iter()
                .any(|(file, live)| *live && real_path(&self.tree.root.join(file)) == target)
        })
    }

    /// Report a failed explicit save. One that failed for want of
    /// permission offers the sudo route on the next Cmd+S (#1379): saving
    /// again as the same user could only fail again.
    pub(super) fn report_save_error(&mut self, e: anyhow::Error) {
        if cfg!(unix)
            && crate::widgets::editor::is_permission_denied(&e)
            && let Some(path) = self.editor.path.clone()
        {
            self.status = format!(
                "Save failed: you can't write {} - press Cmd+S again to save it with sudo in a terminal",
                self.status_path(&path)
            );
            self.sudo_save_armed = Some(path);
            return;
        }
        self.status = format!("Save failed: {e}");
    }

    /// File: Save with Sudo (#1379): hand the buffer to `sudo tee` in a new
    /// terminal pane. sudo asks for the password there, so croft never sees
    /// it, and `tee` writes the file in place, so it keeps its owner and
    /// mode. The tab turns clean once the file holds the buffer's bytes.
    pub(super) fn save_with_sudo(&mut self) {
        // A consent to overwrite an external change lasts one press, as in
        // `save`.
        let overwrite = std::mem::take(&mut self.force_save_armed);
        if self.owner_saves_active_file() {
            self.status = if self.editor.path.as_ref().is_some_and(|p| !p.exists()) {
                String::from(
                    "Shared file no longer exists on disk — use File: Save As to keep your edits",
                )
            } else {
                String::from("Shared file: the session owner saves (your edits are already live)")
            };
            return;
        }
        if self.editor.has_non_text_view() {
            self.status = String::from("Save with Sudo works on text tabs");
            return;
        }
        // A scratch tab's path is its label, not a file (#951).
        let Some(path) = self.editor.path.clone().filter(|_| !self.editor.scratch) else {
            self.status = String::from("Save with Sudo needs a file: use File: Save As… first");
            return;
        };
        if !cfg!(unix) {
            self.status = String::from("Save with Sudo needs sudo, which this system lacks");
            return;
        }
        // The command line takes the path as text, so a name that is not
        // valid UTF-8 could only be passed mangled, writing another file.
        let Some(target) = path.to_str().map(str::to_owned) else {
            self.status = String::from(
                "Save with Sudo can't pass this file's name to the shell: it is not valid UTF-8",
            );
            return;
        };
        // Another process wrote the file since it was read: overwriting
        // that takes the same press-again consent a plain save asks for.
        if !overwrite && (self.editor.disk_conflict || self.editor.disk_changed_externally()) {
            self.editor.disk_conflict = true;
            self.force_save_armed = true;
            self.sudo_save_armed = Some(path.clone());
            let save = Self::save_chord_label();
            let compare = Self::compare_saved_chord_label();
            self.status = format!(
                "{} changed on disk since you opened it - press {save} again to overwrite it with sudo, or {compare} to compare with saved",
                self.status_path(&path)
            );
            return;
        }
        // A sudo save of this file still waiting in its terminal could
        // finish after this one and put the older bytes back.
        if self
            .pending_sudo_saves
            .iter()
            .find(|(p, ..)| *p == path)
            .and_then(|(.., pane)| *pane)
            .is_some_and(|pane| self.terminals.iter().any(|t| t.shell_pid() == Some(pane)))
        {
            self.status = format!(
                "A sudo save of {} is still waiting in its terminal: finish it there, or close that terminal first",
                self.status_path(&path)
            );
            return;
        }
        let Some(bytes) = self.editor.prepare_bytes_for_save() else {
            self.status = format!(
                "Not saved: {} cannot hold every character. Use Save with Encoding to convert to UTF-8",
                self.editor.encoding.name()
            );
            return;
        };
        let staged = match stage_sudo_save(&bytes) {
            Ok(staged) => staged,
            Err(e) => {
                self.status = format!("Save with Sudo failed: {e}");
                return;
            }
        };
        let command = sudo_save_command(&target, &staged.to_string_lossy());
        let cwd = self.workspace_root().to_path_buf();
        match PtyTerminal::new(&cwd) {
            Ok(mut term) => {
                term.set_manual_name(Some(String::from("sudo save")));
                let pane = term.shell_pid();
                // Tests stop short of running sudo for real.
                if !cfg!(test) {
                    term.write_input(format!("{command}\r").as_bytes());
                }
                self.insert_terminal(term);
                self.show_terminal = true;
                self.bottom_panel_tab = BottomPanelTab::Terminal;
                self.focus_pane(Pane::Terminal);
                self.pending_sudo_saves.retain(|(p, ..)| *p != path);
                self.pending_sudo_saves.push((path.clone(), bytes, pane));
                self.status = format!(
                    "Saving {} with sudo: enter your password in the terminal",
                    self.status_path(&path)
                );
            }
            Err(e) => {
                let _ = std::fs::remove_file(&staged);
                self.status = format!("Could not open a terminal: {e}");
            }
        }
    }

    /// Settle the sudo saves whose file now holds what was handed to `tee`
    /// (#1379): those tabs are saved, not changed on disk. Runs before the
    /// external-change sweep, which would otherwise take the write for
    /// someone else's and raise a conflict over the user's own save. A save
    /// whose tab is gone is dropped; one still in flight waits. Returns
    /// whether a tab was settled.
    pub(super) fn settle_sudo_saves(&mut self) -> bool {
        if self.pending_sudo_saves.is_empty() {
            return false;
        }
        let mut saved = Vec::new();
        for (path, bytes, pane) in std::mem::take(&mut self.pending_sudo_saves) {
            let mut open = false;
            let mut settled = None;
            for e in self
                .editor_layout
                .all_groups_mut(&mut self.editor)
                .flat_map(|g| g.editors.iter_mut())
                .filter(|e| e.path.as_ref() == Some(&path))
            {
                open = true;
                if e.settle_save_made_elsewhere(&bytes) && settled.is_none() {
                    settled = Some((
                        e.provenance_to_record(),
                        e.bytes_for_disk(),
                        e.document_text(),
                    ));
                }
            }
            if let Some((seats, described, text)) = settled {
                saved.push((path, seats, described, text));
            } else if open {
                self.pending_sudo_saves.push((path, bytes, pane));
            }
        }
        let Some(last) = saved.last().map(|(path, ..)| path.clone()) else {
            return false;
        };
        // Set first: a reloaded config file reports on itself.
        self.status = format!("Saved {} with sudo", self.status_path(&last));
        // The same follow-ups as every other save path.
        for (path, seats, described, text) in saved {
            self.reload_config_for_path(&path);
            self.check_saved_file(&path);
            self.approve_saved_edit(&path);
            if let Some(lsp) = self.lsp.manager.as_ref() {
                lsp.save_doc(path.clone(), text);
            }
            self.record_history_snapshot_of(&path, seats, described);
        }
        true
    }

    /// An explicit save was refused because the encoding cannot represent the
    /// buffer (`SaveOutcome::EncodingLoss`). Ask in a modal what to do,
    /// naming exactly what the write would destroy (#1053). Only S there
    /// arms the one-shot lossy consent and saves; the default, Esc, keeps the
    /// file as it is. It used to arm the next Cmd+S and say so in the status
    /// bar, which cut the warning out of the middle of the message at most
    /// widths, so the natural retry destroyed the data unwarned.
    pub(super) fn prompt_encoding_loss(&mut self) {
        let encoding = self.editor.encoding.name();
        self.pending_lossy_save = Some(LossySave {
            tab_id: self.editor.tab_id,
            path: self.editor.path.clone(),
            encoding,
            // Invalid input bytes cannot be recovered by writing UTF-8.
            // Give that warning priority even if the user also added text
            // the old encoding cannot represent.
            chars: if self.editor.decode_lossy
                && self.editor.lines.iter().any(|s| s.contains('\u{fffd}'))
            {
                Vec::new()
            } else {
                self.editor.unmappable_chars()
            },
        });
        self.status = format!("Not saved: {encoding} cannot hold this file as it is");
    }

    /// An answer belongs to one tab, including when two splits show the same path.
    fn take_lossy_save_for_active_tab(&mut self) -> bool {
        let Some(asked) = self.pending_lossy_save.take() else {
            return false;
        };
        if self.editor.tab_id != asked.tab_id || self.editor.path != asked.path {
            self.force_save_armed = false;
            self.status = String::from("Not saved: the file asked about is no longer in front");
            return false;
        }
        true
    }

    /// S in the lossy-save modal (#1053): consent to the write it named, for
    /// the tab it asked about, and save.
    pub(super) fn confirm_lossy_save(&mut self) {
        if !self.take_lossy_save_for_active_tab() {
            return;
        }
        self.editor.lossy_save_armed = true;
        self.save();
    }

    /// Esc in the lossy-save modal (#1053): nothing is written. A disk
    /// conflict overwrite consented to on the way here is dropped too, so the
    /// next Cmd+S starts over rather than half-answered.
    pub(super) fn cancel_lossy_save(&mut self) {
        self.pending_lossy_save = None;
        self.force_save_armed = false;
        self.status = String::from("Not saved: the file on disk is unchanged");
    }

    /// Remote: Drop to Local (`Cmd+K L`, #2071): on a remote session, end it
    /// and hand back to the local croft it was launched from, asking first
    /// about unsaved edits as a quit does. A local croft has nothing to
    /// leave, and says so rather than doing nothing.
    pub(super) fn drop_to_local_if_remote(&mut self) {
        if self.session.is_remote {
            self.guard_unsaved(UnsavedExit::DropToLocal);
        } else {
            self.status = String::from("Drop to Local: this croft is not a remote session");
        }
    }

    /// Go on with `exit`, unless it would drop unsaved changes (#862): then
    /// raise the prompt that asks whether to save them first. Every quit and
    /// every single-tab close comes through here. The update relaunch alone
    /// does not: its session handoff carries unsaved text across the re-exec.
    pub(super) fn guard_unsaved(&mut self, exit: UnsavedExit) {
        let at_stake = match &exit {
            UnsavedExit::CloseTab { idx, .. } => self.tab_would_lose_edits(*idx),
            _ => !self.unsaved_files().is_empty(),
        };
        if at_stake {
            // The new question takes the place of the exit still under way.
            if let Some(before) = self.exit_after_saves.take()
                && !matches!(exit, UnsavedExit::RemoteHandoff { .. })
            {
                self.drop_unsaved_exit(&before.exit);
            }
            self.pending_unsaved = Some(exit);
        } else {
            self.finish_unsaved_exit(exit);
        }
    }

    /// Close the focused group's tab at `idx`: at once when it holds nothing
    /// unsaved (or another open view mirrors the same unsaved edits, #1020),
    /// through the prompt when it does.
    pub(super) fn request_close_tab(&mut self, idx: usize) {
        self.sync_symbol_views();
        let path = self.editor.tab_path(idx);
        self.guard_unsaved(UnsavedExit::CloseTab { idx, path });
    }

    /// Carry `exit` out, with nothing left to ask.
    pub(super) fn finish_unsaved_exit(&mut self, exit: UnsavedExit) {
        match exit {
            // A quit that goes ahead kept every edit or was told to drop
            // them, so the hot-exit backup goes with it.
            UnsavedExit::Quit => {
                self.clear_hot_exit();
                self.quit = true;
            }
            UnsavedExit::DropToLocal => {
                self.clear_hot_exit();
                self.drop_to_local = true;
                self.quit = true;
            }
            UnsavedExit::RemoteLaunch { host, path } => {
                // What the answer left unsaved (D) goes without a second
                // question at the handoff; anything edited after it does not.
                self.remote_handoff_ok = self.unsaved_stamp();
                self.start_remote_launch(host, path);
            }
            UnsavedExit::RemoteHandoff { .. } => {
                self.clear_hot_exit();
                self.quit = true;
            }
            UnsavedExit::CloseTab { idx, .. } => self.close_tab_now(idx),
        }
    }

    /// Answer the unsaved-changes prompt (#862). `save` writes the buffers
    /// first and goes on only once every one of them is on disk: a file left
    /// unsaved keeps croft (or the tab) open and is named in the status
    /// line. Otherwise it goes on without saving.
    pub(super) fn answer_unsaved(&mut self, save: bool) {
        let Some(exit) = self.pending_unsaved.take() else {
            return;
        };
        if self.tab_to_close_moved(&exit) {
            return;
        }
        if save {
            self.save_then_exit(exit);
            return;
        }
        let closing = matches!(exit, UnsavedExit::CloseTab { .. });
        self.finish_unsaved_exit(exit);
        if closing {
            self.status = String::from("Closed tab without saving");
        }
    }

    /// Whether `exit` closes a tab that is elsewhere now, which it says.
    fn tab_to_close_moved(&mut self, exit: &UnsavedExit) -> bool {
        let moved = matches!(exit, UnsavedExit::CloseTab { idx, path }
            if self.editor.tab_path(*idx) != *path);
        if moved {
            self.status = String::from("The tab moved while croft was asking; nothing was closed");
        }
        moved
    }

    /// Save what `exit` would lose, then go on with it: at once, or when the
    /// extensions that save some of it have answered.
    fn save_then_exit(&mut self, exit: UnsavedExit) {
        let only = match &exit {
            UnsavedExit::CloseTab { idx, .. } => Some(*idx),
            _ => None,
        };
        let (left, asks) = self.save_tabs_for_exit(only);
        if !left.is_empty() {
            self.did_not_exit(&exit, &left);
            return;
        }
        if !asks.is_empty() {
            let mut names: Vec<_> = asks.iter().map(|(_, p)| self.status_path(p)).collect();
            names.dedup();
            self.status = format!(
                "Saving {}\u{2026} It will {} then",
                names.join(", "),
                exit.verb()
            );
            self.exit_after_saves = Some(ExitAfterSaves {
                exit,
                asks,
                left: Vec::new(),
            });
            return;
        }
        let closing = matches!(exit, UnsavedExit::CloseTab { .. });
        self.finish_unsaved_exit(exit);
        if closing {
            self.status = String::from("Saved and closed tab");
        }
    }

    fn did_not_exit(&mut self, exit: &UnsavedExit, left: &[String]) {
        self.drop_unsaved_exit(exit);
        self.status = format!(
            "Did not {}: still unsaved - {}",
            exit.verb(),
            left.join(", ")
        );
    }

    /// Note that the save `ask` failed, if an exit waits for it.
    pub(super) fn note_failed_exit_save(&mut self, ask: u64, why: &str) {
        let of_exit = |waiting: &ExitAfterSaves| {
            let (_, path) = waiting.asks.iter().find(|(id, _)| *id == ask)?;
            Some(path.clone())
        };
        let Some(path) = self.exit_after_saves.as_ref().and_then(of_exit) else {
            return;
        };
        let line = format!("{} ({why})", self.status_path(&path));
        if let Some(waiting) = &mut self.exit_after_saves {
            waiting.left.push(line);
        }
    }

    /// Go on with the exit that waited for extensions to save, once they all
    /// have answered.
    pub(super) fn exit_once_saved(&mut self) {
        let Some(waited) = self.exit_after_saves.take() else {
            return;
        };
        if waited.asks.iter().any(|(id, _)| self.is_asked(*id)) {
            self.exit_after_saves = Some(waited);
            return;
        }
        if !waited.left.is_empty() {
            self.did_not_exit(&waited.exit, &waited.left);
        } else if !self.tab_to_close_moved(&waited.exit) {
            // Saves again what was edited meanwhile.
            self.save_then_exit(waited.exit);
        }
    }

    pub(super) fn cancel_unsaved(&mut self) {
        if let Some(exit) = self.pending_unsaved.take() {
            self.drop_unsaved_exit(&exit);
            self.status = format!("Cancelled: did not {}", exit.verb());
        }
    }

    /// Let go of `exit` when the prompt ends without it going ahead. A
    /// remote handoff is already armed (the launch waits for the quit), and
    /// left armed it would go ahead at the next, unrelated quit.
    pub(super) fn drop_unsaved_exit(&mut self, exit: &UnsavedExit) {
        if matches!(exit, UnsavedExit::RemoteHandoff { .. }) {
            self.remote_launch = None;
            self.tear_down_connect_auth();
        }
    }

    /// Close the focused group's tab at `idx` without asking: the shared end
    /// of every single-tab close (Cmd+W, the tab's close button and context
    /// menu, View: Close Editor, vim `:q`). The tab is recorded for Reopen
    /// Closed Editor first, while it is still in place.
    pub(super) fn close_tab_now(&mut self, idx: usize) {
        self.record_closed_tab_at(idx);
        if self.editor.close_tab(idx) {
            self.sync_open_file_poll_mtime();
            self.status = String::from("Closed tab");
            self.poke_cursor();
            // Closing the focused group's last tab while split closes the
            // group: collapse back to the surviving column.
            self.collapse_split_if_empty();
            // A tab closed without saving takes its text out of the
            // hot-exit backup now (#862 review), not at a later tick: a
            // crash in between would bring back what was discarded.
            if self.hot_exit_written.is_some() && self.unsaved_stamp() != self.hot_exit_written {
                self.write_hot_exit();
            }
            // Closing a `croft edit --wait` tab (such as a `git rebase -i`
            // plan) returns focus to the waiting terminal pane so subsequent
            // input lands in git/editor there instead of an untitled buffer
            // (#1039).
            self.return_focus_for_closed_edit_waits();
        }
    }

    /// Whether closing the focused group's tab at `idx` throws unsaved edits
    /// away (#862). Not when another open tab holds the very same unsaved
    /// text: a symbol tab and its file's tab mirror one buffer (#369), so
    /// closing either keeps the edits in the other.
    pub(super) fn tab_would_lose_edits(&self, idx: usize) -> bool {
        let Some(ed) = self.editor.editors.get(idx).filter(|e| holds_unsaved(e)) else {
            return false;
        };
        if ed.unapplied_notebook_draft().is_some() {
            return true;
        }
        let ed_has_nb = ed
            .markdown_preview
            .as_ref()
            .is_some_and(|m| m.notebook_editing.as_ref().is_some_and(|nb| nb.dirty));
        !self
            .editor_layout
            .all_groups(&self.editor)
            .flat_map(|g| g.editors.iter())
            .any(|other| {
                if std::ptr::eq(other, ed)
                    || !other.dirty
                    || other.path.is_none()
                    || other.path != ed.path
                {
                    return false;
                }
                let other_has_nb = other
                    .markdown_preview
                    .as_ref()
                    .is_some_and(|m| m.notebook_editing.as_ref().is_some_and(|nb| nb.dirty));
                if ed_has_nb || other_has_nb {
                    other.text_with_notebook_edit() == ed.text_with_notebook_edit()
                } else {
                    other.same_document(ed)
                }
            })
    }

    /// Every file a quit would lose (#862), one label each: the dirty tabs of
    /// every editor group, a file open in several tabs (a split, a symbol
    /// tab) counted once, and each untitled buffer holding text on its own.
    pub(super) fn unsaved_files(&self) -> Vec<String> {
        let mut seen: Vec<&Path> = Vec::new();
        let mut labels = Vec::new();
        for ed in self
            .editor_layout
            .all_groups(&self.editor)
            .flat_map(|g| g.editors.iter())
            .filter(|e| holds_unsaved(e))
        {
            match ed.path.as_deref() {
                Some(p) if seen.contains(&p) => {}
                Some(p) => {
                    seen.push(p);
                    labels.push(self.status_path(p));
                }
                None => labels.push(
                    ed.untitled
                        .map_or_else(|| String::from("untitled"), |n| format!("Untitled-{n}")),
                ),
            }
        }
        labels
    }

    /// A fingerprint of every unsaved buffer as it stands (#862): which tabs
    /// hold unsaved text and how far each has been edited, so any edit, save
    /// or close changes it. `None` when nothing is unsaved. Cheap enough for
    /// every tick: it hashes paths and edit counters, never text.
    pub(super) fn unsaved_stamp(&self) -> Option<u64> {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        let mut any = false;
        for ed in self
            .editor_layout
            .all_groups(&self.editor)
            .flat_map(|g| g.editors.iter())
            .filter(|e| holds_unsaved(e) || e.sheet_pending_cell().is_some())
        {
            any = true;
            ed.path.hash(&mut h);
            ed.edit_seq.hash(&mut h);
            // Inline notebook edits leave `edit_seq` untouched until commit
            // (#1048); hash their own revision so hot exit backs up each edit.
            if let Some(nb) = ed
                .markdown_preview
                .as_ref()
                .and_then(|m| m.notebook_editing.as_ref())
            {
                nb.cell_index.hash(&mut h);
                nb.edit_rev.hash(&mut h);
                nb.dirty.hash(&mut h);
            }
            // A grid's edits leave the text untouched (#1593), and the cell
            // being typed into is in no cell yet.
            if let Some(view) = &ed.sheet {
                for data in &view.sheets {
                    data.revision.hash(&mut h);
                }
            }
            ed.sheet_pending_cell().hash(&mut h);
        }
        any.then(|| h.finish())
    }

    /// Hot exit's pause after the newest unsaved edit before it backs the
    /// buffers up (#862): typing never waits on a write, and a crash loses
    /// seconds of it.
    pub(super) const HOT_EXIT_DELAY: std::time::Duration = std::time::Duration::from_secs(5);

    /// Keep the hot-exit backup (#862) in step with the unsaved buffers.
    /// Runs every tick, but writes only once they changed since the last
    /// backup and [`Self::HOT_EXIT_DELAY`] has passed since the newest edit,
    /// and removes the backup once nothing is unsaved. Returns `true` when the
    /// status bar was updated (e.g. a backup write or cleanup failed).
    pub fn tick_hot_exit(&mut self, now: std::time::Instant) -> bool {
        if self.hot_exit_dir.is_none() {
            return false;
        }
        let stamp = self.unsaved_stamp();
        if stamp == self.hot_exit_written && self.hot_exit_consumed.is_empty() {
            return false;
        }
        if self.hot_exit_retry_at.is_some_and(|at| now < at) {
            return false;
        }
        let settling = stamp.is_some()
            && self
                .newest_unsaved_edit()
                .is_some_and(|t| now.saturating_duration_since(t) < Self::HOT_EXIT_DELAY);
        if !settling {
            let had_retry = self.hot_exit_retry_at.is_some();
            let prev_unremoved = self.hot_exit_unremoved.len();
            let ok = self.write_hot_exit();
            return (!ok && !had_retry) || self.hot_exit_unremoved.len() > prev_unremoved;
        }
        false
    }

    /// When the most recently edited unsaved buffer last changed.
    pub(super) fn newest_unsaved_edit(&self) -> Option<std::time::Instant> {
        self.editor_layout
            .all_groups(&self.editor)
            .flat_map(|g| g.editors.iter())
            .filter(|e| holds_unsaved(e))
            .filter_map(|e| {
                let nb = e
                    .markdown_preview
                    .as_ref()
                    .and_then(|m| m.notebook_editing.as_ref())
                    .and_then(|nb| nb.last_edit_at);
                e.last_edit_at.max(nb)
            })
            .max()
    }

    /// Earliest instant at which `afterDelay` auto-save becomes due for any
    /// eligible dirty buffer across every split, or `None` when none is armed.
    pub(super) fn next_auto_save_deadline(&self) -> Option<std::time::Instant> {
        if !self.auto_save {
            return None;
        }
        let guest = self.is_collab_guest();
        let root = &self.tree.root;
        let pending_format = self.save_after_format.as_deref();
        let queued_format = &self.auto_format_save_queue;
        let earliest = self
            .editor_layout
            .all_groups(&self.editor)
            .flat_map(|g| g.editors.iter())
            .filter(|e| {
                e.dirty
                    && e.path.is_some()
                    && !e.scratch
                    && !e.has_non_text_view()
                    && !e
                        .markdown_preview
                        .as_ref()
                        .is_some_and(|m| m.notebook_editing.is_some())
                    && !e.disk_conflict
                    && !e.deleted_on_disk()
                    && !e.encoding_loss
                    && !e.write_protected
                    && !e.merge.as_ref().is_some_and(|m| m.unresolved_count() > 0)
                    && !(guest
                        && e.path
                            .as_ref()
                            .is_some_and(|p| collab_file_key(root, p).is_some()))
                    && pending_format != e.path.as_deref()
                    && !queued_format
                        .iter()
                        .any(|(id, p, _)| *id == e.tab_id || e.path.as_ref() == Some(p))
            })
            .filter_map(|e| e.last_edit_at.map(|t| t + Self::AUTO_SAVE_DELAY))
            .min()?;
        Some(
            self.auto_save_retry_at
                .map_or(earliest, |retry| earliest.max(retry)),
        )
    }

    /// Instant at which [`Self::tick_hot_exit`] next needs to run to write,
    /// retry, or clean up a crash-recovery backup, or `None` when backups are
    /// disabled or already up to date.
    pub(super) fn next_hot_exit_deadline(
        &self,
        now: std::time::Instant,
    ) -> Option<std::time::Instant> {
        self.hot_exit_dir.as_ref()?;
        let stamp = self.unsaved_stamp();
        if stamp == self.hot_exit_written && self.hot_exit_consumed.is_empty() {
            return None;
        }
        // The backup waits for both the newest edit and any retry delay.
        Some(
            self.newest_unsaved_edit()
                .map(|edit| edit + Self::HOT_EXIT_DELAY)
                .max(self.hot_exit_retry_at)
                .unwrap_or(now),
        )
    }

    /// This croft's hot-exit backup file for its workspace, when it keeps
    /// backups at all.
    pub(super) fn hot_exit_path(&self) -> Option<PathBuf> {
        let dir = self.hot_exit_dir.as_deref()?;
        Some(crate::hot_exit::own_path(dir, self.workspace_root()))
    }

    /// Back up what is unsaved now, however fresh, as croft ends without
    /// asking about it. A quit that was answered has kept or dropped every edit
    /// as told, so nothing is left to keep.
    pub(super) fn keep_unsaved_for_next_launch(&mut self) {
        if !self.quit && self.unsaved_stamp() != self.hot_exit_written {
            self.write_hot_exit();
        }
    }

    /// Write the hot-exit backup now (#862): every unsaved text buffer of
    /// every editor group, or no backup at all once there is none. Once it
    /// lands, the backups this croft restored from go (never its own file,
    /// which may carry the same name). A write that fails says so once, is
    /// not counted as written, and is tried again by a later tick. Returns
    /// whether it landed.
    pub(super) fn write_hot_exit(&mut self) -> bool {
        let Some(path) = self.hot_exit_path() else {
            return false;
        };
        let root = self.workspace_root().to_path_buf();
        let stamp = self.unsaved_stamp();
        let backup = self.capture_hot_exit();
        let result = if backup.buffers.is_empty() {
            crate::hot_exit::remove(&path, &root).map_err(|e| {
                format!(
                    "Could not remove the hot-exit backup {} ({e})",
                    path.display()
                )
            })
        } else {
            backup
                .save(&path)
                .map_err(|e| format!("Could not back up unsaved changes ({e:#})"))
        };
        match result {
            Ok(()) => {
                self.hot_exit_written = stamp;
                self.hot_exit_retry_at = None;
                let mut left = Vec::new();
                for consumed in std::mem::take(&mut self.hot_exit_consumed) {
                    if consumed == path {
                        continue;
                    }
                    if let Err(e) = crate::hot_exit::remove(&consumed, &root) {
                        left.push(format!("{} ({e})", consumed.display()));
                        self.hot_exit_unremoved.push(consumed);
                    }
                }
                if !left.is_empty() {
                    self.status = format!(
                        "Could not remove the hot-exit backup {}: it may still hold unsaved text; delete it by hand",
                        left.join(", ")
                    );
                }
                true
            }
            Err(note) => {
                if self.hot_exit_retry_at.is_none() {
                    self.status = note;
                }
                self.hot_exit_retry_at = Some(std::time::Instant::now() + Self::HOT_EXIT_DELAY);
                false
            }
        }
    }

    /// What a hot-exit backup holds (#862): each unsaved tab as the update
    /// relaunch captures it (every group, a file once, untitled buffers
    /// that hold text), with the file's stamp from when the buffer last
    /// matched it. Hex and sheet tabs carry no text and are left out, as
    /// from the relaunch.
    pub(super) fn capture_hot_exit(&self) -> crate::hot_exit::Backup {
        let editors: Vec<&Editor> = self
            .editor_layout
            .all_groups(&self.editor)
            .flat_map(|g| g.editors.iter())
            .collect();
        let buffers = self
            .capture_session_state_with(false)
            .tabs
            .into_iter()
            .filter(|t| {
                t.dirty
                    && (!t.sheet_cells.is_empty()
                        || t.unsaved_text
                            .as_deref()
                            .is_some_and(|text| t.path.is_some() || !text.is_empty()))
            })
            .map(|tab| {
                let disk_stamp = tab.path.as_deref().and_then(|p| {
                    editors
                        .iter()
                        .find(|e| {
                            (e.dirty || e.sheet_pending_cell().is_some())
                                && e.path.as_deref() == Some(p)
                        })
                        .and_then(|e| e.disk_stamp())
                });
                crate::hot_exit::Buffer { tab, disk_stamp }
            })
            .collect();
        crate::hot_exit::Backup {
            workspace_root: self.workspace_root().to_path_buf(),
            buffers,
        }
    }

    /// Remove this croft's hot-exit backup and the ones it restored from
    /// (#862): the quit ending it kept every unsaved edit on disk, or was
    /// told to drop them. One that cannot be removed is said, in the status
    /// line and on stderr after the quit, since it may still hold text the
    /// user chose to discard.
    pub(super) fn clear_hot_exit(&mut self) {
        let root = self.workspace_root().to_path_buf();
        let mut left = Vec::new();
        let consumed = std::mem::take(&mut self.hot_exit_consumed);
        let unremoved = std::mem::take(&mut self.hot_exit_unremoved);
        for path in self
            .hot_exit_path()
            .into_iter()
            .chain(consumed)
            .chain(unremoved)
        {
            if let Err(e) = crate::hot_exit::remove(&path, &root) {
                left.push(format!("{} ({e})", path.display()));
            }
        }
        self.hot_exit_written = None;
        self.hot_exit_retry_at = None;
        if !left.is_empty() {
            let note = format!(
                "Could not remove the hot-exit backup {}: it may still hold the unsaved text; delete it by hand",
                left.join(", ")
            );
            self.status = note.clone();
            self.exit_notes.push(note);
        }
    }

    /// Remove this croft's own hot-exit backup, keyed by the workspace it
    /// was written for (#862): a re-root writes it again under the new one
    /// at the next tick, and what it restored from stays until then.
    pub(super) fn remove_own_hot_exit(&mut self) {
        if let Some(path) = self.hot_exit_path() {
            let _ = crate::hot_exit::remove(&path, self.workspace_root());
        }
        self.hot_exit_written = None;
    }

    /// Bring back what hot exit kept of this workspace's unsaved buffers
    /// (#862) when croft last ended without a clean quit: a kill, a crash,
    /// an OOM kill. Each comes back as an unsaved tab with its text and
    /// cursor and nothing is written to its file. A file changed on disk
    /// since is named in the status line and keeps the stamp its edits were
    /// made against, so its first save asks before overwriting the change;
    /// a deleted one comes back as a tab for its path. This croft writes its
    /// own backup of them at once and removes the consumed ones only after
    /// that lands, so a crash straight after the launch, or a write that
    /// fails, cannot lose them either. Backups come newest first, and an
    /// older one of a file already restored (two crofts on the workspace,
    /// both killed) is not restored over the newer: that copy stays in its
    /// backup for a later launch.
    /// A backup that cannot be read is kept and said so, until it is older
    /// than
    /// [`crate::hot_exit::UNREADABLE_KEPT_FOR`]. Called once, at a normal
    /// launch.
    pub fn restore_hot_exit(&mut self) -> bool {
        let Some(dir) = self.hot_exit_dir.clone() else {
            return false;
        };
        let root = self.workspace_root().to_path_buf();
        let mut restored = 0usize;
        let mut changed: Vec<PathBuf> = Vec::new();
        let mut gone: Vec<PathBuf> = Vec::new();
        let mut unreadable: Vec<String> = Vec::new();
        let mut expired = 0usize;
        // The files this launch has filled a tab for. Another backup of one
        // of them, older since the newest come first, is a second croft's
        // unsaved copy (two crofts on the workspace, both killed), and
        // restoring it into that tab would overwrite the newer text. It
        // stays in its backup instead, held for a later launch once the
        // newer copy is saved or closed.
        let mut filled: Vec<PathBuf> = Vec::new();
        let mut doubled: Vec<PathBuf> = Vec::new();
        let mut trimmed: Vec<(PathBuf, crate::hot_exit::Backup)> = Vec::new();
        // A dead croft's backup at this croft's own path (the start time
        // could not be read, so the name is the recycled pid alone) would be
        // restored from, written over by this croft's backup and cut down,
        // all as one file. It is moved aside first; one that cannot be is
        // left alone, and this croft keeps no backup rather than write over
        // it.
        let own = self.hot_exit_path();
        let mut orphans = crate::hot_exit::orphaned(&dir, &root);
        if let Some(own) = own.as_ref().filter(|own| orphans.contains(own)) {
            match crate::hot_exit::move_aside(own) {
                Some(aside) => {
                    for file in orphans.iter_mut().filter(|f| *f == own) {
                        *file = aside.clone();
                    }
                }
                None => {
                    self.hot_exit_dir = None;
                    self.status = format!(
                        "Hot exit is off for this session: a backup is at its own path, {}, and could not be moved aside",
                        own.display()
                    );
                    return false;
                }
            }
        }
        for file in orphans {
            let backup = match crate::hot_exit::Backup::load(&file) {
                Ok(backup) if backup.is_of(&root) => backup,
                // Another workspace's, under a colliding digest.
                Ok(_) => continue,
                // Reported for a week already: past recovery by hand.
                Err(_) if crate::hot_exit::is_expired(&file) => {
                    if crate::hot_exit::remove(&file, &root).is_ok() {
                        expired += 1;
                    }
                    continue;
                }
                Err(_) => {
                    unreadable.push(file.display().to_string());
                    continue;
                }
            };
            let before = restored;
            let mut held: Vec<crate::hot_exit::Buffer> = Vec::new();
            for buffer in &backup.buffers {
                if let Some(path) = buffer.tab.path.as_ref().filter(|p| filled.contains(p)) {
                    doubled.push(path.clone());
                    held.push(buffer.clone());
                    continue;
                }
                if self.wait_for_tables(&buffer.tab, buffer.disk_stamp) {
                    restored += 1;
                    filled.extend(buffer.tab.path.clone());
                    continue;
                }
                let has_cells = buffer.tab.dirty && !buffer.tab.sheet_cells.is_empty();
                let Some((ed, unapplied)) = self.restore_open_tab(&buffer.tab) else {
                    // A workbook's cells whose file did not open (gone,
                    // unreadable, unmounted) are kept for a later launch
                    // rather than dropped with the backup (#1593).
                    if has_cells {
                        held.push(buffer.clone());
                    }
                    continue;
                };
                if !unapplied.is_empty() {
                    // Cells whose sheet or row the workbook no longer has
                    // stay backed up too; a tab none of them reached was
                    // not restored at all.
                    let all = unapplied.len() == buffer.tab.sheet_cells.len();
                    let mut kept = buffer.clone();
                    kept.tab.sheet_cells = unapplied;
                    kept.tab.sheet_formulas.retain(|(sheet, row, col, _)| {
                        kept.tab
                            .sheet_cells
                            .iter()
                            .any(|(s, r, c, _)| s == sheet && r == row && c == col)
                    });
                    held.push(kept);
                    if all {
                        continue;
                    }
                }
                restored += 1;
                let Some(path) = buffer.tab.path.clone() else {
                    continue;
                };
                filled.push(path.clone());
                match ed.disk_stamp() {
                    // Kept at the stamp its edits were made against, so a
                    // file made at the path since is not written over
                    // without asking.
                    None => {
                        ed.set_disk_stamp(buffer.disk_stamp);
                        gone.push(path);
                    }
                    Some(now) if buffer.disk_stamp.is_some_and(|then| then != now) => {
                        ed.set_disk_stamp(buffer.disk_stamp);
                        changed.push(path);
                    }
                    Some(_) => {}
                }
            }
            if !held.is_empty() {
                // Not consumed. Once this croft's own backup holds what was
                // restored from it, it is cut down to the held copies, so
                // those do not come back a second time.
                if restored > before {
                    trimmed.push((
                        file,
                        crate::hot_exit::Backup {
                            workspace_root: backup.workspace_root,
                            buffers: held,
                        },
                    ));
                }
            } else if restored == before {
                // Nothing in it to keep (an emptied backup, left by a
                // removal that failed): no write to wait on.
                let _ = crate::hot_exit::remove(&file, &root);
            } else {
                self.hot_exit_consumed.push(file);
            }
        }
        let mut notes = Vec::new();
        if restored > 0 {
            notes.push(format!(
                "Hot exit: restored {restored} unsaved tab{}",
                if restored == 1 { "" } else { "s" }
            ));
            let names = |paths: &[PathBuf]| {
                paths
                    .iter()
                    .map(|p| self.status_path(p))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            if !changed.is_empty() {
                notes.push(format!("{} changed on disk since", names(&changed)));
            }
            if !gone.is_empty() {
                notes.push(format!("{} no longer on disk", names(&gone)));
            }
            if !doubled.is_empty() {
                notes.push(format!(
                    "{} {} kept in {} backup for a later launch",
                    names(&doubled),
                    if doubled.len() == 1 {
                        "has a second unsaved copy,"
                    } else {
                        "have second unsaved copies,"
                    },
                    if doubled.len() == 1 { "its" } else { "their" },
                ));
            }
            let unremoved = self.hot_exit_unremoved.len();
            if self.write_hot_exit() {
                if self.hot_exit_unremoved.len() > unremoved {
                    notes.push(std::mem::take(&mut self.status));
                }
                // A trim that fails leaves the whole backup, so its other
                // files come back again later rather than the held copy
                // going.
                for (file, held) in trimmed {
                    let _ = held.save(&file);
                }
            } else {
                notes.push(format!(
                    "{}; the backup they came from is kept until it can",
                    std::mem::take(&mut self.status)
                ));
            }
        }
        if expired > 0 {
            notes.push(format!(
                "Hot exit: removed {expired} unreadable backup{} older than a week",
                if expired == 1 { "" } else { "s" }
            ));
        }
        if !unreadable.is_empty() {
            notes.push(format!(
                "Hot exit: could not read {} (kept for a week)",
                unreadable.join(", ")
            ));
        }
        if !notes.is_empty() {
            self.status = notes.join("; ");
        }
        restored > 0
    }

    /// Write what an unsaved-changes prompt (#862) asked about: the focused
    /// group's tab at `only`, or every unsaved tab in every group.
    ///
    /// Each write is the explicit save's, done now and unformatted (the tab
    /// is about to go, and a formatter's reply would land after it), and it
    /// refuses what a first Cmd+S refuses: a file changed on disk, text its
    /// encoding cannot hold. A merge with conflicts still open is not written
    /// blind either, and an untitled buffer has no file to go to. Returns a
    /// line per file still unsaved, and the saves that extensions were asked for:
    /// with neither, everything is on disk.
    fn save_tabs_for_exit(&mut self, only: Option<usize>) -> (Vec<String>, Vec<(u64, PathBuf)>) {
        self.commit_notebook_edits(only);
        let cleanup = self.save_cleanup;
        let langs = &self.language_prefs;
        use crate::widgets::editor::SaveOutcome;
        // The tabs of a file with a symbol tab mirror one text (#369): the
        // first write saves them all, and writing a second would read the
        // first as a change on disk. The sync afterwards marks them clean.
        let mirrored: Vec<PathBuf> = self
            .symbol_view_paths()
            .into_iter()
            .filter(|p| !self.symbol_path_is_live(p))
            .collect();
        // A collab guest never writes a shared file, and loses nothing by
        // leaving it: its edits are already live with the owner, who saves.
        let guest = self.is_collab_guest();
        let root = self.tree.root.clone();
        let collab = &self.collab.session;
        let owner_saves = |p: &Path| {
            guest
                && collab_file_key(&root, p)
                    .is_some_and(|f| collab.as_ref().is_some_and(|s| !s.is_local_only(&f)))
        };
        // A file open in more than one editor group is a buffer per group.
        // The same unsaved text in each is written once and the other copies
        // marked saved: a second write would read the first as a change on
        // disk. Different texts are not settled by writing whichever group
        // comes first, so neither is written. Each path with more than one
        // unsaved copy, with how many and whether they hold one text.
        let mut copies: Vec<(PathBuf, usize, bool)> = Vec::new();
        if only.is_none() {
            let mut seen: Vec<(PathBuf, &Editor)> = Vec::new();
            for ed in self
                .editor_layout
                .all_groups(&self.editor)
                .flat_map(|g| g.editors.iter())
                .filter(|e| holds_unsaved(e) && e.hex.is_none() && e.sheet.is_none())
            {
                let Some(path) = ed.path.clone() else {
                    continue;
                };
                match seen.iter().find(|(p, _)| *p == path) {
                    Some((_, first)) => {
                        let same = first.lines == ed.lines
                            && first.bytes_for_disk() == ed.bytes_for_disk();
                        match copies.iter_mut().find(|(p, ..)| *p == path) {
                            Some((_, n, one_text)) => {
                                *n += 1;
                                *one_text &= same;
                            }
                            None => copies.push((path, 2, same)),
                        }
                    }
                    None => seen.push((path, ed)),
                }
            }
        }
        let mut saved: Vec<(PathBuf, crate::provenance::Provenance, Option<Vec<u8>>)> = Vec::new();
        // The saved text of each, for the language server's didSave (#854).
        let mut saved_texts: Vec<String> = Vec::new();
        let mut left: Vec<(Option<PathBuf>, String)> = Vec::new();
        let mut cell_saves: Vec<CellSaveAsk> = Vec::new();
        let mut asks: Vec<(u64, PathBuf)> = Vec::new();
        let table_asks = &self.table_asks;
        let mut save = |ed: &mut Editor| {
            // A cell still being typed into makes the tab unsaved only now.
            ed.commit_cell();
            if !holds_unsaved(ed) {
                return;
            }
            let Some(path) = ed.path.clone() else {
                left.push((None, String::from("no file to save to")));
                return;
            };
            if owner_saves(&path)
                || (mirrored.contains(&path) && saved.iter().any(|(q, ..)| *q == path))
            {
                return;
            }
            let reported = left.iter().any(|(q, _)| q.as_ref() == Some(&path));
            match copies.iter().find(|(p, ..)| *p == path) {
                Some((_, n, false)) => {
                    if !reported {
                        left.push((
                            Some(path),
                            format!("open in {n} editor groups with different unsaved text"),
                        ));
                    }
                    return;
                }
                Some((_, _, true)) if saved.iter().any(|(q, ..)| *q == path) => {
                    ed.mark_clean_like_sibling();
                    return;
                }
                // The first copy's save was refused; this one would be too.
                Some((_, _, true)) if reported => return,
                _ => {}
            }
            if ed.merge.as_ref().is_some_and(|m| m.unresolved_count() > 0) {
                left.push((Some(path), String::from("merge conflicts left")));
                return;
            }
            let outcome = if ed.hex.is_some() {
                ed.hex_save(false)
            } else if ed.sheet.as_ref().is_some_and(|s| s.program.is_some()) {
                match cells_to_save(table_asks, ed, false, false) {
                    CellSave::Refused(outcome) => outcome,
                    CellSave::Saving(id) => {
                        asks.push((id, path));
                        return;
                    }
                    CellSave::Ask(ask) => {
                        cell_saves.push(*ask);
                        return;
                    }
                }
            } else if ed.sheet.is_some() {
                ed.sheet_save(false)
            } else {
                ed.save_cleanup = save_cleanup_in(langs, cleanup, editor_scope_id(ed));
                ed.save_to_disk()
            };
            let why = match outcome {
                Ok(SaveOutcome::Saved) if !ed.dirty => {
                    saved.push((path, ed.provenance_to_record(), ed.bytes_for_disk()));
                    saved_texts.push(ed.document_text());
                    return;
                }
                Ok(SaveOutcome::Saved) => ed.status.clone(),
                Ok(SaveOutcome::DiskConflict) => String::from("changed on disk"),
                Ok(SaveOutcome::EncodingLoss) => {
                    format!("{} cannot hold every character", ed.encoding.name())
                }
                Ok(SaveOutcome::WriteProtected) => String::from("write-protected"),
                Err(e) => e.to_string(),
            };
            left.push((Some(path), why));
        };
        match only {
            Some(idx) => {
                if let Some(ed) = self.editor.editors.get_mut(idx) {
                    save(ed);
                }
            }
            None => {
                self.editor_layout
                    .all_groups_mut(&mut self.editor)
                    .flat_map(|g| g.editors.iter_mut())
                    .for_each(&mut save);
            }
        }
        if only.is_none() && !saved.is_empty() {
            self.sync_symbol_views();
        }
        // The same follow-ups as every other save path.
        for (path, ..) in &saved {
            self.reload_config_for_path(path);
            self.check_saved_file(path);
        }
        if let Some(lsp) = self.lsp.manager.as_ref() {
            for ((path, ..), text) in saved.iter().zip(saved_texts) {
                lsp.save_doc(path.clone(), text);
            }
        }
        for (path, seats, described) in saved {
            self.record_history_snapshot_of(&path, seats, described);
        }
        for ask in cell_saves {
            let (id, path) = (ask.id, ask.path.clone());
            match self.ask_to_save(ask) {
                true => asks.push((id, path)),
                false => left.push((Some(path), self.status.clone())),
            }
        }
        let left = left.into_iter().map(|(path, why)| match path {
            Some(p) => format!("{} ({why})", self.status_path(&p)),
            None => format!("untitled ({why})"),
        });
        (left.collect(), asks)
    }

    /// File: Revert File (#1285): drop the active tab's unsaved edits for
    /// the text on disk. One undo step, so Ctrl+Z brings the edits back.
    pub(super) fn revert_file(&mut self) {
        let Some(path) = self.editor.path.clone() else {
            self.status = String::from("This tab has no file to revert to");
            return;
        };
        let name = self.status_path(&path);
        if !self.editor.dirty {
            self.status = format!("{name} has no unsaved changes");
            return;
        }
        match self.editor.revert_as_undo_step() {
            Ok(()) => {
                self.sync_symbol_views();
                self.sync_open_file_poll_mtime();
                self.status = format!("Reverted {name}");
            }
            Err(e) => self.status = format!("Revert failed: {e}"),
        }
    }

    /// File: New Untitled Text File (#1580): a scratch tab with no path,
    /// focused; saving it asks where to write it.
    pub(super) fn new_untitled_file(&mut self) {
        // The lowest number no tab holds in any split group: each group
        // numbering its own would give two tabs the same name.
        let taken: Vec<usize> = self
            .editor_layout
            .all_groups(&self.editor)
            .flat_map(|group| group.editors.iter().filter_map(|e| e.untitled))
            .collect();
        let n = (1..).find(|n| !taken.contains(n)).unwrap_or(1);
        self.editor.new_untitled(n);
        self.focus_pane(Pane::Editor);
        self.status = format!("Untitled-{n}: saving asks where to write it");
    }

    /// File: Save As… (#1203): ask where to write the active tab's buffer.
    pub(super) fn open_save_as_prompt(&mut self) {
        if self.editor.has_non_text_view() {
            self.status = String::from("Save As works on text tabs; this one is a preview");
            return;
        }
        let target_dir = self.tree.root.clone();
        // Relative to `target_dir`, not `status_path`: in a multi-root
        // workspace `status_path` prepends the root folder name (`api/main.rs`),
        // which Save As would then join onto `/work/api` as `api/api/main.rs`
        // (#1075 review).
        let buffer = self
            .editor
            .path
            .as_deref()
            .map(|p| {
                p.strip_prefix(&target_dir)
                    .map(|rel| rel.to_string_lossy().into_owned())
                    .unwrap_or_else(|_| p.to_string_lossy().into_owned())
            })
            .unwrap_or_default();
        self.prompt = Some(Prompt {
            label: String::from("Save As"),
            buffer,
            caret: usize::MAX,
            anchor: None,
            kind: PromptKind::SaveAs,
            target_dir,
            error: None,
        });
    }

    /// Whether the active tab's buffer may be written to `path`; the error
    /// says why not. A file shared in this session
    /// has one writer, its owner, and a file that is open elsewhere has its
    /// own live text, which this buffer's must not be taken for.
    fn may_save_as(&self, path: &Path) -> Result<(), String> {
        let target = real_path(path);
        if self.is_collab_guest() && self.owner_saves(path) {
            return Err(String::from(
                "Shared folder: only the session owner can save a file here",
            ));
        }
        if self.editor.path.as_deref() == Some(path) {
            return Ok(());
        }
        let open = self
            .editor_layout
            .all_groups(&self.editor)
            .flat_map(|group| group.editors.iter())
            .filter(|e| e.tab_id != self.editor.tab_id)
            .filter_map(|e| e.path.as_deref())
            .any(|p| p == path || real_path(p) == target);
        if open {
            return Err(format!("{} is open in another tab", path.display()));
        }
        if self.is_live_in_session(&target) {
            return Err(format!(
                "{} is being edited in this session",
                path.display()
            ));
        }
        Ok(())
    }

    /// Write the active tab's buffer to `path` and move the tab there; the
    /// error says why not, with the tab left as it was.
    pub(super) fn save_as(&mut self, path: &Path) -> Result<(), String> {
        use crate::widgets::editor::SaveOutcome;
        self.may_save_as(path)?;
        let from = self.vim_buffer();
        let scope = path_scope_id(path);
        self.editor.save_cleanup = save_cleanup_in(&self.language_prefs, self.save_cleanup, scope);
        match self.editor.save_as(path) {
            Ok(SaveOutcome::Saved) => {
                self.vim_rename_buffer(&from);
                self.status = self.editor.status.clone();
                let seats = self.editor.provenance_to_record();
                let described = self.editor.bytes_for_disk();
                self.record_history_snapshot_of(path, seats, described);
                self.check_saved_file(path);
                self.sync_open_file_poll_mtime();
                if let Some(idx) = path.parent().and_then(|d| self.tree.index_of_dir(d)) {
                    self.tree.refresh_children(idx);
                }
                Ok(())
            }
            Ok(SaveOutcome::EncodingLoss) => Err(format!(
                "Some characters can't be written as {}",
                self.editor.encoding.name()
            )),
            Ok(SaveOutcome::WriteProtected) => Err(format!(
                "{} is write-protected: choose another name",
                path.display()
            )),
            Ok(SaveOutcome::DiskConflict) => unreachable!("save_as never checks for a conflict"),
            Err(e) => Err(format!("Save failed: {e}")),
        }
    }
}

/// The file `path` leads to, wherever a link or `..` puts it. One that does
/// not exist yet is placed in its real folder.
fn real_path(path: &Path) -> PathBuf {
    path.canonicalize()
        .ok()
        .or_else(|| Some(path.parent()?.canonicalize().ok()?.join(path.file_name()?)))
        .unwrap_or_else(|| path.to_path_buf())
}

/// How long a format-on-save waits for the formatter before writing the
/// file unformatted (#1491).
pub(super) const FORMAT_ON_SAVE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// Save All's status line: `before` editors were unsaved, `left` still are,
/// `pending` names the file whose write waits on its formatter, and
/// `active_refusal` is the active tab's own reason it is still unsaved.
pub(super) fn save_all_summary(
    before: usize,
    left: usize,
    pending: Option<&str>,
    active_refusal: String,
) -> String {
    let editors = |n: usize| format!("{n} editor{}", if n == 1 { "" } else { "s" });
    if left == 0
        && let Some(file) = pending
    {
        // Its write waits on the formatter (at most FORMAT_ON_SAVE_TIMEOUT):
        // not saved yet, so not counted as saved (#1491).
        match before.saturating_sub(1) {
            0 => format!("Formatting {file} before saving it"),
            saved => format!(
                "Saved {}; formatting {file} before saving it",
                editors(saved)
            ),
        }
    } else if left == 0 {
        format!("Saved {}", editors(before))
    } else if !active_refusal.is_empty() && pending.is_none() {
        // The active tab's own refusal names the reason and the key
        // that consents; a summary would bury it.
        active_refusal
    } else {
        format!(
            "Save All: {left} editor{} still unsaved - open {} and press Cmd+S",
            if left == 1 { "" } else { "s" },
            if left == 1 { "it" } else { "each" }
        )
    }
}

/// The directory this croft keeps hot-exit backups and sticky notes under
/// (#1578): `state`, after moving in what an earlier croft kept under
/// `cache`, which cache cleaners are free to delete. Run at every launch,
/// so a backup an older croft still writes to the cache is taken over too,
/// once that croft is gone (its own exit removes only the cache copy).
/// Notes are merged note by note into the state store, since an older
/// window may still be adding to its cache copy; lock files stay.
pub(crate) fn user_data_dir(cache: &Path, state: &Path) -> PathBuf {
    crate::hot_exit::move_tree(
        &cache.join("hot-exit"),
        &state.join("hot-exit"),
        &crate::hot_exit::owned_by_a_running_croft,
    );
    crate::sticky_notes::merge_stores(&cache.join("notes"), &state.join("notes"));
    crate::hot_exit::move_tree(&cache.join("notes"), &state.join("notes"), &|p| {
        p.extension().is_some_and(|x| x == "lock")
    });
    state.to_path_buf()
}

pub(super) fn sidebar_view_label(view: SidebarView) -> &'static str {
    match view {
        SidebarView::Explorer => "Explorer",
        SidebarView::Search => "Search",
        SidebarView::SourceControl => "SourceControl",
        SidebarView::Remote => "Remote",
        SidebarView::RunDebug => "RunDebug",
        SidebarView::Extensions => "Extensions",
        SidebarView::Testing => "Testing",
        SidebarView::CodeQL => "CodeQL",
    }
}

pub(super) fn sidebar_view_from_label(label: &str) -> Option<SidebarView> {
    match label {
        "Explorer" => Some(SidebarView::Explorer),
        "Search" => Some(SidebarView::Search),
        "SourceControl" => Some(SidebarView::SourceControl),
        "Remote" => Some(SidebarView::Remote),
        "RunDebug" => Some(SidebarView::RunDebug),
        "Extensions" => Some(SidebarView::Extensions),
        "Testing" => Some(SidebarView::Testing),
        "CodeQL" => Some(SidebarView::CodeQL),
        _ => None,
    }
}

/// The shell line a sudo save runs (#1379): `tee` copies the staged bytes
/// into `target` as root, writing in place so the file keeps its owner and
/// mode, and the staged copy is removed whether or not that worked.
pub(super) fn sudo_save_command(target: &str, staged: &str) -> String {
    let q = |s: &str| format!("'{}'", s.replace('\'', r"'\''"));
    format!(
        "sudo tee -- {} < {} > /dev/null; rm -f -- {}",
        q(target),
        q(staged),
        q(staged)
    )
}

/// Stage the bytes a sudo save writes (#1379) in a fresh file only this
/// user can read, since they may be a protected file's contents.
pub(super) fn stage_sudo_save(bytes: &[u8]) -> std::io::Result<PathBuf> {
    use std::io::Write as _;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let dir = std::env::temp_dir();
    let mut last = None;
    for seq in 0..16 {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let path = dir.join(format!(
            "croft-sudo-save-{}-{seq}-{nonce:08x}",
            std::process::id()
        ));
        match opts.open(&path) {
            Ok(mut file) => {
                return match file.write_all(bytes).and_then(|()| file.flush()) {
                    Ok(()) => Ok(path),
                    Err(e) => {
                        let _ = std::fs::remove_file(&path);
                        Err(e)
                    }
                };
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => last = Some(e),
            Err(e) => return Err(e),
        }
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("no free staging name")))
}

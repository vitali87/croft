//! Viewer controls for the spreadsheet, CSV and SQLite grid, PDF, archives, hex, rendered
//! logs, and the Markdown preview with its scroll sync.

use super::*;

impl App {
    /// Cmd+F on a hex tab (#172): a single-line input popup, per croft's
    /// inputs-in-popups rule. Hex byte pairs or literal ASCII.
    pub(super) fn open_hex_find_prompt(&mut self) {
        use crate::widgets::input_prompt::{InputPrompt, InputPurpose};
        if self.editor.hex.is_none() {
            return;
        }
        // Which reading a hex-shaped query gets depends on the column the
        // search starts from (#1644), so the title says it.
        let text_side = self.editor.hex.as_ref().is_some_and(|v| v.ascii_focus);
        self.open_input_prompt(
            InputPrompt::new(
                InputPurpose::HexFind,
                if text_side {
                    "Find in Hex (text)"
                } else {
                    "Find in Hex"
                },
                if text_side {
                    "text"
                } else {
                    "hex bytes (de ad be ef) or text"
                },
            )
            .with_hint(if text_side {
                "Enter finds this text · Esc cancels"
            } else {
                "\"1234\" finds hex-looking text · Enter · Esc cancels"
            }),
        );
    }

    /// Markdown: Toggle Preview — flips the active tab between source and the
    /// rendered view; explains itself on a non-Markdown tab.
    pub(super) fn toggle_markdown_preview(&mut self) {
        if self.editor.toggle_markdown_preview() {
            self.status = if self.editor.markdown_preview.is_some() {
                String::from("Markdown Preview")
            } else {
                String::from("Markdown source")
            };
        } else {
            self.status = String::from("Markdown Preview needs a Markdown file");
        }
    }

    /// Markdown: Open Preview to the Side (#1605, VS Code's
    /// `markdown.showPreviewToSide`): the active Markdown file rendered in
    /// the next editor group, or in a new group to the right when there is
    /// none, showing what is typed here as it is typed
    /// ([`App::sync_markdown_side_previews`]). Focus stays on the source,
    /// which a tab showing the preview turns back into.
    pub(super) fn open_markdown_preview_to_side(&mut self) {
        let Some(path) = self.editor.path.clone() else {
            self.status = String::from("Open Preview to the Side: save the file first");
            return;
        };
        if self.editor.language() != Some(crate::highlight::LangKind::Markdown)
            || self.editor.has_non_text_view()
        {
            self.status = String::from("Markdown Preview needs a Markdown file");
            return;
        }
        if self.editor.markdown_preview.is_some() {
            self.editor.toggle_markdown_preview();
        }
        let source = self.editor_layout.active_dfs_index();
        let opened = if source + 1 < self.editor_layout.leaf_count() {
            let here = std::mem::take(&mut self.editor);
            self.editor = self.editor_layout.refocus_to_dfs(here, source + 1);
            self.editor.open_preview(&path)
        } else {
            let mut group = EditorTabs::default();
            let opened = group.open_preview(&path);
            if opened.is_ok() {
                group.copy_view_position_from(&self.editor);
                let here = std::mem::replace(&mut self.editor, group);
                self.editor_layout
                    .split_active(here, editor_layout::SplitDir::Horizontal, true);
            }
            opened
        };
        if opened.is_ok() && self.editor.markdown_preview.is_none() {
            self.editor.toggle_markdown_preview();
        }
        if self.editor_layout.active_dfs_index() != source {
            let side = std::mem::take(&mut self.editor);
            self.editor = self.editor_layout.refocus_to_dfs(side, source);
        }
        // The side pane comes up at the source's place and with its text.
        self.md_scroll_synced = None;
        self.sync_markdown_side_previews();
        self.focus_pane(Pane::Editor);
        self.status = match opened {
            Ok(()) => format!("Previewing {} to the side", self.status_path(&path)),
            Err(e) => format!("Open Preview to the Side: {e}"),
        };
    }

    /// Start a mouse selection over a rendered ANSI log (#257).
    ///
    /// Mirrors `begin_preview_selection`: a log tab's `lines` is a one-line
    /// stub, so the editor's own selection coordinates cannot describe it and
    /// the view carries its own, in absolute (line, char column).
    pub(super) fn begin_log_selection(&mut self, col: u16, row: u16) -> bool {
        let scroll = self.editor.scroll;
        let Some(log) = self.editor.log.as_mut() else {
            return false;
        };
        if !rect_contains(log.last_body, col, row) {
            if log.has_selection() {
                log.selection = None;
                log.dragging = false;
            }
            return false;
        }
        let cell = log_cell_at(log, scroll, col, row);
        log.selection = Some((cell, cell));
        log.dragging = true;
        self.focus_pane(Pane::Editor);
        true
    }

    /// Ctrl+click a `path:line` printed in a RENDERED log (#257).
    ///
    /// Scanned against the escape-free text, not the raw bytes: the
    /// reference's column in the file is not its column on screen once SGR
    /// sequences are stripped, and a path can sit inside an escape entirely.
    /// `log_cell_at` already maps a screen cell to that text's column.
    ///
    /// Dispatched ahead of `begin_log_selection`, which runs before the
    /// editor's own Ctrl handling and would otherwise swallow the gesture
    /// into a selection drag. Relative paths resolve against the workspace
    /// root - a log has no shell cwd to consult, unlike a terminal pane.
    pub(super) fn log_file_click(&mut self, col: u16, row: u16) -> bool {
        let scroll = self.editor.scroll;
        let Some(log) = self.editor.log.as_ref() else {
            return false;
        };
        if !rect_contains(log.last_body, col, row) {
            return false;
        }
        let (line, column) = log_cell_at(log, scroll, col, row);
        let Some(text) = log.visible_text(line).map(str::to_string) else {
            return false;
        };
        let Some(fr) = crate::file_ref::file_ref_at(&text, column) else {
            return false;
        };
        let raw = std::path::PathBuf::from(&fr.path);
        let abs = if let Some(rest) = fr.path.strip_prefix("~/") {
            match std::env::var_os("HOME") {
                Some(h) => std::path::PathBuf::from(h).join(rest),
                None => return false,
            }
        } else if raw.is_absolute() {
            raw
        } else {
            self.tree.root.join(raw)
        };
        // Only when it resolves to a real file, which is also what filters
        // lookalikes like `host.com:443`.
        if !abs.is_file() {
            return false;
        }
        self.open_resolved_file_ref(&abs, fr.line, fr.column, fr.end_line)
    }

    /// Extend a live log drag and finish it on release.
    pub(super) fn update_log_selection(&mut self, m: MouseEvent) -> bool {
        let scroll = self.editor.scroll;
        let copy_on_select = self.copy_on_select;
        let Some(log) = self.editor.log.as_mut() else {
            return false;
        };
        if !log.dragging {
            return false;
        }
        match m.kind {
            MouseEventKind::Drag(MouseButton::Left) => {
                let body = log.last_body;
                // Clamp to the body: dragging past an edge extends to it
                // rather than dropping the gesture.
                let col = m
                    .column
                    .clamp(body.x, body.x + body.width.saturating_sub(1));
                let row = m.row.clamp(body.y, body.y + body.height.saturating_sub(1));
                let head = log_cell_at(log, scroll, col, row);
                if let Some((anchor, _)) = log.selection {
                    log.selection = Some((anchor, head));
                }
                true
            }
            MouseEventKind::Up(MouseButton::Left) => {
                log.dragging = false;
                if copy_on_select {
                    self.copy_log_selection();
                }
                true
            }
            _ => false,
        }
    }

    /// Put the log selection on the clipboard, saying so when the copy was
    /// clamped rather than leaving the user with silently less than they
    /// selected.
    pub(super) fn copy_log_selection(&mut self) -> bool {
        let Some(log) = self.editor.log.as_ref() else {
            return false;
        };
        if !log.has_selection() {
            return false;
        }
        let (text, clamped) = log.selection_text();
        if text.is_empty() {
            return false;
        }
        let bytes = text.len();
        let landing = self.copy_where_pasted(&text);
        // Say what was actually copied. `clamped` is true for the byte CAP
        // and for a sweep that ran out of budget on escape-heavy text, and in
        // the second case the copy can be far short of the cap: naming the
        // cap then tells the user they got four megabytes when they got a
        // fraction of one.
        self.status = if clamped {
            format!(
                "Copied {bytes} bytes{}; the selection was larger than one copy allows",
                landing.note()
            )
        } else {
            format!("Copied {bytes} bytes{}", landing.note())
        };
        true
    }

    /// Start a drag-selection in the rendered Markdown/document preview
    /// when `(col, row)` lands inside it. Returns true when the press was
    /// consumed, so the normal editor click path is skipped: the source
    /// buffer is not visible, and a caret there would serve nobody.
    pub(super) fn begin_preview_selection(&mut self, col: u16, row: u16) -> bool {
        if let Some(idx) = self.preview_runnable_at(col, row) {
            self.run_markdown_block(idx);
            return true;
        }
        let is_double =
            self.editor_click
                .is_double(std::time::Instant::now(), col, row, KeyModifiers::NONE);
        let nb_click = self
            .editor
            .markdown_preview
            .as_ref()
            .filter(|m| m.notebook && rect_contains(m.last_area, col, row))
            .map(|md| {
                let vis = (row - md.last_area.y) as usize + md.scroll as usize;
                let clicked_cell = md.notebook_cell_at_row(vis);
                let editing_cell = md.notebook_editing.as_ref().map(|e| e.cell_index);
                (vis, clicked_cell, editing_cell, md.last_area.x)
            });
        if let Some((vis, clicked_cell, editing_cell, area_x)) = nb_click {
            self.focus_pane(Pane::Editor);
            if let Some(cell) = clicked_cell {
                if is_double {
                    self.editor_click.clear();
                } else {
                    self.editor_click.record(
                        std::time::Instant::now(),
                        col,
                        row,
                        KeyModifiers::NONE,
                    );
                }
                if let Some(ed_cell) = editing_cell {
                    if ed_cell != cell {
                        self.editor.commit_notebook_edit();
                        self.notebook_select_cell(cell);
                    } else if let Some(md) = self.editor.markdown_preview.as_mut()
                        && let Some(ed) = md.notebook_editing.as_mut()
                    {
                        let first_vis = md
                            .row_of_line
                            .get(ed.first_edit_line)
                            .copied()
                            .unwrap_or(ed.first_edit_line);
                        if let Some(target_row) = vis.checked_sub(first_vis)
                            && target_row < ed.lines.len()
                        {
                            ed.place_caret(
                                target_row,
                                usize::from(col.saturating_sub(area_x)),
                                md.last_area.width,
                            );
                            self.editor.refresh_notebook_edit();
                        }
                    }
                    return true;
                }
                self.notebook_select_cell(cell);
                if is_double {
                    self.notebook_start_edit(Some(cell));
                    return true;
                }
            }
            if let Some(md) = self.editor.markdown_preview.as_mut()
                && rect_contains(md.last_area, col, row)
            {
                let cell = (row - md.last_area.y, col - md.last_area.x);
                md.selection = Some((cell, cell));
                md.dragging = true;
            }
            return true;
        }
        let Some(md) = self.editor.markdown_preview.as_mut() else {
            return false;
        };
        md.links.focused = None;
        if !rect_contains(md.last_area, col, row) {
            // A press elsewhere drops the selection, like the editor's.
            if md.has_selection() {
                md.selection = None;
                md.dragging = false;
            }
            return false;
        }
        let cell = (row - md.last_area.y, col - md.last_area.x);
        md.selection = Some((cell, cell));
        md.dragging = true;
        self.focus_pane(Pane::Editor);
        true
    }

    /// The runnable fence whose play glyph sits under screen `(col, row)`
    /// (#353): the glyph cell itself, the first column of the block's first
    /// visual row - one column, so a drag-selection starting beside it is
    /// still a selection.
    pub(super) fn preview_runnable_at(&self, col: u16, row: u16) -> Option<usize> {
        let md = self.editor.markdown_preview.as_ref()?;
        if !rect_contains(md.last_area, col, row) || col != md.last_area.x {
            return None;
        }
        let visual = (row - md.last_area.y) as usize + md.scroll as usize;
        md.run_rows.iter().position(|r| *r == visual)
    }

    /// The keyboard uses the click handler's targets and scheme checks.
    pub(super) fn preview_link_key(&mut self, key: KeyEvent) -> bool {
        let Some(md) = self.editor.markdown_preview.as_mut() else {
            return false;
        };
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        match key.code {
            KeyCode::Tab | KeyCode::BackTab
                if matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT) =>
            {
                self.status = match md.focus_link(shift || key.code == KeyCode::BackTab) {
                    Some(dest) => format!("{dest} (Enter to follow, Esc to clear)"),
                    None => "No links in this preview".into(),
                };
            }
            KeyCode::Enter if key.modifiers.is_empty() => {
                let Some(index) = md.links.focused.take() else {
                    return false;
                };
                self.follow_preview_link(index);
            }
            KeyCode::Esc if md.links.focused.take().is_some() => {
                self.status = "Link selection cleared".into();
            }
            _ => return false,
        }
        true
    }

    /// Follow link `idx` of the open preview (#931), as VS Code's preview
    /// does: `#heading` scrolls to it, `http(s)` opens in the browser, and a
    /// relative path opens in the editor (`#L3` at that line; a Markdown
    /// file rendered, at its `#heading`). Any other scheme is refused.
    pub(super) fn follow_preview_link(&mut self, idx: usize) {
        let Some(dest) = (self.editor.markdown_preview.as_ref())
            .and_then(|md| Some(md.links.links.get(idx)?.dest.trim().to_string()))
        else {
            return;
        };
        if let Some(frag) = dest.strip_prefix('#') {
            let md = self.editor.markdown_preview.as_mut();
            self.status = if md.is_some_and(|md| md.scroll_to_heading(frag)) {
                format!("Went to {dest}")
            } else {
                format!("No heading {dest} in this document")
            };
            return;
        }
        let lower = dest.to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            return self.open_url_for_user(&dest);
        }
        if dest.contains(':') {
            self.status = format!("Refused to open non-web link: {dest}");
            return;
        }
        let (path, frag) = dest
            .split_once('#')
            .map_or((dest.as_str(), None), |(p, f)| (p, Some(f)));
        // A query is no part of the file's name: GitHub READMEs link to
        // `guide.md?plain=1` for its source, as images add `?raw=true`.
        let path = path.split_once('?').map_or(path, |(p, _)| p);
        let path = crate::shell_integration::percent_decode(path.as_bytes());
        let path = String::from_utf8_lossy(&path);
        // `/docs/x.md` is from the workspace root, as GitHub reads it.
        let doc_dir = self.editor.path.as_ref().and_then(|p| p.parent());
        let base = doc_dir
            .filter(|_| !path.starts_with('/'))
            .map_or_else(|| self.active_workspace_root(), Path::to_path_buf);
        let abs = base.join(path.trim_start_matches('/'));
        let lines = frag.and_then(|f| {
            let mut n = f
                .split('-')
                .map(|n| n.strip_prefix('L')?.parse::<u32>().ok());
            Some((n.next()??, n.next().flatten()))
        });
        let (line, end) = lines.unwrap_or((1, None));
        if !self.open_resolved_file_ref(&abs, line, None, end) {
            self.status = format!("No file at {dest}");
            return;
        }
        if lines.is_none()
            && (self.editor.markdown_preview.is_some() || self.editor.toggle_markdown_preview())
            && let Some(frag) = frag
            && let Some(md) = self.editor.markdown_preview.as_mut()
        {
            md.scroll_to_heading(frag);
        }
    }

    /// Extend a live preview drag and finish it on release. Returns true
    /// when the event was consumed.
    pub(super) fn update_preview_selection(&mut self, m: MouseEvent) -> bool {
        let Some(md) = self.editor.markdown_preview.as_mut() else {
            return false;
        };
        if !md.dragging {
            return false;
        }
        match m.kind {
            MouseEventKind::Drag(MouseButton::Left) => {
                // Clamp to the view: dragging past an edge extends to it
                // rather than dropping the gesture.
                let area = md.last_area;
                let row = m.row.clamp(area.y, area.y + area.height.saturating_sub(1)) - area.y;
                let col = m
                    .column
                    .clamp(area.x, area.x + area.width.saturating_sub(1))
                    - area.x;
                if let Some((anchor, _)) = md.selection {
                    md.selection = Some((anchor, (row, col)));
                }
                true
            }
            MouseEventKind::Up(MouseButton::Left) => {
                md.dragging = false;
                // A click or Ctrl+click (#1848) that did not drag follows
                // the link under it (#931); a drag from a link selects.
                if let Some(i) = md.link_at(m.column, m.row).filter(|_| !md.has_selection()) {
                    self.follow_preview_link(i);
                    return true;
                }
                // Mirror the editor's copy-on-select setting so a finished
                // drag lands on the clipboard when the user asked for that.
                if self.copy_on_select {
                    let text = self
                        .editor
                        .markdown_preview
                        .as_ref()
                        .map(|md| md.selection_text())
                        .unwrap_or_default();
                    if !text.is_empty() {
                        self.copy_where_pasted(&text);
                    }
                }
                true
            }
            _ => false,
        }
    }

    /// Fold in the background index of an open rendered log (#394).
    ///
    /// Returns whether a repaint is due: the header's line count and the
    /// scroll range moved. When the pass finishes, an open find bar has its
    /// count re-run, since the count it shows was taken against a partial
    /// index and flagged as such; a step the user makes next reaches the
    /// tail on its own.
    pub fn poll_log_index(&mut self) -> bool {
        let Some(log) = self.editor.log.as_mut() else {
            return false;
        };
        if !log.indexing() {
            return false;
        }
        let changed = log.poll_index();
        let indexing = log.indexing();
        // A reload's kept place may lie past what was indexed so far.
        if changed {
            self.editor.settle_log_reload();
        }
        if indexing {
            return changed;
        }
        let Some(log) = self.editor.log.as_ref() else {
            return true;
        };
        if let Some(state) = self.editor_find.as_ref()
            && !state.query.is_empty()
        {
            let (count, truncated) = log.count_matches(&state.query, state.opts);
            if let Some(state) = self.editor_find.as_mut() {
                state.set_match_count(count, truncated);
            }
        }
        true
    }

    /// Scroll sync between split panes (#619): when the focused pane shows a
    /// Markdown file and another pane shows the same file the other way
    /// (source beside preview), the other one follows. Returns true when it
    /// moved anything.
    pub fn sync_markdown_scroll(&mut self) -> bool {
        let active = &*self.editor;
        let Some(path) = active.path.as_deref() else {
            self.md_scroll_synced = None;
            return false;
        };
        // What the focused pane says the position is, in source lines.
        let (leads_preview, line) = match active.markdown_preview.as_ref() {
            Some(md) => match md.source_line_at_top() {
                Some(line) => (true, line),
                None => return false,
            },
            None => (false, active.scroll),
        };
        // Compared in place: a pass where neither pane moved copies nothing.
        if self
            .md_scroll_synced
            .as_ref()
            .is_some_and(|(p, l, n)| p == path && *l == leads_preview && *n == line)
        {
            return false;
        }
        let path = path.to_path_buf();
        let mut moved = false;
        for group in self.editor_layout.inactive_groups_mut() {
            let idx = group.active_index();
            let Some(tab) = group.editors.get_mut(idx) else {
                continue;
            };
            if tab.path.as_deref() != Some(path.as_path()) {
                continue;
            }
            match (leads_preview, tab.markdown_preview.as_mut()) {
                (false, Some(md)) if md.source_map.len() > 1 => {
                    md.scroll_to_source = Some(line);
                    moved = true;
                }
                (true, None) => {
                    tab.scroll = line.min(tab.lines.len().saturating_sub(1));
                    moved = true;
                }
                _ => {}
            }
        }
        self.md_scroll_synced = Some((path, leads_preview, line));
        moved
    }

    /// Open Preview to the Side (#1605): a split's Markdown preview renders
    /// the text being typed in the source pane beside it. Each pane's tab is
    /// a buffer of its own, and nobody types into the preview's, so it showed
    /// the file as last loaded. The panes pair as in
    /// [`App::sync_markdown_scroll`], the focused pane's tab the preferred
    /// source; a preview left with no source beside it shows its own buffer
    /// again. The preview's buffer is never touched, so it stays clean.
    /// Returns true when a preview was rebuilt.
    pub fn sync_markdown_side_previews(&mut self) -> bool {
        // Most passes have no such preview in front of any pane: nothing to
        // pair, and no list of the front tabs to build.
        let side_preview = |ed: &crate::widgets::editor::Editor| {
            ed.markdown_preview
                .as_ref()
                .is_some_and(|md| !md.notebook && md.doc_path.is_none())
        };
        if !self.editor_layout.all_groups(&self.editor).any(|group| {
            group
                .editors
                .get(group.active_index())
                .is_some_and(side_preview)
        }) {
            return false;
        }
        let mut tabs: Vec<&mut crate::widgets::editor::Editor> = self
            .editor_layout
            .all_groups_mut(&mut self.editor)
            .filter_map(|group| {
                let idx = group.active_index();
                group.editors.get_mut(idx)
            })
            .collect();
        let mut changed = false;
        for p in 0..tabs.len() {
            let follows = match tabs[p].markdown_preview.as_ref() {
                Some(md) if !md.notebook && md.doc_path.is_none() => md.follows,
                _ => continue,
            };
            let source = (0..tabs.len()).find(|&s| {
                s != p
                    && tabs[s].path.is_some()
                    && tabs[s].path == tabs[p].path
                    && tabs[s].markdown_preview.is_none()
                    && !tabs[s].has_non_text_view()
            });
            let wanted = source.map(|s| (tabs[s].edit_seq, tabs[s].undo_step_id));
            let built = tabs[p]
                .markdown_preview
                .as_ref()
                .is_some_and(|md| md.built_seq == tabs[p].edit_seq);
            // A preview of its own buffer is rebuilt by its render, as ever.
            if wanted == follows && (built || wanted.is_none()) {
                continue;
            }
            match source {
                Some(s) => {
                    let text = tabs[s].lines.join("\n");
                    tabs[p].rebuild_markdown_preview_from(&text, wanted);
                }
                None => tabs[p].rebuild_markdown_preview(),
            }
            changed = true;
        }
        changed
    }

    /// Palette "Log: Toggle Highlighting (tailspin)" and the Settings row
    /// (#466): flip tailspin colouring for every open rendered log, steer
    /// the default for logs opened later, and persist the preference.
    pub fn toggle_log_highlight(&mut self) {
        self.set_log_highlight(!self.log_highlight);
        self.status = if self.log_highlight {
            String::from("Log highlighting (tailspin): on")
        } else {
            String::from("Log highlighting (tailspin): off")
        };
        if !cfg!(test) {
            self.report_unsaved_setting(crate::prefs::save_disable_log_highlight(
                !self.log_highlight,
            ));
        }
    }

    /// Apply a log-highlight setting everywhere it lives (#466): the app's
    /// field, the log view's opening default for logs opened later, and
    /// every log view and plain `.log` text tab already open in any split
    /// group. Shared by the palette / Settings toggle and by a settings
    /// remerge (a workspace layer setting `disable_log_highlight`), so the
    /// two cannot drift.
    pub(super) fn set_log_highlight(&mut self, on: bool) {
        self.log_highlight = on;
        seed_log_highlight_default(on);
        for group in self.editor_layout.all_groups_mut(&mut self.editor) {
            for ed in &mut group.editors {
                if let Some(log) = ed.log.as_mut() {
                    log.set_highlight(on);
                }
                // A plain `.log` open as text wears the same colours (#1537).
                ed.refresh_log_highlight();
            }
        }
    }

    /// Step the focused PDF preview by `delta` pages, wrapping at the
    /// document ends. The overlay re-bakes on its own (the page is part of
    /// its re-emit key). Deliberate gestures only - arrows, menu; the wheel
    /// goes through [`Self::wheel_pdf_page`].
    pub(super) fn step_pdf_page(&mut self, delta: i32) {
        self.editor.change_pdf_page(delta);
    }

    /// Wheel paging for the PDF preview. Differs from the key path twice
    /// over: it clamps at the document ends (no scroll wheel wraps a PDF),
    /// and a same-direction repeat inside the cooldown is dropped - a
    /// momentum flick's burst of wheel events must coalesce into one page
    /// step, not race through a page per event. A reversal is deliberate
    /// and always passes.
    pub(super) fn wheel_pdf_page(&mut self, delta: i32) {
        let doc = self.editor.path.clone();
        if pdf_wheel_cooling(self.last_pdf_wheel.as_ref(), delta, &doc) {
            return;
        }
        // From the page asked for last: the one on screen may still be
        // rendering the previous step (#2824).
        let Some(cur) = self.editor.pdf_target_page() else {
            return;
        };
        let target = if delta >= 0 {
            cur.saturating_add(delta as u32)
        } else {
            cur.saturating_sub(delta.unsigned_abs()).max(1)
        };
        self.editor.set_pdf_page(target);
        self.last_pdf_wheel = Some((std::time::Instant::now(), delta.signum(), doc));
    }

    pub(super) fn jump_pdf_page(&mut self, page: u32) {
        self.editor.set_pdf_page(page);
    }

    /// Resolve the PDF link under a click at screen cell (`col`, `row`) on
    /// the focused PDF preview, from the current page's link regions, kept
    /// on the tab until the page changes. Before the first click on a page
    /// they are read on a job (#2824), and the click acts when they are in
    /// ([`Self::poll_pdf_previews`]).
    pub(super) fn pdf_link_target_at(
        &mut self,
        col: u16,
        row: u16,
    ) -> Option<crate::pdf::LinkTarget> {
        let side = self.focused_image_side();
        let (cw_px, ch_px) = self.cell_pixel?;
        let frac = {
            let image = self.editor.image.as_ref()?;
            let pdf = image.pdf.as_ref()?;
            let layout = self.overlays.editor[side].layout()?;
            // A stale overlay (different tab, or a page flip the next frame
            // hasn't baked yet) must not hit-test the wrong page's geometry.
            if layout.path != pdf.source_path || layout.page != pdf.current_page {
                return None;
            }
            crate::iterm2_inline::cell_source_fraction(
                (
                    col.checked_sub(layout.cell_x)?,
                    row.checked_sub(layout.cell_y)?,
                ),
                (cw_px, ch_px),
                (layout.cell_w, layout.cell_h),
                (image.pixel_w, image.pixel_h),
            )?
        };
        let pdf = self.editor.image.as_ref()?.pdf.as_ref()?;
        let Some(links) = pdf.links.as_ref() else {
            self.editor.read_pdf_links_for(frac);
            return None;
        };
        Some(links.link_at(frac)?.target.clone())
    }

    /// Settle the PDF previews' work that finished off the UI thread
    /// (#2824): a page that landed is shown, and a click that waited for its
    /// page's links acts now. Whether anything on screen changed.
    pub(super) fn poll_pdf_previews(&mut self) -> bool {
        let mut changed = false;
        // What the tab in front says once its work lands: a page that would
        // not render, or a file the PDF viewer turned away to the hex viewer.
        // Its open said "Opened …" long before (#2829 review).
        // Only the tab's own PDF work writes its status, so a tab with none
        // running keeps what it said and it is not copied.
        let said = self
            .editor
            .pdf_jobs
            .busy()
            .then(|| self.editor.status.clone());
        // Whether a rebuild on disk finished rendering, said or not.
        let mut rebuilt = false;
        for (g, group) in self
            .editor_layout
            .all_groups_mut(&mut self.editor)
            .enumerate()
        {
            let active = group.active_index();
            for (i, editor) in group.editors.iter_mut().enumerate() {
                let rebuilding = editor.pdf_jobs.reloading();
                changed |= editor.poll_pdf_jobs();
                rebuilt |= rebuilding && !editor.pdf_jobs.reloading();
                // A click acts on the preview in front: one left waiting on
                // a tab or group the user has since left is dropped, so it
                // never fires on their return.
                if (g, i) != (0, active) {
                    editor.pdf_jobs.waiting_click = None;
                }
            }
        }
        if said.is_some_and(|said| self.editor.status != said) {
            self.status = self.editor.status.clone();
            changed = true;
        }
        // A rebuild on disk that landed is said as the sweep says a reload
        // (#2827).
        let mut landed = self.editor.take_landed_reloads();
        for group in self.editor_layout.inactive_groups_mut() {
            let more = group.take_landed_reloads();
            landed.reloaded.extend(more.reloaded);
            landed.failed.extend(more.failed);
        }
        if !landed.is_empty() {
            self.announce_external_changes(landed);
            changed = true;
        }
        if rebuilt {
            // The file may have been written again while it rendered, and
            // the sweeps meanwhile left it alone (one rebuild at a time):
            // look again now, or that write waits for some other change on
            // disk to be noticed at all. A rebuild that failed quietly,
            // because the file had moved on, is the likeliest case of all
            // (#2830 review).
            self.reload_open_file_after_external_change();
            changed = true;
        }
        let links_in = self
            .editor
            .image
            .as_ref()
            .and_then(|i| i.pdf.as_ref())
            .is_some_and(|pdf| pdf.links.is_some());
        let clicked = links_in
            .then(|| self.editor.pdf_jobs.waiting_click.take())
            .flatten();
        if let Some(frac) = clicked {
            let target = self
                .editor
                .image
                .as_ref()
                .and_then(|i| i.pdf.as_ref())
                .and_then(|pdf| pdf.links.as_ref())
                .and_then(|links| links.link_at(frac))
                .map(|link| link.target.clone());
            if let Some(target) = target {
                self.follow_pdf_link(target);
            }
            changed = true;
        }
        changed
    }

    /// Follow a PDF link: an external URL opens in the browser (via the drop
    /// relay on a remote session), an internal target flips to its page.
    pub(super) fn follow_pdf_link(&mut self, target: crate::pdf::LinkTarget) {
        match target {
            crate::pdf::LinkTarget::Url(url) => {
                self.open_web_url(&url, WebOpenOpts::default());
            }
            crate::pdf::LinkTarget::Page(page) => self.jump_pdf_page(page),
        }
    }

    pub(super) fn focused_image_side(&self) -> usize {
        // There are physically two overlay slots (left/right column), and
        // only the two-column split keys them by group: every other layout -
        // unsplit, or a grid of three or more groups - bakes the active
        // group into slot 0 (see the render path). Indexing by DFS position
        // here panicked on a PDF click in the third group of a grid.
        if self.editor_layout.leaf_count() == 2 {
            self.editor_layout.active_dfs_index()
        } else {
            0
        }
    }

    /// Sheet: Sort by Column (#578): sort the open CSV/TSV sheet's rows by
    /// the cursor's column, reversing when it is already sorted that way.
    /// A reorder is an edit, as in a spreadsheet: it marks the sheet
    /// unsaved. xlsx is left out, since its edits are written back by
    /// row, and so are the read-only kinds.
    pub(super) fn sort_sheet_by_column(&mut self) {
        let Some(sheet) = self.editor.sheet.as_mut() else {
            self.status = String::from("Open a CSV or TSV file to sort it");
            return;
        };
        if !matches!(
            sheet.kind,
            crate::sheet::SheetKind::Csv | crate::sheet::SheetKind::Tsv
        ) {
            self.status = String::from("Sorting is for CSV and TSV sheets");
            return;
        }
        let current = sheet.current_sheet;
        let Some(data) = sheet.sheets.get_mut(current) else {
            return;
        };
        let col = data.cur_col;
        let name = data
            .headers
            .get(col)
            .filter(|h| !h.is_empty())
            .cloned()
            .unwrap_or_else(|| format!("column {}", col + 1));
        sheet.commit_edit();
        let ascending = sheet.sort_rows(col);
        let dirty = sheet.dirty;
        self.editor.set_dirty(dirty);
        self.status = format!(
            "Sorted by {name}, {}",
            if ascending { "ascending" } else { "descending" }
        );
    }

    /// Navigate and edit sheets. Undo and redo share their command palette
    /// routes, including while the grid has an unfinished entry.
    pub(super) fn handle_sheet_key(&mut self, key: KeyEvent) {
        let visible = sheet_visible_rows(self.editor.last_inner);
        let Some(sheet) = self.editor.sheet.as_mut() else {
            return;
        };
        let editable = sheet.editable();
        let read_only = match sheet.kind.paged() {
            true => "This table is read-only",
            false => "This workbook format is read-only (xls/ods/xlsb)",
        };
        if editable && !key.modifiers.contains(KeyModifiers::ALT) {
            use crate::widgets::command_palette::Command;
            if is_editor_undo_key(key) {
                self.run_command(Command::Undo);
                return;
            }
            if is_editor_redo_key(key)
                || (key.modifiers == KeyModifiers::CONTROL
                    && matches!(key.code, KeyCode::Char('y' | 'Y')))
            {
                self.run_command(Command::Redo);
                return;
            }
        }
        let total_sheets = sheet.sheets.len();
        let current = sheet.current_sheet;
        let plain = !key.modifiers.contains(KeyModifiers::CONTROL)
            && !key.modifiers.contains(KeyModifiers::SUPER)
            && !key.modifiers.contains(KeyModifiers::ALT);
        // In-grid cell editor (#177): it owns every key while open.
        if sheet.editing.is_some() {
            let (commit, next) = {
                let edit = sheet.editing.as_mut().expect("checked");
                match key.code {
                    KeyCode::Esc => {
                        sheet.editing = None;
                        return;
                    }
                    KeyCode::Enter => (true, (1i64, 0i64)),
                    KeyCode::Tab => (true, (0, 1)),
                    KeyCode::BackTab => (true, (0, -1)),
                    KeyCode::Backspace => {
                        if edit.cursor > 0 {
                            let i = floor_char(&edit.value, edit.cursor - 1);
                            edit.value.remove(i);
                            edit.cursor = i;
                        }
                        (false, (0, 0))
                    }
                    KeyCode::Delete => {
                        if edit.cursor < edit.value.len() {
                            edit.value.remove(edit.cursor);
                        }
                        (false, (0, 0))
                    }
                    KeyCode::Left => {
                        if edit.cursor > 0 {
                            edit.cursor = floor_char(&edit.value, edit.cursor - 1);
                        }
                        (false, (0, 0))
                    }
                    KeyCode::Right => {
                        if edit.cursor < edit.value.len() {
                            edit.cursor = ceil_char(&edit.value, edit.cursor + 1);
                        }
                        (false, (0, 0))
                    }
                    KeyCode::Home => {
                        edit.cursor = 0;
                        (false, (0, 0))
                    }
                    KeyCode::End => {
                        edit.cursor = edit.value.len();
                        (false, (0, 0))
                    }
                    KeyCode::Char(c) if plain => {
                        edit.value.insert(edit.cursor, c);
                        edit.cursor += c.len_utf8();
                        (false, (0, 0))
                    }
                    _ => (false, (0, 0)),
                }
            };
            if commit {
                if !editable {
                    // Belt-and-braces (#201 review): editing should never
                    // start on a read-only kind, but a commit must not
                    // mutate one either.
                    sheet.editing = None;
                    self.status = String::from("This view is read-only");
                    return;
                }
                let Some((r, c)) = self.editor.commit_cell() else {
                    return;
                };
                let data = &mut self.editor.sheet.as_mut().expect("checked").sheets[current];
                data.cur_row = r
                    .saturating_add_signed(next.0 as isize)
                    .min(data.row_count().saturating_sub(1));
                data.cur_col = c
                    .saturating_add_signed(next.1 as isize)
                    .min(data.col_count().saturating_sub(1));
                sheet_follow_cursor(
                    self.editor.sheet.as_mut().expect("checked"),
                    current,
                    visible,
                );
            }
            return;
        }
        let data = match sheet.sheets.get_mut(current) {
            Some(d) => d,
            None => return,
        };
        let row_count = data.rows.len();
        let col_count = data.col_widths.len();
        match key.code {
            KeyCode::Down => {
                data.cur_row = (data.cur_row + 1).min(row_count.saturating_sub(1));
            }
            KeyCode::Up => data.cur_row = data.cur_row.saturating_sub(1),
            KeyCode::Right => {
                data.cur_col = (data.cur_col + 1).min(col_count.saturating_sub(1));
            }
            KeyCode::Left => data.cur_col = data.cur_col.saturating_sub(1),
            KeyCode::PageDown => {
                // A database (#201 review): at the bottom of the loaded
                // batch, fetch the NEXT page instead of stopping.
                if sheet.kind.paged() && data.cur_row + visible.max(1) >= row_count {
                    self.sqlite_page_step(1);
                    return;
                }
                data.cur_row = (data.cur_row + visible).min(row_count.saturating_sub(1));
            }
            KeyCode::PageUp => {
                if sheet.kind.paged() && data.cur_row == 0 && data.scroll_row == 0 {
                    self.sqlite_page_step(-1);
                    return;
                }
                data.cur_row = data.cur_row.saturating_sub(visible);
            }
            KeyCode::Home | KeyCode::End
                if sheet.kind.paged()
                    && (key.modifiers.contains(KeyModifiers::CONTROL)
                        || key.modifiers.contains(KeyModifiers::SUPER)) =>
            {
                // The table's first or last row, not the loaded batch's
                // (#1222).
                self.sqlite_jump(key.code == KeyCode::End, visible);
                return;
            }
            KeyCode::Home => {
                data.cur_col = 0;
                if key.modifiers.contains(KeyModifiers::CONTROL)
                    || key.modifiers.contains(KeyModifiers::SUPER)
                {
                    data.cur_row = 0;
                }
            }
            KeyCode::End => {
                data.cur_col = col_count.saturating_sub(1);
                if key.modifiers.contains(KeyModifiers::CONTROL)
                    || key.modifiers.contains(KeyModifiers::SUPER)
                {
                    data.cur_row = row_count.saturating_sub(1);
                }
            }
            KeyCode::Enter | KeyCode::F(2) => {
                if editable {
                    if row_count > 0 {
                        let value = data.cell_value(data.cur_row, data.cur_col).to_string();
                        let cursor = value.len();
                        sheet.editing = Some(crate::sheet::CellEdit { value, cursor });
                    }
                } else {
                    self.status = String::from(read_only);
                }
                return;
            }
            KeyCode::Delete if !editable => {
                self.status = String::from("This view is read-only");
                return;
            }
            KeyCode::Delete if editable && row_count > 0 => {
                // Clearing a cell changes the edit set too. Discard consent
                // for an earlier save just as typing a replacement does.
                sheet.editing = Some(crate::sheet::CellEdit {
                    value: String::new(),
                    cursor: 0,
                });
                self.editor.commit_cell();
                return;
            }
            KeyCode::Tab if total_sheets > 1 => {
                sheet.current_sheet = (current + 1) % total_sheets;
                return;
            }
            KeyCode::BackTab if total_sheets > 1 => {
                sheet.current_sheet = (current + total_sheets - 1) % total_sheets;
                return;
            }
            // Any printable character starts the edit, not just ASCII:
            // `Ö`, `東` or an emoji typed first must not be dropped (#963).
            KeyCode::Char(c) if plain && !c.is_control() => {
                if editable {
                    if row_count > 0 {
                        // Spreadsheet convention: typing REPLACES the cell.
                        sheet.editing = Some(crate::sheet::CellEdit {
                            value: String::from(c),
                            cursor: c.len_utf8(),
                        });
                    }
                } else {
                    self.status = String::from(read_only);
                }
                return;
            }
            _ => return,
        }
        sheet_follow_cursor(sheet, current, visible);
    }

    /// Rendered log keys (#1189): the arrows move a line, PageUp/PageDown a
    /// screen, Home/End (with or without Ctrl) go to the top and the tail.
    /// The tab's text side is a one-line stub, so every other key is
    /// swallowed: reaching the editor, it pinned the view to line 1 and
    /// typing marked the read-only tab modified. Copy, Esc and the
    /// tab-number jumps are left to the editor (false), which handles them
    /// for a log.
    pub(super) fn handle_log_key(&mut self, key: KeyEvent) -> bool {
        if is_editor_copy_key(key) || jump_to_tab_index(key).is_some() || key.code == KeyCode::Esc {
            return false;
        }
        let page = self.editor.visible_rows().saturating_sub(2).max(1);
        match key.code {
            KeyCode::Down => self.editor.scroll_down(1),
            KeyCode::Up => self.editor.scroll_up(1),
            KeyCode::PageDown => self.editor.scroll_down(page),
            KeyCode::PageUp => self.editor.scroll_up(page),
            KeyCode::End => self.editor.scroll_down(usize::MAX / 2),
            KeyCode::Home => self.editor.scroll_up(usize::MAX / 2),
            _ => {}
        }
        true
    }

    /// Archive browser keys (#179): selection movement, Enter extracts
    /// the member to scratch and opens it through the normal dispatch,
    /// E prompts for an extraction folder.
    pub(super) fn handle_archive_key(&mut self, key: KeyEvent) {
        let Some(view) = self.editor.archive.as_mut() else {
            return;
        };
        let rows = (view.rows_visible as usize).max(1);
        let last = view.entries.len().saturating_sub(1);
        match key.code {
            KeyCode::Down => view.selected = (view.selected + 1).min(last),
            KeyCode::Up => view.selected = view.selected.saturating_sub(1),
            KeyCode::PageDown => view.selected = (view.selected + rows).min(last),
            KeyCode::PageUp => view.selected = view.selected.saturating_sub(rows),
            KeyCode::Home => view.selected = 0,
            KeyCode::End => view.selected = last,
            KeyCode::Enter => self.open_selected_archive_member(),
            KeyCode::Char('e') | KeyCode::Char('E') => self.open_archive_extract_prompt(),
            _ => {}
        }
    }

    /// Keys of the tree an extension's program shows of a file (#3095), as in
    /// the Explorer; E prompts for a folder to extract a file to.
    pub(super) fn handle_tree_view_key(&mut self, key: KeyEvent) {
        let Some(tree) = self.editor.tree.as_mut() else {
            return;
        };
        match key.code {
            KeyCode::Down => tree.step(1),
            KeyCode::Up => tree.step(-1),
            KeyCode::PageDown => tree.step(tree.page()),
            KeyCode::PageUp => tree.step(-tree.page()),
            KeyCode::Home => tree.select(0),
            KeyCode::End => tree.select(usize::MAX),
            KeyCode::Left => tree.left(),
            KeyCode::Right => tree.right(),
            KeyCode::Enter => self.open_selected_node(),
            KeyCode::Char('e' | 'E') => self.open_extract_node_prompt(),
            _ => {}
        }
    }

    fn open_extract_node_prompt(&mut self) {
        use crate::widgets::input_prompt::{InputPrompt, InputPurpose};
        let tree = self.editor.tree.as_ref();
        let selected = tree.and_then(|t| Some((t, t.selected_node().filter(|n| n.file)?)));
        let (Some((tree, node)), Some(from)) = (selected, self.editor.path.clone()) else {
            self.status = String::from("No file to extract here");
            return;
        };
        let purpose = InputPurpose::ExtractNode {
            from,
            program: tree.program.clone(),
            node: node.id.clone(),
            name: crate::ext_tree::file_name(&node.label),
        };
        let suggestion = self.workspace_root().display().to_string();
        self.open_input_prompt(
            InputPrompt::new(
                purpose,
                String::from("Extract File To"),
                "destination folder",
            )
            .with_value(&suggestion),
        );
    }

    /// Per-archive scratch extraction folder: keyed by the archive's canonical
    /// path, size and mtime under the process temp dir, with the archive's
    /// file name as the leaf directory so two archives containing the same
    /// member path (e.g. `pkg-1.0.whl` vs `pkg-1.1.whl`) never collide on disk
    /// and tab disambiguation naturally names the source archive (#1063).
    pub(super) fn archive_extract_dir(archive_path: &Path) -> std::io::Result<PathBuf> {
        use std::hash::{Hash, Hasher};
        let canonical =
            std::fs::canonicalize(archive_path).unwrap_or_else(|_| archive_path.to_path_buf());
        let mut h = std::collections::hash_map::DefaultHasher::new();
        canonical.hash(&mut h);
        if let Ok(meta) = std::fs::metadata(&canonical) {
            meta.len().hash(&mut h);
            if let Ok(modified) = meta.modified() {
                modified.hash(&mut h);
            }
        }
        let archive_name = archive_path
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| !n.is_empty() && *n != "." && *n != ".." && !n.contains(['/', '\\']))
            .unwrap_or("archive");
        Ok(crate::paths::archive_scratch_dir()?
            .join(format!("{:016x}", h.finish()))
            .join(archive_name))
    }

    /// Extract the selected member into a per-archive scratch dir and open
    /// the extracted FILE read-only through the standard dispatch, so text,
    /// images, PDFs, sheets, and binaries all render with their real viewers
    /// and members from different archives never overwrite each other (#1063).
    pub(super) fn open_selected_archive_member(&mut self) {
        let Some((path, kind, member, dir)) = self.editor.archive.as_ref().and_then(|v| {
            let e = v.entries.get(v.selected)?;
            Some((self.editor.path.clone()?, v.kind, e.path.clone(), e.dir))
        }) else {
            return;
        };
        if dir {
            self.status = String::from("Directories only group members; open a file");
            return;
        }
        let dest = match Self::archive_extract_dir(&path) {
            Ok(d) => d,
            Err(e) => {
                self.status = format!("Member open failed: {e}");
                return;
            }
        };
        let archive_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        match crate::archive::extract_member(&path, kind, &member, &dest) {
            Ok(extracted) => {
                // Extracted copies live in temp scratch rather than the
                // archive itself: mark them read-only and owner-only so
                // accidental saves cannot silently write to a temp file and
                // other local users cannot read them.
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(
                        &extracted,
                        std::fs::Permissions::from_mode(0o400),
                    );
                }
                if let Err(e) = self.open_at(&extracted, 0, 0) {
                    self.status = format!("Member open failed: {e}");
                } else {
                    // Pin the extracted member so opening a member from a
                    // second archive keeps both versions open side by side.
                    self.editor.pin_active();
                    self.status = format!("Opened {member} from {archive_name} (read-only copy)");
                }
            }
            Err(e) => self.status = format!("Member open failed: {e}"),
        }
    }

    pub(super) fn open_archive_extract_prompt(&mut self) {
        use crate::widgets::input_prompt::{InputPrompt, InputPurpose};
        let view = self.editor.archive.as_ref();
        let selected = view.and_then(|v| Some((v.kind, v.entries.get(v.selected)?)));
        let (Some((kind, entry)), Some(archive)) = (selected, self.editor.path.clone()) else {
            return;
        };
        let (member, dir) = (entry.path.clone(), entry.dir);
        if dir {
            // extract_member extracts ONE member, not a subtree (#198
            // review): the prompt would fail or write an empty folder.
            self.status = String::from("Directories only group members; extract a file");
            return;
        }
        let suggestion = self.workspace_root().display().to_string();
        self.open_input_prompt(
            InputPrompt::new(
                InputPurpose::ArchiveExtract {
                    archive,
                    kind,
                    member,
                },
                String::from("Extract Member To"),
                "destination folder",
            )
            .with_value(&suggestion),
        );
    }

    /// Hex-tab navigation (#172): cursor movement over bytes, Shift
    /// extending the selection, F3 repeating the last find. The viewport
    /// row count comes from the last painted frame's layout (frame
    /// truth), so PageUp/PageDown match what the user sees.
    pub(super) fn handle_hex_key(&mut self, key: KeyEvent) {
        // Cmd/Ctrl+F never reaches here — `is_editor_find_key` routes to
        // `open_editor_find` earlier in the dispatch, which forwards hex
        // tabs to the byte-query popup.
        let Some(view) = self.editor.hex.as_mut() else {
            return;
        };
        let rows = (view.layout.data_rows as usize).max(1);
        let bpr = view.bytes_per_row as i64;
        let select = key.modifiers.contains(KeyModifiers::SHIFT);
        let jump = key.modifiers.contains(KeyModifiers::CONTROL)
            || key.modifiers.contains(KeyModifiers::SUPER);
        // Editing (#173): undo/redo chords, then plain typing. The
        // chord check comes first so Cmd+Z is never read as the letter.
        if jump && matches!(key.code, KeyCode::Char('z') | KeyCode::Char('Z')) {
            let did = if select {
                view.redo_edit()
            } else {
                view.undo_edit()
            };
            if did {
                let edited = self.editor.hex.as_ref().is_some_and(|v| v.has_edits());
                self.editor.set_dirty(edited);
            } else {
                self.status = String::from(if select {
                    "Nothing to redo"
                } else {
                    "Nothing to undo"
                });
            }
            return;
        }
        if let KeyCode::Char(c) = key.code
            && !jump
            && !key.modifiers.contains(KeyModifiers::ALT)
        {
            if view.read_only {
                self.status = String::from("Read-only file: no write permission");
                return;
            }
            let mut wrote = false;
            if view.ascii_focus {
                if (' '..='~').contains(&c) {
                    let off = view.cursor;
                    view.apply_edit(off, c as u8);
                    view.move_cursor(1, false, rows);
                    wrote = true;
                }
            } else if let Some(d) = c.to_digit(16) {
                if view.type_hex_digit(d as u8) {
                    view.move_cursor(1, false, rows);
                }
                wrote = true;
            }
            if wrote {
                let edited = self.editor.hex.as_ref().is_some_and(|v| v.has_edits());
                self.editor.set_dirty(edited);
                return;
            }
            // Not a typable char for this pane: fall through to the
            // navigation matches below (F3 etc. are KeyCode variants,
            // never Char, so nothing else claims chars).
            return;
        }
        match key.code {
            KeyCode::Tab => {
                view.ascii_focus = !view.ascii_focus;
                view.pending_nibble = None;
                return;
            }
            KeyCode::Backspace => {
                view.pending_nibble = None;
                view.move_cursor(-1, false, rows);
                return;
            }
            KeyCode::Delete => {
                let off = view.cursor;
                view.revert_edit(off);
                let edited = self.editor.hex.as_ref().is_some_and(|v| v.has_edits());
                self.editor.set_dirty(edited);
                return;
            }
            _ => {}
        }
        let Some(view) = self.editor.hex.as_mut() else {
            return;
        };
        match key.code {
            KeyCode::Left => view.move_cursor(-1, select, rows),
            KeyCode::Right => view.move_cursor(1, select, rows),
            KeyCode::Up => view.move_cursor(-bpr, select, rows),
            KeyCode::Down => view.move_cursor(bpr, select, rows),
            KeyCode::PageUp => view.move_cursor(-bpr * rows as i64, select, rows),
            KeyCode::PageDown => view.move_cursor(bpr * rows as i64, select, rows),
            KeyCode::Home if jump => view.set_cursor(0, select, rows),
            KeyCode::End if jump => view.set_cursor(u64::MAX, select, rows),
            KeyCode::Home => {
                let row_start = view.cursor - view.cursor % view.bytes_per_row;
                view.set_cursor(row_start, select, rows);
            }
            KeyCode::End => {
                let row_end =
                    view.cursor - view.cursor % view.bytes_per_row + (view.bytes_per_row - 1);
                view.set_cursor(row_end, select, rows);
            }
            KeyCode::Esc => {
                view.sel_anchor = None;
                view.pending_nibble = None;
            }
            KeyCode::F(3) => self.hex_find_next(),
            _ => {}
        }
    }

    /// Sheet row/column structure ops (#177), palette-driven, anchored
    /// on the selected cell. CSV/TSV only; the workbook kinds are still
    /// read-only (#178).
    pub(super) fn sheet_structure_op(&mut self, cmd: crate::widgets::command_palette::Command) {
        use crate::widgets::command_palette::Command as Cmd;
        let Some(view) = self.editor.sheet.as_mut() else {
            self.status = String::from("The active tab is not a spreadsheet");
            return;
        };
        if !matches!(
            view.kind,
            crate::sheet::SheetKind::Csv | crate::sheet::SheetKind::Tsv
        ) {
            self.status = String::from(
                "Row/column structure edits are CSV/TSV only; xlsx supports cell edits",
            );
            return;
        }
        use crate::sheet::StructureEdit;
        let action = match cmd {
            Cmd::SheetInsertRowBelow => StructureEdit::InsertRow,
            Cmd::SheetDeleteRow => StructureEdit::DeleteRow,
            Cmd::SheetInsertColRight => StructureEdit::InsertCol,
            Cmd::SheetDeleteCol => StructureEdit::DeleteCol,
            _ => return,
        };
        let current = view.current_sheet;
        let typed = view.commit_edit().is_some();
        if view.change_structure(action) || typed {
            let visible = sheet_visible_rows(self.editor.last_inner);
            if let Some(view) = self.editor.sheet.as_mut() {
                sheet_follow_cursor(view, current, visible);
            }
            self.editor.mark_dirty();
        } else {
            self.status = String::from("Nothing to remove there");
        }
    }

    /// Step the active SQLite table to an adjacent page (#201 review),
    /// replacing the sheet's rows and keeping the cursor sane.
    pub(super) fn sqlite_page_step(&mut self, delta: i64) {
        let Some(view) = self.editor.sheet.as_ref() else {
            return;
        };
        let idx = view.current_sheet;
        let Some(&(_, page)) = view.sqlite_pages.get(idx) else {
            return;
        };
        let next = page.saturating_add_signed(delta as isize);
        if delta > 0 {
            // Do not run past the end: only step when a further page can
            // exist per the loaded batch being full.
            let full = view
                .program
                .as_ref()
                .map_or(crate::sqlite_view::ROW_CAP, |p| p.page_rows);
            if view.sheets[idx].row_count() < full {
                self.status = String::from("Last page");
                return;
            }
        } else if page == 0 {
            return;
        }
        self.sqlite_load_page(next, delta < 0);
    }

    /// Ctrl+Home / Ctrl+End in a SQLite table (#1222): the table's first or
    /// last row, loading its page, not the loaded batch's.
    pub(super) fn sqlite_jump(&mut self, to_end: bool, visible: usize) {
        let Some(path) = self.editor.path.clone() else {
            return;
        };
        let Some(view) = self.editor.sheet.as_ref() else {
            return;
        };
        let idx = view.current_sheet;
        let Some((table, page)) = view.sqlite_pages.get(idx).cloned() else {
            return;
        };
        if to_end && view.program.is_some() {
            self.ask_last_table_page();
            return;
        }
        let target = if to_end {
            match crate::sqlite_view::last_page(&path, &table) {
                Ok(last) => last,
                Err(e) => {
                    self.status = format!("Page fetch failed: {e}");
                    return;
                }
            }
        } else {
            0
        };
        if target != page {
            self.sqlite_load_page(target, to_end);
        }
        if let Some(view) = self.editor.sheet.as_mut() {
            let data = &mut view.sheets[idx];
            (data.cur_row, data.cur_col) = if to_end {
                (
                    data.row_count().saturating_sub(1),
                    data.col_count().saturating_sub(1),
                )
            } else {
                (0, 0)
            };
            sheet_follow_cursor(view, idx, visible);
        }
    }

    /// Replace the current SQLite sheet with page `next` of its table, the
    /// cursor on its last row when `at_end`.
    pub(super) fn sqlite_load_page(&mut self, next: usize, at_end: bool) {
        let Some(path) = self.editor.path.clone() else {
            return;
        };
        let Some(view) = self.editor.sheet.as_mut() else {
            return;
        };
        let idx = view.current_sheet;
        let Some((table, _)) = view.sqlite_pages.get(idx).cloned() else {
            return;
        };
        if view.program.is_some() {
            use super::ext_tables::Land;
            self.ask_table_page(next, if at_end { Land::Bottom } else { Land::Top });
            return;
        }
        match crate::sqlite_view::table_page(&path, &table, next) {
            Ok(page) if !page.rows.is_empty() || next == 0 => {
                let mut data = page.into_sheet(&table, next);
                if at_end {
                    data.cur_row = data.row_count().saturating_sub(1);
                }
                view.sheets[idx] = data;
                view.sqlite_pages[idx].1 = next;
            }
            Ok(_) => self.status = String::from("Last page"),
            Err(e) => self.status = format!("Page fetch failed: {e}"),
        }
    }

    /// F3 / "Hex: Find Next": repeat the stored query from just past the
    /// cursor. The query itself is set by the find prompt
    /// (`InputPurpose::HexFind`), whose submit searches cursor-INCLUSIVE
    /// via `hex_find_run` directly.
    pub(super) fn hex_find_next(&mut self) {
        let Some(view) = self.editor.hex.as_ref() else {
            return;
        };
        if view.last_find.is_none() {
            self.status = String::from("Hex: no find query yet (Cmd+F)");
            return;
        }
        self.hex_find_run(view.cursor.saturating_add(1));
    }

    /// Run the hex tab's stored find query from `from` (wrapping),
    /// selecting the match and reporting the outcome in the status line.
    pub(super) fn hex_find_run(&mut self, from: u64) {
        let Some(view) = self.editor.hex.as_mut() else {
            return;
        };
        let Some(query) = view.last_find.clone() else {
            return;
        };
        let needle = &query.needle;
        // Which reading the query got (#1644): "1234" as bytes 12 34 and as
        // text are different searches, and the line says which one ran.
        let what = query.describe();
        let rows = (view.layout.data_rows as usize).max(1);
        match view.find_forward(needle, from) {
            Ok(crate::hex::FindOutcome::Found(off)) => {
                view.set_cursor(off, false, rows);
                view.sel_anchor = Some(off + needle.len() as u64 - 1);
                self.status = format!("Found {what} at 0x{off:X}");
            }
            Ok(crate::hex::FindOutcome::NotFound) => {
                self.status = format!("Not found: {what}");
            }
            Ok(crate::hex::FindOutcome::Capped) => {
                self.status = format!(
                    "Not found in the first {} MB scanned: {what}",
                    crate::hex::FIND_SCAN_CAP / (1024 * 1024)
                );
            }
            Err(e) => self.status = format!("Hex find failed: {e}"),
        }
    }
}

/// Map a screen cell to a sheet grid cell (#177) using the frame-truth
/// layout the render wrote: row from the vertical band, column by
/// walking the visible column widths from `scroll_col`.
pub(super) fn sheet_cell_at(
    view: &crate::sheet::SheetView,
    col: u16,
    row: u16,
) -> Option<(usize, usize)> {
    let g = view.grid;
    if g.data_rows == 0 || row < g.data_top || row >= g.data_top + g.data_rows {
        return None;
    }
    let data = view.sheets.get(view.current_sheet)?;
    let r = data.scroll_row + (row - g.data_top) as usize;
    if r >= data.row_count() {
        return None;
    }
    if col < g.body_x {
        return None;
    }
    crate::sheet::visible_columns(&data.col_widths, data.scroll_col, g.body_w)
        .into_iter()
        .find(|&(_, x_off, w)| col >= g.body_x + x_off && col < g.body_x + x_off + w)
        .map(|(c, _, _)| (r, c))
}

/// Char-boundary helpers for the in-grid cell editor (#177): byte
/// cursor stepped to valid boundaries.
pub(super) fn floor_char(s: &str, i: usize) -> usize {
    let mut i = i.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

pub(super) fn ceil_char(s: &str, i: usize) -> usize {
    let mut i = i.min(s.len());
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

/// Keep the selected cell visible: rows directly, columns by advancing
/// `scroll_col` until the cumulative widths place `cur_col` inside the
/// last painted body width (frame truth from the render).
pub(super) fn sheet_follow_cursor(view: &mut crate::sheet::SheetView, idx: usize, visible: usize) {
    view.follow_cursor(idx, visible);
}

pub(super) fn sheet_visible_rows(inner: Rect) -> usize {
    // Renderer reserves 1 row for the header line, 1 row for the column
    // labels, and 1 row for the bottom status. Anything left is data.
    inner.height.saturating_sub(3) as usize
}

/// The absolute (line, char column) a screen cell lands on in a rendered log
/// body. The body starts one row below the header and the view scrolls by
/// whole lines, so the mapping is a straight offset.
///
/// A cell is mapped back to a character through the same `CellMap` the
/// renderer painted with (#404): a double-width character is two cells and
/// one column, and a click on either half is a click on that character.
/// The two must move together; a mapping that measured width differently
/// from the painter would disagree with what is actually on screen.
pub(super) fn log_cell_at(
    log: &crate::log_view::LogView,
    scroll: usize,
    col: u16,
    row: u16,
) -> (usize, usize) {
    let body = log.last_body;
    let line = (scroll + row.saturating_sub(body.y) as usize).min(log.len().saturating_sub(1));
    let cell = col.saturating_sub(body.x);
    // Clamp the COLUMN to the line's own length, not just the line to the
    // file's. The renderer paints to the endpoint it is given while the copy
    // reads `min(len)`, so an unclamped column let a drag past the end of a
    // short line paint sixty cells and copy three characters. Clamping here
    // means both readers see one value rather than each clamping its own way.
    // `char_at_cell` already answers the character count for a cell past
    // the end, which is that clamp.
    //
    // A line outside the parsed window has no text to map through; the raw
    // cell stands as the column, which is what the old behaviour was
    // everywhere.
    let column = log
        .visible_text(line)
        .map(|t| crate::cell_map::CellMap::new(t).char_at_cell(cell))
        .unwrap_or(cell as usize);
    (line, column)
}

/// Whether a PDF wheel step of `delta` in `doc` falls inside the cooldown of
/// the last one (`last`: when, which direction, which document): a
/// same-direction repeat in the same document within 150 ms is dropped so a
/// momentum flick costs one rasterise, not one per event. A reversal or
/// another document always passes.
pub(super) fn pdf_wheel_cooling(
    last: Option<&(std::time::Instant, i32, Option<PathBuf>)>,
    delta: i32,
    doc: &Option<PathBuf>,
) -> bool {
    const COOLDOWN: std::time::Duration = std::time::Duration::from_millis(150);
    last.is_some_and(|(at, dir, last_doc)| {
        *dir == delta.signum() && last_doc == doc && at.elapsed() < COOLDOWN
    })
}

/// Push a log-highlight setting into the log view's process-wide opening
/// default (#466), from the toggle and from a settings remerge.
pub(crate) fn seed_log_highlight_default(on: bool) {
    crate::log_view::set_default_highlight(on);
}

/// The startup seed of that default from the saved preference (#466). In
/// the shipped binary it is the same write; under test it RECORDS the value
/// per thread instead, because the suite builds hundreds of apps on
/// parallel threads and each write would race the tests that read the
/// process-wide default. The record keeps the call site observable: a test
/// asserts what `App::new` decided to seed, not merely that a setter sets.
#[cfg(not(test))]
pub(super) fn seed_log_highlight_default_at_startup(on: bool) {
    crate::log_view::set_default_highlight(on);
}

#[cfg(test)]
thread_local! {
    /// What the most recent `App::new` on this thread would have seeded.
    pub(crate) static STARTUP_LOG_HIGHLIGHT_SEED: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(super) fn seed_log_highlight_default_at_startup(on: bool) {
    STARTUP_LOG_HIGHLIGHT_SEED.with(|cell| cell.set(Some(on)));
}

/// A grid tab with unsaved edits as a session tab (#1593): its file, with
/// the edits [`Editor::sheet_backup`] keeps. `None` for any other tab.
pub(super) fn sheet_tab_state(ed: &Editor) -> Option<crate::session_state::OpenTabState> {
    let path = ed.path.clone()?;
    let (unsaved_text, sheet_cells) = ed.sheet_backup()?;
    let program = ed.sheet.as_ref().and_then(|s| s.program.as_ref());
    let sheet_formulas = ed.sheet_formula_backup();
    Some(crate::session_state::OpenTabState {
        path: Some(path),
        cursor_row: 0,
        cursor_col: 0,
        scroll: 0,
        scroll_col: 0,
        dirty: true,
        unsaved_text,
        workbook_coordinates: !sheet_cells.is_empty() && program.is_none(),
        table_viewer: program.map(|p| p.key.clone()),
        sheet_cells,
        sheet_formulas,
    })
}

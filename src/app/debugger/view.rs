//! The Run and Debug view: its keys, the Run or Debug button, the paused-state tree (call
//! stack, variables), clicks and the row menu with Copy Value and Copy Call Stack,
//! revealing the view, and how a launch failure shows.

use super::*;

/// Append variable rows to the debug tree, recursing into any expanded
/// (`variablesReference` in `expanded`) container whose children are loaded.
/// Pulled out as a free function so it can borrow the session immutably while
/// the caller mutates the row vector.
pub(in crate::app) fn push_variable_rows(
    rows: &mut Vec<crate::widgets::run_debug::DebugRow>,
    session: &crate::dap::session::DapSession,
    expanded: &std::collections::HashSet<i64>,
    parent_ref: i64,
    ancestors: &mut Vec<i64>,
    indent: u8,
) {
    use crate::widgets::run_debug::{DebugRow, DebugRowKind};
    let Some(vars) = session.variables.get(&parent_ref) else {
        return;
    };
    ancestors.push(parent_ref);
    for v in vars {
        // A dictionary can contain itself. Keep the value visible and stop
        // at the back edge even when a watch and a local alias the object.
        let expandable =
            v.variables_ref > 0 && !ancestors.contains(&v.variables_ref) && indent < 64;
        let is_open = expandable && expanded.contains(&v.variables_ref);
        rows.push(DebugRow {
            indent,
            kind: DebugRowKind::Variable {
                reference: v.variables_ref,
                parent_ref,
                expandable,
                expanded: is_open,
                name: v.name.clone(),
                value: v.value.clone(),
                type_name: v.type_name.clone(),
                evaluate_name: v.evaluate_name.clone(),
            },
        });
        if is_open {
            push_variable_rows(
                rows,
                session,
                expanded,
                v.variables_ref,
                ancestors,
                indent.saturating_add(1),
            );
        }
    }
    ancestors.pop();
}

impl App {
    pub(in crate::app) fn handle_run_debug_key(&mut self, key: KeyEvent) {
        // While a session is live the panel is a REPL: text edits the prompt and
        // Enter evaluates it. Tab completes an expression when possible.
        // Empty Tab and Shift+Tab hand the keys to the rows above (#2748).
        if self.run_debug.debug_active {
            if is_clipboard_paste_key(key) {
                if let Some(text) = self.clipboard_text() {
                    self.run_debug.insert_repl(&text);
                } else {
                    self.status = "Clipboard is empty or unavailable".into();
                }
                return;
            }
            if self.run_debug.row_cursor.is_some() {
                self.handle_debug_rows_key(key);
                return;
            }
            if self.run_debug.repl_completion_key(key.code) {
                return;
            }
            match key.code {
                KeyCode::Tab => {
                    if !self.run_debug.repl_input.trim().is_empty()
                        && let Some(session) = self.debug.sessions.focused_mut()
                        && let Some(seq) = session
                            .complete_repl(&self.run_debug.repl_input, self.run_debug.repl_caret())
                    {
                        self.run_debug.await_repl_completions(seq);
                    } else {
                        self.run_debug.enter_rows(false);
                    }
                }
                KeyCode::Up | KeyCode::Down => self
                    .run_debug
                    .recall_repl(&self.tree.root, key.code == KeyCode::Up),
                KeyCode::Char('a') if key.modifiers == KeyModifiers::CONTROL => {
                    self.run_debug.move_repl_caret(|_, _| 0)
                }
                KeyCode::Char('e') if key.modifiers == KeyModifiers::CONTROL => self
                    .run_debug
                    .move_repl_caret(|t, _| crate::line_edit::char_len(t)),
                KeyCode::BackTab => {
                    self.run_debug.enter_rows(true);
                }
                KeyCode::Esc => self.set_sidebar_view(SidebarView::Explorer),
                KeyCode::Enter => {
                    self.debug_repl_submit();
                    self.refresh_debug_panel();
                }
                KeyCode::Left => self.run_debug.move_repl_caret(|t, c| {
                    crate::widgets::line_edit::caret_left(t, c, key_walks_by_word(key))
                }),
                KeyCode::Right => self.run_debug.move_repl_caret(|t, c| {
                    crate::widgets::line_edit::caret_right(t, c, key_walks_by_word(key))
                }),
                KeyCode::PageUp => self.run_debug.scroll_by(-self.run_debug.row_page()),
                KeyCode::PageDown => self.run_debug.scroll_by(self.run_debug.row_page()),
                KeyCode::Home => self.run_debug.move_repl_caret(|_, _| 0),
                KeyCode::End => self
                    .run_debug
                    .move_repl_caret(|t, _| crate::widgets::line_edit::char_len(t)),
                KeyCode::Delete => self.run_debug.delete_repl(key_walks_by_word(key)),
                KeyCode::Backspace => self.run_debug.backspace_repl(key_walks_by_word(key)),
                KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.run_debug.push_repl_char(c);
                }
                _ => {}
            }
            return;
        }
        match key.code {
            KeyCode::Esc => self.set_sidebar_view(SidebarView::Explorer),
            KeyCode::Enter => self.run_debug_button_action(),
            _ => {}
        }
    }

    /// A key while a row of the debug tree has the keys (#2748), as VS
    /// Code's VARIABLES, WATCH and CALL STACK lists take them: the arrows,
    /// Home / End and PageUp / PageDown move the cursor, Left / Right close
    /// and open a variable or scope, Enter and Space do what a click on the
    /// row does, Delete (Cmd+Backspace on a Mac) removes a watch or
    /// breakpoint. Tab, Shift+Tab and Esc give the prompt the keys back, and
    /// typing, Backspace included, goes to the prompt.
    fn handle_debug_rows_key(&mut self, key: KeyEvent) {
        use crate::widgets::run_debug::DebugRowKind;
        let Some(idx) = self.run_debug.row_cursor else {
            return;
        };
        let Some(row) = self.run_debug.debug_rows.get(idx).cloned() else {
            return;
        };
        let page = self.run_debug.row_page();
        let open = match &row.kind {
            DebugRowKind::Variable {
                expandable: true,
                expanded,
                ..
            }
            | DebugRowKind::Watch {
                expandable: true,
                expanded,
                ..
            } => Some(*expanded),
            DebugRowKind::ReplResult { expanded, .. } => Some(*expanded),
            DebugRowKind::Scope { open, .. } => *open,
            _ => None,
        };
        match key.code {
            KeyCode::Up => self.run_debug.move_row_cursor(-1),
            KeyCode::Down => self.run_debug.move_row_cursor(1),
            KeyCode::PageUp => self.run_debug.move_row_cursor(-page),
            KeyCode::PageDown => self.run_debug.move_row_cursor(page),
            KeyCode::Home => {
                self.run_debug.enter_rows(false);
            }
            KeyCode::End => {
                self.run_debug.enter_rows(true);
            }
            // Open a closed variable or scope; on an open one, step to its
            // first child, as a VS Code tree does.
            KeyCode::Right => match open {
                Some(false) => self.debug_panel_click(idx),
                Some(true) => self.run_debug.move_row_cursor(1),
                None => {}
            },
            // Close an open variable or scope; elsewhere, step to the row
            // it sits under.
            KeyCode::Left => {
                if open == Some(true) {
                    self.debug_panel_click(idx);
                } else if let Some(parent) = (0..idx).rev().find(|&i| {
                    self.run_debug.debug_rows[i].indent < row.indent
                        && !matches!(
                            self.run_debug.debug_rows[i].kind,
                            DebugRowKind::Header { .. }
                        )
                }) {
                    self.run_debug.row_cursor = Some(parent);
                    self.run_debug.scroll_row_cursor_into_view();
                }
            }
            KeyCode::F(2) | KeyCode::Enter if matches!(row.kind, DebugRowKind::Variable {expandable, ..} if !expandable || key.code == KeyCode::F(2)) => {
                if let Some((_, MenuAction::SetDebugVariable { target, value })) = self
                    .debug_row_menu(idx)
                    .into_iter()
                    .find(|(_, action)| matches!(action, MenuAction::SetDebugVariable { .. }))
                {
                    self.open_set_debug_variable_prompt(target, value);
                } else {
                    self.status = String::from("This debugger cannot change the selected variable");
                }
            }
            KeyCode::Enter | KeyCode::Char(' ') => match row.kind {
                DebugRowKind::Breakpoint { index, .. } => self.breakpoint_list_click(index, false),
                _ => self.debug_panel_click(idx),
            },
            // Delete removes, as VS Code's Delete (Cmd+Backspace on a Mac)
            // does. Plain Backspace is an edit of what is typed: it goes to
            // the prompt, as typing does, and never removes a row.
            KeyCode::Delete | KeyCode::Backspace
                if key.code == KeyCode::Delete || has_cmd(key.modifiers) =>
            {
                match row.kind {
                    DebugRowKind::Watch { index, .. } => {
                        self.remove_watch_expression(index);
                        self.refresh_debug_panel();
                        // Its row is gone: the keys stay at its place, on the
                        // row that took it, as a VS Code list's do.
                        self.run_debug.row_cursor = Some(idx);
                    }
                    DebugRowKind::Breakpoint { index, .. } => {
                        self.breakpoint_list_click(index, true);
                        self.run_debug.row_cursor = Some(idx);
                    }
                    _ => {}
                }
            }
            KeyCode::Tab | KeyCode::BackTab | KeyCode::Esc => self.run_debug.row_cursor = None,
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.run_debug.row_cursor = None;
                self.run_debug.push_repl_char(c);
            }
            KeyCode::Backspace => {
                self.run_debug.row_cursor = None;
                self.run_debug.backspace_repl(false);
            }
            _ => {}
        }
        let deleted = matches!(
            key.code,
            KeyCode::Delete | KeyCode::Backspace
                if key.code == KeyCode::Delete || has_cmd(key.modifiers)
        );
        self.run_debug.settle_row_cursor();
        if !deleted {
            self.preview_selected_debug_row();
        }
    }

    /// Show the full value of the selected Watch or REPL result row in the
    /// status bar when the sidebar clips long values (#1405).
    fn preview_selected_debug_row(&mut self) {
        use crate::widgets::run_debug::DebugRowKind;
        let Some(idx) = self.run_debug.row_cursor else {
            return;
        };
        let Some(row) = self.run_debug.debug_rows.get(idx) else {
            return;
        };
        match &row.kind {
            DebugRowKind::Watch {
                expression,
                value,
                available: true,
                pending: false,
                ..
            } => {
                self.status = format!("{expression} = {value}");
            }
            DebugRowKind::ReplResult {
                expression, value, ..
            } => {
                self.status = format!("❯ {expression} = {value}");
            }
            _ => {}
        }
    }

    /// Keep the idle Run & Debug panel in step with the active editor file while
    /// the view stays open (#2943). Compares paths first so staying on the same
    /// file never re-reads `launch.json` or clears launch feedback, skips while
    /// a debug session is live so stepping across files keeps session status,
    /// and preserves session-end feedback when applying a deferred sync after a
    /// session terminates.
    pub(in crate::app) fn sync_run_debug_if_file_changed(&mut self) {
        if self.sidebar_view == SidebarView::RunDebug
            && !self.run_debug.debug_active
            && self.run_debug.active_file != self.editor.path
        {
            if self.run_debug.session_ended {
                self.refresh_run_debug_metadata();
            } else {
                self.refresh_run_debug();
            }
        }
    }

    pub(in crate::app) fn refresh_run_debug(&mut self) {
        self.refresh_run_debug_metadata();
        self.run_debug.feedback = None;
        self.run_debug.feedback_is_error = false;
    }

    /// Update `run_debug`'s active file, runnability, and `launch.json` config
    /// summary without clearing `feedback`.
    fn refresh_run_debug_metadata(&mut self) {
        let path = self.editor.path.clone();
        // Decide the button: scripts and executables are "Run" (terminal);
        // compiled source (no script runner, but a debug adapter) is "Debug"
        // (build + lldb). Files that are neither (e.g. `.git/config`) get no
        // button. run_spec_for already covers executables (the +x bit), so a
        // compiled binary is "Run" — run it directly.
        let (runnable, is_debug) = match path.as_deref() {
            Some(p) => {
                let ext = p
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if Self::run_spec_for(
                    p,
                    self.roots
                        .owning_root(p)
                        .unwrap_or_else(|| self.roots.primary()),
                )
                .is_some()
                {
                    (true, false)
                } else if crate::dap::registry::adapter_for_extension(&ext).is_some() {
                    (true, true)
                } else {
                    (false, false)
                }
            }
            None => (false, false),
        };
        self.run_debug.runnable = runnable;
        self.run_debug.run_is_debug = is_debug;
        self.run_debug.set_active_file(path);
        // The launch.json config row (#250): count + F5 selection. Discovery
        // re-reads the same two small files once per helper — four reads — and
        // this only runs on active-file changes.
        // Compounds count too — the row is the documented route to the picker,
        // and the picker lists them, so counting only configurations makes the
        // row vanish for a compounds-only workspace and undercount otherwise.
        //
        // A HIDDEN compound is not listed (#318), so it must not be counted
        // either: the row and the picker have to agree, or a workspace whose
        // only entry is hidden advertises "1 debug entry" over a picker that
        // offers nothing. Same filter as `open_debug_config_picker`.
        let root = self.active_workspace_root();
        // The same filter the picker applies, so the badge and the picker
        // cannot disagree: a `presentation.hidden` entry of EITHER kind is
        // absent from both (#318).
        self.run_debug.config_count = crate::dap::configs::discover_configs(&root)
            .iter()
            .filter(|c| !c.hidden())
            .count()
            + crate::dap::configs::discover_compounds(&root)
                .iter()
                .filter(|c| !c.hidden())
                .count();
        self.run_debug.selected_config = self
            .selected_debug_compound
            .clone()
            .or_else(|| self.selected_debug_config.clone());
    }

    /// Rebuild the Run & Debug panel's paused-state tree from the session, or
    /// deactivate it when not paused. Cheap; called after each `poll_dap`.
    pub(in crate::app) fn refresh_debug_panel(&mut self) {
        let (active, status, rows) = self.build_debug_view();
        self.run_debug.debug_active = active;
        self.run_debug.no_debug = self.debug.sessions.focused().is_some_and(|s| s.no_debug);
        self.run_debug.debug_paused = self
            .debug
            .sessions
            .focused()
            .is_some_and(|s| s.phase == crate::dap::session::SessionPhase::Stopped);
        if active {
            self.run_debug.debug_status = status;
            self.run_debug.replace_rows(rows);
            // Show the console tail (most recent output / REPL lines).
            let n = self.debug.console.len();
            self.run_debug.console_tail = self.debug.console[n.saturating_sub(50)..].to_vec();
        } else {
            self.run_debug.debug_rows.clear();
            self.run_debug.debug_scroll = 0;
            self.run_debug.row_cursor = None;
            self.run_debug.clear_repl();
            // Retain the just-ended session's console output until the next run;
            // otherwise the idle Run panel shows nothing.
            if self.run_debug.session_ended && !self.debug.console.is_empty() {
                let n = self.debug.console.len();
                self.run_debug.console_tail = self.debug.console[n.saturating_sub(50)..].to_vec();
            } else {
                self.run_debug.console_tail.clear();
            }
        }
    }

    /// Build the (active, status, rows) tuple for the debug panel from the
    /// session. `&self` so it can borrow the session and expansion set without
    /// conflicting with the `&mut self` assignment in `refresh_debug_panel`.
    pub(in crate::app) fn build_debug_view(
        &self,
    ) -> (bool, String, Vec<crate::widgets::run_debug::DebugRow>) {
        use crate::dap::session::SessionPhase;
        use crate::widgets::run_debug::{DebugRow, DebugRowKind};
        let Some(session) = self.debug.sessions.focused() else {
            return (false, String::new(), Vec::new());
        };
        // Active for any live session: while Running the tree is empty but the
        // console still shows output; while Stopped the full tree is built.
        if session.phase == SessionPhase::Terminated {
            return (false, String::new(), Vec::new());
        }
        if session.phase != SessionPhase::Stopped {
            let status = self
                .run_debug
                .feedback
                .clone()
                .unwrap_or_else(|| String::from("Running"));
            return (
                true,
                status,
                breakpoint_section_rows(&self.breakpoint_items()),
            );
        }
        let mut rows = Vec::new();
        rows.push(DebugRow {
            indent: 0,
            kind: DebugRowKind::Header {
                title: String::from("CALL STACK"),
            },
        });
        // With more than one thread (goroutines, under delve), each gets a
        // row and the selected one's frames sit under it, as in VS Code
        // (#264). A single thread keeps the plain frame list.
        let threaded = session.threads.len() > 1;
        let mut frames_at = rows.len();
        if threaded {
            for (id, name) in &session.threads {
                let selected = session.stopped_thread == Some(*id);
                rows.push(DebugRow {
                    indent: 1,
                    kind: DebugRowKind::Thread {
                        id: *id,
                        name: name.clone(),
                        selected,
                    },
                });
                if selected {
                    frames_at = rows.len();
                }
            }
        }
        let mut frame_rows = Vec::new();
        for f in &session.stack_frames {
            let loc = f
                .path
                .as_ref()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            frame_rows.push(DebugRow {
                indent: if threaded { 2 } else { 1 },
                kind: DebugRowKind::Frame {
                    id: f.id,
                    selected: Some(f.id) == session.selected_frame,
                    name: f.name.clone(),
                    location: format!("{loc}:{}", f.line),
                },
            });
        }
        rows.splice(frames_at..frames_at, frame_rows);
        rows.push(DebugRow {
            indent: 0,
            kind: DebugRowKind::Header {
                title: String::from("VARIABLES"),
            },
        });
        for (index, scope) in session.scopes.iter().enumerate() {
            let open = session.scope_open(index);
            rows.push(DebugRow {
                indent: 1,
                kind: DebugRowKind::Scope {
                    name: scope.name.clone(),
                    index,
                    open: scope.expensive.then_some(open),
                },
            });
            if !open {
                continue;
            }
            push_variable_rows(
                &mut rows,
                session,
                &self.debug.expanded,
                scope.variables_ref,
                &mut Vec::new(),
                2,
            );
        }
        rows.push(DebugRow {
            indent: 0,
            kind: DebugRowKind::Header {
                title: String::from("WATCH"),
            },
        });
        for (widx, expr) in self.watch_exprs.iter().enumerate() {
            let (value, available, pending) = match self.watch_vals.get(expr) {
                Some((v, ok)) => (v.clone(), *ok, false),
                None => (String::new(), true, true),
            };
            let changed = available
                && !pending
                && self.watch_prev.get(expr).is_some_and(|prev| prev != &value);
            let reference = if available && !pending {
                self.watch_refs.get(expr).copied().unwrap_or(0)
            } else {
                0
            };
            let expandable = reference > 0;
            let expanded = expandable && self.watch_expanded.contains(expr);
            rows.push(DebugRow {
                indent: 1,
                kind: DebugRowKind::Watch {
                    index: widx,
                    expression: expr.clone(),
                    value,
                    available,
                    changed,
                    pending,
                    reference,
                    expandable,
                    expanded,
                },
            });
            if expanded {
                push_variable_rows(
                    &mut rows,
                    session,
                    &self.debug.expanded,
                    reference,
                    &mut Vec::new(),
                    2,
                );
            }
        }
        rows.push(DebugRow {
            indent: 1,
            kind: DebugRowKind::WatchAdd,
        });
        if !self.debug.repl_results.is_empty() {
            rows.push(DebugRow {
                indent: 0,
                kind: DebugRowKind::Header {
                    title: String::from("CONSOLE RESULTS"),
                },
            });
            for res in &self.debug.repl_results {
                let expanded = res.expanded;
                rows.push(DebugRow {
                    indent: 1,
                    kind: DebugRowKind::ReplResult {
                        reference: res.variables_ref,
                        expanded,
                        expression: res.expression.clone(),
                        value: res.value.clone(),
                    },
                });
                let reference = res.variables_ref;
                if expanded {
                    push_variable_rows(
                        &mut rows,
                        session,
                        &self.debug.expanded,
                        reference,
                        &mut Vec::new(),
                        2,
                    );
                }
            }
        }
        // Last, so `sync_breakpoint_list` can swap it without a rebuild.
        rows.extend(breakpoint_section_rows(&self.breakpoint_items()));
        let status = self
            .run_debug
            .feedback
            .clone()
            .unwrap_or_else(|| String::from("Paused"));
        (true, status, rows)
    }

    /// Act on a click of debug-panel row `idx`: select a call-stack frame (load
    /// its scopes/variables) or toggle an expandable variable open/closed.
    pub(in crate::app) fn debug_panel_click(&mut self, idx: usize) {
        use crate::widgets::run_debug::DebugRowKind;
        let Some(row) = self.run_debug.debug_rows.get(idx) else {
            return;
        };
        match row.kind.clone() {
            DebugRowKind::Thread { id, .. } => {
                if self
                    .debug
                    .sessions
                    .focused_mut()
                    .is_some_and(|session| session.select_thread(id))
                {
                    self.clear_debug_handles();
                    self.debug.revealed_stop = None;
                    self.clear_all_stop_lines();
                }
            }
            DebugRowKind::Frame { id, .. } => {
                let loc = self.debug.sessions.focused_mut().and_then(|session| {
                    let target = session
                        .stack_frames
                        .iter()
                        .find(|f| f.id == id)
                        .and_then(|f| f.path.clone().map(|p| (p, f.line)));
                    if let Some(ref l) = target {
                        session.current_location = Some(l.clone());
                    }
                    session.load_frame(id);
                    target
                });
                // Collapse expansions: variable refs are frame-scoped.
                self.clear_debug_handles();
                if let Some((path, line)) = loc {
                    self.debug.revealed_stop = Some((path.clone(), line));
                    self.clear_inline_values();
                    self.reveal_debug_location(&path, line);
                    self.refresh_inline_values();
                }
            }
            DebugRowKind::Variable {
                reference,
                expandable: true,
                ..
            } => {
                if self.debug.expanded.contains(&reference) {
                    self.debug.expanded.remove(&reference);
                } else {
                    self.debug.expanded.insert(reference);
                    if let Some(session) = self.debug.sessions.focused_mut() {
                        session.expand_variable(reference);
                    }
                }
            }
            DebugRowKind::Watch {
                expression,
                value,
                available,
                pending,
                reference,
                expandable,
                ..
            } => {
                if expandable && !self.watch_expanded.remove(&expression) {
                    self.watch_expanded.insert(expression.clone());
                    if let Some(session) = self.debug.sessions.focused_mut() {
                        session.expand_variable(reference);
                    }
                }
                if available && !pending {
                    self.status = format!("{expression} = {value}");
                }
            }
            DebugRowKind::ReplResult {
                reference,
                expression,
                value,
                ..
            } => {
                if let Some(res) = self
                    .debug
                    .repl_results
                    .iter_mut()
                    .find(|res| res.expression == expression && res.variables_ref == reference)
                {
                    res.expanded = !res.expanded;
                    if res.expanded
                        && let Some(session) = self.debug.sessions.focused_mut()
                    {
                        session.expand_variable(reference);
                    }
                }
                self.status = format!("❯ {expression} = {value}");
            }
            DebugRowKind::WatchAdd => {
                self.open_add_watch_prompt();
            }
            // An expensive scope opens (and is fetched) on click (#1421).
            DebugRowKind::Scope {
                index,
                open: Some(_),
                ..
            } => {
                if let Some(session) = self.debug.sessions.focused_mut() {
                    session.toggle_expensive_scope(index);
                }
            }
            _ => {}
        }
        self.refresh_debug_panel();
    }

    /// The right-click menu of debug-panel row `idx` (#1546), VS Code's:
    /// a variable's Copy Value, Copy as Expression and Add to Watch, a
    /// watch's Copy Value, Copy Expression and Remove, and a frame's Copy
    /// Call Stack. Empty for a row that has none (a header, a scope).
    pub(in crate::app) fn debug_row_menu(&self, idx: usize) -> Vec<(String, MenuAction)> {
        use crate::widgets::run_debug::DebugRowKind;
        let Some(row) = self.run_debug.debug_rows.get(idx) else {
            return Vec::new();
        };
        match &row.kind {
            DebugRowKind::Variable {
                parent_ref,
                name,
                value,
                evaluate_name,
                ..
            } => {
                let mut items = vec![(
                    String::from("Copy Value"),
                    MenuAction::CopyDebugValue {
                        expression: evaluate_name.clone(),
                        value: value.clone(),
                    },
                )];
                if let Some(expr) = evaluate_name {
                    items.push((
                        String::from("Copy as Expression"),
                        MenuAction::CopyDebugExpression(expr.clone()),
                    ));
                    items.push((
                        String::from("Add to Watch"),
                        MenuAction::AddDebugWatch(expr.clone()),
                    ));
                }
                if let Some(target) =
                    self.debug.sessions.focused().and_then(|s| {
                        s.variable_target(*parent_ref, name, evaluate_name.as_deref())
                    })
                {
                    items.push((
                        String::from("Set Value"),
                        MenuAction::SetDebugVariable {
                            target,
                            value: value.clone(),
                        },
                    ));
                }
                items
            }
            DebugRowKind::Watch {
                index,
                expression,
                value,
                ..
            } => vec![
                (
                    String::from("Copy Value"),
                    MenuAction::CopyDebugValue {
                        expression: Some(expression.clone()),
                        value: value.clone(),
                    },
                ),
                (
                    String::from("Copy Expression"),
                    MenuAction::CopyDebugExpression(expression.clone()),
                ),
                (
                    String::from("Remove Expression"),
                    MenuAction::RemoveDebugWatch(*index),
                ),
            ],
            DebugRowKind::ReplResult {
                expression, value, ..
            } => vec![
                (
                    String::from("Copy Value"),
                    MenuAction::CopyDebugValue {
                        // Copy the saved result. Evaluating a REPL call
                        // again could repeat its side effects.
                        expression: None,
                        value: value.clone(),
                    },
                ),
                (
                    String::from("Copy Expression"),
                    MenuAction::CopyDebugExpression(expression.clone()),
                ),
                (
                    String::from("Add to Watch"),
                    MenuAction::AddDebugWatch(expression.clone()),
                ),
            ],
            DebugRowKind::Frame { .. } => {
                vec![(String::from("Copy Call Stack"), MenuAction::CopyCallStack)]
            }
            _ => Vec::new(),
        }
    }

    /// Copy Value (#1546). The row's `value` can be cut short by the
    /// adapter (debugpy elides a long string), so while paused, with an
    /// expression and an adapter that offers it, the value is asked for
    /// again in the `clipboard` context, which is not cut, and copied when
    /// it lands (`poll_dap`). Otherwise the row's value is copied at once.
    pub(in crate::app) fn copy_debug_value(&mut self, expression: Option<String>, value: String) {
        use crate::dap::session::SessionPhase;
        if let Some(expr) = expression
            && let Some(session) = self
                .debug
                .sessions
                .focused_mut()
                .filter(|s| s.phase == SessionPhase::Stopped)
            && session.supports("supportsClipboardContext")
        {
            session.evaluate(&expr, "clipboard");
            self.debug.copy_pending = Some((expr, value));
            self.status = String::from("Copying value…");
            return;
        }
        self.status = self.copy_where_pasted(&value).status("value");
    }

    /// Copy Call Stack (#1546): every frame of the paused thread, innermost
    /// first, as `name (path:line)`, VS Code's form.
    pub(in crate::app) fn copy_call_stack(&mut self) {
        let Some(session) = self.debug.sessions.focused() else {
            return;
        };
        let text = session
            .stack_frames
            .iter()
            .map(|f| match &f.path {
                Some(p) => format!("{} ({}:{})", f.name, p.display(), f.line),
                None => f.name.clone(),
            })
            .collect::<Vec<_>>()
            .join("\n");
        self.status = self.copy_where_pasted(&text).status("call stack");
    }

    /// Re-fetch paused scopes/variables, watches, and inline values after a
    /// side-effecting REPL evaluation or `setVariable`/`setExpression` (#976).
    pub(in crate::app) fn refresh_paused_inspection(&mut self) {
        if let Some(session) = self
            .debug
            .sessions
            .focused_mut()
            .filter(|s| s.phase == crate::dap::session::SessionPhase::Stopped)
        {
            let mut expanded = self.debug.expanded.clone();
            expanded.extend(
                self.debug
                    .repl_results
                    .iter()
                    .filter(|r| r.expanded)
                    .map(|r| r.variables_ref),
            );
            session.refresh_variables(&expanded);
            self.refresh_watches();
            self.refresh_inline_values();
        }
    }

    /// Start editing the adapter's current value, with the text selected.
    pub(in crate::app) fn open_set_debug_variable_prompt(
        &mut self,
        target: crate::dap::session::VariableTarget,
        value: String,
    ) {
        use crate::widgets::input_prompt::{InputPrompt, InputPurpose};
        let title = format!("Set value for {}", target.name);
        self.open_input_prompt(
            InputPrompt::new(InputPurpose::SetDebugVariable(target), title, "new value")
                .with_value(value),
        );
    }

    /// The Run/Debug panel button action: when a launch.json configuration or
    /// compound is selected, run it without debugging (#1404); otherwise debug
    /// compiled source (build + lldb) or run scripts/executables in a terminal —
    /// matching the button's verb.
    pub(in crate::app) fn run_debug_button_action(&mut self) {
        if self.selected_debug_compound.is_some() || self.selected_debug_config.is_some() {
            self.debug_run_without_debugging();
        } else if self.run_debug.run_is_debug {
            self.debug_start_or_continue();
        } else {
            self.run_active_file();
        }
    }

    /// Clear the debugger stop arrow across every open tab in every editor
    /// group, returning whether any tab had one set (#1031).
    pub(in crate::app) fn clear_all_stop_lines(&mut self) -> bool {
        let mut cleared = false;
        for group in self.editor_layout.all_groups_mut(&mut self.editor) {
            for ed in &mut group.editors {
                if ed.stop_line.take().is_some() {
                    cleared = true;
                }
            }
        }
        cleared
    }

    /// Open `path` (reusing an existing tab in any editor group, otherwise the
    /// active group's preview slot), center the 1-based `line`, and place the
    /// yellow stop arrow there (#1031). Does not steal keyboard focus from the
    /// Run & Debug sidebar so keyboard frame-stepping keeps working.
    pub(in crate::app) fn reveal_debug_location(&mut self, path: &Path, line: usize) {
        self.clear_all_stop_lines();
        if let Some(tab_idx) = self.editor.find_source_tab(path) {
            self.editor.select(tab_idx);
        } else if let Some((dfs, tab_idx)) = (0..self.editor_layout.leaf_count()).find_map(|dfs| {
            let group = self.editor_layout.group_ref_at_dfs(dfs)?;
            group.find_source_tab(path).map(|tab_idx| (dfs, tab_idx))
        }) {
            let current = std::mem::take(&mut self.editor);
            self.editor = self.editor_layout.refocus_to_dfs(current, dfs);
            self.editor.select(tab_idx);
            self.sync_focus_flags();
        } else if self.editor.open_preview(path).is_ok() {
            self.sync_open_file_poll_mtime();
        } else {
            // Unreadable or synthetic source path (e.g. `<frozen importlib>`):
            // keep the active buffer untouched and still record `stop_line`.
            self.editor.stop_line = Some((path.to_path_buf(), line));
            return;
        }
        // A freshly opened or not-yet-rendered tab has an empty `last_inner`;
        // inherit the destination group's rendered viewport before centering
        // so the stop line lands in the middle instead of five lines from the
        // top (#1031).
        if self.editor.last_inner.height == 0
            && let Some(group_inner) = self
                .editor
                .editors
                .iter()
                .map(|e| e.last_inner)
                .find(|r| r.height > 0)
        {
            self.editor.last_inner = group_inner;
        }
        self.editor.cursor_col = 0;
        self.editor.goto_line_centered(line.saturating_sub(1));
        let stop_path = self
            .editor
            .path
            .clone()
            .unwrap_or_else(|| path.to_path_buf());
        self.editor.stop_line = Some((stop_path, line));
    }

    /// Open and focus the Run and Debug view so the call stack, variables,
    /// console, and REPL are visible the instant a session starts (VS Code
    /// reveals its debug view on launch the same way).
    pub(in crate::app) fn reveal_debug_view(&mut self) {
        // A fresh session: drop the previous run's retained console + stop
        // tracking so the "exited without hitting a breakpoint" hint and the
        // console reflect only this run.
        self.debug.console_dropped += self.debug.console.len();
        self.debug.console.clear();
        self.debug.ever_stopped = false;
        self.run_debug.session_ended = false;
        self.show_tree = true;
        self.set_sidebar_view(SidebarView::RunDebug);
        self.focus_pane(Pane::Tree);
    }

    /// Surface a debug-start failure on BOTH the styled Run/Debug panel
    /// feedback line AND the always-visible status bar. The panel line only
    /// renders while the Run/Debug sidebar is the active view (`reveal_debug_view`
    /// is reached only on success), so without the status-bar mirror F5 fails
    /// silently whenever the user is looking at any other sidebar — which read
    /// as "F5 does nothing" on a remote with no debug adapter installed.
    pub(in crate::app) fn debug_error(&mut self, msg: String) {
        // A launch that never happened leaves no session to clean up after,
        // so any breakpoint croft armed for it comes out here (#373) —
        // otherwise it survives in the editor as if the user had set it.
        self.disarm_failure_breakpoint();
        self.run_debug.feedback = Some(msg.clone());
        self.run_debug.feedback_is_error = true;
        self.status = msg;
    }
}

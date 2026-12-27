//! Persist the workspace's bookmarks, breakpoints and watch expressions
//! on change (#1049). Only a clean exit replaces the saved tab list.
//! A handoff snapshot already carries the buffer, so its marks stay on
//! buffer lines. A disk snapshot maps them to disk lines on the writer.

use super::*;
use crate::jobs::{Job, Poll, Start};
use crate::session_state::{SavedBreakpoint, SessionState};
use std::collections::HashMap;

/// Only dirty buffers with marks need a copy of their text for line mapping.
/// The buffer copy is never serialized into the session.
pub(super) struct MarkSnapshot {
    state: SessionState,
    dirty: HashMap<PathBuf, (Vec<String>, &'static encoding_rs::Encoding)>,
}

impl App {
    /// The same mark fields for periodic writes, clean exits and handoffs.
    pub(super) fn capture_marks(&self) -> SessionState {
        crate::session_state::SessionState {
            workspace_root: self.workspace_root().to_path_buf(),
            tabs: Vec::new(),
            active_tab: 0,
            sidebar_view: sidebar_view_label(self.sidebar_view).to_string(),
            sidebar_width: self.sidebar_width,
            terminal_height: self.terminal_height,
            focus_editor: self.focus == Pane::Editor,
            explorer: Default::default(),
            // A path that is not UTF-8 cannot be a JSON key, and one such
            // mark would fail the whole save.
            bookmarks: self
                .all_bookmarks()
                .into_iter()
                .filter(|(path, _)| path.to_str().is_some())
                .collect(),
            // Filled only for disk snapshots. Handoffs keep the buffers.
            bookmark_text: std::collections::HashMap::new(),
            breakpoints: self
                .persistent_breakpoints()
                .into_iter()
                .filter(|(path, _)| path.to_str().is_some())
                .collect(),
            function_breakpoints: self.function_breakpoints.clone(),
            watch_expressions: self.watch_exprs.clone(),
            exception_prefs: self.debug.exception_prefs.clone(),
        }
    }

    fn persistent_breakpoints(&self) -> HashMap<PathBuf, Vec<SavedBreakpoint>> {
        let mut all = self.all_breakpoints();
        if let Some((path, line)) = &self.debug.temp_breakpoint
            && let Some(set) = all.get_mut(path)
        {
            set.retain(|bp| bp.line != *line);
            if set.is_empty() {
                all.remove(path);
            }
        }
        all
    }

    /// Collect anchors from the visible text, without reading files on the
    /// UI thread. Save dirty tabs' anchors only after mapping back to disk.
    pub(super) fn mark_snapshot(&self, mut state: SessionState) -> MarkSnapshot {
        let mut dirty = HashMap::new();
        let mut capture = |path: &PathBuf, source: &Editor| {
            if source.dirty {
                dirty
                    .entry(path.clone())
                    .or_insert_with(|| (source.lines.clone(), source.encoding));
            }
        };
        for (path, set) in &state.bookmarks {
            if let Some(source) = self
                .bookmark_source(path)
                .filter(|s| s.path.as_ref() == Some(path))
            {
                capture(path, source);
                if !source.dirty {
                    state
                        .bookmark_text
                        .insert(path.clone(), anchor_bookmarks(set, &source.lines));
                }
            }
        }
        for (path, bps) in &mut state.breakpoints {
            if let Some(source) = self
                .breakpoint_source(path)
                .filter(|s| s.path.as_ref() == Some(path))
            {
                capture(path, source);
                if !source.dirty {
                    anchor_breakpoints(bps, &source.lines);
                }
            }
        }
        MarkSnapshot { state, dirty }
    }

    pub(super) fn schedule_marks_save(&mut self) {
        if self.session_dir.is_some() {
            self.marks_save_due =
                Some(std::time::Instant::now() + std::time::Duration::from_millis(500));
        }
    }

    /// At most one writer at a time. Edits during a write stay pending.
    pub(super) fn flush_due_marks_save(&mut self) {
        if let Some(job) = self.marks_writer.take() {
            match job.poll() {
                Poll::Pending => {
                    self.marks_writer = Some(job);
                    return;
                }
                Poll::Done(Ok(())) => {}
                Poll::Done(Err(e)) => report_error(&format!("{e:#}")),
                Poll::Died => report_error("writer stopped"),
            }
        }
        if self.saved_session.is_none()
            && self
                .marks_save_due
                .is_some_and(|due| std::time::Instant::now() >= due)
        {
            self.write_marks();
        }
    }

    fn write_marks(&mut self) {
        let Some(dir) = self.session_dir.clone() else {
            return;
        };
        self.marks_save_due = None;
        let snapshot = self.mark_snapshot(self.capture_marks());
        let earlier = self.marks_writer.take();
        match Job::spawn("save-marks", Start::Now, move || {
            // A workspace switch can force a pending write. Keep the
            // writes ordered even then, without blocking the UI.
            if let Some(job) = earlier {
                let _ = job.wait();
            }
            let path = crate::session_state::saved_path(&dir, &snapshot.state.workspace_root);
            snapshot.save(&path, true)
        }) {
            Ok(job) => self.marks_writer = Some(job),
            Err(e) => report_error(&e.to_string()),
        }
    }

    /// A root change keeps the open editors, but the marks and watch
    /// expressions belong to the outgoing workspace. Do not carry code to
    /// evaluate into an unrelated project.
    pub(super) fn leave_workspace_marks(&mut self) {
        self.settle_bookmarks();
        if self.marks_save_due.is_some() {
            self.write_marks();
        }
        self.closed_breakpoints.clear();
        self.closed_bookmarks.clear();
        for ed in self
            .editor_layout
            .all_groups_mut(&mut self.editor)
            .flat_map(|g| &mut g.editors)
        {
            ed.breakpoints.clear();
            ed.breakpoint_conditions.clear();
            ed.breakpoint_hit_conditions.clear();
            ed.breakpoint_logs.clear();
            ed.bookmarks.clear();
        }
        self.watch_exprs.clear();
        self.reset_watch_runtime();
        self.function_breakpoints.clear();
        self.debug.temp_breakpoint = None;
        self.debug.exception_prefs = Default::default();
        self.debug.exception_prefs_changed = false;
        self.sync_breakpoint_list();
    }

    pub(super) fn restore_debug_marks(&mut self, state: &SessionState) {
        if !self.debug.exception_prefs_changed {
            self.debug
                .exception_prefs
                .clone_from(&state.exception_prefs);
            let root = self.roots.primary();
            for session in self.debug.sessions.iter_mut() {
                if session.belongs_to(root) && session.capabilities.is_null() {
                    session.apply_initial_exception_prefs(&self.debug.exception_prefs);
                }
            }
        }
        for (path, bps) in &state.breakpoints {
            // An edit made while the saved session was loading wins.
            if self.breakpoint_source(path).is_none() {
                self.closed_breakpoints
                    .entry(path.clone())
                    .or_insert_with(|| bps.clone());
            }
        }
        for name in &state.function_breakpoints {
            if !name.is_empty() && !self.function_breakpoints.contains(name) {
                self.function_breakpoints.push(name.clone());
            }
        }
        for expr in &state.watch_expressions {
            if !expr.trim().is_empty() && !self.watch_exprs.contains(expr) {
                self.watch_exprs.push(expr.clone());
            }
        }
        self.settle_bookmarks();
        self.sync_breakpoint_list();
        if !self.debug.sessions.is_empty() {
            for path in state.breakpoints.keys() {
                self.resend_breakpoints(path);
            }
            self.push_function_breakpoints();
            self.refresh_watches();
        }
    }
}

fn report_error(error: &str) {
    crate::output::push(
        "Session",
        crate::output::OutputLevel::Warn,
        &format!("Could not save marks: {error}"),
    );
}

fn anchor_bookmarks(
    set: &std::collections::BTreeSet<usize>,
    lines: &[String],
) -> std::collections::BTreeMap<usize, String> {
    set.iter()
        .filter_map(|&line| Some((line, lines.get(line.checked_sub(1)?)?.clone())))
        .collect()
}

fn anchor_breakpoints(bps: &mut [SavedBreakpoint], lines: &[String]) {
    for bp in bps {
        bp.line_text = bp.line.checked_sub(1).and_then(|i| lines.get(i)).cloned();
    }
}

impl MarkSnapshot {
    /// Map each dirty file once. A periodic write updates just the marks
    /// so a crash cannot replace the user's last clean set of tabs.
    pub(super) fn save(self, file: &Path, marks_only: bool) -> Result<()> {
        let mut state = self.state;
        for (path, (lines, encoding)) in self.dirty {
            let Ok(bytes) = crate::widgets::editor::read_regular_text_bytes(&path) else {
                // Never attach a condition at buffer coordinates to a
                // different file that later appears under the same name.
                state.breakpoints.remove(&path);
                continue;
            };
            let (text, _, _) = encoding.decode(&bytes);
            let disk = crate::widgets::editor::split_into_lines(&text);
            if let Some(set) = state.bookmarks.get_mut(&path) {
                *set = crate::widgets::editor::carry_marks(set, &lines, &disk);
                state
                    .bookmark_text
                    .insert(path.clone(), anchor_bookmarks(set, &disk));
            }
            if let Some(bps) = state.breakpoints.get_mut(&path) {
                *bps = crate::widgets::editor::carry_breakpoints(bps, &lines, &disk);
                anchor_breakpoints(bps, &disk);
            }
        }
        // Closed tabs leave disk line numbers. Keep anchors for these
        // too, so a later edit outside Croft moves their marks.
        let missing: BTreeSet<_> = state
            .bookmarks
            .keys()
            .filter(|path| !state.bookmark_text.contains_key(*path))
            .chain(state.breakpoints.iter().filter_map(|(path, bps)| {
                bps.iter().any(|bp| bp.line_text.is_none()).then_some(path)
            }))
            .cloned()
            .collect();
        for path in missing {
            let Some(text) = crate::widgets::editor::read_text_for_listing(&path) else {
                state.breakpoints.remove(&path);
                continue;
            };
            let lines = crate::widgets::editor::split_into_lines(&text);
            if let Some(set) = state.bookmarks.get(&path) {
                state
                    .bookmark_text
                    .insert(path.clone(), anchor_bookmarks(set, &lines));
            }
            if let Some(bps) = state.breakpoints.get_mut(&path) {
                anchor_breakpoints(bps, &lines);
            }
        }
        state.bookmarks.retain(|_, set| !set.is_empty());
        state
            .bookmark_text
            .retain(|path, _| state.bookmarks.contains_key(path));
        state.breakpoints.retain(|_, bps| !bps.is_empty());
        if marks_only && file.try_exists()? {
            let mut previous = SessionState::load(file)?;
            anyhow::ensure!(
                previous.is_of(&state.workspace_root),
                "wrong workspace in session file"
            );
            previous.bookmarks = state.bookmarks;
            previous.bookmark_text = state.bookmark_text;
            previous.breakpoints = state.breakpoints;
            previous.function_breakpoints = state.function_breakpoints;
            previous.watch_expressions = state.watch_expressions;
            previous.exception_prefs = state.exception_prefs;
            return previous.save(file);
        }
        state.save(file)
    }
}

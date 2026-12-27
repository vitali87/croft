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
/// Bookmarks and breakpoints may come from two tabs of one file whose
/// unsaved text differs, so each has its own.
pub(super) struct MarkSnapshot {
    state: SessionState,
    bookmarked: HashMap<PathBuf, BufferText>,
    breakpointed: HashMap<PathBuf, BufferText>,
    base: MarksBase,
    cleared: EarlyClears,
}

type BufferText = (Vec<String>, &'static encoding_rs::Encoding);

/// The marks this croft last read from the workspace's session file or wrote
/// there. What differs from them is its own to write (see
/// [`SessionState::merge_marks`]); `None` until it did either.
pub(super) type MarksBase = std::sync::Arc<std::sync::Mutex<Option<SessionState>>>;

pub(super) type ParkedLaunch = Box<dyn FnOnce(&mut App)>;

/// What the user cleared while the saved marks were still being read: those
/// go too, though croft had not shown them yet.
#[derive(Clone, Copy, Default)]
pub(super) struct EarlyClears {
    pub(super) watches: bool,
    pub(super) functions: bool,
}

impl EarlyClears {
    fn apply(self, saved: &mut SessionState) {
        if self.watches {
            saved.watch_expressions.clear();
        }
        if self.functions {
            saved.function_breakpoints.clear();
        }
    }
}

/// How [`MarkSnapshot::save`] treats the session file.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum MarkWrite {
    /// Put this croft's changes into it, leaving its tabs and layout: a crash
    /// must not replace the user's last clean set of tabs.
    Marks,
    /// The same with this session's tabs and layout (a clean exit).
    Session,
    /// Replace its marks: a relaunch handed over the newer ones.
    Replace,
    /// It has these marks already.
    Known,
}

fn lock_base(base: &MarksBase) -> std::sync::MutexGuard<'_, Option<SessionState>> {
    base.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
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
            marks_saved: false,
            marks_unread: false,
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
        let mut bookmarked = HashMap::new();
        let mut breakpointed = HashMap::new();
        let text = |source: &Editor| (source.lines.clone(), source.encoding);
        for (path, set) in &state.bookmarks {
            if let Some(source) = self
                .bookmark_source(path)
                .filter(|s| s.path.as_ref() == Some(path))
            {
                if source.dirty {
                    bookmarked.insert(path.clone(), text(source));
                } else {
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
                if source.dirty {
                    breakpointed.insert(path.clone(), text(source));
                } else {
                    anchor_breakpoints(bps, &source.lines);
                }
            }
        }
        MarkSnapshot {
            state,
            bookmarked,
            breakpointed,
            base: self.marks_base.clone(),
            cleared: self.early_clears,
        }
    }

    /// The session a relaunch hands over. The marks go to the session file
    /// first, where they outlast the handoff.
    pub(super) fn capture_handoff(&mut self) -> SessionState {
        self.settle_bookmarks();
        self.finish_marks_writer();
        let saved = self.saved_session_path().is_some_and(|file| {
            match self
                .mark_snapshot(self.capture_marks())
                .save(&file, MarkWrite::Marks)
            {
                Ok(()) => true,
                Err(e) => {
                    report_error(&format!("{e:#}"));
                    false
                }
            }
        });
        let mut state = self.capture_session_state();
        state.marks_unread = self.saved_session.is_some();
        if saved {
            self.marks_save_due = None;
            state.marks_saved = true;
            if state.marks_unread {
                // Only the file has them all: the next croft reads it.
                state = state.without_marks();
            }
        }
        state
    }

    /// A handoff's tabs hold their own unsaved text, which may come from
    /// another split than the marks of the same file. Put the marks on it.
    pub(super) fn carry_marks_onto_handoff(&self, state: &mut SessionState) {
        let SessionState {
            tabs,
            bookmarks,
            breakpoints,
            ..
        } = state;
        for tab in tabs.iter().filter(|tab| tab.dirty) {
            let (Some(path), Some(text)) = (&tab.path, &tab.unsaved_text) else {
                continue;
            };
            let on_its_lines = |source: &&Editor| source.path.as_ref() == Some(path);
            let lines = crate::widgets::editor::split_into_lines(text);
            if let Some(set) = bookmarks.get_mut(path)
                && let Some(source) = self.bookmark_source(path).filter(on_its_lines)
            {
                *set = crate::widgets::editor::carry_marks(set, &source.lines, &lines);
            }
            if let Some(bps) = breakpoints.get_mut(path)
                && let Some(source) = self.breakpoint_source(path).filter(on_its_lines)
            {
                *bps = crate::widgets::editor::carry_breakpoints(bps, &source.lines, &lines);
            }
        }
    }

    /// Settle the marks a relaunch handed over in `handoff`, which goes once
    /// the session file has them. `keep` leaves it, for what else it holds.
    pub(super) fn adopt_handoff_marks(
        &mut self,
        handoff: PathBuf,
        state: &SessionState,
        keep: bool,
    ) {
        let handoff = (!keep).then_some(handoff);
        if self.session_dir.is_none() {
            if let Some(path) = handoff {
                let _ = std::fs::remove_file(path);
            }
        } else {
            let how = match (state.marks_unread, state.marks_saved) {
                // What was set on top of the unread ones, if anything.
                (true, _) => MarkWrite::Marks,
                (false, true) => MarkWrite::Known,
                (false, false) => MarkWrite::Replace,
            };
            self.write_marks(how, handoff);
            if state.marks_unread {
                self.read_saved_session(false);
            }
        }
    }

    /// Run `launch` with the file in front that was when it was asked for: it
    /// decides what a launch runs, and where.
    fn launch_from(&mut self, file: Option<&Path>, launch: impl FnOnce(&mut Self)) {
        if self.editor.path.as_deref() == file {
            launch(self);
            return;
        }
        let now = self.editor.active_index();
        let Some(tab) = file.and_then(|file| self.editor.find_tab_with_path(file)) else {
            self.status = String::from("Another file is in front now: start the launch again");
            return;
        };
        self.editor.select(tab);
        launch(self);
        if self.editor.active_index() == tab {
            self.editor.select(now);
        }
    }

    /// The breakpoints of `path` as the session file last had them.
    pub(super) fn saved_breakpoints(&self, path: &Path) -> Vec<SavedBreakpoint> {
        lock_base(&self.marks_base)
            .as_ref()
            .and_then(|base| base.breakpoints.get(path).cloned())
            .unwrap_or_default()
    }

    pub(super) fn saved_bookmarks(&self, path: &Path) -> BTreeSet<usize> {
        lock_base(&self.marks_base)
            .as_ref()
            .and_then(|base| base.bookmarks.get(path).cloned())
            .unwrap_or_default()
    }

    /// Follow the failure breakpoint through edits to its line, so it is told
    /// from the user's own ones by where it is now.
    pub(super) fn follow_temp_breakpoint(&mut self) {
        let Some((path, line)) = &self.debug.temp_breakpoint else {
            return;
        };
        let Some(source) = self
            .breakpoint_source(path)
            .filter(|source| source.path.as_ref() == Some(path))
        else {
            return;
        };
        let moved = match &self.debug.temp_text {
            Some(text) if *text == source.lines => return,
            Some(text) => {
                let at = std::collections::BTreeSet::from([*line]);
                let at = crate::widgets::editor::carry_marks(&at, text, &source.lines);
                at.first().copied()
            }
            None => Some(*line),
        };
        let text = source.lines.clone();
        // Its line was deleted, and it with the line.
        self.debug.temp_breakpoint = moved.map(|line| (path.clone(), line));
        self.debug.temp_text = moved.map(|_| text);
    }

    /// Take the marks set while the saved ones were being read out of the way.
    /// [`Self::add_early_marks`] puts them on top of those.
    pub(super) fn take_early_marks(&mut self) -> EarlyMarks {
        self.settle_bookmarks();
        let own = |ed: &mut Editor| {
            let paths: Vec<_> = ed.breakpoints.keys().cloned().collect();
            let bps = paths
                .into_iter()
                .map(|path| {
                    let bps = ed.breakpoints_for_file(&path);
                    ed.adopt_breakpoints(&path, &[]);
                    (path, bps)
                })
                .collect();
            (std::mem::take(&mut ed.bookmarks), bps)
        };
        EarlyMarks {
            tabs: self
                .editor_layout
                .all_groups_mut(&mut self.editor)
                .flat_map(|g| &mut g.editors)
                .map(own)
                .collect(),
            closed: (
                std::mem::take(&mut self.closed_bookmarks),
                std::mem::take(&mut self.closed_breakpoints),
            ),
        }
    }

    pub(super) fn add_early_marks(&mut self, early: EarlyMarks) {
        let paths: BTreeSet<PathBuf> = early
            .tabs
            .iter()
            .chain([&early.closed])
            .flat_map(|(_, bps)| bps.keys().cloned())
            .collect();
        let bookmarked: BTreeSet<PathBuf> = early
            .tabs
            .iter()
            .flat_map(|(set, _)| set.keys().cloned())
            .collect();
        // Each tab's are on its own text.
        for (ed, (bookmarks, bps)) in self
            .editor_layout
            .all_groups_mut(&mut self.editor)
            .flat_map(|g| &mut g.editors)
            .zip(early.tabs)
        {
            for (path, set) in bookmarks {
                ed.bookmarks.entry(path).or_default().extend(set);
            }
            for (path, own) in bps {
                let all = with_own(ed.breakpoints_for_file(&path), own);
                ed.adopt_breakpoints(&path, &all);
            }
        }
        // A tab of another file holds a copy, which is to say the same.
        for path in bookmarked {
            let all = self
                .bookmark_source(&path)
                .map(|ed| ed.bookmarks[&path].clone());
            for ed in self
                .editor_layout
                .all_groups_mut(&mut self.editor)
                .flat_map(|g| &mut g.editors)
                .filter(|ed| ed.path.as_ref() != Some(&path) && ed.bookmarks.contains_key(&path))
            {
                ed.adopt_bookmarks(&path, all.as_ref());
            }
        }
        for (path, set) in early.closed.0 {
            match self
                .bookmark_source(&path)
                .map(|ed| ed.bookmarks[&path].clone())
            {
                Some(mut all) => {
                    all.extend(set);
                    for ed in self
                        .editor_layout
                        .all_groups_mut(&mut self.editor)
                        .flat_map(|g| &mut g.editors)
                        .filter(|ed| ed.bookmarks.contains_key(&path))
                    {
                        ed.adopt_bookmarks(&path, Some(&all));
                    }
                }
                None => self.closed_bookmarks.entry(path).or_default().extend(set),
            }
        }
        for (path, own) in early.closed.1 {
            match self
                .breakpoint_source(&path)
                .map(|ed| ed.breakpoints_for_file(&path))
            {
                Some(saved) => {
                    let all = with_own(saved, own);
                    for ed in self
                        .editor_layout
                        .all_groups_mut(&mut self.editor)
                        .flat_map(|g| &mut g.editors)
                        .filter(|ed| ed.breakpoints.contains_key(&path))
                    {
                        ed.adopt_breakpoints(&path, &all);
                    }
                }
                None => {
                    let saved = self.closed_breakpoints.remove(&path).unwrap_or_default();
                    self.closed_breakpoints.insert(path, with_own(saved, own));
                }
            }
        }
        self.settle_bookmarks();
        self.sync_breakpoint_list();
        for path in &paths {
            self.resend_breakpoints(path);
        }
    }

    pub(super) fn finish_marks_writer(&mut self) {
        if let Some(writer) = self.marks_writer.take() {
            let _ = writer.wait();
        }
    }

    /// Start `launch` once the saved breakpoints are here: a debugger that
    /// starts without them runs past the first stop.
    pub(super) fn with_saved_marks(&mut self, launch: impl FnOnce(&mut Self) + 'static) {
        if self.saved_session.is_some() {
            let asked_in = self.editor.path.clone();
            self.launch_after_marks = Some(Box::new(move |app| {
                app.launch_from(asked_in.as_deref(), launch)
            }));
            self.status = String::from("Reading the saved breakpoints before the launch…");
        } else {
            launch(self);
        }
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
                Poll::Done(Err(e)) => {
                    report_error(&format!("{e:#}"));
                    // Whatever held it up may be over by then.
                    self.marks_save_due.get_or_insert_with(|| {
                        std::time::Instant::now() + std::time::Duration::from_secs(30)
                    });
                }
                Poll::Died => report_error("writer stopped"),
            }
        }
        if self.saved_session.is_none()
            && self
                .marks_save_due
                .is_some_and(|due| std::time::Instant::now() >= due)
        {
            self.write_marks(MarkWrite::Marks, None);
        }
    }

    /// `spent` is a handoff to delete once its marks are saved.
    fn write_marks(&mut self, how: MarkWrite, spent: Option<PathBuf>) {
        let Some(dir) = self.session_dir.clone() else {
            return;
        };
        self.marks_save_due = None;
        let snapshot = self.mark_snapshot(self.capture_marks());
        let earlier = self.marks_writer.take();
        // Hung up when the write is over, however it ends.
        let (over, wait_over) = std::sync::mpsc::channel();
        self.marks_written = Some(wait_over);
        match Job::spawn("save-marks", Start::Now, move || {
            // A workspace switch can force a pending write. Keep the
            // writes ordered even then, without blocking the UI.
            if let Some(job) = earlier {
                let _ = job.wait();
            }
            let path = crate::session_state::saved_path(&dir, &snapshot.state.workspace_root);
            let saved = snapshot.save(&path, how);
            if saved.is_ok()
                && let Some(spent) = spent
            {
                let _ = std::fs::remove_file(spent);
            }
            drop(over);
            saved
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
            self.write_marks(MarkWrite::Marks, None);
        }
        self.marks_base = MarksBase::default();
        self.early_clears = EarlyClears::default();
        self.launch_after_marks = None;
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
        self.sync_breakpoint_list();
    }

    /// The session file's marks are read: `state` loses what the user cleared
    /// meanwhile, and what changes from here on is this croft's to write.
    pub(super) fn settle_marks_base(&mut self, state: &mut SessionState) {
        *lock_base(&self.marks_base) = Some(state.clone());
        std::mem::take(&mut self.early_clears).apply(state);
    }

    pub(super) fn restore_debug_marks(&mut self, state: &SessionState) {
        // Choices made while the saved session was loading go on top.
        let mut prefs = state.exception_prefs.clone();
        prefs.merge(&Default::default(), &self.debug.exception_prefs);
        self.debug.exception_prefs = prefs;
        let root = self.roots.primary();
        for session in self.debug.sessions.iter_mut() {
            if session.belongs_to(root) && session.capabilities.is_null() {
                session.apply_initial_exception_prefs(&self.debug.exception_prefs);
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

type MarksByFile = (
    HashMap<PathBuf, BTreeSet<usize>>,
    HashMap<PathBuf, Vec<SavedBreakpoint>>,
);

/// Marks set while the saved session was being read: each tab's, in order,
/// and those of files closed again.
pub(super) struct EarlyMarks {
    pub(super) tabs: Vec<MarksByFile>,
    closed: MarksByFile,
}

/// `saved` and `own` together. On one line, `own` wins.
fn with_own(mut saved: Vec<SavedBreakpoint>, own: Vec<SavedBreakpoint>) -> Vec<SavedBreakpoint> {
    saved.retain(|bp| !own.iter().any(|mine| mine.line == bp.line));
    saved.extend(own);
    saved.sort_by_key(|bp| bp.line);
    saved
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
    /// Map the marks of each dirty file to its lines on disk, then settle
    /// them with the session file as `how` says.
    pub(super) fn save(self, file: &Path, how: MarkWrite) -> Result<()> {
        let mut state = self.state;
        let on_disk = |path: &Path, encoding: &'static encoding_rs::Encoding| {
            let bytes = crate::widgets::editor::read_regular_text_bytes(path).ok()?;
            let (text, _, _) = encoding.decode(&bytes);
            Some(crate::widgets::editor::split_into_lines(&text))
        };
        let mut unreadable = BTreeSet::new();
        for (path, (lines, encoding)) in self.bookmarked {
            let Some(disk) = on_disk(&path, encoding) else {
                unreadable.insert(path);
                continue;
            };
            if let Some(set) = state.bookmarks.get_mut(&path) {
                *set = crate::widgets::editor::carry_marks(set, &lines, &disk);
                state
                    .bookmark_text
                    .insert(path, anchor_bookmarks(set, &disk));
            }
        }
        for (path, (lines, encoding)) in self.breakpointed {
            let Some(disk) = on_disk(&path, encoding) else {
                unreadable.insert(path);
                continue;
            };
            if let Some(bps) = state.breakpoints.get_mut(&path) {
                *bps = crate::widgets::editor::breakpoints_onto_disk(bps, &lines, &disk);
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
                unreadable.insert(path);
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
        // Never attach a condition at buffer coordinates to a different file
        // that later appears under the same name. What the session file has
        // of these carries its own text, and stays.
        for path in &unreadable {
            state.leave_marks_of(path, lock_base(&self.base).as_ref());
        }
        state.drop_empty_marks();
        if how != MarkWrite::Known {
            let _turn = crate::session_state::hold_for_update(file)?;
            let previous = match SessionState::load(file) {
                Ok(previous) if previous.is_of(&state.workspace_root) => Some(previous),
                // A clean exit has a whole session to put in its place.
                _ if how == MarkWrite::Session || !file.try_exists()? => None,
                Ok(_) => anyhow::bail!("wrong workspace in session file"),
                Err(e) => return Err(e),
            };
            let written = match previous {
                None => state.clone(),
                Some(mut previous) => {
                    if how == MarkWrite::Replace {
                        previous.take_marks(state.clone());
                    } else {
                        self.cleared.apply(&mut previous);
                        // Reads files: the UI must not wait for the base.
                        let base = lock_base(&self.base).clone();
                        previous.merge_marks(base.as_ref(), &state);
                    }
                    if how == MarkWrite::Session {
                        let mut session = state.clone();
                        session.take_marks(previous);
                        session
                    } else {
                        previous
                    }
                }
            };
            written.save(file)?;
        }
        *lock_base(&self.base) = Some(state);
        Ok(())
    }
}

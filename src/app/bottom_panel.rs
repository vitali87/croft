//! The bottom panel and its tab strip, the OUTPUT picker, PROBLEMS and the diagnostics
//! store, the whole-project check, build matchers, and the PORTS panel.

use super::*;

/// What last produced a terminal pane's PROBLEMS rows of one source (#948):
/// the command line, and whether a user matcher of that name scanned it
/// rather than the built-in table, so a later command clears them only when
/// it reruns that producer.
pub(super) struct BuildProducer {
    pub(super) command: String,
    pub(super) user_matcher: bool,
}

/// Rows the port toast takes: its box, a title line and a button row. The
/// update card stacks above it when both are up.
pub(super) const PORT_TOAST_HEIGHT: u16 = 4;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum PortToastAction {
    ForwardAndOpen,
    ForwardOnly,
    Open,
    Dismiss,
}

/// How long the port-detection toast lingers before auto-dismissing.
pub(super) const PORT_TOAST_TTL: Duration = Duration::from_secs(12);

/// What activating a PORTS row (Enter / double-click) should do, computed from
/// the entry and whether this is a remote (relay-active) session. Pure so it's
/// testable without spawning a browser or standing up a relay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PortOpenAction {
    /// Remote port not yet forwarded: forward it home, then open.
    Forward(u16),
    /// A locally reachable address to open in the user's browser via the relay
    /// — a remote session, so the opener must run on the local Mac, not the
    /// headless remote.
    OpenViaRelay(String),
    /// A locally reachable address to open directly (local session).
    OpenDirect(String),
    /// Nothing actionable.
    Nothing,
}

pub(super) fn plan_port_open(
    entry: &crate::widgets::ports::PortEntry,
    relay_active: bool,
) -> PortOpenAction {
    use crate::widgets::ports::PortOrigin;
    if matches!(entry.origin, PortOrigin::Remote(_)) && !entry.forwarded {
        return PortOpenAction::Forward(entry.port);
    }
    match entry.open_url() {
        Some(url) if relay_active => PortOpenAction::OpenViaRelay(url),
        Some(url) => PortOpenAction::OpenDirect(url),
        None => PortOpenAction::Nothing,
    }
}

/// What a finished whole-project check job sends back to the UI thread
/// (#256, #1105).
pub(super) struct ProjectCheckDone {
    pub(super) cwd: PathBuf,
    pub(super) outcome: ProjectCheckOutcome,
}

/// How a whole-project check job ended (#1105).
pub(super) enum ProjectCheckOutcome {
    /// An unasked run found nothing to check: no `tsconfig.json` at the
    /// root, or one naming no files. It looks on its own thread, so arming
    /// and starting one never reads the disk on the UI thread.
    NothingToCheck,
    /// An unasked `auto` run found the workspace over the file cap and
    /// declined without invoking `tsc`. `hinted`: it sent the session's
    /// one-time size hint.
    Declined { hinted: bool },
    /// The checker ran, or could not be started.
    Ran(std::io::Result<std::process::Output>),
}

impl App {
    /// Lints every open `.md` tab and folds the results into the same
    /// diagnostics store a real language server writes to (`lsp_diagnostics`,
    /// keyed by path then by "producer"), under the synthetic server name
    /// `"Markdown Lint"`. It needs no language server, so it works the moment
    /// a file opens and on a box where none could be installed. For a file
    /// rumdl (#851) reports on, which covers these same rules among its own,
    /// it stands down instead, so no violation is listed twice; a file rumdl
    /// does not see (one shown only in a split's other group, which is not
    /// sent to the language servers, or one rumdl stopped answering for)
    /// keeps the built-in lint. Gated by its own
    /// edit-seq cursor (`markdown_lint_last_seen`) so an unchanged buffer
    /// isn't re-linted every tick. Returns whether any editor's overlay or
    /// the PROBLEMS panel changed, for the caller's redraw decision.
    pub fn sync_markdown_lint(&mut self) -> bool {
        let mut current: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
        let mut to_lint: Vec<(PathBuf, Vec<String>, u64)> = Vec::new();
        let mut superseded: Vec<PathBuf> = Vec::new();
        // Both collections: `self.editor` is the ACTIVE group's tabs, and a
        // split's other panes live in `editor_layout`. Walking only the
        // active one left a `.md` open in an inactive pane unlinted, and the
        // `closed` sweep below then dropped its diagnostics as though the tab
        // had gone - squiggles vanishing from a pane in plain sight.
        let inactive_tabs: Vec<&crate::widgets::editor::Editor> = self
            .editor_layout
            .inactive_groups()
            .flat_map(|g| g.editors.iter())
            .collect();
        for tab in self.editor.iter_tabs().chain(inactive_tabs) {
            if tab.has_non_text_view() {
                continue;
            }
            let Some(path) = tab.path.as_ref() else {
                continue;
            };
            if path.extension().and_then(|e| e.to_str()) != Some("md") {
                continue;
            }
            // The same file can be open in several panes, each its own
            // buffer with its own `edit_seq`. Only the FIRST tab seen for a
            // path (the active group comes first) is compared: judging each
            // pane against one shared cursor made two panes with different
            // seqs take turns, re-linting and redrawing on every tick.
            if !current.insert(path.clone()) {
                continue;
            }
            if self.lsp.manager.as_ref().is_some_and(|lsp| {
                lsp.document_reported_by(path, crate::markdown_lint::SUPERSEDED_BY)
            }) {
                superseded.push(path.clone());
                continue;
            }
            // The seq alone cannot tell two panes apart: each counts its own
            // edits, so they can agree while holding different text. The
            // lines last linted are kept too and compared when the seqs
            // match (one comparison, no allocation), so switching to the
            // other pane re-lints exactly when its text differs.
            let seq = tab.edit_seq;
            let seen = self
                .markdown_lint_last_seen
                .get(path)
                .is_some_and(|(s, lines)| *s == seq && *lines == tab.lines);
            if !seen {
                to_lint.push((path.clone(), tab.lines.clone(), seq));
            }
        }
        let mut changed = false;
        for path in superseded {
            changed |= self.withdraw_markdown_lint(&path);
        }
        for (path, lines, seq) in to_lint {
            let diags = crate::markdown_lint::lint(&lines.join("\n"));
            let by_server = self.lsp.diagnostics.entry(path.clone()).or_default();
            if diags.is_empty() {
                changed |= by_server.remove("Markdown Lint").is_some();
                if by_server.is_empty() {
                    self.lsp.diagnostics.remove(&path);
                }
            } else if by_server.get("Markdown Lint") != Some(&diags) {
                // Only a different set is a change: storing the same
                // diagnostics again must not ask for a redraw.
                by_server.insert("Markdown Lint".to_string(), diags);
                changed = true;
            }
            self.markdown_lint_last_seen
                .insert(path.clone(), (seq, lines));
            self.show_merged_diagnostics(&path);
        }
        let closed: Vec<PathBuf> = self
            .markdown_lint_last_seen
            .keys()
            .filter(|p| !current.contains(*p))
            .cloned()
            .collect();
        for p in closed {
            self.markdown_lint_last_seen.remove(&p);
            if let Some(by_server) = self.lsp.diagnostics.get_mut(&p) {
                changed |= by_server.remove("Markdown Lint").is_some();
                if by_server.is_empty() {
                    self.lsp.diagnostics.remove(&p);
                }
            }
        }
        if changed {
            self.rebuild_problems();
            self.refresh_problems_badge();
        }
        changed
    }

    /// Withdraws what the built-in Markdown lint published for `path`, a
    /// file rumdl reports on (#851), and repaints the tabs showing it. The
    /// caller rebuilds PROBLEMS when this returns true. Forgetting the seen
    /// cursor makes the lint run afresh on the file once rumdl stops
    /// reporting on it.
    pub(super) fn withdraw_markdown_lint(&mut self, path: &Path) -> bool {
        if self.markdown_lint_last_seen.remove(path).is_none() {
            return false;
        }
        let Some(by_server) = self.lsp.diagnostics.get_mut(path) else {
            return false;
        };
        if by_server.remove("Markdown Lint").is_none() {
            return false;
        }
        if by_server.is_empty() {
            self.lsp.diagnostics.remove(path);
        }
        self.show_merged_diagnostics(path);
        true
    }

    /// Hand `path`'s merged diagnostics to every editor group whose shown
    /// tab is `path`, the focused group first.
    pub(super) fn show_merged_diagnostics(&mut self, path: &Path) {
        let merged = self.merged_diagnostics(path);
        for group in self.editor_layout.all_groups_mut(&mut self.editor) {
            if group.path.as_deref() == Some(path) {
                group.apply_diagnostics(path.to_path_buf(), merged.clone());
            }
        }
    }

    /// Flatten the per-server diagnostics stored for `path` into one list for
    /// the editor. Servers are layered, not merged across (each owns its own
    /// findings), so this is a simple concatenation of every server's set.
    pub(super) fn merged_diagnostics(&self, path: &Path) -> Vec<crate::lsp::manager::Diagnostic> {
        self.lsp
            .diagnostics
            .get(path)
            .map(|by_server| {
                diagnostics_by_source(by_server)
                    .map(|(_, d)| d.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The producer id for the whole-project check (#256).
    ///
    /// `build_diag_files_by_pane` keys a producer's contribution so its next
    /// run replaces its previous one. Pane uids are allocated from 1 upward
    /// by an `AtomicU64`, so `u64::MAX` cannot collide with a real pane. The
    /// sweep needs its OWN id rather than borrowing one: sharing would make a
    /// pane's next command wipe the sweep's rows, and the sweep wipe the
    /// pane's.
    pub(super) const PROJECT_CHECK_ID: u64 = u64::MAX;

    /// The first line with something to say, escapes stripped (#256).
    ///
    /// A checker's failure output is not a tidy single line: npx opens with
    /// a blank line and an ANSI-coloured banner, so both a leading-blank
    /// skip and the stripping are needed for the message to carry a reason
    /// rather than an escape sequence.
    pub(super) fn first_meaningful_line(text: &str) -> Option<String> {
        text.lines()
            .map(|l| crate::remote_connect::strip_ansi(l.as_bytes()))
            .map(|l| l.trim().to_string())
            .find(|l| !l.is_empty())
    }

    /// Take a finished project check off the channel and report it (#256).
    ///
    /// Three outcomes, deliberately distinguished. A spawn failure names the
    /// error. A run that produced no rows AND exited non-zero is an
    /// INVOCATION failure, not a clean project: `tsc` prints global errors
    /// like `error TS5023: Unknown compiler option` with no `file(line,col)`
    /// prefix, so no matcher claims them and the row count is zero - exactly
    /// what a clean project looks like. Reporting "no problems" there tells
    /// the user their code is fine when the checker never checked it.
    /// Otherwise the count is this producer's own, not the panel's.
    pub(super) fn drain_project_check(&mut self) -> bool {
        let Some(job) = self.project_check.as_ref() else {
            return false;
        };
        let done = match job.poll() {
            crate::jobs::Poll::Pending => return false,
            // The check's thread crashed. The crash notice has said so; the
            // check is no longer running, so the next one can start (#2562).
            crate::jobs::Poll::Died => {
                self.project_check = None;
                self.project_check_announce = false;
                return true;
            }
            crate::jobs::Poll::Done(result) => {
                self.project_check = None;
                result
            }
        };
        let announce = std::mem::take(&mut self.project_check_announce);
        let result = match done.outcome {
            ProjectCheckOutcome::Ran(result) => result,
            unasked => {
                if let ProjectCheckOutcome::Declined { hinted } = unasked {
                    // The workspace passed the file cap: remember it for this
                    // workspace so later saves do not re-walk the tree
                    // (#1105).
                    if Self::project_scope_mode(&self.problems_project_scope) == "auto" {
                        self.project_check_auto_too_large = true;
                    }
                    // Spent by this run, so the check asked for below does
                    // not send it a second time.
                    self.project_check_hinted |= hinted;
                }
                // "Check Whole Project" was asked for while this unasked run
                // was in flight. The cap, and looking for a tsconfig.json off
                // this thread, are for unasked runs: the asked-for check runs
                // now and reports, instead of being lost with this result.
                if announce {
                    return self.start_project_check(false);
                }
                // The tsconfig.json went away: the rows it gave are stale.
                if self.project_check_rows > 0 {
                    let changed = self.ingest_project_check(Some(&done.cwd), "");
                    let panel = self.rebuild_problems();
                    self.refresh_problems_badge();
                    return changed || panel;
                }
                return false;
            }
        };
        match result {
            Err(e) => {
                if !announce {
                    return false;
                }
                // true, not false: the status changed, so the frame must be
                // redrawn or the message waits for an unrelated repaint.
                self.status = format!("Could not run the project checker: {e}");
                true
            }
            Ok(out) => {
                let text = String::from_utf8_lossy(&out.stdout).into_owned();
                let matched_rows = self.matchers.scan_batch(&text, "tsc").len();
                if !announce && matched_rows == 0 && !out.status.success() {
                    // An unasked background run whose checker could not run
                    // (e.g. tsc not installed): stay silent and keep any
                    // existing rows rather than clobbering status on every save.
                    return false;
                }
                let scan_changed = self.ingest_project_check(Some(&done.cwd), &text);
                let panel_changed = self.rebuild_problems();
                self.refresh_problems_badge();
                if !announce {
                    return scan_changed || panel_changed;
                }
                let n = self.project_check_count();
                if n == 0 && !out.status.success() {
                    // The first NON-BLANK line, from either stream. Which
                    // stream carries the reason is not predictable: npx
                    // reports a missing compiler on STDOUT (with an empty
                    // stderr and a leading blank line), while tsc's own
                    // global errors also go to stdout and a missing binary
                    // goes to stderr. Taking `.next()` showed the blank line
                    // and reported a failure with no reason at all.
                    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
                    let why = Self::first_meaningful_line(&stderr)
                        .or_else(|| Self::first_meaningful_line(&text))
                        .unwrap_or_else(|| String::from("no output"));
                    self.status = format!("The project checker failed: {why}");
                } else {
                    self.status = match n {
                        0 => String::from("Whole-project check: no problems"),
                        1 => String::from("Whole-project check: 1 problem"),
                        n => format!("Whole-project check: {n} problems"),
                    };
                }
                true
            }
        }
    }

    /// How long automatic whole-project checks wait after workspace open or a
    /// qualifying save before spawning `tsc` (#1105).
    pub(super) const PROJECT_CHECK_AUTO_DEBOUNCE: std::time::Duration =
        std::time::Duration::from_secs(1);

    /// Whether saving `path` under `root` can affect a TypeScript whole-project
    /// check (#1105): `.ts`/`.tsx`/`.mts`/`.cts`/`.js`/`.jsx`/`.mjs`/`.cjs`/
    /// `.json` files inside the workspace root, skipping `node_modules`/`.git`.
    pub(crate) fn is_project_check_trigger_file(root: &Path, path: &Path) -> bool {
        let rel = match path.strip_prefix(root) {
            Ok(r) => r.to_path_buf(),
            Err(_) => {
                let (Ok(c_root), Ok(c_path)) =
                    (std::fs::canonicalize(root), std::fs::canonicalize(path))
                else {
                    return false;
                };
                match c_path.strip_prefix(&c_root) {
                    Ok(r) => r.to_path_buf(),
                    Err(_) => return false,
                }
            }
        };
        if rel
            .components()
            .any(|c| matches!(c.as_os_str().to_str(), Some("node_modules" | ".git")))
        {
            return false;
        }
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            return false;
        };
        matches!(
            ext.to_ascii_lowercase().as_str(),
            "ts" | "tsx" | "mts" | "cts" | "js" | "jsx" | "mjs" | "cjs" | "json"
        )
    }

    /// When the workspace's first automatic whole-project check is due:
    /// a debounce from now unless auto-run is off for `scope` (#1105).
    ///
    /// Nothing is read here: whether the workspace has a `tsconfig.json` is
    /// found out on the check's own thread once it is due, so neither the
    /// first frame (this runs in [`App::new`]) nor a workspace switch waits
    /// on the disk.
    pub(super) fn startup_project_check_due(scope: &str) -> Option<std::time::Instant> {
        (Self::project_scope_mode(scope) != "off")
            .then(|| std::time::Instant::now() + Self::PROJECT_CHECK_AUTO_DEBOUNCE)
    }

    /// Arm the initial debounced whole-project check for the current workspace
    /// when auto-run is allowed (#1105).
    pub(super) fn arm_startup_project_check(&mut self) {
        self.project_check_auto_due = Self::startup_project_check_due(&self.problems_project_scope);
    }

    /// Schedule a debounced automatic whole-project check after `path` was
    /// saved (#1105). Saves while a run is already in flight keep the deadline
    /// armed so they coalesce into one follow-up run once it settles.
    pub(super) fn note_saved_file_for_project_check(&mut self, path: &Path) {
        let mode = Self::project_scope_mode(&self.problems_project_scope);
        if mode == "off" || (self.project_check_auto_too_large && mode == "auto") {
            return;
        }
        // Whether the workspace has a tsconfig.json is the check's own
        // thread's question, not the save's.
        if Self::is_project_check_trigger_file(self.workspace_root(), path) {
            self.project_check_auto_due =
                Some(std::time::Instant::now() + Self::PROJECT_CHECK_AUTO_DEBOUNCE);
        }
    }

    /// Fire a due automatic whole-project check (#1105). If a check is still
    /// running, leaves the deadline armed so the coalesced follow-up starts as
    /// soon as the in-flight check finishes.
    pub(super) fn tick_auto_project_check(&mut self) -> bool {
        self.tick_auto_project_check_at(std::time::Instant::now())
    }

    pub(super) fn tick_auto_project_check_at(&mut self, now: std::time::Instant) -> bool {
        let Some(due) = self.project_check_auto_due else {
            return false;
        };
        let mode = Self::project_scope_mode(&self.problems_project_scope);
        if mode == "off" || (self.project_check_auto_too_large && mode == "auto") {
            self.project_check_auto_due = None;
            return false;
        }
        if self.project_check.is_some() || now < due {
            return false;
        }
        self.project_check_auto_due = None;
        self.start_project_check(true)
    }

    /// Start a whole-project check, either explicitly asked for by the user
    /// (`auto == false`) or scheduled automatically on startup / save
    /// (`auto == true`) (#256, #1105). Returns true when UI state changed.
    pub(super) fn start_project_check(&mut self, auto: bool) -> bool {
        if auto {
            // Unasked: what there is to check is worked out on the check's
            // own thread, so firing one reads nothing on this one.
            if self.project_check.is_some() {
                return false;
            }
            return self.spawn_project_check(None, true);
        }
        let root = self.workspace_root().to_path_buf();
        match Self::project_check_command(&root) {
            None => {
                self.status = String::from(
                    "No whole-project checker for this workspace (expected tsconfig.json)",
                );
                true
            }
            Some(ProjectCheck::Empty) => {
                self.status = String::from("Whole-project check: tsconfig.json includes no files");
                true
            }
            Some(_) if self.project_check.is_some() => {
                // Promote an in-flight background auto-run so its verdict
                // appears on the status line once it lands; one that declines
                // starts this asked-for check then (`drain_project_check`).
                self.project_check_announce = true;
                self.status = String::from("A whole-project check is already running");
                true
            }
            Some(ProjectCheck::Run(runs)) => {
                // An explicit run supersedes any pending debounced auto-run
                // armed before this point; later saves re-arm it.
                self.project_check_auto_due = None;
                self.spawn_project_check(Some(runs), false)
            }
        }
    }

    /// Run the whole-project check `runs` on a thread of its own, or, for an
    /// unasked check (`runs == None`), whatever the workspace's tsconfig.json
    /// asks for, read on that thread (#256, #1105).
    fn spawn_project_check(
        &mut self,
        runs: Option<Vec<(std::ffi::OsString, Vec<String>)>>,
        auto: bool,
    ) -> bool {
        // Off the main loop: tsc on a large project takes tens of seconds, and
        // running it inline froze input and redraw for the duration - the
        // "Checking..." status below never even painted.
        let root_for_thread = self.workspace_root().to_path_buf();
        let mode = self.problems_project_scope.clone();
        let hint_tx = self.project_hint_tx.clone();
        // NOT set here: this fires for every explicit check, so a run under
        // `on`, `off`, or an under-cap `auto` would consume the one-shot and a
        // later oversized `auto` run would stay silent forever. The flag is
        // set where the hint is RECEIVED, which is the only point that knows
        // one was warranted.
        let hinted = self.project_check_hinted;
        let limit = self.project_check_auto_limit;
        // Stoppable: one let go of (a workspace switch, #2903) kills its
        // checker instead of compiling the old project to the end beside the
        // new one's.
        let job = crate::jobs::Job::spawn_stoppable(
            "check-project",
            crate::jobs::Start::Now,
            move |unwanted| {
                let done = |outcome| ProjectCheckDone {
                    cwd: root_for_thread.clone(),
                    outcome,
                };
                let runs = match runs {
                    Some(runs) => runs,
                    None => match Self::project_check_command(&root_for_thread) {
                        Some(ProjectCheck::Run(runs)) => runs,
                        _ => return done(ProjectCheckOutcome::NothingToCheck),
                    },
                };
                // The cap's one-time hint (#256 criterion 5). Computed HERE,
                // on the thread already spawned for the check, because it is a
                // whole-workspace walk - never on the UI thread. An explicit
                // run still proceeds; an unasked `auto` run declines without
                // invoking `tsc` (#1105).
                let auto_allowed = Self::project_check_auto_enabled(&root_for_thread, &mode, limit);
                let hint = !hinted && !auto_allowed && Self::project_scope_mode(&mode) == "auto";
                if hint {
                    let _ = hint_tx.send(());
                }
                if auto && !auto_allowed {
                    return done(ProjectCheckOutcome::Declined { hinted: hint });
                }
                let stopped = || {
                    ProjectCheckOutcome::Ran(Err(std::io::Error::new(
                        std::io::ErrorKind::Interrupted,
                        "the whole-project check was stopped",
                    )))
                };
                if unwanted.load(std::sync::atomic::Ordering::Relaxed) {
                    return done(stopped());
                }
                // Both streams kept, never inherited: the checker must not
                // reach croft's TTY, or its diagnostics spray over the UI. One
                // run per referenced project, merged: both streams
                // concatenated, and the last failing status kept, so one
                // failing project fails the sweep.
                let mut merged: Option<std::io::Result<std::process::Output>> = None;
                // tsc (or npx) is a Node program: under the node croft found
                // off its PATH (#2809).
                let node = crate::node::dir();
                for (program, args) in runs {
                    let mut cmd = std::process::Command::new(&program);
                    cmd.args(&args).current_dir(&root_for_thread);
                    crate::node::put(&mut cmd, node.as_deref());
                    let Some(out) = Self::run_project_checker(&mut cmd, unwanted) else {
                        // Let go of: nobody reads the result.
                        return done(stopped());
                    };
                    merged = Some(match (merged, out) {
                        (Some(Ok(mut acc)), Ok(o)) => {
                            acc.stdout.extend(o.stdout);
                            acc.stderr.extend(o.stderr);
                            if !o.status.success() {
                                acc.status = o.status;
                            }
                            Ok(acc)
                        }
                        (Some(Err(e)), _) | (_, Err(e)) => Err(e),
                        (None, Ok(o)) => Ok(o),
                    });
                    if matches!(merged, Some(Err(_))) {
                        break;
                    }
                }
                // `runs` is never empty, so `merged` is always set.
                done(ProjectCheckOutcome::Ran(merged.unwrap_or_else(|| {
                    Err(std::io::Error::other("no checker to run"))
                })))
            },
        );
        match job {
            Ok(job) => {
                self.project_check = Some(job);
                self.project_check_announce = !auto;
                if !auto {
                    self.status = String::from("Checking the whole project...");
                }
                !auto
            }
            Err(e) => {
                if !auto {
                    self.status = format!("Could not start the project check: {e}");
                }
                !auto
            }
        }
    }

    /// Queue a finished check as the REAL job WITHOUT draining (#256).
    ///
    /// Test-only. The sibling helper drains immediately, which is right for
    /// testing the reporting logic but wrong for the same-tick race: the
    /// hint is applied by `sync_explorer_panels`, so the test must let that
    /// function do the draining.
    #[cfg(all(test, unix))]
    pub(crate) fn queue_project_check_result_for_test(
        &mut self,
        cwd: &Path,
        stdout: &str,
        stderr: &str,
        success: bool,
    ) {
        use std::os::unix::process::ExitStatusExt;
        let out = std::process::Output {
            status: std::process::ExitStatus::from_raw(if success { 0 } else { 256 }),
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.as_bytes().to_vec(),
        };
        self.project_check_announce = true;
        self.project_check = Some(crate::jobs::Job::finished(ProjectCheckDone {
            cwd: cwd.to_path_buf(),
            outcome: ProjectCheckOutcome::Ran(Ok(out)),
        }));
    }

    /// Whether the session's one-shot size hint has been spent (#256).
    /// Test-only reader; the field is private.
    #[cfg(all(test, unix))]
    pub(crate) fn project_check_hinted_for_test(&self) -> bool {
        self.project_check_hinted
    }

    /// Queue a size hint on the REAL channel (#256). Test-only.
    ///
    /// Does not drain: the point is to have it in flight when the result
    /// arrives, which is the race that erased it.
    #[cfg(all(test, unix))]
    pub(crate) fn send_project_hint_for_test(&mut self) {
        let _ = self.project_hint_tx.send(());
    }

    /// Hand a finished check to the REAL job slot and drain it (#256).
    ///
    /// Test-only, and deliberately not a shortcut: it fills `project_check`
    /// and calls `drain_project_check`, so the reporting logic under test is
    /// the shipped one. A helper that set the status
    /// itself would pass while the drain was broken.
    /// Unix-only: `ExitStatusExt::from_raw` has a different meaning on
    /// Windows, and an ungated spawning helper breaks that target's test
    /// build without failing anything here or in CI.
    #[cfg(all(test, unix))]
    pub(crate) fn finish_project_check_for_test(
        &mut self,
        cwd: &Path,
        stdout: &str,
        stderr: &str,
        success: bool,
    ) {
        use std::os::unix::process::ExitStatusExt;
        let out = std::process::Output {
            status: std::process::ExitStatus::from_raw(if success { 0 } else { 256 }),
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.as_bytes().to_vec(),
        };
        self.project_check_announce = true;
        self.project_check = Some(crate::jobs::Job::finished(ProjectCheckDone {
            cwd: cwd.to_path_buf(),
            outcome: ProjectCheckOutcome::Ran(Ok(out)),
        }));
        self.drain_project_check();
    }

    /// Scan a whole-project checker's output into PROBLEMS (#256).
    ///
    /// Routed through `apply_build_scan` rather than a parallel path, so the
    /// sweep inherits the matcher table (tsc's two output shapes are already
    /// handled), the relative-path resolution, and the replace-wholesale
    /// semantics a re-run needs. `cwd` is where the checker ran, which is
    /// what its relative paths are against; `None` means the workspace root.
    pub(crate) fn ingest_project_check(&mut self, cwd: Option<&Path>, output: &str) -> bool {
        let root = self.workspace_root().to_path_buf();
        let cwd = cwd.unwrap_or(&root).to_path_buf();
        // Count what THIS scan produced, before it is merged into a store
        // shared with every other producer.
        self.project_check_rows = self.matchers.scan_batch(output, "tsc").len();
        self.apply_build_scan(Self::PROJECT_CHECK_ID, Some(&cwd), "tsc", output)
    }

    /// How many files put a root out of the sweep's automatic reach (#256).
    ///
    /// VS Code's own workspace-diagnostics guidance draws the line around
    /// the size where a project-wide compile stops being a background cost
    /// and starts being the foreground one. The exact number matters less
    /// than having one: the setting overrides it either way.
    pub(super) const PROJECT_CHECK_AUTO_MAX_FILES: usize = 100_000;

    /// The longest a whole-project checker may run: longer than any check
    /// croft has been asked to wait for, so only a checker that hangs is
    /// stopped by it, instead of holding the one check slot for good.
    const PROJECT_CHECK_LIMIT: std::time::Duration = std::time::Duration::from_secs(30 * 60);

    /// The most of each output stream a whole-project checker may write: a
    /// checker past it is stopped and the check refused, never read in part.
    const PROJECT_CHECK_OUTPUT_CAP: usize = 64 << 20;

    /// Run one whole-project checker, in a session of its own so a stop
    /// takes what it started (npx's node, tsc's workers) with it. `None` once
    /// `unwanted` is set: the check was let go of, and its checker killed
    /// (#2903).
    pub(super) fn run_project_checker(
        cmd: &mut std::process::Command,
        unwanted: &std::sync::atomic::AtomicBool,
    ) -> Option<std::io::Result<std::process::Output>> {
        use crate::proc::{Apart, Bounded, Keep, RunError};
        let ran = Bounded {
            stdout: Keep::All {
                cap: Self::PROJECT_CHECK_OUTPUT_CAP,
            },
            stderr: Keep::All {
                cap: Self::PROJECT_CHECK_OUTPUT_CAP,
            },
            apart: Apart::Session,
            limit: Self::PROJECT_CHECK_LIMIT,
            retry_busy: false,
        }
        .run_unless(cmd, unwanted)?;
        Some(match ran {
            Ok(ran) => Ok(std::process::Output {
                status: ran.status,
                stdout: ran.stdout.into_bytes(),
                stderr: ran.stderr.into_bytes(),
            }),
            Err(RunError::Spawn(e) | RunError::Wait(e) | RunError::Pipe(e)) => Err(e),
            Err(RunError::TimedOut) => Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!(
                    "it ran longer than {} minutes and was stopped",
                    Self::PROJECT_CHECK_LIMIT.as_secs() / 60
                ),
            )),
            Err(RunError::TooLong { cap, .. }) => Err(std::io::Error::other(format!(
                "its output passed {} MiB",
                cap >> 20
            ))),
        })
    }

    /// Whether `root` holds more than `limit` files worth counting (#256).
    ///
    /// Stops at `limit + 1` rather than completing the walk. Counting a
    /// giant tree to decide not to walk a giant tree would cost exactly what
    /// the cap exists to avoid, and the question is a threshold one - the
    /// total is never used.
    ///
    /// Ignored and vendored directories do not count: `node_modules` alone
    /// puts most JS projects over any sensible cap, and disabling the sweep
    /// for JS projects would disable it for the projects it is FOR.
    pub(crate) fn workspace_exceeds(root: &Path, limit: usize) -> bool {
        let mut seen = 0usize;
        for entry in ignore::WalkBuilder::new(root)
            .git_ignore(true)
            .require_git(false)
            .hidden(false)
            .filter_entry(|e| {
                e.depth() == 0
                    || !e.file_type().is_some_and(|t| t.is_dir())
                    || !crate::file_index::is_noise_dir(e.file_name())
            })
            .build()
        {
            let Ok(entry) = entry else { continue };
            if entry.file_type().is_some_and(|t| t.is_file()) {
                seen += 1;
                if seen > limit {
                    return true;
                }
            }
        }
        false
    }

    /// Whether the sweep may run WITHOUT the user asking, for `mode` (#256).
    ///
    /// Only an explicit setting may start a workspace's compiler in
    /// the background. The file-count cap applies in `auto` mode.
    pub(crate) fn project_check_auto_enabled(root: &Path, mode: &str, limit: usize) -> bool {
        match Self::project_scope_mode(mode) {
            "on" => true,
            "off" => false,
            _ => !Self::workspace_exceeds(root, limit),
        }
    }

    /// Normalise a `problems_project_scope` value (#256).
    ///
    /// The compiler may be supplied by the workspace. Missing or
    /// unrecognised settings leave automatic execution disabled.
    pub(crate) fn project_scope_mode(raw: &str) -> &'static str {
        match raw.trim().to_ascii_lowercase().as_str() {
            "on" | "always" => "on",
            "auto" => "auto",
            _ => "off",
        }
    }

    /// The whole-project check command for this workspace (#256).
    ///
    /// `tsc --noEmit` when a `tsconfig.json` sits at the root, which is the
    /// path VS Code users already take: vtsls exposes project-wide checking
    /// poorly over LSP, so the pragmatic route is the compiler itself. `None`
    /// when nothing is recognised - the command then says so rather than
    /// running a guess.
    ///
    /// The PROJECT's compiler first, `npx --no-install` second. Bare `npx
    /// tsc` on a project without TypeScript installed does not fail: it
    /// fetches `tsc` from the registry, which is an unrelated Unix
    /// terminal-control tool, and runs THAT against the user's source. The
    /// `--no-install` flag turns a missing compiler into an error, which is
    /// the honest outcome.
    ///
    /// A solution-style root tsconfig (`"files": []` plus `references`, the
    /// layout Vite's TypeScript templates and most monorepos use) compiles
    /// nothing on its own: plain `tsc --noEmit` exits 0 having checked no
    /// file, which read as a clean project (#1291). Each referenced project
    /// is checked instead, `tsc -p <ref> --noEmit`, which writes nothing (no
    /// `.tsbuildinfo`, unlike `tsc -b`); nested solution configs are followed
    /// to their leaves, and a root that also owns files is checked too. A
    /// root that names no files and no references is `ProjectCheck::Empty`,
    /// never run and never "clean". Because nothing is emitted, a project
    /// importing another referenced project whose declarations were never
    /// built gets tsc's TS6305 error: reported as a problem, not hidden.
    pub(super) fn project_check_command(root: &Path) -> Option<ProjectCheck> {
        let text = std::fs::read_to_string(root.join("tsconfig.json")).ok()?;
        let mut runs: Vec<Vec<String>> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let root_config = root.join("tsconfig.json");
        seen.insert(std::fs::canonicalize(&root_config).unwrap_or(root_config));
        Self::collect_tsc_runs(root, None, &text, &mut seen, &mut runs);
        if runs.is_empty() {
            return Some(ProjectCheck::Empty);
        }
        let local = root.join("node_modules").join(".bin").join("tsc");
        let (program, prefix): (std::ffi::OsString, &[&str]) =
            if crate::proc::find::runnable(&local) {
                (local.into_os_string(), &[])
            } else {
                (std::ffi::OsString::from("npx"), &["--no-install", "tsc"])
            };
        Some(ProjectCheck::Run(
            runs.into_iter()
                .map(|args| {
                    let mut all: Vec<String> = prefix.iter().map(|a| a.to_string()).collect();
                    all.extend(args);
                    (program.clone(), all)
                })
                .collect(),
        ))
    }

    /// The `tsc` runs that check the tsconfig at `rel` (`None` = the root
    /// `tsconfig.json`), whose contents are `text` (#1291).
    ///
    /// A config that owns files gets its own `--noEmit` run, even when it
    /// also has `references`: tsc does not check references during a plain
    /// project check, and skipping the root would hide its own files'
    /// errors. Each reference is then followed, so a referenced
    /// solution-style config is checked through its leaves rather than run
    /// on its own and compiling nothing. A reference that can't be read
    /// is still run, so tsc reports it. `seen` stops a reference cycle.
    pub(super) fn collect_tsc_runs(
        root: &Path,
        rel: Option<&str>,
        text: &str,
        seen: &mut std::collections::HashSet<PathBuf>,
        runs: &mut Vec<Vec<String>>,
    ) {
        let config: serde_json::Value =
            serde_json::from_str(&crate::jsonc::strip_jsonc(text)).unwrap_or_default();
        let names_no_files = config
            .get("files")
            .and_then(|f| f.as_array())
            .is_some_and(|f| f.is_empty())
            && config.get("include").is_none()
            // An `extends` base may supply the files.
            && config.get("extends").is_none();
        if !names_no_files {
            runs.push(match rel {
                None => vec![String::from("--noEmit")],
                Some(rel) => vec![
                    String::from("-p"),
                    rel.to_string(),
                    String::from("--noEmit"),
                ],
            });
        }
        // References resolve against the directory of the config naming them.
        let base = rel.map(|rel| {
            let p = Path::new(rel);
            if root.join(p).is_dir() {
                p.to_path_buf()
            } else {
                p.parent().map(Path::to_path_buf).unwrap_or_default()
            }
        });
        let references = config
            .get("references")
            .and_then(|r| r.as_array())
            .into_iter()
            .flatten()
            .filter_map(|r| r.get("path")?.as_str());
        for reference in references {
            let child = match &base {
                None => reference.to_string(),
                Some(base) => base.join(reference).to_string_lossy().into_owned(),
            };
            let on_disk = root.join(&child);
            let file = if on_disk.is_dir() {
                on_disk.join("tsconfig.json")
            } else {
                on_disk
            };
            let key = std::fs::canonicalize(&file).unwrap_or(file.clone());
            if !seen.insert(key) {
                continue;
            }
            match std::fs::read_to_string(&file) {
                Ok(text) => Self::collect_tsc_runs(root, Some(&child), &text, seen, runs),
                Err(_) => runs.push(vec![String::from("-p"), child, String::from("--noEmit")]),
            }
        }
    }

    /// How many rows the last project check contributed (#256).
    ///
    /// NOT `problems.total_count()`: that is the panel's projection, which
    /// mixes in every language server's diagnostics and every pane's build
    /// output, and which the Open Files scope filters down - so under that
    /// scope a sweep whose findings are all in unopened files would report
    /// "no problems", defeating the feature. Count this producer's own
    /// contribution instead.
    ///
    /// Recorded at install time rather than summed from the store: a file's
    /// entry in `build_diagnostics` holds EVERY producer's items for that
    /// file, so summing it double-counts a file the sweep and a pane both
    /// report. Filtering on the item's `source` would not help either: a
    /// pane running tsc produces the same source string as this sweep.
    /// (The rows do carry an owner since #532, so an owner-filtered count
    /// would work - but this field is already exact and cheaper.)
    pub(super) fn project_check_count(&self) -> usize {
        self.project_check_rows
    }

    /// Scan one finished command's output through the build matchers and
    /// install the results (#119). The pane's PREVIOUS contribution is
    /// replaced wholesale — a rebuild that fixed everything clears its old
    /// entries because the fresh scan is empty. Relative tool paths resolve
    /// against the command's cwd (falling back to the workspace root);
    /// resolution is lexical, no filesystem probe, so a path the tool
    /// printed oddly still gets a row even if navigation later misses. The
    /// exception is the loose go and lint rows (#1594), kept only for a
    /// file that exists, so other `name:1:2: text` output is not a problem.
    pub(crate) fn apply_build_scan(
        &mut self,
        pane: u64,
        cwd: Option<&Path>,
        cmd: &str,
        output: &str,
    ) -> bool {
        // A watch matcher already published this pane's batch mid-run: the
        // watcher's exit must not overwrite the last cycle with a rescan of
        // its whole history. One skip only — the pane's next command scans.
        if self.watch_published_panes.remove(&pane) {
            return false;
        }
        // A task-declared problemMatcher is exclusive for its pane (VS Code's
        // model), and the whole-project checker owns its own synthetic pane;
        // both replace their pane's batch wholesale.
        if self.task_matcher_by_pane.contains_key(&pane) || pane == Self::PROJECT_CHECK_ID {
            let batch = match self.task_matcher_by_pane.get(&pane) {
                Some(m) => m.scan(output),
                None => crate::problem_matchers::ScannedBatch::resolved(
                    self.matchers.scan_batch(output, cmd),
                ),
            };
            let tabstop = crate::build_matchers::tabstop_from_command(cmd);
            return self.install_scanned_diags(pane, cwd, batch, tabstop);
        }

        // Interactive terminal pane (#948): scan with user + built-in
        // matchers, and clear only sources that this command produced fresh
        // diagnostics for or actually claims (via `applies_to`, built-in tool
        // family, or rerunning the same producer command). Unrelated commands
        // (`ls`, `git status`, `cd`) leave existing PROBLEMS intact.
        let diags = self.matchers.scan_batch(output, cmd);
        let tabstop = crate::build_matchers::tabstop_from_command(cmd);
        let cleared_sources = self.build_sources_cleared_by_command(pane, cmd, &diags);
        self.install_build_diags_scoped(pane, cwd, diags, tabstop, Some((cmd, &cleared_sources)))
    }

    /// Which diagnostic sources currently owned by `pane` a finished command
    /// `cmd` is allowed to replace or clear (#948).
    fn build_sources_cleared_by_command(
        &self,
        pane: u64,
        cmd: &str,
        new_diags: &[crate::build_matchers::BuildDiag],
    ) -> std::collections::HashSet<String> {
        use crate::build_matchers::{builtin_source_claims_command, same_producer_command};
        let mut cleared = std::collections::HashSet::new();
        for d in new_diags {
            cleared.insert(d.source.clone());
        }
        let Some(producers) = self.build_diag_producers_by_pane.get(&pane) else {
            return cleared;
        };
        // The user matchers whose `applies_to` glob claims `cmd`: it runs
        // their tool.
        let claiming: Vec<_> = self
            .matchers
            .matchers
            .iter()
            .filter(|m| m.scoped() && m.applies_to_command(cmd))
            .collect();
        for (source, producer) in producers {
            if cleared.contains(source) {
                continue;
            }
            if producer.user_matcher {
                // A user matcher's rows go when it runs again: a scoped one
                // when its glob claims `cmd`, one that scans every command
                // when `cmd` reruns what produced them.
                let scoped: Vec<_> = self
                    .matchers
                    .matchers
                    .iter()
                    .filter(|m| m.name == *source && m.scoped())
                    .collect();
                let reran = if scoped.is_empty() {
                    same_producer_command(cmd, &producer.command)
                } else {
                    scoped.iter().any(|m| m.applies_to_command(cmd))
                };
                if reran {
                    cleared.insert(source.clone());
                }
                continue;
            }
            // A built-in source. A command a scoped user matcher claims runs
            // that matcher's tool, which leaves the built-in rows of another
            // command alone (`python3 mylint.py` keeps `python3 app.py`'s
            // traceback) unless it is that command again. Within the glob's
            // own scope it reruns the producer as usual: under `cargo *`,
            // `cargo check` clears what `cargo build` reported.
            if !claiming.is_empty()
                && !claiming
                    .iter()
                    .any(|m| m.applies_to_command(&producer.command))
            {
                if crate::build_matchers::same_command_line(cmd, &producer.command) {
                    cleared.insert(source.clone());
                }
                continue;
            }
            if builtin_source_claims_command(source, cmd)
                || same_producer_command(cmd, &producer.command)
            {
                cleared.insert(source.clone());
            }
        }
        cleared
    }

    /// Install a scanned batch as pane `pane`'s PROBLEMS contribution, as
    /// [`Self::install_build_diags`] does. A batch whose task `fileLocation`
    /// reads the disk to resolve its paths (a `search`, a probing
    /// `autoDetect`, a `..` to work out; #1065) resolves on a worker
    /// instead, never on the UI loop, and is installed by
    /// [`Self::drain_resolved_problems`] when it comes back, unless the pane
    /// installed something newer meanwhile.
    /// Returns whether PROBLEMS changed now.
    pub(super) fn install_scanned_diags(
        &mut self,
        pane: u64,
        cwd: Option<&Path>,
        batch: crate::problem_matchers::ScannedBatch,
        tabstop: usize,
    ) -> bool {
        if !batch.reads_disk() {
            return self.install_build_diags(pane, cwd, batch.resolve(), tabstop);
        }
        self.problem_paths_ticket += 1;
        let job = ProblemPathsJob {
            pane,
            ticket: self.problem_paths_ticket,
            cwd: cwd.map(Path::to_path_buf),
            batch,
            tabstop,
        };
        let jobs = match &self.problem_paths_jobs {
            Some(jobs) => jobs.clone(),
            None => {
                let (jobs, queue) = std::sync::mpsc::channel();
                let done = self.problem_paths.0.clone();
                if let Err(e) = std::thread::Builder::new()
                    .name(String::from("problem-paths"))
                    .spawn(move || resolve_problem_paths(&queue, &done))
                {
                    self.status = format!("Problem paths not resolved: {e}");
                    return false;
                }
                self.problem_paths_jobs = Some(jobs.clone());
                jobs
            }
        };
        self.problem_paths_pending.insert(pane, job.ticket);
        if jobs.send(job).is_err() {
            self.problem_paths_jobs = None;
            self.problem_paths_pending.remove(&pane);
        }
        false
    }

    /// Install the batches the problem-paths worker has resolved (#1065),
    /// each only while it is still its pane's newest. Returns whether
    /// PROBLEMS changed.
    pub(super) fn drain_resolved_problems(&mut self) -> bool {
        let done: Vec<ResolvedProblems> = self.problem_paths.1.try_iter().collect();
        let mut changed = false;
        for r in done {
            if self.problem_paths_pending.get(&r.pane) == Some(&r.ticket) {
                changed |= self.install_build_diags(r.pane, r.cwd.as_deref(), r.diags, r.tabstop);
            }
        }
        changed
    }

    /// Install `diags` as pane `pane`'s PROBLEMS contribution (#119/#252).
    /// The gcc/clang columns are converted here (`build_column_unit`, with
    /// `tabstop` for a tab), so a watch task's batches get the same
    /// conversion as a finished command's scan, and each row gets it once.
    /// A batch for the pane still resolving its paths is stale from here on.
    pub(super) fn install_build_diags(
        &mut self,
        pane: u64,
        cwd: Option<&Path>,
        diags: Vec<crate::build_matchers::BuildDiag>,
        tabstop: usize,
    ) -> bool {
        self.install_build_diags_scoped(pane, cwd, diags, tabstop, None)
    }

    /// Core installer for [`Self::install_build_diags`] and
    /// [`Self::apply_build_scan`]. When `scoped` is `None`, replaces every row
    /// owned by `pane` (watch batches, exclusive task matchers, whole-project
    /// checks). When `scoped` is `Some((cmd, cleared_sources))`, clears only
    /// `pane`'s rows whose `source` is in `cleared_sources` and preserves
    /// rows from unrelated producers (#948).
    fn install_build_diags_scoped(
        &mut self,
        pane: u64,
        cwd: Option<&Path>,
        mut diags: Vec<crate::build_matchers::BuildDiag>,
        tabstop: usize,
        scoped: Option<(&str, &std::collections::HashSet<String>)>,
    ) -> bool {
        self.problem_paths_pending.remove(&pane);
        crate::build_matchers::convert_columns(
            &mut diags,
            cwd.unwrap_or(self.workspace_root()),
            self.build_column_unit,
            tabstop,
        );
        let had_old = self
            .build_diag_files_by_pane
            .get(&pane)
            .is_some_and(|v| !v.is_empty());
        if let Some((_, cleared)) = scoped {
            if diags.is_empty() && cleared.is_empty() {
                return false;
            }
        } else if diags.is_empty() && !had_old {
            return false;
        }
        let mut remaining_files = Vec::new();
        let mut removed_any = false;
        if let Some(files) = self.build_diag_files_by_pane.remove(&pane) {
            for f in files {
                // Filter, never remove: another producer may hold rows on
                // this same file, and dropping the entry took them too
                // (#532). The entry goes only once nothing is left in it.
                let mut pane_still_present = false;
                if let Some(rows) = self.build_diagnostics.get_mut(&f) {
                    let before = rows.len();
                    rows.retain(|(owner, item)| {
                        if *owner != pane {
                            return true;
                        }
                        let drop_row = match scoped {
                            None => true,
                            Some((_, cleared)) => cleared.contains(&item.source),
                        };
                        if !drop_row {
                            pane_still_present = true;
                        }
                        !drop_row
                    });
                    if rows.len() != before {
                        removed_any = true;
                    }
                    if rows.is_empty() {
                        self.build_diagnostics.remove(&f);
                    }
                }
                if pane_still_present {
                    remaining_files.push(f);
                }
            }
        }
        match scoped {
            None => {
                self.build_diag_producers_by_pane.remove(&pane);
            }
            Some((_, cleared)) => {
                if let Some(producers) = self.build_diag_producers_by_pane.get_mut(&pane) {
                    producers.retain(|src, _| !cleared.contains(src));
                    if producers.is_empty() {
                        self.build_diag_producers_by_pane.remove(&pane);
                    }
                }
            }
        }
        let base = cwd.unwrap_or(self.workspace_root()).to_path_buf();
        let producer_cmd = scoped.map(|(cmd, _)| cmd).unwrap_or("");
        let mut touched = remaining_files;
        let mut added_any = false;
        for d in diags {
            let path = {
                let p = Path::new(&d.file);
                if p.is_absolute() {
                    p.to_path_buf()
                } else {
                    base.join(p)
                }
            };
            if d.needs_file && !path.is_file() {
                continue;
            }
            added_any = true;
            // Whose rows these are: a user matcher may share a built-in's
            // name (`go`), and each is rerun by different commands.
            let user_matcher = scoped.is_some()
                && self
                    .matchers
                    .matchers
                    .iter()
                    .any(|m| m.name == d.source && m.scans(producer_cmd));
            self.build_diag_producers_by_pane
                .entry(pane)
                .or_default()
                .insert(
                    d.source.clone(),
                    BuildProducer {
                        command: producer_cmd.to_string(),
                        user_matcher,
                    },
                );
            let entry = self.build_diagnostics.entry(path.clone()).or_default();
            // Unconditionally: recording only when the entry was empty meant
            // the SECOND producer to reach a file never listed it, so its
            // next run had nothing to clear (#532). `touched` is this
            // producer's own file list, not a set of first-touchers.
            if !touched.contains(&path) {
                touched.push(path);
            }
            entry.push((
                pane,
                crate::widgets::problems::ProblemItem {
                    line: d.line,
                    col: d.col,
                    // Build tools report characters (rustc counts code
                    // points), not the UTF-16 units an LSP position carries.
                    col_utf16: false,
                    severity: d.severity,
                    message: d.message,
                    source: d.source.to_string(),
                    code: None,
                    related: Vec::new(),
                },
            ));
        }
        if !touched.is_empty() {
            self.build_diag_files_by_pane.insert(pane, touched);
        }
        if !removed_any && !added_any {
            return false;
        }
        self.rebuild_problems();
        true
    }

    /// Re-read matchers.json (user + workspace) after a save, surfacing
    /// compile warnings once in OUTPUT · Matchers (#252).
    pub(super) fn reload_matchers(&mut self) {
        // Same isolation guard as App::new: the developer's real
        // matchers.json must never steer app tests — a test that saves a
        // path equal to the real matchers_path() would otherwise reload
        // the runner's actual config here.
        let set = if cfg!(test) {
            crate::problem_matchers::MatcherSet::default()
        } else {
            crate::problem_matchers::MatcherSet::load(
                &crate::problem_matchers::matchers_path(),
                Some(&crate::problem_matchers::workspace_matchers_path(
                    self.workspace_root(),
                )),
            )
        };
        for w in &set.warnings {
            crate::output::push("Matchers", crate::output::OutputLevel::Warn, w);
        }
        let warned = set.warnings.len();
        self.watch_set = std::sync::Arc::new(set.watch_set());
        self.matchers = std::sync::Arc::new(set);
        self.status = if warned == 0 {
            format!(
                "Problem matchers reloaded ({} active)",
                self.matchers.matchers.len()
            )
        } else {
            format!(
                "Problem matchers reloaded ({} active, {warned} warning{} — see OUTPUT · Matchers)",
                self.matchers.matchers.len(),
                if warned == 1 { "" } else { "s" }
            )
        };
    }

    /// A workspace switch's part for PROBLEMS' build side. Build
    /// diagnostics describe the old workspace's files: a re-root that kept
    /// them showed the previous project's errors forever. A whole-project
    /// check still running was asked of the old workspace: it is let go,
    /// which stops its checker, so its rows never land in the new one and a
    /// check of the new one can start at once without the old compile
    /// running beside it (#2903). Both stores PROBLEMS is built from are
    /// empty then (the language servers' rebind emptied theirs), so the
    /// list and its badge follow at once, as after Restart Language
    /// Servers, instead of keeping the old workspace's rows until a new
    /// server reports (#2896).
    pub(super) fn forget_build_problems(&mut self) {
        self.build_diagnostics.clear();
        self.build_diag_files_by_pane.clear();
        self.build_diag_producers_by_pane.clear();
        self.problem_paths_pending.clear();
        self.project_check = None;
        self.project_check_announce = false;
        self.project_check_auto_due = None;
        self.project_check_auto_too_large = false;
        self.project_check_hinted = false;
        self.project_check_rows = 0;
        while self.project_hint_rx.try_recv().is_ok() {}
        self.rebuild_problems();
        self.refresh_problems_badge();
    }

    pub(super) fn clear_build_diagnostics(&mut self) {
        let n: usize = self.build_diagnostics.values().map(Vec::len).sum();
        self.build_diagnostics.clear();
        self.build_diag_files_by_pane.clear();
        self.build_diag_producers_by_pane.clear();
        self.problem_paths_pending.clear();
        self.rebuild_problems();
        self.status = format!(
            "Cleared {n} build diagnostic{}",
            if n == 1 { "" } else { "s" }
        );
    }

    /// Rebuild the PROBLEMS panel's grouped projection from the per-file
    /// diagnostics store. Returns whether the projection changed (so the caller
    /// can fold it into its redraw decision). Files are grouped, ordered by
    /// path; each group's diagnostics are ordered by position.
    pub(super) fn rebuild_problems(&mut self) -> bool {
        use crate::widgets::problems::{ProblemGroup, ProblemItem, ProblemRelated};
        let mut paths: Vec<&PathBuf> = self
            .lsp
            .diagnostics
            .keys()
            .chain(self.build_diagnostics.keys())
            .collect();
        paths.sort();
        paths.dedup();
        // Scope (#256): Open Files keeps only paths with a live buffer, so the
        // panel and the status-bar badge (which counts the same list) agree.
        let scoped = self.problems.scope == crate::widgets::problems::ProblemScope::OpenFiles;
        let open = if scoped {
            self.open_buffer_paths()
        } else {
            std::collections::BTreeSet::new()
        };
        let scoped_out = |p: &PathBuf| scoped && !open.contains(p);
        let mut groups = Vec::new();
        for path in paths {
            if scoped_out(path) {
                continue;
            }
            let mut items: Vec<ProblemItem> = Vec::new();
            if let Some(by_server) = self.lsp.diagnostics.get(path) {
                // Hints (unused names, unreachable code) stay in the editor
                // and its hover, out of the list and its count, as in VS
                // Code (#1522).
                let shown = diagnostics_by_source(by_server)
                    .filter(|(_, d)| d.severity != crate::lsp::manager::DiagnosticSeverity::Hint);
                for (source, d) in shown {
                    let related = d.related().into_iter().map(|r| ProblemRelated {
                        rel_path: r
                            .path
                            .strip_prefix(self.workspace_root())
                            .unwrap_or(&r.path)
                            .to_string_lossy()
                            .into_owned(),
                        path: r.path,
                        line: r.line,
                        col: r.character,
                        message: r.message,
                    });
                    items.push(ProblemItem {
                        line: d.start_line,
                        col: d.start_char,
                        col_utf16: true,
                        severity: d.severity,
                        message: d.message.clone(),
                        source: source.to_string(),
                        code: d.code.clone(),
                        related: related.collect(),
                    });
                }
            }
            if let Some(build) = self.build_diagnostics.get(path) {
                // A task matcher can emit `hint` too; same rule (#1522).
                items.extend(
                    build
                        .iter()
                        .map(|(_, item)| item)
                        .filter(|i| i.severity != crate::lsp::manager::DiagnosticSeverity::Hint)
                        .cloned(),
                );
            }
            if items.is_empty() {
                continue;
            }
            items.sort_by_key(|i| (i.line, i.col));
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let rel_dir = path
                .strip_prefix(self.workspace_root())
                .unwrap_or(path)
                .parent()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            groups.push(ProblemGroup {
                path: path.clone(),
                name,
                rel_dir,
                items,
            });
        }
        self.problems.set_groups(groups)
    }

    /// Drain server-pushed diagnostics into the per-file store, then refresh
    /// the underline overlay on whichever editor group shows an affected (or
    /// just-switched-to) file. Returns true when an overlay changed and the
    /// next frame should redraw.
    pub fn drain_lsp_diagnostics(&mut self) -> bool {
        // Collect first so the immutable borrow of `lsp` ends before the store
        // and the editors are mutated below.
        let mut updates = Vec::new();
        if let Some(lsp) = self.lsp.manager.as_ref() {
            while let Some(u) = lsp.drain_diagnostics() {
                updates.push(u);
            }
        }
        self.apply_diagnostics_updates(updates)
    }

    /// Store a batch of servers' diagnostics and repaint what they touch:
    /// the body of [`Self::drain_lsp_diagnostics`], apart from the drain.
    pub(super) fn apply_diagnostics_updates(
        &mut self,
        updates: Vec<crate::lsp::manager::DiagnosticsUpdate>,
    ) -> bool {
        let mut touched: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
        let mut changed = false;
        for u in updates {
            // While a proposal is being checked (#347), what the servers say
            // about its file is about the proposal, not the buffer.
            if let Some(check) = self.approval_check.as_mut()
                && check.path == u.path
            {
                check
                    .by_server
                    .insert(diagnostics_store_key(&u), u.diagnostics);
                changed = true;
                continue;
            }
            touched.insert(u.path.clone());
            store_diagnostics_update(&mut self.lsp.diagnostics, u);
        }
        // The active editor re-decodes when its file was touched this tick OR
        // when it now shows a file whose stored diagnostics it hasn't applied
        // yet (a tab switch: diagnostics are pushed, never re-requested).
        // Judged in place: a path is copied only for an editor that is due
        // (#2062), so a pass with nothing new copies none.
        let due = |path: &Path, shown: Option<&Path>| shown != Some(path) || touched.contains(path);
        if let Some(path) = self
            .editor
            .path
            .as_deref()
            .filter(|p| due(p, self.editor.diagnostics_path()))
            .map(Path::to_path_buf)
        {
            let merged = self.merged_diagnostics(&path);
            self.editor.apply_diagnostics(path, merged);
            changed = true;
        }
        // Same for every inactive group, computed without overlapping borrows.
        let mut split_targets: Vec<PathBuf> = self
            .editor_layout
            .inactive_groups()
            .filter_map(|s| {
                let p = s.path.as_deref()?;
                due(p, s.diagnostics_path()).then(|| p.to_path_buf())
            })
            .collect();
        split_targets.dedup();
        for path in split_targets {
            let merged = self.merged_diagnostics(&path);
            for group in self.editor_layout.inactive_groups_mut() {
                if group.path.as_deref() == Some(path.as_path()) {
                    group.apply_diagnostics(path.clone(), merged.clone());
                    changed = true;
                }
            }
        }
        // The PROBLEMS panel aggregates every file's diagnostics, including
        // files no editor group has open, so rebuild it whenever any server
        // republished this tick (not only when an editor overlay changed).
        if !touched.is_empty() {
            changed |= self.rebuild_problems();
        }
        changed
    }

    pub(super) fn toggle_terminal(&mut self) {
        self.show_terminal = !self.show_terminal;
        // Hiding the terminal must also clear the maximize flag, otherwise
        // the next time the user reopens the terminal it would still hide
        // the editor — which is surprising because Ctrl+J is the user's
        // mental "show my normal layout again" key.
        if !self.show_terminal {
            self.terminal_maximized = false;
        }
        // If we just hid the terminal while it was focused, fall back to editor.
        if !self.show_terminal && self.focus == Pane::Terminal {
            self.focus_pane(Pane::Editor);
        }
        // If we just showed the terminal, optionally jump focus to it for quick use.
        if self.show_terminal {
            self.focus_pane(Pane::Terminal);
        }
    }

    /// `Ctrl+Shift+J`: flip the maximize-terminal flag. When turning ON,
    /// also ensure the terminal pane is visible and focused so the user
    /// can start typing immediately. When turning OFF, re-arm the welcome
    /// wordmark so it re-paints in the restored editor area.
    pub(super) fn toggle_terminal_maximize(&mut self) {
        self.terminal_maximized = !self.terminal_maximized;
        if self.terminal_maximized {
            if !self.show_terminal {
                self.show_terminal = true;
            }
            self.focus_pane(Pane::Terminal);
            self.overlays.welcome.request_clear_if_displayed();
        } else {
            self.overlays.welcome.mark_dirty();
        }
    }

    /// Paint the bottom panel group's tab strip (PROBLEMS / TERMINAL) across
    /// `strip` (its top row) and record each tab's hit rect. The active tab is
    /// bright/bold; the inactive one is dim, mirroring VS Code's panel tabs. A
    /// non-zero problem count rides the PROBLEMS label as a badge.
    pub(super) fn paint_panel_tabs(&mut self, frame: &mut ratatui::Frame, strip: Rect) {
        use ratatui::widgets::Block;
        // The row's tabs and buttons start the frame with no area (the frame
        // resets `panel_hits` before drawing the panel), and the badge's cell
        // is cleared here before anything can return: a row that is not
        // painted must not keep the last frame's, whose cells now belong to
        // whatever is drawn there (the status bar, in a one-row window).
        self.problems_badge_cell = None;
        // The labels go through `set_stringn`, which indexes the buffer
        // directly, so a strip with no row inside the frame paints nothing.
        let strip = strip.intersection(frame.area());
        if strip.is_empty() {
            return;
        }
        // Croft Loch's title row is a chrome band over the canvas the views
        // paint on, with muted inactive titles.
        let surfaces = self.theme.surfaces();
        let tones = crate::theme::tones(self.theme);
        let strip_bg = surfaces.map_or(self.theme.editor_bg(), |s| s.chrome());
        frame.render_widget(Block::default().style(Style::default().bg(strip_bg)), strip);
        let brand = self.theme.gradient();
        // Croft Loch's three steps: the active title in the strong ink (its
        // accent underline says the rest, so no bold), a hovered one lifted
        // to body text, the others muted.
        let active_fg = match tones {
            Some(t) => t.strong(),
            None if brand => crate::gradient::rgb_color(crate::gradient::PANEL_TITLE_FG),
            None => self.theme.ui(Color::White),
        };
        let active_mods = if tones.is_some() {
            Modifier::empty()
        } else {
            Modifier::BOLD
        };
        let hover_fg = tones.map_or(active_fg, |t| t.text());
        let inactive_fg =
            surfaces.map_or(self.theme.ui(Color::Rgb(0x80, 0x88, 0x98)), |s| s.muted());
        let right = strip.x + strip.width;
        let count = self.problems.total_count();
        let pointer = self.pointer_cell;
        let orange = crate::gradient::rgb_color(crate::gradient::GRAD_TR);
        let badge_fg = self.theme.ui(Color::Rgb(0x1a, 0x12, 0x0a));
        let active = self.bottom_panel_tab;

        // In images mode the count rides as an orange circle (the same raster
        // badge as the activity bar), emitted post-frame; recompute its anchor
        // each paint. Glyph-fallback terminals keep the powerline-cap pill.
        // Croft Loch draws neither: its count is a tinted chip in either mode,
        // red while there are errors, amber for warnings, neutral otherwise.
        let images = self.overlays.activity.has_images() && tones.is_none();
        let badge_tint = tones.map(|t| {
            let hue = if self.problems.error_count() > 0 {
                (0xe5, 0x53, 0x4b)
            } else if self.problems.warning_count() > 0 {
                (0xe2, 0xa0, 0x3a)
            } else {
                t.muted
            };
            chip_tint(t, hue, false)
        });

        // VS Code panel-group order: PROBLEMS, OUTPUT, TERMINAL, PORTS. PROBLEMS
        // alone carries the orange count badge after its label.
        // Each label is translated and padded to its click target.
        // Croft Loch drops the first title's leading pad, so its word lands
        // on the terminal's first text column below it. The tab still starts
        // a column in: the panel's edge column belongs to the splitter.
        let flush_first = tones.is_some();
        let buf = frame.buffer_mut();
        let mut x = strip.x + 1;
        let mut last_right = strip.x;
        let mut count_digits = [0u8; 20];
        let count_str = {
            let mut i = count_digits.len();
            let mut v = count;
            loop {
                i -= 1;
                count_digits[i] = b'0' + (v % 10) as u8;
                v /= 10;
                if v == 0 {
                    break;
                }
            }
            // SAFETY: count_digits[i..] contains only ASCII '0'..='9'.
            unsafe { std::str::from_utf8_unchecked(&count_digits[i..]) }
        };
        for tab in BottomPanelTab::ALL {
            if x >= right {
                break;
            }
            let text = crate::i18n::tr(tab.label());
            let leading = u16::from(!(flush_first && tab == BottomPanelTab::ALL[0]));
            let text_w = unicode_width::UnicodeWidthStr::width(text.as_ref()) as u16;
            let label_w = leading + text_w + 1;
            let badge_w = if tab == BottomPanelTab::Problems && count > 0 {
                if images {
                    crate::iterm2_inline::count_badge_cells_w(count)
                } else {
                    count_str.len() as u16 + 2
                }
            } else {
                0
            };
            let w = label_w + badge_w;
            let rect = Rect {
                x,
                y: strip.y,
                width: w.min(right.saturating_sub(x)),
                height: 1,
            };
            match tab {
                BottomPanelTab::Problems => self.panel_hits.problems_tab = rect,
                BottomPanelTab::Output => self.panel_hits.output_tab = rect,
                BottomPanelTab::Ports => self.panel_hits.ports_tab = rect,
                BottomPanelTab::Captures => self.panel_hits.captures_tab = rect,
                BottomPanelTab::Terminal => self.panel_hits.terminal_tab = rect,
            }
            let is_active = tab == active;
            // Active tab: brand fg + bold (and underlined below). Hover brightens
            // an inactive tab; the rest stay dim.
            let style = if is_active {
                Style::default()
                    .fg(active_fg)
                    .bg(strip_bg)
                    .add_modifier(active_mods)
            } else if crate::widgets::hover::row_hover_bg(rect, pointer, self.theme).is_some() {
                Style::default().fg(hover_fg).bg(strip_bg)
            } else {
                Style::default().fg(inactive_fg).bg(strip_bg)
            };
            let mut px = rect.x;
            if leading > 0 && px < right {
                let (nx, _) = buf.set_stringn(px, rect.y, " ", usize::from(right - px), style);
                px = nx;
            }
            if px < right {
                let (nx, _) =
                    buf.set_stringn(px, rect.y, text.as_ref(), usize::from(right - px), style);
                px = nx;
            }
            if px < right {
                buf.set_stringn(px, rect.y, " ", usize::from(right - px), style);
            }
            // Orange count badge after PROBLEMS. In images mode it's a raster
            // circle (matching the activity-bar badges) emitted post-frame, so
            // the cells stay blank strip_bg and we just record the anchor.
            // Otherwise the powerline-cap pill is drawn as text.
            if badge_w > 0 {
                let bx = rect.x + label_w;
                if let Some((fill, ink)) = badge_tint {
                    let bstyle = Style::default().fg(ink).bg(fill);
                    let mut cx = bx;
                    for piece in [" ", count_str, " "] {
                        if cx >= right {
                            break;
                        }
                        let (nx, _) =
                            buf.set_stringn(cx, rect.y, piece, usize::from(right - cx), bstyle);
                        cx = nx;
                    }
                } else if images {
                    if bx < right {
                        self.problems_badge_cell = Some((bx, rect.y));
                    }
                } else {
                    let cap_style = Style::default().fg(orange).bg(strip_bg);
                    if bx < right {
                        buf.set_string(bx, rect.y, "\u{e0b6}", cap_style);
                    }
                    let inner_start = bx + 1;
                    if inner_start < right {
                        buf.set_stringn(
                            inner_start,
                            rect.y,
                            count_str,
                            right.saturating_sub(inner_start) as usize,
                            Style::default()
                                .fg(badge_fg)
                                .bg(orange)
                                .add_modifier(Modifier::BOLD),
                        );
                    }
                    let cap_r = inner_start + count_str.len() as u16;
                    if cap_r < right {
                        buf.set_string(cap_r, rect.y, "\u{e0b4}", cap_style);
                    }
                }
            }
            // The active-tab underline (VS Code's indicator) hugs the word only,
            // stopping before the padding spaces and the pill.
            if is_active {
                let start = rect.x + leading;
                for ux in start..(start + text_w).min(right) {
                    let cell = &mut buf[(ux, rect.y)];
                    cell.modifier.insert(Modifier::UNDERLINED);
                    // VS Code's `panelTitle.activeBorder`: the accent.
                    if surfaces.is_some() {
                        cell.underline_color = self.theme.accent();
                    }
                }
            }
            last_right = rect.right();
            x = x.saturating_add(w + 1);
        }
        self.paint_panel_actions(buf, strip, last_right);
    }

    /// Croft Loch's top edge for a view sharing the panel (PROBLEMS, OUTPUT,
    /// PORTS, CAPTURES): the hairline under the tab strip, or the accent lip
    /// while the panel has the keyboard, as each terminal pane draws its own.
    /// A no-op on a boxed theme.
    pub(super) fn paint_panel_view_top(&self, frame: &mut ratatui::Frame, content: Rect) {
        crate::widgets::surface::paint_pane_top(
            frame.buffer_mut(),
            content,
            self.theme,
            self.focus == Pane::Terminal,
        );
    }

    /// The panel's own controls at the right end of its tab row (#1980), right
    /// to left: grow / restore the panel (`Ctrl+Shift+J`), then terminal focus
    /// mode (`Cmd+K M`). Both act on every pane at once, so they sit above the
    /// panes rather than in each pane's header. Neither is painted over a tab:
    /// on a row too narrow for both, focus mode goes first.
    pub(super) fn paint_panel_actions(
        &mut self,
        buf: &mut ratatui::buffer::Buffer,
        strip: Rect,
        tabs_end: u16,
    ) {
        let (theme, pointer) = (self.theme, self.pointer_cell);
        // One blank column at the edge, as the pane header buttons keep.
        let mut x = strip.right().saturating_sub(1);
        let mut place = |label: &str| -> Rect {
            let w = label.chars().count() as u16;
            // And one between the controls and the last tab.
            let Some(bx) = x.checked_sub(w).filter(|bx| *bx > tabs_end) else {
                return Rect::default();
            };
            x = bx;
            let rect = Rect::new(bx, strip.y, w, 1);
            let hovered = pointer.is_some_and(|(px, py)| rect_contains(rect, px, py));
            let style = crate::widgets::header_pill::action_style(theme, hovered);
            buf.set_string(bx, strip.y, label, style);
            rect
        };
        self.panel_hits.maximize_button = place(if self.terminal_maximized {
            PANEL_RESTORE_LABEL
        } else {
            PANEL_MAXIMIZE_LABEL
        });
        // With one terminal there is nothing to focus against.
        if self.bottom_panel_tab == BottomPanelTab::Terminal
            && self.terminals.len() > 1
            && !self.panel_hits.maximize_button.is_empty()
        {
            self.panel_hits.focus_button = place(if self.terminal_pane_maximized {
                TERMINAL_RESTORE_LABEL
            } else {
                TERMINAL_MAX_LABEL
            });
        }
    }

    /// Switch the bottom panel group's active tab, ensuring the panel is
    /// visible and the panel pane is focused so the new view is usable at once.
    pub(super) fn set_bottom_panel_tab(&mut self, tab: BottomPanelTab) {
        self.bottom_panel_tab = tab;
        if !self.show_terminal {
            self.show_terminal = true;
        }
        self.focus_pane(Pane::Terminal);
    }

    /// OUTPUT follows its channel while it is on screen (#2861): a line
    /// written there, or a Clear, shows on the next frame rather than when
    /// focus next moves. Says whether what the view shows changed, for the
    /// redraw; a hidden view is left to catch up when it is drawn.
    pub(super) fn sync_output_panel(&mut self) -> bool {
        self.bottom_panel_tab == BottomPanelTab::Output
            && self.output.last_area.width > 0
            && self.output.sync()
    }

    /// The OUTPUT tab on the Messages channel (#1609): every status message
    /// croft has shown, in full, newest last.
    pub(super) fn show_status_messages(&mut self) {
        self.output.sync();
        self.output.select_by_name(crate::output::CHANNEL_MESSAGES);
        self.set_bottom_panel_tab(BottomPanelTab::Output);
    }

    /// Output: Select Channel… (#852): the OUTPUT toolbar's channel dropdown
    /// as a keyboard picker, opened on the channel shown now. Choosing one
    /// shows it in the OUTPUT tab.
    pub(super) fn open_output_channel_picker(&mut self) {
        use crate::widgets::list_picker::{ListPicker, ListPurpose, ListRow};
        // The panel only syncs while painted; a tab never shown yet would
        // otherwise open the picker on the wrong channel.
        self.output.sync();
        let current = self.output.selected_name();
        let rows: Vec<ListRow> = crate::output::channel_names()
            .into_iter()
            .map(|name| ListRow {
                id: name.clone(),
                label: name,
            })
            .collect();
        let selected = rows
            .iter()
            .position(|r| Some(&r.id) == current.as_ref())
            .unwrap_or(0);
        let mut picker = ListPicker::new(ListPurpose::OutputChannel, "Output Channels", rows);
        picker.selected = selected;
        self.open_list_picker(picker, "No output channels yet");
    }

    /// Paint the transient port-detection toast in the bottom-right corner and
    /// record its clickable action-button rects. Click-only: it never captures
    /// keystrokes, so it can't interfere with terminal typing.
    pub(super) fn render_port_toast(&mut self, frame: &mut ratatui::Frame) {
        let Some(toast) = self.port_toast.as_ref() else {
            return;
        };
        let port = toast.port;
        let origin_remote = toast.origin_remote;
        let proc = toast.process.clone().unwrap_or_default();

        let accent = self.theme.accent();
        let btn_bg = self.theme.button();
        let actions: Vec<(String, PortToastAction)> = if origin_remote {
            vec![
                (
                    " Forward & Open ".to_string(),
                    PortToastAction::ForwardAndOpen,
                ),
                (" Forward ".to_string(), PortToastAction::ForwardOnly),
                (" \u{2715} ".to_string(), PortToastAction::Dismiss),
            ]
        } else {
            vec![
                (" Open ".to_string(), PortToastAction::Open),
                (" \u{2715} ".to_string(), PortToastAction::Dismiss),
            ]
        };
        let buttons_w: u16 = actions
            .iter()
            .map(|(l, _)| l.chars().count() as u16 + 1)
            .sum::<u16>()
            + 1;
        let title_line = format!("\u{25cf} port {port}  {proc}");
        let inner_w = buttons_w.max(title_line.chars().count() as u16);

        let area = frame.area();
        let width = (inner_w + 4).min(area.width.saturating_sub(2));
        let height = PORT_TOAST_HEIGHT;
        let status_h: u16 = if self.status_bar_visible { 1 } else { 0 };
        if area.width < width + 2 || area.height < height + status_h + 1 {
            return;
        }
        let rect = Rect {
            x: area.x + area.width - width - 2,
            y: area.y + area.height - height - status_h - 1,
            width,
            height,
        };
        let tones = crate::theme::tones(self.theme);
        let block = ratatui::widgets::Block::default()
            .borders(ratatui::widgets::Borders::ALL)
            .border_style(Style::default().fg(accent));
        // A `surfaces` theme's toast is a raised card: no title on its edge
        // (the body line says what was found, the lip runs unbroken).
        let block = match tones {
            Some(t) => block.style(Style::default().bg(t.raised())),
            None => block
                .style(Style::default().bg(self.theme.editor_bg()))
                .title(ratatui::text::Span::styled(
                    " PORT DETECTED ",
                    Style::default().fg(accent).add_modifier(Modifier::BOLD),
                )),
        };
        frame.render_widget(ratatui::widgets::Clear, rect);
        frame.render_widget(block, rect);
        let inner = Rect {
            x: rect.x + 2,
            y: rect.y + 1,
            width: rect.width.saturating_sub(4),
            height: rect.height.saturating_sub(2),
        };

        let pointer = self.pointer_cell;
        let buf = frame.buffer_mut();
        if let Some(t) = tones {
            crate::widgets::surface::paint_overlay_frame(buf, rect, self.theme);
            // The live dot in the accent, the port strong, the process muted.
            let spans = vec![
                Span::styled("\u{25cf} ", Style::default().fg(t.accent())),
                Span::styled(format!("port {port}"), Style::default().fg(t.strong())),
                Span::styled(format!("  {proc}"), Style::default().fg(t.muted())),
            ];
            buf.set_line(inner.x, inner.y, &Line::from(spans), inner.width);
        } else {
            buf.set_stringn(
                inner.x,
                inner.y,
                &title_line,
                inner.width as usize,
                Style::default().fg(self.theme.ui(Color::Rgb(0xCC, 0xCC, 0xCC))),
            );
        }
        let mut bx = inner.x;
        let by = inner.y + 1;
        let mut rects: Vec<(Rect, PortToastAction)> = Vec::new();
        for (i, (label, action)) in actions.iter().enumerate() {
            let w = label.chars().count() as u16;
            if bx + w > inner.x + inner.width {
                break;
            }
            let hit = Rect::new(bx, by, w, 1);
            // The first action is the primary one, in the button fill; the
            // others are chips a lift off the card, and the dismiss cross
            // a bare muted mark until the pointer is on it.
            let style = match tones {
                Some(t) => {
                    let lit = crate::widgets::hover::contains(hit, pointer);
                    let lift = |c: Color| match c {
                        Color::Rgb(r, g, b) => {
                            rgb_color(crate::gradient::lerp_rgb((r, g, b), t.lift, 0.12))
                        }
                        other => other,
                    };
                    let (fill, fg) = match (i, *action) {
                        (0, _) => (btn_bg, t.strong()),
                        (_, PortToastAction::Dismiss) if !lit => (t.raised(), t.muted()),
                        _ => (t.keycap_on(t.raised()), t.text()),
                    };
                    let fill = if lit { lift(fill) } else { fill };
                    Style::default().fg(fg).bg(fill)
                }
                None => Style::default()
                    .fg(Color::White)
                    .bg(btn_bg)
                    .add_modifier(Modifier::BOLD),
            };
            buf.set_stringn(bx, by, label, w as usize, style);
            rects.push((
                Rect {
                    x: bx,
                    y: by,
                    width: w,
                    height: 1,
                },
                *action,
            ));
            bx += w + 1;
        }
        if let Some(t) = self.port_toast.as_mut() {
            t.buttons = rects;
        }
    }

    /// Keyboard handling for the PROBLEMS view while it owns the panel pane:
    /// arrow / page keys scroll the list, Escape hands focus back to the editor.
    /// Keys while the PROBLEMS tab owns the panel pane. Plain typing goes
    /// to the free-text filter (VS Code's Problems filter box), so Esc
    /// clears the filter first and only hands the pane back once it is
    /// already empty, mirroring the Remote panel's filter behaviour.
    pub(super) fn handle_problems_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Up => self.problems.scroll_up(1),
            KeyCode::Down => self.problems.scroll_down(1),
            KeyCode::PageUp => self.problems.scroll_up(10),
            KeyCode::PageDown => self.problems.scroll_down(10),
            KeyCode::Left if !self.problems.text_filter.is_empty() => {
                self.problems.move_filter_caret(|t, c| {
                    crate::widgets::line_edit::caret_left(t, c, key_walks_by_word(key))
                });
            }
            KeyCode::Right if !self.problems.text_filter.is_empty() => {
                self.problems.move_filter_caret(|t, c| {
                    crate::widgets::line_edit::caret_right(t, c, key_walks_by_word(key))
                });
            }
            KeyCode::Home if !self.problems.text_filter.is_empty() => {
                self.problems.move_filter_caret(|_, _| 0);
            }
            KeyCode::End if !self.problems.text_filter.is_empty() => {
                self.problems
                    .move_filter_caret(|t, _| crate::widgets::line_edit::char_len(t));
            }
            KeyCode::Delete if !self.problems.text_filter.is_empty() => {
                self.problems.delete_filter(key_walks_by_word(key));
            }
            KeyCode::Backspace if !self.problems.text_filter.is_empty() => {
                self.problems.backspace_filter(key_walks_by_word(key));
            }
            KeyCode::Char(c)
                if !key.modifiers.intersects(
                    KeyModifiers::CONTROL | KeyModifiers::SUPER | KeyModifiers::ALT,
                ) =>
            {
                self.problems.push_filter_char(c);
            }
            KeyCode::Esc if !self.problems.clear_text_filter() => {
                self.focus_pane(Pane::Editor);
            }
            _ => {}
        }
    }

    pub(super) fn handle_output_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Up => self.output.scroll_up(1),
            KeyCode::Down => self.output.scroll_down(1),
            KeyCode::PageUp => self.output.scroll_up(10),
            KeyCode::PageDown => self.output.scroll_down(10),
            KeyCode::Esc => self.focus_pane(Pane::Editor),
            _ => {}
        }
    }

    /// Keys while the PORTS tab owns the panel pane. `⏎` opens (forwarding first
    /// on a remote port), `f` forwards without opening, `c` copies the address,
    /// `x` stops watching (and tears the tunnel down), `r` requests an
    /// immediate socket scan.
    pub(super) fn handle_ports_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('r')
                if !key.modifiers.intersects(
                    KeyModifiers::CONTROL | KeyModifiers::SUPER | KeyModifiers::ALT,
                ) =>
            {
                self.port_poll_cadence.request();
            }
            KeyCode::Up => self.ports.move_selection(-1),
            KeyCode::Down => self.ports.move_selection(1),
            KeyCode::Esc => self.focus_pane(Pane::Editor),
            KeyCode::Enter => self.ports_open_selected(),
            KeyCode::Char('f') => self.ports_forward_selected(),
            KeyCode::Char('c') => self.ports_copy_selected(),
            KeyCode::Char('x') => self.ports_stop_selected(),
            _ => {}
        }
    }

    /// Origin to stamp on a newly detected port: a remote session's ports are
    /// forwardable (and carry the host label), a local session's are already
    /// reachable.
    pub(super) fn port_origin(&self) -> crate::widgets::ports::PortOrigin {
        use crate::widgets::ports::PortOrigin;
        if self.session.is_remote {
            PortOrigin::Remote(remote_host_label())
        } else {
            PortOrigin::Local
        }
    }

    /// Drain freshly scraped ports from every terminal and, on a low cadence,
    /// poll the socket table. Output-scrape hits are browser-facing
    /// announcements, so a new one raises the toast; socket-poll hits populate
    /// the PORTS tab silently. Returns whether anything changed (for redraw).
    pub(super) fn drain_ports_and_poll(&mut self) -> bool {
        let mut changed = false;
        let now = std::time::Instant::now();
        let output_bytes = self.total_terminals_output_bytes();
        if output_bytes != self.port_poll_output_bytes {
            self.port_poll_output_bytes = output_bytes;
            self.port_poll_cadence.activity();
        }
        if !self
            .terminals
            .iter()
            .filter_map(|t| t.pid().map(|p| p as i32))
            .eq(self.port_poll_pids.iter().copied())
        {
            self.port_poll_pids.clear();
            self.port_poll_pids.extend(
                self.terminals
                    .iter()
                    .filter_map(|t| t.pid().map(|p| p as i32)),
            );
            self.port_poll_cadence.activity();
        }
        if self
            .port_toast
            .as_ref()
            .is_some_and(|t| t.shown_at.elapsed() > PORT_TOAST_TTL)
        {
            self.port_toast = None;
            changed = true;
        }
        let origin = self.port_origin();
        let scraped: Vec<crate::port_detect::PortHit> = self
            .terminals
            .iter()
            .flat_map(|t| t.drain_ports())
            .collect();
        if !scraped.is_empty() {
            self.port_poll_cadence.activity();
        }
        for hit in scraped {
            let port = hit.port;
            let process = hit.process.clone();
            if self
                .ports
                .upsert(port, hit.url, hit.process, origin.clone())
            {
                changed = true;
            }
            // Toast on the scrape confirmation, not on first insert: the silent
            // socket poll may have added the port first (common on a remote
            // session), which must not swallow the toast.
            if self.ports.note_scrape_toast(port) {
                self.show_port_toast(port, process);
                changed = true;
            }
        }
        // The background poll's snapshot (a complete listener set): add new
        // ports, then reconcile so ports that stopped listening go not-live
        // and eventually drop. A poll whose thread crashed brings nothing,
        // and is no longer in flight, so the next starts on cadence (#2568).
        let polled = match self.port_poll.as_ref().map(crate::jobs::Job::poll) {
            None | Some(crate::jobs::Poll::Pending) => None,
            Some(crate::jobs::Poll::Done(poll)) => {
                self.port_poll = None;
                Some(poll)
            }
            Some(crate::jobs::Poll::Died) => {
                self.port_poll = None;
                self.port_poll_cadence.completed(false);
                None
            }
        };
        if let Some(mut poll) = polled {
            poll.hits.sort_by_key(|h| h.port);
            // Failed scans are not evidence of stability. Keep retrying them
            // at the base interval, and never retire ports on missing evidence.
            let complete = poll.scoped_complete && poll.listening.is_some();
            let unchanged = complete && self.port_poll_previous.as_ref() == Some(&poll);
            self.port_poll_cadence.completed(unchanged);
            if complete {
                self.port_poll_previous = Some(poll.clone());
            }
            for hit in poll.hits {
                if self
                    .ports
                    .upsert(hit.port, hit.url, hit.process, origin.clone())
                {
                    changed = true;
                }
            }
            // Reconcile only against the unscoped listener set. `None` means
            // neither `lsof` nor `ss` ran, which is no evidence at all — far
            // better to leave every row alone than to retire live ports and
            // cancel their tunnels on a failed probe.
            if let Some(live) = poll.listening {
                let outcome = self.ports.reconcile_live(&live);
                if outcome.changed {
                    changed = true;
                }
                // A dropped forward's tunnel is no longer needed — cancel it.
                for (local, remote, remote_ipv6) in outcome.torn_down {
                    self.request_remote_unforward(local, remote, remote_ipv6);
                }
            }
        }
        // On cadence, kick off a fresh poll off-thread — `lsof`/`ps` block for
        // tens of ms and must never run on the event loop. One in flight max.
        if self.port_poll_cadence.due(now) && self.port_poll.is_none() {
            self.port_poll_cadence.started(now);
            if !self.port_poll_pids.is_empty() {
                let pids = self.port_poll_pids.clone();
                // A poll that cannot start is tried again on the next
                // cadence tick.
                let job =
                    crate::jobs::Job::spawn("port-poll", crate::jobs::Start::Now, move || {
                        // Two questions, two scans. The subtree scan says what to
                        // SURFACE (a system daemon is not the user's dev server);
                        // the unscoped one says what is still UP, which the subtree
                        // cannot answer for a port nobody in it owns.
                        let mut hits: Vec<crate::port_detect::PortHit> = Vec::new();
                        let mut scoped_complete = true;
                        for pid in pids {
                            let (scoped_hits, complete) = crate::port_detect::poll_listeners(pid);
                            scoped_complete &= complete;
                            for hit in scoped_hits {
                                if !hits.iter().any(|h| h.port == hit.port) {
                                    hits.push(hit);
                                }
                            }
                        }
                        let listening = crate::port_detect::poll_all_listening();
                        PortPoll {
                            scoped_complete,
                            hits,
                            listening,
                        }
                    });
                if let Ok(job) = job {
                    self.port_poll = Some(job);
                } else {
                    self.port_poll_cadence.completed(false);
                }
            }
        }
        changed
    }

    pub(super) fn show_port_toast(&mut self, port: u16, process: Option<String>) {
        self.port_toast = Some(PortToast {
            port,
            process,
            origin_remote: self.session.is_remote,
            shown_at: std::time::Instant::now(),
            buttons: Vec::new(),
        });
    }

    /// `⏎` on a port: open it. A local (or already-forwarded) port opens
    /// straight away; a remote port that isn't forwarded yet is forwarded first,
    /// then opened.
    pub(super) fn ports_open_selected(&mut self) {
        let Some(entry) = self.ports.selected() else {
            return;
        };
        let remote_ipv6 = entry.remote_ipv6;
        match plan_port_open(entry, self.drop_relay_active()) {
            PortOpenAction::Forward(port) => {
                self.request_remote_forward_target(port, remote_ipv6, true);
            }
            PortOpenAction::OpenViaRelay(url) => {
                self.request_remote_url_open(url.clone());
                self.status = format!("Opening {url} in your local browser");
            }
            PortOpenAction::OpenDirect(url) => match open_url(&url) {
                Ok(()) => self.status = format!("Opened {url}"),
                Err(e) => self.status = format!("Open failed: {e}"),
            },
            PortOpenAction::Nothing => {}
        }
    }

    pub(super) fn ports_forward_selected(&mut self) {
        use crate::widgets::ports::PortOrigin;
        let Some(entry) = self.ports.selected() else {
            return;
        };
        if !matches!(entry.origin, PortOrigin::Remote(_)) || entry.forwarded {
            self.status = String::from("Port is already reachable locally");
            return;
        }
        let port = entry.port;
        let remote_ipv6 = entry.remote_ipv6;
        self.request_remote_forward_target(port, remote_ipv6, false);
    }

    pub(super) fn ports_copy_selected(&mut self) {
        let Some(entry) = self.ports.selected() else {
            return;
        };
        let addr = entry.open_url().unwrap_or_else(|| {
            if entry.remote_ipv6 {
                format!("[::1]:{}", entry.port)
            } else {
                format!("localhost:{}", entry.port)
            }
        });
        let landing = self.copy_where_pasted(&addr);
        self.status = format!("Copied {addr}{}", landing.note());
    }

    pub(super) fn ports_stop_selected(&mut self) {
        use crate::widgets::ports::PortOrigin;
        let Some(entry) = self.ports.selected() else {
            return;
        };
        let port = entry.port;
        let remote_ipv6 = entry.remote_ipv6;
        let forwarded = matches!(
            (&entry.origin, entry.forwarded, entry.local_port),
            (PortOrigin::Remote(_), true, Some(_))
        );
        // Two different gestures share `x`. Stopping a forward leaves the
        // server running and the row in place, so the port must stay
        // detectable; dismissing the row is the one that suppresses it.
        if forwarded {
            if let Some((local, remote)) = self.ports.stop_forwarding_target(port, remote_ipv6) {
                self.request_remote_unforward(local, remote, remote_ipv6);
            }
            self.status = format!("Stopped forwarding port {port} (the server keeps running)");
        } else {
            self.ports.remove_target(port, remote_ipv6);
            self.status = format!("Dismissed port {port} from the list (the server keeps running)");
        }
    }
}

/// A scanned batch for the problem-paths worker to resolve (#1065).
pub(super) struct ProblemPathsJob {
    pane: u64,
    ticket: u64,
    cwd: Option<PathBuf>,
    batch: crate::problem_matchers::ScannedBatch,
    tabstop: usize,
}

/// A batch the problem-paths worker resolved, for
/// [`App::drain_resolved_problems`].
pub(super) struct ResolvedProblems {
    pane: u64,
    ticket: u64,
    cwd: Option<PathBuf>,
    diags: Vec<crate::build_matchers::BuildDiag>,
    tabstop: usize,
}

/// The problem-paths worker: resolves each batch's `fileLocation` paths,
/// which may walk folders or wait on a slow mount, away from the UI loop and
/// the panes' readers (#1065). Of the batches queued meanwhile it resolves
/// only each pane's newest; the app would discard an older one anyway.
fn resolve_problem_paths(
    jobs: &std::sync::mpsc::Receiver<ProblemPathsJob>,
    done: &std::sync::mpsc::Sender<ResolvedProblems>,
) {
    while let Ok(first) = jobs.recv() {
        let mut newest: Vec<ProblemPathsJob> = Vec::new();
        for job in std::iter::once(first).chain(jobs.try_iter()) {
            newest.retain(|j| j.pane != job.pane);
            newest.push(job);
        }
        for job in newest {
            let resolved = ResolvedProblems {
                pane: job.pane,
                ticket: job.ticket,
                cwd: job.cwd,
                diags: job.batch.resolve(),
                tabstop: job.tabstop,
            };
            if done.send(resolved).is_err() {
                return;
            }
        }
    }
}

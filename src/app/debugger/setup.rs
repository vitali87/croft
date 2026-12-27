//! Preparing a debugger off the UI thread (#2803): the Python debug venv
//! and the JavaScript debugger (node and the js-debug server) are made ready
//! on a job, and the launches that need them wait, parked, and start when
//! the job answers. A launch whose tooling is ready starts at once, as
//! before. A Rust launch under lldb-dap waits the same way while a job asks
//! its toolchain's `rustc` where the LLDB formatters are (#998).

use super::*;
use crate::dap::install::{Ready, Tooling};

/// A debug launch parked until its debugger is ready, with what it needs to
/// start again exactly as asked.
pub(in crate::app) enum ParkedLaunch {
    /// F5 on a Python file.
    PythonFile(PathBuf),
    /// F5 on a JavaScript or TypeScript file.
    JsFile(PathBuf),
    /// A launch.json configuration, and where it goes.
    Resolved(Box<crate::dap::configs::ResolvedConfig>, LaunchSlot),
    /// Debug Test, for the test `name` in `file`.
    Test { name: String, file: Option<PathBuf> },
    /// lldb-dap on a program already built, for `label` (its source, or
    /// the program itself).
    Built { binary: PathBuf, label: PathBuf },
    /// lldb-dap on the cargo test binary cargo built, for the test `name`.
    TestBinary { binary: PathBuf, name: String },
}

impl ParkedLaunch {
    /// Whether it joins the running set, as a compound member does, rather
    /// than replacing what runs and what waits.
    fn joins(&self) -> bool {
        matches!(self, ParkedLaunch::Resolved(_, LaunchSlot::Add))
    }
}

/// What a setup job makes ready for the launches that wait on it.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Preparing {
    /// A debugger's tooling, which stays ready once made (#2803).
    Tooling(Tooling),
    /// The Rust formatters for an lldb launch in this folder (#998), asked
    /// of that folder's toolchain for each launch, as `rust-lldb` does.
    RustFormatters(PathBuf),
}

impl Preparing {
    /// What the status bar says while it is prepared.
    fn status(&self) -> &'static str {
        match self {
            Preparing::Tooling(tooling) => tooling.preparing(),
            Preparing::RustFormatters(_) => "Loading the Rust formatters for the debugger…",
        }
    }
}

/// A debugger being prepared on a job, and the launches waiting for it.
pub(in crate::app) struct DebugSetup {
    preparing: Preparing,
    /// Answers the Rust formatters' `initCommands` (none for tooling), or
    /// what to tell the user when it cannot be made ready.
    job: crate::jobs::Job<Result<Vec<String>, String>>,
    waiting: Vec<ParkedLaunch>,
    /// A member of the set its launches join ended while this was being
    /// prepared: the set has not ended while they wait, so its
    /// `postDebugTask`s wait for them too, and run here if they never start.
    set_end_deferred: bool,
}

impl App {
    /// The tooling `tooling` names, when it is ready; else it is prepared on
    /// a job, `then` waits for it, and `None` says the launch is parked.
    ///
    /// While a job prepares it, it is not ready, whatever it looks like: a
    /// venv's `python` is there before debugpy is installed in it, and a
    /// launch let through then fails where it should wait.
    pub(in crate::app) fn debugger_or_park(
        &mut self,
        tooling: Tooling,
        then: impl FnOnce() -> ParkedLaunch,
    ) -> Option<Ready> {
        let preparing = Preparing::Tooling(tooling);
        let busy = self.debug.setups.iter().any(|s| s.preparing == preparing);
        if !busy && let Some(ready) = self.debug.tooling.ready(tooling) {
            return Some(ready);
        }
        let tools = std::sync::Arc::clone(&self.debug.tooling);
        self.park_on_setup(preparing, then(), move || {
            tools.prepare(tooling).map(|()| Vec::new())
        });
        None
    }

    /// The `initCommands` that load the Rust formatters for an lldb launch
    /// in `cwd` (#998), or `None` with the launch parked while a job asks
    /// that folder's `rustc` for them: rustup can take a while to answer,
    /// and a UI turn never waits on a program. An answer is only for the
    /// launches that waited on it, so the next launch asks again and finds
    /// a toolchain switched meanwhile.
    pub(in crate::app) fn rust_formatters_or_park(
        &mut self,
        cwd: &Path,
        then: impl FnOnce() -> ParkedLaunch,
    ) -> Option<Vec<String>> {
        if let Some((dir, cmds)) = &self.debug.rust_formatters
            && dir == cwd
        {
            return Some(cmds.clone());
        }
        let tools = std::sync::Arc::clone(&self.debug.tooling);
        let dir = cwd.to_path_buf();
        self.park_on_setup(
            Preparing::RustFormatters(cwd.to_path_buf()),
            then(),
            move || Ok(tools.rust_formatters(&dir)),
        );
        None
    }

    /// Park `then` until `preparing` is ready: on the job already preparing
    /// it, or on a new one running `work`. A launch that does not join the
    /// running set supersedes every launch already waiting.
    fn park_on_setup(
        &mut self,
        preparing: Preparing,
        then: ParkedLaunch,
        work: impl FnOnce() -> Result<Vec<String>, String> + Send + 'static,
    ) {
        if !then.joins() {
            self.forget_parked_setup_launches();
        }
        let status = preparing.status();
        if let Some(setup) = self
            .debug
            .setups
            .iter_mut()
            .find(|s| s.preparing == preparing)
        {
            setup.waiting.push(then);
        } else {
            match crate::jobs::Job::spawn("debug-setup", crate::jobs::Start::Now, work) {
                Ok(job) => self.debug.setups.push(DebugSetup {
                    preparing,
                    job,
                    waiting: vec![then],
                    set_end_deferred: false,
                }),
                Err(e) => {
                    self.debug_error(format!("Debugger setup failed: {e}"));
                    return;
                }
            }
        }
        self.status = String::from(status);
        self.run_debug.feedback = Some(String::from(status));
        self.run_debug.feedback_is_error = false;
    }

    /// The Python debug venv's interpreter, or `None` with the launch
    /// parked until it is built.
    pub(in crate::app) fn debug_python_or_park(
        &mut self,
        then: impl FnOnce() -> ParkedLaunch,
    ) -> Option<PathBuf> {
        match self.debugger_or_park(Tooling::Python, then)? {
            Ready::Python(py) => Some(py),
            Ready::Js { .. } => None,
        }
    }

    /// `node` and the js-debug server, or `None` with the launch parked
    /// until both are ready.
    pub(in crate::app) fn debug_js_or_park(
        &mut self,
        then: impl FnOnce() -> ParkedLaunch,
    ) -> Option<(String, PathBuf)> {
        match self.debugger_or_park(Tooling::Js, then)? {
            Ready::Js { node, server } => Some((node, server)),
            Ready::Python(_) => None,
        }
    }

    /// A workspace switch's part for Run and Debug. A launch waiting for
    /// its debugger was asked for in the old workspace: a Debug Test there
    /// would run in this one (#2803). The configuration or compound F5
    /// starts was picked from the old workspace's launch.json: Run and Debug
    /// shows the new one's own entries, and F5 debugs the active file until
    /// one of them is picked (#2902). Opening Run and Debug counts its
    /// entries, so a switch made while it is shown counts the new
    /// workspace's now, or the row keeps the old count until the view is
    /// opened again.
    pub(in crate::app) fn forget_workspace_launches(&mut self) {
        // A task from the old workspace must not start its remaining
        // commands (or its debugger) after a root switch.
        self.pending_task_chains.clear();
        self.supersede_waiting_launches();
        self.selected_debug_config = None;
        self.debug.selected_origin = None;
        self.selected_debug_compound = None;
        self.run_debug.selected_config = None;
        if self.sidebar_view == SidebarView::RunDebug {
            self.refresh_run_debug();
        }
    }

    /// Drop every launch still waiting for a debugger: a newer launch
    /// supersedes them, as it does one parked behind its task (#567). The
    /// jobs go on; what they prepare is there for the next launch.
    pub(in crate::app) fn forget_parked_setup_launches(&mut self) {
        for setup in &mut self.debug.setups {
            setup.waiting.clear();
            setup.set_end_deferred = false;
        }
    }

    /// Drop every launch still waiting to start: behind its `preLaunchTask`
    /// (#567), for its debugger (#2803) or for its program to be built
    /// (#997, #1392, #2021). Every launch the user starts does this first:
    /// left in place, an older one would start when its wait ends and
    /// replace the newer one.
    pub(in crate::app) fn supersede_waiting_launches(&mut self) {
        self.pending_debug_launch = None;
        self.launch_after_marks = None;
        self.pending_task_chains.retain(|c| c.launch.is_none());
        self.debug.build = None;
        self.pending_program_launches.clear();
        self.forget_parked_setup_launches();
    }

    /// How many launches wait for a debugger.
    pub(in crate::app) fn parked_setup_launches(&self) -> usize {
        self.debug.setups.iter().map(|s| s.waiting.len()).sum()
    }

    /// How many compound members wait for a debugger to join the running
    /// set: while any do, a member ending does not end the set.
    pub(in crate::app) fn members_waiting_for_setup(&self) -> usize {
        self.debug
            .setups
            .iter()
            .flat_map(|s| &s.waiting)
            .filter(|launch| launch.joins())
            .count()
    }

    /// A member of the set ended while others wait for their debugger: the
    /// set ends, and its `postDebugTask`s run, once they have run too, or
    /// here if their debugger cannot be set up.
    pub(in crate::app) fn defer_set_end_to_setup(&mut self) {
        for setup in &mut self.debug.setups {
            if setup.waiting.iter().any(ParkedLaunch::joins) {
                setup.set_end_deferred = true;
            }
        }
    }

    /// Settle the debugger jobs that have answered: start what waited on
    /// one that made its tooling ready, and say why for one that could not.
    /// Whether anything changed.
    pub(in crate::app) fn poll_debug_setups(&mut self) -> bool {
        let mut settled = Vec::new();
        let mut i = 0;
        while i < self.debug.setups.len() {
            let answer = match self.debug.setups[i].job.poll() {
                crate::jobs::Poll::Pending => {
                    i += 1;
                    continue;
                }
                crate::jobs::Poll::Done(answer) => answer,
                crate::jobs::Poll::Died => Err(String::from(
                    "Debugger setup failed: it stopped before it finished",
                )),
            };
            let setup = self.debug.setups.remove(i);
            settled.push((
                setup.preparing,
                setup.waiting,
                setup.set_end_deferred,
                answer,
            ));
        }
        let changed = !settled.is_empty();
        // What could start starts first, so a set whose other member could
        // not is seen still running.
        settled.sort_by_key(|(_, _, _, answer)| answer.is_err());
        for (preparing, waiting, deferred, answer) in settled {
            match answer {
                Ok(formatters) => {
                    // The Rust formatters are there for the launches that
                    // waited on them while they start, and no longer.
                    if let Preparing::RustFormatters(dir) = preparing {
                        self.debug.rust_formatters = Some((dir, formatters));
                    }
                    for launch in waiting {
                        self.resume_parked_launch(launch);
                    }
                    self.debug.rust_formatters = None;
                }
                Err(why) if !waiting.is_empty() => {
                    self.debug_error(why);
                    // The set's end waited for these; nothing else runs or
                    // waits, so it has ended now.
                    if deferred
                        && self.debug.sessions.is_empty()
                        && self.members_waiting_for_setup() == 0
                    {
                        self.run_post_debug_tasks();
                    }
                }
                Err(_) => {}
            }
        }
        changed
    }

    /// Start `launch` again, now its debugger is ready.
    fn resume_parked_launch(&mut self, launch: ParkedLaunch) {
        match launch {
            ParkedLaunch::PythonFile(path) => self.start_python_debug_session(&path),
            ParkedLaunch::JsFile(path) => self.start_js_debug_session(&path),
            ParkedLaunch::Resolved(rc, slot) => self.launch_resolved_in(*rc, slot),
            ParkedLaunch::Test { name, file } => self.debug_test_in(name, file),
            ParkedLaunch::Built { binary, label } => self.launch_lldb(&binary, &label),
            ParkedLaunch::TestBinary { binary, name } => {
                self.launch_lldb_test_debug(&binary, &name)
            }
        }
    }
}

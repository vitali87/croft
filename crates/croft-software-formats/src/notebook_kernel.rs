//! Running notebook cells (#355): one Jupyter kernel per open notebook,
//! driven through `assets/jupyter/bridge.py`, and the edits that write a
//! run's outputs back into the notebook's JSON.
//!
//! The bridge speaks the Jupyter wire protocol through `jupyter_client`,
//! which every `ipykernel` install carries, so croft needs no ZMQ client of
//! its own and any installed kernelspec (not only Python) works. croft and
//! the bridge exchange JSON lines; outputs arrive already in nbformat v4
//! shape. Outputs are written into the buffer as ordinary edits, so Save
//! persists them the way Jupyter does and Undo takes a run back.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, OnceLock};

use serde::{Deserialize, Serialize};
use serde_json::Value;

const BRIDGE: &str = include_str!("../assets/jupyter/bridge.py");

/// The kernel name that asks the bridge for the installed kernels only:
/// one [`Event::Specs`] (or an [`Event::Error`]) and nothing else.
pub const LIST_KERNELS: &str = "--list";

/// What croft asks the kernel to do.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum Request {
    Execute {
        id: String,
        code: String,
    },
    /// Reply to a kernel `input_request` (`input()`, `getpass()`, #972).
    #[serde(rename = "input_reply")]
    InputReply {
        id: String,
        value: String,
    },
    /// Runs whose outputs croft no longer keeps, so the bridge can drop
    /// what it tracks for them (#1475).
    Forget {
        ids: Vec<String>,
    },
    Interrupt,
    Restart,
    Shutdown,
}

/// What the kernel reports back.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "ev", rename_all = "lowercase")]
pub enum Event {
    Ready {
        kernel: String,
        display: String,
    },
    /// The default Python kernel is bound to this actual executable.
    Interpreter {
        path: PathBuf,
    },
    /// Only the launcher may supply a path for an installation offer.
    /// Never accept a command or a Python path from bridge output.
    NeedsIpykernel {
        #[serde(skip)]
        python: PathBuf,
    },
    Output {
        id: String,
        output: Value,
    },
    Clear {
        id: String,
    },
    /// An updatable display changed (#1475): output `index` of run `id`,
    /// which may have finished long ago, is now `output`.
    Update {
        id: String,
        index: usize,
        output: Value,
    },
    /// The kernel asked for stdin (`input()`, `getpass()`, `pdb`, #972).
    Input {
        id: String,
        prompt: String,
        #[serde(default)]
        password: bool,
    },
    Done {
        id: String,
        execution_count: Option<u64>,
        status: String,
    },
    Error {
        message: String,
    },
    /// The notebook's kernel is not installed here (#1377): the ones that
    /// are, so the user can pick one.
    Missing {
        kernel: String,
        specs: Vec<KernelSpec>,
    },
    /// The installed kernels, for Notebook: Select Kernel.
    Specs {
        specs: Vec<KernelSpec>,
    },
    /// The bridge exited (#878). Sent by croft itself when the bridge's
    /// output closes, not by the bridge, so a kernel that is gone is known
    /// before a request is handed to it and lost.
    Exited,
}

/// An installed kernelspec, as `jupyter kernelspec list` knows it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct KernelSpec {
    pub name: String,
    pub display: String,
    #[serde(default)]
    pub language: String,
    /// The Python whose Jupyter has it, set by croft: another one can have a
    /// different kernel of this name.
    #[serde(skip)]
    pub python: Option<PathBuf>,
}

/// A notebook whose kernel is not installed, waiting for the user to pick
/// another: the name it asked for and what this machine has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KernelChoice {
    pub requested: String,
    pub specs: Vec<KernelSpec>,
}

/// A notebook's kernel. Starting one never blocks: finding a Python with
/// `jupyter_client` and `ipykernel`, and the kernel's own start-up, happen
/// on a worker thread, and requests sent before it is ready wait there.
pub struct KernelSession {
    requests: Sender<Request>,
    events: Receiver<Event>,
    /// Set once nobody wants this kernel any more: a worker still on its way
    /// to starting one gives up, and nothing queued is run.
    retired: Arc<AtomicBool>,
    /// Set once the bridge has gone, and its kernel with it.
    stopped: Arc<OnceLock<()>>,
}

/// A session on its way out, for the one that takes its place to wait on.
pub struct Stopping(Arc<OnceLock<()>>);

/// Marks a session stopped when its worker ends, however it does.
struct StoppedOnDrop(Arc<OnceLock<()>>);

impl Drop for StoppedOnDrop {
    fn drop(&mut self) {
        let _ = self.0.set(());
    }
}

/// How long a Python has to say what it has. One that hangs is passed over.
const PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// How long the bridge has to shut its kernel down, which may first have to
/// come back from a restart. It gives up by itself before that; one that hangs
/// is killed.
const STOP_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(if cfg!(test) { 3 } else { 100 });

/// How long the output of a bridge that has gone may stay open: a process it
/// left behind can hold on to it.
const DRAIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

impl KernelSession {
    /// Start `kernel`, on the Python `host` when the user picked the one it
    /// has, once `replaced`, the session it takes over from, has stopped.
    pub fn start(
        workspace: &Path,
        cwd: &Path,
        kernel: &str,
        host: Option<&Path>,
        replaced: Option<Stopping>,
    ) -> Self {
        let (req_tx, req_rx) = channel::<Request>();
        let (ev_tx, ev_rx) = channel::<Event>();
        let workspace = workspace.to_path_buf();
        let cwd = cwd.to_path_buf();
        let kernel = kernel.to_string();
        let host = host.map(Path::to_path_buf);
        let retired = Arc::new(AtomicBool::new(false));
        let gone = retired.clone();
        let stopped = Arc::new(OnceLock::new());
        let done = StoppedOnDrop(stopped.clone());
        std::thread::spawn(move || {
            let _done = done;
            // Nothing the old kernel was running may go on beside this one.
            if let Some(Stopping(old)) = replaced {
                old.wait();
            }
            run_bridge(&workspace, &cwd, &kernel, host, &gone, req_rx, ev_tx)
        });
        Self {
            requests: req_tx,
            events: ev_rx,
            retired,
            stopped,
        }
    }

    /// Shut the kernel down. What it still says can be read until it has
    /// stopped, which is bounded: [`run_bridge`] kills a bridge that hangs.
    fn hand_over(&self) -> Stopping {
        self.retire();
        Stopping(self.stopped.clone())
    }

    fn retire(&self) {
        self.retired.store(true, Ordering::Relaxed);
        let _ = self.requests.send(Request::Shutdown);
    }

    /// A session whose kernel is the test.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn for_test() -> (Self, Sender<Event>, Receiver<Request>) {
        let (req_tx, req_rx) = channel();
        let (ev_tx, ev_rx) = channel();
        let session = Self {
            requests: req_tx,
            events: ev_rx,
            retired: Arc::default(),
            stopped: Arc::new(OnceLock::from(())),
        };
        (session, ev_tx, req_rx)
    }

    /// Send `request`; false when the bridge is gone (#878), so nothing
    /// will ever answer it.
    pub fn send(&self, request: Request) -> bool {
        self.requests.send(request).is_ok()
    }

    pub fn try_events(&self) -> Vec<Event> {
        self.events.try_iter().collect()
    }
}

impl Drop for KernelSession {
    fn drop(&mut self) {
        self.retire();
    }
}

/// The default Python kernel runs with the project's interpreter. Use the
/// closest venv under the workspace for notebooks in a nested project.
pub fn notebook_python(workspace: &Path, cwd: &Path, activated: Option<&Path>) -> PathBuf {
    use crate::python_env as py;
    let start = if cwd.starts_with(workspace) {
        cwd
    } else {
        workspace
    };
    py::explicit_interpreter(workspace)
        .or_else(|| py::nearest_venv(start, workspace).map(|(python, _)| python))
        .or_else(|| py::discovered_interpreter(workspace))
        .or_else(|| {
            activated.and_then(|dir| {
                ["python", "python3"]
                    .into_iter()
                    .map(|exe| dir.join("bin").join(exe))
                    .find(|py| crate::proc::find::runnable(py))
            })
        })
        .or_else(py::user_default_interpreter)
        .unwrap_or_else(|| PathBuf::from("python3"))
}

fn activated_env() -> Option<PathBuf> {
    std::env::var_os("VIRTUAL_ENV")
        .or_else(|| std::env::var_os("CONDA_PREFIX"))
        .map(PathBuf::from)
}

/// The Python of the notebook in `cwd` as things stand now.
pub fn project_python(workspace: &Path, cwd: &Path) -> PathBuf {
    notebook_python(workspace, cwd, activated_env().as_deref())
}

/// Only offer to install in a virtual environment. Quote executable paths
/// before sending them to the terminal, including an off-PATH uv.
pub fn ipykernel_install(python: &Path, uv: Option<&Path>) -> Option<String> {
    let env = crate::python_env::env_root_for_python(python)?;
    if !python.is_absolute()
        || !crate::proc::find::runnable(python)
        || !(env.join("pyvenv.cfg").is_file() || env.join("conda-meta").is_dir())
    {
        return None;
    }
    let py = crate::python_env::quote_path(python)?;
    if let Some(uv) = uv.and_then(crate::python_env::quote_path) {
        return Some(format!("{uv} pip install --python {py} ipykernel"));
    }
    let pip = format!("{py} -m pip install ipykernel");
    if env.join("pyvenv.cfg").is_file()
        && !["bin/pip", "bin/pip3"]
            .iter()
            .any(|name| env.join(name).is_file())
    {
        return Some(format!("{py} -m ensurepip && {pip}"));
    }
    Some(pip)
}

/// Re-check the offer on confirmation. A new workspace choice or a change
/// to a venv while the picker was open must never redirect an installation.
pub fn current_install(
    workspace: &Path,
    cwd: &Path,
    python: &Path,
    uv: Option<&Path>,
) -> Option<String> {
    if project_python(workspace, cwd) != python {
        return None;
    }
    ipykernel_install(python, uv)
}

/// Pythons worth trying for a named kernel or the list of kernels, which only
/// need one that can host the bridge, most specific first: the `explicit`
/// choice (#1373), the workspace's own venv, the active venv, then whatever
/// `python3` is on PATH. The default kernel runs on [`notebook_python`] only.
pub fn python_candidates(
    workspace: &Path,
    virtual_env: Option<&Path>,
    explicit: Option<&Path>,
) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = explicit.map(Path::to_path_buf).into_iter().collect();
    if let Some(selected) = crate::python_env::active_project_python(workspace)
        && crate::proc::find::runnable(&selected)
        && !out.contains(&selected)
    {
        out.push(selected);
    }
    for d in crate::python_env::VENV_NAMES {
        let p = workspace.join(d).join("bin").join("python");
        if crate::proc::find::runnable(&p) && !out.contains(&p) {
            out.push(p);
        }
    }
    if let Some(v) = virtual_env {
        let p = v.join("bin").join("python");
        if crate::proc::find::runnable(&p) && !out.contains(&p) {
            out.push(p);
        }
    }
    out.push(PathBuf::from("python3"));
    out
}

/// Whether `python` runs `args` well before [`PROBE_TIMEOUT`], and before the
/// kernel is `retired`.
fn probe(python: &Path, args: &[&str], retired: &AtomicBool) -> bool {
    let child = std::process::Command::new(python)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    let Ok(mut child) = child else {
        return false;
    };
    wait_or_kill(&mut child, PROBE_TIMEOUT, retired).is_some_and(|s| s.success())
}

/// The exit status of `child`, or `None` when it had to be killed because it
/// ran longer than `limit` or `cancelled` was set.
fn wait_or_kill(
    child: &mut std::process::Child,
    limit: std::time::Duration,
    cancelled: &AtomicBool,
) -> Option<std::process::ExitStatus> {
    let deadline = std::time::Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(None) => {}
            Ok(status) => return status,
            Err(_) => return None,
        }
        if cancelled.load(Ordering::Relaxed) || std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

fn has_jupyter(python: &Path, retired: &AtomicBool) -> bool {
    probe(python, &["-c", "import jupyter_client, ipykernel"], retired)
}

/// Whether the bridge finds `kernel` when `python` runs it. A named kernel can
/// be installed in one environment only.
fn has_kernel(python: &Path, kernel: &str, retired: &AtomicBool) -> bool {
    const LOOK: &str = "import sys\n\
        from jupyter_client.kernelspec import KernelSpecManager\n\
        names = {n.lower() for n in KernelSpecManager().get_all_specs()}\n\
        sys.exit(sys.argv[1].lower() not in names)";
    probe(python, &["-c", LOOK, kernel], retired)
}

/// Those of `candidates` that can host the bridge.
fn jupyter_hosts(
    candidates: Vec<PathBuf>,
    retired: &AtomicBool,
) -> impl Iterator<Item = PathBuf> + '_ {
    candidates
        .into_iter()
        .filter(|p| !retired.load(Ordering::Relaxed) && has_jupyter(p, retired))
}

/// The bridge for `kernel` on `python`, talking over pipes.
fn bridge_command(python: &Path, kernel: &str, cwd: &Path) -> std::process::Command {
    let mut command = std::process::Command::new(python);
    command
        .arg("-c")
        .arg(BRIDGE)
        .arg(kernel)
        .arg(cwd)
        .current_dir(cwd)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    command
}

/// Every kernel any of `candidates` has, each with the Python it is found on:
/// the first one for a name several have. `None` when none can say.
fn list_kernels(
    candidates: Vec<PathBuf>,
    cwd: &Path,
    retired: &AtomicBool,
) -> Option<Vec<KernelSpec>> {
    let mut found: Option<Vec<KernelSpec>> = None;
    for python in jupyter_hosts(candidates, retired) {
        let Ok(mut child) = bridge_command(&python, LIST_KERNELS, cwd).spawn() else {
            continue;
        };
        let Some(stdout) = child.stdout.take() else {
            continue;
        };
        let reader = std::thread::spawn(move || events_of(stdout, &python).collect::<Vec<_>>());
        let listed = wait_or_kill(&mut child, PROBE_TIMEOUT, retired).is_some();
        for event in listed
            .then(|| reader.join().ok())
            .flatten()
            .unwrap_or_default()
        {
            let Event::Specs { specs } = event else {
                continue;
            };
            let all = found.get_or_insert_default();
            for spec in specs {
                if !all.iter().any(|s| s.name.eq_ignore_ascii_case(&spec.name)) {
                    all.push(spec);
                }
            }
        }
    }
    found
}

/// What a bridge on `python` says, until it closes `stdout`.
fn events_of(stdout: std::process::ChildStdout, python: &Path) -> impl Iterator<Item = Event> + '_ {
    use std::io::BufRead as _;
    let lines = std::io::BufReader::new(stdout).lines();
    lines.map_while(Result::ok).filter_map(move |line| {
        let mut event = serde_json::from_str::<Event>(&line).ok()?;
        if let Event::Specs { specs } | Event::Missing { specs, .. } = &mut event {
            for spec in specs {
                spec.python = Some(python.to_path_buf());
            }
        }
        Some(event)
    })
}

/// The first of `candidates` that can host the bridge, and of those the first
/// that has the named `kernel`, if one does.
fn bridge_python(candidates: Vec<PathBuf>, kernel: &str, retired: &AtomicBool) -> Option<PathBuf> {
    let mut hosts = jupyter_hosts(candidates, retired);
    let first = hosts.next()?;
    if has_kernel(&first, kernel, retired) {
        return Some(first);
    }
    let other = hosts.find(|p| has_kernel(p, kernel, retired));
    Some(other.unwrap_or(first))
}

fn run_bridge(
    workspace: &Path,
    cwd: &Path,
    kernel: &str,
    host: Option<PathBuf>,
    retired: &Arc<AtomicBool>,
    requests: Receiver<Request>,
    events: Sender<Event>,
) {
    use std::io::Write;
    let explicit = crate::python_env::explicit_interpreter(workspace);
    let everywhere = python_candidates(workspace, activated_env().as_deref(), explicit.as_deref());
    let no_host = || {
        Event::Error {
        message: "no Python with jupyter_client and ipykernel found (install ipykernel in the project's .venv)".into(),
    }
    };
    if kernel == LIST_KERNELS {
        let listed = list_kernels(everywhere, cwd, retired);
        let _ = events.send(listed.map_or_else(no_host, |specs| Event::Specs { specs }));
        return;
    }
    // The default kernel runs on the notebook's own interpreter or not at all:
    // Python cells must never silently run in another environment. A named one
    // is what the picked host has under that name, or is reported missing.
    let native = kernel.is_empty() || kernel.eq_ignore_ascii_case("python3");
    let python = if native {
        Some(project_python(workspace, cwd))
    } else {
        let candidates = host.map_or_else(|| everywhere.clone(), |host| vec![host]);
        bridge_python(candidates, kernel, retired)
    };
    if retired.load(Ordering::Relaxed) {
        return;
    }
    let Some(python) = python else {
        let _ = events.send(no_host());
        return;
    };
    let child = bridge_command(&python, kernel, cwd)
        .args(native.then_some("--own-python"))
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => {
            let _ = events.send(Event::Error {
                message: format!("cannot start {}: {e}", python.display()),
            });
            return;
        }
    };
    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        return;
    };
    let reader_events = events.clone();
    let (others, dir, gone) = (everywhere, cwd.to_path_buf(), retired.clone());
    let reader = std::thread::spawn(move || {
        for mut ev in events_of(stdout, &python) {
            if let Event::NeedsIpykernel { python: selected } = &mut ev {
                if !native {
                    continue;
                }
                *selected = python.clone();
            }
            // This Python doesn't have it; the user picks from all there is.
            if let Event::Missing { specs, .. } = &mut ev
                && let Some(all) = list_kernels(others.clone(), &dir, &gone)
            {
                *specs = all;
            }
            if reader_events.send(ev).is_err() {
                break;
            }
        }
        let _ = reader_events.send(Event::Exited);
    });
    // Written on a thread of its own: a bridge that doesn't read would hold
    // the write up, and with it the shutdown.
    let (lines, queued) = channel::<Request>();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            for request in queued {
                let request = match retired.load(Ordering::Relaxed) {
                    true => Request::Shutdown,
                    false => request,
                };
                let stop = matches!(request, Request::Shutdown);
                let Ok(mut line) = serde_json::to_string(&request) else {
                    continue;
                };
                line.push('\n');
                let written = stdin.write_all(line.as_bytes());
                if written.and_then(|_| stdin.flush()).is_err() || stop {
                    break;
                }
            }
        });
        // The session hanging up (its notebook closed) is a shutdown too.
        for request in requests.iter().chain(std::iter::once(Request::Shutdown)) {
            let stop = matches!(request, Request::Shutdown);
            if lines.send(request).is_err() || stop {
                break;
            }
        }
        drop(lines);
        wait_or_kill(&mut child, STOP_TIMEOUT, &AtomicBool::new(false));
    });
    let deadline = std::time::Instant::now() + DRAIN_TIMEOUT;
    while !reader.is_finished() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// Bound the work done between input polls, even when a kernel is
/// producing output faster than the UI can draw it (#971).
const MAX_EVENTS_PER_TICK: usize = 2048;

/// A pending stdin request from the running kernel (#972).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KernelInputRequest {
    pub cell_id: String,
    pub prompt: String,
    pub password: bool,
}

/// A notebook's kernel, the cells it still owes answers for, and events
/// that arrived while the notebook was not the active tab.
pub struct NotebookRun {
    session: KernelSession,
    /// The run this one took over from, until its kernel has stopped and all
    /// it said is in the notebook. This run's own events wait for that.
    previous: Option<Box<Self>>,
    pending: Vec<(String, CellRef)>,
    /// Runs that finished, each cell's latest only, so a display it made
    /// can still be updated from a later cell (#1475).
    finished: Vec<(String, CellRef)>,
    backlog: Vec<Event>,
    /// Only reused while the same tab still holds the exact revision
    /// produced by the last batch. Undo, raw edits and reopen invalidate it.
    parsed: Option<((u64, u64), Value)>,
    last_stream: Option<std::time::Instant>,
    /// The kernel's display name, once it is up.
    pub kernel: Option<String>,
    /// Actual interpreter reported after the Python kernel started.
    pub interpreter: Option<PathBuf>,
    /// Failed setup. No cells have executed and old outputs stay intact.
    pub needs_ipykernel: Option<PathBuf>,
    /// Set when the notebook's kernel is not installed: the cells sent so
    /// far wait for the user to pick another (#1377).
    pub choice: Option<KernelChoice>,
    /// Set when the kernel asks for stdin (`input()` / `getpass()`, #972);
    /// kept until answered, cancelled or settled by the matching cell.
    pub input_request: Option<KernelInputRequest>,
    /// Set when the kernel never came up or its bridge exited (#878): this
    /// run answers nothing more and the next run needs a new kernel.
    ended: bool,
    sent: u64,
}

impl NotebookRun {
    pub fn new(session: KernelSession) -> Self {
        Self {
            session,
            previous: None,
            pending: Vec::new(),
            finished: Vec::new(),
            backlog: Vec::new(),
            parsed: None,
            last_stream: None,
            kernel: None,
            interpreter: None,
            needs_ipykernel: None,
            choice: None,
            input_request: None,
            ended: false,
            sent: 0,
        }
    }

    /// A run whose kernel is the test: it reads what croft sends and
    /// speaks for the kernel.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn for_test() -> (Self, Sender<Event>, Receiver<Request>) {
        let (session, ev_tx, req_rx) = KernelSession::for_test();
        (Self::new(session), ev_tx, req_rx)
    }

    /// Send `cell` to the kernel. The kernel runs cells in the order they
    /// were sent, so Run All is simply every cell sent at once.
    pub fn execute(&mut self, cell: CellRef) {
        self.sent += 1;
        let id = format!("{}-{}", cell.index, self.sent);
        // The cell's outputs are about to go: an update to a display from
        // its last run has nothing left to replace.
        self.forget_finished(&cell);
        self.session.send(Request::Execute {
            id: id.clone(),
            code: cell.source.clone(),
        });
        self.pending.push((id, cell));
    }

    /// Send `request` to the kernel; false when its bridge is gone.
    pub fn send(&self, request: Request) -> bool {
        self.session.send(request)
    }

    /// Only the cell still waiting for this prompt may receive a reply.
    /// Closing a prompt without an answer interrupts the blocked call.
    pub fn answer_input(&mut self, id: &str, answer: Option<String>) {
        if self
            .input_request
            .as_ref()
            .is_none_or(|request| request.cell_id != id)
        {
            return;
        }
        self.input_request = None;
        let request = match answer {
            Some(value) => Request::InputReply {
                id: id.to_owned(),
                value,
            },
            None => Request::Interrupt,
        };
        self.send(request);
    }

    /// Whether the kernel failed to start or its bridge exited (#878).
    pub fn ended(&self) -> bool {
        self.ended
    }

    /// Go on with a new kernel, which starts once this one has stopped. What
    /// this one says until then still goes into the notebook; the cells it
    /// didn't get to are not run again.
    pub fn replace_with(&mut self, start: impl FnOnce(Stopping) -> KernelSession) {
        let session = start(self.session.hand_over());
        let old = std::mem::replace(self, Self::new(session));
        self.sent = old.sent;
        self.previous = Some(Box::new(old));
    }

    /// Run on `session`'s kernel from now on: the old one is shut down and
    /// the cells still waiting are sent again, so a Run All that stopped
    /// on a missing kernel carries on with the chosen one.
    pub fn restart_with(&mut self, start: impl FnOnce(Stopping) -> KernelSession) {
        let pending = self.pending.clone();
        self.replace_with(start);
        self.pending = pending;
        for (id, cell) in &self.pending {
            self.session.send(Request::Execute {
                id: id.clone(),
                code: cell.source.clone(),
            });
        }
    }

    /// Drop `cell`'s earlier finished runs, and tell the bridge, so its
    /// display registrations do not pile up across reruns.
    fn forget_finished(&mut self, cell: &CellRef) {
        let (gone, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.finished)
            .into_iter()
            .partition(|(_, done)| same_cell(done, cell));
        self.finished = kept;
        let ids: Vec<String> = gone.into_iter().map(|(id, _)| id).collect();
        if !ids.is_empty() {
            self.session.send(Request::Forget { ids });
        }
    }

    /// Remap positional (`cell_id == None`) finished runs after a structural
    /// notebook edit (#1048). Returning `None` retires the display
    /// registration and notifies the bridge so later `update_display_data`
    /// events cannot overwrite another cell's output.
    pub fn remap_finished_indices(&mut self, mut map: impl FnMut(usize) -> Option<usize>) {
        self.remap_finished(&mut map);
    }

    fn remap_finished(&mut self, map: &mut dyn FnMut(usize) -> Option<usize>) {
        if let Some(previous) = &mut self.previous {
            previous.remap_finished(map);
        }
        let mut kept = Vec::with_capacity(self.finished.len());
        let mut gone = Vec::new();
        for (id, mut cell) in std::mem::take(&mut self.finished) {
            if cell.cell_id.is_some() {
                kept.push((id, cell));
                continue;
            }
            match map(cell.index) {
                Some(next) => {
                    cell.index = next;
                    kept.push((id, cell));
                }
                None => gone.push(id),
            }
        }
        self.finished = kept;
        if !gone.is_empty() {
            self.session.send(Request::Forget { ids: gone });
        }
    }

    /// Retire all positional (`cell_id == None`) finished display targets,
    /// e.g. after a document undo/redo whose cell permutation is arbitrary.
    pub fn forget_positional_finished(&mut self) {
        self.remap_finished_indices(|_| None);
    }

    /// Cells running or queued, for the `In [*]` marks.
    pub fn running_indices(&self) -> Vec<usize> {
        let mut running = match &self.previous {
            Some(previous) => previous.running_indices(),
            None => Vec::new(),
        };
        let before = running.len();
        for (_, cell) in &self.pending {
            if !running[..before].contains(&cell.index) {
                running.push(cell.index);
            }
        }
        running
    }

    /// Take a bounded batch from the bridge. Let adjacent stream packets
    /// accumulate briefly to avoid an undo snapshot per print. A full batch,
    /// completion, clear or other control event never waits for this timer.
    pub fn collect(&mut self) -> bool {
        // Cells the old kernel never settled lose their mark with it.
        let mut unmark = false;
        if let Some(previous) = &mut self.previous {
            // Read before its events, so none can follow the last look.
            let stopped = previous.session.stopped.get().is_some();
            if previous.collect() {
                return true;
            }
            if !stopped || !previous.backlog.is_empty() || previous.previous.is_some() {
                return false;
            }
            unmark = !previous.running_indices().is_empty();
            self.previous = None;
        }
        let room = MAX_EVENTS_PER_TICK.saturating_sub(self.backlog.len());
        self.backlog
            .extend(self.session.events.try_iter().take(room));
        if self.backlog.is_empty() || unmark {
            return unmark;
        }
        let streams = self.backlog.iter().all(|event| {
            matches!(event, Event::Output { output, .. } if output["output_type"] == "stream")
        });
        if streams
            && self.backlog.len() < MAX_EVENTS_PER_TICK
            && self
                .last_stream
                .is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(100))
        {
            return false;
        }
        self.last_stream = streams.then(std::time::Instant::now);
        true
    }

    /// Take the last parsed document if the editor still has its exact
    /// contents. Invalid JSON discards output edits, but lifecycle messages
    /// still settle pending runs just as they did before batching.
    pub fn document(&mut self, revision: (u64, u64), load: impl FnOnce() -> String) -> Value {
        if let Some((saved, doc)) = self.parsed.take()
            && saved == revision
        {
            return doc;
        }
        serde_json::from_str(&load()).unwrap_or(Value::Null)
    }

    /// The editor text is always current. Release the extra copy once the
    /// last queued cell has completed.
    pub fn remember(&mut self, revision: (u64, u64), doc: Value) {
        if !self.pending.is_empty() && !doc.is_null() {
            self.parsed = Some((revision, doc));
        }
    }

    /// Clear the old outputs of Run All in one edit.
    pub fn begin_cells(doc: &mut Value, cells: &[CellRef]) -> bool {
        let mut changed = false;
        for cell in cells {
            changed |= apply_value(doc, cell, CellEdit::Begin);
        }
        changed
    }

    /// Fold a batch into a single parsed notebook. No serialization while
    /// walking the events, including Run All and display updates (#971).
    pub fn fold_into(&mut self, doc: &mut Value) -> (bool, Vec<String>) {
        if let Some(previous) = &mut self.previous {
            // The status line belongs to the kernel that takes over.
            return (previous.fold_into(doc).0, Vec::new());
        }
        let mut changed = false;
        let mut notes = Vec::new();
        for event in std::mem::take(&mut self.backlog) {
            let (id, edit) = match event {
                Event::Interpreter { path } => {
                    self.interpreter = Some(path);
                    continue;
                }
                Event::NeedsIpykernel { python } => {
                    self.pending.clear();
                    self.ended = true;
                    notes.push(format!("Missing ipykernel for {}", python.display()));
                    self.needs_ipykernel = Some(python);
                    continue;
                }
                Event::Ready { display, .. } => {
                    // A second Ready is a restart: the old kernel will never
                    // finish what it had, so nothing still pending can
                    // complete. The bridge settles those cells first; this
                    // is the backstop if it could not.
                    if self.kernel.is_some() {
                        self.pending.clear();
                        self.input_request = None;
                    } else {
                        // The kernel is up, so the cells waiting for it
                        // start now and their old outputs go now: a kernel
                        // that never starts leaves them as they were (#878).
                        for (_, cell) in &self.pending {
                            changed |= apply_value(doc, cell, CellEdit::Begin);
                        }
                    }
                    notes.push(format!("Kernel ready: {display}"));
                    self.kernel = Some(display);
                    continue;
                }
                Event::Error { message } => {
                    // A kernel that never came up will answer nothing: its
                    // bridge has exited (#878).
                    if self.kernel.is_none() {
                        self.pending.clear();
                        self.ended = true;
                    }
                    notes.push(format!("Kernel: {message}"));
                    continue;
                }
                Event::Exited => {
                    // Nothing will answer the cells still waiting, and a
                    // request sent now would be queued for nobody (#878).
                    self.pending.clear();
                    self.input_request = None;
                    self.ended = true;
                    if self.kernel.take().is_some() {
                        notes.push(String::from("Kernel exited: the next run starts a new one"));
                    }
                    continue;
                }
                Event::Missing { kernel, specs } => {
                    // The cells stay queued: they run once a kernel is
                    // picked, and are dropped if the user declines.
                    notes.push(format!(
                        "Kernel '{kernel}' is not installed here: select one to run this notebook"
                    ));
                    self.choice = Some(KernelChoice {
                        requested: kernel,
                        specs,
                    });
                    continue;
                }
                Event::Specs { .. } => continue,
                Event::Output { id, output } => (id, CellEdit::Output(output)),
                Event::Clear { id } => (id, CellEdit::Clear),
                Event::Update { id, index, output } => {
                    if let Some((_, cell)) = self
                        .pending
                        .iter()
                        .chain(&self.finished)
                        .find(|(p, _)| *p == id)
                    {
                        changed |= apply_value(doc, cell, CellEdit::Replace(index, output));
                    }
                    continue;
                }
                Event::Input {
                    id,
                    prompt,
                    password,
                } => {
                    if self.pending.iter().any(|(run, _)| run == &id) {
                        self.input_request = Some(KernelInputRequest {
                            cell_id: id,
                            prompt,
                            password,
                        });
                    }
                    continue;
                }
                Event::Done {
                    id,
                    execution_count,
                    ..
                } => {
                    if self
                        .input_request
                        .as_ref()
                        .is_some_and(|req| req.cell_id == id)
                    {
                        self.input_request = None;
                    }
                    (id, CellEdit::Done(execution_count))
                }
            };
            let Some(pos) = self.pending.iter().position(|(p, _)| *p == id) else {
                continue;
            };
            let done = matches!(edit, CellEdit::Done(_));
            changed |= apply_value(doc, &self.pending[pos].1, edit);
            if done {
                let (id, cell) = self.pending.remove(pos);
                self.forget_finished(&cell);
                self.finished.push((id, cell));
            }
        }
        (changed, notes)
    }

    /// Fold a batch in a text fixture, returning the replacement text
    /// only if the kernel changed the document.
    #[cfg(test)]
    fn fold(&mut self, text: &str) -> (Option<String>, Vec<String>) {
        let mut doc = serde_json::from_str(text).unwrap_or(Value::Null);
        let (changed, notes) = self.fold_into(&mut doc);
        (changed.then(|| render(&doc)), notes)
    }
}

/// The kernel a notebook asks for (`metadata.kernelspec.name`).
pub fn kernel_name(doc_text: &str) -> String {
    serde_json::from_str::<Value>(doc_text)
        .ok()
        .and_then(|d| {
            d.pointer("/metadata/kernelspec/name")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| "python3".into())
}

/// The notebook's language (`metadata.kernelspec.language`, else
/// `metadata.language_info.name`), lowercased.
pub fn notebook_language(doc_text: &str) -> Option<String> {
    let doc = serde_json::from_str::<Value>(doc_text).ok()?;
    [
        "/metadata/kernelspec/language",
        "/metadata/language_info/name",
    ]
    .iter()
    .find_map(|p| doc.pointer(p).and_then(Value::as_str))
    .filter(|l| !l.is_empty())
    .map(str::to_lowercase)
}

/// The kernel a picker opens on: `current` when it is installed, else the
/// first one for the notebook's `language`, else the first.
pub fn preferred_kernel(specs: &[KernelSpec], current: &str, language: Option<&str>) -> usize {
    specs
        .iter()
        .position(|s| s.name == current)
        .or_else(|| {
            let language = language?;
            specs
                .iter()
                .position(|s| s.language.eq_ignore_ascii_case(language))
        })
        .unwrap_or(0)
}

/// `doc_text` with `metadata.kernelspec` naming `spec`, as Jupyter writes
/// it when a kernel is changed; other metadata is kept.
pub fn set_kernelspec(doc_text: &str, spec: &KernelSpec) -> Option<String> {
    let mut doc: Value = serde_json::from_str(doc_text).ok()?;
    let root = doc.as_object_mut()?;
    let metadata = root
        .entry("metadata")
        .or_insert_with(|| Value::Object(Default::default()))
        .as_object_mut()?;
    let ks = metadata
        .entry("kernelspec")
        .or_insert_with(|| Value::Object(Default::default()));
    if !ks.is_object() {
        *ks = Value::Object(Default::default());
    }
    let ks = ks.as_object_mut()?;
    ks.insert("name".into(), Value::from(spec.name.clone()));
    ks.insert("display_name".into(), Value::from(spec.display.clone()));
    if !spec.language.is_empty() {
        ks.insert("language".into(), Value::from(spec.language.clone()));
    }
    Some(render(&doc))
}

/// A code cell as sent to the kernel: where it is and what it says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CellRef {
    /// Position in `cells` when the run was asked for.
    pub index: usize,
    /// nbformat 4.5's cell id, when the file has one: it finds the cell
    /// again after cells above it were added or removed mid-run.
    pub cell_id: Option<String>,
    pub source: String,
}

/// Every code cell, in order: what Run All sends.
pub fn code_cells(doc_text: &str) -> Vec<CellRef> {
    let Ok(doc) = serde_json::from_str::<Value>(doc_text) else {
        return Vec::new();
    };
    doc["cells"]
        .as_array()
        .map(|cells| {
            cells
                .iter()
                .enumerate()
                .filter(|(_, c)| c["cell_type"] == "code")
                .map(|(i, c)| cell_ref(i, c))
                .collect()
        })
        .unwrap_or_default()
}

/// The code cell at `index`.
pub fn code_cell(doc_text: &str, index: usize) -> Option<CellRef> {
    let doc = serde_json::from_str::<Value>(doc_text).ok()?;
    let cell = doc["cells"].get(index)?;
    (cell["cell_type"] == "code").then(|| cell_ref(index, cell))
}

fn cell_ref(index: usize, cell: &Value) -> CellRef {
    CellRef {
        index,
        cell_id: cell["id"].as_str().map(str::to_string),
        source: joined(&cell["source"]),
    }
}

/// nbformat stores multi-line strings as a list of lines.
fn joined(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts.iter().filter_map(Value::as_str).collect(),
        _ => String::new(),
    }
}

/// Collapse terminal overwrite controls (`\r` and `\b`) in Jupyter stream
/// output, matching Jupyter's `fixConsole` / `removeOverwrittenChars` (#972):
/// - `\r\n` normalizes to `\n`.
/// - A bare `\r` followed by more non-newline content on the same line rewinds
///   to the start of the line and replaces what came before it.
/// - While streaming (`final_flush == false`), a dangling trailing `\r` is
///   retained so the next chunk overwrites the current line; on cell finish or
///   display (`final_flush == true`), a dangling trailing `\r` is stripped.
/// - `\b` deletes the previous visible character on the current line.
pub fn collapse_stream_text(text: &str, final_flush: bool) -> std::borrow::Cow<'_, str> {
    let backspaces = text.contains('\x08');
    if !backspaces && !text.contains('\r') {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut line = String::new();
    // Byte offsets of visible characters only. Backspace removes a
    // Unicode scalar without cutting through a trailing SGR escape.
    let mut visible = Vec::new();
    let mut pending_cr = false;
    // Escape sequences arriving after `\r` before any visible replacement
    // text: keep the rewind pending until replacement text arrives so a
    // trailing color reset like `done\r\x1b[0m\n` preserves both `done` and
    // the reset, while `a\r\x1b[32mb` applies the color change to `b`.
    let mut pending_esc = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\n' => {
                pending_cr = false;
                out.push_str(&line);
                out.push_str(&pending_esc);
                out.push('\n');
                line.clear();
                visible.clear();
                pending_esc.clear();
            }
            '\r' => {
                pending_cr = true;
            }
            '\x08' => {
                if !pending_cr && let Some(at) = visible.pop() {
                    line.remove(at);
                }
            }
            '\u{1b}' => {
                let target = if pending_cr {
                    &mut pending_esc
                } else {
                    &mut line
                };
                target.push(c);
                match chars.peek() {
                    Some('[') => {
                        target.push(chars.next().unwrap());
                        for ec in chars.by_ref() {
                            target.push(ec);
                            if ('@'..='~').contains(&ec) {
                                break;
                            }
                        }
                    }
                    Some(']') => {
                        target.push(chars.next().unwrap());
                        while let Some(ec) = chars.next() {
                            target.push(ec);
                            if ec == '\u{07}' {
                                break;
                            }
                            if ec == '\u{1b}' && chars.peek() == Some(&'\\') {
                                target.push(chars.next().unwrap());
                                break;
                            }
                        }
                    }
                    _ => {}
                }
            }
            other => {
                if pending_cr {
                    line.clear();
                    visible.clear();
                    line.push_str(&pending_esc);
                    pending_esc.clear();
                    pending_cr = false;
                }
                if backspaces {
                    visible.push(line.len());
                }
                line.push(other);
            }
        }
    }
    out.push_str(&line);
    if pending_cr && !final_flush {
        out.push('\r');
    }
    out.push_str(&pending_esc);
    std::borrow::Cow::Owned(out)
}

pub use croft_software_core::notebook_json::lines_of;

/// An output as the kernel sent it, with its text fields in the form
/// Jupyter saves.
fn stored(mut output: Value) -> Value {
    if let Some(text) = output
        .get("text")
        .and_then(Value::as_str)
        .map(str::to_string)
    {
        output["text"] = lines_of(&text);
    }
    if let Some(data) = output.get_mut("data").and_then(Value::as_object_mut) {
        for (mime, value) in data.iter_mut() {
            let textual = mime.starts_with("text/") || mime == "application/javascript";
            if textual && let Some(text) = value.as_str().map(str::to_string) {
                *value = lines_of(&text);
            }
        }
    }
    output
}

/// Whether two runs were of the same cell: by nbformat id when it has one,
/// else by position.
fn same_cell(a: &CellRef, b: &CellRef) -> bool {
    match (&a.cell_id, &b.cell_id) {
        (Some(x), Some(y)) => x == y,
        _ => a.index == b.index,
    }
}

/// A change a kernel event makes to one cell.
pub enum CellEdit {
    /// The run is starting: old outputs and count go.
    Begin,
    Output(Value),
    /// Output `index` takes this one's data and metadata, when the cell
    /// still has it (#1475).
    Replace(usize, Value),
    Clear,
    Done(Option<u64>),
}

/// Append `incoming` stream text onto a coalesced nbformat `text` line array,
/// joining partial lines that did not end with `\n` (#971).
fn append_stream_text(dest: &mut Value, incoming: &str) {
    if !dest.is_array() {
        let existing = joined(dest);
        *dest = lines_of(&existing);
    }
    let Some(arr) = dest.as_array_mut() else {
        return;
    };
    if incoming.is_empty() {
        return;
    }
    for chunk in incoming.split_inclusive('\n') {
        // Only the open line can be overwritten. Reprocessing the whole
        // stream here would make a long run quadratic again (#971).
        if let Some(Value::String(last)) = arr.last_mut()
            && !last.ends_with('\n')
        {
            let controls = last.ends_with('\r') || chunk.contains(['\r', '\x08']);
            last.push_str(chunk);
            if controls {
                *last = collapse_stream_text(last, false).into_owned();
            }
        } else {
            arr.push(Value::String(
                collapse_stream_text(chunk, false).into_owned(),
            ));
        }
    }
}

/// Apply `edit` in place to an already-parsed notebook [`Value`] (#971).
/// Returns `true` when the target code cell was found and updated.
fn apply_value(doc: &mut Value, cell: &CellRef, edit: CellEdit) -> bool {
    let Some(cells) = doc.get_mut("cells").and_then(Value::as_array_mut) else {
        return false;
    };
    let at = match &cell.cell_id {
        Some(id) => match cells.iter().position(|c| c["id"] == id.as_str()) {
            Some(pos) => pos,
            None => return false,
        },
        None => cell.index,
    };
    let Some(target) = cells.get_mut(at).and_then(Value::as_object_mut) else {
        return false;
    };
    if target.get("cell_type").and_then(Value::as_str) != Some("code") {
        return false;
    }
    let outputs = target
        .entry("outputs")
        .or_insert_with(|| Value::Array(Vec::new()));
    match edit {
        CellEdit::Begin => {
            *outputs = Value::Array(Vec::new());
            target.insert("execution_count".into(), Value::Null);
        }
        CellEdit::Output(mut output) => {
            if let Some(list) = outputs.as_array_mut() {
                if output["output_type"] == "stream"
                    && let Some(name) = output["name"].as_str()
                    && let Some(last) = list.last_mut()
                    && last["output_type"] == "stream"
                    && last["name"] == name
                {
                    let text = &output["text"];
                    if let Some(chunk) = text.as_str() {
                        append_stream_text(&mut last["text"], chunk);
                    } else {
                        append_stream_text(&mut last["text"], &joined(text));
                    }
                } else if output["output_type"] == "stream" {
                    let raw = joined(&output["text"]);
                    output["text"] = lines_of(&collapse_stream_text(&raw, false));
                    list.push(output);
                } else {
                    list.push(stored(output));
                }
            }
        }
        CellEdit::Replace(index, output) => {
            // Only the display's data and metadata change, as in Jupyter:
            // an `execute_result` keeps its type and execution count.
            let Some(slot) = outputs
                .as_array_mut()
                .and_then(|list| list.get_mut(index))
                .and_then(Value::as_object_mut)
            else {
                return false;
            };
            let mut output = stored(output);
            for field in ["data", "metadata"] {
                slot.insert(field.into(), output[field].take());
            }
        }
        CellEdit::Clear => *outputs = Value::Array(Vec::new()),
        CellEdit::Done(count) => {
            // Strip any dangling trailing `\r` left on a stream output now
            // that the cell has finished (#972).
            if let Some(list) = outputs.as_array_mut() {
                for item in list.iter_mut() {
                    if item["output_type"] == "stream"
                        && let Some(Value::String(last)) =
                            item["text"].as_array_mut().and_then(|v| v.last_mut())
                        && last.ends_with('\r')
                    {
                        last.pop();
                    }
                }
            }
            target.insert(
                "execution_count".into(),
                count.map_or(Value::Null, Value::from),
            );
        }
    }
    true
}

/// `doc_text` with `edit` applied to `cell`, or `None` when the cell can no
/// longer be found (deleted mid-run) or the buffer is not valid JSON.
#[cfg(any(test, feature = "test-hooks"))]
pub fn apply(doc_text: &str, cell: &CellRef, edit: CellEdit) -> Option<String> {
    let mut doc: Value = serde_json::from_str(doc_text).ok()?;
    apply_value(&mut doc, cell, edit).then(|| render(&doc))
}

pub use croft_software_core::notebook_json::render;

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const NB: &str = "{\n \"cells\": [\n  {\n   \"cell_type\": \"markdown\",\n   \"metadata\": {},\n   \"source\": [\n    \"# t\"\n   ]\n  },\n  {\n   \"cell_type\": \"code\",\n   \"execution_count\": 7,\n   \"id\": \"c-a\",\n   \"metadata\": {},\n   \"outputs\": [\n    {\n     \"name\": \"stdout\",\n     \"output_type\": \"stream\",\n     \"text\": [\n      \"old\\n\"\n     ]\n    }\n   ],\n   \"source\": [\n    \"print(1+1)\\n\",\n    \"40+2\"\n   ]\n  }\n ],\n \"metadata\": {\n  \"kernelspec\": {\n   \"display_name\": \"Python 3\",\n   \"language\": \"python\",\n   \"name\": \"python3\"\n  }\n },\n \"nbformat\": 4,\n \"nbformat_minor\": 5\n}\n";

    fn spec(name: &str, display: &str, language: &str) -> KernelSpec {
        KernelSpec {
            name: name.into(),
            display: display.into(),
            language: language.into(),
            python: None,
        }
    }

    fn installed() -> Vec<KernelSpec> {
        vec![
            spec("ir", "R", "R"),
            spec("python3", "Python 3 (ipykernel)", "python"),
        ]
    }

    fn run_without_kernel() -> NotebookRun {
        NotebookRun::for_test().0
    }

    fn display(text: &str) -> Value {
        serde_json::json!({"output_type": "display_data", "data": {"text/plain": text}, "metadata": {}})
    }

    /// Reading code cells and kernelspec metadata, selecting the preferred kernel, and updating kernelspec (#1377).
    #[test]
    fn notebook_metadata_cells_and_kernel_selection() {
        assert_eq!(kernel_name(NB), "python3");
        assert_eq!(kernel_name("{\"cells\": []}"), "python3");
        let cells = code_cells(NB);
        assert_eq!(cells.len(), 1);
        assert_eq!(cells[0].index, 1);
        assert_eq!(cells[0].cell_id.as_deref(), Some("c-a"));
        assert_eq!(cells[0].source, "print(1+1)\n40+2");
        assert_eq!(code_cell(NB, 1), Some(cells[0].clone()));
        assert_eq!(code_cell(NB, 0), None, "a markdown cell does not run");

        let specs = installed();
        for (current, language, expected) in [
            ("ir", Some("python"), 0),
            ("conda-env-ds-py", Some("python"), 1),
            ("conda-env-ds-py", Some("r"), 0),
            ("julia-1.10", Some("julia"), 0),
            ("gone", None, 0),
        ] {
            assert_eq!(
                preferred_kernel(&specs, current, language),
                expected,
                "preferred_kernel({current:?}, {language:?})"
            );
        }

        for (label, doc, expected) in [
            (
                "kernelspec language",
                r#"{"metadata":{"kernelspec":{"name":"conda-env-ds-py","language":"Python"}},"cells":[]}"#,
                Some("python"),
            ),
            (
                "language_info fallback",
                r#"{"metadata":{"language_info":{"name":"python"}},"cells":[]}"#,
                Some("python"),
            ),
            ("absent", r#"{"cells":[]}"#, None),
        ] {
            assert_eq!(notebook_language(doc).as_deref(), expected, "{label}");
        }

        let nb = NB.replace("\"name\": \"python3\"", "\"name\": \"conda-env-ds-py\"");
        let out = set_kernelspec(&nb, &spec("python3", "Python 3 (ipykernel)", "python")).unwrap();
        let doc: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(doc["metadata"]["kernelspec"]["name"], "python3");
        assert_eq!(
            doc["metadata"]["kernelspec"]["display_name"],
            "Python 3 (ipykernel)"
        );
        assert_eq!(doc["metadata"]["kernelspec"]["language"], "python");
        assert_eq!(kernel_name(&out), "python3");
        assert_eq!(
            doc["cells"],
            serde_json::from_str::<Value>(NB).unwrap()["cells"]
        );
        assert_eq!(doc["nbformat_minor"], 5);
        let bare = set_kernelspec(r#"{"cells":[]}"#, &spec("ir", "R", "R")).unwrap();
        assert_eq!(kernel_name(&bare), "ir");
    }

    /// Applying cell edits writes nbformat layout, tracks cells by id across insertions, and returns `None` if deleted.
    #[test]
    fn cell_apply_layout_and_id_tracking() {
        let cell = code_cell(NB, 1).unwrap();
        let t = apply(NB, &cell, CellEdit::Begin).unwrap();
        assert!(!t.contains("old"));
        let t = apply(
            &t,
            &cell,
            CellEdit::Output(
                serde_json::json!({"output_type": "stream", "name": "stdout", "text": "2\n"}),
            ),
        )
        .unwrap();
        let t = apply(
            &t,
            &cell,
            CellEdit::Output(serde_json::json!({"output_type": "execute_result", "execution_count": 1, "data": {"text/plain": "42"}, "metadata": {}})),
        )
        .unwrap();
        let t = apply(&t, &cell, CellEdit::Done(Some(1))).unwrap();
        let expected = NB
            .replace("\"execution_count\": 7", "\"execution_count\": 1")
            .replace(
                "   \"outputs\": [\n    {\n     \"name\": \"stdout\",\n     \"output_type\": \"stream\",\n     \"text\": [\n      \"old\\n\"\n     ]\n    }\n   ],",
                "   \"outputs\": [\n    {\n     \"name\": \"stdout\",\n     \"output_type\": \"stream\",\n     \"text\": [\n      \"2\\n\"\n     ]\n    },\n    {\n     \"data\": {\n      \"text/plain\": [\n       \"42\"\n      ]\n     },\n     \"execution_count\": 1,\n     \"metadata\": {},\n     \"output_type\": \"execute_result\"\n    }\n   ],",
            );
        assert_eq!(t, expected);

        // A cell inserted above: index 1 is now the new cell, id still finds ours.
        let moved = NB.replacen(
            "  {\n   \"cell_type\": \"markdown\"",
            "  {\n   \"cell_type\": \"code\", \"id\": \"new\", \"metadata\": {}, \"outputs\": [], \"source\": [], \"execution_count\": null\n  },\n  {\n   \"cell_type\": \"markdown\"",
            1,
        );
        let t = apply(&moved, &cell, CellEdit::Done(Some(9))).unwrap();
        let doc: Value = serde_json::from_str(&t).unwrap();
        assert_eq!(doc["cells"][2]["execution_count"], 9);
        assert_eq!(doc["cells"][0]["execution_count"], Value::Null);
        let gone = r#"{"cells": [{"cell_type": "markdown", "source": []}]}"#;
        assert!(apply(gone, &cell, CellEdit::Done(Some(1))).is_none());
    }

    /// Workspace venvs (`.venv`, `.env`) are preferred ahead of `python3`, skipping non-executable binaries (#2810).
    #[test]
    fn python_candidates_prefer_runnable_workspace_venvs() {
        let dir = tempfile::tempdir().unwrap();
        let py = dir.path().join(".venv/bin/python");
        std::fs::create_dir_all(py.parent().unwrap()).unwrap();
        std::fs::write(&py, "").unwrap();
        std::fs::set_permissions(&py, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            python_candidates(dir.path(), None, None),
            [py, PathBuf::from("python3")]
        );

        // Non-executable `.venv/bin/python` is skipped in favor of runnable `.env/bin/python`.
        let dir2 = tempfile::tempdir().unwrap();
        let stray = dir2.path().join(".venv/bin/python");
        std::fs::create_dir_all(stray.parent().unwrap()).unwrap();
        std::fs::write(&stray, "").unwrap();
        let env_py = dir2.path().join(".env/bin/python");
        std::fs::create_dir_all(env_py.parent().unwrap()).unwrap();
        std::fs::write(&env_py, "").unwrap();
        std::fs::set_permissions(&env_py, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            python_candidates(dir2.path(), None, None),
            [env_py.clone(), PathBuf::from("python3")]
        );

        // #1373: the chosen interpreter comes first.
        let chosen = Path::new("/envs/chosen/bin/python");
        assert_eq!(
            python_candidates(dir2.path(), None, Some(chosen)),
            [chosen, env_py.as_path(), Path::new("python3")]
        );
    }

    /// #1373: a named kernel is looked for in every Python that can host the
    /// bridge, not only in the chosen one.
    #[cfg(unix)]
    #[test]
    fn a_named_kernel_is_run_by_the_python_that_has_it() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let python = |name: &str, kernels: &str| {
            let path = dir.path().join(name);
            // `$3` is the kernel, when it is asked for one.
            let script = format!(
                "#!/bin/sh\n[ -z \"$3\" ] && exit 0\nfor k in {kernels}; do \
                 [ \"$k\" = \"$3\" ] && exit 0; done\nexit 1\n"
            );
            std::fs::write(&path, script).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        };
        let (chosen, venv) = (python("chosen", "python3"), python("venv", "python3 ir"));
        let missing = dir.path().join("missing");
        let hosts = || vec![missing.clone(), chosen.clone(), venv.clone()];
        let wanted = AtomicBool::new(false);
        assert_eq!(bridge_python(hosts(), "ir", &wanted), Some(venv.clone()));
        assert_eq!(
            bridge_python(hosts(), "julia", &wanted),
            Some(chosen.clone())
        );
        assert_eq!(bridge_python(vec![missing.clone()], "ir", &wanted), None);
        wanted.store(true, Ordering::Relaxed);
        assert_eq!(bridge_python(hosts(), "ir", &wanted), None, "retired");
    }

    /// #1373: the picker offers what every Python with Jupyter has, and knows
    /// which one has it.
    #[cfg(unix)]
    #[test]
    fn the_kernels_of_every_jupyter_are_listed() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let python = |name: &str, kernels: &[&str]| {
            let path = dir.path().join(name);
            let specs: Vec<_> = kernels
                .iter()
                .map(|k| serde_json::json!({"name": k, "display": name}))
                .collect();
            let listing = serde_json::json!({"ev": "specs", "specs": specs});
            let script = format!("#!/bin/sh\n[ \"$3\" = --list ] && echo '{listing}'\nexit 0\n");
            std::fs::write(&path, script).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        };
        let chosen = python("chosen", &["python3", "ir"]);
        let venv = python("venv", &["IR", "project"]);
        let hosts = vec![dir.path().join("none"), chosen.clone(), venv.clone()];
        let wanted = AtomicBool::new(false);
        let listed = list_kernels(hosts, dir.path(), &wanted).unwrap();
        let listed: Vec<_> = listed.into_iter().map(|s| (s.name, s.python)).collect();
        let on = |name: &str, python: &PathBuf| (name.to_string(), Some(python.clone()));
        assert_eq!(
            listed,
            [
                on("python3", &chosen),
                on("ir", &chosen),
                on("project", &venv)
            ]
        );
        assert!(list_kernels(vec![dir.path().join("none")], dir.path(), &wanted).is_none());
    }

    /// #1373: a Python that hangs doesn't hold up the kernel that replaces it,
    /// and one given up on while it waits never starts.
    #[cfg(unix)]
    #[test]
    fn a_retired_session_starts_nothing() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let python = |name: &str, script: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, script).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        };
        let hangs = python("hangs", "#!/bin/sh\nexec sleep 1000\n");
        let start = |host: &Path, replaced| {
            KernelSession::start(dir.path(), dir.path(), "ir", Some(host), replaced)
        };
        let begun = std::time::Instant::now();
        start(&hangs, None).hand_over().0.wait();
        assert!(begun.elapsed() < PROBE_TIMEOUT);

        let ran = dir.path().join("ran");
        let marks = python("marks", &format!("#!/bin/sh\n: > '{}'\n", ran.display()));
        let old = Arc::new(OnceLock::new());
        let waiting = start(&marks, Some(Stopping(old.clone())));
        let last = waiting.hand_over();
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(last.0.get().is_none(), "still behind the first one");
        old.set(()).unwrap();
        last.0.wait();
        assert!(!ran.exists());

        // A bridge that never reads what it is sent is killed all the same.
        // What takes its place looks whether it is still there.
        let (up, seen) = (dir.path().join("up"), dir.path().join("seen"));
        let deaf = python(
            "deaf",
            &format!(
                "#!/bin/sh\n[ $# -gt 3 ] || exit 0\necho $$ > '{0}.new'\nmv '{0}.new' '{0}'\n\
                 exec sleep 1000\n",
                up.display()
            ),
        );
        let next = python(
            "next",
            &format!(
                "#!/bin/sh\n[ $# -gt 3 ] || exit 0\n\
                 kill -0 $(cat '{}') 2>/dev/null && echo both > '{1}' || echo one > '{1}'\n",
                up.display(),
                seen.display()
            ),
        );
        let session = start(&deaf, None);
        while !up.exists() {
            assert!(session.try_events().is_empty(), "the bridge didn't start");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        for _ in 0..4 {
            session.send(Request::Execute {
                id: String::from("0-1"),
                code: "x".repeat(256 * 1024),
            });
        }
        // The pipe holds far less, so by now its write is stuck.
        std::thread::sleep(std::time::Duration::from_millis(300));
        let begun = std::time::Instant::now();
        let replacement = start(&next, Some(session.hand_over()));
        while !seen.exists() {
            assert!(begun.elapsed() < STOP_TIMEOUT * 5, "still waiting");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        replacement.hand_over().0.wait();
        assert_eq!(std::fs::read_to_string(&seen).unwrap(), "one\n");
    }

    /// #1373: the default kernel runs on the workspace's Python whichever way
    /// it was chosen, not on the one the installed kernelspec names.
    #[cfg(unix)]
    #[test]
    fn the_default_kernel_is_pinned_to_the_python_of_the_workspace() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let (python, args) = (dir.path().join("python"), dir.path().join("args"));
        let script = format!(
            "#!/bin/sh\n[ $# -gt 3 ] || exit 0\nshift 2\necho \"$*\" > '{}'\n",
            args.display()
        );
        std::fs::write(&python, script).unwrap();
        std::fs::set_permissions(&python, std::fs::Permissions::from_mode(0o755)).unwrap();
        let ws = dir.path().join("ws");
        std::fs::create_dir(&ws).unwrap();
        crate::python_env::set_user_default(Some(python));
        let (requests, queued) = channel();
        requests.send(Request::Shutdown).unwrap();
        run_bridge(
            &ws,
            &ws,
            "python3",
            None,
            &Arc::default(),
            queued,
            channel().0,
        );
        crate::python_env::set_user_default(None);
        assert_eq!(
            std::fs::read_to_string(&args).unwrap(),
            format!("python3 {} --own-python\n", ws.display())
        );
    }

    #[test]
    fn notebook_python_selects_one_environment_even_without_jupyter() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let child = root.join("science");
        let make = |dir: &Path| {
            let py = dir.join("bin/python");
            std::fs::create_dir_all(py.parent().unwrap()).unwrap();
            std::fs::write(&py, "").unwrap();
            std::fs::set_permissions(&py, std::fs::Permissions::from_mode(0o755)).unwrap();
            py
        };
        assert_eq!(notebook_python(root, root, None), Path::new("python3"));
        let active = root.join("shared ' env");
        let external = make(&active);
        assert_eq!(notebook_python(root, root, Some(&active)), external);
        let local = make(&root.join(".env"));
        let stray = make(&root.join(".venv"));
        std::fs::set_permissions(&stray, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(notebook_python(root, root, Some(&active)), local);
        let nested = make(&child.join("venv"));
        assert_eq!(notebook_python(root, &child, Some(&active)), nested);
        crate::python_env::set_workspace_explicit(root, Some(external.clone()));
        assert_eq!(notebook_python(root, &child, None), external);
        crate::python_env::clear_workspace(root);
        assert!(ipykernel_install(&external, None).is_none());
        std::fs::write(active.join("pyvenv.cfg"), "version = 3.12\n").unwrap();
        let uv = Path::new("/managed uv/bin/uv");
        let command = ipykernel_install(&external, Some(uv)).unwrap();
        let words = shlex::split(&command).unwrap();
        assert_eq!(words[0], uv.to_str().unwrap());
        assert_eq!(words[4], external.to_str().unwrap());
        assert_eq!(words[5], "ipykernel");
        assert!(
            ipykernel_install(&external, None)
                .unwrap()
                .ends_with(" -m pip install ipykernel")
        );
    }

    #[test]
    fn missing_ipykernel_stops_at_the_project_python_and_ignores_a_forged_target() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let python = root.join(".venv/bin/python");
        std::fs::create_dir_all(python.parent().unwrap()).unwrap();
        std::fs::write(
            &python,
            "#!/bin/sh\nprintf '%s\\n' '{\"ev\":\"needsipykernel\",\"python\":\"/wrong\"}'\n",
        )
        .unwrap();
        std::fs::set_permissions(&python, std::fs::Permissions::from_mode(0o755)).unwrap();
        let fallback = root.join("venv/bin/python");
        std::fs::create_dir_all(fallback.parent().unwrap()).unwrap();
        std::fs::write(&fallback, "#!/bin/sh\ntouch \"$0.ran\"\n").unwrap();
        std::fs::set_permissions(&fallback, std::fs::Permissions::from_mode(0o755)).unwrap();
        let session = KernelSession::start(root, root, "python3", None, None);
        let first = session
            .events
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
        assert_eq!(first, Event::NeedsIpykernel { python });
        assert!(!fallback.with_extension("ran").exists());
    }

    /// Runs a real kernel. Set `CROFT_TEST_JUPYTER_PYTHON` to the `python`
    /// of a venv with ipykernel; the test links that whole venv in as the
    /// workspace's `.venv` (a venv's python moved out of its venv is the
    /// bare base interpreter).
    #[test]
    #[ignore = "needs a Python with ipykernel; set CROFT_TEST_JUPYTER_PYTHON"]
    fn a_real_kernel_runs_prints_and_survives_an_interrupt() {
        let python = PathBuf::from(std::env::var("CROFT_TEST_JUPYTER_PYTHON").unwrap());
        let dir = tempfile::tempdir().unwrap();
        let venv = python.parent().and_then(Path::parent).unwrap();
        std::os::unix::fs::symlink(venv, dir.path().join(".venv")).unwrap();
        let k = KernelSession::start(dir.path(), dir.path(), "python3", None, None);
        let wait = |pred: &dyn Fn(&Event) -> bool| -> Vec<Event> {
            let end = std::time::Instant::now() + std::time::Duration::from_secs(60);
            let mut seen = Vec::new();
            while std::time::Instant::now() < end {
                for ev in k.try_events() {
                    assert!(!matches!(ev, Event::Error { .. }), "{ev:?}");
                    let hit = pred(&ev);
                    seen.push(ev);
                    if hit {
                        return seen;
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            panic!("timed out; saw {seen:?}");
        };
        k.send(Request::Execute {
            id: "a".into(),
            code: "print(1+1)".into(),
        });
        let seen = wait(&|e| matches!(e, Event::Done { .. }));
        assert!(matches!(seen[0], Event::Ready { .. }), "{seen:?}");
        assert!(seen.iter().any(|e| matches!(e, Event::Interpreter { path } if path == &dir.path().join(".venv/bin/python"))), "{seen:?}");
        assert!(
            seen.iter()
                .any(|e| matches!(e, Event::Output { output, .. } if output["text"] == "2\n"))
        );
        k.send(Request::Execute {
            id: "b".into(),
            code: "import time\nwhile True: time.sleep(0.05)".into(),
        });
        std::thread::sleep(std::time::Duration::from_millis(800));
        k.send(Request::Interrupt);
        let seen = wait(&|e| matches!(e, Event::Done { .. }));
        assert!(seen.iter().any(
            |e| matches!(e, Event::Done { id, status, .. } if id == "b" && status == "error")
        ));
        k.send(Request::Execute {
            id: "c".into(),
            code: "6*7".into(),
        });
        let seen = wait(&|e| matches!(e, Event::Done { .. }));
        assert!(seen.iter().any(
            |e| matches!(e, Event::Output { output, .. } if output["data"]["text/plain"] == "42")
        ));
    }

    /// `NotebookRun::fold_into` writes outputs, settles restarts, keeps cells on missing kernels, and marks failed or exited kernels ended (#878, #1377).
    #[test]
    fn notebook_run_lifecycle_fold_restart_and_errors() {
        let ready = || Event::Ready {
            kernel: "python3".into(),
            display: "Python 3".into(),
        };

        // Normal run: Ready clears old outputs, stray ids are ignored, Done settles the cell.
        let mut run = run_without_kernel();
        run.execute(code_cell(NB, 1).unwrap());
        assert_eq!(run.running_indices(), [1]);
        let id = run.pending[0].0.clone();
        run.backlog = vec![
            ready(),
            Event::Output {
                id: id.clone(),
                output: serde_json::json!({"output_type": "stream", "name": "stdout", "text": "2\n"}),
            },
            Event::Output {
                id: "someone-else".into(),
                output: serde_json::json!({"output_type": "stream", "name": "stdout", "text": "stray\n"}),
            },
            Event::Done {
                id,
                execution_count: Some(3),
                status: "ok".into(),
            },
        ];
        let (text, notes) = run.fold(NB);
        let doc: Value = serde_json::from_str(&text.unwrap()).unwrap();
        assert_eq!(doc["cells"][1]["execution_count"], 3);
        let outputs = doc["cells"][1]["outputs"].as_array().unwrap();
        assert_eq!(outputs.len(), 1, "no old or stray output: {outputs:?}");
        assert_eq!(outputs[0]["text"][0], "2\n");
        assert_eq!(notes, ["Kernel ready: Python 3"]);
        assert!(run.running_indices().is_empty());
        assert_eq!(run.kernel.as_deref(), Some("Python 3"));

        // Missing kernel keeps queued cells until `restart_with` hands them to the chosen session.
        let (mut missing, _ev, _old_req) = NotebookRun::for_test();
        missing.execute(code_cell(NB, 1).unwrap());
        missing.backlog = vec![Event::Missing {
            kernel: "conda-env-ds-py".into(),
            specs: installed(),
        }];
        let (text, notes) = missing.fold(NB);
        assert!(text.is_none());
        assert_eq!(
            notes,
            ["Kernel 'conda-env-ds-py' is not installed here: select one to run this notebook"]
        );
        assert_eq!(
            missing.choice,
            Some(KernelChoice {
                requested: "conda-env-ds-py".into(),
                specs: installed(),
            })
        );
        assert_eq!(missing.running_indices(), [1]);
        let (session, _events, requests) = KernelSession::for_test();
        missing.restart_with(|_| session);
        assert!(missing.choice.is_none());
        match requests.try_iter().collect::<Vec<_>>().as_slice() {
            [Request::Execute { code, .. }] => assert_eq!(code, "print(1+1)\n40+2"),
            other => panic!("expected the waiting cell, got {other:?}"),
        }
        assert_eq!(missing.running_indices(), [1]);

        // Start failure leaves cell outputs intact and ends the run.
        let mut dead = run_without_kernel();
        dead.execute(code_cell(NB, 1).unwrap());
        dead.backlog = vec![Event::Error {
            message: "no Python".into(),
        }];
        let (text, notes) = dead.fold(NB);
        assert!(text.is_none());
        assert_eq!(notes, ["Kernel: no Python"]);
        assert!(dead.running_indices().is_empty());
        assert!(dead.ended());

        // Runtime error on a live kernel keeps serving; bridge Exited ends the run.
        let mut up = run_without_kernel();
        up.backlog = vec![
            ready(),
            Event::Error {
                message: "restart: Invalid Signature".into(),
            },
        ];
        up.fold(NB);
        assert!(!up.ended());
        up.execute(code_cell(NB, 1).unwrap());
        up.backlog = vec![Event::Exited];
        let (_, notes) = up.fold(NB);
        assert!(up.ended());
        assert!(up.running_indices().is_empty());
        assert_eq!(notes, ["Kernel exited: the next run starts a new one"]);

        // First Ready keeps queued cells running; a second Ready (restart) settles pending cells.
        let mut restarted = run_without_kernel();
        restarted.execute(code_cell(NB, 1).unwrap());
        restarted.backlog = vec![ready()];
        restarted.fold(NB);
        assert_eq!(restarted.running_indices(), [1]);
        restarted.backlog = vec![ready()];
        restarted.fold(NB);
        assert!(
            restarted.running_indices().is_empty(),
            "no cell stays at In [*] across a restart"
        );
    }

    /// Updatable displays replace outputs in place across cells, preserve `execute_result` metadata, ignore stale or OOB updates, and send `Forget` on rerun (#1475).
    #[test]
    fn display_updates_and_forget_in_notebook_run() {
        let (mut run, _events, requests) = NotebookRun::for_test();
        let cell = code_cell(NB, 1).unwrap();
        let doc = apply(NB, &cell, CellEdit::Begin).unwrap();
        run.execute(cell.clone());
        let old = run.pending[0].0.clone();
        run.backlog = vec![
            Event::Output {
                id: old.clone(),
                output: display("download: 0%"),
            },
            Event::Output {
                id: old.clone(),
                output: serde_json::json!({"output_type": "stream", "name": "stdout", "text": "done\n"}),
            },
            Event::Done {
                id: old.clone(),
                execution_count: Some(1),
                status: "ok".into(),
            },
        ];
        let doc = run.fold(&doc).0.unwrap();

        // Update after the cell finished replaces output 0 in place and leaves output 1 alone.
        run.backlog = vec![Event::Update {
            id: old.clone(),
            index: 0,
            output: display("download: verified"),
        }];
        let doc = run.fold(&doc).0.unwrap();
        let parsed: Value = serde_json::from_str(&doc).unwrap();
        let outputs = parsed["cells"][1]["outputs"].as_array().unwrap();
        assert_eq!(outputs.len(), 2, "{outputs:?}");
        assert_eq!(outputs[0]["data"]["text/plain"][0], "download: verified");
        assert_eq!(outputs[1]["text"][0], "done\n");

        // Out-of-bounds update changes nothing.
        run.backlog = vec![Event::Update {
            id: old.clone(),
            index: 5,
            output: display("nowhere"),
        }];
        assert!(run.fold(&doc).0.is_none(), "no output 5 to replace");

        // Rerunning forgets the old run (notifying the bridge) and drops stale updates.
        run.execute(cell.clone());
        let forgets: Vec<_> = requests
            .try_iter()
            .filter_map(|r| match r {
                Request::Forget { ids } => Some(ids),
                _ => None,
            })
            .collect();
        assert_eq!(forgets, [vec![old.clone()]]);
        run.backlog = vec![Event::Update {
            id: old,
            index: 0,
            output: display("stale"),
        }];
        assert!(run.fold(&doc).0.is_none(), "the rerun owns the cell now");

        // Updating an execute_result keeps its output_type and execution_count.
        let mut er = run_without_kernel();
        let fresh = apply(NB, &cell, CellEdit::Begin).unwrap();
        er.execute(cell);
        let id = er.pending[0].0.clone();
        er.backlog = vec![
            Event::Output {
                id: id.clone(),
                output: serde_json::json!({"output_type": "execute_result", "execution_count": 4,
                    "data": {"text/plain": "0%"}, "metadata": {}}),
            },
            Event::Update {
                id,
                index: 0,
                output: serde_json::json!({"output_type": "display_data",
                    "data": {"text/plain": "100%"}, "metadata": {"done": true}}),
            },
        ];
        let parsed: Value = serde_json::from_str(&er.fold(&fresh).0.unwrap()).unwrap();
        let out = &parsed["cells"][1]["outputs"][0];
        assert_eq!(out["output_type"], "execute_result", "{out}");
        assert_eq!(out["execution_count"], 4, "{out}");
        assert_eq!(out["data"]["text/plain"][0], "100%");
        assert_eq!(out["metadata"]["done"], true);
    }

    /// A stand-in for `jupyter_client` (#1477): it records which threads
    /// touch the kernel client, and with `FAKE_RESTART_FAIL` set fails the
    /// restart's `wait_for_ready` the way a socket race does. A code cell
    /// containing `hang` never finishes, like a runaway loop.
    const FAKE_JUPYTER: &str = r#"# A stand-in for jupyter_client that records which threads touch the
# kernel's sockets, and can fail a restart the way a socket race does.
import json, os, queue, threading, time

touched = set()


class Spec:
    display_name = "Fake"


class Client:
    def __init__(self):
        self.n = 0
        self.msgs = []
        self.stdin_msgs = []
        self.waiting_stdin = None
        self.up = False
        self.restarted = False

    def mark(self):
        if self.up:
            touched.add(threading.current_thread().name)

    def start_channels(self):
        pass

    def wait_for_ready(self, timeout=None):
        self.mark()
        if self.restarted and os.environ.get("FAKE_RESTART_FAIL"):
            raise RuntimeError("Invalid Signature")
        self.up = True

    def execute(self, code, store_history=True, allow_stdin=True):
        self.mark()
        self.n += 1
        mid = "m%d" % self.n
        # `ask:<prompt>` or `askpw:<prompt>` simulates `input()` / `getpass()`.
        if code.startswith("ask:") or code.startswith("askpw:"):
            pw = code.startswith("askpw:")
            prompt = code.split(":", 1)[1]
            self.waiting_stdin = mid
            self.stdin_msgs.append({"parent_header": {"msg_id": mid},
                                    "msg_type": "input_request",
                                    "content": {"prompt": prompt, "password": pw}})
            return mid
        # `emit:[[msg_type, content], ...]` plays those iopub messages.
        if code.startswith("emit:"):
            for kind, content in json.loads(code[5:]):
                self.msgs.append({"parent_header": {"msg_id": mid},
                                  "msg_type": kind, "content": content})
        if "hang" not in code:
            self.msgs.append({"parent_header": {"msg_id": mid}, "msg_type": "status",
                              "content": {"execution_state": "idle"}})
        return mid

    def get_stdin_msg(self, timeout=None):
        self.mark()
        if self.stdin_msgs:
            return self.stdin_msgs.pop(0)
        raise queue.Empty

    def input(self, string):
        self.mark()
        mid = self.waiting_stdin
        self.waiting_stdin = None
        if mid is not None:
            self.msgs.append({"parent_header": {"msg_id": mid}, "msg_type": "stream",
                              "content": {"name": "stdout", "text": f"got:{string}\n"}})
            self.msgs.append({"parent_header": {"msg_id": mid}, "msg_type": "status",
                              "content": {"execution_state": "idle"}})

    def get_iopub_msg(self, timeout=None):
        self.mark()
        if self.msgs:
            return self.msgs.pop(0)
        time.sleep(min(timeout or 0, 0.02))
        raise queue.Empty

    def get_shell_msg(self, timeout=None):
        self.mark()
        time.sleep(min(timeout or 0, 0.02))
        raise queue.Empty

    def stop_channels(self):
        with open(os.environ["FAKE_TOUCHED"], "w") as f:
            json.dump(sorted(touched), f)


class KernelManager:
    def __init__(self, kernel_name=None):
        self.kernel_spec = Spec()
        self.c = Client()

    def start_kernel(self, cwd=None):
        pass

    def client(self):
        return self.c

    def restart_kernel(self, now=False):
        self.c.mark()
        self.c.restarted = True

    def interrupt_kernel(self):
        pass

    def shutdown_kernel(self, now=False):
        pass
"#;

    /// Runs the real bridge against the fake kernel with `requests` as its
    /// stdin; returns what it emitted and the threads that used the client.
    fn bridge_against_fake(requests: &[&str], restart_fails: bool) -> (Vec<Event>, Vec<String>) {
        bridge_run("python3", requests, restart_fails, false)
    }

    /// The installed kernels the fake `jupyter_client` reports (#1377).
    const FAKE_KERNELSPEC: &str = r#"class KernelSpecManager:
    def get_all_specs(self):
        return {
            "python3": {"resource_dir": "", "spec": {"display_name": "Python 3 (ipykernel)", "language": "python"}},
            "ir": {"resource_dir": "", "spec": {"display_name": "R", "language": "R"}},
        }
"#;

    fn bridge_run(
        kernel: &str,
        requests: &[&str],
        restart_fails: bool,
        with_specs: bool,
    ) -> (Vec<Event>, Vec<String>) {
        let tmp = tempfile::tempdir().unwrap();
        let pkg = tmp.path().join("jupyter_client");
        std::fs::create_dir_all(&pkg).unwrap();
        std::fs::write(pkg.join("__init__.py"), "").unwrap();
        std::fs::write(pkg.join("manager.py"), FAKE_JUPYTER).unwrap();
        if with_specs {
            std::fs::write(pkg.join("kernelspec.py"), FAKE_KERNELSPEC).unwrap();
        }
        let touched = tmp.path().join("touched.json");
        let mut cmd = std::process::Command::new("python3");
        cmd.arg("-c")
            .arg(BRIDGE)
            .arg(kernel)
            .arg(tmp.path())
            .env("PYTHONPATH", tmp.path())
            .env("FAKE_TOUCHED", &touched)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        if restart_fails {
            cmd.env("FAKE_RESTART_FAIL", "1");
        }
        let mut child = cmd.spawn().unwrap();
        {
            use std::io::Write;
            let mut stdin = child.stdin.take().unwrap();
            // A bridge that already exited (a missing kernel, a listing)
            // reads none of it.
            for r in requests {
                let _ = writeln!(stdin, "{r}");
            }
            // Let the bridge work through them before it is told to stop.
            std::thread::sleep(std::time::Duration::from_millis(800));
            let _ = writeln!(stdin, r#"{{"op":"shutdown"}}"#);
        }
        let out = child.wait_with_output().unwrap();
        let events = String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect();
        let touched: Vec<String> = std::fs::read_to_string(&touched)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        (events, touched)
    }

    const RUN_HANG_RESTART_RUN: [&str; 4] = [
        r#"{"op":"execute","id":"a","code":"x = 1"}"#,
        r#"{"op":"execute","id":"h","code":"hang"}"#,
        r#"{"op":"restart"}"#,
        r#"{"op":"execute","id":"b","code":"print('after')"}"#,
    ];

    fn done_status(events: &[Event], cell: &str) -> Option<String> {
        events.iter().find_map(|e| match e {
            Event::Done { id, status, .. } if id == cell => Some(status.clone()),
            _ => None,
        })
    }

    /// An iopub message of `kind` for the fake kernel's `emit:` cells.
    fn iopub(kind: &str, text: &str, display_id: Option<&str>) -> Value {
        let mut content = serde_json::json!({"data": {"text/plain": text}, "metadata": {}});
        if let Some(id) = display_id {
            content["transient"] = serde_json::json!({ "display_id": id });
        }
        serde_json::json!([kind, content])
    }

    fn emitting(id: &str, msgs: &[Value]) -> String {
        let code = format!("emit:{}", Value::Array(msgs.to_vec()));
        serde_json::json!({"op": "execute", "id": id, "code": code}).to_string()
    }

    fn updates(events: &[Event]) -> Vec<(String, usize, String)> {
        events
            .iter()
            .filter_map(|e| match e {
                Event::Update { id, index, output } => Some((
                    id.clone(),
                    *index,
                    output["data"]["text/plain"]
                        .as_str()
                        .unwrap_or("")
                        .to_string(),
                )),
                _ => None,
            })
            .collect()
    }

    /// The bridge keeps kernel sockets on one thread across restarts, settles lost cells on a failed restart, and runs normal cells cleanly (#1477).
    #[test]
    fn bridge_restart_and_normal_execution() {
        if !crate::proc::find::on_path("python3").is_some() {
            eprintln!("SKIPPED: python3 not on PATH");
            return;
        }
        // Single-threaded socket ownership across a restart.
        let (events, touched) = bridge_against_fake(&RUN_HANG_RESTART_RUN, false);
        assert_eq!(
            touched.len(),
            1,
            "threads that used the client: {touched:?}"
        );
        let readies = events
            .iter()
            .filter(|e| matches!(e, Event::Ready { .. }))
            .count();
        assert_eq!(readies, 2, "restart must announce new kernel: {events:?}");
        assert_eq!(
            done_status(&events, "b").as_deref(),
            Some("ok"),
            "{events:?}"
        );

        // Failed restart settles the runaway cell as error, reports the failure, and keeps serving.
        let (events, _) = bridge_against_fake(&RUN_HANG_RESTART_RUN, true);
        assert_eq!(
            done_status(&events, "h").as_deref(),
            Some("error"),
            "the runaway cell must not stay at In [*]: {events:?}"
        );
        assert!(
            events.iter().any(|e| matches!(
                e,
                Event::Error { message } if message.starts_with("restart:")
            )),
            "the failure is reported: {events:?}"
        );
        assert_eq!(
            done_status(&events, "b").as_deref(),
            Some("ok"),
            "{events:?}"
        );

        // Without a restart, cells finish ok with no errors.
        let (events, _) = bridge_against_fake(
            &[
                r#"{"op":"execute","id":"a","code":"x = 1"}"#,
                r#"{"op":"execute","id":"b","code":"y = 2"}"#,
            ],
            false,
        );
        assert_eq!(done_status(&events, "a").as_deref(), Some("ok"));
        assert_eq!(done_status(&events, "b").as_deref(), Some("ok"));
        assert!(
            !events.iter().any(|e| matches!(e, Event::Error { .. })),
            "{events:?}"
        );
    }

    /// The bridge translates display updates across cells, ignores unknown or cleared displays, and drops displays of forgotten runs (#1475).
    #[test]
    fn bridge_display_updates_clear_and_forget() {
        if !crate::proc::find::on_path("python3").is_some() {
            eprintln!("SKIPPED: python3 not on PATH");
            return;
        }
        // Display updates within the same cell and from a later cell.
        let stream = serde_json::json!(["stream", {"name": "stdout", "text": "done\n"}]);
        let a = emitting(
            "a",
            &[
                iopub("display_data", "download: 0%", Some("bar")),
                stream,
                iopub("update_display_data", "download: 50%", Some("bar")),
            ],
        );
        let b = emitting(
            "b",
            &[iopub(
                "update_display_data",
                "download: verified",
                Some("bar"),
            )],
        );
        let (events, _) = bridge_against_fake(&[&a, &b], false);
        assert_eq!(
            updates(&events),
            [
                ("a".to_string(), 0, "download: 50%".to_string()),
                ("a".to_string(), 0, "download: verified".to_string()),
            ],
            "{events:?}"
        );
        let first = events.iter().find_map(|e| match e {
            Event::Output { id, output } if id == "a" => Some(output.clone()),
            _ => None,
        });
        assert_eq!(first.unwrap()["data"]["text/plain"], "download: 0%");

        // Unknown and cleared displays produce no updates.
        let clear = serde_json::json!(["clear_output", {"wait": false}]);
        let cleared = emitting(
            "a",
            &[
                iopub("update_display_data", "ghost", Some("nobody")),
                iopub("display_data", "plain", None),
                iopub("display_data", "old", Some("gone")),
                clear,
                iopub("update_display_data", "new", Some("gone")),
            ],
        );
        let (events, _) = bridge_against_fake(&[&cleared], false);
        assert!(updates(&events).is_empty(), "{events:?}");
        assert_eq!(done_status(&events, "a").as_deref(), Some("ok"));

        // Forgetting a run drops its displays while leaving other runs' displays active.
        let fa = emitting("a", &[iopub("display_data", "a", Some("bar"))]);
        let fb = emitting("b", &[iopub("display_data", "b", Some("bar"))]);
        let forget = r#"{"op":"forget","ids":["a"]}"#;
        let fc = emitting("c", &[iopub("update_display_data", "new", Some("bar"))]);
        let (events, _) = bridge_against_fake(&[&fa, &fb, forget, &fc], false);
        assert_eq!(
            updates(&events),
            [("b".to_string(), 0, "new".to_string())],
            "{events:?}"
        );
    }

    /// A long Run All behind a silent cell: the bridge must not wait on
    /// iopub between queued requests, or each one costs the poll timeout
    /// and an Interrupt or Restart queued after them is held back.
    #[test]
    fn queued_requests_do_not_each_wait_on_a_silent_kernel() {
        if !crate::proc::find::on_path("python3").is_some() {
            eprintln!("SKIPPED: python3 not on PATH");
            return;
        }
        let mut requests: Vec<String> = (0..250)
            .map(|i| format!(r#"{{"op":"execute","id":"h{i}","code":"hang"}}"#))
            .collect();
        requests.push(r#"{"op":"execute","id":"a","code":"x = 1"}"#.into());
        let requests: Vec<&str> = requests.iter().map(String::as_str).collect();
        let start = std::time::Instant::now();
        let (events, _) = bridge_against_fake(&requests, false);
        let took = start.elapsed();
        assert_eq!(done_status(&events, "a").as_deref(), Some("ok"));
        // Waiting per queued cell would add 250 polls (5s) on top of the
        // helper's 0.8s pause.
        assert!(
            took < std::time::Duration::from_secs(3),
            "queued requests were slowed by iopub polls: {took:?}"
        );
    }

    /// The bridge lists installed kernels, reports missing kernels without starting, and starts installed kernels directly (#1377).
    #[test]
    fn bridge_kernelspec_listing_missing_and_installed() {
        if !crate::proc::find::on_path("python3").is_some() {
            eprintln!("SKIPPED: python3 not on PATH");
            return;
        }
        let (events, _) = bridge_run("--list", &[], false, true);
        assert_eq!(events, [Event::Specs { specs: installed() }]);

        let (events, _) = bridge_run(
            "conda-env-ds-py",
            &[r#"{"op":"execute","id":"a","code":"x = 1"}"#],
            false,
            true,
        );
        assert_eq!(
            events,
            [Event::Missing {
                kernel: "conda-env-ds-py".into(),
                specs: installed(),
            }],
            "no kernel is started and nothing runs"
        );

        let (events, _) = bridge_run(
            "python3",
            &[r#"{"op":"execute","id":"a","code":"x = 1"}"#],
            false,
            true,
        );
        assert!(
            matches!(events.first(), Some(Event::Ready { .. })),
            "{events:?}"
        );
        assert!(
            !events.iter().any(|e| matches!(e, Event::Missing { .. })),
            "{events:?}"
        );
        assert_eq!(done_status(&events, "a").as_deref(), Some("ok"));
    }

    /// #971: thousands of streamed `print(..., flush=True)` outputs coalesce
    /// into a single stream entry in one parse/serialize pass (keeping
    /// `update_display_data` indices aligned and avoiding O(n²) re-parsing).
    #[test]
    fn streamed_outputs_coalesce_in_place_and_keep_display_indices_aligned() {
        let mut run = run_without_kernel();
        let cell = code_cell(NB, 1).unwrap();
        let doc = apply(NB, &cell, CellEdit::Begin).unwrap();
        run.execute(cell);
        let id = run.pending[0].0.clone();

        // Simulate 2,000 stdout stream chunks (including partial lines without
        // trailing `\n`), followed by stderr, followed by an updatable display.
        let mut events = Vec::with_capacity(2_005);
        for i in 0..2_000 {
            let text = if i % 2 == 0 {
                format!("{i}:")
            } else {
                String::from("ok\n")
            };
            events.push(Event::Output {
                id: id.clone(),
                output: serde_json::json!({
                    "output_type": "stream",
                    "name": "stdout",
                    "text": text,
                }),
            });
        }
        events.push(Event::Output {
            id: id.clone(),
            output: serde_json::json!({
                "output_type": "stream",
                "name": "stderr",
                "text": "warn\n",
            }),
        });
        events.push(Event::Output {
            id: id.clone(),
            output: display("step 0"),
        });

        // First tick. The application will save this state to the buffer,
        // then keep the parsed copy while the revision is current.
        run.backlog = events;
        let mut mid = run.document((9, 0), || doc);
        assert!(run.fold_into(&mut mid).0);
        let cached_outputs = mid["cells"][1]["outputs"].as_array().unwrap();
        assert_eq!(
            cached_outputs.len(),
            3,
            "stdout coalesced into 1 entry + stderr + display: {cached_outputs:?}"
        );
        assert_eq!(cached_outputs[0]["text"].as_array().unwrap().len(), 1_000);
        assert_eq!(cached_outputs[0]["text"][0], "0:ok\n");
        assert_eq!(cached_outputs[0]["text"][999], "1998:ok\n");

        run.remember((9, 1), mid);
        // Tick 2 updates the display at its coalesced index.
        run.backlog = vec![
            Event::Update {
                id: id.clone(),
                index: 2,
                output: display("step 100"),
            },
            Event::Done {
                id,
                execution_count: Some(1),
                status: "ok".into(),
            },
        ];
        let mut parsed = run.document((9, 1), || panic!("reparsed an unchanged notebook"));
        assert!(run.fold_into(&mut parsed).0);
        let outs = parsed["cells"][1]["outputs"].as_array().unwrap();
        assert_eq!(outs.len(), 3);
        assert_eq!(outs[2]["data"]["text/plain"][0], "step 100");
        assert_eq!(parsed["cells"][1]["execution_count"], 1);
    }

    /// #971 + #1475: bridge keeps `display_id` output indices aligned with
    /// croft's coalesced stream entries so `update_display_data` after many
    /// `print` calls still replaces the right output.
    #[test]
    fn bridge_display_index_matches_coalesced_stream_outputs() {
        if !crate::proc::find::on_path("python3").is_some() {
            eprintln!("SKIPPED: python3 not on PATH");
            return;
        }
        let s1 = serde_json::json!(["stream", {"name": "stdout", "text": "a\n"}]);
        let s2 = serde_json::json!(["stream", {"name": "stdout", "text": "b\n"}]);
        let s3 = serde_json::json!(["stream", {"name": "stdout", "text": "c\n"}]);
        let a = emitting(
            "a",
            &[
                s1,
                s2,
                s3,
                iopub("display_data", "0%", Some("bar")),
                iopub("update_display_data", "100%", Some("bar")),
            ],
        );
        let (events, _) = bridge_against_fake(&[&a], false);
        assert_eq!(
            updates(&events),
            vec![("a".into(), 1, "100%".into())],
            "three consecutive stdout streams coalesce to index 0, so display lands at index 1: {events:?}"
        );
    }

    /// #972: `\r` rewinds to line start, `\r\n` stays a newline, trailing `\r`
    /// survives across streaming chunks until overwritten or finalized, and
    /// `\b` deletes only visible characters without corrupting ANSI escapes.
    #[test]
    fn collapse_stream_text_handles_cr_lf_backspace_and_ansi() {
        assert_eq!(
            collapse_stream_text("\rprogress 0%\rprogress 50%\rprogress 100%\n", false),
            "progress 100%\n"
        );
        assert_eq!(
            collapse_stream_text("hello\r\nworld\r\n", true),
            "hello\nworld\n"
        );
        assert_eq!(collapse_stream_text("step 1\r", false), "step 1\r");
        assert_eq!(collapse_stream_text("step 1\r", true), "step 1");
        assert_eq!(collapse_stream_text("step 1\rstep 2\r", false), "step 2\r");
        assert_eq!(collapse_stream_text("step 2\r\n", false), "step 2\n");
        assert_eq!(collapse_stream_text("abc\x08d", true), "abd");
        assert_eq!(collapse_stream_text("a\nb\x08\x08c", true), "a\nc");
        assert_eq!(
            collapse_stream_text("\x1b[32mab\x1b[0m\x08c", true),
            "\x1b[32ma\x1b[0mc"
        );
        assert_eq!(
            collapse_stream_text("done\r\x1b[0m\n", true),
            "done\x1b[0m\n"
        );
        assert_eq!(
            collapse_stream_text("\x1b[32mresult\r\x1b[0m", true),
            "\x1b[32mresult\x1b[0m"
        );
        assert_eq!(
            collapse_stream_text("\x1b[32mstep 1\r\x1b[33mstep 2\n", true),
            "\x1b[33mstep 2\n"
        );
        assert_eq!(
            collapse_stream_text("done\r\x1b[0m", false),
            "done\r\x1b[0m"
        );
        assert_eq!(
            collapse_stream_text("old\r\x1b[31mnew\x08!\n", true),
            "\x1b[31mne!\n"
        );
    }

    /// Controls that straddle packets affect only the open line. The
    /// ordinary fast path must keep all earlier lines untouched (#971).
    #[test]
    fn stream_controls_split_between_chunks_preserve_complete_lines() {
        let mut lines = serde_json::json!(["start\n"]);
        for chunk in [
            "keep\r",
            "\n",
            "overwrite\r",
            "café",
            "\x08e",
            "\n",
            "終わり",
        ] {
            append_stream_text(&mut lines, chunk);
        }
        assert_eq!(
            lines,
            serde_json::json!(["start\n", "keep\n", "cafe\n", "終わり"])
        );
    }

    /// #972 + #1475: consecutive stream outputs of the same name merge into
    /// one collapsed output, different stream names stay separate, and the
    /// bridge keeps `update_display_data` indices aligned after merged streams.
    #[test]
    fn stream_outputs_merge_consecutively_and_keep_display_update_indices_aligned() {
        let cell = code_cell(NB, 1).unwrap();
        let mut doc = apply(NB, &cell, CellEdit::Begin).unwrap();
        for chunk in ["\rprogress 0%", "\rprogress 50%", "\rprogress 100%", "\n"] {
            doc = apply(
                &doc,
                &cell,
                CellEdit::Output(serde_json::json!({
                    "output_type": "stream",
                    "name": "stdout",
                    "text": chunk,
                })),
            )
            .unwrap();
        }
        doc = apply(
            &doc,
            &cell,
            CellEdit::Output(serde_json::json!({
                "output_type": "stream",
                "name": "stderr",
                "text": "warn\r",
            })),
        )
        .unwrap();
        doc = apply(&doc, &cell, CellEdit::Done(Some(1))).unwrap();
        let parsed: Value = serde_json::from_str(&doc).unwrap();
        let outs = parsed["cells"][1]["outputs"].as_array().unwrap();
        assert_eq!(outs.len(), 2, "{outs:?}");
        assert_eq!(outs[0]["name"], "stdout");
        assert_eq!(outs[0]["text"], serde_json::json!(["progress 100%\n"]));
        assert_eq!(outs[1]["name"], "stderr");
        assert_eq!(outs[1]["text"], serde_json::json!(["warn"]));

        if !crate::proc::find::on_path("python3").is_some() {
            return;
        }
        let s1 = serde_json::json!(["stream", {"name": "stdout", "text": "\rstep 1"}]);
        let s2 = serde_json::json!(["stream", {"name": "stdout", "text": "\rstep 2\n"}]);
        let a = emitting(
            "a",
            &[
                s1,
                s2,
                iopub("display_data", "v1", Some("bar")),
                iopub("update_display_data", "v2", Some("bar")),
            ],
        );
        let (events, _) = bridge_run("python3", &[&a], false, true);
        let update_idx = events.iter().find_map(|e| match e {
            Event::Update { id, index, .. } if id == "a" => Some(*index),
            _ => None,
        });
        assert_eq!(
            update_idx,
            Some(1),
            "display_data after two merged stdout chunks is at index 1, not 2: {events:?}"
        );
    }

    /// #972 end-to-end through `assets/jupyter/bridge.py`: `input_request` on
    /// stdin emits `Event::Input`, and `input_reply` unblocks the cell.
    #[test]
    fn bridge_forwards_stdin_input_request_and_sends_input_reply() {
        if !crate::proc::find::on_path("python3").is_some() {
            eprintln!("SKIPPED: python3 not on PATH");
            return;
        }
        let (events, _) = bridge_run(
            "python3",
            &[
                r#"{"op":"execute","id":"a","code":"ask:your name? "}"#,
                r#"{"op":"input_reply","id":"a","value":"ada"}"#,
            ],
            false,
            true,
        );
        assert!(
            events.contains(&Event::Input {
                id: "a".into(),
                prompt: "your name? ".into(),
                password: false,
            }),
            "bridge must forward input_request as Event::Input: {events:?}"
        );
        assert!(
            events.iter().any(|e| matches!(
                e,
                Event::Output { id, output }
                    if id == "a" && output["text"] == "got:ada\n"
            )),
            "bridge must forward input_reply to kc.input(): {events:?}"
        );
        assert_eq!(done_status(&events, "a").as_deref(), Some("ok"));
    }
}

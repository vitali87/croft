//! A single debug session: the lifecycle state machine over a [`DapTransport`].
//!
//! DAP is event-driven, so the session is too. The app calls [`DapSession::poll`]
//! once per frame; it drains every message the adapter has sent, advances the
//! handshake (`initialize` → on the `initialized` event push breakpoints +
//! `configurationDone` → run), and returns the user-facing [`DapEvent`]s the app
//! reacts to (stop-line highlight, output, teardown).
//!
//! The wire bodies are built and read as `serde_json::Value` rather than a large
//! vendored type set: the message surface croft drives is small, and the request
//! builders + the event classifier — the parts worth locking down — are pure and
//! unit-tested below.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde_json::{Value, json};

use super::transport::DapTransport;

mod breakpoints;
mod child_sessions;
mod completions;
mod events;
mod exceptions;
mod inspection;
mod launch;
mod messages;
mod running_set;
mod start_requests;
mod stepping;
use breakpoints::*;
pub use child_sessions::RunInTerminalRequest;
use child_sessions::*;
pub use completions::Completion;
use completions::*;
pub use events::output_is_user_visible;
use events::*;
use exceptions::*;
pub use inspection::inline_locals;
use inspection::*;
#[cfg(test)]
use launch::*;
pub use running_set::ConsoleStream;
pub use running_set::DebugSessions;
pub use start_requests::AdapterKind;
pub use start_requests::delve_test_request;
pub use start_requests::delve_zero_config_request;
pub use start_requests::is_rust_lldb_target;
pub use start_requests::launch_request;
pub use start_requests::lldb_launch_request;
pub use start_requests::lldb_test_launch_request;
pub use start_requests::pytest_debug_launch_request;
pub use start_requests::rust_lldb_init_commands;
pub use start_requests::with_lldb_init_commands;
use start_requests::*;
pub use stepping::GotoTargetsAsk;
pub use stepping::StepInTargetsAsk;
use stepping::*;

/// Where a session is in its lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionPhase {
    /// `initialize` sent, awaiting the `initialized` event.
    Initializing,
    /// Breakpoints pushed + `configurationDone` sent; debuggee running.
    Running,
    /// Stopped at a breakpoint / step / exception.
    Stopped,
    /// Adapter reported the debuggee exited or the session ended.
    Terminated,
}

/// A user-facing event distilled from a raw DAP message, for the app to act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DapEvent {
    /// Adapter is ready for configuration (breakpoints). Handled internally,
    /// surfaced for visibility/tests.
    Initialized,
    /// Execution stopped; `thread_id` is the stopped thread, `reason` e.g.
    /// `breakpoint` / `step` / `exception`.
    Stopped { thread_id: i64, reason: String },
    /// Execution resumed.
    Continued,
    /// Program / debug console output.
    Output { category: String, text: String },
    /// The debuggee process exited.
    Terminated,
    /// The adapter reported updated breakpoint verification (from a
    /// `setBreakpoints` response or a `breakpoint` event). The app refreshes the
    /// gutter so unverified breakpoints render hollow.
    BreakpointsUpdated,
    /// The call stack, scopes, or variables changed (a `stackTrace`/`scopes`/
    /// `variables` response landed). The app refreshes the Call Stack / Variables
    /// panels.
    InspectionUpdated,
    /// An `evaluate` request resolved. `context` is the request context
    /// (`repl` / `watch` / `hover`), `expression` the input, `result` the value,
    /// and `variables_ref` is non-zero when the result is an expandable
    /// structured value (#1405).
    Evaluated {
        context: String,
        expression: String,
        result: String,
        /// False when the adapter rejected the expression (`success: false`),
        /// so a watch row can render `<not available>` instead of the error.
        success: bool,
        /// Non-zero when the adapter returned a `variablesReference` whose
        /// children can be fetched with a `variables` request (#1405).
        variables_ref: i64,
    },
    /// Suggestions for the Debug Console. The prompt discards the response
    /// if the user edited the text or moved the caret in the meantime.
    Completions {
        request_seq: i64,
        items: Vec<Completion>,
    },
    /// A `setVariable` or `setExpression` request resolved (#976).
    VariableSet {
        name: String,
        value: String,
        error: Option<String>,
    },
    /// What an `exception` stop threw (#864), from the `exceptionInfo`
    /// response: `ModuleNotFoundError: No module named 'requests'`.
    ExceptionInfo { summary: String },
    /// The calls on the paused line that Step Into Target can enter (#1543),
    /// from a `stepInTargets` response: `(targetId, label)` in the
    /// adapter's order, tagged with the inspection that asked for them so a
    /// stale reply cannot step a newer stop. Empty when the line makes no
    /// call it can name.
    StepInTargets {
        targets: Vec<(i64, String)>,
        inspection: u64,
    },
    /// `gotoTargets` returned no target for `line` (or the adapter refused
    /// `goto`), so execution stayed where it was (#1403).
    GotoRejected { line: u32 },
    /// The adapter sent a `runInTerminal` reverse request asking croft to run
    /// the debuggee in a terminal pane so interactive stdin works (#1032).
    RunInTerminal(RunInTerminalRequest),
}

/// A breakpoint to set on a source line, with an optional `condition` (a boolean
/// expression the adapter evaluates; the breakpoint only pauses when it's true)
/// and an optional `log_message` (a logpoint: the adapter interpolates and
/// prints the text instead of pausing). The two are independent DAP fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceBreakpoint {
    pub line: u32,
    pub condition: Option<String>,
    pub log_message: Option<String>,
    /// DAP `hitCondition` (#611): pause only once the line has been hit
    /// this many times (the adapter's syntax, e.g. `5` or `>= 5`).
    pub hit_condition: Option<String>,
}

impl SourceBreakpoint {
    pub fn plain(line: u32) -> Self {
        Self {
            line,
            condition: None,
            log_message: None,
            hit_condition: None,
        }
    }
}

/// One frame of the call stack: the adapter's frame `id` (used for `scopes`), the
/// display `name`, and the source location (None for frames with no source, e.g.
/// native frames).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackFrame {
    pub id: i64,
    pub name: String,
    pub path: Option<PathBuf>,
    pub line: usize,
}

/// A variable container for a frame (e.g. "Locals", "Globals"). `variables_ref`
/// is fed to a `variables` request to fetch its members.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scope {
    pub name: String,
    pub variables_ref: i64,
    /// The adapter marked it `expensive` (js-debug's Global, #1421): its
    /// variables are fetched only once the user opens it.
    pub expensive: bool,
}

/// A single variable. `variables_ref > 0` means it is expandable (its children
/// are fetched with a further `variables` request on that reference).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Variable {
    pub name: String,
    pub value: String,
    pub type_name: String,
    pub variables_ref: i64,
    /// The adapter's `evaluateName` (#1546): an expression that evaluates
    /// to this variable from the frame, such as `obj.items[0]`. What Copy
    /// as Expression copies and Add to Watch watches. None when the adapter
    /// sends none (a synthetic row, or an adapter that doesn't know one).
    pub evaluate_name: Option<String>,
}

/// The container and optional source expression of a variable in a particular
/// paused frame. Adapters can reuse the same ids on the very next stop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VariableTarget {
    pub name: String,
    parent_ref: i64,
    expression: Option<String>,
    inspection: u64,
}

/// One running debug session.
pub struct DapSession {
    transport: DapTransport,
    /// vscode-js-debug child session. js-debug is multi-session: the `transport`
    /// (parent) bootstraps and, via a `startDebugging` reverse request, asks us
    /// to open this second connection to the same server; the child is where
    /// breakpoints bind and execution stops. `None` for debugpy / lldb-dap and
    /// until the parent requests it.
    child: Option<DapTransport>,
    /// For a js-debug session, the `host:port` of the debug server so the child
    /// connection can be opened on demand. `None` for stdio adapters.
    js_server: Option<(String, u16)>,
    pub phase: SessionPhase,
    /// Why the adapter refused the `launch` or `attach` request, when it
    /// did (#264): delve rejecting a Go too old for it, say. The session
    /// ends with it rather than waiting in Initializing for an
    /// `initialized` that will never come.
    pub launch_error: Option<String>,
    /// Breakpoints to push once the adapter is `initialized`, keyed by absolute
    /// file path (with optional per-breakpoint conditions).
    breakpoints: BTreeMap<PathBuf, Vec<SourceBreakpoint>>,
    /// Thread id reported by the most recent `stopped` event.
    pub stopped_thread: Option<i64>,
    /// Every thread (goroutine, under delve) at the last stop, as `(id,
    /// name)` in the adapter's order (#264). Refreshed at each stop.
    pub threads: Vec<(i64, String)>,
    /// File + 1-based line the debugger is paused on, resolved from the
    /// `stackTrace` response that follows each `stopped` event. Cleared on
    /// resume/terminate.
    pub current_location: Option<(PathBuf, usize)>,
    /// Per-file set of breakpoint lines the adapter reported as NOT verified
    /// (could not bind). Updated from `setBreakpoints` responses and `breakpoint`
    /// events; the editor renders these hollow so the user sees they are inert.
    pub unverified_breakpoints: BTreeMap<PathBuf, std::collections::BTreeSet<usize>>,
    /// Full call stack at the current stop (top frame first), from the
    /// `stackTrace` response. Empty while running.
    pub stack_frames: Vec<StackFrame>,
    /// Scopes (Locals / Globals) of the selected frame.
    pub scopes: Vec<Scope>,
    /// The expensive scopes the user opened (#1421), each keyed by its name
    /// and its ordinal among the scopes of that name, so two scopes sharing
    /// a name open separately. They stay open, and are fetched, at every
    /// later stop, as in VS Code; the others stay collapsed and cost nothing.
    pub open_expensive_scopes: std::collections::BTreeSet<(String, usize)>,
    /// Variables keyed by `variablesReference`: the entry for a scope's ref holds
    /// that scope's members; expanding a variable adds its ref's children here.
    pub variables: BTreeMap<i64, Vec<Variable>>,
    /// Frame whose scopes/variables are currently loaded (top frame by default).
    pub selected_frame: Option<i64>,
    /// In-flight `variables` requests: request `seq` -> the `variablesReference`
    /// it asked for, so the response (which echoes only `request_seq`) can be
    /// filed under the right reference.
    pending_var_refs: std::collections::HashMap<i64, i64>,
    /// In-flight `evaluate` requests: request `seq` -> (context, expression, inspection), so
    /// the response can be turned into an [`DapEvent::Evaluated`].
    pending_evals: std::collections::HashMap<i64, (String, String, u64)>,
    /// Only the latest completion request for this frame can open the list.
    pending_completion: Option<i64>,
    /// Adapters such as debugpy and vscode-js-debug emit zero-based
    /// `CompletionItem.start` offsets even when `columnsStartAt1` is true.
    zero_based_completions: bool,
    /// Distinguishes frames, including across simultaneous debug sessions.
    inspection: u64,
    pending_scopes: Option<i64>,
    pending_sets: std::collections::HashMap<i64, VariableTarget>,
    /// Re-evaluate watches once per frame, not for each variables response.
    watches_dirty: bool,
    /// The `seq` of the `exceptionInfo` request the current exception stop
    /// sent (#864). Only its reply names what was thrown: a resume, a newer
    /// stop or the end of the session clears it, so a reply that lands
    /// after the program moved on is dropped instead of labelling it.
    exception_info_seq: Option<i64>,
    /// The `stepInTargets` request `(seq, inspection)` awaiting its answer
    /// (#1543), so a reply for a superseded stop, frame, or overlapping jump
    /// is dropped.
    step_in_targets_pending: Option<(i64, u64)>,
    /// The in-flight `gotoTargets` request `(seq, 1-based line)` awaiting its
    /// answer (#1403), cleared on resume/stop/frame change so stale replies
    /// are dropped.
    goto_targets_pending: Option<(i64, u32)>,
    /// Lifecycle of a sent `goto` request (#1403), kept separate from frame
    /// selection (`load_frame`) so switching stack frames neither drops a late
    /// refusal nor allows overlapping jumps/runs before the new stop arrives.
    goto_state: GotoState,
    /// Active exception-breakpoint filter ids (debugpy: `raised`, `uncaught`;
    /// js-debug: `all`, `uncaught`; lldb-dap: `cpp_throw`, …). Sent on
    /// `initialized` and whenever toggled. Defaults to `uncaught` so an
    /// unhandled exception pauses the debugger instead of silently exiting;
    /// once the adapter lists its own filters (#1426) only the ones it
    /// offers are kept, plus those it turns on by default.
    pub exception_filters: Vec<String>,
    /// Break on Raised Exceptions toggled before the adapter answered
    /// `initialize` (#1426): the filter ids are not known yet, so the wanted
    /// state waits here and is translated once the capabilities arrive.
    pending_raised: Option<bool>,
    /// Most recently seen thread id (from `thread`/`stopped` events). Used to
    /// target `pause` while the program is running and `stopped_thread` is None.
    known_thread: Option<i64>,
    /// The adapter's `initialize` capabilities (#611), `Null` until it
    /// answers; gates the breakpoint kinds it does not implement.
    pub capabilities: Value,
    /// Function breakpoints (#611), sent on `initialized` and on change.
    pub function_breakpoints: Vec<String>,
    /// Run to Cursor's temporary breakpoint (#611): sent alongside the
    /// file's own set, and withdrawn at the next stop, whatever caused it.
    run_to: Option<(PathBuf, u32)>,
    /// Data breakpoints (#611): (data id, label) for each "break when this
    /// value changes", and the `dataBreakpointInfo` requests in flight.
    pub data_breakpoints: Vec<(String, String)>,
    pending_data_info: std::collections::HashMap<i64, String>,
    /// The session attached to a process croft did not start, so ending
    /// it must leave that process running.
    attached: bool,
    /// The adapter's launch directory, only for a locally launched program
    /// configured to use a terminal. Attach targets cannot run local commands.
    terminal_root: Option<PathBuf>,
    /// The panes opened for this session's `runInTerminal` requests, by
    /// [`uid`](PtyTerminal::uid): what is left to end once it is stopped,
    /// should its adapter not have.
    pub terminal_panes: Vec<u64>,
    /// How many js-debug child connections have been opened. A child is
    /// replaced by the next one, so its number names the connection.
    child_number: u64,
    /// The child whose messages [`poll`](Self::poll) is handling. The next
    /// one can open meanwhile, and `child_number` is then ahead of it.
    child_polled: u64,
    /// Whether the open child may ask for a terminal: it was started with a
    /// launch request, on a connection proven to reach croft's own server.
    child_gets_terminal: bool,
    /// For adapter-managed terminal I/O, keep the slave open between
    /// allocating the PTY and the program opening its standard streams.
    /// Dropping the debug session releases the lease, including on failure.
    pub terminal_slave: Option<Box<dyn portable_pty::SlavePty + Send>>,
    /// The primary root of the workspace it was started in. Marks and watch
    /// expressions of any other never reach it (#1049).
    pub workspace: Option<PathBuf>,
    /// Run Without Debugging (#1404): launched with DAP `noDebug: true`, so
    /// no line, function, data or exception breakpoints are pushed.
    pub no_debug: bool,
    /// Pytest test-debug session (#1397): auto-continue `SystemExit` stops in
    /// pytest's own entry point (`pytest/__main__.py` / `runpy`) instead of
    /// surfacing a second bogus pause after the failing test finishes.
    skip_pytest_system_exit: bool,
    /// Held `exception` stop while `skip_pytest_system_exit` waits for
    /// `stackTrace` and `exceptionInfo` to decide whether to auto-continue
    /// or surface the stop (#1397).
    pending_pytest_exception_stop: Option<PendingPytestExceptionStop>,
    /// Where delve built the program it launched (#1206). Declared after
    /// `transport`, so delve is gone before the folder is removed.
    build_dir: Option<DebugBuildDir>,
}

/// Lifecycle of a sent `goto` request (#1403): kept separate from frame
/// selection so switching stack frames neither drops a late refusal nor
/// permits overlapping jumps, steps, or Run to Cursor before the new stop.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum GotoState {
    #[default]
    Idle,
    /// `goto` request `seq` sent for 1-based `line`; awaiting response.
    AwaitingResponse { seq: i64, line: u32 },
    /// `goto` succeeded; awaiting the resulting `stopped` event.
    AwaitingStop,
}

/// An `exception` stop held briefly during a pytest debug session so croft can
/// inspect the top stack frame and exception type before deciding whether to
/// auto-continue pytest's exit `SystemExit` or surface the pause (#1397).
#[derive(Debug)]
pub(super) struct PendingPytestExceptionStop {
    pub(super) thread_id: i64,
    pub(super) stopped_hint: String,
    pub(super) stack_trace_seq: Option<i64>,
    pub(super) stack_received: bool,
    pub(super) exception_info_done: bool,
    pub(super) exception_summary: Option<String>,
    pub(super) exception_id: Option<String>,
}

/// A private temp folder for one delve session's build, removed with the
/// session however delve ended (#1206).
#[derive(Debug)]
pub struct DebugBuildDir(PathBuf);

impl DebugBuildDir {
    /// A fresh folder under the system temp dir. `create_dir` refuses one
    /// that already exists, so a path someone else planted is never used.
    pub fn create() -> std::io::Result<Self> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let dir = std::env::temp_dir().join(format!(
            "croft-dlv-{}-{}-{nanos}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&dir)?;
        Ok(Self(dir))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for DebugBuildDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(any(test, feature = "test-hooks"))]
pub mod tests {
    use super::{BTreeMap, DapSession, PathBuf, Value, json};

    /// A fake debug adapter (#611): logs every request it receives, one
    /// JSON object per line, to the path in argv[1]; advertises function and
    /// data breakpoints; stops once on configurationDone and again on each
    /// continue; answers dataBreakpointInfo with a data id.
    pub(super) const FAKE_DAP: &str = r#"
import json, sys
log = open(sys.argv[1], "a")
seq = [1000]
def read():
    length = None
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        line = line.strip()
        if not line:
            break
        if line.lower().startswith(b"content-length:"):
            length = int(line.split(b":")[1])
    return json.loads(sys.stdin.buffer.read(length))
def send(msg):
    seq[0] += 1
    msg["seq"] = seq[0]
    body = json.dumps(msg).encode()
    sys.stdout.buffer.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
    sys.stdout.buffer.flush()
def reply(req, body=None):
    send({"type": "response", "request_seq": req["seq"], "success": True,
          "command": req["command"], "body": body or {}})
def stopped():
    send({"type": "event", "event": "stopped", "body": {"reason": "breakpoint", "threadId": 1}})
while True:
    req = read()
    if req is None:
        break
    log.write(json.dumps({"command": req["command"], "arguments": req.get("arguments")}) + "\n")
    log.flush()
    c = req["command"]
    if c == "initialize":
        reply(req, {"supportsFunctionBreakpoints": True, "supportsDataBreakpoints": True,
                    "supportsHitConditionalBreakpoints": True})
        send({"type": "event", "event": "initialized"})
    elif c == "configurationDone":
        reply(req)
        stopped()
    elif c == "continue":
        reply(req)
        stopped()
    elif c == "dataBreakpointInfo":
        reply(req, {"dataId": "var:" + req["arguments"]["name"], "description": "x"})
    elif c == "disconnect":
        reply(req)
        break
    else:
        reply(req)
"#;

    /// Write a customized fake DAP script into `dir`, launch it, and poll until
    /// it pauses with at least one stack frame.
    pub(super) fn launch_fake_dap_paused(
        dir: &std::path::Path,
        script: &str,
    ) -> (PathBuf, DapSession) {
        let path = dir.join("fake_dap.py");
        std::fs::write(&path, script).unwrap();
        let log = dir.join("requests.jsonl");
        let mut session = DapSession::launch_with(
            "python3",
            &[path.display().to_string(), log.display().to_string()],
            dir,
            json!({"type": "request", "command": "launch", "arguments": {}}),
            BTreeMap::new(),
        )
        .expect("fake adapter spawns");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !(session.stopped_thread.is_some() && !session.stack_frames.is_empty()) {
            assert!(
                std::time::Instant::now() < deadline,
                "the fake never paused"
            );
            session.poll();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        (log, session)
    }

    /// Fake adapter advertising `supportsGotoTargetsRequest` (or not) and answering
    /// `gotoTargets` / `goto` with a `stopped` (`reason: "goto"`) event at line 7
    /// (#1403).
    pub fn goto_targets_session(
        supported: bool,
        empty_targets: bool,
    ) -> (tempfile::TempDir, PathBuf, PathBuf, DapSession) {
        let targets_json = if empty_targets {
            "[]"
        } else {
            r#"[{"id": 42, "label": "line 7", "line": 7}, {"id": 43, "label": "other"}]"#
        };
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("app.py");
        std::fs::write(&src, "a = 1\nb = 2\nc = 3\nd = 4\ne = 5\nf = 6\ng = 7\n").unwrap();
        let src_s = src.display().to_string().replace('\\', "\\\\");
        let handler = format!(
            r#"    elif c == "stackTrace":
        cur_line = globals().get("_goto_line", 1)
        reply(req, {{"stackFrames": [{{"id": 7, "name": "<module>", "line": cur_line, "column": 1, "source": {{"path": "{src_s}"}}}}], "totalFrames": 1}})
    elif c == "gotoTargets":
        line = req["arguments"]["line"]
        targets = [] if line == 5 else ([{{"id": 43}}] if line == 6 else {targets_json})
        reply(req, {{"targets": targets}})
    elif c == "goto":
        if req["arguments"]["targetId"] == 43:
            send({{"type":"response","request_seq":req["seq"],"command":c,"success":False,"message":"invalid jump"}})
        else:
            reply(req)
            globals()["_goto_line"] = 7
            send({{"type": "event", "event": "stopped", "body": {{"reason": "goto", "threadId": 1}}}})
    elif c == "dataBreakpointInfo":"#
        );
        let mut script = FAKE_DAP.replace("    elif c == \"dataBreakpointInfo\":", &handler);
        if supported {
            script = script.replace(
                r#""supportsHitConditionalBreakpoints": True"#,
                r#""supportsHitConditionalBreakpoints": True, "supportsGotoTargetsRequest": True"#,
            );
        }
        let (log, session) = launch_fake_dap_paused(tmp.path(), &script);
        (tmp, src, log, session)
    }

    /// Accept one connection within a bounded wait so a failed launch fails
    /// with a message, where a blocking `accept` would hang the server
    /// thread, and the test's `join` on it, forever.
    pub(super) fn accept_within(listener: &std::net::TcpListener) -> std::net::TcpStream {
        let budget = crate::test_budget::spawn_budget(std::time::Duration::from_secs(2));
        let started = std::time::Instant::now();
        listener.set_nonblocking(true).unwrap();
        loop {
            match listener.accept() {
                Ok((stream, _)) => {
                    stream.set_nonblocking(false).unwrap();
                    stream
                        .set_read_timeout(Some(std::time::Duration::from_secs(10)))
                        .unwrap();
                    return stream;
                }
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock && started.elapsed() < budget =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                Err(e) => {
                    panic!("no client connected to the stand-in DAP server in {budget:?}: {e}")
                }
            }
        }
    }

    /// The next `Content-Length`-framed DAP message on `reader`, or `None`
    /// once the client hangs up or goes quiet past the read timeout.
    pub(super) fn read_dap_message(reader: &mut impl std::io::BufRead) -> Option<Value> {
        let mut len = 0;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                return None;
            }
            if let Some(v) = line.trim().strip_prefix("Content-Length:") {
                len = v.trim().parse().ok()?;
            }
            if line.trim().is_empty() {
                break;
            }
        }
        let mut body = vec![0; len];
        reader.read_exact(&mut body).ok()?;
        serde_json::from_slice(&body).ok()
    }

    /// The first `n` DAP messages a client sends to a socket listening on a
    /// free port (#1417): a stand-in for `debugpy --listen`.
    pub fn listening_adapter(n: usize) -> (u16, std::thread::JoinHandle<Vec<Value>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let mut reader = std::io::BufReader::new(accept_within(&listener));
            std::iter::from_fn(|| read_dap_message(&mut reader))
                .take(n)
                .collect()
        });
        (port, handle)
    }

    /// The first `n` DAP messages a client sends to a socket listening on a
    /// free port (#1418): a stand-in for `dlv --headless --listen`.
    pub fn headless_delve(n: usize) -> (u16, std::thread::JoinHandle<Vec<Value>>) {
        listening_adapter(n)
    }
}

#[cfg(test)]
mod session_set_tests;

#[cfg(test)]
#[path = "session/tests.rs"]
mod unit_tests;

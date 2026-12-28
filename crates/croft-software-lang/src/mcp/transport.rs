//! MCP wire transport: JSON-RPC 2.0 over newline-delimited JSON (NDJSON).
//!
//! Each message is one compact JSON object on its own line: `<json>\n`. The MCP
//! stdio spec requires messages to be newline-delimited and to contain no
//! embedded newlines, which `serde_json::to_vec` satisfies for free (compact
//! output never emits a bare newline). This is strictly simpler than the DAP
//! `Content-Length` framer — there is no header to parse, just split on `\n`.
//!
//! Like the DAP transport this is deliberately blocking + thread-based (not
//! tokio): an MCP server is a single stdio child, so one reader thread that
//! frames stdout lines into an mpsc channel — plus a writer thread, so a server
//! that stops reading its stdin never blocks a caller past its own deadline — is
//! the simplest correct shape. The server's stderr is drained on its own
//! thread into a bounded tail, never treated as an error (the spec reserves
//! stderr for free-form server logging), but read back to say why a server
//! that exited without answering died.

use std::collections::BTreeMap;
use std::io::{BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde_json::Value;

/// Frame one JSON-RPC message for the wire: compact JSON followed by `\n`.
pub fn encode(message: &Value) -> Vec<u8> {
    let mut out = serde_json::to_vec(message).unwrap_or_default();
    out.push(b'\n');
    out
}

/// Incremental NDJSON decoder: feed it bytes as they arrive off the server's
/// stdout and drain whole messages. Tolerates a line split across reads and
/// several lines in one read. A line that is not valid JSON is skipped (server
/// noise on stdout), not fatal.
#[derive(Default)]
pub struct LineDecoder {
    buf: Vec<u8>,
    /// How much of `buf` is known to hold no newline.
    searched: usize,
}

/// The longest line a server may send. One that goes on past it is not
/// answering, and croft does not hold all it sends.
const MAX_MESSAGE_BYTES: usize = 64 * 1024 * 1024;

impl LineDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether the line that is still coming in is too long to be a message.
    fn is_overlong(&self) -> bool {
        self.buf.len() > MAX_MESSAGE_BYTES
    }

    /// Append freshly-read bytes to the internal buffer.
    pub fn feed(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    /// Pop the next complete line parsed as JSON, or `None` if no full line is
    /// buffered yet. Call in a loop after each [`feed`](Self::feed). Skips blank
    /// lines and lines that fail to parse (returns the next valid one, or `None`).
    pub fn next_message(&mut self) -> Option<Value> {
        loop {
            let Some(nl) = self.buf[self.searched..].iter().position(|&b| b == b'\n') else {
                self.searched = self.buf.len();
                return None;
            };
            let nl = std::mem::take(&mut self.searched) + nl;
            let line: Vec<u8> = self.buf.drain(..=nl).collect();
            let trimmed = &line[..line.len() - 1]; // drop the '\n'
            if trimmed.iter().all(|b| b.is_ascii_whitespace()) {
                continue; // blank keep-alive line
            }
            if let Ok(value) = serde_json::from_slice::<Value>(trimmed) {
                return Some(value);
            }
            // Non-JSON line on stdout: skip it and try the next line.
        }
    }
}

/// How long shutdown waits for the server to exit on its own after stdin
/// closes, before the SIGKILL backstop. EOF on stdin is a stdio MCP server's
/// cue to clean up and exit; a well-behaved one does so in milliseconds, and
/// the bound keeps one that ignores EOF from stalling the caller.
const SHUTDOWN_GRACE: Duration = Duration::from_millis(500);

/// How much of the end of a server's stderr is kept: enough for a Python
/// traceback, bounded so a chatty server costs nothing.
const STDERR_TAIL_BYTES: usize = 8 * 1024;

/// The last [`STDERR_TAIL_BYTES`] a server wrote to stderr, and whether the
/// stream has ended.
#[derive(Default)]
struct StderrTail {
    bytes: Vec<u8>,
    closed: bool,
}

/// The line that says why a server died: the last non-blank line of its
/// stderr tail (a Python traceback ends with the exception), cut to a
/// status-bar length. `None` when it wrote nothing.
pub fn last_stderr_line(tail: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(tail);
    let line = text.lines().map(str::trim).rfind(|l| !l.is_empty())?;
    Some(match line.char_indices().nth(200) {
        Some((cut, _)) => format!("{}…", &line[..cut]),
        None => line.to_string(),
    })
}

/// A running MCP server connection plus its message plumbing. Owns the child
/// process, a line-framed reader thread feeding `incoming`, and a thread that
/// writes its stdin.
pub struct McpTransport {
    child: Child,
    /// `None` once shutdown has closed the server's stdin.
    writer: Mutex<Option<Sender<Vec<u8>>>>,
    /// Set by shutdown: what is not written yet is not wanted any more.
    closing: Arc<AtomicBool>,
    /// Drained by the client: every decoded incoming message (responses,
    /// server-initiated notifications and requests alike).
    pub incoming: Receiver<Value>,
    /// The end of the server's stderr, kept by the drain thread.
    stderr_tail: Arc<Mutex<StderrTail>>,
}

impl McpTransport {
    /// Spawn `program args...` as an MCP server speaking NDJSON JSON-RPC on stdio.
    /// `env` is the explicit, least-privilege environment handed to the server
    /// (the host does not leak its whole environment). A reader thread frames
    /// stdout lines into `incoming` until the server exits.
    pub fn spawn(
        program: &str,
        args: &[String],
        cwd: &Path,
        env: &BTreeMap<String, String>,
    ) -> Result<McpTransport> {
        use std::os::unix::process::CommandExt;
        let mut cmd = Command::new(program);
        cmd.args(args)
            .current_dir(cwd)
            .env_clear()
            .envs(env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // Piped and drained on its own thread: a server logging over
            // ~64 KiB there (MCP puts logs on stderr) must never block on a
            // full pipe, and only the tail is kept to explain an exit.
            .stderr(Stdio::piped());
        // Detach into its own session before exec (mirrors the DAP transport):
        // a sidecar must never be able to touch croft's controlling tty. MCP
        // rides the piped stdio, so the detach loses nothing.
        //
        // SAFETY: `setsid` is async-signal-safe and the only call in the
        // pre-exec hook; the forked child is never a process-group leader, so
        // the call always succeeds.
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        let mut child = cmd
            .spawn()
            .with_context(|| format!("spawning MCP server `{program}`"))?;

        let stdin = child.stdin.take().context("MCP server stdin missing")?;
        let stdout = child.stdout.take().context("MCP server stdout missing")?;
        let stderr = child.stderr.take().context("MCP server stderr missing")?;
        let stderr_tail = Arc::new(Mutex::new(StderrTail::default()));
        let tail = Arc::clone(&stderr_tail);
        std::thread::Builder::new()
            .name("mcp-stderr".into())
            .spawn(move || stderr_loop(stderr, &tail))
            .context("spawning mcp-stderr thread")?;

        let (tx, rx): (Sender<Value>, Receiver<Value>) = std::sync::mpsc::channel();
        let tail = Arc::clone(&stderr_tail);
        std::thread::Builder::new()
            .name("mcp-reader".into())
            .spawn(move || reader_loop(stdout, tx, &tail))
            .context("spawning mcp-reader thread")?;

        let (writer, messages) = std::sync::mpsc::channel();
        let closing = Arc::new(AtomicBool::new(false));
        let unwanted = Arc::clone(&closing);
        std::thread::Builder::new()
            .name("mcp-writer".into())
            .spawn(move || writer_loop(stdin, messages, &unwanted))
            .context("spawning mcp-writer thread")?;

        Ok(McpTransport {
            child,
            writer: Mutex::new(Some(writer)),
            closing,
            incoming: rx,
            stderr_tail,
        })
    }

    /// Why the server stopped answering, for a request whose reply never
    /// came because stdout closed: the last line of its stderr (waiting up
    /// to `wait` for the drain thread to reach the end), or a plain "exited"
    /// when it wrote nothing (#1297).
    pub fn exit_reason(&self, wait: Duration) -> String {
        let deadline = Instant::now() + wait;
        loop {
            let tail = self
                .stderr_tail
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if tail.closed || Instant::now() >= deadline {
                return match last_stderr_line(&tail.bytes) {
                    Some(line) => format!("the server exited: {line}"),
                    None => String::from("the server exited before responding"),
                };
            }
            drop(tail);
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Whether the server's process is still there.
    pub fn is_running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    /// Write an already-built JSON-RPC message to the server. It is written on
    /// a thread of its own, so this returns also when the server is not reading.
    pub fn send(&self, message: &Value) -> Result<()> {
        let bytes = encode(message);
        let writer = self.writer.lock().expect("mcp writer mutex poisoned");
        let writer = writer.as_ref().context("MCP server stdin already closed")?;
        writer
            .send(bytes)
            .map_err(|_| std::io::Error::from(std::io::ErrorKind::BrokenPipe))
            .context("writing to MCP server")
    }

    /// Best-effort terminate the server. MCP's stdio shutdown is "close stdin,
    /// then signal": close stdin first so the server sees EOF and can exit on
    /// its own, give it [`SHUTDOWN_GRACE`] to do so, and only then fall back
    /// to SIGKILL. The writer must be closed explicitly here: as a struct field
    /// it would otherwise drop only after `Drop::drop` returns, i.e. after the
    /// kill, so the server was SIGKILLed without ever seeing EOF (#685).
    ///
    /// A message that is not wholly written by then never is: its caller has
    /// given up on it, so the server must not act on it.
    pub fn kill(&mut self) {
        self.closing.store(true, Ordering::Relaxed);
        self.writer
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let deadline = Instant::now() + SHUTDOWN_GRACE;
        while Instant::now() < deadline {
            match self.child.try_wait() {
                // Exited on EOF; `try_wait` has already reaped it.
                Ok(Some(_)) => return,
                Ok(None) => std::thread::sleep(Duration::from_millis(10)),
                Err(_) => break,
            }
        }
        let _ = self.child.kill();
        // Reaped, or every finished server lingers as a zombie.
        let _ = self.child.wait();
    }
}

impl Drop for McpTransport {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Write each message to the server's stdin, which closes when there are no more
/// to come, the server stops taking them or `closing` is set. Killing the server
/// ends a write that is stuck.
fn writer_loop(mut stdin: impl Write, messages: Receiver<Vec<u8>>, closing: &AtomicBool) {
    for bytes in messages {
        // A pipe takes a piece of this size whole, so a stuck write is at most
        // one piece, and `closing` stops the rest.
        for piece in bytes.chunks(512) {
            if closing.load(Ordering::Relaxed) || stdin.write_all(piece).is_err() {
                return;
            }
        }
        if stdin.flush().is_err() {
            return;
        }
    }
}

/// Read newline-framed messages off the server's stdout until EOF, forwarding
/// each to the client. Exits when the channel receiver is dropped, stdout
/// closes, or a message is too long, which goes to `tail` as the reason.
fn reader_loop<R: Read>(source: R, tx: Sender<Value>, tail: &Mutex<StderrTail>) {
    let mut reader = BufReader::new(source);
    let mut decoder = LineDecoder::new();
    let mut chunk = [0u8; 8192];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                decoder.feed(&chunk[..n]);
                while let Some(msg) = decoder.next_message() {
                    if tx.send(msg).is_err() {
                        return;
                    }
                }
                if decoder.is_overlong() {
                    let mut tail = tail
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    tail.bytes = b"its answer is too long".to_vec();
                    tail.closed = true;
                    return;
                }
            }
        }
    }
}

/// Drain the server's stderr until EOF, keeping only its last
/// [`STDERR_TAIL_BYTES`].
fn stderr_loop<R: Read>(mut source: R, tail: &Mutex<StderrTail>) {
    let mut chunk = [0u8; 8192];
    loop {
        let n = match source.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        let mut t = tail
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        t.bytes.extend_from_slice(&chunk[..n]);
        let over = t.bytes.len().saturating_sub(STDERR_TAIL_BYTES);
        t.bytes.drain(..over);
    }
    tail.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .closed = true;
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn encode_is_compact_json_terminated_by_a_single_newline() {
        let bytes = encode(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}));
        // Exactly one trailing newline, none embedded (the NDJSON invariant).
        assert_eq!(bytes.iter().filter(|&&b| b == b'\n').count(), 1);
        assert_eq!(*bytes.last().unwrap(), b'\n');
        let parsed: Value = serde_json::from_slice(&bytes[..bytes.len() - 1]).unwrap();
        assert_eq!(parsed["method"], "initialize");
    }

    #[test]
    fn decodes_a_single_line() {
        let mut d = LineDecoder::new();
        d.feed(&encode(&json!({"id": 1, "result": {}})));
        assert_eq!(d.next_message().unwrap()["id"], 1);
        assert!(d.next_message().is_none());
    }

    #[test]
    fn decodes_two_lines_in_one_feed() {
        let mut d = LineDecoder::new();
        let mut bytes = encode(&json!({"id": 1}));
        bytes.extend(encode(&json!({"id": 2})));
        d.feed(&bytes);
        assert_eq!(d.next_message().unwrap()["id"], 1);
        assert_eq!(d.next_message().unwrap()["id"], 2);
        assert!(d.next_message().is_none());
    }

    #[test]
    fn reassembles_a_line_split_across_feeds() {
        let bytes = encode(&json!({"method": "tools/list"}));
        let split = bytes.len() / 2;
        let mut d = LineDecoder::new();
        d.feed(&bytes[..split]);
        assert!(d.next_message().is_none(), "incomplete: nothing yet");
        d.feed(&bytes[split..]);
        assert_eq!(d.next_message().unwrap()["method"], "tools/list");
    }

    #[test]
    fn skips_blank_and_non_json_lines() {
        let mut d = LineDecoder::new();
        d.feed(b"\n");
        d.feed(b"not json at all\n");
        d.feed(&encode(&json!({"id": 7})));
        // The blank and the noise line are skipped; the valid message survives.
        assert_eq!(d.next_message().unwrap()["id"], 7);
        assert!(d.next_message().is_none());
    }

    #[test]
    fn a_server_logging_heavily_to_stderr_still_answers() {
        let cwd = std::env::temp_dir();
        let env = BTreeMap::new();
        let script = r#"head -c 300000 /dev/zero >&2; echo '{"jsonrpc":"2.0","id":1,"result":{}}'"#;
        let t = McpTransport::spawn("sh", &["-c".to_string(), script.to_string()], &cwd, &env)
            .expect("spawn stand-in server");
        let msg = t
            .incoming
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("the reply arrives past 300 KB of stderr");
        assert_eq!(msg["id"], 1);
    }

    /// A sidecar must not share croft's controlling terminal — `spawn` `setsid`s
    /// it into its own session. Assert the spawned child's session id differs
    /// from ours. (Spawns `sleep` as a stand-in server; the reader thread just
    /// hits EOF when it exits.)
    #[test]
    fn spawned_server_is_detached_into_its_own_session() {
        let cwd = std::env::temp_dir();
        let env = BTreeMap::new();
        let t = McpTransport::spawn("sleep", &["3".to_string()], &cwd, &env)
            .expect("spawn stand-in server");
        let child_pid = t.child.id() as libc::pid_t;
        // SAFETY: getsid is a pure query with no side effects.
        let child_sid = unsafe { libc::getsid(child_pid) };
        let our_sid = unsafe { libc::getsid(0) };
        assert!(child_sid > 0, "getsid(child) failed: {child_sid}");
        assert_ne!(
            child_sid, our_sid,
            "server must be in its own session, detached from croft's tty"
        );
    }

    /// #685: dropping the transport (what happens when a palette tool call
    /// finishes) must close the server's stdin BEFORE any signal, so a server
    /// whose cleanup runs on EOF gets to run it. The stand-in answers one line,
    /// then records reaching EOF in a marker file. The old shutdown SIGKILLed
    /// it first, so the marker never appeared.
    #[test]
    fn dropping_the_transport_closes_stdin_before_killing_the_server() {
        let dir = std::env::temp_dir().join(format!("croft-mcp-eof-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let marker = dir.join("saw-eof");
        let script = r#"while read -r _; do echo '{"jsonrpc":"2.0","id":1,"result":{}}'; done; echo eof > "$1""#;
        let args = [
            "-c".to_string(),
            script.to_string(),
            "sh".to_string(),
            marker.display().to_string(),
        ];
        let t = McpTransport::spawn("sh", &args, &dir, &BTreeMap::new())
            .expect("spawn stand-in server");
        t.send(&json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}))
            .unwrap();
        // The reply proves the server is up and blocked reading stdin.
        let reply = t
            .incoming
            .recv_timeout(crate::test_budget::spawn_budget(Duration::from_secs(2)))
            .expect("the stand-in server answers");
        assert_eq!(reply["id"], 1);

        drop(t);
        // `drop` returns only once the server is reaped, so any EOF cleanup
        // it ran has already happened.
        let saw_eof = marker.exists();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            saw_eof,
            "the server was killed without ever seeing stdin EOF"
        );
    }

    /// A message larger than the pipe holds, to a server that never reads it.
    #[test]
    fn a_server_that_does_not_read_blocks_neither_a_message_nor_the_shutdown() {
        let script = ["-c".to_string(), "exec sleep 30".to_string()];
        let t = McpTransport::spawn("sh", &script, &std::env::temp_dir(), &BTreeMap::new())
            .expect("spawn stand-in server");
        let started = Instant::now();
        t.send(&json!({ "id": 1, "params": "x".repeat(1 << 20) }))
            .unwrap();
        drop(t);
        assert!(started.elapsed() < Duration::from_secs(20));
    }

    /// A server that reads again once croft has given up gets no whole message
    /// to act on.
    #[test]
    fn a_message_given_up_on_is_not_delivered_at_shutdown() {
        let dir = tempfile::tempdir().unwrap();
        // It reads from the moment croft closes its stdin.
        let script =
            r#"until [ -e go ]; do sleep 0.01; done; wc -l > lines.tmp; mv lines.tmp lines"#;
        let args = ["-c".to_string(), script.to_string()];
        let env = BTreeMap::from([("PATH".to_string(), std::env::var("PATH").unwrap())]);
        let mut t = McpTransport::spawn("sh", &args, dir.path(), &env).unwrap();
        t.send(&json!({ "id": 1, "params": "x".repeat(1 << 20) }))
            .unwrap();
        t.send(&json!({ "id": 2 })).unwrap();
        t.closing.store(true, Ordering::Relaxed);
        t.writer.get_mut().unwrap().take();
        std::fs::write(dir.path().join("go"), "").unwrap();
        crate::test_budget::await_spawned(Duration::from_secs(2), "it reads to the end", || {
            dir.path().join("lines").exists()
        });
        let lines = std::fs::read_to_string(dir.path().join("lines")).unwrap();
        assert_eq!(lines.trim(), "0");
    }

    #[test]
    fn a_line_without_an_end_is_given_up_on() {
        let tail = Mutex::new(StderrTail::default());
        let (tx, rx) = std::sync::mpsc::channel();
        reader_loop(std::io::repeat(b' '), tx, &tail);
        assert!(rx.recv().is_err());
        let why = last_stderr_line(&tail.lock().unwrap().bytes);
        assert_eq!(why.as_deref(), Some("its answer is too long"));
    }

    /// #685 backstop: a server that ignores stdin EOF is still killed once the
    /// grace period runs out, so shutdown can never hang its caller.
    #[test]
    fn a_server_that_ignores_stdin_eof_is_still_killed() {
        let t = McpTransport::spawn(
            "sleep",
            &["30".to_string()],
            &std::env::temp_dir(),
            &BTreeMap::new(),
        )
        .expect("spawn stand-in server");
        let started = Instant::now();
        drop(t);
        let took = started.elapsed();
        let budget = SHUTDOWN_GRACE + crate::test_budget::spawn_budget(Duration::from_secs(2));
        assert!(
            took < budget,
            "shutdown took {took:?} (budget {budget:?}): the SIGKILL backstop did not fire"
        );
    }

    #[test]
    fn last_stderr_line_is_the_final_non_blank_line_cut_to_fit() {
        let tb = b"Traceback (most recent call last):\n  File \"x.py\", line 1\nImportError: no McpError\n\n";
        assert_eq!(
            last_stderr_line(tb).as_deref(),
            Some("ImportError: no McpError")
        );
        assert_eq!(last_stderr_line(b"\n  \n"), None);
        assert_eq!(last_stderr_line(b""), None);
        let long = "é".repeat(300);
        let cut = last_stderr_line(long.as_bytes()).unwrap();
        assert_eq!(cut.chars().count(), 201, "200 chars and an ellipsis");
        assert!(cut.ends_with('…'));
    }
}

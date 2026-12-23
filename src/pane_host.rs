//! A terminal pane's shell, held by a process of its own (#694).
//!
//! A pane's PTY normally belongs to the croft process, so when croft is
//! killed (the OOM killer's favourite, being the largest process) the master
//! closes and every shell and job in every pane dies with it. A pane host
//! holds one pane's PTY instead: croft becomes a client of it over a unix
//! socket, and a croft that dies leaves the host, the shell and its jobs
//! running for the next croft to reattach.
//!
//! It speaks [`crate::session_host`]'s framing (bytes and JSON controls) but
//! is its own, much smaller server: one pane, one client at a time (a new
//! client replaces the old, so a relaunched croft takes over from a hung
//! one), no participants or write control, and none of the croft-session
//! environment `session-host` sets up for a whole croft.
//!
//! # Reattaching shows the screen
//!
//! Output that arrives with no client attached would otherwise be lost, and
//! replaying raw bytes from some offset draws a screen that never existed
//! (see [`crate::rewind`]). So the host keeps a terminal model of its own,
//! fed every byte, and a client that connects is first sent that model's
//! state drawn afresh: scrollback, screen, the alternate screen when a
//! full-screen program has it, the input modes that change what keys send,
//! and the cursor. Live output follows in order.
//!
//! # Lifetime
//!
//! The host ends when its shell does. A client asks it to end the shell
//! with [`Control::Kill`] (closing the pane, or croft quitting normally);
//! disconnecting leaves it running. A host no client has attached to for
//! [`IDLE_LIMIT`] ends its shell, so hosts of a workspace never reopened do
//! not run forever.

use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use alacritty_terminal::Term;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::term::test::TermSize;
use alacritty_terminal::term::{Config, TermMode};
use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};
use anyhow::{Context, Result};
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};

use crate::session_host::{
    Control, Frame, FrameReader, Outbox, encode_bytes_frame, encode_control_frame, shutdown_now,
    spawn_writer,
};
use crate::widgets::terminal::VoidListener;

/// How long a host with no client keeps its shell before ending it.
pub const IDLE_LIMIT: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// Scrollback the host keeps for a reattaching client.
pub const SCROLLBACK_LINES: usize = 2000;

/// What starts a pane host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneSpec {
    pub socket: PathBuf,
    pub cwd: Option<PathBuf>,
    /// The shell's environment. [`spawn`] gives it to the host process,
    /// whose shell inherits it: never as arguments, which any user on the
    /// machine can read (`ps`), and the environment can hold tokens. When
    /// the host is run directly, `--env` adds to its own environment.
    pub env: Vec<(String, String)>,
    pub cols: u16,
    pub rows: u16,
    /// The shell (or program) and its arguments.
    pub argv: Vec<String>,
}

/// The `croft` arguments that run a pane host for `spec`.
pub fn host_argv(spec: &PaneSpec) -> Vec<String> {
    let mut argv = vec![
        String::from("pane-host"),
        String::from("--socket"),
        spec.socket.display().to_string(),
        String::from("--size"),
        format!("{}x{}", spec.cols, spec.rows),
    ];
    if let Some(cwd) = &spec.cwd {
        argv.push(String::from("--cwd"));
        argv.push(cwd.display().to_string());
    }
    argv.push(String::from("--"));
    argv.extend(spec.argv.iter().cloned());
    argv
}

/// Parse `--size`'s `COLSxROWS`.
pub fn parse_size(s: &str) -> Option<(u16, u16)> {
    let (c, r) = s.split_once('x')?;
    let (c, r) = (c.parse().ok()?, r.parse().ok()?);
    (c > 0 && r > 0).then_some((c, r))
}

/// Parse an `--env` `KEY=VALUE`.
pub fn parse_env(s: &str) -> Option<(String, String)> {
    let (k, v) = s.split_once('=')?;
    (!k.is_empty()).then(|| (k.to_string(), v.to_string()))
}

/// Environment variable passing an inherited pipe write fd from [`spawn`] to
/// [`serve`] so the parent wakes immediately once the host socket is listening
/// instead of sleep-polling `is_alive`. Removed before spawning the shell.
const READY_FD_ENV: &str = "CROFT_PANE_READY_FD";

/// Bounded capacity of the async terminal-model update queue. At 64 KiB max
/// per PTY read, 256 chunks cap worst-case queued bursts while allowing the PTY
/// pump to forward live output without waiting for VTE parsing.
const MODEL_QUEUE_CAPACITY: usize = 256;

/// Wait up to `timeout` for [`serve`] to signal readiness on `ready_r` (or
/// close the pipe on startup failure), avoiding fixed sleep-polling loops.
fn wait_for_ready_pipe(
    ready_r: &mut std::io::PipeReader,
    socket: &Path,
    timeout: Duration,
) -> Result<()> {
    let deadline = Instant::now() + timeout;
    let fd = ready_r.as_raw_fd();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            if crate::session::is_alive(socket) {
                return Ok(());
            }
            anyhow::bail!("the pane host did not start ({})", socket.display());
        }
        let timeout_ms = left.as_millis().clamp(1, i32::MAX as u128) as i32;
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `pfd` is a valid stack-allocated `pollfd` for 1 descriptor.
        let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
        if rc < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if rc == 0 {
            continue;
        }
        let mut byte = [0u8; 1];
        match ready_r.read(&mut byte) {
            Ok(1) => return Ok(()),
            Ok(0) => {
                if crate::session::is_alive(socket) {
                    return Ok(());
                }
                anyhow::bail!(
                    "the pane host exited before listening ({})",
                    socket.display()
                );
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            _ => break,
        }
    }
    if crate::session::is_alive(socket) {
        return Ok(());
    }
    anyhow::bail!("the pane host did not start ({})", socket.display())
}

/// Take ownership of the inherited readiness pipe fd from [`READY_FD_ENV`] if
/// present, immediately re-arming `FD_CLOEXEC` so the spawned shell never
/// inherits it.
fn take_ready_fd() -> Option<std::fs::File> {
    use std::os::fd::FromRawFd;
    let raw: libc::c_int = std::env::var(READY_FD_ENV).ok()?.trim().parse().ok()?;
    if raw < 3 {
        return None;
    }
    // SAFETY: `raw` was explicitly inherited via `READY_FD_ENV` from `spawn`
    // and is only valid if `F_GETFD` succeeds.
    let flags = unsafe { libc::fcntl(raw, libc::F_GETFD) };
    if flags < 0 {
        return None;
    }
    // SAFETY: Re-enable `FD_CLOEXEC` before spawning the user's shell so the
    // shell and its jobs never hold the parent's readiness pipe open.
    unsafe {
        libc::fcntl(raw, libc::F_SETFD, flags | libc::FD_CLOEXEC);
        Some(std::fs::File::from_raw_fd(raw))
    }
}

/// Start a detached host for `spec` (a new session, so it outlives this
/// process and its terminal) and wait for its socket to answer.
pub fn spawn(spec: &PaneSpec) -> Result<()> {
    let exe = std::env::current_exe().context("resolving croft binary path")?;
    let (mut ready_r, ready_w) = std::io::pipe().context("creating pane host readiness pipe")?;
    let ready_w_fd = ready_w.as_raw_fd();
    let mut cmd = std::process::Command::new(exe);
    cmd.args(host_argv(spec));
    if !spec.env.is_empty() {
        cmd.env_clear().envs(spec.env.iter().map(|(k, v)| (k, v)));
    }
    cmd.env(READY_FD_ENV, ready_w_fd.to_string());
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // SAFETY: `setsid` and `fcntl` are async-signal-safe; clearing `FD_CLOEXEC`
    // only in the child prevents unrelated concurrent spawns from inheriting
    // `ready_w`.
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(move || {
            libc::setsid();
            let flags = libc::fcntl(ready_w_fd, libc::F_GETFD);
            if flags >= 0 {
                libc::fcntl(ready_w_fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC);
            }
            Ok(())
        });
    }
    cmd.spawn().context("spawning pane host")?;
    drop(ready_w);
    wait_for_ready_pipe(&mut ready_r, &spec.socket, Duration::from_secs(5))
}

/// What the model has drawn, as bytes that draw it again on a blank
/// terminal of the same size: scrollback and screen rows with their colours,
/// or the alternate screen when a full-screen program holds it, then the
/// input modes that change what keys and the mouse send, then the cursor.
pub fn redraw(term: &Term<VoidListener>) -> Vec<u8> {
    let mut out = String::from("\x1b[0m\x1b[H\x1b[2J\x1b[3J");
    let alt = term.mode().contains(TermMode::ALT_SCREEN);
    let rows = crate::widgets::terminal::ansi_rows_from(
        term,
        if alt { 0 } else { term.grid().topmost_line().0 },
    );
    // Printing scrollback pushes it off the top into the client's own
    // scrollback, leaving the screen rows on screen, as they were.
    if alt {
        out.push_str("\x1b[?1049h\x1b[H\x1b[2J");
    }
    let last = rows.len().saturating_sub(1);
    for (i, (_, ansi, wraps)) in rows.iter().enumerate() {
        out.push_str(ansi);
        out.push_str("\x1b[0m");
        // A soft-wrapped row runs on into the next without a line break.
        if i < last && !wraps {
            out.push_str("\r\n");
        }
    }
    let mode = term.mode();
    for (flag, code) in [
        (TermMode::APP_CURSOR, "?1"),
        (TermMode::BRACKETED_PASTE, "?2004"),
        (TermMode::MOUSE_REPORT_CLICK, "?1000"),
        (TermMode::MOUSE_DRAG, "?1002"),
        (TermMode::MOUSE_MOTION, "?1003"),
        (TermMode::FOCUS_IN_OUT, "?1004"),
        (TermMode::SGR_MOUSE, "?1006"),
    ] {
        if mode.contains(flag) {
            out.push_str(&format!("\x1b[{code}h"));
        }
    }
    let p = term.grid().cursor.point;
    out.push_str(&format!("\x1b[{};{}H", p.line.0.max(0) + 1, p.column.0 + 1));
    if !mode.contains(TermMode::SHOW_CURSOR) {
        out.push_str("\x1b[?25l");
    }
    out.into_bytes()
}

struct Model {
    term: Term<VoidListener>,
    parser: Processor<StdSyncHandler>,
}

impl Model {
    fn new(cols: u16, rows: u16) -> Self {
        let cfg = Config {
            scrolling_history: SCROLLBACK_LINES,
            ..Config::default()
        };
        let size = TermSize::new(cols as usize, rows as usize);
        Self {
            term: Term::new(cfg, &size, VoidListener::default()),
            parser: Processor::new(),
        }
    }
}

/// Ordered commands processed by the dedicated model-updater thread so the PTY
/// pump can forward bytes to an attached client first without waiting on VTE
/// parsing, while [`ModelMsg::Redraw`] still observes every preceding chunk.
enum ModelMsg {
    Bytes(Vec<u8>),
    Resize {
        cols: u16,
        rows: u16,
    },
    Redraw {
        cols: u16,
        rows: u16,
        reply: std::sync::mpsc::SyncSender<Vec<u8>>,
    },
}

/// Headless terminal emulator wrapper exposed to non-UI callers (such as the
/// cloud screen mirror) so they can advance PTY bytes, resize, and capture
/// redraw sequences without depending on UI widget modules.
pub(crate) struct HeadlessTerm {
    term: Term<VoidListener>,
    parser: Processor<StdSyncHandler>,
}

impl HeadlessTerm {
    pub(crate) fn new(cols: u16, rows: u16, scrolling_history: usize) -> Self {
        let cfg = Config {
            scrolling_history,
            ..Config::default()
        };
        let size = TermSize::new(cols as usize, rows as usize);
        Self {
            term: Term::new(cfg, &size, VoidListener::default()),
            parser: Processor::new(),
        }
    }

    pub(crate) fn advance(&mut self, bytes: &[u8]) {
        self.parser.advance(&mut self.term, bytes);
    }

    pub(crate) fn resize(&mut self, cols: u16, rows: u16) {
        crate::widgets::terminal::resize_term(
            &mut self.term,
            TermSize::new(cols as usize, rows as usize),
        );
    }

    pub(crate) fn redraw(&self) -> Vec<u8> {
        redraw(&self.term)
    }
}

/// The currently attached client's outbound half: frames are queued into
/// `outbox` and written by its own writer thread so the PTY pump and
/// replacement attaches never block on a wedged socket (#2968).
struct AttachedClient {
    id: u64,
    /// Owning handle kept alive while attached so `fd` stays valid for
    /// [`shutdown_now`].
    #[allow(dead_code)]
    tx: Arc<Mutex<UnixStream>>,
    fd: std::os::fd::RawFd,
    outbox: Arc<Outbox>,
}

struct Pane {
    /// Bounded channel feeding the dedicated model-updater thread; cleared on
    /// shutdown so the model thread exits cleanly.
    model_tx: Mutex<Option<std::sync::mpsc::SyncSender<ModelMsg>>>,
    /// The attached client's outbound queue; replaced immediately on reattach.
    client: Mutex<Option<AttachedClient>>,
    next_client_id: AtomicU64,
    /// When the last client left (or the host started with none).
    alone_since: Mutex<Option<Instant>>,
    master: Mutex<Box<dyn MasterPty + Send>>,
    input: Mutex<Box<dyn Write + Send>>,
    pid: u32,
    /// Per-spawn OSC 133 authentication token armed on the hosted shell,
    /// returned to reattaching clients in [`Control::PaneInfo`].
    osc_token: Option<String>,
    /// Signals host teardown to background watcher and kill-escalation threads.
    shutdown: Arc<(Mutex<bool>, std::sync::Condvar)>,
}

impl Pane {
    /// Enqueue `msg` onto the model-updater thread without holding `model_tx`'s
    /// mutex across a blocking send.
    fn send_model(&self, msg: ModelMsg) {
        let tx = self.model_tx.lock().unwrap().clone();
        if let Some(tx) = tx {
            let _ = tx.send(msg);
        }
    }

    /// Synchronize with the model-updater thread: drain all earlier PTY chunks,
    /// resize the model to `(cols, rows)`, and return the rendered redraw bytes.
    fn resize_and_redraw(&self, cols: u16, rows: u16) -> Vec<u8> {
        let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
        self.send_model(ModelMsg::Redraw {
            cols,
            rows,
            reply: reply_tx,
        });
        reply_rx.recv().unwrap_or_default()
    }

    /// Queue `frame` for the attached client without blocking on its socket.
    /// Drops the client immediately if its outbox is dead or overflowed.
    fn send(&self, client: &mut Option<AttachedClient>, frame: Vec<u8>) {
        if let Some(c) = client.as_ref()
            && !c.outbox.push_owned(frame)
        {
            shutdown_now(c.fd);
            *client = None;
            *self.alone_since.lock().unwrap() = Some(Instant::now());
        }
    }

    fn resize_pty(&self, cols: u16, rows: u16) {
        if cols == 0 || rows == 0 {
            return;
        }
        let _ = self.master.lock().unwrap().resize(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        });
    }

    fn resize(&self, cols: u16, rows: u16) {
        if cols == 0 || rows == 0 {
            return;
        }
        // Queue the model resize BEFORE resizing the PTY so any pre-SIGWINCH
        // chunks already in the queue parse at the old size and post-SIGWINCH
        // output parses at the new size.
        self.send_model(ModelMsg::Resize { cols, rows });
        self.resize_pty(cols, rows);
    }

    /// End the shell: hang up, as closing a terminal does (the kernel
    /// passes the hangup on to its jobs), then kill the shell's process
    /// group if it has not gone. The shell leads its own session and group
    /// on the pane's terminal, so the group is its pid.
    fn kill(&self) {
        let pid = self.pid as libc::pid_t;
        if pid <= 0 {
            return;
        }
        unsafe {
            libc::kill(pid, libc::SIGHUP);
        }
        let shutdown = Arc::clone(&self.shutdown);
        std::thread::spawn(move || {
            let (lock, cv) = &*shutdown;
            let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            let (guard, _) = cv
                .wait_timeout_while(guard, Duration::from_secs(2), |stopped| !*stopped)
                .unwrap_or_else(|e| e.into_inner());
            if *guard {
                return;
            }
            drop(guard);
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        });
    }
}

/// Run the host for `spec` until its shell exits; the exit code is the
/// shell's.
pub fn serve(spec: &PaneSpec) -> Result<i32> {
    let mut ready_fd = take_ready_fd();
    anyhow::ensure!(!spec.argv.is_empty(), "pane-host needs a command after --");
    if let Some(dir) = spec.socket.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let listener = crate::session::bind_socket_0600(&spec.socket)
        .with_context(|| format!("binding {}", spec.socket.display()))?;
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: spec.rows,
            cols: spec.cols,
            pixel_width: 0,
            pixel_height: 0,
        })
        .context("openpty")?;
    let osc_token = spec
        .env
        .iter()
        .rev()
        .find(|(k, _)| k == crate::shell_integration::OSC133_TOKEN_ENV)
        .map(|(_, v)| v.clone())
        .or_else(|| std::env::var(crate::shell_integration::OSC133_TOKEN_ENV).ok())
        .filter(|v| !v.is_empty());
    let mut cmd = CommandBuilder::new(&spec.argv[0]);
    cmd.args(&spec.argv[1..]);
    cmd.env_remove(READY_FD_ENV);
    if let Some(cwd) = &spec.cwd {
        cmd.cwd(cwd);
    }
    for (k, v) in &spec.env {
        cmd.env(k, v);
    }
    let mut child = pair
        .slave
        .spawn_command(cmd)
        .context("spawning the pane's shell")?;
    drop(pair.slave);
    let pid = child.process_id().unwrap_or(0);
    let mut reader = pair
        .master
        .try_clone_reader()
        .context("cloning pty reader")?;
    let input = pair.master.take_writer().context("taking pty writer")?;

    let (model_tx, model_rx) = std::sync::mpsc::sync_channel::<ModelMsg>(MODEL_QUEUE_CAPACITY);
    let (init_cols, init_rows) = (spec.cols, spec.rows);
    let model_thread = std::thread::spawn(move || {
        let mut model = Model::new(init_cols, init_rows);
        while let Ok(msg) = model_rx.recv() {
            match msg {
                ModelMsg::Bytes(chunk) => {
                    let Model { term, parser } = &mut model;
                    parser.advance(term, &chunk);
                }
                ModelMsg::Resize { cols, rows } => {
                    if cols > 0 && rows > 0 {
                        crate::widgets::terminal::resize_term(
                            &mut model.term,
                            TermSize::new(cols as usize, rows as usize),
                        );
                    }
                }
                ModelMsg::Redraw { cols, rows, reply } => {
                    if cols > 0 && rows > 0 {
                        crate::widgets::terminal::resize_term(
                            &mut model.term,
                            TermSize::new(cols as usize, rows as usize),
                        );
                    }
                    let _ = reply.send(redraw(&model.term));
                }
            }
        }
    });

    let shutdown = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let pane = Arc::new(Pane {
        model_tx: Mutex::new(Some(model_tx)),
        client: Mutex::new(None),
        next_client_id: AtomicU64::new(1),
        alone_since: Mutex::new(Some(Instant::now())),
        master: Mutex::new(pair.master),
        input: Mutex::new(input),
        pid,
        osc_token,
        shutdown: Arc::clone(&shutdown),
    });

    // Shell output: forward to the attached client's non-blocking outbox FIRST
    // so live terminal rendering never waits on host-side VTE parsing, then
    // enqueue the chunk to the async model thread while still holding
    // `pane.client` so any reattaching client's `Redraw` sees every earlier
    // chunk in exact order with no gaps or duplicates.
    let (output_done, output_finished) = std::sync::mpsc::channel::<()>();
    {
        let pane = Arc::clone(&pane);
        std::thread::spawn(move || {
            let _done = output_done;
            let mut buf = [0u8; 65536];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let chunk = &buf[..n];
                        let mut client = pane.client.lock().unwrap();
                        if client.is_some() {
                            pane.send(&mut client, encode_bytes_frame(chunk));
                        }
                        pane.send_model(ModelMsg::Bytes(chunk.to_vec()));
                    }
                }
            }
        });
    }

    let (accept_wake_r, accept_wake_w) =
        std::io::pipe().context("creating pane-host accept wake pipe")?;
    let accept_thread = {
        let pane = Arc::clone(&pane);
        std::thread::spawn(move || {
            let wake_r = accept_wake_r;
            while crate::session_host::poll_accept_ready(listener.as_raw_fd(), wake_r.as_raw_fd()) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let pane = Arc::clone(&pane);
                        std::thread::spawn(move || client_thread(&pane, stream));
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::Interrupted
                                | std::io::ErrorKind::WouldBlock
                                | std::io::ErrorKind::ConnectionAborted
                        ) => {}
                    Err(_) => break,
                }
            }
        })
    };

    // Socket is bound, shell is running, and accept loop is spawned: wake the
    // parent's `spawn()` immediately.
    if let Some(mut ready) = ready_fd.take() {
        let _ = ready.write_all(b"R");
    }

    let idle_thread = {
        let pane = Arc::clone(&pane);
        let shutdown = Arc::clone(&shutdown);
        std::thread::spawn(move || {
            loop {
                let (lock, cv) = &*shutdown;
                let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                let (guard, _) = cv
                    .wait_timeout_while(guard, Duration::from_secs(60), |stopped| !*stopped)
                    .unwrap_or_else(|e| e.into_inner());
                if *guard {
                    return;
                }
                drop(guard);
                let alone = *pane.alone_since.lock().unwrap();
                if alone.is_some_and(|t| t.elapsed() >= IDLE_LIMIT) {
                    pane.kill();
                    return;
                }
            }
        })
    };

    let wait_result = child.wait().context("waiting on the pane's shell");
    {
        let (lock, cv) = &*shutdown;
        let mut stopped = lock.lock().unwrap_or_else(|e| e.into_inner());
        *stopped = true;
        cv.notify_all();
    }
    drop(accept_wake_w);
    let code_result = wait_result.map(|status| status.exit_code() as i32);
    if let Ok(code) = code_result {
        // Let the last output reach the client before the exit notice. A job
        // the shell left running can hold the terminal open, so the wait is
        // bounded: the output thread ends when it drops its sender.
        let _ = output_finished.recv_timeout(Duration::from_secs(1));
        let exit_wait = {
            let client = pane.client.lock().unwrap();
            client.as_ref().and_then(|c| {
                let seq = c
                    .outbox
                    .push_owned_seq(encode_control_frame(&Control::Exit { code }))?;
                c.outbox.close_when_drained();
                Some((Arc::clone(&c.outbox), seq))
            })
        };
        if let Some((outbox, seq)) = exit_wait {
            let deadline = Instant::now() + Duration::from_secs(1);
            while !outbox.delivered_through(seq) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            outbox.kill();
        }
    }
    // Release the model channel so the model-updater thread exits cleanly.
    pane.model_tx.lock().unwrap().take();
    let _ = std::fs::remove_file(&spec.socket);
    let _ = accept_thread.join();
    let _ = idle_thread.join();
    let _ = model_thread.join();
    code_result
}

/// One client: its Hello attaches it (replacing any other), then its bytes
/// are the shell's input.
fn client_thread(pane: &Pane, stream: UnixStream) {
    let Ok(mut rd) = stream.try_clone() else {
        return;
    };
    let mut frames = FrameReader::new();
    let mut buf = [0u8; 16384];
    let mut client_id: Option<u64> = None;
    loop {
        let n = match rd.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        for frame in frames.push(&buf[..n]) {
            match frame {
                Frame::Control(Control::Hello { cols, rows, .. }) if client_id.is_none() => {
                    let Ok(conn) = stream.try_clone() else {
                        return;
                    };
                    let fd = conn.as_raw_fd();
                    let tx = Arc::new(Mutex::new(conn));
                    let outbox = Outbox::new();
                    let id = pane.next_client_id.fetch_add(1, Ordering::Relaxed);
                    client_id = Some(id);
                    let mut client = pane.client.lock().unwrap();
                    if let Some(old) = client.take() {
                        old.outbox.kill();
                        shutdown_now(old.fd);
                    }
                    spawn_writer(Arc::clone(&tx), Arc::clone(&outbox), fd);
                    *client = Some(AttachedClient { id, tx, fd, outbox });
                    *pane.alone_since.lock().unwrap() = None;
                    let redraw_bytes = pane.resize_and_redraw(cols, rows);
                    let version = env!("CARGO_PKG_VERSION").to_string();
                    pane.send(
                        &mut client,
                        encode_control_frame(&Control::ServerHello { version }),
                    );
                    pane.send(
                        &mut client,
                        encode_control_frame(&Control::PaneInfo {
                            pid: pane.pid,
                            osc_token: pane.osc_token.clone(),
                        }),
                    );
                    pane.send(&mut client, encode_bytes_frame(&redraw_bytes));
                    pane.resize_pty(cols, rows);
                    drop(client);
                }
                Frame::Bytes(data) if client_id.is_some() => {
                    let _ = pane.input.lock().unwrap().write_all(&data);
                }
                Frame::Control(Control::Resize { cols, rows }) => {
                    if let Some(id) = client_id {
                        let client = pane.client.lock().unwrap();
                        if client.as_ref().is_some_and(|c| c.id == id) {
                            pane.resize(cols, rows);
                        }
                    }
                }
                Frame::Control(Control::Kill) => pane.kill(),
                Frame::Control(Control::Detach) => {
                    let _ = stream.shutdown(std::net::Shutdown::Both);
                }
                _ => {}
            }
        }
    }
    // This connection is gone; if it was the attached client, the pane is
    // alone from now (a replacement already cleared that).
    if let Some(id) = client_id {
        let mut client = pane.client.lock().unwrap();
        if client.as_ref().is_some_and(|c| c.id == id) {
            if let Some(old) = client.take() {
                old.outbox.kill();
                shutdown_now(old.fd);
            }
            *pane.alone_since.lock().unwrap() = Some(Instant::now());
        }
    }
}

/// Where a pane's host listens: under croft's sessions folder, named for
/// the pane.
pub fn socket_for(pane_id: &str) -> PathBuf {
    crate::session::sessions_dir().join(format!("pane-{pane_id}.sock"))
}

/// A fresh id for a pane's host socket: this process, the time and a
/// counter, so two croft instances and two panes never collide.
pub fn new_pane_id() -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("{}-{nanos:x}-{n}", std::process::id())
}

/// A client's connection to a pane host.
pub struct PaneClient {
    stream: UnixStream,
}

impl PaneClient {
    /// Attach to the host at `socket` with a `cols`x`rows` view.
    pub fn connect(socket: &Path, cols: u16, rows: u16) -> Result<Self> {
        let mut stream = UnixStream::connect(socket)
            .with_context(|| format!("connecting to {}", socket.display()))?;
        stream.write_all(&encode_control_frame(&Control::Hello {
            name: String::from("pane"),
            cols,
            rows,
            version: env!("CARGO_PKG_VERSION").to_string(),
            client_id: String::new(),
        }))?;
        Ok(Self { stream })
    }

    /// The connection itself, for a pane that drives it directly.
    pub fn into_stream(self) -> UnixStream {
        self.stream
    }

    /// A second handle on the connection, for a reader thread.
    #[cfg(test)]
    pub fn try_clone_stream(&self) -> Result<UnixStream> {
        Ok(self.stream.try_clone()?)
    }

    #[cfg(test)]
    pub fn write_input(&mut self, data: &[u8]) -> std::io::Result<()> {
        self.stream.write_all(&encode_bytes_frame(data))
    }

    /// Ask the host to end the shell (closing the pane).
    #[cfg(test)]
    pub fn kill(&mut self) -> std::io::Result<()> {
        self.stream.write_all(&encode_control_frame(&Control::Kill))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Read frames from `s` until `done` says the collected ones suffice.
    fn read_until(s: &mut UnixStream, done: impl Fn(&[Frame]) -> bool) -> Vec<Frame> {
        s.set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut frames = FrameReader::new();
        let mut got = Vec::new();
        let mut buf = [0u8; 65536];
        while !done(&got) {
            assert!(Instant::now() < deadline, "timed out; got {got:?}");
            match s.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => got.extend(frames.push(&buf[..n])),
                Err(_) => {}
            }
        }
        got
    }

    fn text(frames: &[Frame]) -> String {
        frames
            .iter()
            .filter_map(|f| match f {
                Frame::Bytes(b) => Some(String::from_utf8_lossy(b).into_owned()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn size_env_and_argv_round_trip() {
        assert_eq!(parse_size("120x40"), Some((120, 40)));
        assert_eq!(parse_size("0x40"), None);
        assert_eq!(parse_size("wide"), None);
        assert_eq!(
            parse_env("A=b=c"),
            Some((String::from("A"), String::from("b=c")))
        );
        assert_eq!(parse_env("=x"), None);
        let spec = PaneSpec {
            socket: PathBuf::from("/s.sock"),
            cwd: Some(PathBuf::from("/w")),
            env: vec![(String::from("TERM"), String::from("xterm-256color"))],
            cols: 100,
            rows: 30,
            argv: vec![String::from("zsh"), String::from("-l")],
        };
        assert_eq!(
            host_argv(&spec),
            [
                "pane-host",
                "--socket",
                "/s.sock",
                "--size",
                "100x30",
                "--cwd",
                "/w",
                "--",
                "zsh",
                "-l"
            ],
            "the environment never goes on the command line"
        );
    }

    #[test]
    fn the_redraw_puts_back_scrollback_screen_modes_and_cursor() {
        let mut m = Model::new(20, 3);
        let Model { term, parser } = &mut m;
        parser.advance(
            term,
            b"one\r\ntwo\r\nthree\r\n\x1b[31mfour\x1b[0m\x1b[?2004h",
        );
        let out = String::from_utf8(redraw(term)).unwrap();
        assert!(out.starts_with("\x1b[0m\x1b[H\x1b[2J\x1b[3J"), "{out:?}");
        let (one, four) = (out.find("one").unwrap(), out.find("four").unwrap());
        assert!(one < four, "scrollback first: {out:?}");
        assert!(out.contains("\x1b[?2004h"), "bracketed paste kept: {out:?}");
        assert!(out.ends_with("\x1b[3;5H"), "cursor after four: {out:?}");

        // A full-screen program's alternate screen, not the shell's rows.
        let mut m = Model::new(20, 3);
        let Model { term, parser } = &mut m;
        parser.advance(term, b"shell\r\n\x1b[?1049h\x1b[Hvim\x1b[?25l");
        let out = String::from_utf8(redraw(term)).unwrap();
        assert!(out.contains("\x1b[?1049h"), "{out:?}");
        assert!(out.contains("vim") && !out.contains("shell"), "{out:?}");
        assert!(out.ends_with("\x1b[?25l"), "hidden cursor: {out:?}");
    }

    #[test]
    fn a_shell_outlives_its_client_and_a_new_client_sees_what_it_missed() {
        let tmp = tempfile::tempdir().unwrap();
        let spec = PaneSpec {
            socket: tmp.path().join("p.sock"),
            cwd: Some(tmp.path().to_path_buf()),
            env: vec![(String::from("PANE_MARK"), String::from("marked"))],
            cols: 120,
            rows: 10,
            argv: vec![
                String::from("sh"),
                String::from("-c"),
                String::from(
                    "echo \"start $PANE_MARK $(pwd)\"; read line; echo \"got:$line\"; sleep 0.5; echo later-output; sleep 60",
                ),
            ],
        };
        let host = {
            let spec = spec.clone();
            std::thread::spawn(move || serve(&spec))
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while !crate::session::is_alive(&spec.socket) {
            assert!(Instant::now() < deadline, "the host never listened");
            std::thread::sleep(Duration::from_millis(10));
        }
        // Output printed before anyone attached is in the first redraw.
        std::thread::sleep(Duration::from_millis(300));
        let first = PaneClient::connect(&spec.socket, 120, 10).unwrap();
        let mut rd = first.try_clone_stream().unwrap();
        let frames = read_until(&mut rd, |f| text(f).contains("start marked"));
        assert!(
            frames
                .iter()
                .any(|f| matches!(f, Frame::Control(Control::PaneInfo { pid, .. }) if *pid > 0)),
            "{frames:?}"
        );
        let dir = tmp.path().canonicalize().unwrap();
        let shown = text(&frames);
        assert!(
            shown.contains(&dir.display().to_string()),
            "ran in its cwd: {shown:?}"
        );

        // Input reaches the shell; its answer comes back live.
        let mut first = first;
        first.write_input(b"abc\r").unwrap();
        read_until(&mut rd, |f| text(f).contains("got:abc"));

        // The client goes away (croft killed); the shell carries on and
        // prints with nobody watching.
        drop(rd);
        drop(first);
        std::thread::sleep(Duration::from_millis(900));
        assert!(
            crate::session::is_alive(&spec.socket),
            "the host outlived its client"
        );

        let mut second = PaneClient::connect(&spec.socket, 120, 10).unwrap();
        let mut rd = second.try_clone_stream().unwrap();
        let frames = read_until(&mut rd, |f| text(f).contains("later-output"));
        let shown = text(&frames);
        assert!(
            shown.contains("got:abc"),
            "earlier output redrawn: {shown:?}"
        );

        // Closing the pane ends the shell, and the host with it.
        second.kill().unwrap();
        let frames = read_until(&mut rd, |f| {
            f.iter()
                .any(|f| matches!(f, Frame::Control(Control::Exit { .. })))
        });
        assert!(!frames.is_empty());
        host.join().unwrap().unwrap();
        assert!(!spec.socket.exists(), "the socket is removed");
    }

    #[test]
    fn a_wedged_client_does_not_stall_shell_output_or_a_reattaching_client() {
        let tmp = tempfile::tempdir().unwrap();
        let spec = PaneSpec {
            socket: tmp.path().join("wedged.sock"),
            cwd: Some(tmp.path().to_path_buf()),
            env: Vec::new(),
            cols: 80,
            rows: 24,
            argv: vec![
                String::from("sh"),
                String::from("-c"),
                String::from(
                    "read go; awk 'BEGIN{s=sprintf(\"%078d\",0); for(i=0;i<7000;i++) print s; print \"AFTER_FLOOD\"}'; sleep 60",
                ),
            ],
        };
        let host = {
            let spec = spec.clone();
            std::thread::spawn(move || serve(&spec))
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while !crate::session::is_alive(&spec.socket) {
            assert!(Instant::now() < deadline, "the host never listened");
            std::thread::sleep(Duration::from_millis(10));
        }

        // Client 1 attaches, triggers a burst larger than the socket buffer,
        // and then stops draining its socket completely.
        let mut wedged = PaneClient::connect(&spec.socket, 80, 24).unwrap();
        let mut wedged_rd = wedged.try_clone_stream().unwrap();
        read_until(&mut wedged_rd, |f| {
            f.iter()
                .any(|x| matches!(x, Frame::Control(Control::ServerHello { .. })))
        });
        wedged.write_input(b"go\r").unwrap();
        // Give the burst time to fill the wedged client's kernel socket buffer.
        std::thread::sleep(Duration::from_millis(350));

        // Client 2 attaches and must evict the wedged client promptly without
        // waiting on CLIENT_WRITE_TIMEOUT (2 s), receiving AFTER_FLOOD.
        let t0 = Instant::now();
        let mut fresh = PaneClient::connect(&spec.socket, 80, 24).unwrap();
        let mut fresh_rd = fresh.try_clone_stream().unwrap();
        let frames = read_until(&mut fresh_rd, |f| text(f).contains("AFTER_FLOOD"));
        let elapsed = t0.elapsed();
        assert!(
            elapsed < Duration::from_millis(1200),
            "reattaching behind a wedged client stalled for {elapsed:?} (limit 1.2s)"
        );
        assert!(
            frames
                .iter()
                .any(|f| matches!(f, Frame::Control(Control::ServerHello { .. }))),
            "fresh client received ServerHello"
        );

        drop(wedged_rd);
        drop(wedged);
        fresh.kill().unwrap();
        let exit_frames = read_until(&mut fresh_rd, |f| {
            f.iter()
                .any(|x| matches!(x, Frame::Control(Control::Exit { .. })))
        });
        assert!(!exit_frames.is_empty(), "healthy client receives Exit");
        host.join().unwrap().unwrap();
    }

    #[test]
    fn readiness_pipe_wakes_immediately_on_ready_byte_and_fails_fast_on_early_eof() {
        let tmp = tempfile::tempdir().unwrap();
        let sock = tmp.path().join("never-bound.sock");

        // Writing a ready byte wakes wait_for_ready_pipe immediately.
        let (mut r, mut w) = std::io::pipe().unwrap();
        let writer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            w.write_all(b"R").unwrap();
        });
        let t0 = Instant::now();
        wait_for_ready_pipe(&mut r, &sock, Duration::from_secs(5)).unwrap();
        assert!(
            t0.elapsed() < Duration::from_millis(500),
            "ready byte should wake promptly"
        );
        writer.join().unwrap();

        // Closing the write end without writing a ready byte fails fast instead
        // of blocking for the full 5-second timeout.
        let (mut r, w) = std::io::pipe().unwrap();
        drop(w);
        let t1 = Instant::now();
        let err = wait_for_ready_pipe(&mut r, &sock, Duration::from_secs(5)).unwrap_err();
        assert!(
            t1.elapsed() < Duration::from_millis(500),
            "early EOF should fail fast, took {:?}",
            t1.elapsed()
        );
        assert!(
            err.to_string().contains("exited before listening"),
            "unexpected error: {err}"
        );
    }
}

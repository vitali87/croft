//! Silent headless terminal mirror for a running `session_host` instance.
//!
//! Connects to a workspace's `.mux.sock` using [`Control::SilentObserve`],
//! tracks the live PTY dimensions from `Presence` / `InstanceMeta`, and feeds
//! every output chunk into an off-thread `alacritty_terminal::Term`.
//!
//! This keeps `session_host`'s hot path 100% zero-overhead while giving
//! `croft daemon` instant screen snapshots via [`crate::pane_host::redraw`] for:
//! 1. Hover preview thumbnails in the web sidebar (without waking or resizing croft).
//! 2. Frame 0 on remote click-to-attach (instant full croft paint, zero blank frame).

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use alacritty_terminal::Term;
use alacritty_terminal::term::Config;
use alacritty_terminal::term::test::TermSize;
use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};
use serde::{Deserialize, Serialize};

use crate::session_host::{
    Control, Frame, FrameReader, encode_control_frame, read_instance_meta, read_presence,
};
use crate::widgets::terminal::{VoidListener, resize_term};

/// Decoded snapshot payload encrypted and sent on `snapshot_res` or Frame 0.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScreenSnapshot {
    pub cols: u16,
    pub rows: u16,
    /// ANSI/SGR redraw sequence that reproduces the full current screen + modes.
    pub ansi_b64: String,
}

/// Upper bounds on headless mirror grid allocations to prevent a corrupt
/// sidecar or oversized resize from exhausting daemon memory.
const MAX_MIRROR_COLS: u16 = 512;
const MAX_MIRROR_ROWS: u16 = 256;
const MAX_MIRROR_CELLS: usize = 65_536;

fn valid_mirror_size(cols: u16, rows: u16) -> bool {
    cols >= 2
        && rows >= 2
        && cols <= MAX_MIRROR_COLS
        && rows <= MAX_MIRROR_ROWS
        && (cols as usize) * (rows as usize) <= MAX_MIRROR_CELLS
}

struct MirrorState {
    term: Term<VoidListener>,
    parser: Processor<StdSyncHandler>,
    cols: u16,
    rows: u16,
    has_bytes: bool,
}

impl MirrorState {
    fn new(cols: u16, rows: u16) -> Self {
        let (cols, rows) = if valid_mirror_size(cols, rows) {
            (cols, rows)
        } else {
            (120, 36)
        };
        let cfg = Config {
            scrolling_history: 0,
            ..Config::default()
        };
        let size = TermSize::new(cols as usize, rows as usize);
        Self {
            term: Term::new(cfg, &size, VoidListener::default()),
            parser: Processor::new(),
            cols,
            rows,
            has_bytes: false,
        }
    }

    fn sync_size(&mut self, cols: u16, rows: u16) {
        if valid_mirror_size(cols, rows) && (cols != self.cols || rows != self.rows) {
            self.cols = cols;
            self.rows = rows;
            resize_term(&mut self.term, TermSize::new(cols as usize, rows as usize));
        }
    }
}

/// Live background mirror for one `.mux.sock`. Dropping it stops the reader thread.
pub struct SessionMirror {
    state: Arc<Mutex<MirrorState>>,
    stop: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
}

impl SessionMirror {
    /// Start silently mirroring `socket` on a background thread.
    pub fn spawn(socket: PathBuf, instance_id: String) -> Self {
        let (init_cols, init_rows) = initial_size(&socket);
        let state = Arc::new(Mutex::new(MirrorState::new(init_cols, init_rows)));
        let stop = Arc::new(AtomicBool::new(false));
        let alive = Arc::new(AtomicBool::new(true));

        let s_state = Arc::clone(&state);
        let s_stop = Arc::clone(&stop);
        let s_alive = Arc::clone(&alive);
        std::thread::spawn(move || {
            run_mirror_loop(&socket, &instance_id, &s_state, &s_stop);
            s_alive.store(false, Ordering::SeqCst);
        });

        Self { state, stop, alive }
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    /// Capture the current full screen as a [`ScreenSnapshot`] (ANSI redraw bytes + size).
    pub fn snapshot(&self) -> ScreenSnapshot {
        use base64::Engine as _;
        let state = self.state.lock().unwrap();
        let bytes = if state.has_bytes {
            let mut b = crate::pane_host::redraw(&state.term);
            // Croft always runs with Kitty keyboard protocol enabled; assert it
            // so a newly attached browser immediately emits CSI-u chords.
            b.extend_from_slice(b"\x1b[=1;1u");
            b
        } else {
            Vec::new()
        };
        ScreenSnapshot {
            cols: state.cols,
            rows: state.rows,
            ansi_b64: base64::engine::general_purpose::STANDARD.encode(bytes),
        }
    }

    /// Raw redraw bytes + `(cols, rows)` for Frame 0 injection on stream open.
    pub fn redraw_bytes(&self) -> (u16, u16, Vec<u8>) {
        let state = self.state.lock().unwrap();
        let bytes = if state.has_bytes {
            let mut b = crate::pane_host::redraw(&state.term);
            b.extend_from_slice(b"\x1b[=1;1u");
            b
        } else {
            Vec::new()
        };
        (state.cols, state.rows, bytes)
    }
}

impl Drop for SessionMirror {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

fn initial_size(socket: &Path) -> (u16, u16) {
    if let Some(meta) = read_instance_meta(socket)
        && meta.cols >= 2
        && meta.rows >= 2
    {
        return (meta.cols, meta.rows);
    }
    let presence = socket.with_file_name(format!(
        "{}.presence.json",
        socket.file_name().unwrap_or_default().to_string_lossy()
    ));
    if let Some(roster) = read_presence(&presence)
        && let Some(sz) = crate::session_host::min_winsize(roster.iter().map(|p| (p.cols, p.rows)))
    {
        return sz;
    }
    (120, 36)
}

fn run_mirror_loop(
    socket: &Path,
    instance_id: &str,
    state: &Arc<Mutex<MirrorState>>,
    stop: &Arc<AtomicBool>,
) {
    let client_id = format!("cloud-mirror-{instance_id}-{}", std::process::id());
    while !stop.load(Ordering::SeqCst) {
        let Ok(mut stream) = UnixStream::connect(socket) else {
            return;
        };
        let hello = encode_control_frame(&Control::SilentObserve {
            client_id: client_id.clone(),
            repaint: true,
        });
        if stream.write_all(&hello).is_err() {
            return;
        }
        let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));

        let mut reader = FrameReader::new();
        let mut buf = [0u8; 65536];
        let mut host_swapped = false;
        let mut seen_pty_size = false;
        let mut last_meta_check = std::time::Instant::now();
        while !stop.load(Ordering::SeqCst) {
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    for frame in reader.push(&buf[..n]) {
                        match frame {
                            Frame::Bytes(bytes) => {
                                let mut s = state.lock().unwrap();
                                if !seen_pty_size
                                    && last_meta_check.elapsed() >= Duration::from_secs(1)
                                {
                                    last_meta_check = std::time::Instant::now();
                                    if let Some(meta) = read_instance_meta(socket) {
                                        s.sync_size(meta.cols, meta.rows);
                                    }
                                }
                                let MirrorState { term, parser, .. } = &mut *s;
                                parser.advance(term, &bytes);
                                s.has_bytes = true;
                            }
                            Frame::Control(Control::PtySize { cols, rows }) => {
                                seen_pty_size = true;
                                state.lock().unwrap().sync_size(cols, rows);
                            }
                            Frame::Control(Control::Presence { participants }) => {
                                if !seen_pty_size
                                    && let Some((c, r)) = crate::session_host::min_winsize(
                                        participants.iter().map(|p| (p.cols, p.rows)),
                                    )
                                {
                                    state.lock().unwrap().sync_size(c, r);
                                }
                            }
                            Frame::Control(Control::HostSwap) => {
                                host_swapped = true;
                                break;
                            }
                            Frame::Control(Control::Exit { .. }) => return,
                            _ => {}
                        }
                    }
                    if host_swapped {
                        break;
                    }
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(_) => break,
            }
        }
        if !host_swapped {
            return;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

//! The session host's own tests, moved out of session_host.rs (#2062).

use super::*;

// ---------------------------------------------------------------------------
// Shared client, server, and fixture helpers
// ---------------------------------------------------------------------------

/// Cmd+K as croft's keyboard flags (and iTerm2's mapping) send it.
const CMD_K: &[u8] = b"\x1b[107;9u";

/// How long a `read_until` waits for the frame it wants. Generous: the
/// flood tests push megabytes through a real PTY, and a loaded box (the
/// whole suite running in parallel) is exactly when the old ten seconds
/// ran out.
const READ_UNTIL_DEADLINE: Duration = Duration::from_secs(30);
/// How long a single `read` blocks before the loop re-checks the deadline.
const READ_POLL_INTERVAL: Duration = Duration::from_millis(100);

const TEST_TOKEN: &str = "test-token";

fn participant(id: u64, control: bool, version: &str, cols: u16) -> Participant {
    Participant {
        id,
        name: String::from("x"),
        cols,
        rows: 24,
        control,
        version: version.into(),
    }
}

struct TestClient {
    stream: UnixStream,
    reader: FrameReader,
}

impl TestClient {
    fn connect(socket: &Path, name: &str, cols: u16, rows: u16) -> Self {
        Self::connect_as(socket, name, cols, rows, "")
    }

    /// Attach with an explicit `client_id`, the stable per-client-process
    /// identity a reconnect reuses to displace its own ghost (#229).
    fn connect_as(socket: &Path, name: &str, cols: u16, rows: u16, client_id: &str) -> Self {
        let stream = UnixStream::connect(socket).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut c = Self {
            stream,
            reader: FrameReader::new(),
        };
        c.send(&encode_control_frame(&Control::Hello {
            name: String::from(name),
            cols,
            rows,
            version: String::from(env!("CARGO_PKG_VERSION")),
            client_id: String::from(client_id),
        }));
        c
    }

    fn send(&mut self, wire: &[u8]) {
        self.stream.write_all(wire).expect("send");
    }

    /// One best-effort read: the number of PTY bytes decoded, or None on
    /// a timeout. Unlike [`Self::read_until`] a quiet socket is a
    /// tolerable outcome, not a panic — used when the point of the test
    /// is to measure how promptly output flows.
    fn try_read_some(&mut self) -> Option<usize> {
        let mut buf = [0u8; 4096];
        let n = self.stream.read(&mut buf).ok()?;
        Some(
            self.reader
                .push(&buf[..n])
                .iter()
                .map(|f| match f {
                    Frame::Bytes(b) => b.len(),
                    _ => 0,
                })
                .sum(),
        )
    }

    /// Read frames until `pred` matches one, returning everything seen.
    fn read_until(&mut self, pred: impl Fn(&Frame) -> bool) -> Vec<Frame> {
        self.read_until_within(READ_UNTIL_DEADLINE, pred)
    }

    /// [`Self::read_until`] with an explicit budget. The socket carries a
    /// short read timeout and an expired read surfaces as `WouldBlock`
    /// (`TimedOut` on some platforms), which is "nothing yet", not a
    /// failure (#227). Only the budget below ends the wait, reporting
    /// everything seen so far.
    fn read_until_within(&mut self, budget: Duration, pred: impl Fn(&Frame) -> bool) -> Vec<Frame> {
        let mut seen = Vec::new();
        let mut buf = [0u8; 4096];
        let deadline = Instant::now() + budget;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "timed out; saw {seen:?}");
            self.stream
                .set_read_timeout(Some(remaining.min(READ_POLL_INTERVAL)))
                .unwrap();
            let n = match self.stream.read(&mut buf) {
                Ok(n) => n,
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock
                            | std::io::ErrorKind::TimedOut
                            | std::io::ErrorKind::Interrupted
                    ) =>
                {
                    continue;
                }
                Err(e) => panic!("read failed: {e}; saw {seen:?}"),
            };
            assert!(n > 0, "server closed early; saw {seen:?}");
            let frames = self.reader.push(&buf[..n]);
            let done = frames.iter().any(&pred);
            seen.extend(frames);
            if done {
                return seen;
            }
        }
    }
}

fn output_text(frames: &[Frame]) -> String {
    let mut bytes = Vec::new();
    for f in frames {
        if let Frame::Bytes(b) = f {
            bytes.extend_from_slice(b);
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn roster(frames: &[Frame]) -> Option<Vec<Participant>> {
    frames.iter().rev().find_map(|f| match f {
        Frame::Control(Control::Presence { participants }) => Some(participants.clone()),
        _ => None,
    })
}

/// RAII guard for a test session host: if the test drops the server without
/// explicitly ending and joining it, sends a privileged `Control::Kill` and
/// joins the host thread so finished tests never leak live child loops or
/// host threads into the rest of the test binary.
struct TestServer {
    socket: PathBuf,
    handle: Option<std::thread::JoinHandle<i32>>,
}

impl TestServer {
    fn join(mut self) -> std::thread::Result<i32> {
        self.handle.take().expect("server handle").join()
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        let Some(handle) = self.handle.take() else {
            return;
        };
        if let Ok(mut inner) = UnixStream::connect(&self.socket) {
            let _ = inner.write_all(&encode_control_frame(&Control::Inner {
                token: String::from(TEST_TOKEN),
            }));
            let _ = inner.write_all(&encode_control_frame(&Control::Kill));
            let _ = inner.flush();
            drop(inner);
            let _ = handle.join();
        } else if !std::thread::panicking() {
            let _ = handle.join();
        }
    }
}

fn spawn_test_server(socket: PathBuf) -> TestServer {
    spawn_test_server_with(socket, vec![String::from("/bin/cat")])
}

fn spawn_test_server_with(socket: PathBuf, inner: Vec<String>) -> TestServer {
    let sock = socket.clone();
    let handle = std::thread::spawn(move || {
        serve_with_token(&sock, None, &inner, TEST_TOKEN).expect("serve")
    });
    TestServer {
        socket,
        handle: Some(handle),
    }
}

fn wait_alive(socket: &Path) {
    crate::test_budget::await_spawned(
        Duration::from_millis(1000),
        "the session host to bind its socket",
        || crate::session::is_alive(socket),
    );
}

/// A fresh host clears its predecessor's stale marker only once it owns the
/// socket, so wait for the post-bind removal instead of asserting immediately
/// after `wait_alive` (#307).
fn wait_marker_cleared(socket: &Path) {
    crate::test_budget::await_spawned(
        Duration::from_millis(1000),
        "the fresh host to clear its predecessor's stale marker",
        || !stale_marker_path(socket).exists(),
    );
}

fn wait_owner_token(socket: &Path) -> Option<String> {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Some(tok) = read_owner_token(socket) {
            return Some(tok);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Read frames from a peer socket until a `Control::Hello` arrives or EOF.
fn read_hello(stream: &mut UnixStream) -> bool {
    let mut reader = FrameReader::new();
    let mut buf = [0u8; 4096];
    loop {
        let n = stream.read(&mut buf).unwrap_or(0);
        if n == 0 {
            return false;
        }
        for f in reader.push(&buf[..n]) {
            if matches!(f, Frame::Control(Control::Hello { .. })) {
                return true;
            }
        }
    }
}

/// A raw connection that authenticates as the inner croft's privileged
/// control channel (no Hello, so it never becomes a participant).
fn connect_inner(socket: &Path, token: &str) -> UnixStream {
    let mut stream = UnixStream::connect(socket).expect("connect inner");
    stream
        .set_read_timeout(Some(Duration::from_millis(600)))
        .unwrap();
    stream
        .write_all(&encode_control_frame(&Control::Inner {
            token: String::from(token),
        }))
        .expect("send inner hello");
    stream
}

/// A host wired to nothing: enough of one to drive [`client_thread`]
/// directly, which is the only way to observe the mid-swap window
/// without a real `exec` racing the assertions.
fn bare_host(socket: &Path) -> Arc<Host> {
    Arc::new(Host {
        clients: Mutex::new(Vec::new()),
        next_id: AtomicU64::new(0),
        pty_input: Mutex::new(Box::new(Vec::new())),
        master: Mutex::new(MasterHandle::Adopted(-1)),
        last_size: Mutex::new((80, 24)),
        resize_lock: Mutex::new(()),
        socket: socket.to_path_buf(),
        token: String::from(TEST_TOKEN),
        owner_token: String::from("owner-test-token"),
        child_pid: None,
        ephemeral: false,
        privileged: Mutex::new(Vec::new()),
        last_writer: Mutex::new(None),
        pending_control_requests: Mutex::new(Vec::new()),
        swapping: AtomicBool::new(false),
        farewells: Mutex::new(Vec::new()),
        shutdown: ShutdownSignal::new(),
    })
}

// ---------------------------------------------------------------------------
// Pure unit tests: env, paths, framing, winsize, permissions, chords, notices
// ---------------------------------------------------------------------------

/// Hermetic `from_env` under test (#60), per-process client identity nonces
/// (#229), detached server argv building, ephemeral flag scanning before `--`,
/// and `resume_from` missing vs broken fd refusal (#238).
#[test]
fn host_launch_argv_resume_env_and_client_identity() {
    // #60: never dial the launching shell's session host under cfg(test).
    assert!(
        InnerChannel::from_env().is_none(),
        "a test-built App must not connect to the launching shell's session host"
    );

    // #229: distinct processes sharing one launch arg get distinct identities,
    // one process's reconnect stays stable, and either half missing yields empty.
    // Neither nonce is a literal (CodeQL flags literal params named `nonce`).
    let key = "same-launch-arg-hash";
    let a = compose_client_identity(key, &crate::session::client_process_nonce());
    let b = compose_client_identity(key, &crate::session::client_process_nonce());
    assert_ne!(a, b);
    let nonce = crate::session::client_process_nonce();
    assert_eq!(
        compose_client_identity(key, &nonce),
        compose_client_identity(key, &nonce)
    );
    assert_eq!(compose_client_identity("", &nonce), "");
    assert_eq!(compose_client_identity(key, &String::default()), "");

    // Detached server argv with and without --workspace.
    assert_eq!(
        detached_server_argv(
            Path::new("/x/s.mux.sock"),
            Some(Path::new("/work/repo")),
            &[String::from("croft"), String::from("/work/repo")],
        ),
        [
            "session-host",
            "--serve",
            "--socket",
            "/x/s.mux.sock",
            "--workspace",
            "/work/repo",
            "--",
            "croft",
            "/work/repo",
        ]
    );
    assert_eq!(
        detached_server_argv(Path::new("/x/s.mux.sock"), None, &[String::from("cat")]),
        [
            "session-host",
            "--serve",
            "--socket",
            "/x/s.mux.sock",
            "--",
            "cat"
        ]
    );

    // --ephemeral detection only inspects flags before `--`.
    assert!(host_command_is_ephemeral(
        "/usr/local/bin/croft session-host --serve --socket /tmp/a-12345678.mux.sock --workspace /w --ephemeral -- /usr/local/bin/croft --inner-hosted /w"
    ));
    assert!(!host_command_is_ephemeral(
        "/usr/local/bin/croft session-host --serve --socket /tmp/a-12345678.mux.sock --workspace /w -- /usr/local/bin/croft --inner-hosted /w"
    ));
    assert!(!host_command_is_ephemeral(
        "/usr/local/bin/croft session-host --serve --socket /tmp/a.mux.sock -- /usr/local/bin/croft /w --ephemeral"
    ));

    // #238: absent resume vars start fresh; broken fds refuse to double-host.
    assert!(resume_from(|_| None).unwrap().is_none());
    let only_listener =
        |v: &'static str| move |n: &str| (n == RESUME_LISTENER_ENV).then(|| String::from(v));
    assert!(resume_from(only_listener("notanfd")).is_err());
    assert!(resume_from(only_listener("999999")).is_err());
}

/// Sidecar paths (collab, presence, stale marker, host version), binary inode
/// replacement identity (#238), and host-version sidecar round-trip/validation.
#[test]
fn sidecar_paths_identities_and_host_version_round_trip() {
    assert_eq!(
        collab_socket_for_mux(Path::new("/x/sessions/abc123.mux.sock")),
        PathBuf::from("/x/sessions/abc123.collab.sock")
    );
    assert_eq!(
        collab_socket_for_mux(Path::new("/x/sessions/abc123.sock")),
        PathBuf::from("/x/sessions/abc123.sock.collab.sock")
    );
    assert_eq!(
        presence_path(Path::new("/x/sessions/ab.mux.sock")),
        Path::new("/x/sessions/ab.mux.sock.presence.json")
    );
    assert_eq!(
        stale_marker_path(Path::new("/x/sessions/ab.mux.sock")),
        Path::new("/x/sessions/ab.mux.sock.host-stale")
    );

    // Binary replacement moves inode; in-place write does not.
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("croft");
    std::fs::write(&bin, b"v1").unwrap();
    let start = image_identity(&bin).unwrap();
    std::fs::write(&bin, b"v1-touched").unwrap();
    assert_eq!(image_identity(&bin).unwrap(), start);
    let staged = dir.path().join("croft.new");
    std::fs::write(&staged, b"v2").unwrap();
    std::fs::rename(&staged, &bin).unwrap();
    assert_ne!(image_identity(&bin).unwrap(), start);

    // Host version sidecar round-trip and junk rejection.
    let socket = dir.path().join("ab.mux.sock");
    assert_eq!(
        host_version_path(&socket),
        dir.path().join("ab.mux.sock.host-version")
    );
    assert_eq!(read_host_version(&host_version_path(&socket)), None);
    write_host_version(&socket);
    assert_eq!(
        read_host_version(&host_version_path(&socket)).as_deref(),
        Some(env!("CARGO_PKG_VERSION"))
    );
    std::fs::write(host_version_path(&socket), "not a version").unwrap();
    assert_eq!(read_host_version(&host_version_path(&socket)), None);
}

/// Wire framing: byte-by-byte partial chunk decoding, interleaved control and
/// byte frames, skipping malformed JSON and unknown future control variants
/// (#53), and parsing versionless/id-less legacy Hello frames (#53, #229).
#[test]
fn frame_codec_round_trips_compat_and_skips_bad_control() {
    // Byte-by-byte split chunk buffering.
    let frame = encode_bytes_frame(b"hello \x1b[31mworld");
    let mut reader = FrameReader::new();
    let mut out = Vec::new();
    for b in &frame {
        out.extend(reader.push(std::slice::from_ref(b)));
    }
    assert_eq!(out, [Frame::Bytes(b"hello \x1b[31mworld".to_vec())]);

    // Interleaved control and bytes round-trip.
    let hello = Control::Hello {
        name: String::from("vitali@mac"),
        cols: 120,
        rows: 40,
        version: String::from(env!("CARGO_PKG_VERSION")),
        client_id: String::from("relay-key-abc"),
    };
    let mut wire = encode_control_frame(&hello);
    wire.extend(encode_bytes_frame(b"ls\r"));
    wire.extend(encode_control_frame(&Control::Detach));
    assert_eq!(
        FrameReader::new().push(&wire),
        [
            Frame::Control(hello),
            Frame::Bytes(b"ls\r".to_vec()),
            Frame::Control(Control::Detach),
        ]
    );

    // Malformed JSON and unknown future control variants are skipped cleanly.
    for (label, bad_payload) in [
        ("malformed json", &b"not json at all"[..]),
        (
            "unknown future variant",
            br#"{"t":"from_the_future","x":1}"#,
        ),
    ] {
        let mut wire = encode_frame(FRAME_CONTROL, bad_payload);
        wire.extend(encode_bytes_frame(b"still here"));
        assert_eq!(
            FrameReader::new().push(&wire),
            [Frame::Bytes(b"still here".to_vec())],
            "{label}"
        );
    }

    // Legacy pre-0.1.698 Hello without `version` or `client_id` still parses.
    let old = br#"{"t":"hello","name":"v@mac","cols":120,"rows":40}"#;
    match serde_json::from_slice::<Control>(old).expect("old Hello parses") {
        Control::Hello {
            version,
            name,
            client_id,
            ..
        } => {
            assert_eq!(name, "v@mac");
            assert_eq!(version, "");
            assert_eq!(client_id, "");
        }
        other => panic!("expected Hello, got {other:?}"),
    }
}

/// Shared PTY sizing: per-dimension minimum across clients, ignoring 0x0 or
/// half-zero observers, and active-sizer override with fallback to min.
#[test]
fn winsize_calculation_min_zero_exclusion_and_active_sizer() {
    assert_eq!(min_winsize(std::iter::empty()), None);
    for (label, clients, expected) in [
        ("single client", &[(120, 40)][..], Some((120, 40))),
        (
            "per-dimension min",
            &[(120, 30), (100, 40)],
            Some((100, 30)),
        ),
        (
            "ignores 0x0 observer",
            &[(0, 0), (100, 40)],
            Some((100, 40)),
        ),
        ("ignores partial-zero dims", &[(120, 0), (0, 24)], None),
        ("only 0x0", &[(0, 0)], None),
    ] {
        assert_eq!(min_winsize(clients.iter().copied()), expected, "{label}");
    }

    for (label, clients, expected) in [
        (
            "active sizer overrides",
            &[(180, 50, false), (60, 35, true)][..],
            Some((60, 35)),
        ),
        (
            "0x0 active sizer ignored",
            &[(180, 50, false), (0, 0, true)],
            Some((180, 50)),
        ),
        (
            "fallback to min without active sizer",
            &[(180, 50, false), (0, 0, false), (120, 40, false)],
            Some((120, 40)),
        ),
    ] {
        assert_eq!(
            effective_winsize(clients.iter().copied()),
            expected,
            "{label}"
        );
    }
}

/// Exhaustive control-change permission matrix (#235), sole read-only claim
/// predicate (#235), and unambiguous detach targeting (#679).
#[test]
fn control_permission_claim_and_detach_target_rules() {
    let held = [(1u64, true), (2u64, false)];
    let vacant = [(1u64, false), (2u64, false)];
    for (label, privileged, actor, target, grant, roster, expected) in [
        ("privileged inner", true, None, 2, true, &held[..], true),
        (
            "holder grants other",
            false,
            Some(1),
            2,
            true,
            &held[..],
            true,
        ),
        (
            "guest self-grant while held",
            false,
            Some(2),
            2,
            true,
            &held[..],
            false,
        ),
        (
            "grant other on vacant floor",
            false,
            Some(2),
            1,
            true,
            &vacant[..],
            false,
        ),
        (
            "revoke other on vacant floor",
            false,
            Some(2),
            1,
            false,
            &vacant[..],
            false,
        ),
        (
            "self-grant on vacant floor (#235)",
            false,
            Some(2),
            2,
            true,
            &vacant[..],
            true,
        ),
    ] {
        assert_eq!(
            control_change_allowed(privileged, actor, target, grant, roster.iter().copied()),
            expected,
            "{label}"
        );
    }

    let ro = participant(1, false, "", 80);
    let rw = participant(2, true, "", 80);
    assert!(sole_participant_lacks_control(std::slice::from_ref(&ro)));
    assert!(!sole_participant_lacks_control(std::slice::from_ref(&rw)));
    assert!(!sole_participant_lacks_control(&[ro.clone(), ro.clone()]));
    assert!(!sole_participant_lacks_control(&[ro.clone(), rw.clone()]));
    assert!(!sole_participant_lacks_control(&[]));

    assert_eq!(sole_detach_target(&[ro.clone(), rw.clone()]), Some(2));
    assert_eq!(
        sole_detach_target(&[participant(7, false, "", 80)]),
        Some(7)
    );
    assert_eq!(
        sole_detach_target(&[participant(1, true, "", 80), rw]),
        None
    );
    assert_eq!(sole_detach_target(&[ro.clone(), ro]), None);
    assert_eq!(sole_detach_target(&[]), None);
}

/// DetachChord state machine: ordinary input passes untouched, Cmd+K Shift+Q
/// detaches swallowing the chord, split/CapsLock/release sequences match,
/// other Cmd+K chords pass whole, lone Esc / dead CSIs forward immediately,
/// and lone prefixes or Cmd+K release on flush.
#[test]
fn detach_chord_handles_ordinary_input_chords_splits_and_flushes() {
    // Ordinary input untouched.
    let mut c = DetachChord::default();
    let input = b"ls -la\r\x1b[A\x0bQ\x1b[107;5u";
    assert_eq!(c.feed(input), (input.to_vec(), false));
    assert!(!c.holding());

    // Cmd+K then Shift+Q detaches and drops chord + trailing bytes.
    let mut c = DetachChord::default();
    let mut seq = b"echo".to_vec();
    seq.extend_from_slice(CMD_K);
    seq.extend_from_slice(b"Qtrailing");
    assert_eq!(c.feed(&seq), (b"echo".to_vec(), true));

    // Split leader + CapsLock (mods 9+64=73) + release event + kitty Cmd+Shift+Q.
    let mut c = DetachChord::default();
    assert_eq!(c.feed(b"\x1b[107;7"), (Vec::new(), false));
    assert_eq!(c.feed(b"3u"), (Vec::new(), false));
    assert!(c.holding());
    assert_eq!(c.feed(b"\x1b[107;73:3u"), (Vec::new(), false));
    assert_eq!(c.feed(b"\x1b[113;10u"), (Vec::new(), true));

    // Cmd+K then another key arrives whole.
    let mut c = DetachChord::default();
    assert_eq!(c.feed(CMD_K), (Vec::new(), false));
    let mut expected = CMD_K.to_vec();
    expected.extend_from_slice(b"t");
    assert_eq!(c.feed(b"t"), (expected, false));
    assert!(!c.holding());

    // Lone Esc and non-matching CSI forward immediately; matching prefix flushes.
    let mut c = DetachChord::default();
    assert_eq!(c.feed(b"\x1b"), (b"\x1b".to_vec(), false));
    assert!(!c.holding());
    assert_eq!(c.feed(b"\x1b[1;5"), (b"\x1b[1;5".to_vec(), false));
    assert!(!c.holding());
    assert_eq!(c.feed(b"\x1b[10"), (Vec::new(), false));
    assert!(c.holding());
    assert_eq!(c.flush(), b"\x1b[10");

    // Lone Cmd+K released by flush; subsequent 'q' passes through.
    let mut c = DetachChord::default();
    assert_eq!(c.feed(CMD_K), (Vec::new(), false));
    assert_eq!(c.flush(), CMD_K);
    assert!(!c.holding());
    assert_eq!(c.feed(b"q"), (b"q".to_vec(), false));
}

/// Client teardown escape sequence resets every terminal mode, attach end
/// notes report running/ended status and window reattach commands, and the
/// version mismatch banner/key mapping is actionable and CRLF-safe (#53).
#[test]
fn client_ui_teardown_end_notes_and_mismatch_banner() {
    let seq = String::from_utf8(client_teardown_seq()).unwrap();
    for (mode, what) in [
        ("\x1b[?1049l", "alternate screen"),
        ("\x1b[?1000l", "mouse clicks"),
        ("\x1b[?1003l", "mouse motion"),
        ("\x1b[?1006l", "SGR mouse"),
        ("\x1b[?2004l", "bracketed paste"),
        ("\x1b[?1004l", "focus reports"),
        ("\x1b[<1u", "kitty keyboard flags"),
        ("\x1b[?25h", "cursor visibility"),
        ("\x1b]22;\x1b\\", "pointer shape"),
    ] {
        assert!(seq.contains(mode), "teardown must reset {what}: {seq:?}");
    }

    assert!(attach_end_note(&PumpOutcome::Detached, true).starts_with("Detached"));
    assert!(attach_end_note(&PumpOutcome::Disconnected, true).contains("keeps running"));
    assert_eq!(
        attach_end_note(&PumpOutcome::Disconnected, false),
        "The croft session ended."
    );
    let win_sock = Path::new("/tmp/0db75869317a960b-a1b2c3d4.mux.sock");
    let win_note = attach_end_note_for_socket(win_sock, &PumpOutcome::Detached, true);
    assert!(
        win_note.contains("croft attach --session 0db7-a1b2"),
        "{win_note}"
    );

    let banner = mismatch_banner(Some("0.1.638"), "0.1.698");
    assert!(banner.contains("0.1.638") && banner.contains("0.1.698"));
    assert!(banner.contains("[C]") && banner.contains("[R]"));
    assert!(
        !banner.replace("\r\n", "").contains('\n'),
        "every newline must be CRLF"
    );
    assert!(mismatch_banner(None, "0.1.698").contains("reports no version"));
    for (byte, expected) in [
        (b'c', MismatchAction::Continue),
        (b'C', MismatchAction::Continue),
        (b'r', MismatchAction::Restart),
        (b'R', MismatchAction::Restart),
        (b'q', MismatchAction::Detach),
        (0x1b, MismatchAction::Detach),
    ] {
        assert_eq!(mismatch_action(byte), expected, "byte {byte:#x}");
    }
}

/// Stale-client version notices: numeric ordering, deduplication, churn
/// suppression on resize, host-swap version escalation (#652), and legacy
/// versionless participant JSON decoding.
#[test]
fn stale_client_version_notices_and_session_version() {
    let pv = |v: &str| participant(1, true, v, 80);

    assert_eq!(stale_client_notice(&[pv("0.1.959")], "0.1.959"), None);
    assert_eq!(stale_client_notice(&[pv("")], "0.1.959"), None);
    assert_eq!(stale_client_notice(&[pv("0.1.990")], "0.1.959"), None);
    let n = stale_client_notice(&[pv("0.1.900"), pv("0.1.959"), pv("0.1.900")], "0.1.959").unwrap();
    assert!(
        n.contains("croft 0.1.959") && n.contains("still runs 0.1.900."),
        "{n}"
    );
    assert!(n.contains("; a client still"), "{n}");
    // Alone, the old client is the window the notice is read in (#3322).
    let n = stale_client_notice(&[pv("0.1.900")], "0.1.959").unwrap();
    assert!(
        n.contains("; this window's connection still runs 0.1.900."),
        "{n}"
    );
    // Numeric, not lexical.
    assert!(stale_client_notice(&[pv("0.1.99")], "0.1.959").is_some());
    assert_eq!(stale_client_notice(&[pv("0.1.1000")], "0.1.959"), None);
    let ordered =
        stale_client_notice(&[pv("0.1.900"), pv("0.1.1000"), pv("0.1.99")], "0.1.1001").unwrap();
    assert!(
        ordered.contains("still runs 0.1.99, 0.1.900, 0.1.1000."),
        "{ordered}"
    );
    let old: Vec<Participant> =
        serde_json::from_str(r#"[{"id":1,"name":"x","cols":80,"rows":24,"control":true}]"#)
            .unwrap();
    assert_eq!(old[0].version, "");

    // Churn suppression across resizes, new old version, upgrade, and host swap.
    let own = "0.1.959";
    let first =
        stale_client_notice_on_change(None, &[participant(1, true, "0.1.900", 80)], own).unwrap();
    assert_eq!(
        stale_client_notice_on_change(Some(&first), &[participant(1, true, "0.1.900", 120)], own),
        None
    );
    assert!(
        stale_client_notice_on_change(
            Some(&first),
            &[
                participant(1, true, "0.1.900", 80),
                participant(2, true, "0.1.901", 80),
            ],
            own
        )
        .is_some()
    );
    assert_eq!(
        stale_client_notice_on_change(Some(&first), &[participant(1, true, own, 80)], own),
        None
    );
    assert!(
        stale_client_notice_on_change(None, &[participant(1, true, own, 80)], "0.1.960").is_some()
    );

    // #652: a swapped host newer than the inner croft sets the reference version.
    let reference = session_version("0.1.1004", Some("0.1.1005"));
    assert_eq!(reference, "0.1.1005");
    let n = stale_client_notice(&[pv("0.1.1004")], reference).unwrap();
    assert!(
        n.contains("croft 0.1.1005") && n.contains("still runs 0.1.1004."),
        "{n}"
    );
    assert_eq!(session_version("0.1.1004", None), "0.1.1004");
    assert_eq!(session_version("0.1.1004", Some("0.1.1003")), "0.1.1004");
}

// ---------------------------------------------------------------------------
// Outbox, swap delivery fence, and bounded socket writes
// ---------------------------------------------------------------------------

/// Outbox invariants (#228, #321): overflowing `CLIENT_QUEUE_LIMIT` latches
/// dead and frees backlog, a single oversized frame is still delivered intact,
/// and sequence numbers advance only when the writer marks delivery.
#[test]
fn outbox_enforces_queue_limit_oversized_frames_and_delivery_seq() {
    // Queue limit latching dead + releasing backlog.
    let outbox = Outbox::new();
    let chunk = vec![b'x'; 64 * 1024];
    let mut accepted = 0;
    while outbox.push(&chunk) {
        accepted += 1;
        assert!(accepted < 1000, "the outbox must not accept without bound");
    }
    assert!(accepted >= CLIENT_QUEUE_LIMIT / chunk.len());
    assert!(outbox.is_dead());
    assert_eq!(outbox.queue.lock().unwrap().bytes, 0);
    assert!(!outbox.push(&chunk), "dead latches: it never revives");
    assert!(outbox.pop_blocking().is_none());

    // Oversized single frame reaches a healthy peer intact.
    let outbox = Outbox::new();
    let huge = vec![b'x'; CLIENT_QUEUE_LIMIT + 1];
    assert!(outbox.push(&huge));
    assert_eq!(outbox.pop_blocking().map(|f| f.len()), Some(huge.len()));

    // Sequence delivery accounting.
    let o = Outbox::new();
    assert_eq!(o.push_seq(b"a"), Some(1));
    assert_eq!(o.push_seq(b"b"), Some(2));
    assert!(!o.delivered_through(1), "queued is not delivered");
    o.pop_blocking();
    o.mark_delivered();
    assert!(o.delivered_through(1));
    assert!(!o.delivered_through(2));
    o.pop_blocking();
    o.mark_delivered();
    assert!(o.delivered_through(2));
}

/// Swap delivery barrier and farewell fence (#321): `await_delivery` waits
/// until delivered (releasing at once on delivery or peer death) while
/// bounding a parked writer; `seal_against_new_arrivals` gives late goodbyes
/// time to deliver while respecting its hard cap.
#[test]
fn swap_barrier_and_farewell_fence_wait_for_delivery_and_respect_caps() {
    // Parked writer waits out budget, then gives up.
    let parked = Outbox::new();
    let seq = parked.push_seq(b"invitation").expect("queued");
    let budget = Duration::from_millis(300);
    let started = Instant::now();
    await_delivery(&[(Arc::clone(&parked), seq)], Instant::now() + budget);
    assert!(started.elapsed() >= budget);
    assert!(started.elapsed() < budget * 10);

    // Live delivery releases immediately.
    let live = Outbox::new();
    let seq = live.push_seq(b"invitation").expect("queued");
    let writer = {
        let o = Arc::clone(&live);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            o.pop_blocking();
            o.mark_delivered();
        })
    };
    let started = Instant::now();
    await_delivery(
        &[(Arc::clone(&live), seq)],
        Instant::now() + Duration::from_secs(5),
    );
    assert!(started.elapsed() < Duration::from_secs(1));
    writer.join().unwrap();

    // Dead peer releases immediately.
    let dead = Outbox::new();
    let seq = dead.push_seq(b"invitation").expect("queued");
    dead.kill();
    let started = Instant::now();
    await_delivery(&[(dead, seq)], Instant::now() + Duration::from_secs(5));
    assert!(started.elapsed() < Duration::from_secs(1));

    // Farewell fence waits for a late-registered goodbye to deliver.
    let dir = tempfile::tempdir().unwrap();
    let host = bare_host(&dir.path().join("late.mux.sock"));
    host.swapping.store(true, Ordering::SeqCst);
    let outbox = Outbox::new();
    let seq = outbox.push_seq(b"goodbye").expect("queued");
    host.farewells
        .lock()
        .unwrap()
        .push((Arc::clone(&outbox), seq));
    let writer = {
        let o = Arc::clone(&outbox);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(120));
            o.pop_blocking();
            o.mark_delivered();
        })
    };
    let started = Instant::now();
    let sealed = seal_against_new_arrivals(&host, Instant::now() + Duration::from_secs(5));
    assert!(outbox.delivered_through(seq));
    assert!(started.elapsed() >= Duration::from_millis(100));
    drop(sealed);
    writer.join().unwrap();

    // Farewell fence gives up at its hard cap if a goodbye never delivers.
    let host = bare_host(&dir.path().join("capped.mux.sock"));
    host.swapping.store(true, Ordering::SeqCst);
    let outbox = Outbox::new();
    let seq = outbox.push_seq(b"goodbye").expect("queued");
    host.farewells
        .lock()
        .unwrap()
        .push((Arc::clone(&outbox), seq));
    let started = Instant::now();
    let _sealed = seal_against_new_arrivals(&host, Instant::now() + Duration::from_millis(200));
    assert!(started.elapsed() < Duration::from_secs(3));
    assert!(!outbox.delivered_through(seq));
}

/// A peer that stops draining its socket (stopped with SIGSTOP, or
/// itself blocked mid-write) used to wedge the writer forever: the
/// WouldBlock loop had no deadline, and on the UI thread that froze
/// croft with no escape. The write must give up and report failure.
#[test]
fn write_frame_blocking_gives_up_when_the_peer_never_drains() {
    use std::io::Write;
    let (mut a, b) = UnixStream::pair().unwrap();
    a.set_nonblocking(true).unwrap();
    let chunk = [0u8; 8192];
    while a.write(&chunk).is_ok() {}
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let ok = write_frame_blocking(&mut a, &[0u8; 65536]);
        let _ = tx.send(ok);
    });
    match rx.recv_timeout(Duration::from_secs(8)) {
        Ok(ok) => assert!(!ok, "a wedged write must report failure, not success"),
        Err(_) => panic!("write_frame_blocking hung past its deadline on a wedged peer"),
    }
    drop(b);
}

/// Bounded frame writes respect deadlines on both `Interrupted` signal storms
/// and large frames against a stalled blocking Unix socket while keeping
/// `O_NONBLOCK` clear for the sibling reader thread (#2968).
#[test]
fn write_frame_bounded_handles_interrupt_storm_and_stalled_blocking_socket() {
    use std::os::fd::AsRawFd;

    struct InterruptForever;
    impl std::io::Write for InterruptForever {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::from(std::io::ErrorKind::Interrupted))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let ok = write_frame_blocking_with_deadline(
            &mut InterruptForever,
            &[0u8; 16],
            std::time::Instant::now() + Duration::from_millis(100),
        );
        let _ = tx.send(ok);
    });
    match rx.recv_timeout(Duration::from_secs(4)) {
        Ok(ok) => assert!(
            !ok,
            "an interrupt storm must report failure at the deadline"
        ),
        Err(_) => panic!("write_frame_blocking spun past its deadline on Interrupted"),
    }

    // #2968: large frame against stalled blocking socket times out and leaves
    // O_NONBLOCK clear.
    let (mut sock_tx, _sock_rx) = UnixStream::pair().unwrap();
    let big_frame = vec![b'X'; 2 * 1024 * 1024];
    let started = Instant::now();
    let ok = write_frame_bounded(
        &mut sock_tx,
        &big_frame,
        started + Duration::from_millis(200),
    );
    let elapsed = started.elapsed();
    assert!(!ok, "stalled peer must time out rather than succeed");
    assert!(
        elapsed < Duration::from_secs(1),
        "write_frame_bounded blocked past its 200ms deadline ({elapsed:?})"
    );
    let flags = unsafe { libc::fcntl(sock_tx.as_raw_fd(), libc::F_GETFL) };
    assert_eq!(
        flags & libc::O_NONBLOCK,
        0,
        "shared socket file description must stay blocking for the reader thread"
    );
}

// ---------------------------------------------------------------------------
// Integration tests: live session host over real Unix sockets & PTYs
// ---------------------------------------------------------------------------

/// Issue #227: a read that expires with nothing on the wire must keep
/// waiting until the budget runs out, and then report what the client was
/// waiting for.
#[test]
#[should_panic(expected = "timed out")]
fn read_until_waits_out_an_idle_socket_instead_of_unwrapping_would_block() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("s.mux.sock");
    let _server = spawn_test_server(socket.clone());
    wait_alive(&socket);
    let mut c = TestClient::connect(&socket, "idle", 80, 24);
    c.read_until_within(Duration::from_millis(300), |f| matches!(f, Frame::Bytes(_)));
}

/// Core host lifecycle: clears a predecessor's stale marker (#238), binds
/// 0600, answers Hello with ServerHello version (#53), broadcasts output,
/// drops read-only input, mirrors presence sidecar, propagates exit, and
/// unlinks the socket.
#[test]
fn serve_broadcasts_output_enforces_readonly_and_propagates_exit() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("s.mux.sock");
    std::fs::write(stale_marker_path(&socket), b"").unwrap();
    let server = spawn_test_server(socket.clone());
    wait_alive(&socket);
    wait_marker_cleared(&socket);
    assert!(
        !stale_marker_path(&socket).exists(),
        "the marker must not outlive the host it described"
    );

    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&socket).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "socket mode must be 0600");
    }

    let mut a = TestClient::connect(&socket, "owner", 120, 40);
    let frames = a.read_until(|f| matches!(f, Frame::Control(Control::Presence { .. })));
    let version = frames.iter().find_map(|f| match f {
        Frame::Control(Control::ServerHello { version }) => Some(version.as_str()),
        _ => None,
    });
    assert_eq!(
        version,
        Some(env!("CARGO_PKG_VERSION")),
        "server must answer Hello with its version before Presence"
    );
    let ps = roster(&frames).unwrap();
    assert_eq!(ps.len(), 1);
    assert!(ps[0].control, "first client must hold write control");

    let mut b = TestClient::connect(&socket, "guest", 100, 50);
    let frames = b.read_until(|f| matches!(f, Frame::Control(Control::Presence { .. })));
    let ps = roster(&frames).unwrap();
    assert_eq!(ps.len(), 2);
    let guest = ps.iter().find(|p| p.name == "guest").unwrap();
    assert!(!guest.control, "second client must attach read-only");

    let sidecar = std::fs::read_to_string(presence_path(&socket)).unwrap();
    assert!(sidecar.contains("owner") && sidecar.contains("guest"));

    b.send(&encode_bytes_frame(b"INTRUDER"));
    a.send(&encode_bytes_frame(b"hi\r"));
    let a_frames =
        a.read_until(|f| matches!(f, Frame::Bytes(b) if b.windows(2).any(|w| w == b"hi")));
    let b_frames =
        b.read_until(|f| matches!(f, Frame::Bytes(b) if b.windows(2).any(|w| w == b"hi")));
    assert!(!output_text(&a_frames).contains("INTRUDER"));
    assert!(!output_text(&b_frames).contains("INTRUDER"));

    a.send(&encode_bytes_frame(&[0x04]));
    let frames = a.read_until(|f| matches!(f, Frame::Control(Control::Exit { .. })));
    assert!(
        frames
            .iter()
            .any(|f| matches!(f, Frame::Control(Control::Exit { code: 0 })))
    );
    assert_eq!(server.join().unwrap(), 0);
    assert!(!socket.exists(), "server must unlink its socket on exit");
}

/// Clients that join at once are announced in the order they joined: a roster
/// that is already out of date must not follow the one that replaced it, or
/// everyone attached goes on seeing it.
#[test]
fn an_older_roster_never_follows_a_newer_one() {
    const JOINING: usize = 48;
    for _ in 0..10 {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("s.mux.sock");
        let _server = spawn_test_server(socket.clone());
        wait_alive(&socket);
        let mut watcher = TestClient::connect(&socket, "watcher", 80, 24);
        // Seated before the others, so it is sent one roster per join.
        watcher.read_until(|f| matches!(f, Frame::Control(Control::Presence { .. })));
        let joined: Vec<TestClient> = std::thread::scope(|s| {
            let joining: Vec<_> = (0..JOINING)
                .map(|i| {
                    let socket = &socket;
                    s.spawn(move || TestClient::connect(socket, &format!("c{i}"), 80, 24))
                })
                .collect();
            joining.into_iter().map(|j| j.join().unwrap()).collect()
        });
        let mut sizes = Vec::new();
        while sizes.len() < JOINING {
            let frames =
                watcher.read_until(|f| matches!(f, Frame::Control(Control::Presence { .. })));
            sizes.extend(frames.iter().filter_map(|f| match f {
                Frame::Control(Control::Presence { participants }) => Some(participants.len()),
                _ => None,
            }));
        }
        assert!(sizes.is_sorted(), "a smaller roster came later: {sizes:?}");
        assert_eq!(sizes.last(), Some(&(JOINING + 1)));
        drop(joined);
    }
}

/// #229: a reconnecting client with a matching `client_id` displaces its own
/// half-open ghost (keeping write control and updating winsize), while distinct
/// `client_id`s (even with identical names) and empty legacy ids never displace.
#[test]
fn client_id_eviction_displaces_own_ghost_and_keeps_distinct_clients() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("s.mux.sock");
    let _server = spawn_test_server(socket.clone());
    wait_alive(&socket);

    let mut first = TestClient::connect_as(&socket, "vitali@mac", 80, 24, "relay-key-1");
    first.read_until(|f| matches!(f, Frame::Control(Control::Presence { .. })));

    let mut back = TestClient::connect_as(&socket, "vitali@mac", 120, 40, "relay-key-1");
    let frames = back.read_until(|f| matches!(f, Frame::Control(Control::Presence { .. })));
    let ps = roster(&frames).expect("presence");
    assert_eq!(ps.len(), 1, "reconnect must displace its ghost");
    assert_eq!((ps[0].cols, ps[0].rows), (120, 40));
    assert!(ps[0].control, "reconnecting owner must keep control");
    drop(first);

    // Same name, different client_id: must coexist.
    let mut b = TestClient::connect_as(&socket, "vitali@mac", 80, 24, "relay-key-b");
    let frames = b.read_until(|f| {
        matches!(f, Frame::Control(Control::Presence { participants }) if participants.len() == 2)
    });
    assert_eq!(roster(&frames).unwrap().len(), 2);

    // Two empty-id legacy clients also coexist without displacing each other.
    let mut c = TestClient::connect(&socket, "legacy", 80, 24);
    c.read_until(|f| matches!(f, Frame::Control(Control::Presence { .. })));
    let mut d = TestClient::connect(&socket, "legacy", 80, 24);
    let frames = d.read_until(|f| {
        matches!(f, Frame::Control(Control::Presence { participants }) if participants.len() == 4)
    });
    assert_eq!(roster(&frames).unwrap().len(), 4);
}

/// #53 part 2: an attach from a 0x0 PTY (`script`, headless CI) still fires
/// the repaint WINCH jiggle on the inner PTY even with no sized clients.
#[test]
fn an_observer_only_attach_still_jiggles_the_inner_pty() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("s.mux.sock");
    let server = spawn_test_server_with(
        socket.clone(),
        vec![
            String::from("/bin/sh"),
            String::from("-c"),
            String::from("trap 'printf WINCHED' WINCH; while :; do printf .; sleep 0.05; done"),
        ],
    );
    wait_alive(&socket);
    let mut observer = TestClient::connect(&socket, "observer", 0, 0);
    observer.read_until(|f| matches!(f, Frame::Bytes(b) if b.contains(&b'.')));
    let second = TestClient::connect(&socket, "observer-two", 0, 0);
    observer.read_until(|f| matches!(f, Frame::Bytes(b) if b.windows(7).any(|w| w == b"WINCHED")));
    drop(second);
    drop(observer);
    drop(server);
}

/// #228: a wedged client never stalls the other clients: even after saturating
/// the ghost's kernel socket buffer, the owner's echo round trips stay fast.
#[test]
fn a_wedged_client_never_stalls_the_other_clients() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("s.mux.sock");
    let _server = spawn_test_server(socket.clone());
    wait_alive(&socket);
    let mut owner = TestClient::connect(&socket, "owner", 120, 40);
    owner.read_until(|f| matches!(f, Frame::Control(Control::Presence { .. })));
    let ghost = TestClient::connect(&socket, "ghost", 80, 24);
    let frames = owner.read_until(|f| matches!(f, Frame::Control(Control::Presence { .. })));
    assert_eq!(roster(&frames).unwrap().len(), 2, "staging: ghost seated");

    let filler = vec![b'x'; 32 * 1024];
    let mut sender = owner.stream.try_clone().expect("clone owner socket");
    let warm = std::thread::spawn(move || {
        let frame = encode_bytes_frame(&filler);
        for _ in 0..64 {
            if sender.write_all(&frame).is_err() {
                break;
            }
        }
    });
    let mut drained = 0usize;
    let warm_deadline = Instant::now() + Duration::from_secs(20);
    while drained < 64 * 32 * 1024 && Instant::now() < warm_deadline {
        match owner.try_read_some() {
            Some(n) if n > 0 => drained += n,
            Some(_) => continue,
            None => break,
        }
    }
    let _ = warm.join();

    for round in 0..8 {
        let probe = format!("probe-{round}\n");
        let started = Instant::now();
        owner.send(&encode_bytes_frame(probe.as_bytes()));
        while started.elapsed() < WRITE_FRAME_DEADLINE * 2 {
            match owner.try_read_some() {
                Some(n) if n > 0 => break,
                Some(_) => continue,
                None => break,
            }
        }
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_millis(500),
            "round {round}: the owner waited {elapsed:?} behind a wedged peer; \
             the pump must never block on a client socket"
        );
    }
    drop(ghost);
}

/// #228: a client whose queue grows past [`CLIENT_QUEUE_LIMIT`] is evicted so
/// a permanently wedged peer cannot pin winsize or grow memory without bound.
#[test]
fn a_wedged_client_is_evicted_instead_of_freezing_the_pump() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("s.mux.sock");
    let _server = spawn_test_server(socket.clone());
    wait_alive(&socket);
    let mut owner = TestClient::connect(&socket, "owner", 120, 40);
    owner.read_until(|f| matches!(f, Frame::Control(Control::Presence { .. })));
    let ghost = TestClient::connect(&socket, "ghost", 80, 24);
    let frames = owner.read_until(|f| matches!(f, Frame::Control(Control::Presence { .. })));
    assert_eq!(roster(&frames).unwrap().len(), 2, "staging: ghost seated");

    let chunk = vec![b'x'; 32 * 1024];
    let rounds = (CLIENT_QUEUE_LIMIT / chunk.len()) * 4;
    let mut sender = owner.stream.try_clone().expect("clone owner socket");
    let flood = std::thread::spawn(move || {
        let frame = encode_bytes_frame(&chunk);
        for _ in 0..rounds {
            if sender.write_all(&frame).is_err() {
                break;
            }
        }
    });
    let mut evicted = false;
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        let frames = owner.read_until(|f| {
            matches!(f, Frame::Control(Control::Presence { .. })) || matches!(f, Frame::Bytes(_))
        });
        if frames
            .iter()
            .any(|f| matches!(f, Frame::Control(Control::Presence { .. })))
            && roster(&frames).is_some_and(|ps| !ps.iter().any(|p| p.name == "ghost"))
        {
            evicted = true;
            break;
        }
    }
    let _ = flood.join();
    assert!(
        evicted,
        "the wedged ghost must be evicted once its backlog passes the limit"
    );
    drop(ghost);
}

/// #356 end to end: `croft record`'s loop against a real host writes echoed
/// output to an asciicast v2 file sized to the owner's window, ignoring the
/// recorder's 0x0 size.
#[test]
fn croft_record_writes_the_sessions_output_to_a_cast() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("s.mux.sock");
    let _server = spawn_test_server(socket.clone());
    wait_alive(&socket);
    let mut owner = TestClient::connect(&socket, "owner", 80, 24);
    owner.read_until(|f| matches!(f, Frame::Control(Control::Presence { .. })));

    let cast = dir.path().join("out.cast");
    let rec_socket = socket.clone();
    let rec_cast = cast.clone();
    let recorder = std::thread::spawn(move || {
        let mut file = std::fs::File::create(&rec_cast).unwrap();
        let until = std::time::Instant::now() + Duration::from_millis(1500);
        crate::session_record::record_to(
            &rec_socket,
            &mut file,
            "ws",
            Some(until),
            &std::sync::atomic::AtomicBool::new(false),
        )
    });
    std::thread::sleep(Duration::from_millis(300));
    owner.send(&encode_frame(0, b"hello\n"));
    recorder.join().unwrap().expect("record_to");

    if let Some(keep) = std::env::var_os("CROFT_KEEP_CAST") {
        std::fs::copy(&cast, keep).unwrap();
    }
    let text = std::fs::read_to_string(&cast).unwrap();
    let mut lines = text.lines();
    let header: serde_json::Value = serde_json::from_str(lines.next().expect("a header")).unwrap();
    assert_eq!(header["version"], 2);
    assert_eq!(
        (header["width"].as_u64(), header["height"].as_u64()),
        (Some(80), Some(24))
    );
    let events: Vec<serde_json::Value> = lines
        .map(|l| serde_json::from_str(l).expect("each event is JSON"))
        .collect();
    assert!(
        events
            .iter()
            .any(|e| e[1] == "o" && e[2].as_str().is_some_and(|d| d.contains("hello"))),
        "the typed text is in the cast: {text}"
    );
}

/// Write-control transitions: a 0x0 observer attaching first takes no control
/// (#356), the first real client gets control, guests cannot self-grant while
/// explicit Grant/Revoke move write access, and detaching leaves existing
/// guests read-only until a fresh attach claims the vacant floor.
#[test]
fn control_transfer_observer_detach_grant_and_revoke() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("s.mux.sock");
    let _server = spawn_test_server(socket.clone());
    wait_alive(&socket);

    // 0x0 observer attaching first leaves control for the first real client.
    let mut rec = TestClient::connect(&socket, "recorder", 0, 0);
    let frames = rec.read_until(|f| matches!(f, Frame::Control(Control::Presence { .. })));
    assert!(!roster(&frames).unwrap()[0].control);

    let mut a = TestClient::connect(&socket, "owner", 80, 24);
    let frames = a.read_until(|f| {
        matches!(f, Frame::Control(Control::Presence { participants }) if participants.len() == 2)
    });
    assert!(
        roster(&frames)
            .unwrap()
            .iter()
            .find(|p| p.name == "owner")
            .unwrap()
            .control
    );
    drop(rec);
    a.read_until(|f| {
        matches!(f, Frame::Control(Control::Presence { participants }) if participants.len() == 1)
    });

    // Guest attaches read-only; self-grant is refused; owner Grant/Revoke work.
    let mut b = TestClient::connect(&socket, "guest", 80, 24);
    let frames = b.read_until(|f| {
        matches!(f, Frame::Control(Control::Presence { participants }) if participants.len() == 2)
    });
    let guest_id = roster(&frames)
        .unwrap()
        .iter()
        .find(|p| p.name == "guest")
        .unwrap()
        .id;

    b.send(&encode_control_frame(&Control::Grant { id: guest_id }));
    a.send(&encode_control_frame(&Control::Grant { id: guest_id }));
    let frames = b.read_until(|f| {
        matches!(f, Frame::Control(Control::Presence { participants })
            if participants.iter().any(|p| p.name == "guest" && p.control))
    });
    let grants: Vec<bool> = frames
        .iter()
        .filter_map(|f| match f {
            Frame::Control(Control::Presence { participants }) => participants
                .iter()
                .find(|p| p.name == "guest")
                .map(|p| p.control),
            _ => None,
        })
        .collect();
    assert_eq!(grants.last(), Some(&true));

    b.send(&encode_bytes_frame(b"granted\r"));
    let echoed = b.read_until(
        |f| matches!(f, Frame::Bytes(bytes) if bytes.windows(7).any(|w| w == b"granted")),
    );
    assert!(output_text(&echoed).contains("granted"));

    a.send(&encode_control_frame(&Control::Revoke { id: guest_id }));
    a.read_until(|f| {
        matches!(f, Frame::Control(Control::Presence { participants })
            if participants.iter().any(|p| p.name == "guest" && !p.control))
    });

    // Holder detaches: guest stays read-only, next fresh attach gains control.
    a.send(&encode_control_frame(&Control::Detach));
    let frames = b.read_until(|f| {
        matches!(f, Frame::Control(Control::Presence { participants }) if participants.len() == 1)
    });
    assert!(!roster(&frames).unwrap()[0].control);

    let mut c = TestClient::connect(&socket, "returning", 80, 24);
    let frames = c.read_until(|f| {
        matches!(f, Frame::Control(Control::Presence { participants }) if participants.len() == 2)
    });
    assert!(
        roster(&frames)
            .unwrap()
            .iter()
            .find(|p| p.name == "returning")
            .unwrap()
            .control
    );
}

/// #234/#235 `Control::Claim` escape hatch: refused while someone holds
/// control, granted to a sole read-only survivor after holder detach, and
/// also reclaims control after a sole holder self-revokes.
#[test]
fn control_claim_recovers_vacant_roster_and_refuses_when_held() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("s.mux.sock");
    let _server = spawn_test_server(socket.clone());
    wait_alive(&socket);

    let mut owner = TestClient::connect(&socket, "owner", 120, 40);
    owner.read_until(|f| matches!(f, Frame::Control(Control::Presence { .. })));
    let mut guest = TestClient::connect(&socket, "guest", 100, 50);
    guest.read_until(|f| matches!(f, Frame::Control(Control::Presence { .. })));

    // Claim against a held roster is refused (resize acts as sync barrier).
    guest.send(&encode_control_frame(&Control::Claim));
    guest.send(&encode_control_frame(&Control::Resize {
        cols: 101,
        rows: 50,
    }));
    let frames = guest.read_until(|f| {
        matches!(f, Frame::Control(Control::Presence { participants })
            if participants.iter().any(|p| p.cols == 101))
    });
    let ps = roster(&frames).unwrap();
    assert!(!ps.iter().find(|p| p.name == "guest").unwrap().control);
    assert!(ps.iter().find(|p| p.name == "owner").unwrap().control);

    // Owner detaches -> sole read-only survivor recovers control via Claim.
    owner.send(&encode_control_frame(&Control::Detach));
    let frames = guest.read_until(|f| {
        matches!(f, Frame::Control(Control::Presence { participants }) if participants.len() == 1)
    });
    assert!(sole_participant_lacks_control(&roster(&frames).unwrap()));
    guest.send(&encode_control_frame(&Control::Claim));
    let frames = guest.read_until(|f| {
        matches!(f, Frame::Control(Control::Presence { participants })
            if participants.iter().any(|p| p.control))
    });
    let ps = roster(&frames).unwrap();
    assert_eq!(ps.len(), 1);
    assert!(ps[0].control);
    let survivor_id = ps[0].id;

    // Self-revoking rests the roster vacant; Claim recovers it again.
    guest.send(&encode_control_frame(&Control::Revoke { id: survivor_id }));
    let frames = guest.read_until(|f| {
        matches!(f, Frame::Control(Control::Presence { participants })
            if participants.iter().all(|p| !p.control))
    });
    assert!(sole_participant_lacks_control(&roster(&frames).unwrap()));
    guest.send(&encode_control_frame(&Control::Claim));
    let frames = guest.read_until(|f| {
        matches!(f, Frame::Control(Control::Presence { participants })
            if participants.iter().any(|p| p.control))
    });
    assert!(roster(&frames).unwrap()[0].control);
}

/// Privileged inner channel: wrong token is powerless, authenticated channels
/// stay off the roster, `InnerChannel` API grants/kicks and updates the
/// presence sidecar, raw inner channel revokes, and it never receives PTY
/// broadcast bytes or Presence frames (only Typing attribution).
#[test]
fn inner_channel_auth_grant_revoke_kick_and_no_pty_leak() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("s.mux.sock");
    let _server = spawn_test_server(socket.clone());
    wait_alive(&socket);

    let mut a = TestClient::connect(&socket, "owner", 80, 24);
    a.read_until(|f| matches!(f, Frame::Control(Control::Presence { .. })));
    let mut impostor = connect_inner(&socket, "wrong-token");
    let mut inner = connect_inner(&socket, TEST_TOKEN);
    let mut channel = InnerChannel::connect(&socket, TEST_TOKEN).expect("channel");
    assert_eq!(channel.presence, presence_path(&socket));

    let mut b = TestClient::connect(&socket, "guest", 80, 24);
    let frames = b.read_until(|f| {
        matches!(f, Frame::Control(Control::Presence { participants }) if participants.len() == 2)
    });
    let ps = roster(&frames).unwrap();
    assert_eq!(ps.len(), 2, "privileged channels never join the roster");
    let guest_id = ps.iter().find(|p| p.name == "guest").unwrap().id;

    // Wrong-token channel cannot grant (owner resize acts as sync barrier).
    impostor
        .write_all(&encode_control_frame(&Control::Grant { id: guest_id }))
        .unwrap();
    a.send(&encode_control_frame(&Control::Resize {
        cols: 81,
        rows: 24,
    }));
    let frames = b.read_until(|f| {
        matches!(f, Frame::Control(Control::Presence { participants })
            if participants.iter().any(|p| p.name == "owner" && p.cols == 81))
    });
    assert!(
        !roster(&frames)
            .unwrap()
            .iter()
            .find(|p| p.name == "guest")
            .unwrap()
            .control
    );

    // Valid InnerChannel grants control and presence sidecar reflects it.
    assert!(channel.set_control(guest_id, true));
    b.read_until(|f| {
        matches!(f, Frame::Control(Control::Presence { participants })
            if participants.iter().any(|p| p.name == "guest" && p.control))
    });
    let sidecar = read_presence(&channel.presence).expect("sidecar");
    assert!(sidecar.iter().any(|p| p.name == "guest" && p.control));

    // Raw inner channel revokes control.
    inner
        .write_all(&encode_control_frame(&Control::Revoke { id: guest_id }))
        .unwrap();
    b.read_until(|f| {
        matches!(f, Frame::Control(Control::Presence { participants })
            if participants.iter().any(|p| p.name == "guest" && !p.control))
    });

    // Privileged channel never receives PTY broadcast bytes or Presence frames.
    a.send(&encode_bytes_frame(b"noise\r"));
    a.read_until(|f| matches!(f, Frame::Bytes(bytes) if bytes.windows(5).any(|w| w == b"noise")));
    let mut probe = [0u8; 4096];
    let mut fr = FrameReader::new();
    loop {
        match inner.read(&mut probe) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                for f in fr.push(&probe[..n]) {
                    assert!(
                        matches!(f, Frame::Control(Control::Typing { .. })),
                        "privileged channel must only see typing attribution, got {f:?}"
                    );
                }
            }
        }
    }

    // Kick disconnects the guest and shrinks the roster back to owner.
    assert!(channel.kick(guest_id));
    let frames = a.read_until(|f| {
        matches!(f, Frame::Control(Control::Presence { participants }) if participants.len() == 1)
    });
    assert_eq!(roster(&frames).unwrap()[0].name, "owner");
}

/// Typing attribution reaches the privileged channel when the active writer
/// changes, without flooding markers while the same writer keeps typing.
#[test]
fn typing_markers_reach_privileged_channel_on_writer_change() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("s.mux.sock");
    let _server = spawn_test_server(socket.clone());
    wait_alive(&socket);

    let mut a = TestClient::connect(&socket, "owner", 80, 24);
    a.read_until(|f| matches!(f, Frame::Control(Control::Presence { .. })));
    let mut b = TestClient::connect(&socket, "guest", 80, 24);
    let frames = b.read_until(|f| {
        matches!(f, Frame::Control(Control::Presence { participants }) if participants.len() == 2)
    });
    let ps = roster(&frames).unwrap();
    let owner_id = ps.iter().find(|p| p.name == "owner").unwrap().id;
    let guest_id = ps.iter().find(|p| p.name == "guest").unwrap().id;
    let mut channel = InnerChannel::connect(&socket, TEST_TOKEN).expect("channel");

    let drain_marker = |channel: &mut InnerChannel| -> Option<u64> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(id) = channel.drain_typing().first().copied() {
                return Some(id);
            }
            if Instant::now() > deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    };

    a.send(&encode_bytes_frame(b"aa\r"));
    assert_eq!(drain_marker(&mut channel), Some(owner_id));

    a.send(&encode_bytes_frame(b"bb\r"));
    a.read_until(|f| matches!(f, Frame::Bytes(bytes) if bytes.windows(2).any(|w| w == b"bb")));
    let leftover = channel.drain_typing();
    assert!(
        leftover.is_empty() || leftover == [owner_id],
        "{leftover:?}"
    );

    assert!(channel.set_control(guest_id, true));
    b.read_until(|f| {
        matches!(f, Frame::Control(Control::Presence { participants })
            if participants.iter().any(|p| p.name == "guest" && p.control))
    });
    b.send(&encode_bytes_frame(b"cc\r"));
    assert_eq!(drain_marker(&mut channel), Some(guest_id));
}

/// A successor image adopting a predecessor's session (#238): the resume
/// plumbing yields a working host over inherited raw fds (PTY pump, owner
/// token sidecar, roster, raw-fd ioctl resize, and waitpid exit 143 on SIGTERM).
#[test]
fn a_resumed_host_serves_the_inherited_session() {
    use std::os::fd::IntoRawFd;
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("r.mux.sock");
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .unwrap();
    let child = pair
        .slave
        .spawn_command(CommandBuilder::new("/bin/cat"))
        .unwrap();
    drop(pair.slave);
    let master_fd = pair.master.as_raw_fd().expect("master fd");
    let child_pid = child.process_id().expect("child pid");
    std::mem::forget(pair.master);
    std::mem::forget(child);
    let listener_fd = crate::session::bind_socket_0600(&socket)
        .unwrap()
        .into_raw_fd();

    let resumed = resume_from(|name| {
        [
            (RESUME_LISTENER_ENV, listener_fd.to_string()),
            (RESUME_MASTER_ENV, master_fd.to_string()),
            (RESUME_CHILD_ENV, child_pid.to_string()),
            (RESUME_TOKEN_ENV, String::from(TEST_TOKEN)),
        ]
        .iter()
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.clone())
    })
    .expect("resume vars must parse")
    .expect("resume vars are present");

    let sock = socket.clone();
    let server = std::thread::spawn(move || run_resumed(&sock, resumed).expect("resumed host"));
    wait_alive(&socket);
    assert!(
        wait_owner_token(&socket).is_some(),
        "resumed host must publish owner token sidecar"
    );

    let mut a = TestClient::connect(&socket, "owner", 120, 40);
    let frames = a.read_until(|f| matches!(f, Frame::Control(Control::Presence { .. })));
    assert!(roster(&frames).unwrap()[0].control);
    a.send(&encode_bytes_frame(b"PING\n"));
    a.read_until(|f| matches!(f, Frame::Bytes(b) if b.windows(4).any(|w| w == b"PING")));
    a.send(&encode_control_frame(&Control::Resize {
        cols: 100,
        rows: 30,
    }));

    unsafe { libc::kill(child_pid as libc::pid_t, libc::SIGTERM) };
    let frames = a.read_until(|f| matches!(f, Frame::Control(Control::Exit { .. })));
    assert!(
        frames
            .iter()
            .any(|f| matches!(f, Frame::Control(Control::Exit { code: 143 }))),
        "SIGTERM on the inner child must surface as exit 143 to clients"
    );
    assert_eq!(server.join().unwrap(), 143);
}

/// Client attach loop (#679, #238, #321): closing without `Exit` reports
/// `Disconnected`, while `HostSwap` triggers reconnect + re-Hello (retrying
/// even when the dying host refuses the first reconnect with another
/// `HostSwap`) until the successor sends `Exit`.
#[test]
fn attach_loop_handles_disconnect_and_retries_across_host_swaps() {
    let dir = tempfile::tempdir().unwrap();
    let version = || String::from(env!("CARGO_PKG_VERSION"));

    // Case 1 (#679): kick / EOF without Exit -> Disconnected.
    {
        let socket = dir.path().join("kick.mux.sock");
        let listener = crate::session::bind_socket_0600(&socket).unwrap();
        let server = std::thread::spawn(move || {
            let (mut c, _) = listener.accept().unwrap();
            assert!(read_hello(&mut c), "client must Hello before anything else");
            c.write_all(&encode_control_frame(&Control::ServerHello {
                version: version(),
            }))
            .unwrap();
            c.write_all(&encode_bytes_frame(b"SCREEN")).unwrap();
            drop(c);
        });
        let mut stream = UnixStream::connect(&socket).unwrap();
        let outcome = attach_client_loop(&socket, &mut stream).expect("attach loop");
        assert!(
            matches!(outcome, PumpOutcome::Disconnected),
            "got {outcome:?}"
        );
        server.join().unwrap();
    }

    // Case 2 (#238, #321): pre-swap host invites swap, dying latched host
    // refuses reconnect with another HostSwap, successor delivers Exit(7).
    {
        let socket = dir.path().join("swap.mux.sock");
        let listener = crate::session::bind_socket_0600(&socket).unwrap();
        let attaches = Arc::new(AtomicU64::new(0));
        let counted = Arc::clone(&attaches);
        let server = std::thread::spawn(move || {
            for round in 1..=3 {
                let (mut c, _) = listener.accept().unwrap();
                assert!(read_hello(&mut c), "attach {round} must Hello");
                counted.fetch_add(1, Ordering::SeqCst);
                c.write_all(&encode_control_frame(&Control::ServerHello {
                    version: version(),
                }))
                .unwrap();
                match round {
                    1 => {
                        c.write_all(&encode_bytes_frame(b"BEFORE")).unwrap();
                        c.write_all(&encode_control_frame(&Control::HostSwap))
                            .unwrap();
                        drop(c);
                    }
                    2 => {
                        c.write_all(&encode_control_frame(&Control::HostSwap))
                            .unwrap();
                        drop(c);
                    }
                    _ => {
                        c.write_all(&encode_bytes_frame(b"AFTER")).unwrap();
                        c.write_all(&encode_control_frame(&Control::Exit { code: 7 }))
                            .unwrap();
                    }
                }
            }
        });
        let mut stream = UnixStream::connect(&socket).unwrap();
        let outcome = attach_client_loop(&socket, &mut stream).expect("attach loop");
        assert!(matches!(outcome, PumpOutcome::Exit(7)), "got {outcome:?}");
        server.join().unwrap();
        assert_eq!(attaches.load(Ordering::SeqCst), 3);
    }
}

/// Swap gate in `client_thread` (#321): outside a swap an arriving client is
/// seated normally; mid-swap it receives `ServerHello` + `HostSwap` without
/// joining the roster, enrolls its goodbye on the farewell fence until
/// delivered, and closes the connection cleanly.
#[test]
fn client_thread_seats_normally_and_refuses_mid_swap_with_farewell() {
    let dir = tempfile::tempdir().unwrap();

    // Outside swap: ordinary attach is seated.
    {
        let socket = dir.path().join("noswap.mux.sock");
        let listener = crate::session::bind_socket_0600(&socket).unwrap();
        let host = bare_host(&socket);
        let served = Arc::clone(&host);
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            client_thread(&served, stream);
        });
        let mut c = TestClient::connect(&socket, "owner", 80, 24);
        c.read_until(|f| matches!(f, Frame::Control(Control::Presence { .. })));
        assert_eq!(host.clients.lock().unwrap().len(), 1);
        drop(c);
        server.join().unwrap();
    }

    // Mid-swap: refused with ServerHello + HostSwap, enrolled in farewells, closed.
    {
        let socket = dir.path().join("swap.mux.sock");
        let listener = crate::session::bind_socket_0600(&socket).unwrap();
        let host = bare_host(&socket);
        host.swapping.store(true, Ordering::SeqCst);
        let served = Arc::clone(&host);
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            client_thread(&served, stream);
        });

        let mut c = TestClient::connect(&socket, "owner", 80, 24);
        let frames = c.read_until(|f| matches!(f, Frame::Control(Control::HostSwap)));
        assert!(
            frames
                .iter()
                .any(|f| matches!(f, Frame::Control(Control::ServerHello { .. })))
        );
        assert!(host.clients.lock().unwrap().is_empty());

        let (outbox, seq) = {
            let enrolled = host.farewells.lock().unwrap();
            assert_eq!(enrolled.len(), 1);
            (Arc::clone(&enrolled[0].0), enrolled[0].1)
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while !outbox.delivered_through(seq) {
            assert!(
                Instant::now() < deadline,
                "fence must record goodbye delivered"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        server.join().unwrap();

        // read_until already installed a timeout. macOS can reject
        // setsockopt after the peer has hung up. Check the actual EOF
        // and fail on a timeout instead of counting it as a close.
        let mut buf = [0u8; 32];
        match c.stream.read(&mut buf) {
            Ok(0) => {}
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {}
            result => panic!("a refused connection must be closed, got {result:?}"),
        }
    }
}

/// A swap that cannot exec reopens the swap latch so clients can still seat,
/// and restores the host's prior SIGPIPE handler (both `SIG_IGN` and any
/// custom handler).
#[test]
fn a_swap_that_cannot_exec_seats_clients_again() {
    use std::os::fd::AsRawFd;
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("failed.mux.sock");
    let host = bare_host(&socket);
    let devnull = std::fs::File::open("/dev/null").unwrap();
    let handoff = HandoffFds {
        listener: devnull.as_raw_fd(),
        master: devnull.as_raw_fd(),
        child_pid: std::process::id(),
    };
    let err = swap_to_new_image(&host, Path::new("/nonexistent/croft-successor"), &handoff);
    assert!(
        format!("{err:#}").contains("exec of updated binary"),
        "the error must name the failed exec; got {err:#}"
    );
    assert!(!host.swapping.load(Ordering::SeqCst));
    assert_eq!(
        sigpipe_action().map(|a| a.sa_sigaction),
        Some(libc::SIG_IGN)
    );

    // Negative: restores the host's own custom handler rather than a fixed one.
    extern "C" fn noop(_: libc::c_int) {}
    let mut custom: libc::sigaction = unsafe { std::mem::zeroed() };
    custom.sa_sigaction = noop as *const () as libc::sighandler_t;
    // SAFETY: installs a no-op handler for the test duration.
    unsafe { libc::sigaction(libc::SIGPIPE, &custom, std::ptr::null_mut()) };
    let _ = swap_to_new_image(&host, Path::new("/nonexistent/croft-successor"), &handoff);
    let after = sigpipe_action().map(|a| a.sa_sigaction);
    let mut ignore: libc::sigaction = unsafe { std::mem::zeroed() };
    ignore.sa_sigaction = libc::SIG_IGN;
    // SAFETY: restores the Rust runtime's SIGPIPE action.
    unsafe { libc::sigaction(libc::SIGPIPE, &ignore, std::ptr::null_mut()) };
    assert_eq!(after, Some(noop as *const () as libc::sighandler_t));
}

/// #2661: the host exports `CROFT_UNDERLINE_COLORS=1` to the inner croft for
/// every client, while each client's [`ScreenWriter`] strips underline color
/// SGR sequences across chunk splits only for terminals that cannot read them.
#[test]
fn underline_colours_enabled_for_inner_and_filtered_per_client() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("s.mux.sock");
    let server = spawn_test_server_with(
        socket.clone(),
        vec![
            String::from("/bin/sh"),
            String::from("-c"),
            String::from(
                "while :; do printf 'UL=%s.' \"$CROFT_UNDERLINE_COLORS\"; sleep 0.05; done",
            ),
        ],
    );
    wait_alive(&socket);
    let mut client = TestClient::connect(&socket, "owner", 80, 24);
    client.read_until(|f| matches!(f, Frame::Bytes(b) if b.windows(5).any(|w| w == b"UL=1.")));
    drop(client);
    drop(server);

    let frame: &[u8] = b"\x1b[4m\x1b[58;5;8mtab\x1b[24m\x1b[59m text";
    let mut plain = Vec::new();
    let mut writer = ScreenWriter::new(false);
    for half in frame.chunks(7) {
        writer.write(&mut plain, half).unwrap();
    }
    assert_eq!(plain, b"\x1b[4mtab\x1b[24m\x1b[59m text");
    let mut rich = Vec::new();
    ScreenWriter::new(true).write(&mut rich, frame).unwrap();
    assert_eq!(rich, frame);
}

/// A silent observer receives `ServerHello` and PTY byte stream without
/// appearing in the Presence roster.
#[test]
fn silent_observer_receives_bytes_without_entering_presence() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("s.mux.sock");
    let server = spawn_test_server_with(
        socket.clone(),
        vec![
            String::from("/bin/sh"),
            String::from("-c"),
            String::from("while :; do printf 'PING\\n'; sleep 0.05; done"),
        ],
    );
    wait_alive(&socket);

    let mut owner = TestClient::connect(&socket, "desktop", 120, 40);
    owner.read_until(|f| matches!(f, Frame::Control(Control::Presence { participants }) if participants.len() == 1));

    let mut obs = UnixStream::connect(&socket).unwrap();
    obs.set_read_timeout(Some(Duration::from_millis(200)))
        .unwrap();
    obs.write_all(&encode_control_frame(&Control::SilentObserve {
        client_id: String::from("daemon-mirror"),
        repaint: false,
    }))
    .unwrap();
    let mut reader = FrameReader::new();
    let mut buf = [0u8; 4096];
    let mut got_hello = false;
    let mut got_ping = false;
    let deadline = Instant::now() + Duration::from_secs(5);
    while (!got_hello || !got_ping) && Instant::now() < deadline {
        if let Ok(n) = obs.read(&mut buf) {
            if n == 0 {
                break;
            }
            for f in reader.push(&buf[..n]) {
                match f {
                    Frame::Control(Control::ServerHello { .. }) => got_hello = true,
                    Frame::Bytes(b) if b.windows(4).any(|w| w == b"PING") => got_ping = true,
                    _ => {}
                }
            }
        }
    }
    assert!(got_hello, "silent observer receives ServerHello");
    assert!(got_ping, "silent observer receives PTY bytes");

    let roster = read_presence(&presence_path(&socket)).unwrap_or_default();
    assert_eq!(roster.len(), 1, "silent observer must stay out of Presence");
    assert_eq!(roster[0].name, "desktop");

    drop(obs);
    drop(owner);
    drop(server);
}

/// `Control::OwnerClaim` rejects an invalid token (leaving a 0x0 observer
/// read-only with input blocked) and grants write control on the valid token.
#[test]
fn owner_claim_grants_control_to_observer_and_rejects_wrong_token() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("s.mux.sock");
    let server = spawn_test_server(socket.clone());
    wait_alive(&socket);

    let mut desktop = TestClient::connect(&socket, "desktop", 120, 40);
    desktop.read_until(|f| matches!(f, Frame::Control(Control::Presence { participants }) if participants.len() == 1));
    let token = wait_owner_token(&socket).expect("owner token sidecar written");

    let mut mobile = TestClient::connect(&socket, "mobile", 0, 0);
    mobile.read_until(|f| matches!(f, Frame::Control(Control::Presence { participants }) if participants.len() == 2));

    mobile.send(&encode_control_frame(&Control::OwnerClaim {
        token: String::from("00000000000000000000000000000000"),
    }));
    mobile.send(&encode_bytes_frame(b"NOPE\n"));
    mobile.send(&encode_control_frame(&Control::Resize { cols: 0, rows: 0 }));
    let barrier = mobile.read_until(|f| {
        matches!(
            f,
            Frame::Control(Control::Presence { participants }) if participants.len() == 2
        )
    });
    assert!(barrier.iter().any(|f| matches!(
        f,
        Frame::Control(Control::Presence { participants })
            if participants.iter().any(|p| p.name == "mobile" && !p.control)
    )));

    mobile.send(&encode_control_frame(&Control::OwnerClaim { token }));
    mobile.read_until(|f| {
        matches!(
            f,
            Frame::Control(Control::Presence { participants })
                if participants.iter().any(|p| p.name == "mobile" && p.control)
        )
    });
    mobile.send(&encode_bytes_frame(b"HELLO_OWNER\n"));
    let echoed = desktop
        .read_until(|f| matches!(f, Frame::Bytes(b) if b.windows(11).any(|w| w == b"HELLO_OWNER")));
    assert!(
        !echoed
            .iter()
            .any(|f| matches!(f, Frame::Bytes(b) if b.windows(4).any(|w| w == b"NOPE")))
    );

    drop(mobile);
    drop(desktop);
    drop(server);
}

/// Live `PtySize` tracking across desktop attach, silent observer, Reflow
/// overrides (both larger `200x60` and narrower `50x30`), desktop typing
/// displacement back to `160x45` with echo delivery, and detached Fit keeping
/// the last reflow size (`180x62`).
#[test]
fn pty_size_tracks_reflow_mobile_override_and_detached_fit() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("ptysize.mux.sock");
    // Use /bin/cat instead of `/bin/sh` (`dash` on Linux exits `read` on SIGWINCH).
    let server = spawn_test_server(socket.clone());
    wait_alive(&socket);

    let mut desktop = TestClient::connect(&socket, "desktop", 160, 45);
    desktop.read_until(|f| {
        matches!(
            f,
            Frame::Control(Control::PtySize {
                cols: 160,
                rows: 45
            })
        )
    });
    let token = wait_owner_token(&socket).expect("owner token sidecar");

    // Silent observer receives live PtySize (160x45) immediately after ServerHello.
    let mut obs = UnixStream::connect(&socket).unwrap();
    obs.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    obs.write_all(&encode_control_frame(&Control::SilentObserve {
        client_id: String::from("obs-ptysize"),
        repaint: false,
    }))
    .unwrap();
    let mut obs_reader = FrameReader::new();
    let mut buf = [0u8; 4096];
    let mut obs_saw_size = false;
    for _ in 0..20 {
        let n = obs.read(&mut buf).unwrap_or(0);
        if n == 0 {
            break;
        }
        for frame in obs_reader.push(&buf[..n]) {
            if matches!(
                frame,
                Frame::Control(Control::PtySize {
                    cols: 160,
                    rows: 45
                })
            ) {
                obs_saw_size = true;
            }
        }
        if obs_saw_size {
            break;
        }
    }
    assert!(obs_saw_size, "silent observer must receive live PtySize");

    // Phone joins as 0x0 Fit observer, claims owner, then enters Reflow.
    let mut phone = TestClient::connect(&socket, "web", 0, 0);
    phone.read_until(|f| {
        matches!(
            f,
            Frame::Control(Control::PtySize {
                cols: 160,
                rows: 45
            })
        )
    });
    phone.send(&encode_control_frame(&Control::OwnerClaim { token }));
    phone.read_until(|f| {
        matches!(
            f,
            Frame::Control(Control::Presence { participants })
                if participants.iter().any(|p| p.name == "web" && p.control)
        )
    });

    // Resize before SetSizeMode(active: true) overrides min_winsize upward (200x60).
    phone.send(&encode_control_frame(&Control::Resize {
        cols: 200,
        rows: 60,
    }));
    phone.send(&encode_control_frame(&Control::SetSizeMode {
        active: true,
    }));
    desktop.read_until(|f| {
        matches!(
            f,
            Frame::Control(Control::PtySize {
                cols: 200,
                rows: 60
            })
        )
    });

    // Narrower active resize (50x30) also applies immediately.
    phone.send(&encode_control_frame(&Control::Resize {
        cols: 50,
        rows: 30,
    }));
    desktop.read_until(|f| matches!(f, Frame::Control(Control::PtySize { cols: 50, rows: 30 })));

    // Desktop types: phone is displaced back to 0x0 Fit, desktop restores 160x45,
    // and desktop's typed bytes reach the PTY and echo back.
    desktop.send(&encode_bytes_frame(b"back\n"));
    let frames = desktop.read_until(|f| {
        matches!(
            f,
            Frame::Control(Control::PtySize {
                cols: 160,
                rows: 45
            })
        )
    });
    if !frames
        .iter()
        .any(|f| matches!(f, Frame::Bytes(b) if b.windows(4).any(|w| w == b"back")))
    {
        desktop.read_until(|f| matches!(f, Frame::Bytes(b) if b.windows(4).any(|w| w == b"back")));
    }
    let frames =
        phone.read_until(|f| matches!(f, Frame::Control(Control::SetSizeMode { active: false })));
    if !frames.iter().any(|f| {
        matches!(
            f,
            Frame::Control(Control::PtySize {
                cols: 160,
                rows: 45
            })
        )
    }) {
        phone.read_until(|f| {
            matches!(
                f,
                Frame::Control(Control::PtySize {
                    cols: 160,
                    rows: 45
                })
            )
        });
    }

    // Desktop detaches -> phone enters Reflow (180x62), then unpresses to Fit
    // and keeps 180x62 with a confirming PtySize.
    desktop.send(&encode_control_frame(&Control::Detach));
    drop(desktop);
    phone.read_until(|f| {
        matches!(f, Frame::Control(Control::Presence { participants }) if participants.len() == 1)
    });
    phone.send(&encode_control_frame(&Control::SetSizeMode {
        active: true,
    }));
    phone.send(&encode_control_frame(&Control::Resize {
        cols: 180,
        rows: 62,
    }));
    phone.read_until(|f| {
        matches!(
            f,
            Frame::Control(Control::PtySize {
                cols: 180,
                rows: 62
            })
        )
    });
    phone.send(&encode_control_frame(&Control::Resize { cols: 0, rows: 0 }));
    phone.send(&encode_control_frame(&Control::SetSizeMode {
        active: false,
    }));
    phone.read_until(|f| {
        matches!(
            f,
            Frame::Control(Control::PtySize {
                cols: 180,
                rows: 62
            })
        )
    });

    drop(obs);
    drop(phone);
    drop(server);
}

/// Ephemeral host stops when its last local window closes abruptly, survives
/// explicit `Detach` and deliberate `Kick` (`SessionDetach`), ignores non-owner
/// `Kill`, and stops cleanly on `OwnerClaim` + `Kill`.
#[test]
fn ephemeral_host_exits_when_local_window_closes_but_survives_explicit_detach() {
    let dir = tempfile::tempdir().unwrap();

    // Case 1: abrupt local disconnect ends an ephemeral host.
    let sock1 = dir.path().join("ephem-close.mux.sock");
    let sock1_clone = sock1.clone();
    let handle1 = std::thread::spawn(move || {
        serve_with_options(
            &sock1_clone,
            None,
            &[
                String::from("/bin/sh"),
                String::from("-c"),
                String::from("sleep 30"),
            ],
            true,
        )
    });
    wait_alive(&sock1);
    let mut local1 = TestClient::connect(&sock1, "local", 80, 24);
    local1.read_until(|f| matches!(f, Frame::Control(Control::Presence { participants }) if participants.len() == 1));
    drop(local1);
    let deadline = Instant::now() + Duration::from_secs(5);
    while crate::session::is_alive(&sock1) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(!crate::session::is_alive(&sock1));
    let _ = handle1.join();

    // Case 2: Detach & Kick keep it alive; non-owner Kill ignored; owner Kill ends it.
    let sock2 = dir.path().join("ephem-detach.mux.sock");
    let sock2_clone = sock2.clone();
    let handle2 = std::thread::spawn(move || {
        serve_with_options(
            &sock2_clone,
            None,
            &[
                String::from("/bin/sh"),
                String::from("-c"),
                String::from("sleep 30"),
            ],
            true,
        )
    });
    wait_alive(&sock2);
    let mut local2 = TestClient::connect(&sock2, "local", 80, 24);
    local2.read_until(|f| matches!(f, Frame::Control(Control::Presence { participants }) if participants.len() == 1));
    let owner_token = wait_owner_token(&sock2).expect("owner token sidecar");
    local2.send(&encode_control_frame(&Control::Detach));
    drop(local2);
    std::thread::sleep(Duration::from_millis(200));
    assert!(crate::session::is_alive(&sock2));

    let mut guest = TestClient::connect(&sock2, "guest", 0, 0);
    guest.send(&encode_control_frame(&Control::Kill));
    std::thread::sleep(Duration::from_millis(200));
    assert!(crate::session::is_alive(&sock2));

    let mut local3 = TestClient::connect(&sock2, "local3", 80, 24);
    let pres = local3.read_until(|f| {
        matches!(
            f,
            Frame::Control(Control::Presence { participants })
                if participants.iter().any(|p| p.name == "local3")
        )
    });
    let local3_id = roster(&pres)
        .unwrap()
        .iter()
        .find(|p| p.name == "local3")
        .unwrap()
        .id;
    local3.send(&encode_control_frame(&Control::Kick { id: local3_id }));
    drop(local3);
    std::thread::sleep(Duration::from_millis(200));
    assert!(crate::session::is_alive(&sock2));

    guest.send(&encode_control_frame(&Control::OwnerClaim {
        token: owner_token,
    }));
    guest.send(&encode_control_frame(&Control::Kill));
    let deadline2 = Instant::now() + Duration::from_secs(5);
    while crate::session::is_alive(&sock2) && Instant::now() < deadline2 {
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(!crate::session::is_alive(&sock2));
    drop(guest);
    let _ = handle2.join();
}

/// #1044: read-only participants learn their role via `SelfRole`, receive
/// `InputRejected` on actionable keystrokes (not passive mouse-motion/focus
/// noise), can request write control via `RequestWrite` -> inner croft
/// `WriteRequested` -> `DenyWrite`/`Grant`, and get `SelfRole { control: true }`
/// once granted.
#[test]
fn readonly_participant_receives_role_input_feedback_and_can_request_control() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("ro.mux.sock");
    let token = "ro-test-token";
    let sock_srv = socket.clone();
    let server = std::thread::spawn(move || {
        serve_with_token(&sock_srv, None, &[String::from("/bin/cat")], token)
    });
    wait_alive(&socket);

    let mut inner = InnerChannel::connect(&socket, token).expect("inner channel connects");

    // First participant gets write control (`SelfRole { control: true }`).
    let mut owner = TestClient::connect(&socket, "owner", 80, 24);
    let owner_frames = owner.read_until(|f| matches!(f, Frame::Control(Control::Presence { .. })));
    assert!(
        owner_frames
            .iter()
            .any(|f| matches!(f, Frame::Control(Control::SelfRole { control: true, .. }))),
        "first participant must receive SelfRole(control=true): {owner_frames:?}"
    );

    // Second participant joins read-only (`SelfRole { control: false }`).
    let mut guest = TestClient::connect(&socket, "browser", 80, 24);
    let guest_frames = guest.read_until(|f| {
        matches!(f, Frame::Control(Control::Presence { participants }) if participants.len() == 2)
    });
    let guest_id = guest_frames
        .iter()
        .find_map(|f| match f {
            Frame::Control(Control::SelfRole { id, control: false }) => Some(*id),
            _ => None,
        })
        .expect("second participant must receive SelfRole(control=false)");

    // Passive focus/motion noise is not actionable; actionable keys trigger InputRejected.
    assert!(!is_actionable_input(b"\x1b[I"));
    assert!(!is_actionable_input(b"\x1b[O"));
    assert!(!is_actionable_input(b"\x1b[<35;10;10M"));
    assert!(!is_actionable_input(b"\x1b[<0;10;10m"));
    assert!(is_actionable_input(b"a"));
    assert!(is_actionable_input(b"\x10")); // Ctrl+P
    assert!(is_actionable_input(b"\x1b[<0;10;10M")); // left click press

    guest.send(&encode_bytes_frame(b"blocked"));
    let rej_frames = guest.read_until(|f| matches!(f, Frame::Control(Control::InputRejected)));
    assert!(
        rej_frames
            .iter()
            .any(|f| matches!(f, Frame::Control(Control::InputRejected))),
        "read-only keystroke must produce InputRejected: {rej_frames:?}"
    );

    // Guest requests control -> host notifies inner croft and acks guest as pending.
    guest.send(&encode_control_frame(&Control::RequestWrite));
    let pending_frames = guest.read_until(|f| matches!(f, Frame::Control(Control::RequestPending)));
    assert!(
        pending_frames
            .iter()
            .any(|f| matches!(f, Frame::Control(Control::RequestPending))),
        "guest must receive ControlRequestPending: {pending_frames:?}"
    );

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut got_req = Vec::new();
    while Instant::now() < deadline && got_req.is_empty() {
        let _ = inner.drain_typing();
        got_req.extend(inner.next_control_request());
        if got_req.is_empty() {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    assert_eq!(got_req, vec![(guest_id, String::from("browser"))]);

    // Holder denies -> guest receives ControlDenied.
    assert!(inner.deny_control(guest_id));
    let denied_frames = guest.read_until(|f| matches!(f, Frame::Control(Control::RequestDenied)));
    assert!(
        denied_frames
            .iter()
            .any(|f| matches!(f, Frame::Control(Control::RequestDenied))),
        "denied guest must receive ControlDenied: {denied_frames:?}"
    );

    // Holder grants -> guest receives SelfRole { control: true }.
    assert!(inner.set_control(guest_id, true));
    let grant_frames = guest.read_until(|f| {
        matches!(
            f,
            Frame::Control(Control::SelfRole {
                id,
                control: true
            }) if *id == guest_id
        )
    });
    assert!(
        grant_frames.iter().any(|f| matches!(
            f,
            Frame::Control(Control::SelfRole {
                id,
                control: true
            }) if *id == guest_id
        )),
        "granted guest must receive SelfRole(control=true): {grant_frames:?}"
    );

    // Clean exit.
    owner.send(&encode_bytes_frame(&[0x04]));
    owner.read_until(|f| matches!(f, Frame::Control(Control::Exit { .. })));
    let _ = server.join();
}

/// #1044: a read-only participant's `RequestWrite` sent before the inner
/// channel finishes authenticating must be replayed once `Control::Inner`
/// registers, and cleared once denied or granted so later channels do not
/// receive a stale request.
#[test]
fn pending_control_request_replays_to_late_inner_channel_and_clears_after_resolution() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("ro-late.mux.sock");
    let token = "ro-late-token";
    let sock_srv = socket.clone();
    let server = std::thread::spawn(move || {
        serve_with_token(&sock_srv, None, &[String::from("/bin/cat")], token)
    });
    wait_alive(&socket);

    let mut owner = TestClient::connect(&socket, "owner", 80, 24);
    owner.read_until(|f| matches!(f, Frame::Control(Control::Presence { .. })));

    let mut guest = TestClient::connect(&socket, "browser", 80, 24);
    let guest_frames = guest.read_until(|f| {
        matches!(f, Frame::Control(Control::Presence { participants }) if participants.len() == 2)
    });
    let guest_id = guest_frames
        .iter()
        .find_map(|f| match f {
            Frame::Control(Control::SelfRole { id, control: false }) => Some(*id),
            _ => None,
        })
        .expect("guest receives SelfRole(control=false)");

    // Guest requests control before any inner channel has connected.
    guest.send(&encode_control_frame(&Control::RequestWrite));
    guest.read_until(|f| matches!(f, Frame::Control(Control::RequestPending)));

    // An inner channel connecting afterward receives the pending request.
    let mut inner = InnerChannel::connect(&socket, token).expect("late inner channel connects");
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut got_req = Vec::new();
    while Instant::now() < deadline && got_req.is_empty() {
        let _ = inner.drain_typing();
        got_req.extend(inner.next_control_request());
        if got_req.is_empty() {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    assert_eq!(got_req, vec![(guest_id, String::from("browser"))]);

    // Denying clears the pending request so a subsequent inner channel sees nothing.
    assert!(inner.deny_control(guest_id));
    guest.read_until(|f| matches!(f, Frame::Control(Control::RequestDenied)));

    let mut inner2 = InnerChannel::connect(&socket, token).expect("second inner channel connects");
    // Synchronize on `inner2` having registered by sending typing from `owner`.
    owner.send(&encode_bytes_frame(b"hi\n"));
    let deadline2 = Instant::now() + Duration::from_secs(3);
    let mut saw_typing = false;
    while Instant::now() < deadline2 && !saw_typing {
        if !inner2.drain_typing().is_empty() {
            saw_typing = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(saw_typing, "second inner channel should receive typing");
    assert_eq!(inner2.next_control_request(), None);

    owner.send(&encode_bytes_frame(&[0x04]));
    owner.read_until(|f| matches!(f, Frame::Control(Control::Exit { .. })));
    let _ = server.join();
}

/// #1044: read-only clients catch `Cmd+K A` and `Ctrl+K A` as `RequestWrite`
/// (and `Ctrl+K Shift+Q` as `Detach`), while control holders keep `Cmd+K A`
/// and `Ctrl+K` untouched; the terminal overlay saves/restores the cursor and
/// fits narrow terminals cleanly.
#[test]
fn readonly_chords_and_overlay_behave_per_role() {
    let mut chord = DetachChord::default();
    // Control holder: `Cmd+K A` and `Ctrl+K A` pass straight to inner croft.
    let (out, action) = chord.feed_with_role(b"\x1b[107;9ua", false);
    assert_eq!(action, ChordAction::None);
    assert_eq!(out, b"\x1b[107;9ua");
    let (out, action) = chord.feed_with_role(b"\x0ba", false);
    assert_eq!(action, ChordAction::None);
    assert_eq!(out, b"\x0ba");

    // Read-only participant: `Cmd+K A` and `Ctrl+K A` request control; `Ctrl+K Shift+Q` detaches.
    let (out, action) = chord.feed_with_role(b"\x1b[107;9ua", true);
    assert_eq!(action, ChordAction::RequestControl);
    assert!(out.is_empty());

    let (out, action) = chord.feed_with_role(b"\x0ba", true);
    assert_eq!(action, ChordAction::RequestControl);
    assert!(out.is_empty());

    let (out, action) = chord.feed_with_role(b"\x0bQ", true);
    assert_eq!(action, ChordAction::Detach);
    assert!(out.is_empty());

    // Terminal overlay preserves cursor (ESC 7 / ESC 8) and fits narrow cols.
    assert!(read_only_overlay_seq(80, ReadOnlyOverlay::Hidden).is_empty());
    let seq = String::from_utf8(read_only_overlay_seq(100, ReadOnlyOverlay::ReadOnly)).unwrap();
    assert!(seq.starts_with("\x1b7\x1b[1;"));
    assert!(seq.contains("View only"));
    assert!(seq.ends_with("\x1b[0m\x1b8"));
    let narrow = String::from_utf8(read_only_overlay_seq(12, ReadOnlyOverlay::Rejected)).unwrap();
    assert!(narrow.starts_with("\x1b7\x1b[1;1H"));
    assert!(narrow.ends_with("\x1b[0m\x1b8"));
}

#[test]
fn observer_banner_never_interrupts_a_split_glyph_or_control_sequence() {
    let samples = [
        "🐚",
        "é",
        "東",
        "\x1b(B",
        "\x1b[38;5;11m",
        "\x1b]2;name\x07",
        "\x1b]8;;link\x1b\\",
        "\x1b_Ga=t;payload\x1b\\",
        "\x1bPqimage\x1b\\",
        "\x1bPqdata\x07more\x1b\\",
        "\x1bP\x1b\\",
        "\x1bPtm_other\x1b\\",
        // tmux DCS passthrough doubles ESC within the iTerm2 and Kitty payloads.
        "\x1bPtmux;\x1b\x1b]1337;File=inline=1:DATA\x07\x1b\\",
        "\x1bPtmux;\x1b\x1b_Ga=t;payload\x1b\x1b\\\x1b\\",
    ];
    let prefix = b"\x1b[1;2Hrepaint\x1b[0m";
    let banner = read_only_overlay_seq(80, ReadOnlyOverlay::ReadOnly);

    for sample in samples {
        let mut out = Vec::new();
        let mut screen = ScreenWriter::new(true);
        screen.write(&mut out, prefix).unwrap();
        for byte in sample.bytes() {
            screen.write(&mut out, &[byte]).unwrap();
            screen
                .flush_with_overlay(&mut out, 80, ReadOnlyOverlay::ReadOnly)
                .unwrap();
        }
        assert_eq!(
            out,
            [prefix.as_slice(), sample.as_bytes(), &banner].concat(),
            "byte-by-byte {sample:?}"
        );

        // Also test every two-chunk split (catches fast-path skips over ESC P tmux;).
        let raw = sample.as_bytes();
        for split in 1..raw.len() {
            let mut out = Vec::new();
            let mut screen = ScreenWriter::new(true);
            screen.write(&mut out, prefix).unwrap();
            screen.write(&mut out, &raw[..split]).unwrap();
            screen
                .flush_with_overlay(&mut out, 80, ReadOnlyOverlay::ReadOnly)
                .unwrap();
            screen.write(&mut out, &raw[split..]).unwrap();
            screen
                .flush_with_overlay(&mut out, 80, ReadOnlyOverlay::ReadOnly)
                .unwrap();
            assert_eq!(
                out,
                [prefix.as_slice(), raw, &banner].concat(),
                "split={split} sample={sample:?}"
            );
        }
    }
}

/// `poll_accept_ready` wakes for incoming connections without setting
/// `O_NONBLOCK` on the listener, exits promptly once the wake pipe closes,
/// and the image-replacement watcher exits promptly on shutdown instead of
/// leaking a 30 s sleeping thread per host.
#[test]
fn accept_poll_and_image_watcher_exit_cleanly_on_shutdown() {
    use std::os::fd::AsRawFd;

    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("wake.mux.sock");
    let listener = crate::session::bind_socket_0600(&socket).unwrap();
    let flags_before = unsafe { libc::fcntl(listener.as_raw_fd(), libc::F_GETFL) };
    assert!(flags_before >= 0);

    let (wake_r, wake_w) = std::io::pipe().unwrap();
    let accepted = Arc::new(AtomicBool::new(false));
    let accepted_bg = Arc::clone(&accepted);
    let accept_thread = std::thread::spawn(move || {
        while poll_accept_ready(listener.as_raw_fd(), wake_r.as_raw_fd()) {
            let (_stream, _) = listener.accept().unwrap();
            accepted_bg.store(true, Ordering::SeqCst);
        }
        unsafe { libc::fcntl(listener.as_raw_fd(), libc::F_GETFL) }
    });

    let client = UnixStream::connect(&socket).unwrap();
    crate::test_budget::await_spawned(
        Duration::from_millis(500),
        "poll_accept_ready to accept a client",
        || accepted.load(Ordering::SeqCst),
    );
    drop(client);

    let started = Instant::now();
    drop(wake_w);
    let flags_after = accept_thread.join().unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "accept thread should exit promptly on wake-pipe close"
    );
    assert_eq!(
        flags_after, flags_before,
        "poll_accept_ready must preserve listener file status flags for exec handoff"
    );

    let shutdown = ShutdownSignal::new();
    let watcher =
        spawn_marker_only_watcher(socket, shutdown.clone()).expect("marker watcher should spawn");
    let started = Instant::now();
    shutdown.trigger();
    watcher.join().unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "image watcher should wake immediately on shutdown instead of sleeping 30s"
    );
}

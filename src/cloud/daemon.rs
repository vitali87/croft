//! Background connector daemon (`croft daemon`): watches local live croft
//! sessions under `~/.cache/croft/sessions/`, maintains silent headless screen
//! mirrors, keeps one outbound WebSocket tunnel open to the cloud relay, and
//! multiplexes E2E-encrypted interactive streams + hover snapshots.

use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use base64::Engine as _;
use serde::{Deserialize, Serialize};

use crate::cloud::config::{CloudConfig, daemon_lock_path, load};
use crate::cloud::crypto::{
    INNER_BYTES, INNER_CONTROL, StreamCipher, encrypt_metadata, encrypt_snapshot, verify_quit_mac,
};
use crate::cloud::mirror::SessionMirror;
use crate::cloud::ws_client::{self, WsWriter};
use crate::session::{is_alive, is_session_socket, read_meta, sessions_dir};
use crate::session_host::{
    Control, Frame, FrameReader, InstanceMeta, encode_bytes_frame, encode_control_frame,
    presence_path, read_instance_meta, read_owner_token, read_presence,
};
use crate::web::ws::Message;

/// Inbound control messages sent by the relay to this machine.
#[derive(Debug, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
enum RelayToMachine {
    OpenStream {
        stream_id: u32,
        instance_id: String,
        browser_pub: String,
    },
    CloseStream {
        stream_id: u32,
    },
    SnapshotReq {
        req_id: String,
        instance_id: String,
        browser_pub: String,
    },
    QuitInstance {
        req_id: String,
        instance_id: String,
        auth_mac: String,
    },
}

/// Outbound instance summary in `instances_sync` (metadata is E2E encrypted).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct SyncInstance {
    id: String,
    enc_meta: String,
}

#[derive(Debug, Serialize)]
#[serde(tag = "t", rename_all = "snake_case")]
enum MachineToRelay {
    MachineHello {
        machine_id: String,
        machine_name: String,
        os: &'static str,
        arch: &'static str,
        croft_version: &'static str,
        ed25519_pub: String,
        machine_attest: String,
    },
    InstancesSync {
        instances: Vec<SyncInstance>,
    },
    StreamReady {
        stream_id: u32,
        machine_pub: String,
        sig: String,
    },
    StreamClosed {
        stream_id: u32,
        reason: String,
    },
    SnapshotRes {
        req_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        machine_pub: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        sig: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        enc_payload: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
}

struct ActiveStream {
    cipher: Arc<Mutex<StreamCipher>>,
    unix_tx: Arc<Mutex<UnixStream>>,
    stop: Arc<AtomicBool>,
}

struct LiveInstance {
    socket: PathBuf,
    mirror: SessionMirror,
    last_meta_json: Vec<u8>,
}

struct DaemonState {
    cfg: CloudConfig,
    uvk: [u8; 32],
    ed25519_pkcs8: Vec<u8>,
    sessions_root: PathBuf,
    instances: Mutex<HashMap<String, LiveInstance>>,
    streams: Mutex<HashMap<u32, ActiveStream>>,
}

/// Try to acquire the single-instance daemon flock (non-blocking).
/// Returns `Ok(Some(file))` if acquired, `Ok(None)` if another daemon already holds it.
pub fn try_acquire_daemon_lock(path: &Path) -> Result<Option<std::fs::File>> {
    use std::os::unix::io::AsRawFd;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .with_context(|| format!("opening {}", path.display()))?;
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        Ok(Some(file))
    } else {
        let e = std::io::Error::last_os_error();
        if e.kind() == std::io::ErrorKind::WouldBlock {
            Ok(None)
        } else {
            Err(e).context("acquiring daemon lock")
        }
    }
}

/// Returns true if a `croft daemon` process currently holds the daemon lock.
pub fn is_daemon_running() -> bool {
    match try_acquire_daemon_lock(&daemon_lock_path()) {
        Ok(Some(_lock)) => false,
        Ok(None) => true,
        Err(_) => false,
    }
}

/// Spawn `croft daemon` detached in the background if logged in and not already running.
pub fn ensure_daemon_running() {
    if cfg!(test) {
        return;
    }
    let Ok(Some(_)) = load() else {
        return;
    };
    if is_daemon_running() {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("daemon")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(unix)]
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let _ = cmd.spawn();
}

/// Stop any running daemon cleanly by signaling the PID stored in `daemon.lock` (best-effort).
pub fn stop_daemon() {
    let path = daemon_lock_path();
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return;
    };
    if let Ok(pid) = raw.trim().parse::<libc::pid_t>()
        && pid > 0
    {
        unsafe {
            libc::kill(pid, libc::SIGTERM);
        }
    }
}

/// Foreground entry point for `croft daemon`.
pub fn run() -> Result<()> {
    let cfg = load()?.context("not logged in to croft cloud — run `croft login` first")?;
    let lock_path = daemon_lock_path();
    let Some(mut lock_file) = try_acquire_daemon_lock(&lock_path)? else {
        // Another daemon already owns this machine; exit cleanly.
        return Ok(());
    };
    let _ = lock_file.set_len(0);
    let _ = write!(lock_file, "{}\n", std::process::id());
    let _ = lock_file.flush();

    let uvk = cfg.vault_key()?;
    let ed25519_pkcs8 = cfg.ed25519_pkcs8()?;
    let state = Arc::new(DaemonState {
        cfg,
        uvk,
        ed25519_pkcs8,
        sessions_root: sessions_dir(),
        instances: Mutex::new(HashMap::new()),
        streams: Mutex::new(HashMap::new()),
    });

    run_reconnect_loop(state, &AtomicBool::new(false))
}

/// Run the daemon reconnect loop until `stop` is raised (exposed for integration tests).
#[allow(dead_code)]
pub(crate) fn run_with_config(
    cfg: CloudConfig,
    sessions_root: PathBuf,
    stop: Arc<AtomicBool>,
) -> Result<()> {
    let uvk = cfg.vault_key()?;
    let ed25519_pkcs8 = cfg.ed25519_pkcs8()?;
    let state = Arc::new(DaemonState {
        cfg,
        uvk,
        ed25519_pkcs8,
        sessions_root,
        instances: Mutex::new(HashMap::new()),
        streams: Mutex::new(HashMap::new()),
    });
    run_reconnect_loop(state, &stop)
}

fn run_reconnect_loop(state: Arc<DaemonState>, stop: &AtomicBool) -> Result<()> {
    let mut backoff = Duration::from_secs(1);
    while !stop.load(Ordering::SeqCst) {
        let ws_url = state.cfg.machine_ws_url()?;
        let auth = format!("Bearer {}", state.cfg.device_token);
        let headers = [
            ("Authorization", auth.as_str()),
            ("X-Croft-Machine-Id", state.cfg.machine_id.as_str()),
        ];
        match ws_client::connect(&ws_url, &headers) {
            Ok((writer, mut reader)) => {
                backoff = Duration::from_secs(1);
                let _ = run_connected_session(Arc::clone(&state), writer, &mut reader, stop);
                teardown_all_streams(&state);
            }
            Err(_) => {
                // Keep local mirrors refreshed even while offline so reconnect is instant.
                let _ = refresh_instances(&state);
            }
        }
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let sleep_until = Instant::now() + backoff;
        while Instant::now() < sleep_until && !stop.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(200));
        }
        backoff = (backoff * 2).min(Duration::from_secs(30));
    }
    teardown_all_streams(&state);
    Ok(())
}

fn run_connected_session(
    state: Arc<DaemonState>,
    writer: WsWriter,
    reader: &mut ws_client::WsReader,
    stop: &AtomicBool,
) -> Result<()> {
    // 1. Announce machine identity & attestation.
    let hello = MachineToRelay::MachineHello {
        machine_id: state.cfg.machine_id.clone(),
        machine_name: state.cfg.machine_name.clone(),
        os: std::env::consts::OS,
        arch: std::env::consts::ARCH,
        croft_version: env!("CARGO_PKG_VERSION"),
        ed25519_pub: state.cfg.ed25519_pub_b64.clone(),
        machine_attest: state.cfg.machine_attest_b64.clone(),
    };
    writer.send_text(&serde_json::to_string(&hello)?)?;

    // 2. Push initial instance list immediately.
    let initial = refresh_instances(&state);
    send_instances_sync(&state, &writer, &initial)?;

    // 3. Background watcher/heartbeat thread: polls ~/.cache/croft/sessions/ every 1s
    // and pushes `instances_sync` whenever the set or any metadata sidecar changes,
    // plus 25s WebSocket keepalive pings.
    let conn_stop = Arc::new(AtomicBool::new(false));
    let sync_handle = {
        let state = Arc::clone(&state);
        let writer = writer.clone();
        let conn_stop = Arc::clone(&conn_stop);
        std::thread::spawn(move || {
            let mut last_snapshot = initial;
            let mut last_ping = Instant::now();
            while !conn_stop.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_secs(1));
                if conn_stop.load(Ordering::SeqCst) {
                    break;
                }
                let current = refresh_instances(&state);
                if current != last_snapshot {
                    if send_instances_sync(&state, &writer, &current).is_err() {
                        break;
                    }
                    last_snapshot = current;
                }
                if last_ping.elapsed() >= Duration::from_secs(25) {
                    if writer.send_ping(b"hb").is_err() {
                        break;
                    }
                    last_ping = Instant::now();
                }
            }
        })
    };

    // 4. Main inbound message loop.
    let result = loop {
        if stop.load(Ordering::SeqCst) {
            writer.close();
            break Ok(());
        }
        match reader.next_message() {
            Ok(None) | Ok(Some(Message::Close)) => break Ok(()),
            Ok(Some(Message::Ping(p))) => {
                if let Err(e) = writer.send_pong(&p) {
                    break Err(e);
                }
            }
            Ok(Some(Message::Pong)) => {}
            Ok(Some(Message::Text(txt))) => {
                if let Ok(msg) = serde_json::from_str::<RelayToMachine>(&txt) {
                    handle_relay_control(&state, &writer, msg);
                }
            }
            Ok(Some(Message::Binary(wire))) => {
                handle_inbound_binary(&state, &wire);
            }
            Err(e) => break Err(e),
        }
    };

    conn_stop.store(true, Ordering::SeqCst);
    writer.close();
    let _ = sync_handle.join();
    result
}

/// Scan `sessions_root` for live `.mux.sock` sessions, start mirrors for new ones,
/// prune dead ones, and return `(instance_id -> raw metadata JSON)` for diffing.
fn refresh_instances(state: &DaemonState) -> BTreeMap<String, Vec<u8>> {
    let mut found: BTreeMap<String, (PathBuf, Vec<u8>)> = BTreeMap::new();
    if let Ok(entries) = std::fs::read_dir(&state.sessions_root) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            // Only mux sessions (not legacy dtach sockets).
            if !fname.ends_with(".mux.sock") || !is_session_socket(fname) {
                continue;
            }
            if !is_alive(&path) {
                continue;
            }
            let id = fname.trim_end_matches(".mux.sock").to_string();
            let meta = load_or_synthesize_meta(&path);
            let meta_json = serde_json::to_vec(&meta).unwrap_or_default();
            found.insert(id, (path, meta_json));
        }
    }

    let mut map = state.instances.lock().unwrap();
    // Prune gone instances (dropping their SessionMirror stops its thread).
    map.retain(|id, live| found.contains_key(id) && live.mirror.is_alive());
    for (id, (socket, meta_json)) in &found {
        if let Some(live) = map.get_mut(id) {
            live.last_meta_json = meta_json.clone();
        } else {
            let mirror = SessionMirror::spawn(socket.clone(), id.clone());
            map.insert(
                id.clone(),
                LiveInstance {
                    socket: socket.clone(),
                    mirror,
                    last_meta_json: meta_json.clone(),
                },
            );
        }
    }

    found
        .into_iter()
        .map(|(id, (_, meta_json))| (id, meta_json))
        .collect()
}

fn load_or_synthesize_meta(socket: &Path) -> InstanceMeta {
    let mut meta = if let Some(m) = read_instance_meta(socket) {
        m
    } else {
        let fallback = read_meta(socket);
        let workspace = fallback
            .as_ref()
            .map(|m| m.workspace.display().to_string())
            .unwrap_or_else(|| String::from("(workspace)"));
        let name = fallback
            .as_ref()
            .and_then(|m| m.workspace.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or("croft")
            .to_string();
        let updated_unix = fallback.map(|m| m.created_unix).unwrap_or(0);
        InstanceMeta {
            workspace,
            name,
            branch: None,
            active_file: None,
            terminal_count: 0,
            agents: Vec::new(),
            pending_approvals: 0,
            cols: 120,
            rows: 36,
            updated_unix,
            local_attached: false,
            persistent: false,
        }
    };
    let fname = socket
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    // Workspace-keyed `<16hex>.mux.sock` sessions come from `croft attach`
    // (persistent); per-window `<16hex>-<8hex>.mux.sock` come from plain `croft`.
    meta.persistent = !fname.contains('-');
    // Overlay live local-window attachment from the host's presence sidecar so
    // `local` vs `detached` updates within 1s even when the inner croft is idle.
    meta.local_attached = read_presence(&presence_path(socket))
        .unwrap_or_default()
        .iter()
        .any(|p| p.name != "web" && p.name != "browser" && p.cols > 0 && p.rows > 0);
    meta
}

fn send_instances_sync(
    state: &DaemonState,
    writer: &WsWriter,
    snapshot: &BTreeMap<String, Vec<u8>>,
) -> Result<()> {
    let mut instances = Vec::with_capacity(snapshot.len());
    for (id, meta_json) in snapshot {
        let ct = encrypt_metadata(&state.uvk, id, meta_json)?;
        instances.push(SyncInstance {
            id: id.clone(),
            enc_meta: base64::engine::general_purpose::STANDARD.encode(ct),
        });
    }
    let msg = MachineToRelay::InstancesSync { instances };
    writer.send_text(&serde_json::to_string(&msg)?)
}

fn handle_relay_control(state: &Arc<DaemonState>, writer: &WsWriter, msg: RelayToMachine) {
    match msg {
        RelayToMachine::SnapshotReq {
            req_id,
            instance_id,
            browser_pub,
        } => {
            let reply = build_snapshot_reply(state, &req_id, &instance_id, &browser_pub);
            if let Ok(json) = serde_json::to_string(&reply) {
                let _ = writer.send_text(&json);
            }
        }
        RelayToMachine::OpenStream {
            stream_id,
            instance_id,
            browser_pub,
        } => {
            open_stream(
                Arc::clone(state),
                writer.clone(),
                stream_id,
                &instance_id,
                &browser_pub,
            );
        }
        RelayToMachine::CloseStream { stream_id } => {
            close_stream(state, stream_id);
        }
        RelayToMachine::QuitInstance {
            req_id,
            instance_id,
            auth_mac,
        } => {
            handle_quit_instance(state, &req_id, &instance_id, &auth_mac);
        }
    }
}

fn handle_quit_instance(state: &DaemonState, req_id: &str, instance_id: &str, auth_mac_b64: &str) {
    let Ok(mac) = base64::engine::general_purpose::STANDARD.decode(auth_mac_b64) else {
        return;
    };
    if !verify_quit_mac(&state.uvk, &state.cfg.machine_id, instance_id, req_id, &mac) {
        return;
    }
    let socket = {
        let map = state.instances.lock().unwrap();
        map.get(instance_id).map(|live| live.socket.clone())
    };
    let Some(socket) = socket else {
        return;
    };
    let Some(owner_token) = read_owner_token(&socket) else {
        return;
    };
    let Ok(mut stream) = UnixStream::connect(&socket) else {
        return;
    };
    let hello = Control::Hello {
        name: String::from("web"),
        cols: 0,
        rows: 0,
        version: String::from(env!("CARGO_PKG_VERSION")),
        client_id: format!("cloud-quit-{req_id}"),
    };
    let _ = stream.write_all(&encode_control_frame(&hello));
    let _ = stream.write_all(&encode_control_frame(&Control::OwnerClaim {
        token: owner_token,
    }));
    let _ = stream.write_all(&encode_control_frame(&Control::Kill));
    let _ = stream.flush();
}

fn build_snapshot_reply(
    state: &DaemonState,
    req_id: &str,
    instance_id: &str,
    browser_pub_b64: &str,
) -> MachineToRelay {
    let err = |msg: String| MachineToRelay::SnapshotRes {
        req_id: req_id.to_string(),
        machine_pub: None,
        sig: None,
        enc_payload: None,
        error: Some(msg),
    };
    let Ok(browser_pub) = base64::engine::general_purpose::STANDARD.decode(browser_pub_b64) else {
        return err(String::from("invalid browser_pub base64"));
    };
    let snap = {
        let map = state.instances.lock().unwrap();
        let Some(live) = map.get(instance_id) else {
            return err(String::from("instance not found"));
        };
        live.mirror.snapshot()
    };
    let Ok(plain) = serde_json::to_vec(&snap) else {
        return err(String::from("snapshot encode failed"));
    };
    match encrypt_snapshot(req_id, &browser_pub, &state.ed25519_pkcs8, &plain) {
        Ok(enc) => MachineToRelay::SnapshotRes {
            req_id: req_id.to_string(),
            machine_pub: Some(
                base64::engine::general_purpose::STANDARD.encode(enc.machine_ephemeral_pub),
            ),
            sig: Some(base64::engine::general_purpose::STANDARD.encode(enc.signature)),
            enc_payload: Some(base64::engine::general_purpose::STANDARD.encode(enc.ciphertext)),
            error: None,
        },
        Err(e) => err(format!("{e}")),
    }
}

fn open_stream(
    state: Arc<DaemonState>,
    writer: WsWriter,
    stream_id: u32,
    instance_id: &str,
    browser_pub_b64: &str,
) {
    let fail = |reason: &str| {
        let msg = MachineToRelay::StreamClosed {
            stream_id,
            reason: reason.to_string(),
        };
        if let Ok(json) = serde_json::to_string(&msg) {
            let _ = writer.send_text(&json);
        }
    };
    let Ok(browser_pub) = base64::engine::general_purpose::STANDARD.decode(browser_pub_b64) else {
        fail("invalid browser_pub");
        return;
    };
    let (socket, init_cols, init_rows, redraw) = {
        let map = state.instances.lock().unwrap();
        let Some(live) = map.get(instance_id) else {
            fail("instance_not_found");
            return;
        };
        let (c, r, bytes) = live.mirror.redraw_bytes();
        (live.socket.clone(), c, r, bytes)
    };

    let Ok((cipher, handshake)) =
        StreamCipher::accept_as_machine(stream_id, &browser_pub, &state.ed25519_pkcs8)
    else {
        fail("handshake_failed");
        return;
    };

    let Ok(mut unix_rx) = UnixStream::connect(&socket) else {
        fail("session_unreachable");
        return;
    };
    let Ok(unix_tx) = unix_rx.try_clone() else {
        fail("socket_clone_failed");
        return;
    };
    let unix_tx = Arc::new(Mutex::new(unix_tx));

    // Attach to session_host as 0x0 Fit/Zoom observer first, then claim same-owner
    // write control using the mode-0600 owner sidecar so desktop never shrinks.
    {
        let mut tx = unix_tx.lock().unwrap();
        let hello = Control::Hello {
            name: String::from("web"),
            cols: 0,
            rows: 0,
            version: String::from(env!("CARGO_PKG_VERSION")),
            client_id: format!("cloud-stream-{stream_id}"),
        };
        if tx.write_all(&encode_control_frame(&hello)).is_err() {
            fail("session_hello_failed");
            return;
        }
        if let Some(owner_token) = read_owner_token(&socket) {
            let claim = Control::OwnerClaim { token: owner_token };
            let _ = tx.write_all(&encode_control_frame(&claim));
        }
    }

    let cipher = Arc::new(Mutex::new(cipher));
    let stop = Arc::new(AtomicBool::new(false));
    {
        let mut streams = state.streams.lock().unwrap();
        streams.insert(
            stream_id,
            ActiveStream {
                cipher: Arc::clone(&cipher),
                unix_tx: Arc::clone(&unix_tx),
                stop: Arc::clone(&stop),
            },
        );
    }

    // 1. Send `stream_ready` BEFORE any binary frames so the browser derives keys first.
    let ready = MachineToRelay::StreamReady {
        stream_id,
        machine_pub: base64::engine::general_purpose::STANDARD
            .encode(handshake.machine_ephemeral_pub),
        sig: base64::engine::general_purpose::STANDARD.encode(handshake.signature),
    };
    if let Ok(json) = serde_json::to_string(&ready)
        && writer.send_text(&json).is_err()
    {
        close_stream(&state, stream_id);
        return;
    }

    // 2. Spawn session_host -> browser E2E pump thread (starting with Frame 0 snapshot).
    std::thread::spawn(move || {
        // Tell the browser the session's current live grid dimensions for Fit/Zoom scaling.
        let size_ctrl = format!(r#"{{"t":"mirror_size","cols":{init_cols},"rows":{init_rows}}}"#);
        if let Ok(wire) = cipher
            .lock()
            .unwrap()
            .seal_m2b(INNER_CONTROL, size_ctrl.as_bytes())
        {
            let _ = writer.send_binary(&wire);
        }
        if !redraw.is_empty()
            && let Ok(wire) = cipher.lock().unwrap().seal_m2b(INNER_BYTES, &redraw)
        {
            let _ = writer.send_binary(&wire);
        }

        let _ = unix_rx.set_read_timeout(Some(Duration::from_millis(500)));
        let mut reader = FrameReader::new();
        let mut buf = vec![0u8; 64 * 1024];
        let mut reason = "session_ended";
        'pump: while !stop.load(Ordering::SeqCst) {
            match unix_rx.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    for frame in reader.push(&buf[..n]) {
                        let wire = match frame {
                            Frame::Bytes(bytes) => {
                                cipher.lock().unwrap().seal_m2b(INNER_BYTES, &bytes)
                            }
                            Frame::Control(ctrl) => {
                                let Ok(json) = serde_json::to_vec(&ctrl) else {
                                    continue;
                                };
                                cipher.lock().unwrap().seal_m2b(INNER_CONTROL, &json)
                            }
                        };
                        match wire {
                            Ok(w) if writer.send_binary(&w).is_ok() => {}
                            _ => {
                                reason = "relay_send_failed";
                                break 'pump;
                            }
                        }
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
        close_stream(&state, stream_id);
        let closed = MachineToRelay::StreamClosed {
            stream_id,
            reason: reason.to_string(),
        };
        if let Ok(json) = serde_json::to_string(&closed) {
            let _ = writer.send_text(&json);
        }
    });
}

fn handle_inbound_binary(state: &DaemonState, wire: &[u8]) {
    if wire.len() < 4 {
        return;
    }
    let stream_id = u32::from_be_bytes(wire[0..4].try_into().unwrap());
    let entry = {
        let streams = state.streams.lock().unwrap();
        streams
            .get(&stream_id)
            .map(|s| (Arc::clone(&s.cipher), Arc::clone(&s.unix_tx)))
    };
    let Some((cipher, unix_tx)) = entry else {
        return;
    };
    let Ok((kind, payload)) = cipher.lock().unwrap().open_b2m(wire) else {
        return;
    };
    match kind {
        INNER_BYTES => {
            let frame = encode_bytes_frame(&payload);
            let _ = unix_tx.lock().unwrap().write_all(&frame);
        }
        INNER_CONTROL => {
            let Ok(ctrl) = serde_json::from_slice::<Control>(&payload) else {
                return;
            };
            // Only forward safe client-originated control messages.
            if matches!(
                ctrl,
                Control::Resize { .. }
                    | Control::SetSizeMode { .. }
                    | Control::Claim
                    | Control::Detach
                    | Control::Kill
            ) {
                let closing = matches!(ctrl, Control::Detach | Control::Kill);
                let frame = encode_control_frame(&ctrl);
                let _ = unix_tx.lock().unwrap().write_all(&frame);
                if closing {
                    close_stream(state, stream_id);
                }
            }
        }
        _ => {}
    }
}

fn close_stream(state: &DaemonState, stream_id: u32) {
    let removed = state.streams.lock().unwrap().remove(&stream_id);
    if let Some(s) = removed {
        s.stop.store(true, Ordering::SeqCst);
        if let Ok(tx) = s.unix_tx.lock() {
            let _ = tx.shutdown(std::net::Shutdown::Both);
        }
    }
}

fn teardown_all_streams(state: &DaemonState) {
    let all: Vec<ActiveStream> = state
        .streams
        .lock()
        .unwrap()
        .drain()
        .map(|(_, v)| v)
        .collect();
    for s in all {
        s.stop.store(true, Ordering::SeqCst);
        if let Ok(tx) = s.unix_tx.lock() {
            let _ = tx.shutdown(std::net::Shutdown::Both);
        }
    }
}

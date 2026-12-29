//! The files behind local persistent sessions: the per-workspace socket
//! paths (mux, legacy dtach, collab relay, hook, pair records), the sidecar
//! that records when a session started, the liveness probe, and the
//! owner-only socket bind. The session host, the collab relay, the web view
//! and the agent hooks all share these, so this module stays below them;
//! the `croft attach` and `croft ls` commands that drive them live in
//! [`crate::session_cli`].

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::paths::dirs_cache_croft;

/// Directory holding one `<hash>.sock` dtach control socket per persistent
/// workspace, each with a `<hash>.json` sidecar recording which workspace it
/// belongs to. Same `$HOME/.cache/croft/sessions` path the remote wrapper uses.
pub fn sessions_dir() -> PathBuf {
    dirs_cache_croft().join("sessions")
}

/// Fixed-seed hash of the canonical workspace path, so a reattach finds the
/// same session (mirrors `remote::dtach_socket_path`; `DefaultHasher` uses
/// fixed SipHash keys, so the name is stable across croft processes).
fn socket_name(workspace: &Path) -> String {
    use std::hash::Hasher;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    hasher.write(workspace.to_string_lossy().as_bytes());
    format!("{:016x}", hasher.finish())
}

pub fn socket_path(workspace: &Path) -> PathBuf {
    sessions_dir().join(format!("{}.sock", socket_name(workspace)))
}

/// Socket for a mux (session-host) session. A distinct name from the legacy
/// dtach socket, so a client never speaks croft's frame protocol at a live
/// dtach server (which would feed the frames into the PTY as input).
pub fn mux_socket_path(workspace: &Path) -> PathBuf {
    sessions_dir().join(format!("{}.mux.sock", socket_name(workspace)))
}

/// Per-window mux socket (`<16hex>-<8hex>.mux.sock`) for auto-hosted plain
/// `croft` windows so opening multiple independent windows on the same folder
/// creates distinct sessions instead of sharing one PTY.
pub fn window_mux_socket_path(workspace: &Path) -> Result<PathBuf> {
    use ring::rand::{SecureRandom, SystemRandom};
    let mut nonce = [0u8; 4];
    SystemRandom::new()
        .fill(&mut nonce)
        .map_err(|_| anyhow::anyhow!("RNG failed generating window session id"))?;
    let suffix: String = nonce.iter().map(|b| format!("{b:02x}")).collect();
    Ok(sessions_dir().join(format!("{}-{suffix}.mux.sock", socket_name(workspace))))
}

/// Socket carrying Phase D collab ops between independent-viewport
/// participants (never PTY bytes), sibling to the mux socket with the same
/// keying (see docs/MULTIPLAYER.md).
pub fn collab_socket_path(workspace: &Path) -> PathBuf {
    sessions_dir().join(format!("{}.collab.sock", socket_name(workspace)))
}

/// Socket a running croft answers agent edit approvals on (#346): `croft
/// hook claude-code` connects here for the workspace enclosing its cwd.
/// Same keying as the other workspace sockets.
pub fn hook_socket_path(workspace: &Path) -> PathBuf {
    sessions_dir().join(format!("{}.hook.sock", socket_name(workspace)))
}

/// Whether a file in the sessions folder is a session's socket: a workspace
/// mux `<16hex>.mux.sock`, a per-window mux `<16hex>-<8hex>.mux.sock`, or a
/// legacy dtach `<16hex>.sock`, where `<16hex>` is a [`socket_name`]. An
/// allowlist, so the next socket that moves into the folder can't show up in
/// `croft ls` as a phantom session.
pub fn is_session_socket(file_name: &str) -> bool {
    let is_hex = |s: &str, len: usize| {
        s.len() == len && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    };
    if let Some(stem) = file_name.strip_suffix(".mux.sock") {
        if is_hex(stem, 16) {
            return true;
        }
        return stem
            .split_once('-')
            .is_some_and(|(h, w)| is_hex(h, 16) && is_hex(w, 8));
    }
    file_name
        .strip_suffix(".sock")
        .is_some_and(|hash| is_hex(hash, 16))
}

/// Short human-readable ID shown by `croft ls` and accepted by `croft attach --session`.
pub fn display_session_id(socket: &Path) -> String {
    let stem = socket
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .trim_end_matches(".mux.sock")
        .trim_end_matches(".sock")
        .to_string();
    if let Some((h, w)) = stem.split_once('-') {
        format!(
            "{}-{}",
            h.chars().take(4).collect::<String>(),
            w.chars().take(4).collect::<String>()
        )
    } else {
        stem.chars().take(8).collect::<String>()
    }
}

/// Whether `socket` is a per-window mux socket (`<16hex>-<8hex>.mux.sock`).
pub fn is_window_session_socket(socket: &Path) -> bool {
    socket
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.ends_with(".mux.sock") && n.contains('-'))
}

pub fn meta_path(socket: &Path) -> PathBuf {
    socket.with_extension("json")
}

/// Sidecar recording the resident navigator's activation for a workspace:
/// `croft pair` writes it and exits; a running croft notices it (or reads it
/// at startup) and seats the pilot in-process. Same keying as the other
/// workspace sidecars.
pub fn pair_record_path(workspace: &Path) -> PathBuf {
    // Pure path arithmetic: this runs while the app is built, before the
    // first frame. An older croft's record moves over on first read instead
    // (see [`read_pair_record`]).
    pair_record_dir().join(format!("{}.pair.json", socket_name(workspace)))
}

/// A record an older croft left in the cache's sessions folder moves over
/// once; the cache is what a cleaner deletes, the record is the user's own
/// choice of backend.
pub fn migrate_legacy_pair_record(path: &Path) {
    let Some(name) = path.file_name() else {
        return;
    };
    let legacy = sessions_dir().join(name);
    if legacy == path || path.exists() || !legacy.is_file() {
        return;
    }
    publish_legacy_pair_record(&legacy, path);
}

fn publish_legacy_pair_record(legacy: &Path, path: &Path) {
    // Another window may save a new record (including --off) after the
    // initial existence check. Publish without replacement on every volume.
    if let Ok(bytes) = std::fs::read(legacy)
        && crate::private_file::create_private_atomically(path, &bytes).is_ok()
    {
        let _ = std::fs::remove_file(legacy);
    }
}

#[test]
fn a_new_pair_record_wins_even_after_migration_started() {
    let dir = tempfile::tempdir().unwrap();
    let legacy = dir.path().join("old.json");
    let path = dir.path().join("state").join("pair.json");
    std::fs::write(&legacy, b"enabled").unwrap();
    publish_legacy_pair_record(&legacy, &path);
    assert_eq!(std::fs::read(&path).unwrap(), b"enabled");
    assert!(!legacy.exists());
    std::fs::write(&legacy, b"enabled").unwrap();
    crate::private_file::write_private_atomically(&path, b"disabled").unwrap();
    publish_legacy_pair_record(&legacy, &path);
    assert_eq!(std::fs::read(&path).unwrap(), b"disabled");
    assert_eq!(std::fs::read(&legacy).unwrap(), b"enabled");
}

/// Where the pair records live: `~/.local/state/croft/pair`, or the cache's
/// sessions folder under test (which redirects the cache, not the state dir).
fn pair_record_dir() -> PathBuf {
    if crate::in_test_harness() {
        sessions_dir()
    } else {
        crate::paths::state_dir().join("pair")
    }
}

/// Advisory lock guarding self-appointed navigator ownership for a workspace:
/// exactly one plain croft may host the pilot (and claim collab owner site 1)
/// per workspace. The lock is held for the App's lifetime and released by the
/// OS on exit, so a crashed host hands off to the next croft automatically.
pub fn pair_host_lock_path(workspace: &Path) -> PathBuf {
    sessions_dir().join(format!("{}.pair-host.lock", socket_name(workspace)))
}

/// Holds the workspace's pair-host lock until it drops.
#[derive(Debug)]
pub struct PairHostLock {
    _file: std::fs::File,
}

#[cfg(unix)]
impl Drop for PairHostLock {
    /// Unlock rather than only close the file. A child process that is just
    /// starting holds a copy of every open file until it runs its program,
    /// and closing ours leaves the lock with that copy, so this same window
    /// could be told that another one is hosting.
    fn drop(&mut self) {
        use std::os::unix::io::AsRawFd;
        unsafe { libc::flock(self._file.as_raw_fd(), libc::LOCK_UN) };
    }
}

/// Why the single-host lock could not be taken. The two are kept apart
/// because they call for opposite remedies: `Busy` means close the other
/// window, `Io` means there is no other window and the lock file itself
/// (its directory, its permissions, the fd table) needs fixing. Folding them
/// together reported a missing config directory as contention (#337).
#[derive(Debug)]
pub enum PairHostLockError {
    /// Another croft holds the lock.
    Busy,
    /// The lock file could not be created or opened.
    Io(std::io::Error),
}

/// Try to claim the single-host lock at `path` without blocking. `Ok` means
/// this croft may self-appoint owner; `Busy` means another croft already holds
/// it and this one must not host (else two owners would both claim site 1 and
/// corrupt the shared buffer); `Io` means the lock could not be opened at all.
pub fn try_acquire_pair_host_lock(path: &Path) -> Result<PairHostLock, PairHostLockError> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .map_err(PairHostLockError::Io)?;
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        // flock is per open-file-description, so two independent opens contend
        // even within one process — the mutual exclusion we want across croft
        // instances. LOCK_NB: fail fast instead of blocking the tick.
        // errno is read in the same breath as the call: anything run in
        // between could overwrite it and turn a Busy into a spurious Io.
        // EINTR carries no information for the user (nothing at the path
        // to fix), so it is retried like every other syscall site here.
        let e = loop {
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            let e = std::io::Error::last_os_error();
            if rc == 0 {
                return Ok(PairHostLock { _file: file });
            }
            if e.kind() != std::io::ErrorKind::Interrupted {
                break e;
            }
        };
        // EWOULDBLOCK is contention; anything else (ENOLCK, EROFS) is the
        // environment, not another window.
        Err(if e.kind() == std::io::ErrorKind::WouldBlock {
            PairHostLockError::Busy
        } else {
            PairHostLockError::Io(e)
        })
    }
    #[cfg(not(unix))]
    Ok(PairHostLock { _file: file })
}

/// What `croft pair` records for the workspace's resident navigator.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PairRecord {
    /// Model handed to the claude CLI (None = its default).
    pub model: Option<String>,
    /// The caret name the navigator sits under.
    pub name: String,
    /// False = explicitly deactivated (`croft pair --off` / palette toggle).
    pub enabled: bool,
    /// Vestigial: older records may carry a start task, but resident seating
    /// never replays it (a persisted task would re-fire on every launch, and
    /// an @file task would freeze the UI thread on seat). Instructions come
    /// from Cmd+K Q; the --repl driver still takes a one-shot task directly.
    #[serde(default)]
    pub task: Option<String>,
    /// Which backend seats the pilot: None or "claude" = the claude CLI;
    /// "local" (older: "ollama") = a local endpoint (absent on 0.1.635
    /// records, which are all claude).
    #[serde(default)]
    pub provider: Option<String>,
    /// The local endpoint, e.g. http://localhost:11434. Never a token — auth
    /// for keyed gateways stays in the environment (ANTHROPIC_AUTH_TOKEN).
    #[serde(default)]
    pub base_url: Option<String>,
    /// The local model's context window in tokens (what the server was
    /// started with, e.g. 131072). The navigator trims its history to stay
    /// inside it and refuses a single turn that cannot fit.
    #[serde(default)]
    pub context: Option<usize>,
    /// Wire and reply-cap settings for a local endpoint (never a token).
    #[serde(default, flatten)]
    pub tuning: PairTuning,
}

/// What `CROFT_PAIR_API` and `CROFT_PAIR_MAX_TOKENS` used to carry, kept with
/// the workspace's record instead of the shell. The environment still wins
/// when set, for a one-off override.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PairTuning {
    /// "openai" or "anthropic" pins the wire; absent = probe.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api: Option<String>,
    /// Reply cap in tokens (`max_tokens`), for reasoning models.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,
    /// The reasoning effort ("low", "high", ...), sent as `reasoning_effort`
    /// on the OpenAI wire and as `output_config.effort` on the Anthropic wire;
    /// absent = the model's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
    /// Total seconds one turn may take (default 600).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u64>,
    /// Sampler settings, sent only when set: each wire receives just the
    /// fields it supports (see `pair::local::request`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f64>,
    /// Non-standard on the OpenAI wire: sent there only when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_k: Option<u32>,
    /// Best effort, not a determinism guarantee; OpenAI wire only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<u64>,
    /// OpenAI wire only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presence_penalty: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frequency_penalty: Option<f64>,
}

pub fn write_pair_record(path: &Path, record: &PairRecord) -> Result<()> {
    let mut v = serde_json::to_value(record).context("serializing pair record")?;
    // Every write is observable: the App re-arms a downed navigator when
    // the record CHANGES, and an enabled→enabled rewrite (`croft pair`
    // after a failed seat) would otherwise be byte-identical — and mtime
    // alone misses a same-grain rewrite on coarse-timestamp filesystems.
    // The read path ignores the stamp (serde skips unknown fields).
    v["written_at_nanos"] = serde_json::Value::from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0),
    );
    // The clock alone cannot guarantee distinct bytes (SystemTime can
    // repeat for rapid writes under coarse granularity): pid + a
    // process-local counter differs on every call, in every process.
    static WRITE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    v["write_nonce"] = serde_json::Value::from(
        (u64::from(std::process::id()) << 32)
            | (WRITE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed) & 0xffff_ffff),
    );
    crate::private_file::write_private_atomically(path, v.to_string().as_bytes())
}

pub fn read_pair_record(path: &Path) -> Option<PairRecord> {
    let json = match std::fs::read_to_string(path) {
        Ok(json) => json,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            migrate_legacy_pair_record(path);
            std::fs::read_to_string(path).ok()?
        }
        Err(_) => return None,
    };
    serde_json::from_str(&json).ok()
}

/// Sidecar recorded next to a socket: the socket name is only a hash, so `ls`
/// reads this to show the real workspace path and the session's age.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionMeta {
    pub workspace: PathBuf,
    pub created_unix: u64,
}

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn write_meta(socket: &Path, meta: &SessionMeta) -> Result<()> {
    let json = serde_json::to_string(meta).context("serializing session meta")?;
    let path = meta_path(socket);
    std::fs::write(&path, json).with_context(|| format!("writing {}", path.display()))
}

pub fn read_meta(socket: &Path) -> Option<SessionMeta> {
    let json = std::fs::read_to_string(meta_path(socket)).ok()?;
    serde_json::from_str(&json).ok()
}

/// Remove a socket's meta sidecar (best effort). Called by the session host on
/// clean exit so a later server for the same workspace starts a fresh uptime.
pub fn remove_meta(socket: &Path) {
    let _ = std::fs::remove_file(meta_path(socket));
}

/// Record the workspace sidecar for a session socket, keeping the original
/// creation time across reattaches so `ls` uptime reflects the session's
/// real start. Used by the session host when it takes ownership of a socket.
pub fn write_meta_preserving_created(socket: &Path, workspace: &Path) -> Result<()> {
    let created_unix = read_meta(socket)
        .map(|m| m.created_unix)
        .unwrap_or_else(now_unix);
    write_meta(
        socket,
        &SessionMeta {
            workspace: workspace.to_path_buf(),
            created_unix,
        },
    )
}

/// A dtach server holds an open listening socket; a crashed server leaves a
/// stale socket file behind (unix sockets aren't auto-unlinked), so existence
/// isn't liveness — probe by connecting.
// ponytail: the connect registers as a fleeting client attach, costing the
// detached croft one WINCH repaint; fine for a handful of sessions, swap for an
// lsof/peer check if the session count ever grows large.
#[cfg(unix)]
pub fn is_alive(socket: &Path) -> bool {
    match std::os::unix::net::UnixStream::connect(socket) {
        Ok(_) => true,
        // "Nothing is listening" and "the probe itself could not run" are
        // different answers (#30): a box out of file descriptors must not
        // read as a dead session — a false "dead" sends ensure_relay /
        // attach_or_create down the spawn path against a live server.
        // Resource exhaustion reports alive (the conservative side: worst
        // case the caller attaches and gets a clean connect error), every
        // true refusal reports dead.
        Err(e) => matches!(
            e.raw_os_error(),
            Some(libc::EMFILE) | Some(libc::ENFILE) | Some(libc::EAGAIN) | Some(libc::ENOMEM)
        ),
    }
}

#[cfg(not(unix))]
pub fn is_alive(_socket: &Path) -> bool {
    false
}

/// Bind a unix listener at `socket`, owner-only (0600) with no window in
/// which anyone else could connect. Possession of the account is the trust
/// boundary for every croft socket (the session mux, the collab relay):
/// another user must never be able to connect. Shared by both binders so the
/// permission discipline lives in exactly one place.
pub fn bind_socket_0600(socket: &Path) -> std::io::Result<std::os::unix::net::UnixListener> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
    use std::os::unix::io::AsRawFd;
    // Creation is serialized per target through an owner-only lock file held
    // across the liveness probe, the stale-file removal, the bind and the
    // publication. Without it, two attach-or-create racers could both probe
    // "nobody alive", both publish, and the later publisher replaced the
    // earlier one's directory entry - a live but pathless listener, i.e. a
    // stranded session host invisible to every future client. The loser now
    // finds the winner alive under the lock and is told to attach instead
    // (`AddrInUse`). The flock releases on drop (or on crash, by the OS).
    // The socket's folder, owner-only, on a machine that has never had one
    // (#1368): without it the lock file cannot open, and a plain `croft .`
    // never serves its agent hook.
    if let Some(parent) = socket.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)?;
    }
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(socket.with_extension("bind.lock"))?;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    if is_alive(socket) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AddrInUse,
            format!("a listener is already serving {}", socket.display()),
        ));
    }
    // Proven dead under the lock: a crashed owner's stale file (unix sockets
    // are not auto-unlinked) must not block the next creator.
    let _ = std::fs::remove_file(socket);
    // `bind` starts accepting connections the instant it returns, and the
    // socket file's mode comes from the process umask. A save/restore umask
    // dance around the bind is process-global state: two concurrent binds
    // interleaving their restores corrupted the mask for the rest of the
    // process's life, and one of the sockets got created under the loose
    // caller mask. Instead, bind inside a fresh 0700 staging dir next to
    // the target (same filesystem; the short `.s` name keeps the AF_UNIX
    // path-length budget), fix the socket's own mode to 0600 while nobody
    // can traverse to it, then rename(2) it into place atomically. No
    // process-global state anywhere.
    static STAGE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = STAGE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let parent = socket.parent().unwrap_or(Path::new("."));
    let stage = parent.join(format!(".s{}-{n}", std::process::id()));
    // A crash can strand a same-named staging dir (the counter restarts
    // with the process and pids recycle); it is ours by construction.
    let _ = std::fs::remove_dir_all(&stage);
    std::fs::DirBuilder::new().mode(0o700).create(&stage)?;
    let result = (|| {
        let tmp = stage.join("s");
        let listener = std::os::unix::net::UnixListener::bind(&tmp)?;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
        std::fs::rename(&tmp, socket)?;
        Ok(listener)
    })();
    let _ = std::fs::remove_dir_all(&stage);
    result
}

/// A value unique to THIS client process, for the session-host client
/// identity (#229). Call once per process and carry the result; calling it
/// twice yields different values by design.
///
/// pid alone is not enough — pids are recycled, and two croft clients on
/// different machines attaching to one remote session can share one. Mixing
/// in the start time and the address of a local allocation distinguishes
/// those without needing a uuid dependency.
pub fn client_process_nonce() -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    std::process::id().hash(&mut hasher);
    if let Ok(since_epoch) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        since_epoch.as_nanos().hash(&mut hasher);
    }
    // ASLR plus allocator state: distinct between concurrent processes that
    // started in the same nanosecond and share a recycled pid.
    let here = Box::new(0u8);
    (Box::as_ref(&here) as *const u8 as usize).hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The wire and reply cap persist beside the endpoint, flat in the JSON,
    /// and a record written before they existed still reads.
    #[test]
    fn pair_record_keeps_the_wire_and_reply_cap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.pair.json");
        let record = PairRecord {
            model: Some("m".into()),
            name: "local".into(),
            enabled: true,
            task: None,
            provider: Some("local".into()),
            base_url: Some("https://h/v1".into()),
            context: Some(131072),
            tuning: PairTuning {
                api: Some("openai".into()),
                max_tokens: Some(16000),
                reasoning: Some("low".into()),
                timeout: Some(3600),
                temperature: Some(0.0),
                seed: Some(7),
                ..Default::default()
            },
        };
        write_pair_record(&path, &record).unwrap();
        let v: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v["api"], "openai");
        assert_eq!(v["max_tokens"], 16000);
        assert_eq!(v["reasoning"], "low");
        assert_eq!(v["timeout"], 3600);
        assert_eq!(v["temperature"], 0.0);
        assert_eq!(v["seed"], 7);
        assert!(
            v.get("top_k").is_none(),
            "unset sampler fields stay out of the record"
        );
        assert_eq!(read_pair_record(&path), Some(record));
        std::fs::write(
            &path,
            r#"{"model":null,"name":"nav","enabled":true,"provider":"local"}"#,
        )
        .unwrap();
        assert_eq!(
            read_pair_record(&path).unwrap().tuning,
            PairTuning::default()
        );
    }

    /// An enabled→enabled rewrite must NEVER serialize byte-identically:
    /// the App re-arms a downed navigator on record-content change, and the
    /// clock alone cannot carry that guarantee (SystemTime can repeat for
    /// rapid writes under coarse clock granularity). A per-write nonce
    /// (pid + process-local counter) differs even when the clock stands
    /// still.
    #[test]
    fn every_pair_record_write_serializes_differently() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pair.json");
        let record = PairRecord {
            model: None,
            name: String::from("nav"),
            enabled: true,
            task: None,
            provider: None,
            base_url: None,
            context: None,
            tuning: Default::default(),
        };
        write_pair_record(&path, &record).unwrap();
        let a = std::fs::read(&path).unwrap();
        write_pair_record(&path, &record).unwrap();
        let b = std::fs::read(&path).unwrap();
        assert_ne!(a, b, "identical records must still write distinct bytes");
        let va: serde_json::Value = serde_json::from_slice(&a).unwrap();
        let vb: serde_json::Value = serde_json::from_slice(&b).unwrap();
        assert!(
            va["write_nonce"].is_u64(),
            "the nonce is part of the record"
        );
        assert_ne!(
            va["write_nonce"], vb["write_nonce"],
            "the nonce differs even when the clock stands still"
        );
        // The stamp fields stay invisible to the typed read path.
        assert_eq!(read_pair_record(&path).as_ref(), Some(&record));
    }

    /// The `ls` filter accepts exactly what the session binders produce and
    /// none of the other per-workspace sockets.
    #[test]
    fn only_the_session_socket_names_count_as_sessions() {
        let ws = Path::new("/work/repo");
        let sock = socket_path(ws);
        assert_eq!(sock, socket_path(ws));
        assert_ne!(sock, socket_path(Path::new("/work/other")));
        assert!(sock.to_string_lossy().contains(".cache/croft/sessions"));
        assert_eq!(sock.extension().and_then(|e| e.to_str()), Some("sock"));

        let collab = collab_socket_path(ws);
        assert_eq!(collab, collab_socket_path(ws), "keying must be stable");
        assert!(
            collab
                .to_string_lossy()
                .ends_with(&format!("{}.collab.sock", socket_name(ws)))
        );
        assert_ne!(collab, mux_socket_path(ws));
        assert_ne!(collab, sock);

        let pair = pair_record_path(ws);
        assert!(pair.to_string_lossy().ends_with(".pair.json"));
        assert_eq!(pair.parent(), collab.parent());

        let name = |p: PathBuf| p.file_name().unwrap().to_string_lossy().into_owned();
        assert!(is_session_socket(&name(mux_socket_path(ws))));
        let w1 = window_mux_socket_path(ws).unwrap();
        let w2 = window_mux_socket_path(ws).unwrap();
        assert_ne!(w1, w2, "each window launch gets a distinct session socket");
        assert!(is_session_socket(&name(w1)));
        assert!(is_session_socket(&name(w2)));
        assert!(is_session_socket(&name(sock)));
        assert!(!is_session_socket(&name(collab)));
        assert!(!is_session_socket(&name(hook_socket_path(ws))));
        assert!(!is_session_socket("pane-1.pane.sock"));
    }

    /// `bind_socket_0600` creates missing parent folders as 0700 (#1368),
    /// leaves existing folder permissions intact, enforces 0600 on the socket,
    /// and replaces dead stale socket files.
    #[test]
    fn bind_socket_creates_folder_replaces_stale_and_enforces_0600() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let sessions = dir.path().join(".cache/croft/sessions");
        let sock = sessions.join("w.hook.sock");
        let listener = bind_socket_0600(&sock).expect("the folder is made, then bound");
        std::os::unix::net::UnixStream::connect(&sock).expect("the listener answers");
        let dir_mode = std::fs::metadata(&sessions).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700, "new sessions dir mode {dir_mode:o}");
        let sock_mode = std::fs::metadata(&sock).unwrap().permissions().mode() & 0o777;
        assert_eq!(sock_mode, 0o600, "socket must be 0600, got {sock_mode:o}");

        // Dropping the listener leaves a dead stale socket file; re-binding replaces it.
        drop(listener);
        assert!(sock.exists(), "a dropped listener leaves its file behind");
        let _rebound = bind_socket_0600(&sock).expect("a dead socket file must be replaced");
        std::os::unix::net::UnixStream::connect(&sock).expect("the new listener answers");

        // Negative (#1368): an existing folder's permissions are left untouched.
        let existing = dir.path().join("existing");
        std::fs::create_dir(&existing).unwrap();
        std::fs::set_permissions(&existing, std::fs::Permissions::from_mode(0o750)).unwrap();
        let _l = bind_socket_0600(&existing.join("w.sock")).unwrap();
        let mode = std::fs::metadata(&existing).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o750, "existing dir mode {mode:o}");
    }

    /// Two attach-or-create racers for the SAME target must never both
    /// publish: before creation was serialized, the later publisher replaced
    /// the earlier one's directory entry, leaving a live but pathless
    /// listener (a stranded session host, invisible to every future client).
    /// Exactly one racer may win; the loser is told the address is in use so
    /// it attaches to the winner instead.
    #[test]
    fn racing_binds_on_one_target_produce_exactly_one_listener() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("same.sock");
        let outcomes: Vec<std::io::Result<std::os::unix::net::UnixListener>> =
            std::thread::scope(|s| {
                let handles: Vec<_> = (0..2)
                    .map(|_| {
                        let sock = sock.clone();
                        s.spawn(move || bind_socket_0600(&sock))
                    })
                    .collect();
                handles.into_iter().map(|h| h.join().unwrap()).collect()
            });
        let winners = outcomes.iter().filter(|o| o.is_ok()).count();
        assert_eq!(
            winners, 1,
            "exactly one racer may publish a listener on one target"
        );
        for o in &outcomes {
            if let Err(e) = o {
                assert_eq!(
                    e.kind(),
                    std::io::ErrorKind::AddrInUse,
                    "the loser must be told to attach, got {e:?}"
                );
            }
        }
        // And the published listener is the live one: a client reaches it.
        let l = outcomes.into_iter().find_map(|o| o.ok()).unwrap();
        let _c = std::os::unix::net::UnixStream::connect(&sock)
            .expect("the surviving pathname must reach the winning listener");
        drop(l);
    }

    /// Binding must not go through process-global state: the parallel test
    /// suite (and any future in-process threading) binds relay and mux
    /// sockets from many threads at once. The old save/restore umask dance
    /// raced - two interleaved binds could restore each other's masks
    /// (permanently corrupting the process umask) and one socket could be
    /// created under the caller's loose umask for its whole life.
    #[test]
    fn concurrent_binds_never_corrupt_the_process_umask_or_a_socket() {
        use std::os::unix::fs::PermissionsExt;
        let read_umask = || unsafe {
            // Read is a write on this API; probe with the tightest value so
            // the blink can only ever make a concurrent file MORE private.
            let cur = libc::umask(0o077);
            libc::umask(cur);
            cur
        };
        let before = read_umask();
        let dir = tempfile::tempdir().unwrap();
        let worst = std::sync::Arc::new(std::sync::Mutex::new(0u32));
        std::thread::scope(|s| {
            for t in 0..2 {
                let dir = dir.path().to_path_buf();
                let worst = std::sync::Arc::clone(&worst);
                s.spawn(move || {
                    for i in 0..300 {
                        let sock = dir.join(format!("{t}-{i}.sock"));
                        let l = bind_socket_0600(&sock).expect("bind");
                        let mode = std::fs::metadata(&sock).unwrap().permissions().mode() & 0o777;
                        let mut w = worst.lock().unwrap();
                        if mode > *w {
                            *w = mode;
                        }
                        drop(l);
                        let _ = std::fs::remove_file(&sock);
                    }
                });
            }
        });
        assert_eq!(
            *worst.lock().unwrap(),
            0o600,
            "a racing bind produced a socket looser than 0600"
        );
        assert_eq!(
            read_umask(),
            before,
            "racing binds corrupted the process umask"
        );
    }

    /// The pair-host lock is exclusive, releases on drop, and distinguishes
    /// unopenable paths as `Io` rather than `Busy` contention (#337).
    #[test]
    fn pair_host_lock_exclusivity_release_and_io_errors() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.pair-host.lock");
        let first = try_acquire_pair_host_lock(&path).expect("first acquires");
        assert!(
            matches!(
                try_acquire_pair_host_lock(&path),
                Err(PairHostLockError::Busy)
            ),
            "a second croft must be refused as BUSY while the first holds the lock"
        );
        drop(first);
        assert!(
            try_acquire_pair_host_lock(&path).is_ok(),
            "the lock frees when the holder drops"
        );
        // A child process that is just starting still holds a copy of the file.
        let holder = try_acquire_pair_host_lock(&path).expect("free again");
        let _in_child = holder._file.try_clone().unwrap();
        drop(holder);
        assert!(
            try_acquire_pair_host_lock(&path).is_ok(),
            "a copy in a starting child must not keep a released lock"
        );

        let missing = dir.path().join("no-such-dir").join("x.pair-host.lock");
        match try_acquire_pair_host_lock(&missing) {
            Err(PairHostLockError::Io(e)) => {
                assert_eq!(e.kind(), std::io::ErrorKind::NotFound, "{e}");
            }
            other => panic!("expected an io error, got {other:?}"),
        }
    }

    /// Pair records emit distinct bytes/nonces on identical rewrites, roundtrip
    /// both claude and local-provider configs, and read legacy records lacking
    /// provider fields as claude.
    #[test]
    fn pair_record_persistence_nonces_and_legacy_compat() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.pair.json");
        assert_eq!(read_pair_record(&path), None);

        let claude = PairRecord {
            model: Some("claude-haiku-4-5-20251001".into()),
            name: "navigator".into(),
            enabled: true,
            task: Some("look around".into()),
            provider: None,
            base_url: None,
            context: None,
            tuning: Default::default(),
        };
        write_pair_record(&path, &claude).unwrap();
        let a = std::fs::read(&path).unwrap();
        write_pair_record(&path, &claude).unwrap();
        let b = std::fs::read(&path).unwrap();
        assert_ne!(a, b, "identical records must still write distinct bytes");
        let va: serde_json::Value = serde_json::from_slice(&a).unwrap();
        let vb: serde_json::Value = serde_json::from_slice(&b).unwrap();
        assert!(va["write_nonce"].is_u64(), "nonce is part of the record");
        assert_ne!(
            va["write_nonce"], vb["write_nonce"],
            "nonce differs even when the clock stands still"
        );
        assert_eq!(read_pair_record(&path).as_ref(), Some(&claude));

        let local = PairRecord {
            model: Some("qwen3-coder:30b".into()),
            name: "navigator".into(),
            enabled: true,
            task: None,
            provider: Some("ollama".into()),
            base_url: Some("http://localhost:11434".into()),
            context: None,
            tuning: Default::default(),
        };
        write_pair_record(&path, &local).unwrap();
        assert_eq!(read_pair_record(&path), Some(local));

        // Legacy 0.1.635 record without provider fields defaults to claude.
        std::fs::write(
            &path,
            r#"{"model":null,"name":"claude","enabled":true,"task":null}"#,
        )
        .unwrap();
        let legacy = read_pair_record(&path).expect("legacy record reads");
        assert_eq!(legacy.provider, None);
        assert_eq!(legacy.base_url, None);
    }

    /// Session sidecar metadata roundtrips next to the socket and preserves
    /// `created_unix` across reattaches while seeding fresh sockets with now.
    #[test]
    fn session_meta_roundtrip_and_preserved_created_time() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("deadbeef.sock");
        let meta = SessionMeta {
            workspace: PathBuf::from("/work/repo"),
            created_unix: 1_700_000_000,
        };
        write_meta(&socket, &meta).unwrap();
        assert_eq!(read_meta(&socket), Some(meta));

        write_meta_preserving_created(&socket, Path::new("/work/repo")).unwrap();
        assert_eq!(
            read_meta(&socket).map(|m| m.created_unix),
            Some(1_700_000_000),
            "reattach preserves original creation timestamp"
        );

        let fresh = dir.path().join("00000000.sock");
        write_meta_preserving_created(&fresh, Path::new("/work/repo")).unwrap();
        assert!(
            read_meta(&fresh).unwrap().created_unix >= 1_700_000_000,
            "fresh socket falls back to current unix time"
        );
    }
}

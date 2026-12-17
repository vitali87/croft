//! Navigator conversation memory across `croft pair` runs.
//!
//! * local provider: the last few messages are saved to the state directory
//!   after every successful turn and reloaded when the seat starts.
//! * claude provider: a stable session id per (workspace, seat) is handed to
//!   the CLI as `--session-id` the first time and `--resume` afterwards.
//!
//! `CROFT_PAIR_HISTORY=off` disables it, `=fresh` discards what was saved and
//! starts over. A history problem never blocks a turn: every error is
//! swallowed and the conversation simply starts empty.

use serde_json::Value;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// Messages kept for a local model: 3 exchanges. Every ask embeds a buffer,
/// so older turns are both large and stale; a few are enough for "and the
/// second one?" follow-ups without eating a small model's context.
pub(crate) const KEEP_MESSAGES: usize = 6;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Mode {
    On,
    Off,
    Fresh,
}

pub(crate) fn mode() -> Mode {
    match std::env::var("CROFT_PAIR_HISTORY").as_deref() {
        Ok("off") => Mode::Off,
        Ok("fresh") => Mode::Fresh,
        _ => Mode::On,
    }
}

fn key(workspace: &Path, name: &str) -> String {
    let mut h = Sha256::new();
    h.update(workspace.to_string_lossy().as_bytes());
    h.update([0]);
    h.update(name.as_bytes());
    h.finalize()
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn dir_in(state: &Path) -> PathBuf {
    state.join("pair")
}

fn local_file(workspace: &Path, name: &str, base_url: &str) -> PathBuf {
    let server = base_url.trim_end_matches('/');
    dir_in(&crate::paths::state_dir()).join(format!(
        "{}.messages.json",
        key(workspace, &format!("{name}@{server}"))
    ))
}

/// The conversation a local seat resumes. The server is part of the key: a
/// switch from a loopback model to a hosted one starts empty, and the hosted
/// server never receives what the local one was sent (buffer contents
/// included). The same server resumes.
pub(crate) fn local_path(workspace: &Path, name: &str, base_url: &str) -> PathBuf {
    let current = local_file(workspace, name, base_url);
    if mode() == Mode::On
        && let Ok(source) = std::env::var("CROFT_PAIR_HISTORY_FROM")
    {
        let legacy = current.with_file_name(format!("{}.messages.json", key(workspace, name)));
        import_legacy_history(&legacy, &current, base_url.trim_end_matches('/'), &source);
    }
    current
}

/// Old transcripts include buffer text but no server identity. Only the
/// user can associate one with an endpoint. Serialise competing imports
/// and never replace a new conversation with the legacy copy.
fn import_legacy_history(legacy: &Path, current: &Path, server: &str, source: &str) {
    use std::io::Read;
    if server.is_empty() || source.trim_end_matches('/') != server || current.exists() {
        return;
    }
    let Ok(mut old) = std::fs::File::open(legacy) else {
        return;
    };
    if old.try_lock().is_err() || !legacy.is_file() {
        return;
    }
    let mut bytes = Vec::new();
    if old.read_to_end(&mut bytes).is_ok()
        && serde_json::from_slice::<Vec<Value>>(&bytes).is_ok()
        && crate::session_state::create_private_atomically(current, &bytes).is_ok()
    {
        let _ = std::fs::remove_file(legacy);
    }
}

#[test]
fn legacy_history_requires_an_explicit_server_and_never_overwrites_a_conversation() {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("old.json");
    let new = dir.path().join("new.json");
    let local = "http://localhost:11434";
    let bytes = br#"[{"role":"user","content":"private"}]"#;
    std::fs::write(&old, bytes).unwrap();
    import_legacy_history(&old, &new, "https://elsewhere.invalid", local);
    assert!(!new.exists());
    assert!(old.exists());
    import_legacy_history(&old, &new, local, "http://localhost:11434/");
    assert_eq!(std::fs::read(&new).unwrap(), bytes);
    assert!(!old.exists());
    std::fs::write(&old, b"[]").unwrap();
    import_legacy_history(&old, &new, local, local);
    assert_eq!(std::fs::read(&new).unwrap(), bytes);
    assert!(old.exists());
}

fn session_path(workspace: &Path, name: &str) -> PathBuf {
    dir_in(&crate::paths::state_dir()).join(format!("{}.session", key(workspace, name)))
}

/// An empty transcript keeps the next seat from re-importing an older
/// conversation. Leave the unassigned transcript available to other servers.
fn clear_local(path: &Path) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        private_dir(parent);
    }
    crate::session_state::write_private_atomically(path, b"[]").map_err(std::io::Error::other)
}

#[test]
fn resetting_a_conversation_blocks_a_second_legacy_import() {
    let dir = tempfile::tempdir().unwrap();
    let legacy = dir.path().join("legacy.json");
    let current = dir.path().join("current.json");
    let server = "http://localhost:11434";
    let bytes = br#"[{"role":"user","content":"private"}]"#;
    std::fs::write(&legacy, bytes).unwrap();
    std::fs::write(&current, bytes).unwrap();
    clear_local(&current).unwrap();
    import_legacy_history(&legacy, &current, server, server);
    assert_eq!(std::fs::read(&current).unwrap(), b"[]");
    assert_eq!(std::fs::read(&legacy).unwrap(), bytes);
}

/// Clear the local conversation for this server and the Claude CLI session id.
pub(crate) fn forget_conversation(
    workspace: &Path,
    name: &str,
    base_url: Option<&str>,
) -> std::io::Result<()> {
    fn remove(path: PathBuf) -> std::io::Result<()> {
        match std::fs::remove_file(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }

    // The old seat has been stopped by the caller. Serialize with a turn
    // that had already passed the stop check before replacing its output.
    let _held = COMMIT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(url) = base_url {
        clear_local(&local_file(workspace, name, url))?;
    }
    remove(session_path(workspace, name))
}

/// Keep the last `KEEP_MESSAGES`, starting on a user message (an API refuses
/// a conversation that opens with the assistant).
pub(crate) fn trim(mut msgs: Vec<Value>) -> Vec<Value> {
    if msgs.len() > KEEP_MESSAGES {
        msgs.drain(..msgs.len() - KEEP_MESSAGES);
    }
    while msgs
        .first()
        .is_some_and(|m| m.get("role").and_then(Value::as_str) != Some("user"))
    {
        msgs.remove(0);
    }
    msgs
}

pub(crate) fn load_local(path: &Path) -> Vec<Value> {
    match mode() {
        Mode::Off => return Vec::new(),
        Mode::Fresh => {
            let _ = clear_local(path);
            return Vec::new();
        }
        Mode::On => {}
    }
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<Vec<Value>>(&s).ok())
        .map(trim)
        .unwrap_or_default()
}

/// Serializes a seat's final history write with the seat's retirement, so a
/// worker that has been replaced can never rename its stale conversation over
/// the replacement's: a write in flight finishes before `retire` returns, and
/// one that starts later sees the flag and stays away.
static COMMIT: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Save unless the seat was retired; atomic with [`retire`].
pub(crate) fn save_local_unless_retired(
    path: &Path,
    msgs: &[Value],
    stop: &std::sync::atomic::AtomicBool,
) {
    let _held = COMMIT.lock().unwrap_or_else(|e| e.into_inner());
    if !stop.load(std::sync::atomic::Ordering::Relaxed) {
        save_local(path, msgs);
    }
}

/// Retire a seat: after this no worker of it commits history.
pub(crate) fn retire(stop: &std::sync::atomic::AtomicBool) {
    let _held = COMMIT.lock().unwrap_or_else(|e| e.into_inner());
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
}

pub(crate) fn save_local(path: &Path, msgs: &[Value]) {
    if mode() == Mode::Off {
        return;
    }
    let kept = trim(msgs.to_vec());
    if let Some(parent) = path.parent() {
        private_dir(parent);
    }
    if let Ok(text) = serde_json::to_string(&kept) {
        // Write-then-rename so a crash never leaves half a file. The temp
        // name is unique per writer, so two workers never share one.
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let tmp = path.with_extension(format!(
            "{}-{}.tmp",
            std::process::id(),
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        if write_private(&tmp, text.as_bytes()).is_ok() {
            if std::fs::rename(&tmp, path).is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
        } else {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

/// Create `dir` readable by this account only: a transcript holds whole
/// buffers, so it must not depend on the umask.
fn private_dir(dir: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        let _ = std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir);
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    #[cfg(not(unix))]
    let _ = std::fs::create_dir_all(dir);
}

/// Write a new file readable by this account only.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)?.write_all(bytes)
}

/// A fresh random-looking UUID (v4 layout) without a uuid dependency.
fn new_uuid() -> String {
    let mut h = Sha256::new();
    h.update(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
            .to_le_bytes(),
    );
    h.update(std::process::id().to_le_bytes());
    let mut b: [u8; 16] = h.finalize()[..16].try_into().unwrap();
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// True when the claude CLI already has a transcript for `id` under any
/// project directory of its config dir.
fn claude_knows(config: &Path, id: &str) -> Known {
    match std::fs::read_dir(config.join("projects")) {
        Ok(rd) => {
            if rd
                .flatten()
                .any(|e| e.path().join(format!("{id}.jsonl")).is_file())
            {
                Known::Yes
            } else {
                Known::No
            }
        }
        // No projects folder: the CLI has no transcripts at all.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Known::No,
        // Unreadable right now: do not conclude the transcript is gone.
        Err(_) => Known::Unknown,
    }
}

/// Whether the claude CLI has a transcript: a failed lookup is not "no".
#[derive(Debug, PartialEq, Eq)]
enum Known {
    Yes,
    No,
    Unknown,
}

fn claude_config_dir() -> PathBuf {
    std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_default()
                .join(".claude")
        })
}

/// The claude CLI flags for this seat: `--session-id <id>` for a brand-new
/// conversation, `--resume <id>` when the CLI still has it. Empty when
/// history is off.
pub(crate) fn claude_args(workspace: &Path, name: &str) -> Vec<String> {
    if cfg!(test) {
        // Unit tests build commands for throwaway workspaces; keep them out
        // of the real state directory.
        return Vec::new();
    }
    claude_args_in(&session_path(workspace, name), &claude_config_dir(), mode())
}

pub(crate) fn claude_args_in(path: &Path, config: &Path, mode: Mode) -> Vec<String> {
    if mode == Mode::Off {
        return Vec::new();
    }
    let saved = std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let known = match (&mode, &saved) {
        (Mode::On, Some(id)) => claude_knows(config, id),
        _ => Known::No,
    };
    if known == Known::Yes
        && let Some(id) = &saved
    {
        return vec!["--resume".into(), id.clone()];
    }
    let id = new_uuid();
    if known == Known::Unknown {
        // The lookup failed: start an empty conversation for this run but
        // keep the saved id, so the real one resumes when the config dir
        // is readable again.
        return vec!["--session-id".into(), id];
    }
    if let Some(parent) = path.parent() {
        private_dir(parent);
    }
    let _ = std::fs::write(path, &id);
    vec!["--session-id".into(), id]
}

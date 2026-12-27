//! The files the host keeps beside its socket for the inner croft: the presence roster,
//! the stale-binary marker and the host's version, with their paths and readers.

use super::*;

/// Sidecar file the host keeps next to the socket with the current roster,
/// so the inner croft (which only has a PTY, not the socket) can poll who is
/// attached. Written atomically (tmp + rename).
pub fn presence_path(socket: &Path) -> PathBuf {
    let mut name = socket.file_name().unwrap_or_default().to_os_string();
    name.push(".presence.json");
    socket.with_file_name(name)
}

/// Sidecar the host writes when it noticed its binary was replaced on disk
/// but could NOT re-exec into it (#238): the normal path is a live handoff
/// (see [`swap_to_new_image`]) - the marker is the fallback when the exec
/// fails or the handoff fds are unavailable, so the host is genuinely stuck
/// on the old image. It lets the inner croft's status bar and `croft ls`
/// say so instead of leaving the stale host undetectable (2026-08-22: a
/// freshly shipped fix was resident nowhere until the host was killed by
/// hand).
pub fn stale_marker_path(socket: &Path) -> PathBuf {
    let mut name = socket.file_name().unwrap_or_default().to_os_string();
    name.push(".host-stale");
    socket.with_file_name(name)
}

/// Sidecar holding the croft version this host process runs (#652). A host
/// swap (#238) moves the host onto a new binary without touching the inner
/// croft, which keeps its version until it relaunches; this is how the inner
/// croft learns the version a reattaching client would get.
pub fn host_version_path(socket: &Path) -> PathBuf {
    let mut name = socket.file_name().unwrap_or_default().to_os_string();
    name.push(".host-version");
    socket.with_file_name(name)
}

/// Record this host's version next to its socket. Best-effort: without it
/// the inner croft falls back to comparing clients against itself.
pub(super) fn write_host_version(socket: &Path) {
    let _ = std::fs::write(host_version_path(socket), env!("CARGO_PKG_VERSION"));
}

/// The version the session host at `socket` runs, as its sidecar records it.
/// `None` when the host predates the sidecar or it cannot be read.
pub fn read_host_version(socket_sidecar: &Path) -> Option<String> {
    let v = std::fs::read_to_string(socket_sidecar).ok()?;
    let v = v.trim();
    parse_version(v).map(|_| v.to_string())
}

/// Parse a presence sidecar. None when the file is missing or torn (it is
/// written atomically, so torn in practice means "host gone").
pub fn read_presence(path: &Path) -> Option<Vec<Participant>> {
    let json = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&json).ok()
}

/// Sidecar holding the per-session owner secret (mode `0600`) that lets a
/// same-account helper (such as the local cloud daemon) prove owner identity
/// for [`Control::OwnerClaim`] without holding the inner channel's
/// `CROFT_SESSION_TOKEN`.
pub fn owner_token_path(socket: &Path) -> PathBuf {
    let mut name = socket.file_name().unwrap_or_default().to_os_string();
    name.push(".owner");
    socket.with_file_name(name)
}

/// Write the owner secret atomically at mode `0600`.
pub(super) fn write_owner_token(socket: &Path, token: &str) {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt;
    let path = owner_token_path(socket);
    let tmp = path.with_extension("owner.tmp");
    let Ok(mut f) = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)
    else {
        return;
    };
    if f.write_all(token.as_bytes()).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    } else {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// Read the session host's owner secret, if present.
pub fn read_owner_token(socket: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(owner_token_path(socket)).ok()?;
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Lightweight live status of an agent running in a croft pane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentBadge {
    pub name: String,
    pub status: String,
}

/// Live workspace metadata written by the running inner croft beside its
/// session socket (`<hash>.mux.sock.meta.json`, mode `0600`) so local tools
/// and the remote daemon can display rich instance cards without polling git
/// or scraping the PTY.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstanceMeta {
    pub workspace: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_file: Option<String>,
    #[serde(default)]
    pub terminal_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<AgentBadge>,
    #[serde(default)]
    pub pending_approvals: usize,
    #[serde(default)]
    pub cols: u16,
    #[serde(default)]
    pub rows: u16,
    #[serde(default)]
    pub updated_unix: u64,
    /// True while at least one local terminal client is attached (computed
    /// from the live presence roster by `croft daemon` before syncing).
    #[serde(default)]
    pub local_attached: bool,
    /// True for explicit persistent `croft attach` sessions; false for
    /// window-scoped auto-hosted `croft` windows.
    #[serde(default)]
    pub persistent: bool,
}

/// Path of the live instance metadata sidecar beside a mux socket.
pub fn instance_meta_path(socket: &Path) -> PathBuf {
    let mut name = socket.file_name().unwrap_or_default().to_os_string();
    name.push(".meta.json");
    socket.with_file_name(name)
}

/// Atomically write the live instance metadata sidecar at mode `0600`.
pub fn write_instance_meta(socket: &Path, meta: &InstanceMeta) {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt;
    let Ok(json) = serde_json::to_vec(meta) else {
        return;
    };
    let path = instance_meta_path(socket);
    let tmp = path.with_extension("meta.tmp");
    let Ok(mut f) = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)
    else {
        return;
    };
    if f.write_all(&json).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    } else {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// Read the live instance metadata sidecar beside `socket`, if present.
pub fn read_instance_meta(socket: &Path) -> Option<InstanceMeta> {
    let raw = std::fs::read_to_string(instance_meta_path(socket)).ok()?;
    serde_json::from_str(&raw).ok()
}

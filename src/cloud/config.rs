//! Persistent local configuration and credentials for `croft login` / `croft daemon`.
//!
//! Stored at `~/.config/croft/cloud.json` (mode `0600`). Overridable via
//! `CROFT_CLOUD_CONFIG` for isolated testing or multiple profiles.

use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use base64::Engine as _;
use serde::{Deserialize, Serialize};

/// Default hosted endpoint for croft cloud remote sessions.
pub const DEFAULT_SERVER_URL: &str = "https://app.croft.software";

fn default_auto_host() -> bool {
    true
}

/// On-disk state saved by `croft login` and read by `croft daemon` / auto-host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudConfig {
    /// Base HTTP(S) URL of the control plane (e.g. `https://app.croft-software.com`).
    pub server_url: String,
    /// Authenticated user handle (for display in `croft status`).
    pub user_handle: String,
    /// Stable ID assigned to this machine by the server.
    pub machine_id: String,
    /// Human-readable label shown in the web sidebar (defaults to hostname).
    pub machine_name: String,
    /// Per-machine bearer token (revocable from the web dashboard).
    pub device_token: String,
    /// PKCS#8-encoded Ed25519 private key (base64) for authenticating E2E handshakes.
    pub ed25519_pkcs8_b64: String,
    /// Raw 32-byte Ed25519 public key (base64).
    pub ed25519_pub_b64: String,
    /// Server-provided per-user salt (base64) used to derive the vault key.
    pub vault_salt_b64: String,
    /// Locally derived 256-bit User Vault Key (base64). Never leaves this device.
    pub vault_key_b64: String,
    /// HMAC-SHA256(UVK, machine_id, ed25519_pub) so browsers verify this machine
    /// without trusting the relay.
    pub machine_attest_b64: String,
    /// Automatically wrap plain `croft` launches in `session_host` so every
    /// running instance is visible and attachable remotely.
    #[serde(default = "default_auto_host")]
    pub auto_host: bool,
    /// When false (default), closing a plain auto-hosted `croft` window ends
    /// its session (use `croft attach` or `Cmd+K Shift+Q` Detach to keep a
    /// session running in the background). Set true to always persist on close.
    #[serde(default)]
    pub persist_on_close: bool,
}

impl CloudConfig {
    pub fn vault_key(&self) -> Result<[u8; 32]> {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&self.vault_key_b64)
            .context("decoding vault_key_b64")?;
        bytes
            .try_into()
            .map_err(|_| anyhow::anyhow!("vault_key must be 32 bytes"))
    }

    pub fn ed25519_pkcs8(&self) -> Result<Vec<u8>> {
        base64::engine::general_purpose::STANDARD
            .decode(&self.ed25519_pkcs8_b64)
            .context("decoding ed25519_pkcs8_b64")
    }

    /// Derive the outbound WebSocket URL for `/ws/machine` from `server_url`.
    pub fn machine_ws_url(&self) -> Result<String> {
        validate_server_url(&self.server_url)?;
        let base = self.server_url.trim_end_matches('/');
        if let Some(rest) = base.strip_prefix("https://") {
            Ok(format!("wss://{rest}/ws/machine"))
        } else if let Some(rest) = base.strip_prefix("http://") {
            Ok(format!("ws://{rest}/ws/machine"))
        } else {
            anyhow::bail!("unsupported cloud server_url scheme: {}", self.server_url)
        }
    }
}

/// Enforce HTTPS for remote cloud endpoints; plaintext HTTP is allowed only for
/// explicit local loopback hosts (`localhost`, `127.0.0.1`, `[::1]`).
pub fn validate_server_url(server_url: &str) -> Result<()> {
    let parsed = url::Url::parse(server_url)
        .with_context(|| format!("invalid cloud server URL: {server_url}"))?;
    match parsed.scheme() {
        "https" => Ok(()),
        "http" => {
            let is_loopback = matches!(
                parsed.host_str(),
                Some("localhost" | "127.0.0.1" | "::1" | "[::1]")
            );
            anyhow::ensure!(
                is_loopback,
                "refusing insecure non-loopback cloud endpoint `{server_url}`; use https://"
            );
            Ok(())
        }
        other => anyhow::bail!("unsupported cloud server URL scheme: {other}"),
    }
}

/// Path to the active cloud config file.
pub fn config_path() -> PathBuf {
    if let Some(p) = std::env::var_os("CROFT_CLOUD_CONFIG")
        && !p.is_empty()
    {
        return PathBuf::from(p);
    }
    crate::paths::config_dir().join("cloud.json")
}

/// Path to the daemon single-instance lock file, scoped to the active cloud
/// config profile so separate `CROFT_CLOUD_CONFIG` profiles do not collide.
pub fn daemon_lock_path() -> PathBuf {
    let dir = crate::session_state::dirs_cache_croft();
    if let Some(p) = std::env::var_os("CROFT_CLOUD_CONFIG")
        && !p.is_empty()
    {
        let digest = ring::digest::digest(&ring::digest::SHA256, p.as_encoded_bytes());
        let suffix: String = digest.as_ref()[..8]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        return dir.join(format!("daemon-{suffix}.lock"));
    }
    dir.join("daemon.lock")
}

/// Path to the persisted replay-protection ledger for remote quit requests.
pub fn quit_replay_path() -> PathBuf {
    daemon_lock_path().with_extension("quit-replay.json")
}

/// Load `CloudConfig` from `path`, returning `Ok(None)` if not logged in.
pub fn load_from(path: &Path) -> Result<Option<CloudConfig>> {
    match std::fs::read_to_string(path) {
        Ok(raw) => {
            let cfg = serde_json::from_str(&raw)
                .with_context(|| format!("parsing {}", path.display()))?;
            Ok(Some(cfg))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

pub fn load() -> Result<Option<CloudConfig>> {
    load_from(&config_path())
}

/// Atomically save `CloudConfig` at mode `0600`.
pub fn save_to(path: &Path, cfg: &CloudConfig) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    let json = serde_json::to_string_pretty(cfg)?;
    let tmp = path.with_extension("json.tmp");
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)
        .with_context(|| format!("creating {}", tmp.display()))?;
    f.write_all(json.as_bytes())?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, path).with_context(|| format!("renaming into {}", path.display()))?;
    Ok(())
}

pub fn save(cfg: &CloudConfig) -> Result<()> {
    save_to(&config_path(), cfg)
}

pub fn remove_from(path: &Path) -> Result<bool> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e).with_context(|| format!("removing {}", path.display())),
    }
}

/// Resolve the default machine name from hostname.
pub fn default_machine_name() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: gethostname writes at most buf.len() bytes into buf.
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast::<libc::c_char>(), buf.len()) };
    if rc == 0 {
        let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        let name = String::from_utf8_lossy(&buf[..len]).trim().to_string();
        if !name.is_empty() {
            return name.strip_suffix(".local").unwrap_or(&name).to_string();
        }
    }
    String::from("croft-machine")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_server_url_requires_tls_off_loopback() {
        assert!(validate_server_url("https://app.croft.software").is_ok());
        assert!(validate_server_url("http://127.0.0.1:8080").is_ok());
        assert!(validate_server_url("http://localhost:8080").is_ok());
        assert!(validate_server_url("http://[::1]:8080").is_ok());
        assert!(validate_server_url("http://example.com").is_err());
        assert!(validate_server_url("ftp://app.croft.software").is_err());
    }
}

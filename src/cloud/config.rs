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

fn default_config_path() -> PathBuf {
    crate::paths::config_dir().join("cloud.json")
}

/// Path to the active cloud config file.
pub fn config_path() -> PathBuf {
    if let Some(p) = std::env::var_os("CROFT_CLOUD_CONFIG")
        && !p.is_empty()
    {
        return PathBuf::from(p);
    }
    default_config_path()
}

/// Resolve a profile path to a stable canonical/absolute identity so relative
/// spellings (`./profile.json`) and absolute paths (`/home/me/profile.json`)
/// always map to the same lock and replay ledger — even before creation or
/// immediately after removal during `croft logout`.
fn resolve_profile_path(path: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return canon;
    }
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    let mut norm = PathBuf::new();
    for comp in abs.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                norm.pop();
            }
            other => norm.push(other.as_os_str()),
        }
    }
    let mut suffix = Vec::new();
    let mut cur = norm.as_path();
    while !cur.exists() {
        let Some(name) = cur.file_name() else {
            return norm;
        };
        suffix.push(name.to_os_string());
        let Some(parent) = cur.parent() else {
            return norm;
        };
        cur = parent;
    }
    let mut base = std::fs::canonicalize(cur).unwrap_or_else(|_| cur.to_path_buf());
    for part in suffix.into_iter().rev() {
        base.push(part);
    }
    base
}

fn daemon_lock_path_for(
    custom_config: Option<&Path>,
    default_config: &Path,
    cache_dir: &Path,
) -> PathBuf {
    let Some(custom) = custom_config else {
        return cache_dir.join("daemon.lock");
    };
    let resolved = resolve_profile_path(custom);
    if resolved == resolve_profile_path(default_config) {
        return cache_dir.join("daemon.lock");
    }
    let digest = ring::digest::digest(
        &ring::digest::SHA256,
        resolved.as_os_str().as_encoded_bytes(),
    );
    let suffix: String = digest.as_ref()[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    cache_dir.join(format!("daemon-{suffix}.lock"))
}

/// Path to the daemon single-instance lock file, scoped to the active cloud
/// config profile so separate `CROFT_CLOUD_CONFIG` profiles do not collide.
pub fn daemon_lock_path() -> PathBuf {
    let dir = crate::session_state::dirs_cache_croft();
    let custom = std::env::var_os("CROFT_CLOUD_CONFIG")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from);
    daemon_lock_path_for(custom.as_deref(), &default_config_path(), &dir)
}

/// Path to the persisted replay-protection ledger for remote quit requests.
pub fn quit_replay_path() -> PathBuf {
    daemon_lock_path().with_extension("quit-replay.json")
}

/// Load `CloudConfig` from `path`, returning `Ok(None)` if not logged in.
pub fn load_from(path: &Path) -> Result<Option<CloudConfig>> {
    match std::fs::read_to_string(path) {
        Ok(raw) => {
            let cfg: CloudConfig = serde_json::from_str(&raw)
                .with_context(|| format!("parsing {}", path.display()))?;
            validate_server_url(&cfg.server_url)?;
            Ok(Some(cfg))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

pub fn load() -> Result<Option<CloudConfig>> {
    load_from(&config_path())
}

/// Atomically write `data` to `path` via an exclusive, unique mode-`0600`
/// temporary file in the destination directory, followed by `sync_all` and
/// `rename`. Sibling files and concurrent writers never share a temp path.
pub(crate) fn write_atomic_0600(path: &Path, data: &[u8]) -> Result<()> {
    use ring::rand::{SecureRandom, SystemRandom};
    use std::os::unix::fs::OpenOptionsExt;

    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    let fname = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let rng = SystemRandom::new();
    let mut attempts = 0u8;
    let (tmp, mut f) = loop {
        let mut rand = [0u8; 8];
        rng.fill(&mut rand)
            .map_err(|_| anyhow::anyhow!("RNG failed creating temp file"))?;
        let hex: String = rand.iter().map(|b| format!("{b:02x}")).collect();
        let tmp = parent.join(format!(".{fname}.{}.{hex}.tmp", std::process::id()));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
        {
            Ok(f) => break (tmp, f),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempts < 8 => {
                attempts += 1;
            }
            Err(e) => {
                return Err(e).with_context(|| format!("creating {}", tmp.display()));
            }
        }
    };
    let write_res = (|| -> std::io::Result<()> {
        f.write_all(data)?;
        f.sync_all()?;
        Ok(())
    })();
    drop(f);
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("writing {}", tmp.display()));
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("renaming into {}", path.display()));
    }
    Ok(())
}

/// Atomically save `CloudConfig` at mode `0600`.
pub fn save_to(path: &Path, cfg: &CloudConfig) -> Result<()> {
    validate_server_url(&cfg.server_url)?;
    let json = serde_json::to_string_pretty(cfg)?;
    write_atomic_0600(path, json.as_bytes())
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

    fn sample_cfg(server_url: &str, handle: &str) -> CloudConfig {
        CloudConfig {
            server_url: server_url.to_string(),
            user_handle: handle.to_string(),
            machine_id: String::from("m1"),
            machine_name: String::from("host"),
            device_token: String::from("tok"),
            ed25519_pkcs8_b64: String::new(),
            ed25519_pub_b64: String::new(),
            vault_salt_b64: String::new(),
            vault_key_b64: String::new(),
            machine_attest_b64: String::new(),
            auto_host: true,
            persist_on_close: false,
        }
    }

    #[test]
    fn validate_server_url_requires_tls_off_loopback() {
        assert!(validate_server_url("https://app.croft.software").is_ok());
        assert!(validate_server_url("http://127.0.0.1:8080").is_ok());
        assert!(validate_server_url("http://localhost:8080").is_ok());
        assert!(validate_server_url("http://[::1]:8080").is_ok());
        assert!(validate_server_url("http://example.com").is_err());
        assert!(validate_server_url("ftp://app.croft.software").is_err());
    }

    #[test]
    fn load_from_rejects_insecure_remote_endpoint() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cloud.json");
        let cfg = sample_cfg("http://example.com", "alice");
        std::fs::write(&path, serde_json::to_string(&cfg).unwrap()).unwrap();
        assert!(load_from(&path).is_err());
    }

    #[test]
    fn save_to_isolates_sibling_profiles_and_sets_0600() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let p1 = dir.path().join("work.json");
        let p2 = dir.path().join("work.conf");
        save_to(&p1, &sample_cfg("https://app.croft.software", "alice")).unwrap();
        save_to(&p2, &sample_cfg("https://app.croft.software", "bob")).unwrap();
        assert_eq!(load_from(&p1).unwrap().unwrap().user_handle, "alice");
        assert_eq!(load_from(&p2).unwrap().unwrap().user_handle, "bob");
        let mode = std::fs::metadata(&p1).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn daemon_lock_path_is_stable_across_spellings_and_removal() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        let default_cfg = dir.path().join("default.json");
        let profile = dir.path().join("sub").join("profile.json");
        std::fs::create_dir_all(profile.parent().unwrap()).unwrap();
        std::fs::write(&profile, "{}").unwrap();
        let dotted = dir
            .path()
            .join("sub")
            .join("..")
            .join("sub")
            .join("profile.json");

        let lock_abs = daemon_lock_path_for(Some(&profile), &default_cfg, &cache);
        let lock_dotted = daemon_lock_path_for(Some(&dotted), &default_cfg, &cache);
        assert_eq!(lock_abs, lock_dotted);

        // Even after logout removes the profile file, the resolved lock identity stays identical.
        std::fs::remove_file(&profile).unwrap();
        let lock_after_remove = daemon_lock_path_for(Some(&dotted), &default_cfg, &cache);
        assert_eq!(lock_abs, lock_after_remove);

        // Distinct profiles remain isolated.
        let other = dir.path().join("sub").join("other.json");
        assert_ne!(
            lock_abs,
            daemon_lock_path_for(Some(&other), &default_cfg, &cache)
        );

        // Symlinked profile resolves to the same lock as its target before removal.
        #[cfg(unix)]
        {
            std::fs::write(&profile, "{}").unwrap();
            let link = dir.path().join("alias.json");
            std::os::unix::fs::symlink(&profile, &link).unwrap();
            assert_eq!(
                lock_abs,
                daemon_lock_path_for(Some(&link), &default_cfg, &cache)
            );
        }
    }
}

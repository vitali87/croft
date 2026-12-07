//! Croft Cloud client (`croft login`, `croft logout`, `croft status`, `croft daemon`).
//!
//! Public, auditable client connector:
//! - Discovers live `.mux.sock` sessions under `~/.cache/croft/sessions/`.
//! - Maintains one outbound WebSocket tunnel to the configured server
//!   (defaulting to `https://app.croft.software`).
//! - End-to-end encrypts all workspace metadata, hover snapshots, and interactive
//!   terminal streams using `X25519` + `HKDF-SHA256` + `AES-256-GCM` + `Ed25519`
//!   so the relay only routes opaque ciphertext.

pub mod auth;
pub mod config;
pub mod crypto;
pub mod daemon;
pub mod mirror;
pub mod ws_client;

use std::path::Path;

use anyhow::{Context, Result};

/// Fast startup check: true when the user is signed in with `auto_host` enabled
/// and this process is not already running inside a `session_host` PTY.
/// Costs a single stat when logged out so local launch latency stays unaffected.
pub fn should_auto_host() -> bool {
    if cfg!(test) {
        return false;
    }
    if std::env::var_os("CROFT_SESSION_SOCKET").is_some()
        || std::env::var_os("CROFT_SESSION_PERSISTENT").is_some()
    {
        return false;
    }
    let path = config::config_path();
    if !path.exists() {
        return false;
    }
    config::load_from(&path)
        .ok()
        .flatten()
        .is_some_and(|c| c.auto_host)
}

/// Launch a plain `croft` invocation transparently under `session_host` so it
/// appears in the user's dashboard, while passing `--inner-hosted` to the inner
/// croft to prevent nested wrapping.
pub fn run_auto_hosted(
    workspace: &Path,
    open_file: Option<&Path>,
    zen: bool,
    restore_session: Option<&Path>,
) -> Result<()> {
    daemon::ensure_daemon_running();
    let canonical = workspace
        .canonicalize()
        .with_context(|| format!("resolving {}", workspace.display()))?;
    let croft = std::env::current_exe().context("resolving croft binary path")?;
    let mut inner = vec![
        croft.to_string_lossy().into_owned(),
        String::from("--inner-hosted"),
        canonical.to_string_lossy().into_owned(),
    ];
    if let Some(f) = open_file {
        inner.push(String::from("--open-file"));
        inner.push(f.to_string_lossy().into_owned());
    }
    if zen {
        inner.push(String::from("--zen"));
    }
    if let Some(rs) = restore_session {
        inner.push(String::from("--restore-session"));
        inner.push(rs.to_string_lossy().into_owned());
    }
    let dir = crate::session::sessions_dir();
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let persist_on_close = config::load()
        .ok()
        .flatten()
        .is_some_and(|c| c.persist_on_close);
    // Per-window socket key so opening multiple independent `croft` windows on
    // the same folder creates distinct sessions in the dashboard.
    let mux = crate::session::window_mux_socket_path(&canonical)?;
    let code = if persist_on_close {
        crate::session_host::attach_or_create(&mux, Some(&canonical), &inner)?
    } else {
        crate::session_host::attach_or_create_ephemeral(&mux, Some(&canonical), &inner)?
    };
    if code != 0 {
        std::process::exit(code);
    }
    Ok(())
}

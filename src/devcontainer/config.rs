//! Dev container config transfer (#1209). Stream the six syncable files to
//! the installed croft as the same user that opens the editor. That gives
//! the receiver the right HOME, XDG paths and file ownership, even in images
//! without a shell, tar, chown or a checksum utility.

use super::{CONTAINER_BINARY, DevContainer, exec_args, step};
use crate::config_sync::{self, Plan, SyncState};
use anyhow::{Context, Result, bail};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

const HOST: &str = "devcontainer";
pub(crate) const DISMISS_ENV: &str = "CROFT_DEVCONTAINER_DISMISS_TERMINAL_WARNING";

/// Read only host preferences. A project cannot opt itself into receiving
/// a file the user has excluded. Return the dismissal separately as it is
/// specific to the attached terminal and is never a workspace setting.
pub(super) fn push(dc: &DevContainer, container: &str) -> bool {
    let merged = crate::config_layers::load_merged(None);
    if merged.user_config_error.is_some() {
        step("config sync skipped because user settings could not be read");
        return false;
    }
    let prefs = merged.prefs;
    if config_sync::host_excluded(HOST, &prefs.config_sync_excluded_hosts) {
        step("config sync disabled for devcontainer");
        return false;
    }
    let (files, skipped) = config_sync::apply_exclusions(
        config_sync::local_files(),
        &prefs.config_sync_excluded_files,
    );
    if !skipped.is_empty() {
        step(&format!("config sync excluded {}", skipped.join(", ")));
    }
    let mut payload = BTreeMap::new();
    for (syncable, path) in files {
        match std::fs::read_to_string(&path) {
            Ok(text) => {
                payload.insert(syncable.name, text);
            }
            Err(e) => step(&format!("skipping {} ({e})", syncable.name)),
        }
    }
    if !payload.is_empty()
        && let Err(e) = send(dc, container, &payload)
    {
        step(&format!("config sync failed ({e:#}), continuing attach"));
    }
    prefs.suppress_terminal_warning
        && !prefs
            .config_sync_excluded_files
            .iter()
            .any(|f| f == crate::config_layers::SYNCED_CONFIG_NAME)
}

fn send(dc: &DevContainer, container: &str, files: &BTreeMap<&str, String>) -> Result<()> {
    let argv = [
        CONTAINER_BINARY.into(),
        "devcontainer".into(),
        "--receive-config".into(),
    ];
    let mut args = exec_args(dc, container, &argv, false);
    args.insert(1, "-i".into());
    let bytes = serde_json::to_vec(files)?;
    let mut child = Command::new("docker")
        .args(&args)
        .stdin(Stdio::piped())
        .spawn()?;
    // EOF tells the receiver the batch is complete. Reap it even when the
    // pipe closes early, e.g. an older CROFT_DEVCONTAINER_BINARY.
    let sent = child
        .stdin
        .take()
        .context("opening config pipe")?
        .write_all(&bytes);
    let status = child.wait()?;
    if !status.success() {
        bail!("container receiver exited with {status}");
    }
    sent.context("sending config")
}

pub(crate) fn receive() -> Result<()> {
    let files: BTreeMap<String, String> = serde_json::from_reader(std::io::stdin().lock())?;
    let dir = crate::paths::config_dir();
    let cache = crate::paths::croft_cache_dir().join("devcontainer-sync.json");
    if !dir.is_absolute() || !cache.is_absolute() {
        bail!("no absolute config or cache directory for the container user");
    }
    install(&dir, &cache, &files)
}

/// Only constant allowlisted names ever reach the filesystem. Keep the
/// baseline in the container user's cache. Losing it turns a different
/// existing file into a conflict, so clearing the cache cannot erase an edit.
fn install(dir: &Path, cache: &Path, files: &BTreeMap<String, String>) -> Result<()> {
    let mut state = SyncState::load(cache);
    let before = state.clone();
    for entry in config_sync::SYNCABLE {
        let name = entry.name;
        let Some(text) = files.get(name) else {
            continue;
        };
        let path = dir.join(name);
        if name == crate::config_layers::SYNCED_CONFIG_NAME {
            // The raw host config is never a valid payload, even if a
            // sender accidentally puts it under the projected filename.
            let projection =
                serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(text);
            if !projection.is_ok_and(|doc| {
                crate::config_layers::synced_projection(&doc).as_ref() == Some(&doc)
            }) {
                step("skipping invalid config.synced.json");
                continue;
            }
        }
        match install_one(&path, text, state.file(HOST, name)) {
            Ok(Some(hash)) => state.file_mut(HOST, name).pushed = Some(hash),
            Ok(None) => step(&format!("keeping edited container file {name}")),
            Err(e) => step(&format!("skipping {name} ({e:#})")),
        }
    }
    if state != before {
        crate::session_state::write_private_atomically(cache, &serde_json::to_vec(&state)?)?;
    }
    Ok(())
}

fn install_one(
    path: &Path,
    text: &str,
    baseline: Option<&config_sync::FileState>,
) -> Result<Option<String>> {
    let local = config_sync::content_hash(text.as_bytes());
    let remote = match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => Some(config_sync::content_hash(&std::fs::read(path)?)),
        Ok(_) => bail!("not a regular file"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    match config_sync::plan(&local, remote.as_deref(), baseline) {
        Plan::UpToDate => {}
        Plan::Conflict | Plan::Kept => return Ok(None),
        Plan::Push => {
            if remote.is_none() {
                crate::session_state::create_private_atomically(path, text.as_bytes())?;
            } else {
                crate::session_state::write_private_atomically(path, text.as_bytes())?;
            }
            step(&format!("synced {}", path.display()));
        }
    }
    Ok(Some(local))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn receiver_ignores_unknown_paths_and_rejects_unfiltered_config() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("croft");
        let cache = root.path().join("cache.json");
        let files = BTreeMap::from([
            ("../escape".into(), "{}".into()),
            ("config.json".into(), "{}".into()),
            (
                "config.synced.json".into(),
                r#"{"mcp_consented":["server"],"theme":"light"}"#.into(),
            ),
            ("snippets.json".into(), "{}".into()),
        ]);
        install(&dir, &cache, &files).unwrap();
        assert!(!root.path().join("escape").exists());
        assert!(!dir.join("config.json").exists());
        assert!(!dir.join("config.synced.json").exists());
        assert_eq!(
            std::fs::read_to_string(dir.join("snippets.json")).unwrap(),
            "{}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn receiver_preserves_symlinks_and_fails_closed_on_a_lost_baseline() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let cache = dir.join("cache.json");
        let link = dir.join("snippets.json");
        let target = dir.join("target");
        let keys = dir.join("keybindings.json");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let mut files = BTreeMap::from([
            ("snippets.json".into(), "{}".into()),
            ("keybindings.json".into(), "[]".into()),
        ]);
        install(dir, &cache, &files).unwrap();
        assert!(link.is_symlink() && !target.exists());
        std::fs::remove_file(&cache).unwrap();
        files.insert("keybindings.json".into(), "[{}]".into());
        install(dir, &cache, &files).unwrap();
        assert_eq!(std::fs::read_to_string(&keys).unwrap(), "[]");
        std::fs::remove_file(&keys).unwrap();
        install(dir, &cache, &files).unwrap();
        assert_eq!(std::fs::read_to_string(&keys).unwrap(), "[{}]");
    }
}

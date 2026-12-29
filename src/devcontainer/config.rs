//! Dev container config transfer (#1209). Stream the six syncable files to
//! the installed croft as the same user that opens the editor. That gives
//! the receiver the right HOME, XDG paths and file ownership, even in images
//! without a shell, tar, chown or a checksum utility.

use super::{CONTAINER_BINARY, DevContainer, exec_args, step};
use crate::config_sync::{self, Plan, SyncState};
use anyhow::{Result, bail};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

const HOST: &str = "devcontainer";
/// Bound the config-sync helper so a wedged container receiver never stalls
/// interactive attach indefinitely (#1209). A busy disk alone can hold up the
/// receiver for ten seconds: it writes each file through to the disk.
const SYNC_TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const DISMISS_ENV: &str = "CROFT_DEVCONTAINER_DISMISS_TERMINAL_WARNING";

/// Read only host preferences for the selected profile. A project cannot opt
/// itself into receiving a file the user has excluded. Return the dismissal
/// separately as it is specific to the attached terminal and is never a
/// workspace setting.
pub(super) fn push(root: &Path, dc: &DevContainer, container: &str) -> bool {
    crate::profiles::activate_for_workspace(root);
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
            .any(|f| f == crate::layer_file::SYNCED_CONFIG_NAME)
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
    let mut cmd = crate::proc::command("docker");
    cmd.args(&args);
    let ran = crate::proc::Bounded {
        stdout: crate::proc::Keep::Nothing,
        stderr: crate::proc::Keep::Tail(4096),
        apart: crate::proc::Apart::Group,
        limit: SYNC_TIMEOUT,
        retry_busy: false,
    }
    .run_fed(&mut cmd, &bytes)
    .map_err(|e| match e {
        crate::proc::RunError::TimedOut => anyhow::anyhow!(
            "container receiver timed out after {}s",
            SYNC_TIMEOUT.as_secs()
        ),
        crate::proc::RunError::Spawn(err)
        | crate::proc::RunError::Wait(err)
        | crate::proc::RunError::Pipe(err) => anyhow::Error::new(err),
        crate::proc::RunError::TooLong { .. } => anyhow::anyhow!("container receiver output limit"),
    })?;
    if !ran.status.success() {
        bail!("container receiver exited with {}", ran.status);
    }
    if !ran.took_input {
        bail!("sending config: receiver closed stdin before reading the full payload");
    }
    Ok(())
}

pub(crate) fn receive() -> Result<()> {
    let files: BTreeMap<String, String> = serde_json::from_reader(std::io::stdin().lock())?;
    let base_dir = crate::paths::config_dir();
    let cache = crate::paths::croft_cache_dir().join("devcontainer-sync.json");
    if !base_dir.is_absolute() || !cache.is_absolute() {
        bail!("no absolute config or cache directory for the container user");
    }
    // Resolve the container's active profile (workspace `.croft/profile` from
    // `docker exec -w`, falling back to `<config>/profile`) so profiled files
    // (`config.synced.json`, `keybindings.json`, `snippets.json`) land where
    // the container editor actually reads them.
    let profile = std::env::current_dir()
        .ok()
        .and_then(|cwd| crate::profiles::activate_for_workspace(&cwd))
        .or_else(|| crate::profiles::activate_for_workspace(&base_dir));
    let profiled_dir = match profile.as_deref() {
        Some(name) => crate::profiles::profiles_dir().join(name),
        None => base_dir.clone(),
    };
    let host_key = match profile.as_deref() {
        Some(name) => format!("{HOST}:{name}"),
        None => HOST.to_string(),
    };
    install_into(&base_dir, &profiled_dir, &host_key, &cache, &files)
}

/// Test shorthand for [`install_into`] using a single base config directory
/// and the default `HOST` key.
#[cfg(test)]
fn install(dir: &Path, cache: &Path, files: &BTreeMap<String, String>) -> Result<()> {
    install_into(dir, dir, HOST, cache, files)
}

/// Only constant allowlisted names ever reach the filesystem. Keep the
/// baseline in the container user's cache. Losing it turns a different
/// existing file into a conflict, so clearing the cache cannot erase an edit.
fn install_into(
    base_dir: &Path,
    profiled_dir: &Path,
    host_key: &str,
    cache: &Path,
    files: &BTreeMap<String, String>,
) -> Result<()> {
    if let Some(parent) = cache.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let _cache_lock = config_sync::lock_file(cache)?;
    let mut state = SyncState::load(cache);
    let before = state.clone();
    for entry in config_sync::SYNCABLE {
        let name = entry.name;
        let Some(text) = files.get(name) else {
            continue;
        };
        let target_dir = if crate::profiles::PROFILED_FILES.contains(&entry.source) {
            profiled_dir
        } else {
            base_dir
        };
        let path = target_dir.join(name);
        if name == crate::layer_file::SYNCED_CONFIG_NAME {
            // The raw host config is never a valid payload, even if a
            // sender accidentally puts it under the projected filename.
            let projection =
                serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(text);
            if !projection
                .is_ok_and(|doc| crate::layer_file::synced_projection(&doc).as_ref() == Some(&doc))
            {
                step("skipping invalid config.synced.json");
                continue;
            }
        }
        match install_one(&path, text, state.file(host_key, name)) {
            Ok(Some(hash)) => state.file_mut(host_key, name).pushed = Some(hash),
            Ok(None) => step(&format!("keeping edited container file {name}")),
            Err(e) => step(&format!("skipping {name} ({e:#})")),
        }
    }
    if state != before {
        crate::private_file::write_private_atomically(cache, &serde_json::to_vec(&state)?)?;
    }
    Ok(())
}

/// Read an existing regular file without following symlinks, returning
/// `Ok(None)` when absent and an error for symlinks or non-regular files.
fn read_regular_no_follow(path: &Path) -> Result<Option<Vec<u8>>> {
    use std::io::Read;
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => bail!("not a regular file"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut file = match opts.open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    if !file.metadata()?.is_file() {
        bail!("not a regular file");
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

fn install_one(
    path: &Path,
    text: &str,
    baseline: Option<&config_sync::FileState>,
) -> Result<Option<String>> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if !meta.is_file() => bail!("not a regular file"),
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // Hold the same sibling `.lock` file that container editor saves
    // (`config_sync::write_own`, `Editor::save_to_disk_for`, and
    // `workspace::update_json_store`) acquire, so a concurrent save cannot
    // land between the hash check and replacement.
    let _lock = config_sync::lock_file(path)?;
    let local = config_sync::content_hash(text.as_bytes());
    let remote = read_regular_no_follow(path)?.map(|bytes| config_sync::content_hash(&bytes));
    match config_sync::plan(&local, remote.as_deref(), baseline) {
        Plan::UpToDate => {}
        Plan::Conflict | Plan::Kept => return Ok(None),
        Plan::Push => {
            if remote.is_none() {
                if let Err(err) =
                    crate::private_file::create_private_atomically(path, text.as_bytes())
                {
                    if err
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|e| e.kind() == std::io::ErrorKind::AlreadyExists)
                    {
                        return Ok(None);
                    }
                    return Err(err);
                }
            } else {
                crate::private_file::write_private_atomically(path, text.as_bytes())?;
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

    /// #1209 review fix: a concurrent container save holding the sibling lock
    /// completes before `install_one` hashes and plans, so its edit is kept as
    /// a conflict instead of being silently overwritten by the host copy.
    #[test]
    fn install_waits_for_concurrent_container_save_and_preserves_it() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("croft");
        let cache = root.path().join("cache.json");
        let initial = BTreeMap::from([("keybindings.json".into(), "[]\n".into())]);
        install(&dir, &cache, &initial).unwrap();
        let keys = dir.join("keybindings.json");
        assert_eq!(std::fs::read_to_string(&keys).unwrap(), "[]\n");

        // Hold the sibling lock as a running container editor does during save.
        let lock = config_sync::lock_file(&keys).unwrap();
        let dir_bg = dir.clone();
        let cache_bg = cache.clone();
        let worker = std::thread::spawn(move || {
            let host_update =
                BTreeMap::from([("keybindings.json".into(), "[{\"host\":1}]\n".into())]);
            install(&dir_bg, &cache_bg, &host_update).unwrap();
        });

        // Give the receiver thread time to block on the lock, verify it has not
        // overwritten the file, then finish the container edit and release.
        std::thread::sleep(std::time::Duration::from_millis(60));
        assert_eq!(std::fs::read_to_string(&keys).unwrap(), "[]\n");
        std::fs::write(&keys, "[{\"container\":true}]\n").unwrap();
        drop(lock);

        worker.join().unwrap();
        assert_eq!(
            std::fs::read_to_string(&keys).unwrap(),
            "[{\"container\":true}]\n"
        );
    }
}

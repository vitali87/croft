//! Pushing the user's config to the remote: the files that sync, how each is shipped
//! and logged, and `croft sync-config` with its diff.

use super::*;

/// The remote's config-file hashes, or `None` when they can't be read.
pub(super) fn read_remote_hashes(
    mut command: Command,
) -> Option<std::collections::BTreeMap<String, String>> {
    // Waits out "Text file busy": ssh just installed or updated, or a
    // test's stand-in ssh written a moment ago while another test forked.
    let out = crate::proc::spawn_retrying_busy(&mut command)
        .and_then(std::process::Child::wait_with_output)
        .ok()?;
    if !out.status.success() {
        return None;
    }
    crate::config_sync::parse_remote_listing(&String::from_utf8_lossy(&out.stdout))
}

/// Push the user's syncable config to the remote (#262), so keybindings,
/// snippets, triggers and matchers follow the binary that already follows
/// them.
///
/// Called from `run_croft_session`'s prologue rather than off the back of
/// the install: when croft is already present the install runs on a
/// detached thread and the session opens without waiting for it, so an
/// install-completion hook would skip the common case entirely.
///
/// Best-effort by construction. A remote whose config cannot be written is
/// a remote that still opens with defaults, which is exactly today's
/// behaviour — failing the connect over it would be a regression. Every
/// outcome is reported so a silent no-op is distinguishable from a silent
/// success.
pub(super) fn push_config_files(
    ssh: &SshControl,
    resolution: &SyncResolution,
    log: &mut dyn FnMut(String),
) {
    let _ = push_config_files_checked(ssh, resolution, log);
}

/// Core of [`push_config_files`], returning `Err` when syncing failed (so
/// `croft sync-config` exits non-zero while connect-time sync remains
/// best-effort, #960).
pub(super) fn push_config_files_checked(
    ssh: &SshControl,
    resolution: &SyncResolution,
    log: &mut dyn FnMut(String),
) -> Result<()> {
    // User layers only: a workspace must not decide what leaves the laptop.
    let prefs = crate::config_layers::load_merged(None).prefs;
    if crate::config_sync::host_excluded(&ssh.host, &prefs.config_sync_excluded_hosts) {
        log(format!(
            "Config sync: off for {} (config_sync_excluded_hosts)",
            ssh.host
        ));
        return Ok(());
    }
    let (files, skipped) = crate::config_sync::apply_exclusions(
        crate::config_sync::local_files(),
        &prefs.config_sync_excluded_files,
    );
    if !skipped.is_empty() {
        log(format!(
            "Config sync: not pushing {} (config_sync_excluded_files)",
            skipped.join(", ")
        ));
    }
    if files.is_empty() {
        return Ok(());
    }
    // `mkdir -p` first: rsync will not create the remote parent, and a
    // fresh box has no ~/.config/croft until croft has run there once.
    // `background_command` for its `-n`: this runs before the session
    // takes the terminal, and a command that inherits stdin would race the
    // shell for the user's keystrokes.
    let mut mk = ssh.background_shell("mkdir -p ~/.config/croft");
    if !matches!(mk.status(), Ok(st) if st.success()) {
        let msg =
            String::from("Config sync: could not create ~/.config/croft on the remote; skipping");
        log(msg.clone());
        anyhow::bail!("{msg}");
    }

    // What is there now, so a copy edited on the remote is never replaced
    // (#262). Unreadable means unknown, and unknown is not permission.
    let Some(remote) = read_remote_hashes(ssh_socket_read(
        &ssh.socket_path,
        &ssh.host,
        &crate::config_sync::remote_hash_script(),
    )) else {
        let msg = String::from(
            "Config sync: could not read the remote's copies; pushing nothing rather than risk overwriting them",
        );
        log(msg.clone());
        anyhow::bail!("{msg}");
    };
    let state_path = crate::config_sync::SyncState::path();
    let mut state = crate::config_sync::SyncState::load(&state_path);

    let bulk = crate::remote::bulk::establish(&ssh.host, &ssh.socket_path, |_| {});
    let mut pushed = Vec::new();
    let mut failed: Vec<(&str, String)> = Vec::new();
    let mut kept = Vec::new();
    let mut conflicts = Vec::new();
    for (syncable, local) in &files {
        let bytes = match std::fs::read(local) {
            Ok(b) => b,
            Err(e) => {
                failed.push((syncable.name, format!("could not read local file: {e}")));
                continue;
            }
        };
        let local_hash = crate::config_sync::content_hash(&bytes);
        let there = remote.get(syncable.name).map(String::as_str);
        let chosen = |list: &[String]| list.iter().any(|n| n == syncable.name);
        let plan = if chosen(&resolution.take_local) {
            crate::config_sync::Plan::Push
        } else if chosen(&resolution.keep_remote) && there.is_some_and(|r| r != local_hash) {
            let entry = state.file_mut(&ssh.host, syncable.name);
            entry.kept = there.map(|r| (r.to_string(), local_hash.clone()));
            crate::config_sync::Plan::Kept
        } else {
            crate::config_sync::plan(&local_hash, there, state.file(&ssh.host, syncable.name))
        };
        match plan {
            crate::config_sync::Plan::Push => {
                match ship_config_file(
                    &bulk.lane,
                    &ssh.socket_path,
                    &ssh.host,
                    syncable.name,
                    local,
                    &bytes,
                    false,
                ) {
                    Ok(()) => {
                        let entry = state.file_mut(&ssh.host, syncable.name);
                        entry.pushed = Some(local_hash);
                        entry.kept = None;
                        pushed.push(syncable);
                    }
                    Err(reason) => failed.push((syncable.name, reason)),
                }
            }
            crate::config_sync::Plan::UpToDate => {
                let entry = state.file_mut(&ssh.host, syncable.name);
                entry.pushed = Some(local_hash);
                entry.kept = None;
            }
            crate::config_sync::Plan::Kept => kept.push(syncable.name),
            crate::config_sync::Plan::Conflict => conflicts.push(syncable.name),
        }
    }
    if let Err(e) = state.save(&state_path) {
        log(format!(
            "Config sync: could not record what was pushed ({e})"
        ));
    }
    if !kept.is_empty() {
        log(format!(
            "Config sync: keeping the remote's own {} (as you chose)",
            kept.join(", ")
        ));
    }
    for name in &conflicts {
        log(format!(
            "Config sync: {name} was changed on {host} since croft last pushed it, so it was left alone. \
             `croft sync-config {host} --diff {name}` compares the two; `--take-local {name}` pushes yours, \
             `--keep-remote {name}` keeps theirs",
            host = ssh.host
        ));
    }

    if !pushed.is_empty() {
        // Name the files rather than counting them: "4 files" tells a user
        // nothing about whether the one they just edited went.
        let names: Vec<&str> = pushed.iter().map(|s| s.name).collect();
        log(format!("Config sync: pushed {}", names.join(", ")));
        // A croft already running on the remote applies them within its
        // config watch's interval (`ConfigWatch`, #262); one started later
        // reads them at launch.
        log(format!(
            "Config sync: {} applies on the remote within a few seconds",
            names.join(", ")
        ));
    }
    if !failed.is_empty() {
        let names: Vec<&str> = failed.iter().map(|(n, _)| *n).collect();
        let all_present = names.iter().all(|n| remote.contains_key(*n));
        let remote_note = if all_present {
            "the remote keeps its existing copy"
        } else {
            "the remote will use defaults for missing files"
        };
        let reason = &failed[0].1;
        let msg = format!(
            "Config sync: could not push {} ({reason}; {remote_note})",
            names.join(", ")
        );
        log(msg.clone());
        anyhow::bail!("{msg}");
    }
    Ok(())
}

/// How the user settled config files that differ on the remote (#262):
/// push these anyway, or keep the remote's copy of these.
#[derive(Debug, Default, Clone)]
pub struct SyncResolution {
    pub take_local: Vec<String>,
    pub keep_remote: Vec<String>,
}

/// `croft sync-config <host>` (#262): push the syncable config now, the
/// same way a connect does, or with `diff` set show how the remote's copy
/// of that file differs from the local one. The extensions go along.
pub fn sync_config_now(host: &str, resolution: &SyncResolution, diff: Option<&str>) -> Result<()> {
    for name in resolution
        .take_local
        .iter()
        .chain(&resolution.keep_remote)
        .map(String::as_str)
        .chain(diff)
    {
        if !crate::config_sync::SYNCABLE.iter().any(|s| s.name == name) {
            let names: Vec<&str> = crate::config_sync::SYNCABLE
                .iter()
                .map(|s| s.name)
                .collect();
            anyhow::bail!("{name} is not a synced file ({})", names.join(", "));
        }
    }
    let ssh = SshControl::start(host)?;
    match diff {
        Some(name) => print_config_diff(&ssh, name),
        None => {
            let pushed = push_config_files_checked(&ssh, resolution, &mut |msg| println!("{msg}"));
            push_extensions_now(&ssh.host, &ssh.socket_path, true, &mut |msg| {
                println!("{msg}")
            });
            pushed
        }
    }
}

/// The remote's copy of config file `name`, empty when it has none, read
/// over the control socket at `socket_path`.
pub(super) fn read_remote_config(
    socket_path: &Path,
    host: &str,
    name: &str,
) -> std::io::Result<Vec<u8>> {
    let mut command = ssh_socket_read(
        socket_path,
        host,
        &format!("cat ~/.config/croft/{name} 2>/dev/null"),
    );
    // Waits out "Text file busy", as `read_remote_hashes` does (#2560).
    let out = crate::proc::spawn_retrying_busy(&mut command)
        .and_then(std::process::Child::wait_with_output)?;
    Ok(out.stdout)
}

/// Print a unified diff of the remote's copy of `name` against the local
/// one, remote first, so `+` lines are what a push would bring.
pub(super) fn print_config_diff(ssh: &SshControl, name: &str) -> Result<()> {
    let local = crate::paths::config_dir().join(name);
    let remote = read_remote_config(&ssh.socket_path, &ssh.host, name)?;
    let tmp = scratch_file(name, &remote)?;
    let local_arg = if local.is_file() {
        local
    } else {
        PathBuf::from("/dev/null")
    };
    let status = Command::new("diff")
        .args(["-u", "--label"])
        .arg(format!("{}:{name}", ssh.host))
        .arg("--label")
        .arg(format!("local:{name}"))
        .arg(&tmp)
        .arg(&local_arg)
        .status();
    let _ = std::fs::remove_file(&tmp);
    let status = status?;
    if status.code() == Some(0) {
        println!("{name} is the same on {} and here", ssh.host);
    }
    Ok(())
}

/// A new file holding `bytes` in the temp dir, for `diff` or `rsync` to read. Its name
/// carries the time and a counter as well as the pid, and it is made fresh
/// ([`write_new`]), so a name another local user took first, a planted
/// symlink included, is refused rather than followed (#2794).
pub(super) fn scratch_file(name: &str, bytes: &[u8]) -> std::io::Result<PathBuf> {
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let path = std::env::temp_dir().join(format!(
        "croft-sync-{}-{nanos}-{}-{name}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    write_new(&path, bytes)?;
    Ok(path)
}

/// Write `bytes` to `path`, which must not exist yet: a file, or a symlink to
/// one, already there is an error and is left as it was. Readable by the
/// user only.
fn write_new(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    opts.open(path)?.write_all(bytes)
}

impl SyncExclusions {
    /// The exclusions as of the session start, if they read cleanly.
    pub(super) fn load() -> Self {
        let mut ex = SyncExclusions { known: None };
        ex.update(crate::config_layers::load_merged(None));
        ex
    }

    /// Re-read the exclusions: the latest clean read, or `None` while no
    /// read has been clean. User layers only, as at connect: a workspace
    /// must not decide what leaves the laptop.
    pub(super) fn current(&mut self) -> Option<(Vec<String>, Vec<String>)> {
        self.update(crate::config_layers::load_merged(None));
        self.known.clone()
    }

    pub(super) fn update(&mut self, merged: crate::config_layers::MergedConfig) {
        if merged.warnings.is_empty() {
            self.known = Some((
                merged.prefs.config_sync_excluded_hosts,
                merged.prefs.config_sync_excluded_files,
            ));
        }
    }
}

/// Appends timestamped lines to `~/.cache/croft/config-sync.log`.
pub(super) fn config_sync_log() -> impl FnMut(String) {
    let path = install_log_path().with_file_name("config-sync.log");
    move |line: String| {
        use std::io::Write as _;
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            let secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let _ = writeln!(f, "{secs} {line}");
        }
    }
}

/// Build the rsync that ships one local file to `dest`, routed and paced by
/// the bulk lane so it never queues ahead of the live session's keystrokes.
///
/// Nothing here is binary-specific: `--checksum` makes rsync compare content
/// rather than mtime, so a caller shipping config files (#262) gets
/// push-only-if-different for free and needs no stamp of its own.
pub(super) fn ship_file_rsync_command(
    lane: &crate::remote::bulk::BulkLane,
    interactive_socket: &Path,
    local: &Path,
    dest: &str,
) -> Command {
    let mut rsync = crate::proc::command("rsync");
    rsync.args(["-az", "--checksum"]);
    rsync.args(lane.rsync_throttle_args());
    rsync.arg("-e").arg(lane.rsync_ssh_arg(interactive_socket));
    rsync.arg(local).arg(dest);
    rsync
}

/// Push one config file via `rsync` over the bulk lane, falling back to an
/// atomic SSH stdin pipe (`cat > tmp; mv tmp dest`) when `rsync` is missing
/// or fails on either side (#960).
pub(super) fn ship_config_file(
    lane: &crate::remote::bulk::BulkLane,
    interactive_socket: &Path,
    host: &str,
    name: &str,
    local: &Path,
    bytes: &[u8],
    quiet: bool,
) -> std::result::Result<(), String> {
    let dest = crate::config_sync::remote_dest(host, name);
    let mut rsync = ship_file_rsync_command(lane, interactive_socket, local, &dest);
    if quiet {
        rsync
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
    }
    let rsync_err = match rsync.status() {
        Ok(st) if st.success() => return Ok(()),
        Ok(st) => format!("rsync exited with {st}"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::from("rsync not found"),
        Err(e) => format!("rsync failed: {e}"),
    };
    ship_file_over_ssh(interactive_socket, host, name, bytes, quiet)
        .map_err(|e| format!("{rsync_err}; ssh fallback failed: {e}"))
}

/// Atomic fallback transport for a single config file over the existing SSH
/// control socket when `rsync` is unavailable (#960).
fn ship_file_over_ssh(
    socket: &Path,
    host: &str,
    name: &str,
    bytes: &[u8],
    quiet: bool,
) -> std::io::Result<()> {
    use std::io::Write as _;
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("invalid config file name: {name}"),
        ));
    }
    // `cat` and `mv` are separate commands so `set -e` stops at either one:
    // the left side of an `&&` is exempt from `set -e`, which let a failed
    // write (a full disk) exit zero and leave its temporary file behind.
    // The cleanup trap is cleared only once the file is in place.
    let script = format!(
        "set -e; mkdir -p \"$HOME/.config/croft\"; \
         tmp=\"$HOME/.config/croft/.croft-sync-$$-{name}\"; \
         trap 'rm -f \"$tmp\"' EXIT; \
         cat > \"$tmp\"; \
         mv -f \"$tmp\" \"$HOME/.config/croft/{name}\"; \
         trap - EXIT"
    );
    let mut cmd = ssh_socket_command(socket, false);
    cmd.arg(host)
        .arg(script)
        .stdin(Stdio::piped())
        .stdout(Stdio::null());
    if quiet {
        cmd.stderr(Stdio::null());
    } else {
        cmd.stderr(Stdio::piped());
    }
    let mut child = crate::proc::spawn_retrying_busy(&mut cmd)?;
    let write_res = if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(bytes)
    } else {
        Ok(())
    };
    let out = child.wait_with_output()?;
    if out.status.success() {
        write_res?;
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    let msg = if stderr.is_empty() {
        format!("ssh exited with {}", out.status)
    } else {
        stderr
    };
    Err(std::io::Error::other(msg))
}

#[cfg(all(test, unix))]
mod scratch_tests {
    use super::*;

    /// #2794: a name someone else took first, here a symlink to a file of the
    /// user's, is refused and its target left as it was; a fresh name is
    /// written, readable by the user only.
    #[test]
    fn a_scratch_file_never_follows_a_planted_symlink() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let victim = dir.path().join("victim");
        std::fs::write(&victim, "keep").unwrap();
        let planted = dir.path().join("croft-sync-planted");
        std::os::unix::fs::symlink(&victim, &planted).unwrap();
        let refused = write_new(&planted, b"remote config").unwrap_err();
        assert_eq!(refused.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");

        let fresh = dir.path().join("croft-sync-fresh");
        write_new(&fresh, b"remote config").unwrap();
        assert_eq!(std::fs::read(&fresh).unwrap(), b"remote config");
        let mode = std::fs::metadata(&fresh).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);

        let a = scratch_file("croft.toml", b"x").unwrap();
        let b = scratch_file("croft.toml", b"y").unwrap();
        assert_ne!(a, b, "each diff gets a name of its own");
        let _ = std::fs::remove_file(a);
        let _ = std::fs::remove_file(b);
    }

    /// #960: when `rsync` is unavailable (exit 127), `ship_config_file` falls
    /// back to atomic SSH stdin piping and streams the file's bytes; when both
    /// transports fail, the error names both causes instead of hiding them.
    #[test]
    fn config_sync_falls_back_to_ssh_pipe_without_rsync_and_reports_failures() {
        let dir = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let local = dir.path().join("keybindings.json");
        let payload = br#"[{"key":"ctrl+s","command":"save"}]"#;
        std::fs::write(&local, payload).unwrap();
        let captured = dir.path().join("ssh-body.json");
        let args_log = dir.path().join("ssh-args.txt");

        let bin_path = bin.path().to_path_buf();
        let local_c = local.clone();
        let captured_c = captured.clone();
        let args_log_c = args_log.clone();
        let ok_res = std::thread::spawn(move || {
            crate::proc::stand_in_script(&bin_path, "rsync", "exit 127\n");
            crate::proc::stand_in_script(
                &bin_path,
                "ssh",
                &format!(
                    "printf '%s\\n' \"$*\" > '{}'\ncat > '{}'\n",
                    args_log_c.display(),
                    captured_c.display()
                ),
            );
            let lane = crate::remote::bulk::BulkLane::new(
                crate::remote::bulk::LaneMode::SharedMux,
                crate::remote::bulk::BWLIMIT_FLOOR_KBPS,
            );
            ship_config_file(
                &lane,
                Path::new("/tmp/fake.ctl"),
                "devbox",
                "keybindings.json",
                &local_c,
                payload,
                false,
            )
        })
        .join()
        .unwrap();
        assert!(ok_res.is_ok(), "ssh fallback must succeed: {ok_res:?}");
        assert_eq!(std::fs::read(&captured).unwrap(), payload);
        let ssh_args = std::fs::read_to_string(&args_log).unwrap();
        assert!(
            ssh_args.contains("keybindings.json") && ssh_args.contains("mv -f"),
            "fallback must atomically move temp file into ~/.config/croft: {ssh_args}"
        );

        // Negative: when both rsync and ssh fail, error reports both causes.
        let bin2 = tempfile::tempdir().unwrap();
        let bin2_path = bin2.path().to_path_buf();
        let local2 = local.clone();
        let err = std::thread::spawn(move || {
            crate::proc::stand_in_script(&bin2_path, "rsync", "exit 127\n");
            crate::proc::stand_in_script(
                &bin2_path,
                "ssh",
                "echo 'permission denied' >&2\nexit 1\n",
            );
            let lane = crate::remote::bulk::BulkLane::new(
                crate::remote::bulk::LaneMode::SharedMux,
                crate::remote::bulk::BWLIMIT_FLOOR_KBPS,
            );
            ship_config_file(
                &lane,
                Path::new("/tmp/fake.ctl"),
                "devbox",
                "keybindings.json",
                &local2,
                payload,
                false,
            )
        })
        .join()
        .unwrap()
        .unwrap_err();
        assert!(
            err.contains("rsync") && err.contains("permission denied"),
            "failure must name both rsync and ssh error: {err}"
        );
    }

    /// #960: the fallback's remote script, run for real by a stand-in `ssh`,
    /// replaces the file when the write succeeds, and when the write fails
    /// (a full disk: `cat` writes part of the file, then exits non-zero) it
    /// reports the failure, leaves the old copy in place and removes its
    /// temporary file. A failed `cat` on the left of `&&` used to exit zero,
    /// so the file was recorded as pushed although it never arrived.
    #[test]
    fn config_sync_ssh_fallback_reports_a_failed_remote_write() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let croft_dir = home.join(".config/croft");
        std::fs::create_dir_all(&croft_dir).unwrap();
        let dest = croft_dir.join("keybindings.json");
        std::fs::write(&dest, b"old").unwrap();
        let local = dir.path().join("keybindings.json");
        let payload = br#"[{"key":"ctrl+s","command":"save"}]"#;
        std::fs::write(&local, payload).unwrap();
        let leftovers = |dir: &Path| -> Vec<String> {
            std::fs::read_dir(dir)
                .unwrap()
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.starts_with(".croft-sync-"))
                .collect()
        };

        // `failing_cat`: whether the remote's `cat` fails mid-write.
        let ship = |failing_cat: bool| {
            let bin = tempfile::tempdir().unwrap();
            let remote_bin = tempfile::tempdir().unwrap();
            let (bin_path, remote_bin_path) =
                (bin.path().to_path_buf(), remote_bin.path().to_path_buf());
            let (home, local) = (home.clone(), local.clone());
            std::thread::spawn(move || {
                crate::proc::stand_in_script(&bin_path, "rsync", "exit 127\n");
                if failing_cat {
                    crate::proc::stand_in_script(&remote_bin_path, "cat", "printf part\nexit 1\n");
                }
                // The remote: run the script ssh was given (its last
                // argument) in a shell whose home is the test's.
                crate::proc::stand_in_script(
                    &bin_path,
                    "ssh",
                    &format!(
                        "for a; do last=$a; done\n\
                         HOME='{}' PATH='{}':\"$PATH\" exec /bin/sh -c \"$last\"\n",
                        home.display(),
                        remote_bin_path.display()
                    ),
                );
                let lane = crate::remote::bulk::BulkLane::new(
                    crate::remote::bulk::LaneMode::SharedMux,
                    crate::remote::bulk::BWLIMIT_FLOOR_KBPS,
                );
                ship_config_file(
                    &lane,
                    Path::new("/tmp/fake.ctl"),
                    "devbox",
                    "keybindings.json",
                    &local,
                    payload,
                    false,
                )
            })
            .join()
            .unwrap()
        };

        let failed = ship(true);
        assert!(
            failed.is_err(),
            "a failed remote write must fail: {failed:?}"
        );
        assert_eq!(std::fs::read(&dest).unwrap(), b"old", "old copy kept");
        assert_eq!(leftovers(&croft_dir), Vec::<String>::new(), "temp removed");

        let shipped = ship(false);
        assert!(shipped.is_ok(), "a full write must succeed: {shipped:?}");
        assert_eq!(std::fs::read(&dest).unwrap(), payload);
        assert_eq!(leftovers(&croft_dir), Vec::<String>::new(), "temp moved");
    }
}

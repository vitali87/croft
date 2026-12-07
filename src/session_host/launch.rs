//! Attaching to a session or starting one first: the detached server's command line and
//! its spawn, and ending a stale server.

use super::*;

/// dtach `-A` semantics: attach the session on `socket` if it is alive,
/// otherwise spawn a detached server for `inner` first, then attach.
pub fn attach_or_create(socket: &Path, workspace: Option<&Path>, inner: &[String]) -> Result<i32> {
    attach_or_create_with_mode(socket, workspace, inner, false)
}

/// Same as [`attach_or_create`], with `ephemeral = true` so closing the local
/// terminal window without an explicit detach (`Cmd+K Shift+Q`) ends the
/// inner croft cleanly instead of leaving a detached session running.
pub fn attach_or_create_ephemeral(
    socket: &Path,
    workspace: Option<&Path>,
    inner: &[String],
) -> Result<i32> {
    attach_or_create_with_mode(socket, workspace, inner, true)
}

/// Attach directly to an already-running session host (used by `croft attach
/// --session <id>` to reattach to detached per-window or workspace sessions).
/// Defers restart metadata/mode inspection until `[R] restart session` is
/// actually requested so normal attachment adds zero pre-first-frame I/O.
pub fn attach_existing(socket: &Path) -> Result<i32> {
    if !crate::session::is_alive(socket) {
        anyhow::bail!("session on {} is no longer running", socket.display());
    }
    match attach_client(socket)? {
        PumpOutcome::Exit(code) => Ok(code),
        PumpOutcome::RestartRequested => {
            let workspace = crate::session::read_meta(socket).map(|m| m.workspace);
            let ephemeral = running_host_ephemeral(socket);
            kill_stale_server(socket);
            let Some(ws) = workspace else {
                anyhow::bail!(
                    "stopped stale session on {}, but its workspace metadata was missing so it could not be respawned automatically",
                    socket.display()
                );
            };
            let croft = std::env::current_exe().context("resolving croft binary path")?;
            let mut inner = vec![croft.to_string_lossy().into_owned()];
            if crate::session::is_window_session_socket(socket) {
                inner.push(String::from("--inner-hosted"));
            }
            inner.push(ws.to_string_lossy().into_owned());
            attach_or_create_with_mode(socket, Some(&ws), &inner, ephemeral)
        }
        PumpOutcome::HostSwapped | PumpOutcome::Detached | PumpOutcome::Disconnected => Ok(0),
    }
}

/// Whether a `session-host` command line carries `--ephemeral` before `--`.
pub(super) fn host_command_is_ephemeral(cmd: &str) -> bool {
    let host_args = cmd.split(" -- ").next().unwrap_or(cmd);
    host_args.split_whitespace().any(|tok| tok == "--ephemeral")
}

/// Inspect the live `session-host` process serving `socket` to preserve its
/// exact `ephemeral` mode across a version-mismatch restart (a persistent
/// per-window session uses the same socket naming as an ephemeral one).
fn running_host_ephemeral(socket: &Path) -> bool {
    let me = std::process::id();
    let socket_str = socket.to_string_lossy();
    let Ok(out) = std::process::Command::new("ps")
        .args(["-eo", "pid=,command="])
        .output()
    else {
        return false;
    };
    String::from_utf8_lossy(&out.stdout).lines().any(|line| {
        let line = line.trim_start();
        let Some((pid, cmd)) = line.split_once(' ') else {
            return false;
        };
        let Ok(pid) = pid.parse::<u32>() else {
            return false;
        };
        pid != me
            && cmd.contains("session-host")
            && cmd.contains(socket_str.as_ref())
            && host_command_is_ephemeral(cmd)
    })
}

fn attach_or_create_with_mode(
    socket: &Path,
    workspace: Option<&Path>,
    inner: &[String],
    ephemeral: bool,
) -> Result<i32> {
    loop {
        if !crate::session::is_alive(socket) {
            spawn_detached_server_with_mode(socket, workspace, inner, ephemeral)?;
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut poll_ms = 2u64;
            while !crate::session::is_alive(socket) {
                if Instant::now() > deadline {
                    anyhow::bail!("session host did not start on {}", socket.display());
                }
                std::thread::sleep(Duration::from_millis(poll_ms));
                poll_ms = (poll_ms * 2).min(25);
            }
        }
        match attach_client(socket)? {
            PumpOutcome::Exit(code) => return Ok(code),
            // The user chose R on the version-mismatch banner (#53): kill
            // the stale server and loop — the respawn above starts a server
            // of THIS binary's version, so the next attach matches.
            PumpOutcome::RestartRequested => {
                kill_stale_server(socket);
            }
            // attach_client resolves swap handovers internally and returns
            // Exit when reconnection is exhausted; this arm is exhaustiveness
            // only.
            PumpOutcome::HostSwapped => return Ok(0),
            // attach_client reports both as Exit(0) after restoring the
            // terminal; exhaustiveness only.
            PumpOutcome::Detached | PumpOutcome::Disconnected => return Ok(0),
        }
    }
}

/// Terminate this session's server: candidates come from one `ps` listing
/// (portable to macOS, which has no /proc), gated by LITERAL substring
/// checks — the command line must name both `session-host` and this exact
/// socket path — so an attached client, a shell that echoed the path, or a
/// regex metacharacter in the path can never widen the match the way a
/// bare `pgrep -f <path>` did. SIGTERM first; a server still alive at the
/// deadline gets SIGKILL (its inner croft sees the PTY master close and
/// exits). The socket and sidecars are unlinked only once the server is
/// actually dead — unlinking a live server's socket would orphan it and
/// its inner croft forever, invisible to every future attach.
pub(super) fn kill_stale_server(socket: &Path) {
    let me = std::process::id();
    let socket_str = socket.to_string_lossy();
    let candidates = |socket_str: &str| -> Vec<u32> {
        let Ok(out) = std::process::Command::new("ps")
            .args(["-eo", "pid=,command="])
            .output()
        else {
            return Vec::new();
        };
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|line| {
                let line = line.trim_start();
                let (pid, cmd) = line.split_once(' ')?;
                let pid: u32 = pid.parse().ok()?;
                (pid != me && cmd.contains("session-host") && cmd.contains(socket_str))
                    .then_some(pid)
            })
            .collect()
    };
    for (sig, wait) in [
        (libc::SIGTERM, Duration::from_secs(5)),
        (libc::SIGKILL, Duration::from_secs(2)),
    ] {
        let pids = candidates(&socket_str);
        if pids.is_empty() && !crate::session::is_alive(socket) {
            break;
        }
        for pid in pids {
            unsafe {
                libc::kill(pid as libc::pid_t, sig);
            }
        }
        let deadline = Instant::now() + wait;
        while crate::session::is_alive(socket) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(25));
        }
        if !crate::session::is_alive(socket) {
            break;
        }
    }
    if !crate::session::is_alive(socket) {
        let _ = std::fs::remove_file(socket);
        let _ = std::fs::remove_file(presence_path(socket));
        let _ = std::fs::remove_file(stale_marker_path(socket));
        let _ = std::fs::remove_file(host_version_path(socket));
        crate::session::remove_meta(socket);
    }
}

/// The argv (after the croft binary itself) that runs a detached server for
/// `inner`. Pure so it can be unit-tested.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn detached_server_argv(
    socket: &Path,
    workspace: Option<&Path>,
    inner: &[String],
) -> Vec<String> {
    detached_server_argv_with_mode(socket, workspace, inner, false)
}

pub(super) fn detached_server_argv_with_mode(
    socket: &Path,
    workspace: Option<&Path>,
    inner: &[String],
    ephemeral: bool,
) -> Vec<String> {
    let mut argv = vec![
        String::from("session-host"),
        String::from("--serve"),
        String::from("--socket"),
        socket.to_string_lossy().into_owned(),
    ];
    if let Some(ws) = workspace {
        argv.push(String::from("--workspace"));
        argv.push(ws.to_string_lossy().into_owned());
    }
    if ephemeral {
        argv.push(String::from("--ephemeral"));
    }
    argv.push(String::from("--"));
    argv.extend(inner.iter().cloned());
    argv
}

pub(super) fn spawn_detached_server_with_mode(
    socket: &Path,
    workspace: Option<&Path>,
    inner: &[String],
    ephemeral: bool,
) -> Result<()> {
    let exe = std::env::current_exe().context("resolving croft binary path")?;
    let mut cmd = std::process::Command::new(exe);
    cmd.args(detached_server_argv_with_mode(
        socket, workspace, inner, ephemeral,
    ));
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // New session so the server survives this client's terminal closing;
    // exactly the role dtach's forked server plays.
    #[cfg(unix)]
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    cmd.spawn().context("spawning session host")?;
    Ok(())
}

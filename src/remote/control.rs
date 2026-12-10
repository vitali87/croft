//! The SSH control master a remote session runs over: starting or adopting it, the
//! commands sent through its socket, and the socket's private directory.

use super::*;

/// Hand-off bundle for an already-established SSH ControlMaster, used by
/// the in-TUI password dialog to avoid re-prompting the user when the
/// post-quit flow takes over the connection.
#[derive(Clone)]
pub struct AdoptedMaster {
    pub host: String,
    pub socket_dir: PathBuf,
    pub socket_path: PathBuf,
}

/// Close a handed-off control master that nothing will use, ending its ssh
/// process and removing its socket's directory: an install that could not
/// start (#2605), or one that failed (#2610).
///
/// Both happen while croft's screen is up, so ssh's streams go nowhere:
/// inherited, its "Exit request sent." (or, with the master already gone,
/// "Control socket connect(…)") landed on top of croft's screen (#2715).
/// Dropping an [`SshControl`] keeps them, for the command-line paths that
/// run with croft's screen torn down.
pub fn close_master(a: AdoptedMaster) {
    let _ = Ssh::control(&a.socket_path, "exit")
        .arg(&a.host)
        .quiet()
        .into_command()
        .status();
    let _ = std::fs::remove_dir_all(&a.socket_dir);
}

/// `ssh -S <socket> -O exit <host>`: ask the master behind `socket` to end.
fn exit_request(socket_path: &Path, host: &str) -> Command {
    Ssh::control(socket_path, "exit").arg(host).into_command()
}

impl SshControl {
    pub fn adopt(a: AdoptedMaster) -> Self {
        Self {
            host: a.host,
            socket_dir: a.socket_dir,
            socket_path: a.socket_path,
        }
    }

    pub(super) fn start(host: &str) -> Result<Self> {
        let socket_dir = ssh_control_dir()?;
        let socket_path = socket_dir.join("ctl");
        // Each connect attempt is bounded, so a reconnect against a host that
        // is still asleep/offline fails fast instead of hanging, and the
        // master tears itself down promptly once the link goes away.
        // The wait ends early on a signal `RemoteSignalGuard` caught (#1006):
        // a `kill` or a closed terminal reaches croft, not always this ssh,
        // which may sit at a password prompt for good.
        let waited = Ssh::session_master(&socket_path)
            .arg(host)
            .into_command()
            .spawn()
            .context("starting SSH control connection")
            .and_then(|mut child| super::session::wait_child_or_signal(&mut child));
        let status = match waited {
            Ok(super::session::ChildWait::Exited(status)) => status,
            Ok(super::session::ChildWait::Signaled(_)) => {
                // The master may have gone to the background just as the
                // signal landed: close it rather than leave it running.
                if socket_path.exists() {
                    let _ = exit_request(&socket_path, host).status();
                }
                let _ = std::fs::remove_dir_all(&socket_dir);
                anyhow::bail!("connecting to {host} was interrupted");
            }
            Err(e) => {
                let _ = std::fs::remove_dir_all(&socket_dir);
                return Err(e);
            }
        };
        if !status.success() {
            let _ = std::fs::remove_dir_all(&socket_dir);
            anyhow::bail!("ssh control connection exited with {status}");
        }
        Ok(Self {
            host: host.to_string(),
            socket_dir,
            socket_path,
        })
    }

    pub(super) fn command(&self) -> Command {
        ssh_socket_command(&self.socket_path, false)
    }

    /// Keep the master open while the returned hold lives (#1006).
    ///
    /// The session master closes itself once it has had no client for
    /// `ControlPersist` (60 s), so a master croft no longer runs for does not
    /// stay logged in. Croft itself can leave it idle that long, though: a
    /// first install downloads or cross-builds locally, or waits on the
    /// user's answer, before its next command, and that command could then
    /// only log in afresh, without a prompt, which a password host refuses.
    /// The hold is one client through the master that reads its input until
    /// croft closes it: when the hold drops, or when croft dies however it
    /// dies, the client ends and the master's countdown starts.
    ///
    /// It returns once the client is attached. A master that has gone gives
    /// a hold that keeps nothing open.
    pub(super) fn hold(&self) -> MasterHold {
        use std::io::BufRead as _;
        let mut command = ssh_socket_command(&self.socket_path, false);
        command
            .arg(&self.host)
            .arg(HOLD_SCRIPT)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        // Its own process group: the Ctrl+C typed at a build or a prompt is
        // for those, not for the client keeping the master open.
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        let Ok(mut child) = command.spawn() else {
            return MasterHold(None);
        };
        // The remote's first line says the client is attached. Nothing comes
        // when it could not be: then it has already ended.
        let mut line = String::new();
        let attached = child.stdout.take().is_some_and(|out| {
            std::io::BufReader::new(out)
                .read_line(&mut line)
                .is_ok_and(|n| n > 0)
        });
        if !attached {
            let _ = child.kill();
            let _ = child.wait();
            return MasterHold(None);
        }
        MasterHold(Some(child))
    }

    /// A command for the background install path, which runs while the user is
    /// already attached. See [`ssh_socket_command`] for why `-n` is
    /// load-bearing here.
    pub(super) fn background_command(&self) -> Command {
        ssh_socket_command(&self.socket_path, true)
    }

    /// A background command that runs `script` on the remote, with the
    /// destination host where ssh expects it: BEFORE the command.
    ///
    /// Every caller needs that ordering and one of them omitted it, which does
    /// not fail loudly - ssh reads the first non-flag argument as the
    /// destination, so `mkdir -p ~/.config/croft` became the hostname, the
    /// connection failed, and the feature above it silently did nothing. The
    /// ordering lives here now so a caller cannot get it wrong.
    pub(super) fn background_shell(&self, script: &str) -> Command {
        let mut command = self.background_command();
        command.arg(&self.host).arg(script);
        command
    }
}

/// A background command whose output croft reads: `script` on `host` over
/// the control socket.
pub(super) fn ssh_socket_read(socket_path: &Path, host: &str, script: &str) -> Command {
    let mut command = ssh_socket_command(socket_path, true);
    // Background commands null all three streams; a reader needs stdout
    // back, or `output()` hands it an empty string (#1247).
    command.arg(host).arg(script).stdout(Stdio::piped());
    command
}

/// Build an ssh invocation over an existing control socket.
///
/// `background` marks a command that runs *while the remote session owns the
/// terminal*. Such a command must not touch any of the three standard streams:
/// ssh forwards the caller's stdin to the remote unless `-n` is given, so
/// without it two processes read() the same tty and every keystroke reaches
/// exactly one of them, and inherited stderr writes ssh diagnostics straight
/// onto the alt screen. The interactive session is the one caller that must
/// keep the terminal, so it passes `false`.
pub(super) fn ssh_socket_command(socket_path: &Path, background: bool) -> Command {
    let client = Ssh::client(socket_path);
    if background {
        client.background().into_command()
    } else {
        client.into_command()
    }
}

/// What a [`MasterHold`]'s client runs on the remote: a line to say it is
/// attached, then nothing until its input closes.
const HOLD_SCRIPT: &str = "echo; cat >/dev/null";

/// A client keeping an [`SshControl`]'s master open ([`SshControl::hold`]).
pub(super) struct MasterHold(Option<std::process::Child>);

#[cfg(test)]
impl MasterHold {
    /// The attached client's process id, when one is attached.
    pub(super) fn attached_pid(&self) -> Option<u32> {
        self.0.as_ref().map(std::process::Child::id)
    }

    /// Whether the attached client is still running.
    pub(super) fn still_attached(&mut self) -> bool {
        self.0
            .as_mut()
            .is_some_and(|child| matches!(child.try_wait(), Ok(None)))
    }
}

impl Drop for MasterHold {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for SshControl {
    fn drop(&mut self) {
        let _ = exit_request(&self.socket_path, &self.host).status();
        let _ = std::fs::remove_dir_all(&self.socket_dir);
    }
}

/// Run `cmd` on the remote over the existing master socket (no second auth, no
/// nested master). Used for the relay inbox bookkeeping (`mkdir`, sentinel
/// writes). Returns whether it exited zero.
pub(super) fn ssh_exec(host: &str, socket: &Path, cmd: &str) -> bool {
    Ssh::bare_client(socket)
        .arg(host)
        .arg(cmd)
        .quiet()
        .into_command()
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Create a fresh, owner-only directory for an SSH control socket and
/// return it. Created here, in one step, rather than named and later
/// `create_dir_all`ed: the name is predictable in a shared `/tmp`, and
/// `create_dir_all` accepted a directory another local user had made first,
/// who could then plant a `ctl` that reads as "authenticated" or swap in a
/// socket of their own. The create fails if the name already exists.
pub fn ssh_control_dir() -> Result<PathBuf> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .context("system clock before unix epoch")?
        .as_millis();
    // A counter too: two calls in one millisecond must not collide now that
    // an existing name is an error.
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("croft-ssh-{}-{now}-{seq}", std::process::id()));
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(&dir)
        .with_context(|| format!("creating {}", dir.display()))?;
    Ok(dir)
}

#[cfg(test)]
pub(super) fn ssh_control_socket_path_for_test(dir: &Path) -> PathBuf {
    dir.join("ctl")
}

//! An explicit terminal handoff for signing (#1387). Git still runs with
//! closed stdin and without a controlling tty. Only the signing process
//! tree gets the pinentry address, while the UI has yielded that terminal.

use super::Git;
use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::io::{self, IsTerminal};
use std::path::Path;
use std::process::{Command, Output};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

#[derive(Clone)]
pub struct Terminal {
    tty: OsString,
    requests: Sender<Request>,
}

pub struct Request {
    ready: Sender<()>,
    finished: Receiver<()>,
    cancel: Arc<AtomicBool>,
}

impl Request {
    /// Called only after Croft has left raw mode. Dropping the worker's
    /// sender ends the wait on every path, including spawn errors. Ctrl+C
    /// caught by `interrupts` stops the signer, as the prompt's Cancel does.
    pub fn grant_and_wait(self, interrupts: &Interrupts) {
        if self.ready.send(()).is_err() {
            return;
        }
        while let Err(RecvTimeoutError::Timeout) =
            self.finished.recv_timeout(Duration::from_millis(20))
        {
            if interrupts.cancelled() {
                self.cancel.store(true, Ordering::Release);
            }
        }
    }
}

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_interrupt(_: libc::c_int) {
    INTERRUPTED.store(true, Ordering::Release);
}

extern "C" fn on_suspend(_: libc::c_int) {}

/// Outside raw mode the terminal turns Ctrl+C, Ctrl+\ and Ctrl+Z into
/// signals for its foreground process group. That is Croft, because Git and
/// pinentry run in sessions of their own, so the default actions would kill
/// or stop the editor behind the prompt. Hold this while the terminal is
/// lent: the first two ask for a cancel, Ctrl+Z does nothing.
pub struct Interrupts {
    previous: [(libc::c_int, libc::sigaction); 3],
}

impl Interrupts {
    pub fn catch() -> Self {
        INTERRUPTED.store(false, Ordering::Release);
        // Handlers rather than SIG_IGN, which a child started meanwhile
        // would inherit.
        let previous = [
            (libc::SIGINT, on_interrupt as extern "C" fn(libc::c_int)),
            (libc::SIGQUIT, on_interrupt),
            (libc::SIGTSTP, on_suspend),
        ]
        .map(|(signal, handler)| {
            // SAFETY: both structs are plain data that sigaction reads or
            // fills, and the handlers only touch an atomic.
            unsafe {
                let mut action: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction = handler as *const () as usize;
                action.sa_flags = libc::SA_RESTART;
                libc::sigemptyset(&mut action.sa_mask);
                let mut old: libc::sigaction = std::mem::zeroed();
                libc::sigaction(signal, &action, &mut old);
                (signal, old)
            }
        });
        Self { previous }
    }

    fn cancelled(&self) -> bool {
        INTERRUPTED.load(Ordering::Acquire)
    }
}

impl Drop for Interrupts {
    fn drop(&mut self) {
        for (signal, old) in &self.previous {
            // SAFETY: `old` is the action sigaction returned in `catch`.
            unsafe {
                libc::sigaction(*signal, old, std::ptr::null_mut());
            }
        }
    }
}

/// The worker's side of a granted terminal, given back when dropped.
#[derive(Debug)]
struct Lease {
    _finished: Sender<()>,
    cancel: Arc<AtomicBool>,
}

thread_local! {
    // Each Source Control operation gets a fresh worker. Other threads
    // (status, diff, fetch, hooks in other workspaces) have no such route.
    static TERMINAL: OnceCell<Terminal> = const { OnceCell::new() };
}

impl Terminal {
    /// A stale GPG_TTY can point at a different window, especially after
    /// reattaching a session. Never send a prompt to somebody else's tty.
    pub fn current() -> Option<(Self, Receiver<Request>)> {
        use std::os::fd::AsFd;
        use std::os::unix::fs::MetadataExt;
        let tty = std::env::var_os("GPG_TTY")?;
        if !Path::new(&tty).starts_with("/dev") {
            return None;
        }
        if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            return None;
        }
        let input = std::fs::File::from(io::stdin().as_fd().try_clone_to_owned().ok()?);
        let device = std::fs::metadata(&tty).ok()?;
        if !std::os::unix::fs::FileTypeExt::is_char_device(&device.file_type())
            || input.metadata().ok()?.rdev() != device.rdev()
        {
            return None;
        }
        let (requests, rx) = mpsc::channel();
        Some((Self { tty, requests }, rx))
    }

    pub fn install_for_worker(self) {
        TERMINAL.with(|slot| {
            let _ = slot.set(self);
        });
    }

    fn acquire(&self) -> io::Result<Lease> {
        let (ready, wait) = mpsc::channel();
        let (lease, finished) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancelled = || io::Error::other("signing cancelled before the terminal was available");
        self.requests
            .send(Request {
                ready,
                finished,
                cancel: cancel.clone(),
            })
            .map_err(|_| cancelled())?;
        wait.recv().map_err(|_| cancelled())?;
        Ok(Lease {
            _finished: lease,
            cancel,
        })
    }

    fn run(&self, root: &Path, mut command: Command) -> io::Result<Output> {
        use std::os::unix::fs::PermissionsExt;
        let (key, program) = match config(root, "gpg.format")?
            .as_deref()
            .and_then(OsStr::to_str)
        {
            Some("ssh") => return command.output(),
            Some("x509") => (
                "gpg.x509.program",
                config(root, "gpg.x509.program")?.unwrap_or_else(|| "gpgsm".into()),
            ),
            _ => (
                "gpg.openpgp.program",
                openpgp_program(root)?.unwrap_or_else(|| "gpg".into()),
            ),
        };
        let scratch = Scratch(crate::paths::create_fresh_private_scratch("croft-sign")?);
        let dir = scratch.0.clone();
        let wrapper = dir.join("sign");
        std::fs::write(&wrapper, SIGNER)?;
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700))?;
        // Extend Git's per-invocation configuration without rewriting the
        // repository, or losing any inherited command-line settings.
        let count = std::env::var("GIT_CONFIG_COUNT").unwrap_or_default();
        let count = if count.is_empty() {
            0
        } else {
            count.parse::<u32>().map_err(io::Error::other)?
        };
        command
            .env("GIT_CONFIG_COUNT", (u64::from(count) + 1).to_string())
            .env(format!("GIT_CONFIG_KEY_{count}"), key)
            .env(format!("GIT_CONFIG_VALUE_{count}"), &wrapper)
            .env("CROFT_SIGN_DIR", &dir)
            .env("CROFT_SIGN_PROGRAM", program);

        // Git can run hooks on either side of signing and can sign several
        // commits during a rebase. Each invocation waits for its own grant.
        std::thread::scope(|scope| {
            let git = scope.spawn(move || command.output());
            let mut signing = None;
            let served = self.serve_signers(&dir, &mut signing, || git.is_finished());
            if served.is_err() {
                // The wrapper may still wait for a grant that won't come,
                // and Git for the wrapper. End both waits.
                drop(scratch);
                if let Some(signing) = &signing {
                    signing.stop_wrapper();
                }
            }
            drop(signing);
            let output = git
                .join()
                .map_err(|_| io::Error::other("Git worker stopped"))?;
            served.and(output)
        })
    }

    /// Lend the terminal to each signer Git starts, until `git_done`.
    fn serve_signers(
        &self,
        dir: &Path,
        signing: &mut Option<Signing>,
        git_done: impl Fn() -> bool,
    ) -> io::Result<()> {
        let request = dir.join("request");
        let ready = dir.join("ready");
        let pending = dir.join("pending");
        let finished = dir.join("finished");
        while !git_done() {
            if let Some(current) = signing {
                if current.may_end(finished.exists()) {
                    *signing = None;
                    std::fs::remove_file(&finished)?;
                }
            } else if request.exists() {
                let wrapper = std::fs::read_to_string(&request)?;
                let wrapper = wrapper.trim().parse().map_err(io::Error::other)?;
                let current = signing.insert(Signing::new(wrapper));
                std::fs::remove_file(&request)?;
                current.lease = Some(self.acquire()?);
                std::fs::write(&pending, self.tty.as_encoded_bytes())?;
                std::fs::rename(&pending, &ready)?;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        Ok(())
    }
}

/// How long a cancelled signer has to end by itself before it is killed.
const CANCEL_GRACE: Duration = Duration::from_secs(2);
/// How long to wait after that for killed processes to disappear.
const KILL_GRACE: Duration = Duration::from_secs(1);

/// One run of the wrapper, from its request until the terminal is back.
struct Signing {
    wrapper: libc::pid_t,
    /// Git's process group, which the signer shares, and who was in it
    /// before the signer started: Git, and what its hooks left running.
    group: libc::pid_t,
    before: BTreeSet<libc::pid_t>,
    lease: Option<Lease>,
    cancelled_at: Option<Instant>,
    last_signal: Option<Instant>,
}

impl Signing {
    fn new(wrapper: libc::pid_t) -> Self {
        let processes = processes();
        // SAFETY: getpgrp takes nothing and cannot fail.
        let own = unsafe { libc::getpgrp() };
        let group = processes
            .get(&wrapper)
            .map(|process| process.group)
            .filter(|group| *group != own)
            .unwrap_or(0);
        let before = processes
            .iter()
            .filter(|(pid, process)| process.group == group && **pid != wrapper)
            .map(|(pid, _)| *pid)
            .collect();
        Self {
            wrapper,
            group,
            before,
            lease: None,
            cancelled_at: None,
            last_signal: None,
        }
    }

    /// Whether Croft can have the terminal back. Carries out a cancel, which
    /// ends only once the signer and everything it started are gone: asked
    /// first, killed after [`CANCEL_GRACE`], so no signer can keep it.
    fn may_end(&mut self, finished: bool) -> bool {
        let cancel = self
            .lease
            .as_ref()
            .is_some_and(|lease| lease.cancel.load(Ordering::Acquire));
        if !cancel {
            return finished;
        }
        let since = self.cancelled_at.get_or_insert_with(Instant::now).elapsed();
        if self
            .last_signal
            .is_some_and(|last| last.elapsed() < Duration::from_millis(100))
        {
            return false;
        }
        self.last_signal = Some(Instant::now());
        // Listed afresh each time: a signer can start another process while
        // it is being cancelled.
        let left = self.signer_processes();
        if finished && (left.is_empty() || since > CANCEL_GRACE + KILL_GRACE) {
            return true;
        }
        let signal = if since < CANCEL_GRACE {
            libc::SIGTERM
        } else {
            libc::SIGKILL
        };
        for pid in left {
            signal_process(pid, signal);
        }
        false
    }

    /// Everything the signer started. A script around gpg can end before
    /// gpg does, which leaves gpg without a parent below the wrapper but
    /// still in Git's process group.
    fn signer_processes(&self) -> Vec<libc::pid_t> {
        let processes = processes();
        let from_signer = |pid: libc::pid_t| {
            let mut at = pid;
            for _ in 0..processes.len() {
                if self.before.contains(&at) || at == self.wrapper {
                    return false;
                }
                match processes.get(&at) {
                    Some(process) if process.parent == self.wrapper => return true,
                    Some(process) => at = process.parent,
                    None => break,
                }
            }
            self.group != 0 && processes[&pid].group == self.group
        };
        processes
            .keys()
            .copied()
            .filter(|pid| from_signer(*pid))
            .collect()
    }

    fn stop_wrapper(&self) {
        for pid in self.signer_processes() {
            signal_process(pid, libc::SIGTERM);
        }
        signal_process(self.wrapper, libc::SIGTERM);
    }
}

fn signal_process(pid: libc::pid_t, signal: libc::c_int) {
    // 0 and negative numbers name whole process groups.
    if pid > 1 {
        // SAFETY: kill takes two integers and touches no memory.
        unsafe { libc::kill(pid, signal) };
    }
}

struct Process {
    parent: libc::pid_t,
    group: libc::pid_t,
}

/// Every running process, from one `ps` listing, which macOS has too.
fn processes() -> BTreeMap<libc::pid_t, Process> {
    let Ok(out) = crate::proc::command("ps")
        .args(["-A", "-o", "pid=,ppid=,pgid="])
        .output()
    else {
        return BTreeMap::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace().map(|field| field.parse().ok());
            let pid = fields.next()??;
            let parent = fields.next()??;
            let group = fields.next()??;
            Some((pid, Process { parent, group }))
        })
        .collect()
}

struct Scratch(std::path::PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// Leave the signing payload on stdin and pass the configured executable
// and every Git argument literally. Only the signer receives GPG_TTY. The
// request names this process, so a cancel can end what runs below it: once
// gpg is gone, its agent closes the prompt.
const SIGNER: &str = r#"#!/bin/sh
set -eu
dir=$CROFT_SIGN_DIR
echo "$$" > "$dir/asking"
mv "$dir/asking" "$dir/request"
while [ ! -f "$dir/ready" ]; do
    [ -d "$dir" ] || exit 1
    sleep 0.02
done
tty=$(cat "$dir/ready")
rm -f "$dir/ready"
trap ': > "$dir/finished"' EXIT
GPG_TTY="$tty" "$CROFT_SIGN_PROGRAM" "$@"
"#;

fn config(root: &Path, key: &str) -> io::Result<Option<OsString>> {
    use std::os::unix::ffi::OsStringExt;
    let out = config_output(root, &["--get", key])?;
    Ok(out.map(|mut value| {
        if value.last() == Some(&0) {
            value.pop();
        }
        OsString::from_vec(value)
    }))
}

/// `gpg.program` is another name for `gpg.openpgp.program`, not a fallback:
/// Git takes whichever was set last, so a repository's `gpg.program`
/// overrides a user's `gpg.openpgp.program`.
fn openpgp_program(root: &Path) -> io::Result<Option<OsString>> {
    use std::os::unix::ffi::OsStrExt;
    let pattern = r"^gpg\.(openpgp\.)?program$";
    let out = config_output(root, &["--get-regexp", pattern])?.unwrap_or_default();
    // Each entry is the key, a newline, the value and a NUL.
    Ok(out
        .split(|byte| *byte == 0)
        .filter_map(|entry| {
            let newline = entry.iter().position(|byte| *byte == b'\n')?;
            Some(OsStr::from_bytes(&entry[newline + 1..]).to_owned())
        })
        .next_back())
}

/// What `git config -z` prints for `query`, `None` when nothing is set.
fn config_output(root: &Path, query: &[&str]) -> io::Result<Option<Vec<u8>>> {
    let out = Git::new()
        .at(root)
        .args(["config", "-z"])
        .args(query)
        .never_prompting()
        .into_command()
        .output()?;
    if out.status.code() == Some(1) {
        return Ok(None);
    }
    if !out.status.success() {
        return Err(io::Error::other(
            String::from_utf8_lossy(&out.stderr).into_owned(),
        ));
    }
    Ok(Some(out.stdout))
}

/// Read repository, user and conditional Git settings with Git's own
/// boolean parser. This probe runs on the worker, never in the event loop.
fn needs_terminal(root: &Path, args: &[&str], tty: Option<&OsStr>) -> bool {
    if tty.is_none_or(OsStr::is_empty) {
        return false;
    }
    let key = match args {
        ["tag", "-d" | "--delete", ..] | [_, "--abort", ..] => return false,
        ["tag", ..] => "tag.gpgsign",
        [
            "commit" | "merge" | "revert" | "cherry-pick" | "rebase" | "pull",
            ..,
        ] => "commit.gpgsign",
        _ => return false,
    };
    Git::new()
        .at(root)
        .args(["config", "--bool", "--get", key])
        .never_prompting()
        .into_command()
        .output()
        .is_ok_and(|out| out.status.success() && out.stdout.trim_ascii() == b"true")
}

pub(super) fn output(root: &Path, args: &[&str], mut command: Command) -> io::Result<Output> {
    if let Some(terminal) = TERMINAL.with(|slot| slot.get().cloned())
        && needs_terminal(root, args, Some(&terminal.tty))
    {
        return terminal.run(root, command);
    }
    command.output()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_git::{git_init_with_identity, git_ok};
    use std::os::unix::fs::PermissionsExt;

    /// Signal handlers belong to the whole process: one test at a time.
    static HANDLERS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn handlers() -> std::sync::MutexGuard<'static, ()> {
        HANDLERS.lock().unwrap_or_else(|held| held.into_inner())
    }

    #[test]
    fn signing_decision_checks_operation_repo_boolean_and_tty() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        git_init_with_identity(dir);
        let tty = Some(OsStr::new("/dev/test"));
        git_ok(dir, &["config", "commit.gpgsign", "off"]);
        git_ok(dir, &["config", "tag.gpgsign", "yes"]);
        assert!(!needs_terminal(dir, &["commit"], tty));
        assert!(needs_terminal(dir, &["tag", "-a", "v1"], tty));
        assert!(!needs_terminal(dir, &["tag", "-d", "v1"], tty));
        git_ok(dir, &["config", "commit.gpgsign", "true"]);
        git_ok(dir, &["config", "tag.gpgsign", "false"]);
        for verb in ["commit", "merge", "revert", "cherry-pick", "rebase", "pull"] {
            assert!(needs_terminal(dir, &[verb], tty), "{verb}");
        }
        assert!(!needs_terminal(dir, &["commit"], None));
        assert!(!needs_terminal(dir, &["commit"], Some(OsStr::new(""))));
        assert!(!needs_terminal(dir, &["rebase", "--abort"], tty));
        assert!(!needs_terminal(dir, &["tag", "v1"], tty));
        assert!(!needs_terminal(dir, &["push"], tty));
    }

    #[test]
    fn the_openpgp_program_set_last_wins_under_either_name() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        git_init_with_identity(dir);
        git_ok(dir, &["config", "gpg.openpgp.program", "/wide/gpg"]);
        assert_eq!(openpgp_program(dir).unwrap().unwrap(), "/wide/gpg");
        git_ok(dir, &["config", "gpg.program", "/repo/gpg"]);
        assert_eq!(openpgp_program(dir).unwrap().unwrap(), "/repo/gpg");
        git_ok(dir, &["config", "--unset", "gpg.program"]);
        git_ok(dir, &["config", "--unset", "gpg.openpgp.program"]);
        git_ok(dir, &["config", "gpg.program", "/repo/gpg"]);
        git_ok(dir, &["config", "gpg.openpgp.program", "/named/gpg"]);
        assert_eq!(openpgp_program(dir).unwrap().unwrap(), "/named/gpg");
    }

    #[test]
    fn fake_signer_sees_gpg_tty_only_while_ui_yields_and_returns_it_on_failure() {
        let _handlers = handlers();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        git_init_with_identity(dir);
        let signer = dir.join("signer");
        let seen = dir.join("seen");
        std::fs::write(
            &signer,
            "#!/bin/sh\ncat >/dev/null\nprintf '%s' \"${GPG_TTY-unset}\" > seen\nexit 1\n",
        )
        .unwrap();
        std::fs::set_permissions(&signer, std::fs::Permissions::from_mode(0o700)).unwrap();
        for (key, value) in [
            ("commit.gpgsign", "true"),
            ("gpg.format", "openpgp"),
            ("user.signingkey", "test"),
            ("gpg.openpgp.program", signer.to_str().unwrap()),
        ] {
            git_ok(dir, &["config", key, value]);
        }
        std::fs::write(dir.join("file"), "pending").unwrap();
        git_ok(dir, &["add", "file"]);
        assert!(
            Git::new()
                .into_command()
                .get_envs()
                .any(|(k, v)| k == "GPG_TTY" && v.is_none())
        );
        let error = crate::git::commit(dir, "background").unwrap_err();
        assert!(
            crate::git::error_line(&error).contains("pinentry"),
            "{error}"
        );
        assert_eq!(std::fs::read_to_string(&seen).unwrap(), "unset");
        std::fs::remove_file(&seen).unwrap();

        // The hook must finish before a terminal grant is requested. It
        // must also run without access to the signer's GPG_TTY.
        let hook = dir.join(".git/hooks/pre-commit");
        std::fs::write(
            &hook,
            "#!/bin/sh\nprintf '%s' \"${GPG_TTY-unset}\" > hook-tty\n",
        )
        .unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o700)).unwrap();
        let (requests, ui) = mpsc::channel();
        std::thread::scope(|scope| {
            let worker = scope.spawn(move || {
                Terminal {
                    tty: "/dev/test".into(),
                    requests,
                }
                .install_for_worker();
                crate::git::commit_staged(dir, "foreground")
            });
            let request = ui.recv_timeout(Duration::from_secs(10)).unwrap();
            assert_eq!(
                std::fs::read_to_string(dir.join("hook-tty")).unwrap(),
                "unset"
            );
            assert!(!seen.exists(), "must wait for the UI to leave raw mode");
            request.grant_and_wait(&Interrupts::catch());
            assert!(worker.join().unwrap().is_err());
        });
        assert_eq!(std::fs::read_to_string(seen).unwrap(), "/dev/test");
    }

    /// Ctrl+C at the prompt reaches Croft, the terminal's foreground group,
    /// as a signal. It must end the signer with everything it started, even
    /// one that ignores SIGTERM or starts another process on its way out,
    /// and leave the editor running.
    #[test]
    fn ctrl_c_during_the_handoff_cancels_the_signer_and_its_children() {
        let _handlers = handlers();
        for setup in [
            "",
            "trap '' TERM",
            "trap 'sleep 60 & echo $! >late; exit 1' TERM",
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path();
            git_init_with_identity(dir);
            let signer = dir.join("signer");
            std::fs::write(
                &signer,
                format!(
                    "#!/bin/sh\n{setup}\ncat >/dev/null\nsleep 60 &\necho $! >child\nmv child prompting\nwait\n"
                ),
            )
            .unwrap();
            std::fs::set_permissions(&signer, std::fs::Permissions::from_mode(0o700)).unwrap();
            for (key, value) in [
                ("commit.gpgsign", "true"),
                ("gpg.format", "openpgp"),
                ("user.signingkey", "test"),
                ("gpg.openpgp.program", signer.to_str().unwrap()),
            ] {
                git_ok(dir, &["config", key, value]);
            }
            std::fs::write(dir.join("file"), "pending").unwrap();
            git_ok(dir, &["add", "file"]);
            let (requests, ui) = mpsc::channel();
            std::thread::scope(|scope| {
                let worker = scope.spawn(move || {
                    Terminal {
                        tty: "/dev/test".into(),
                        requests,
                    }
                    .install_for_worker();
                    crate::git::commit_staged(dir, "foreground")
                });
                let request = ui.recv_timeout(Duration::from_secs(10)).unwrap();
                let interrupts = Interrupts::catch();
                let deadline = Instant::now() + Duration::from_secs(10);
                scope.spawn(move || {
                    while !dir.join("prompting").exists() && Instant::now() < deadline {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    for signal in [libc::SIGTSTP, libc::SIGINT] {
                        // SAFETY: `interrupts` handles both signals.
                        unsafe { libc::raise(signal) };
                    }
                });
                let start = Instant::now();
                request.grant_and_wait(&interrupts);
                assert!(worker.join().unwrap().is_err());
                assert!(start.elapsed() < Duration::from_secs(30), "{setup}");
            });
            assert_eq!(dir.join("late").exists(), setup.contains("late"));
            for name in ["prompting", "late"] {
                let Ok(child) = std::fs::read_to_string(dir.join(name)) else {
                    continue;
                };
                let child = child.trim().parse().unwrap();
                // Whoever adopts a killed orphan may take a moment to reap it.
                let deadline = Instant::now() + Duration::from_secs(5);
                while processes().contains_key(&child) && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(10));
                }
                assert!(!processes().contains_key(&child), "{name}: {setup}");
            }
        }
    }

    /// When the exchange with the wrapper breaks, Git must still end and the
    /// error must come back, or the only Git job slot stays taken.
    #[test]
    fn a_broken_exchange_ends_the_commit_with_its_error() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let mut wrapper = Command::new("sleep").arg("60").spawn().unwrap();
        std::fs::write(dir.join("request"), wrapper.id().to_string()).unwrap();
        // A folder in the way of the grant.
        std::fs::create_dir_all(dir.join("pending")).unwrap();
        let (requests, ui) = mpsc::channel::<Request>();
        let ui = std::thread::spawn(move || {
            let request = ui.recv_timeout(Duration::from_secs(10)).unwrap();
            request.ready.send(()).unwrap();
            assert!(request.finished.recv().is_err());
        });
        let mut signing = None;
        let terminal = Terminal {
            tty: "/dev/test".into(),
            requests,
        };
        assert!(terminal.serve_signers(dir, &mut signing, || false).is_err());
        signing.as_ref().unwrap().stop_wrapper();
        drop(signing);
        assert!(!wrapper.wait().unwrap().success());
        ui.join().unwrap();
    }

    #[test]
    fn closing_the_ui_cancels_before_the_command_starts() {
        let (requests, ui) = mpsc::channel();
        let terminal = Terminal {
            tty: "/dev/test".into(),
            requests,
        };
        let worker = std::thread::spawn(move || terminal.acquire());
        drop(ui.recv_timeout(Duration::from_secs(5)).unwrap());
        let err = worker.join().unwrap().unwrap_err();
        assert!(err.to_string().contains("cancelled"));
    }
}

//! An explicit terminal handoff for signing (#1387). Git still runs with
//! closed stdin and without a controlling tty. Only the signing process
//! tree gets the pinentry address, while the UI has yielded that terminal.

use super::Git;
use std::cell::OnceCell;
use std::ffi::{OsStr, OsString};
use std::io::{self, IsTerminal};
use std::path::Path;
use std::process::{Command, Output};
use std::sync::mpsc::{self, Receiver, Sender};

#[derive(Clone)]
pub(crate) struct Terminal {
    tty: OsString,
    requests: Sender<Request>,
}

pub(crate) struct Request {
    ready: Sender<()>,
    finished: Receiver<()>,
}

impl Request {
    /// Called only after Croft has left raw mode. Dropping the worker's
    /// sender ends the wait on every path, including spawn errors.
    pub(crate) fn grant_and_wait(self) {
        if self.ready.send(()).is_ok() {
            let _ = self.finished.recv();
        }
    }
}

thread_local! {
    // Each Source Control operation gets a fresh worker. Other threads
    // (status, diff, fetch, hooks in other workspaces) have no such route.
    static TERMINAL: OnceCell<Terminal> = const { OnceCell::new() };
}

impl Terminal {
    /// A stale GPG_TTY can point at a different window, especially after
    /// reattaching a session. Never send a prompt to somebody else's tty.
    pub(crate) fn current() -> Option<(Self, Receiver<Request>)> {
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

    pub(crate) fn install_for_worker(self) {
        TERMINAL.with(|slot| {
            let _ = slot.set(self);
        });
    }

    fn run(&self, mut command: Command) -> io::Result<Output> {
        let (ready, wait) = mpsc::channel();
        let (lease, finished) = mpsc::channel();
        let cancelled = || io::Error::other("signing cancelled before the terminal was available");
        self.requests
            .send(Request { ready, finished })
            .map_err(|_| cancelled())?;
        wait.recv().map_err(|_| cancelled())?;
        let result = command.env("GPG_TTY", &self.tty).output();
        drop(lease);
        result
    }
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
        return terminal.run(command);
    }
    command.output()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_git::{git_init_with_identity, git_ok};
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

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
    fn fake_signer_sees_gpg_tty_only_while_ui_yields_and_returns_it_on_failure() {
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
            assert!(!seen.exists(), "must wait for the UI to leave raw mode");
            request.grant_and_wait();
            assert!(worker.join().unwrap().is_err());
        });
        assert_eq!(std::fs::read_to_string(seen).unwrap(), "/dev/test");
    }

    #[test]
    fn closing_the_ui_cancels_before_the_command_starts() {
        let (requests, ui) = mpsc::channel();
        let terminal = Terminal {
            tty: "/dev/test".into(),
            requests,
        };
        let worker = std::thread::spawn(move || terminal.run(Command::new("true")));
        drop(ui.recv_timeout(Duration::from_secs(5)).unwrap());
        let err = worker.join().unwrap().unwrap_err();
        assert!(err.to_string().contains("cancelled"));
    }
}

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

    fn acquire(&self) -> io::Result<Sender<()>> {
        let (ready, wait) = mpsc::channel();
        let (lease, finished) = mpsc::channel();
        let cancelled = || io::Error::other("signing cancelled before the terminal was available");
        self.requests
            .send(Request { ready, finished })
            .map_err(|_| cancelled())?;
        wait.recv().map_err(|_| cancelled())?;
        Ok(lease)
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
                config(root, "gpg.openpgp.program")?
                    .or(config(root, "gpg.program")?)
                    .unwrap_or_else(|| "gpg".into()),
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

        let request = dir.join("request");
        let ready = dir.join("ready");
        let pending = dir.join("pending");
        let finished = dir.join("finished");
        // Git can run hooks on either side of signing and can sign several
        // commits during a rebase. Each invocation waits for its own grant.
        std::thread::scope(|scope| {
            let git = scope.spawn(move || command.output());
            let mut lease = None;
            while !git.is_finished() {
                if lease.is_some() && finished.exists() {
                    drop(lease.take());
                    std::fs::remove_file(&finished)?;
                }
                if lease.is_none() && request.exists() {
                    std::fs::remove_file(&request)?;
                    let grant = self.acquire().and_then(|lease| {
                        std::fs::write(&pending, self.tty.as_encoded_bytes())?;
                        std::fs::rename(&pending, &ready)?;
                        Ok(lease)
                    });
                    match grant {
                        Ok(sender) => lease = Some(sender),
                        Err(err) => {
                            drop(scratch);
                            return Err(err);
                        }
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
            git.join()
                .map_err(|_| io::Error::other("Git worker stopped"))?
        })
    }
}

struct Scratch(std::path::PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// Leave the signing payload on stdin and pass the configured executable
// and every Git argument literally. Only the signer receives GPG_TTY.
const SIGNER: &str = r#"#!/bin/sh
set -eu
dir=$CROFT_SIGN_DIR
: > "$dir/request"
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
    let mut out = Git::new()
        .at(root)
        .args(["config", "-z", "--get", key])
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
    if out.stdout.last() == Some(&0) {
        out.stdout.pop();
    }
    Ok(Some(OsString::from_vec(out.stdout)))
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
        let worker = std::thread::spawn(move || terminal.acquire());
        drop(ui.recv_timeout(Duration::from_secs(5)).unwrap());
        let err = worker.join().unwrap().unwrap_err();
        assert!(err.to_string().contains("cancelled"));
    }
}

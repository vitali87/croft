//! How croft starts git (#2062, card 12 step 6).
//!
//! Every git call builds through [`Git`] and says by name which of git's
//! hardening it asks for, instead of repeating an environment variable or a
//! pre-exec hook by hand: [`Git::without_optional_locks`] for a read-only
//! query, which must never take `.git/index.lock` from under a change the
//! user is making, and [`Git::never_prompting`] for a call that may reach a
//! remote, which must never stop on a password prompt nobody can see. A call
//! that asks for neither shows that too.
//!
//! The arguments come out in the order the builder is called, so a call
//! built here hands git exactly what it was handed before. The saved record
//! of every git call (`src/git/recorded_calls.rs`) proves it.

use std::ffi::OsStr;
use std::process::Command;

/// One git call, built up before it runs.
pub struct Git(Command);

impl Default for Git {
    fn default() -> Self {
        Self::new()
    }
}

impl Git {
    /// `git`, with nothing asked of it yet. Named through
    /// [`crate::proc::command`], so a test can put a stand-in in its place.
    pub fn new() -> Self {
        // setsid alone does not stop a curses pinentry opening an
        // inherited GPG_TTY. Only a granted UI handoff restores it.
        let mut command = crate::proc::command("git");
        command.env_remove("GPG_TTY");
        Self(command)
    }

    /// Run as if started in `dir`: `-C dir`.
    pub fn at(mut self, dir: impl AsRef<OsStr>) -> Self {
        self.0.arg("-C").arg(dir);
        self
    }

    /// Set `key` to `value` for this call only: `-c key=value`.
    pub fn config(mut self, key: &str, value: impl AsRef<OsStr>) -> Self {
        let mut setting = std::ffi::OsString::from(format!("{key}="));
        setting.push(value);
        self.0.arg("-c").arg(setting);
        self
    }

    /// Never take a lock that only speeds git up (`GIT_OPTIONAL_LOCKS=0`).
    /// `status` and `diff` rewrite a refreshed index when they can, and that
    /// background lock raced the user's own `git add` or `git apply --cached`
    /// into "index.lock exists" failures. Every read-only query asks for this.
    pub fn without_optional_locks(mut self) -> Self {
        self.0.env("GIT_OPTIONAL_LOCKS", "0");
        self
    }

    /// Never prompt: no terminal prompt, an empty stdin, and a session of its
    /// own, apart from croft's terminal. A push or pull needing a password or
    /// an ssh passphrase opened `/dev/tty`, drew over the full-screen UI and
    /// waited for input croft never passed on. With no terminal prompt and no
    /// controlling tty, git and ssh fail at once with a message the panel
    /// shows; credential helpers and agents still work.
    pub fn never_prompting(mut self) -> Self {
        self.0
            .env("GIT_TERMINAL_PROMPT", "0")
            .stdin(std::process::Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            // SAFETY: `setsid` is async-signal-safe and the only call in the
            // pre-exec hook; the forked child is never a process-group
            // leader, so the call always succeeds.
            unsafe {
                self.0.pre_exec(|| {
                    libc::setsid();
                    Ok(())
                });
            }
        }
        self
    }

    /// One more argument.
    pub fn arg(mut self, arg: impl AsRef<OsStr>) -> Self {
        self.0.arg(arg);
        self
    }

    /// Find the repository from the `-C` folder alone: an inherited
    /// `GIT_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE` or `GIT_COMMON_DIR`
    /// (croft started from a git hook, or a test harness that sets them)
    /// would point git at another repository whatever `-C` names.
    pub fn outside_inherited_repo(mut self) -> Self {
        for name in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_COMMON_DIR",
        ] {
            self.0.env_remove(name);
        }
        self
    }

    /// More arguments, in order.
    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.0.args(args);
        self
    }

    /// Environment variables for git.
    pub fn envs<I, K, V>(mut self, vars: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<OsStr>,
        V: AsRef<OsStr>,
    {
        self.0.envs(vars);
        self
    }

    /// The command, for the call to connect its streams and run as it needs.
    pub fn into_command(self) -> Command {
        self.0
    }
}

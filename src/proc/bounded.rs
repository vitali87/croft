//! A program croft waits for, to a time limit (#2062, card 12 step 4).
//!
//! [`Bounded`] states everything about how croft runs a program it waits
//! for: what it keeps of each output stream, whether the program runs apart
//! from croft's terminal, how long it may take, and whether a moment of
//! "Text file busy" is waited out. Every field is written at each call, so no
//! call inherits the standard library's defaults, which differ between
//! `output()` and `spawn()`. Its stdin is empty, or the input croft hands it
//! ([`Bounded::run_fed`]): a program croft waits on never reads croft's own
//! input.
//!
//! Both outputs are read, and the input written, in the loop that waits for
//! the program, with no thread and without ever waiting on a pipe (#2756).
//! croft wakes as soon as either output has something or the input has room,
//! so a program is read as fast as it writes and fed as fast as it reads, and
//! never stalls on a full pipe; a helper it leaves running with a pipe still
//! open cannot hold croft past the program's own exit, nor a program that
//! stops reading its input hold croft past the limit (#2766). At the limit
//! the program is killed, together with everything it started when it runs
//! apart.
//!
//! croft builds only for unix (several modules import `std::os::unix`
//! unconditionally), so this reads its pipes through unix descriptors.

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// The longest croft waits between checks of the program and the clock.
const LONGEST_WAIT: Duration = Duration::from_millis(50);

/// The most one read of a stream, or one write of the input, takes before
/// croft checks the program and the clock again, so a program that never
/// stops writing, or reads as fast as croft writes, is still killed at its
/// limit: past it the program waits on the pipe, not croft on the program. It is also the largest a pipe grows by default on Linux
/// (`/proc/sys/fs/pipe-max-size`), so the one read after the program exits
/// takes all it left there.
const DRAIN_LIMIT: usize = 1024 * 1024;

/// What croft keeps of one of a program's output streams.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Keep {
    /// None of it: the stream goes to `/dev/null`.
    Nothing,
    /// All of it, up to `cap` bytes. A program that writes more is killed and
    /// the run refused with [`RunError::TooLong`]: croft never acts on part of
    /// an answer as if it were the whole.
    All { cap: usize },
    /// Its last `n` bytes, as for an error message, whose end says why.
    Tail(usize),
}

impl Keep {
    fn stdio(self) -> Stdio {
        match self {
            Keep::Nothing => Stdio::null(),
            Keep::All { .. } | Keep::Tail(_) => Stdio::piped(),
        }
    }
}

/// Where a program runs, and what is killed with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Apart {
    /// In croft's own session and process group. Only the program itself is
    /// killed at the limit.
    No,
    /// In a session of its own, apart from croft's terminal: it can neither
    /// read from nor write to it. When croft is done with it, at its exit or
    /// at the limit, everything it started is killed with it: a helper it
    /// left running, such as a job a login shell's init file put in the
    /// background, would otherwise outlive it for as long as croft runs
    /// (#2755).
    Session,
    /// In a process group of its own, still in croft's session. At the
    /// limit everything it started is killed with it; what it leaves running
    /// after it exits is kept, as a clipboard helper leaves a process
    /// serving the selection it took.
    Group,
}

/// How croft runs a program it waits for.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Bounded {
    pub stdout: Keep,
    pub stderr: Keep,
    pub apart: Apart,
    /// How long it may run, counted from before the first start attempt.
    pub limit: Duration,
    /// Wait out a moment of "Text file busy" while starting, within `limit`
    /// ([`super::retry_while_busy`]).
    pub retry_busy: bool,
}

/// One of a program's output streams, to say which a refusal is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stream {
    Stdout,
    Stderr,
}

/// A program that ran to its exit.
#[derive(Debug)]
pub(crate) struct Ran {
    pub status: ExitStatus,
    pub stdout: Kept,
    pub stderr: Kept,
    /// Whether all the input it was fed went in ([`Bounded::run_fed`]); true
    /// when it was fed none. One that exited, or closed its stdin, before
    /// taking it all did not.
    pub took_input: bool,
}

/// Why a program did not run to its exit.
#[derive(Debug)]
pub(crate) enum RunError {
    /// It could not be started.
    Spawn(std::io::Error),
    /// It was still running at the limit, and was killed.
    TimedOut,
    /// It wrote more than `cap` bytes to `stream`, kept whole, and was killed.
    TooLong { stream: Stream, cap: usize },
    /// Asking whether it had exited failed, and it was killed.
    Wait(std::io::Error),
    /// One of its outputs could not be switched to reads that never wait,
    /// and it was killed: croft reads a program only that way, so a helper
    /// holding a stream open can never hold croft past the limit.
    Pipe(std::io::Error),
}

/// What croft kept of one stream.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Kept {
    bytes: Vec<u8>,
    cut: bool,
}

impl Kept {
    /// The kept bytes, as the program wrote them.
    pub(crate) fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }

    /// Whether the front was dropped to keep a [`Keep::Tail`].
    pub(crate) fn cut(&self) -> bool {
        self.cut
    }

    /// The kept bytes as text, an invalid byte shown as U+FFFD. When the
    /// front was dropped, it starts at the first whole character.
    pub(crate) fn text(&self) -> String {
        let start = if self.cut {
            self.bytes
                .iter()
                .position(|b| b & 0xC0 != 0x80)
                .unwrap_or(self.bytes.len())
        } else {
            0
        };
        String::from_utf8_lossy(&self.bytes[start..]).into_owned()
    }

    /// Add `new` as `keep` says, or refuse it when it would take a stream
    /// kept whole past its cap.
    fn add(&mut self, new: &[u8], keep: Keep, stream: Stream) -> Result<(), RunError> {
        match keep {
            Keep::Nothing => {}
            Keep::All { cap } => {
                if self.bytes.len() + new.len() > cap {
                    return Err(RunError::TooLong { stream, cap });
                }
                self.bytes.extend_from_slice(new);
            }
            Keep::Tail(n) => {
                self.bytes.extend_from_slice(new);
                if let Some(over) = self.bytes.len().checked_sub(n).filter(|&o| o > 0) {
                    self.bytes.drain(..over);
                    self.cut = true;
                }
            }
        }
        Ok(())
    }
}

impl Bounded {
    /// Run `cmd` to its exit or the limit, whichever is first. `cmd`'s own
    /// stdin, stdout and stderr settings are replaced by this one's.
    ///
    /// What it kept is what the program wrote before it exited: a helper it
    /// leaves running may hold a stream open and write on, and croft does
    /// not wait for that.
    #[track_caller]
    pub(crate) fn run(self, cmd: &mut Command) -> Result<Ran, RunError> {
        super::about_to_wait(cmd.get_program());
        self.run_with(cmd, None, None).map_err(Short::into_error)
    }

    /// [`Self::run`] for work nobody may want by the time it ends
    /// ([`crate::jobs::Job::spawn_stoppable`]): once `unwanted` is set, the
    /// program is killed as at the limit, with everything it started when it
    /// runs apart, and `None` says so. Let go of without that, a whole-project
    /// check of a workspace left behind ran its compiler to the end (#2903).
    #[track_caller]
    pub(crate) fn run_unless(
        self,
        cmd: &mut Command,
        unwanted: &AtomicBool,
    ) -> Option<Result<Ran, RunError>> {
        super::about_to_wait(cmd.get_program());
        match self.run_with(cmd, None, Some(unwanted)) {
            Ok(ran) => Some(Ok(ran)),
            Err(Short::Error(e)) => Some(Err(e)),
            Err(Short::TimedOut { .. }) => Some(Err(RunError::TimedOut)),
            Err(Short::Unwanted { .. }) => None,
        }
    }

    /// Preserve both streams on timeout or cancellation for callers that
    /// still display partial results. An already cancelled job must never
    /// start a command on a host whose worker was still waiting to run.
    #[track_caller]
    pub(crate) fn run_keeping_partial(
        self,
        cmd: &mut Command,
        unwanted: Option<&AtomicBool>,
    ) -> Result<Ran, Short> {
        super::about_to_wait(cmd.get_program());
        if unwanted.is_some_and(|u| u.load(Ordering::Relaxed)) {
            return Err(Short::Unwanted {
                stdout: Kept::default(),
                stderr: Kept::default(),
            });
        }
        self.run_with(cmd, None, unwanted)
    }

    /// [`Self::run`], handing the program `input` on its stdin, which closes
    /// once all of it is written. A program that exits or closes its stdin
    /// before reading it all is not an error: what it did with its input is
    /// its own answer, given by its exit status and output.
    #[track_caller]
    pub(crate) fn run_fed(self, cmd: &mut Command, input: &[u8]) -> Result<Ran, RunError> {
        super::about_to_wait(cmd.get_program());
        self.run_with(cmd, Some(input), None)
            .map_err(Short::into_error)
    }

    fn run_with(
        self,
        cmd: &mut Command,
        input: Option<&[u8]>,
        unwanted: Option<&AtomicBool>,
    ) -> Result<Ran, Short> {
        // Duration::MAX leaves the lifetime to an explicit stop signal.
        let deadline = Instant::now().checked_add(self.limit);
        cmd.stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(self.stdout.stdio())
        .stderr(self.stderr.stdio());
        match self.apart {
            Apart::No => {}
            // SAFETY: `setsid` is async-signal-safe, the only kind of call
            // allowed between fork and exec, and touches no memory of
            // croft's. It fails only for a process group leader: a child
            // whose command already called it, which is then in a session of
            // its own anyway.
            Apart::Session => unsafe {
                cmd.pre_exec(|| {
                    libc::setsid();
                    Ok(())
                });
            },
            Apart::Group => {
                cmd.process_group(0);
            }
        }
        let started = if self.retry_busy {
            super::retry_while_busy(
                || cmd.spawn(),
                |r| {
                    r.as_ref().is_err_and(super::text_file_busy)
                        && deadline.is_none_or(|d| Instant::now() < d)
                },
            )
        } else {
            cmd.spawn()
        };
        let mut child = started.map_err(RunError::Spawn)?;
        let stdout = Pipe::new(
            child.stdout.take().map(OwnedFd::from),
            self.stdout,
            Stream::Stdout,
        );
        let stderr = Pipe::new(
            child.stderr.take().map(OwnedFd::from),
            self.stderr,
            Stream::Stderr,
        );
        let feed = Feed::new(
            child.stdin.take().map(OwnedFd::from),
            input.unwrap_or_default(),
        );
        let (mut pipes, mut feed) = match (stdout, stderr, feed) {
            (Ok(stdout), Ok(stderr), Ok(feed)) => ([stdout, stderr], feed),
            (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => {
                stop(child, self.apart);
                return Err(RunError::Pipe(e).into());
            }
        };
        let mut quiet = 0u32;
        loop {
            let mut heard = feed.write();
            for pipe in &mut pipes {
                match pipe.drain() {
                    Ok(took) => heard |= took,
                    Err(refused) => {
                        stop(child, self.apart);
                        return Err(refused.into());
                    }
                }
            }
            match exited(&mut child, self.apart) {
                Ok(Some(status)) => {
                    // All the program itself wrote is in its pipes now it has
                    // exited, so what is there is the whole of it.
                    for pipe in &mut pipes {
                        pipe.finish()?;
                    }
                    let [stdout, stderr] = pipes.map(|pipe| pipe.kept);
                    return Ok(Ran {
                        status,
                        stdout,
                        stderr,
                        took_input: feed.left.is_empty(),
                    });
                }
                Ok(None) => {
                    let now = Instant::now();
                    let cancelled = unwanted.is_some_and(|u| u.load(Ordering::Relaxed));
                    if cancelled || deadline.is_some_and(|d| now >= d) {
                        stop(child, self.apart);
                        // Capture bytes already in the pipes at the time of
                        // the stop. Never wait for a descendant to close one.
                        for pipe in &mut pipes {
                            let _ = pipe.finish();
                        }
                        let [stdout, stderr] = pipes.map(|pipe| pipe.kept);
                        return Err(if cancelled {
                            Short::Unwanted { stdout, stderr }
                        } else {
                            Short::TimedOut { stdout, stderr }
                        });
                    }
                    quiet = if heard { 0 } else { quiet.saturating_add(1) };
                    let wait = match deadline {
                        Some(d) => pause(quiet).min(d.saturating_duration_since(now)),
                        None => pause(quiet),
                    };
                    wait_for_pipes(&pipes, &feed, wait);
                }
                Err(e) => {
                    stop(child, self.apart);
                    return Err(RunError::Wait(e).into());
                }
            }
        }
    }
}

/// Why a run ended short of the program's exit.
#[derive(Debug)]
pub(crate) enum Short {
    Error(RunError),
    /// Hit the time limit, keeping whatever arrived on stdout and stderr.
    TimedOut {
        stdout: Kept,
        stderr: Kept,
    },
    /// Nobody wanted its result any more ([`Bounded::run_unless`] / cancel).
    Unwanted {
        stdout: Kept,
        stderr: Kept,
    },
}

impl Short {
    /// The error of a run that could not be unwanted: only
    /// [`Bounded::run_unless`] / [`Bounded::run_keeping_partial`] hands the
    /// run a flag to stop on.
    fn into_error(self) -> RunError {
        match self {
            Short::Error(e) => e,
            Short::TimedOut { .. } => RunError::TimedOut,
            Short::Unwanted { .. } => unreachable!("only a run handed a flag is stopped by it"),
        }
    }
}

impl From<RunError> for Short {
    fn from(e: RunError) -> Self {
        Short::Error(e)
    }
}

/// How long to wait after `quiet` checks in a row heard nothing: 1 ms at
/// first, doubling to [`LONGEST_WAIT`]. A program that finishes at once is
/// seen to have finished within a millisecond or two, rather than a whole
/// long wait later, and a quiet long one costs croft a wake every 50 ms.
fn pause(quiet: u32) -> Duration {
    Duration::from_millis(1u64 << quiet.min(6)).min(LONGEST_WAIT)
}

/// One output stream of a running program, read without ever waiting.
struct Pipe {
    /// Until the stream ends: every holder of its other end has closed it.
    file: Option<File>,
    keep: Keep,
    stream: Stream,
    kept: Kept,
}

impl Pipe {
    /// The stream on `fd`, switched to reads that return at once. A stream
    /// that cannot be switched is refused rather than read some other way:
    /// any read that can wait, even one after the program exits, waits on a
    /// helper still holding the stream, past the limit.
    fn new(fd: Option<OwnedFd>, keep: Keep, stream: Stream) -> std::io::Result<Self> {
        if let Some(fd) = &fd
            && !super::set_nonblocking_on(fd.as_raw_fd())
        {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self {
            file: fd.map(File::from),
            keep,
            stream,
            kept: Kept::default(),
        })
    }

    /// While the program runs: take what the stream holds now, up to
    /// [`DRAIN_LIMIT`], and let it go once it has ended. Reports whether it
    /// took anything.
    fn drain(&mut self) -> Result<bool, RunError> {
        let Some(file) = self.file.as_mut() else {
            return Ok(false);
        };
        let mut chunk = [0u8; 8192];
        let mut taken = 0;
        let mut ended = false;
        while taken < DRAIN_LIMIT {
            match file.read(&mut chunk) {
                Ok(0) => {
                    ended = true;
                    break;
                }
                Ok(n) => {
                    taken += n;
                    self.kept.add(&chunk[..n], self.keep, self.stream)?;
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                // A stream that fails to read will not recover, and waiting
                // on it would wake at once each time.
                Err(_) => {
                    ended = true;
                    break;
                }
            }
        }
        if ended {
            self.file = None;
        }
        Ok(taken > 0)
    }

    /// Once the program has exited: what it wrote, all of which is in the
    /// stream by now.
    fn finish(&mut self) -> Result<(), RunError> {
        self.drain().map(|_| ())
    }
}

/// The input croft hands a program, written only as fast as the pipe takes
/// it, so a program that stops reading cannot hold croft.
struct Feed<'a> {
    /// Until all of it is written, or the program will read no more: closing
    /// it is the end of the program's input.
    file: Option<File>,
    left: &'a [u8],
}

impl<'a> Feed<'a> {
    /// The input pipe on `fd`, switched to writes that return at once, as
    /// [`Pipe::new`] does and for the same reason. Empty input closes it at
    /// once.
    fn new(fd: Option<OwnedFd>, input: &'a [u8]) -> std::io::Result<Self> {
        if let Some(fd) = &fd
            && !super::set_nonblocking_on(fd.as_raw_fd())
        {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self {
            file: fd.map(File::from).filter(|_| !input.is_empty()),
            left: input,
        })
    }

    /// Write what the pipe takes now, up to [`DRAIN_LIMIT`], and close it
    /// once all is written. Reports whether it wrote anything.
    fn write(&mut self) -> bool {
        let Some(file) = self.file.as_mut() else {
            return false;
        };
        let mut written = 0;
        let mut done = false;
        while written < DRAIN_LIMIT {
            match file.write(self.left) {
                Ok(n) if n > 0 => {
                    written += n;
                    self.left = &self.left[n..];
                    if self.left.is_empty() {
                        done = true;
                        break;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                // The program closed its stdin, or the pipe failed: it reads
                // no more, and the rest of its input is dropped.
                Ok(_) | Err(_) => {
                    done = true;
                    break;
                }
            }
        }
        if done {
            self.file = None;
        }
        written > 0
    }
}

/// Wait up to `wait`, waking as soon as a stream croft reads has output or
/// ends, or the input croft writes has room, so a program that writes fast
/// is read as fast as it writes, and one that reads fast fed as fast.
fn wait_for_pipes(pipes: &[Pipe], feed: &Feed, wait: Duration) {
    let reads = pipes
        .iter()
        .filter_map(|pipe| pipe.file.as_ref())
        .map(|file| (file, libc::POLLIN));
    let writes = feed.file.as_ref().map(|file| (file, libc::POLLOUT));
    let mut ready: Vec<libc::pollfd> = reads
        .chain(writes)
        .map(|(file, events)| libc::pollfd {
            fd: file.as_raw_fd(),
            events,
            revents: 0,
        })
        .collect();
    if ready.is_empty() {
        // No pipe left to wake on: only the program's exit is awaited.
        std::thread::sleep(wait);
        return;
    }
    let ms = libc::c_int::try_from(wait.as_millis()).unwrap_or(libc::c_int::MAX);
    // SAFETY: `ready` holds `ready.len()` initialised `pollfd`s on descriptors
    // the pipes and the feed own, which outlive the call. An interrupted or failed poll only
    // ends this wait early; the caller checks the program and the clock either
    // way.
    unsafe { libc::poll(ready.as_mut_ptr(), ready.len() as libc::nfds_t, ms) };
}

/// Whether the program has exited, and how. One in a session of its own is
/// seen to have exited before it is reaped: everything it left in its
/// session is killed first, while it is still a zombie and its id, which
/// names that session, cannot pass to another.
fn exited(child: &mut Child, apart: Apart) -> std::io::Result<Option<ExitStatus>> {
    if apart != Apart::Session {
        return child.try_wait();
    }
    let Ok(pid) = i32::try_from(child.id()) else {
        return child.try_wait();
    };
    if !exited_unreaped(pid)? {
        return Ok(None);
    }
    // SAFETY: a plain signal to the process group the program led. It has
    // exited but is not reaped, so the id still names that group.
    unsafe { libc::kill(-pid, libc::SIGKILL) };
    child.wait().map(Some)
}

/// Whether `pid`, a child of croft's, has exited, asked without reaping it.
fn exited_unreaped(pid: i32) -> std::io::Result<bool> {
    // SAFETY: an all-zero `siginfo_t` is a valid value for `waitid` to fill.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    // SAFETY: `info` is a live `siginfo_t` for `waitid` to fill. WNOWAIT
    // leaves the child waitable, WNOHANG returns at once if it has not
    // exited.
    let asked = unsafe {
        libc::waitid(
            libc::P_PID,
            pid as libc::id_t,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        )
    };
    if asked != 0 {
        let err = std::io::Error::last_os_error();
        // A signal arriving mid-call answers nothing; ask again next turn.
        return if err.kind() == std::io::ErrorKind::Interrupted {
            Ok(false)
        } else {
            Err(err)
        };
    }
    // The id of the child that exited, or 0 when none has yet.
    #[cfg(target_vendor = "apple")]
    let who = info.si_pid;
    // SAFETY: filled by `waitid` above for a child's state change.
    #[cfg(not(target_vendor = "apple"))]
    let who = unsafe { info.si_pid() };
    Ok(who != 0)
}

/// Kill a program croft no longer waits for, with everything it started when
/// it runs apart, and reap it on a thread of its own so croft never waits on
/// it (#2755).
fn stop(mut child: Child, apart: Apart) {
    if apart != Apart::No
        && let Ok(pid) = i32::try_from(child.id())
    {
        // SAFETY: a plain signal to the process group the program leads. It
        // is not reaped yet, so its id cannot have passed to another.
        unsafe { libc::kill(-pid, libc::SIGKILL) };
    }
    let _ = child.kill();
    std::thread::spawn(move || {
        let _ = child.wait();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(script: &str) -> Command {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", script]);
        cmd
    }

    fn bounded(stdout: Keep, stderr: Keep, limit: Duration) -> Bounded {
        Bounded {
            stdout,
            stderr,
            apart: Apart::No,
            limit,
            retry_busy: false,
        }
    }

    /// Whether `pid` is gone: no longer running, or only a zombie waiting for
    /// a reaper on another thread. Linux only, like the tests that ask:
    /// it reads `/proc`, and on macOS an unused helper fails the build.
    #[cfg(target_os = "linux")]
    fn gone(pid: i32) -> bool {
        // SAFETY: signal 0 only asks whether the process exists.
        let signalled = unsafe { libc::kill(pid, 0) };
        signalled != 0
            || std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .ok()
                .and_then(|stat| {
                    let after = stat.rsplit_once(')')?.1;
                    after.split_whitespace().next().map(|state| state == "Z")
                })
                .unwrap_or(true)
    }

    /// [`gone`] within five seconds.
    #[cfg(target_os = "linux")]
    fn wait_gone(pid: i32) -> bool {
        let until = Instant::now() + Duration::from_secs(5);
        while Instant::now() < until {
            if gone(pid) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        gone(pid)
    }

    /// Pure unit invariants: exponential check-pause backoff caps at
    /// `LONGEST_WAIT`, and a truncated `Keep::Tail` opens at a whole UTF-8 char.
    #[test]
    fn pause_backoff_and_kept_tail_utf8_boundary() {
        for (quiet, expected) in [
            (0, Duration::from_millis(1)),
            (1, Duration::from_millis(2)),
            (5, Duration::from_millis(32)),
            (6, LONGEST_WAIT),
            (u32::MAX, LONGEST_WAIT),
        ] {
            assert_eq!(pause(quiet), expected, "quiet={quiet}");
        }

        let mut kept = Kept::default();
        let tail = Keep::Tail(64);
        kept.add("é".repeat(32).as_bytes(), tail, Stream::Stderr)
            .unwrap();
        kept.add(b"z", tail, Stream::Stderr).unwrap();
        let text = kept.text();
        assert!(kept.cut());
        assert!(text.starts_with('é'), "{text}");
        assert!(text.ends_with("éz"));
        assert!(!text.contains('\u{fffd}'));
    }

    /// Basic run outcomes: exit status + stdout/stderr capture, exact cap
    /// acceptance, over-cap refusal, spawn failure, and still-wanted `run_unless` (#2903).
    #[test]
    fn run_captures_output_caps_spawn_error_and_wanted_flag() {
        let ran = bounded(
            Keep::All { cap: 1024 },
            Keep::All { cap: 1024 },
            Duration::from_secs(5),
        )
        .run(&mut sh("echo out; echo err >&2; exit 3"))
        .unwrap();
        assert_eq!(ran.status.code(), Some(3));
        assert_eq!(ran.stdout.text(), "out\n");
        assert_eq!(ran.stderr.text(), "err\n");

        let exact = bounded(Keep::All { cap: 6 }, Keep::Nothing, Duration::from_secs(5))
            .run(&mut sh("printf 'abcdef'"))
            .unwrap();
        assert_eq!(exact.stdout.text(), "abcdef");

        let started = Instant::now();
        let too_long = bounded(
            Keep::All { cap: 1000 },
            Keep::Nothing,
            Duration::from_secs(20),
        )
        .run(&mut sh("exec yes x"));
        assert!(
            matches!(
                too_long,
                Err(RunError::TooLong {
                    stream: Stream::Stdout,
                    cap: 1000
                })
            ),
            "{too_long:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(10));

        let missing = bounded(Keep::Nothing, Keep::Nothing, Duration::from_secs(5))
            .run(&mut Command::new("/nonexistent/croft-test-program"));
        assert!(matches!(missing, Err(RunError::Spawn(_))), "{missing:?}");

        let wanted = AtomicBool::new(false);
        let kept = bounded(
            Keep::All { cap: 64 },
            Keep::Nothing,
            Duration::from_secs(10),
        )
        .run_unless(&mut sh("echo done"), &wanted)
        .expect("still wanted")
        .expect("ran");
        assert!(kept.status.success());
        assert_eq!(kept.stdout.into_bytes(), b"done\n");
    }

    /// A fast 8 MB flood drains through `Keep::Tail` within the limit, while an
    /// endless writer is killed when its time limit expires.
    #[test]
    fn tail_flood_and_timeout_enforcement() {
        let ran = bounded(Keep::Tail(64), Keep::Nothing, Duration::from_secs(3))
            .run(&mut sh("head -c 8000000 /dev/zero | tr '\\0' x; echo done"))
            .unwrap();
        assert!(ran.stdout.cut());
        assert_eq!(ran.stdout.text().len(), 64);
        assert!(
            ran.stdout.text().ends_with("xdone\n"),
            "{}",
            ran.stdout.text()
        );

        let started = Instant::now();
        let timed_out = bounded(Keep::Tail(64), Keep::Nothing, Duration::from_millis(300))
            .run(&mut sh("exec yes x"));
        assert!(
            matches!(timed_out, Err(RunError::TimedOut)),
            "{timed_out:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    /// A helper the program leaves running with its output still open does
    /// not hold croft past the program's own exit.
    #[test]
    fn a_helper_holding_a_stream_does_not_hold_the_run() {
        let dir = tempfile::tempdir().unwrap();
        let pid = dir.path().join("helper.pid");
        let started = Instant::now();
        let ran = bounded(
            Keep::All { cap: 1024 },
            Keep::Nothing,
            Duration::from_secs(20),
        )
        .run(&mut sh(&format!(
            "sleep 30 & echo $! > '{}'; echo hi",
            pid.display()
        )))
        .unwrap();
        let took = started.elapsed();
        let helper = std::fs::read_to_string(&pid).ok();
        if let Some(helper) = helper.and_then(|h| h.trim().parse::<i32>().ok()) {
            // SAFETY: a plain signal to the helper this test started.
            unsafe { libc::kill(helper, libc::SIGKILL) };
        }
        assert_eq!(ran.stdout.text(), "hi\n");
        assert!(took < Duration::from_secs(10), "took {took:?}");
    }

    /// `run_fed` duplexes multi-megabyte input without deadlocking, closes empty
    /// stdin immediately, tolerates unread input on early exit, and kills a
    /// stalled reader at its limit (#2766).
    #[test]
    fn run_fed_handles_large_empty_ignored_and_stalled_input() {
        let input: Vec<u8> = (0..4 * 1024 * 1024).map(|i| (i % 251) as u8).collect();
        let echoed = bounded(
            Keep::All {
                cap: 8 * 1024 * 1024,
            },
            Keep::Nothing,
            Duration::from_secs(10),
        )
        .run_fed(&mut sh("exec cat"), &input)
        .unwrap();
        assert!(echoed.status.success());
        assert!(echoed.took_input);
        assert!(echoed.stdout.into_bytes() == input);

        let empty = bounded(
            Keep::All { cap: 1024 },
            Keep::Nothing,
            Duration::from_secs(5),
        )
        .run_fed(&mut sh("cat; echo end"), b"")
        .unwrap();
        assert!(empty.status.success());
        assert!(empty.took_input, "there was nothing to take");
        assert_eq!(empty.stdout.text(), "end\n");

        let ignored = bounded(
            Keep::All { cap: 1024 },
            Keep::Nothing,
            Duration::from_secs(5),
        )
        .run_fed(&mut sh("echo done"), &input)
        .unwrap();
        assert!(ignored.status.success());
        assert!(!ignored.took_input, "it never read its input");
        assert_eq!(ignored.stdout.text(), "done\n");

        let started = Instant::now();
        let stalled = bounded(Keep::Nothing, Keep::Nothing, Duration::from_millis(300))
            .run_fed(&mut sh("exec sleep 30"), &input);
        assert!(matches!(stalled, Err(RunError::TimedOut)), "{stalled:?}");
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    /// Linux descriptor checks: unkept streams and un-fed stdin go to `/dev/null`,
    /// `Apart::No` stays in croft's session, and non-nonblockable fds are refused.
    #[cfg(target_os = "linux")]
    #[test]
    fn stdio_null_attached_session_and_nonblocking_pipe_refusal() {
        use std::os::unix::fs::OpenOptionsExt;

        let mut cmd =
            sh("i=$(readlink /proc/$$/fd/0); o=$(readlink /proc/$$/fd/1); echo \"$i $o\" >&2");
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped());
        let null_ran = bounded(
            Keep::Nothing,
            Keep::All { cap: 1024 },
            Duration::from_secs(5),
        )
        .run(&mut cmd)
        .unwrap();
        assert_eq!(null_ran.stderr.text(), "/dev/null /dev/null\n");
        assert!(null_ran.stdout.text().is_empty());

        let attached = bounded(Keep::All { cap: 64 }, Keep::Nothing, Duration::from_secs(5))
            .run(&mut sh("cut -d' ' -f6 /proc/$$/stat"))
            .unwrap();
        // SAFETY: asks for this process's own session id.
        let ours = unsafe { libc::getsid(0) };
        assert_eq!(attached.stdout.text().trim(), ours.to_string());

        let path_only = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH)
            .open("/")
            .unwrap();
        assert!(
            Pipe::new(
                Some(OwnedFd::from(path_only)),
                Keep::Tail(64),
                Stream::Stdout,
            )
            .is_err()
        );
        assert!(Pipe::new(None, Keep::Nothing, Stream::Stdout).is_ok());
    }

    /// `Apart::Session` puts the child in its own session and kills every
    /// descendant both on timeout and when the program exits cleanly (#2755).
    #[cfg(target_os = "linux")]
    #[test]
    fn apart_session_isolates_and_kills_descendants() {
        let dir = tempfile::tempdir().unwrap();

        let timeout_pids = dir.path().join("timeout.pids");
        let run = Bounded {
            stdout: Keep::Nothing,
            stderr: Keep::Nothing,
            apart: Apart::Session,
            limit: Duration::from_millis(500),
            retry_busy: false,
        }
        .run(&mut sh(&format!(
            "sleep 30 & echo $$ $! $(cut -d' ' -f6 /proc/$$/stat) > '{}'; wait",
            timeout_pids.display()
        )));
        assert!(matches!(run, Err(RunError::TimedOut)), "{run:?}");
        let pids: Vec<i32> = std::fs::read_to_string(&timeout_pids)
            .unwrap()
            .split_whitespace()
            .map(|p| p.parse().unwrap())
            .collect();
        let [shell, helper, session] = pids[..] else {
            panic!("{pids:?}");
        };
        assert_eq!(session, shell, "it leads a session of its own");
        assert!(wait_gone(shell), "the program is killed");
        assert!(wait_gone(helper), "and what it started with it");

        let exit_pid = dir.path().join("exit.pid");
        let started = Instant::now();
        let ran = Bounded {
            stdout: Keep::All { cap: 64 },
            stderr: Keep::Nothing,
            apart: Apart::Session,
            limit: Duration::from_secs(20),
            retry_busy: false,
        }
        .run(&mut sh(&format!(
            "sleep 30 & echo $! > '{}'; echo answer",
            exit_pid.display()
        )))
        .unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "answered at exit"
        );
        assert_eq!(ran.stdout.text(), "answer\n");
        assert!(ran.status.success());
        let leftover: i32 = std::fs::read_to_string(&exit_pid)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(wait_gone(leftover), "job left running is killed at exit");
    }

    /// `Apart::Group` stays in croft's session with its own process group,
    /// killing descendants on timeout while keeping helpers left after clean exit.
    #[cfg(target_os = "linux")]
    #[test]
    fn apart_group_kills_on_timeout_but_keeps_on_clean_exit() {
        let dir = tempfile::tempdir().unwrap();

        let timeout_pids = dir.path().join("group.pids");
        let run = Bounded {
            stdout: Keep::Nothing,
            stderr: Keep::Nothing,
            apart: Apart::Group,
            limit: Duration::from_millis(500),
            retry_busy: false,
        }
        .run(&mut sh(&format!(
            "sleep 30 & echo $$ $! $(cut -d' ' -f5,6 /proc/$$/stat) > '{}'; wait",
            timeout_pids.display()
        )));
        assert!(matches!(run, Err(RunError::TimedOut)), "{run:?}");
        let pids: Vec<i32> = std::fs::read_to_string(&timeout_pids)
            .unwrap()
            .split_whitespace()
            .map(|p| p.parse().unwrap())
            .collect();
        let [shell, helper, group, session] = pids[..] else {
            panic!("{pids:?}");
        };
        assert_eq!(group, shell, "it leads a group of its own");
        // SAFETY: asks for this process's own session id.
        assert_eq!(session, unsafe { libc::getsid(0) }, "in croft's session");
        assert!(wait_gone(shell), "the program is killed");
        assert!(wait_gone(helper), "and what it started with it");

        let kept_pid = dir.path().join("kept.pid");
        let ran = Bounded {
            stdout: Keep::Nothing,
            stderr: Keep::Nothing,
            apart: Apart::Group,
            limit: Duration::from_secs(20),
            retry_busy: false,
        }
        .run(&mut sh(&format!(
            "sleep 30 </dev/null >/dev/null 2>&1 & echo $! > '{}'",
            kept_pid.display()
        )))
        .unwrap();
        assert!(ran.status.success());
        let daemon: i32 = std::fs::read_to_string(&kept_pid)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        std::thread::sleep(Duration::from_millis(200));
        let kept = !gone(daemon);
        // SAFETY: a plain signal to the helper this test started.
        unsafe { libc::kill(daemon, libc::SIGKILL) };
        assert!(kept, "what it left running after clean exit is kept");
    }

    /// #2903 review: a run nobody wants any more is killed, with what it
    /// started when it runs apart, long before its limit, and says it was
    /// stopped rather than how the program ended.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_unwanted_run_is_killed_with_what_it_started() {
        let dir = tempfile::tempdir().unwrap();
        let pids = dir.path().join("pids");
        let unwanted = std::sync::Arc::new(AtomicBool::new(false));
        let flag = unwanted.clone();
        let pids_at = pids.clone();
        let setter = std::thread::spawn(move || {
            let until = Instant::now() + Duration::from_secs(10);
            while !pids_at.exists() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(5));
            }
            flag.store(true, Ordering::Relaxed);
        });
        let started = Instant::now();
        let run = Bounded {
            stdout: Keep::Nothing,
            stderr: Keep::Nothing,
            apart: Apart::Session,
            limit: Duration::from_secs(60),
            retry_busy: false,
        }
        .run_unless(
            &mut sh(&format!(
                "sleep 30 & echo $$ $! > '{}.tmp' && mv '{0}.tmp' '{0}'; wait",
                pids.display()
            )),
            &unwanted,
        );
        setter.join().unwrap();
        assert!(run.is_none(), "{run:?}");
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "stopped at once"
        );
        let pids = std::fs::read_to_string(&pids).unwrap();
        let pids: Vec<i32> = pids
            .split_whitespace()
            .map(|p| p.parse().unwrap())
            .collect();
        let [shell, helper] = pids[..] else {
            panic!("{pids:?}");
        };
        assert!(wait_gone(shell), "the program is killed");
        assert!(wait_gone(helper), "and what it started with it");
    }
}

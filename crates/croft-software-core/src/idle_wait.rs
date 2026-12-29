//! Wait for input, UI notifications, socket traffic, or the next timer.
use std::io::{self, IsTerminal, Read, Write};
use std::os::fd::{AsRawFd, BorrowedFd, IntoRawFd};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{OnceLock, mpsc};
use std::time::Duration;

use crossterm::event;

static WAKE: OnceLock<Option<(UnixStream, UnixStream)>> = OnceLock::new();

// Coalesce notifications while the UI is busy drawing.
static PENDING: AtomicBool = AtomicBool::new(false);

pub fn notify() {
    if let Some(Some((_, writer))) = WAKE.get()
        && !PENDING.swap(true, Ordering::Relaxed)
        && (&*writer).write(&[1]).is_err()
    {
        PENDING.store(false, Ordering::Relaxed);
    }
}

pub fn init() {
    WAKE.get_or_init(|| {
        if !io::stdin().is_terminal() {
            return None;
        }
        let (reader, writer) = UnixStream::pair().ok()?;
        reader.set_nonblocking(true).ok()?;
        writer.set_nonblocking(true).ok()?;
        Some((reader, writer))
    });
}

static ENDING: AtomicBool = AtomicBool::new(false);

/// When the first signal to end came, in seconds of the monotonic clock.
static ENDING_SINCE: AtomicU64 = AtomicU64::new(0);

/// After this many seconds one more signal ends a croft that did not manage to.
const END_IN: u64 = 3;

/// A file that never has anything to read and never ends.
static SILENCE: AtomicI32 = AtomicI32::new(-1);

/// Everything called here is allowed in a signal handler.
extern "C" fn on_ending(signal: libc::c_int) {
    let mut now: libc::timespec = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) };
    let now = (now.tv_sec as u64).max(1);
    let since = ENDING_SINCE.compare_exchange(0, now, Ordering::Relaxed, Ordering::Relaxed);
    if since.is_err_and(|since| now.saturating_sub(since) >= END_IN) {
        unsafe {
            libc::signal(signal, libc::SIG_DFL);
            libc::raise(signal);
        }
    }
    if terminal_is_gone() {
        // crossterm 0.29 reads on for ever at the end of its terminal, with no
        // way out. Reading this, it finds nothing and returns.
        unsafe { libc::dup2(SILENCE.load(Ordering::Relaxed), libc::STDIN_FILENO) };
    }
    ENDING.store(true, Ordering::Relaxed);
    notify();
}

fn terminal_is_gone() -> bool {
    let mut stdin = libc::pollfd {
        fd: libc::STDIN_FILENO,
        events: libc::POLLIN,
        revents: 0,
    };
    let seen = unsafe { libc::poll(&mut stdin, 1, 0) };
    seen > 0 && stdin.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0
}

/// Have [`ending`] tell of a terminal that was closed and of a request to
/// terminate, in place of ending croft on the spot, unless whoever started
/// croft had it ignored. Terminals send the signal again and again while
/// croft ends, so those do no harm; one that comes three seconds after the
/// first ends a croft too stuck to act on it.
pub fn watch_for_the_end() {
    // With its input redirected, croft reads another file than the handler
    // can replace, and ends on the spot as before.
    if !io::stdin().is_terminal() {
        return;
    }
    let Ok((silence, other_end)) = UnixStream::pair() else {
        return;
    };
    if silence.set_nonblocking(true).is_err() {
        return;
    }
    SILENCE.store(silence.into_raw_fd(), Ordering::Relaxed);
    // Open as long as croft runs, or the silence would end.
    std::mem::forget(other_end);
    for signal in [libc::SIGHUP, libc::SIGTERM] {
        // Zeroes are a valid `sigaction`, with an empty mask.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_ending as *const () as usize;
            let mut before: libc::sigaction = std::mem::zeroed();
            libc::sigaction(signal, &action, &mut before);
            if before.sa_sigaction == libc::SIG_IGN {
                // As `nohup` has it.
                libc::sigaction(signal, &before, std::ptr::null_mut());
            }
        }
    }
}

/// Whether croft was told to end, by the terminal's closing or a signal.
pub fn ending() -> bool {
    ENDING.load(Ordering::Relaxed)
}

/// Whether the terminal has sent something that nobody has read yet.
pub fn input_is_waiting() -> bool {
    let mut bytes: libc::c_int = 0;
    let done = unsafe { libc::ioctl(libc::STDIN_FILENO, libc::FIONREAD, &mut bytes) };
    done == 0 && bytes > 0
}

/// Queue the result before waking the UI so the next pass can collect it.
pub trait SendToUi<T> {
    fn send_to_ui(&self, value: T) -> Result<(), mpsc::SendError<T>>;
}

impl<T> SendToUi<T> for mpsc::Sender<T> {
    fn send_to_ui(&self, value: T) -> Result<(), mpsc::SendError<T>> {
        self.send(value)?;
        notify();
        Ok(())
    }
}

pub fn poll(timeout: Duration, sockets: [Option<BorrowedFd<'_>>; 4]) -> io::Result<bool> {
    let Some(Some((reader, _))) = WAKE.get() else {
        // Crossterm may use /dev/tty when stdin is redirected.
        return event::poll(timeout.min(Duration::from_millis(8)));
    };
    // Crossterm can already have decoded events from an earlier read.
    if event::poll(Duration::ZERO)? {
        return Ok(true);
    }
    let mut fds = [libc::STDIN_FILENO, reader.as_raw_fd(), -1, -1, -1, -1].map(|fd| libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    });
    for (source, fd) in sockets.into_iter().zip(&mut fds[2..]) {
        if let Some(source) = source {
            fd.fd = source.as_raw_fd();
        }
    }
    let millis = timeout.as_micros().div_ceil(1000).min(i32::MAX as u128) as i32;
    // The wake socket is static; the other sockets are borrowed for this poll.
    let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, millis) };
    if ready < 0 {
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
    if fds[1].revents != 0 {
        let _ = (&*reader).read(&mut [0]);
        PENDING.store(false, Ordering::Relaxed);
    }
    // Crossterm owns resize handling, including when another thread received
    // SIGWINCH and this poll hasn't seen stdin become readable.
    event::poll(Duration::ZERO)
}

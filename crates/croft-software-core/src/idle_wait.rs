//! Wait for input, UI notifications, socket traffic, or the next timer.
use std::io::{self, IsTerminal, Read, Write};
use std::os::fd::{AsRawFd, BorrowedFd};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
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

extern "C" fn on_ending(_: libc::c_int) {
    ENDING.store(true, Ordering::Relaxed);
    // An atomic and a write: both are allowed in a signal handler.
    notify();
}

/// Have [`ending`] tell of a terminal that was closed and of a request to
/// terminate, in place of ending croft on the spot, unless whoever started
/// croft had it ignored. Only the first of each: a
/// croft too stuck to act on it still goes at the second.
pub fn watch_for_the_end() {
    for signal in [libc::SIGHUP, libc::SIGTERM] {
        // Zeroes are a valid `sigaction`, with an empty mask; the handler only
        // stores and writes.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_ending as *const () as usize;
            action.sa_flags = libc::SA_RESETHAND;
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

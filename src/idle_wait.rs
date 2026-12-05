//! Wake the idle UI for keyboard input or newly rendered PTY output.
use std::io::{self, IsTerminal, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crossterm::event;

static WAKE: OnceLock<Option<(UnixStream, UnixStream)>> = OnceLock::new();

// Coalesce bursts across panes while the UI is busy drawing.
static PENDING: AtomicBool = AtomicBool::new(false);

pub fn terminal_dirty() {
    if let Some(Some((_, writer))) = WAKE.get()
        && !PENDING.swap(true, Ordering::Relaxed)
        && (&*writer).write(&[1]).is_err()
    {
        PENDING.store(false, Ordering::Relaxed);
    }
}

pub fn poll(timeout: Duration) -> io::Result<bool> {
    let pair = WAKE.get_or_init(|| {
        if !io::stdin().is_terminal() {
            return None;
        }
        let (reader, writer) = UnixStream::pair().ok()?;
        reader.set_nonblocking(true).ok()?;
        writer.set_nonblocking(true).ok()?;
        Some((reader, writer))
    });
    let Some((reader, _)) = pair else {
        // Crossterm may use /dev/tty when stdin is redirected.
        return event::poll(timeout);
    };
    // Crossterm can already have decoded events from an earlier read.
    if event::poll(Duration::ZERO)? {
        return Ok(true);
    }
    let mut fds = [libc::STDIN_FILENO, reader.as_raw_fd()].map(|fd| libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    });
    // Both descriptors stay open for the duration of the call.
    let ready = unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout.as_millis() as i32) };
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
    // Keep decoding and resize handling with crossterm.
    event::poll(Duration::ZERO)
}

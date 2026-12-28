//! Asking a program one question and reading its answer.

use std::process::Command;
use std::time::Duration;

/// Run a probe, `cmd`, to its exit or `timeout`: a program asked one
/// question whose answer it prints last, such as a login shell asked where
/// `node` is (a shell with a chatty or blocking rc must never wedge croft).
/// Returns the end of its stdout, decoded lossily so one stray byte from an
/// rc cannot hide the rest, or `None` when it could not start or outlived
/// `timeout`.
///
/// Its stdout is read as it runs, so an rc that prints more than a pipe
/// holds cannot block the probe, and only the last [`PROBE_TAIL`] bytes are
/// kept, where the answer is. One that runs in a session of its own
/// ([`crate::proc::Apart::Session`]), as [`crate::node`]'s probe does, is
/// killed with everything it started once croft is done with it, at its
/// exit or at `timeout`, so whatever its rc left running goes with it
/// (#2755).
pub fn run_probe(
    cmd: &mut Command,
    timeout: Duration,
    apart: crate::proc::Apart,
) -> Option<String> {
    // A program written a moment ago (a test's stand-in interpreter) is "Text
    // file busy" while another thread's forked child still holds its write
    // descriptor; that read as "no version" instead of waiting it out.
    let ran = crate::proc::Bounded {
        stdout: crate::proc::Keep::Tail(PROBE_TAIL),
        stderr: crate::proc::Keep::Nothing,
        apart,
        limit: timeout,
        retry_busy: true,
    }
    .run(cmd)
    .ok()?;
    Some(ran.stdout.text())
}

/// How much of a probe's stdout [`run_probe`] keeps: its last 64 KiB, which
/// hold its answer after any rc chatter before it.
pub const PROBE_TAIL: usize = 64 * 1024;

#[cfg(test)]
mod tests {
    use super::*;

    /// A login shell with a chatty rc (a `fastfetch` banner, `set -x`
    /// tracing) can emit more than the OS pipe buffer. The child then blocks
    /// in write() and never exits, so waiting for exit before reading
    /// deadlocks until the timeout and reports node as missing. Output must
    /// be drained while the child runs.
    #[test]
    fn a_probe_survives_output_larger_than_the_pipe_buffer() {
        let out = run_probe(
            Command::new("/bin/sh").args(["-c", "yes croft | head -c 200000; echo answer"]),
            Duration::from_secs(3),
            crate::proc::Apart::No,
        )
        .expect("the probe answers");
        assert_eq!(out.len(), PROBE_TAIL, "only the end is kept");
        assert!(out.ends_with("answer\n"), "{:?}", &out[out.len() - 20..]);
    }
}

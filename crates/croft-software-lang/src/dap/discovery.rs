//! Discovery of attachable Python processes.
//!
//! The enumeration itself is impure (it snapshots the process table via
//! `sysinfo` and runs each candidate interpreter with `--version`), but it is
//! built entirely from the pure, tested helpers in
//! [`super::remote_attach`]. Only processes running CPython >= 3.14 (those with
//! `sys.remote_exec`) are returned, so the picker never offers a target that
//! would fail to attach.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

use super::remote_attach::{PyVersion, is_python_process};

/// `--version` flag, understood by every CPython.
const VERSION_FLAG: &str = "--version";
/// Cap on the command-line summary shown in the picker so one long argv can't
/// blow out the row width. The picker cuts it again to fit its popup.
const CMD_SUMMARY_MAX: usize = 160;

/// A running CPython process that can be attached to (>= 3.14).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PyTarget {
    pub pid: u32,
    pub version: PyVersion,
    /// The interpreter binary, reused as the pdb *client* (`-m pdb -p`).
    pub exe: PathBuf,
    /// One-line, picker-ready label.
    pub label: String,
}

/// Enumerate attachable CPython processes, newest-looking first by pid.
///
/// Skips croft's own process, anything that is not a CPython interpreter, a
/// `-m pdb -p` attach client (croft's own, from an earlier attach), any
/// process whose interpreter version cannot be resolved, and any interpreter
/// older than 3.14.
pub fn attachable_python_targets() -> Vec<PyTarget> {
    let mut sys = System::new();
    // The plain `refresh_processes` reads no argv, so every row's command
    // line was empty (#868). Threads are left out: on Linux each would be
    // listed as a process of its own, one row per thread.
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing()
            .without_tasks()
            .with_exe(UpdateKind::OnlyIfNotSet)
            .with_cmd(UpdateKind::OnlyIfNotSet),
    );
    let self_pid = std::process::id();

    let rows: Vec<(u32, PyVersion, PathBuf, String)> = sys
        .processes()
        .iter()
        .filter_map(|(pid, proc_)| {
            let pid = pid.as_u32();
            if pid == self_pid {
                return None;
            }
            let name = proc_.name().to_string_lossy();
            let exe = proc_.exe();
            if !is_python_process(&name, exe) {
                return None;
            }
            let exe = exe?;
            if is_pdb_attach_client(proc_.cmd()) {
                return None;
            }
            let version = interpreter_version(exe)?;
            if !version.supports_remote_attach() {
                return None;
            }
            Some((pid, version, exe.to_path_buf(), summarize_cmd(proc_.cmd())))
        })
        .collect();
    labelled_targets(rows)
}

/// The picker's targets for `(pid, version, exe, command line)` rows, by
/// pid, each label's PID column padded to the widest PID listed (#868): 4-
/// and 5-digit PIDs in one list otherwise push the version and command line
/// out of line from row to row.
fn labelled_targets(mut rows: Vec<(u32, PyVersion, PathBuf, String)>) -> Vec<PyTarget> {
    rows.sort_by_key(|(pid, ..)| *pid);
    let pid_width = rows
        .iter()
        .map(|(pid, ..)| pid.to_string().len())
        .max()
        .unwrap_or(0);
    rows.into_iter()
        .map(|(pid, version, exe, summary)| PyTarget {
            pid,
            version,
            exe,
            label: target_label(pid, pid_width, version, &summary),
        })
        .collect()
}

/// Run `<exe> --version` and parse the reported CPython version. Older
/// interpreters print to stderr, newer ones to stdout, so both are consulted.
/// Returns `None` if the process cannot be run or the output is unparseable.
fn interpreter_version(exe: &Path) -> Option<PyVersion> {
    let out = Command::new(exe).arg(VERSION_FLAG).output().ok()?;
    PyVersion::parse(&String::from_utf8_lossy(&out.stdout))
        .or_else(|| PyVersion::parse(&String::from_utf8_lossy(&out.stderr)))
}

/// Collapse a process argv into a single bounded line for display.
///
/// The interpreter shows by its file name (#1283): a uv, pyenv or venv path
/// filled the whole line, so every row read ".../bin/python" and the
/// arguments that tell processes apart never showed. The row's version
/// column says which interpreter it is, and [`PyTarget::exe`] keeps the full
/// path. A line still over the cap loses its middle, marked with `…`, so
/// the script and its arguments at the end stay.
fn summarize_cmd(cmd: &[OsString]) -> String {
    let joined = cmd
        .iter()
        .enumerate()
        .map(|(i, s)| match Path::new(s).file_name() {
            Some(name) if i == 0 => name.to_string_lossy(),
            _ => s.to_string_lossy(),
        })
        .collect::<Vec<_>>()
        .join(" ");
    elide_middle(&joined, CMD_SUMMARY_MAX)
}

/// `s` cut to at most `max` chars by dropping its middle for one `…`,
/// keeping a third of what fits from the start and the rest from the end.
pub fn elide_middle(s: &str, max: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max {
        return s.to_string();
    }
    let keep = max.saturating_sub(1);
    let head = keep / 3;
    let tail = keep - head;
    let mut out: String = chars[..head].iter().collect();
    out.push('…');
    out.extend(&chars[chars.len() - tail..]);
    out
}

/// Whether `cmd` is a `python -m pdb -p <pid>` attach client, the process an
/// earlier attach left running (#868). It is a debugger, not a program to
/// debug, and listing it beside its target offered to attach to itself.
fn is_pdb_attach_client(cmd: &[OsString]) -> bool {
    let args: Vec<_> = cmd.iter().skip(1).map(|a| a.to_string_lossy()).collect();
    let Some(module_at) = pdb_arguments_at(&args) else {
        return false;
    };
    // pdb's own options, up to the script it debugs: a `-p` after that is
    // the script's argument, and `python -m pdb app.py` is a real target.
    let mut rest = args[module_at..].iter();
    while let Some(a) = rest.next() {
        match a.as_ref() {
            "-p" | "--pid" => return true,
            a if a.starts_with("--pid=") => return true,
            "-c" | "--command" => {
                rest.next();
            }
            a if a.starts_with('-') => {}
            _ => return false,
        }
    }
    false
}

/// Where pdb's own arguments start in `args` (an interpreter's argv without
/// argv[0]) when it runs `-m pdb`, else None (#868). Only the interpreter's
/// options are read, the way CPython reads them: they end at the script (the
/// first non-option, or `-` for stdin, or whatever follows `--`), at `-c`,
/// whose code and everything after it are the program's, and at `-m`, whose
/// module decides. Short options combine (`-um pdb`), and `-W`, `-X` and
/// `--check-hash-based-pycs` take a value, from the rest of their group or
/// the next argument, which is never the script.
fn pdb_arguments_at(args: &[std::borrow::Cow<'_, str>]) -> Option<usize> {
    let mut next = 0;
    while let Some(arg) = args.get(next) {
        next += 1;
        if let Some(long) = arg.strip_prefix("--") {
            match long {
                "" => return None,
                "check-hash-based-pycs" => next += 1,
                _ => {}
            }
            continue;
        }
        // Not an option: the script (`-` is stdin's), where options end.
        let group = arg.strip_prefix('-').filter(|g| !g.is_empty())?;
        for (at, flag) in group.char_indices() {
            let value = &group[at + flag.len_utf8()..];
            match flag {
                'c' => return None,
                'm' => {
                    let module = if value.is_empty() {
                        next += 1;
                        args.get(next - 1)?.as_ref()
                    } else {
                        value
                    };
                    return (module == "pdb").then_some(next);
                }
                'W' | 'X' => {
                    if value.is_empty() {
                        next += 1;
                    }
                    break;
                }
                _ => {}
            }
        }
    }
    None
}

/// Build the picker row label: pid (left-aligned in `pid_width` columns),
/// interpreter version, then the command line.
fn target_label(pid: u32, pid_width: usize, version: PyVersion, cmd_summary: &str) -> String {
    format!(
        "PID {pid:<pid_width$}  ·  Python {}.{}.{}  ·  {cmd_summary}",
        version.major, version.minor, version.patch
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(major: u32, minor: u32, patch: u32) -> PyVersion {
        PyVersion {
            major,
            minor,
            patch,
        }
    }

    fn argv(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    /// Where a label's version column starts, in characters.
    fn version_column(label: &str) -> usize {
        label[..label.find("Python").expect("a version")]
            .chars()
            .count()
    }

    /// A CPython 3.14+ to run a target under, or None: attaching needs one,
    /// so the listing test skips without it.
    fn python_314() -> Option<PathBuf> {
        let mut candidates: Vec<PathBuf> = ["python3.14", "python3.15", "python3"]
            .into_iter()
            .map(PathBuf::from)
            .collect();
        if let Some(home) = std::env::var_os("HOME") {
            candidates.push(PathBuf::from(home).join(".croft/debug-venv/bin/python"));
        }
        if let Ok(out) = Command::new("uv").args(["python", "find", "3.14"]).output() {
            let found = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !found.is_empty() {
                candidates.push(PathBuf::from(found));
            }
        }
        candidates
            .into_iter()
            .find(|p| interpreter_version(p).is_some_and(|v| v.supports_remote_attach()))
    }

    /// Kills the spawned target however the test ends.
    struct Reap(std::process::Child);

    impl Drop for Reap {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// #1283: command summaries shorten `argv[0]` to its basename, keep short
    /// commands whole, handle empty argv, and middle-elide overlong commands.
    #[test]
    fn summarize_cmd_formats_short_full_path_empty_and_overlong_argvs() {
        let cases: &[(&[&str], &str)] = &[
            (&[], ""),
            (&["python3.14"], "python3.14"),
            (
                &["python3.14", "app.py", "--port=8000"],
                "python3.14 app.py --port=8000",
            ),
            (
                &["python3", "manage.py", "runserver"],
                "python3 manage.py runserver",
            ),
            (
                &[
                    "/root/.local/share/uv/python/cpython-3.14.0-linux-x86_64-gnu/bin/python3.14",
                    "-m",
                    "http.server",
                    "8766",
                ],
                "python3.14 -m http.server 8766",
            ),
        ];
        for (args, expected) in cases {
            assert_eq!(summarize_cmd(&argv(args)), *expected, "{args:?}");
        }

        let long = "x".repeat(300);
        let out = summarize_cmd(&argv(&["python3", "worker.py", &long, "--queue", "emails"]));
        assert_eq!(out.chars().count(), CMD_SUMMARY_MAX);
        assert!(out.starts_with("python3 worker.py x"), "{out}");
        assert!(out.ends_with("x --queue emails"), "{out}");
        assert_eq!(out.matches('…').count(), 1, "{out}");
    }

    /// #868: only CPython `-m pdb -p/--pid` attach clients are filtered out;
    /// interpreter options (including combined short flags and value-taking
    /// flags) are read through, while script args and non-pdb modules stay
    /// attachable.
    #[test]
    fn is_pdb_attach_client_matches_only_cpython_pdb_attach_invocations() {
        let clients: &[&[&str]] = &[
            &["/usr/bin/python3.14", "-m", "pdb", "-p", "4321"],
            &["python3", "-mpdb", "--pid=4321"],
            &["python3", "-m", "pdb", "-c", "continue", "--pid", "9"],
            &["python3", "-X", "dev", "-m", "pdb", "-p", "123"],
            &[
                "python3", "-Xdev", "-W", "ignore", "-u", "-m", "pdb", "--pid", "1",
            ],
            &[
                "python3",
                "--check-hash-based-pycs",
                "never",
                "-m",
                "pdb",
                "-p",
                "1",
            ],
            &["python3", "-IB", "-um", "pdb", "-p", "1"],
            &["python3", "-uX", "dev", "-mpdb", "-p", "1"],
        ];
        for client in clients {
            assert!(is_pdb_attach_client(&argv(client)), "{client:?}");
        }

        let targets: &[&[&str]] = &[
            &["python3", "-m", "pdb", "app.py", "-p", "80"],
            &["python3", "serve.py", "-p", "8000"],
            &["python3", "-m", "http.server", "-p"],
            &["python3"],
            &["python3", "tool.py", "-m", "pdb", "-p", "80"],
            &["python3", "-c", "code", "-m", "pdb", "-p", "5"],
            &["python3", "-X", "dev", "tool.py", "-m", "pdb", "-p", "1"],
            &["python3", "-", "-m", "pdb", "-p", "1"],
            &["python3", "--", "tool.py", "-m", "pdb", "-p", "1"],
            &["python3", "-W", "ignore", "tool.py"],
            &["python3", "-W", "ignore", "tool.py", "-p", "1"],
            &["python3", "-uc", "import pdb", "-m", "pdb", "-p", "1"],
            &["python3", "-m", "pdbpp", "-p", "1"],
            &["python3", "-mpdbx", "--pid=1"],
            &["python3", "-m", "pdb"],
            &["python3", "-m", "pdb", "-c", "continue"],
        ];
        for target in targets {
            assert!(!is_pdb_attach_client(&argv(target)), "{target:?}");
        }
    }

    /// #868: picker rows sort by PID, pad the PID column to the widest listed
    /// PID so later columns align, and leave single/equal-width/empty lists
    /// unpadded.
    #[test]
    fn labelled_targets_sorts_by_pid_and_pads_to_widest_pid() {
        let exe = PathBuf::from("/usr/bin/python3.14");
        let rows = labelled_targets(vec![
            (
                51234,
                v(3, 14, 2),
                exe.clone(),
                String::from("python3.14 worker.py"),
            ),
            (
                812,
                v(3, 14, 2),
                exe.clone(),
                String::from("python3.14 a.py"),
            ),
            (
                4321,
                v(3, 14, 2),
                exe.clone(),
                String::from("python3.14 -m app"),
            ),
        ]);
        assert_eq!(
            rows.iter().map(|t| t.pid).collect::<Vec<_>>(),
            [812, 4321, 51234]
        );
        let columns: Vec<usize> = rows.iter().map(|t| version_column(&t.label)).collect();
        assert!(columns.iter().all(|c| *c == columns[0]), "{rows:#?}");
        assert!(
            rows[0].label.starts_with("PID 812    ·"),
            "{}",
            rows[0].label
        );
        assert!(
            rows[2].label.ends_with("·  python3.14 worker.py"),
            "{}",
            rows[2].label
        );

        let one = labelled_targets(vec![(
            4321,
            v(3, 14, 2),
            exe.clone(),
            String::from("app.py --serve"),
        )]);
        assert_eq!(
            one[0].label,
            "PID 4321  ·  Python 3.14.2  ·  app.py --serve"
        );
        let same = labelled_targets(vec![
            (4321, v(3, 14, 2), exe.clone(), String::from("a.py")),
            (1234, v(3, 14, 2), exe, String::from("b.py")),
        ]);
        assert!(
            same.iter()
                .all(|t| t.label.starts_with("PID ") && !t.label.contains("   ·"))
        );
        assert!(labelled_targets(Vec::new()).is_empty());
    }

    /// #868: a live threaded CPython 3.14+ target is listed once (threads
    /// excluded) and its picker label includes the command line.
    #[test]
    fn live_threaded_target_is_listed_once_with_command_line() {
        let Some(python) = python_314() else {
            eprintln!("skipping: no CPython 3.14+ found");
            return;
        };
        // The marker leads the command line, inside the label's cap.
        let marker = format!("threaded{}", std::process::id());
        let script = format!(
            "{marker} = 1\n\
             import threading, time\n\
             for _ in range(3): threading.Thread(target=time.sleep, args=(30,), daemon=True).start()\n\
             time.sleep(30)\n"
        );
        let target = Reap(
            Command::new(&python)
                .args(["-c", &script])
                .spawn()
                .expect("spawn the target"),
        );
        let pid = target.0.id();
        let mut label = None;
        crate::test_budget::await_spawned(
            std::time::Duration::from_millis(500),
            "the threaded python to be listed",
            || {
                label = attachable_python_targets()
                    .into_iter()
                    .find(|t| t.pid == pid)
                    .map(|t| t.label);
                // A PID can be visible before the first complete argv sample.
                label
                    .as_ref()
                    .is_some_and(|s| s.contains(&format!("-c {marker}")))
            },
        );
        let label = label.unwrap();
        assert!(
            label.contains(&format!("-c {marker}")),
            "the row names the command line: {label}"
        );

        // Give the threads time to start, then verify only the process is listed.
        std::thread::sleep(std::time::Duration::from_millis(300));
        let pids: Vec<u32> = attachable_python_targets()
            .into_iter()
            .filter(|t| t.label.contains(&marker))
            .map(|t| t.pid)
            .collect();
        assert_eq!(pids, [pid]);
    }
}

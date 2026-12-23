//! Live Run: a Python file that runs itself as you type.
//!
//! The debugger answers "what is `x` here?" once you have set a breakpoint,
//! launched a session, and stepped to the line. Live Run answers it for every
//! line at once, continuously: each pause in typing re-runs the buffer and
//! paints what happened beside the code, the values each assignment produced
//! (with a loop's history, `i = 0, 1, 2 … 9 ×10`), what a line printed, what a
//! function returned, which lines never ran, and where the run died.
//!
//! # What runs, and where
//!
//! The BUFFER runs, not the file on disk: the point is to see the edit you
//! have not saved yet. It is piped to the project's interpreter (its `.venv`
//! python when there is one, so the project's imports resolve) with
//! [`INSTRUMENTER`], which rewrites the AST to record values and writes a JSON
//! report. The run has the file's own directory as cwd and `sys.path[0]`, so
//! relative opens and sibling imports behave as they would from a terminal.
//!
//! Running code on every keystroke is only acceptable because it is opt-in
//! per FILE: toggling Live Run arms the active file and no other, so opening
//! a script that deletes things never runs it on its own.
//!
//! # Why a stale annotation is never shown
//!
//! A run answers for the text it was given, and the buffer keeps moving while
//! it is in flight. Every report therefore carries the lines it ran, and the
//! editor paints a line's note only while that line is still byte-identical to
//! what ran. An edited line goes bare until the next run lands, rather than
//! wearing a value its current text never produced.

use crate::idle_wait::SendToUi;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{Receiver, Sender};
use std::time::Duration;

/// The name of Live Run's runner thread, which the crash notice names.
pub const THREAD: &str = "croft-live-run";

use crate::jobs::{Start, Worker, WorkerPoll};

/// The Python side: an AST rewrite plus a JSON report writer.
pub const INSTRUMENTER: &str = include_str!("../assets/live_run/instrument.py");

/// How long a run may take before the instrumenter interrupts it and reports
/// the line it was stuck on. Long enough for real scripts, short enough that
/// an accidental `while True` costs a blink.
pub const RUN_BUDGET: Duration = Duration::from_secs(3);

/// Grace past [`RUN_BUDGET`] before the process is killed outright: the
/// interpreter's own alarm cannot interrupt a C call that ignores signals.
const KILL_GRACE: Duration = Duration::from_secs(2);

/// Quiet time after the last edit before a re-run, so a burst of typing costs
/// one run rather than one per key.
pub const DEBOUNCE: Duration = Duration::from_millis(350);

/// Longest single value shown before it is elided in the middle.
const MAX_VALUE_CHARS: usize = 40;

/// What a trailer segment reports, which picks its colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A value an assignment, loop, call, or return produced.
    Value,
    /// Text the line printed.
    Output,
    /// The exception the run died with.
    Error,
    /// The run was interrupted for taking too long.
    Timeout,
}

/// One line's trailer, as coloured segments painted left to right.
pub type Note = Vec<(String, Kind)>;

/// Whether a statement line ran, for the line-number colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Coverage {
    Ran,
    NeverRan,
}

/// A finished run, ready for the editor. Line keys are 0-based.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Report {
    pub notes: BTreeMap<usize, Note>,
    pub coverage: BTreeMap<usize, Coverage>,
    /// Everything the run printed, in order (capped by the instrumenter).
    pub stdout: String,
    /// The one-line summary of how the run ended, for the status bar.
    pub summary: String,
}

#[derive(serde::Deserialize)]
struct RawValue {
    k: String,
    n: u64,
    seen: Vec<String>,
    last: String,
}

#[derive(serde::Deserialize)]
struct RawLine {
    line: usize,
    #[serde(default)]
    vals: Vec<RawValue>,
    out: Option<String>,
    #[serde(default)]
    outn: u64,
}

#[derive(serde::Deserialize)]
struct RawError {
    line: usize,
    msg: String,
}

#[derive(serde::Deserialize)]
struct RawReport {
    lines: Vec<RawLine>,
    error: Option<RawError>,
    #[serde(default)]
    stmts: Vec<usize>,
    covered: Option<Vec<usize>>,
    #[serde(default)]
    stdout: String,
    #[serde(default)]
    ms: f64,
    #[serde(default)]
    timed_out: bool,
}

/// Elide a long value in the middle, keeping both ends: the start says what
/// it is and the end is where a growing list's newest element lives.
fn elide(value: &str) -> String {
    let count = value.chars().count();
    if count <= MAX_VALUE_CHARS {
        return value.to_string();
    }
    let head: String = value.chars().take(MAX_VALUE_CHARS / 2).collect();
    let tail: String = value
        .chars()
        .skip(count - (MAX_VALUE_CHARS / 2 - 1))
        .collect();
    format!("{head}\u{2026}{tail}")
}

/// One recorded name as the trailer shows it. A single hit is just its value;
/// repeated hits show the first few and the last, so a loop reads as the
/// sequence it walked: `i = 0, 1, 2 … 9 ×10`.
fn format_value(v: &RawValue) -> String {
    let values = if v.n <= 1 || v.seen.is_empty() {
        elide(&v.last)
    } else {
        let firsts: Vec<String> = v.seen.iter().map(|s| elide(s)).collect();
        let mut s = firsts.join(", ");
        if v.n as usize > v.seen.len() {
            s.push_str(" \u{2026} ");
            s.push_str(&elide(&v.last));
        }
        s.push_str(&format!(" \u{00d7}{}", v.n));
        s
    };
    match v.k.as_str() {
        // Return value and bare expression result: the instrumenter's
        // sentinel labels, never valid identifiers.
        "\u{21a9}" | "\u{2192}" => format!("{} {values}", v.k),
        name => format!("{name} = {values}"),
    }
}

/// Parse the instrumenter's JSON into a [`Report`].
pub fn parse_report(json: &str) -> Result<Report, String> {
    let raw: RawReport =
        serde_json::from_str(json).map_err(|e| format!("unreadable Live Run report: {e}"))?;
    let mut report = Report {
        stdout: raw.stdout,
        ..Report::default()
    };
    for line in raw.lines {
        let Some(idx) = line.line.checked_sub(1) else {
            continue;
        };
        let mut note: Note = Vec::new();
        let values: Vec<String> = line.vals.iter().map(format_value).collect();
        if !values.is_empty() {
            note.push((values.join("  "), Kind::Value));
        }
        if let Some(out) = line.out {
            let mut text = format!("\u{25b8} {out}");
            if line.outn > 1 {
                text.push_str(&format!(" \u{00d7}{}", line.outn));
            }
            note.push((text, Kind::Output));
        }
        if !note.is_empty() {
            report.notes.insert(idx, note);
        }
    }
    if let Some(covered) = raw.covered {
        let ran: BTreeSet<usize> = covered.into_iter().collect();
        for line in raw.stmts {
            let Some(idx) = line.checked_sub(1) else {
                continue;
            };
            let state = if ran.contains(&line) {
                Coverage::Ran
            } else {
                Coverage::NeverRan
            };
            report.coverage.insert(idx, state);
        }
    }
    let ms = if raw.ms >= 100.0 {
        format!("{:.0} ms", raw.ms)
    } else {
        format!("{:.1} ms", raw.ms)
    };
    report.summary = match raw.error {
        Some(err) => {
            let idx = err.line.saturating_sub(1);
            let (glyph, kind) = if raw.timed_out {
                ("\u{23f1}", Kind::Timeout)
            } else {
                ("\u{2716}", Kind::Error)
            };
            // The failure goes LAST on its line: the values that line
            // produced before dying are still true.
            report
                .notes
                .entry(idx)
                .or_default()
                .push((format!("{glyph} {}", err.msg), kind));
            format!("Live Run: {} (line {}, {ms})", err.msg, err.line)
        }
        None => {
            let ran = report
                .coverage
                .values()
                .filter(|c| **c == Coverage::Ran)
                .count();
            format!(
                "Live Run: ok in {ms}, {ran}/{} statements ran",
                report.coverage.len()
            )
        }
    };
    Ok(report)
}

/// A report as one editor tab holds it, with the text it answers for.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct View {
    /// The buffer lines the run executed.
    pub lines: Vec<String>,
    pub report: Report,
}

impl View {
    /// Whether 0-based `idx` still reads exactly as it did when it ran.
    fn current(&self, idx: usize, line: &str) -> bool {
        self.lines.get(idx).is_some_and(|ran| ran == line)
    }

    /// The trailer for `idx`, unless the line has changed since it ran.
    pub fn note(&self, idx: usize, line: &str) -> Option<&Note> {
        self.report
            .notes
            .get(&idx)
            .filter(|_| self.current(idx, line))
    }

    /// Whether `idx` ran, unless the line has changed since.
    pub fn coverage(&self, idx: usize, line: &str) -> Option<Coverage> {
        self.report
            .coverage
            .get(&idx)
            .copied()
            .filter(|_| self.current(idx, line))
    }
}

/// One request: run `lines` as the file at `path`.
#[derive(Clone, Debug)]
pub struct Job {
    pub path: PathBuf,
    pub lines: Vec<String>,
    pub python: PathBuf,
}

/// A run's answer, tagged with exactly what ran so the caller can tell a
/// report for the current text from one for text that has since changed.
#[derive(Debug)]
pub struct Done {
    pub path: PathBuf,
    pub lines: Vec<String>,
    pub outcome: Result<Report, String>,
}

/// The background runner: one thread, newest job per file wins. A thread
/// that crashed is started again, and one that crashes again soon after
/// stops until Live Run is next turned on (#2597).
pub struct Runner {
    worker: Worker<Job, Done>,
}

impl Runner {
    pub fn spawn() -> Self {
        Self::spawn_with(run)
    }

    /// A runner whose thread runs each job with `run_job`: [`run`] outside
    /// tests.
    fn spawn_with(
        run_job: impl Fn(&Job) -> Result<Report, String> + Send + Sync + 'static,
    ) -> Self {
        let worker = Worker::spawn(THREAD, Start::Now, move |job_rx, done_tx| {
            serve(&job_rx, &done_tx, &run_job)
        })
        .expect("spawn live-run thread");
        Runner { worker }
    }

    /// A runner whose first `crashes` threads panic on their first job,
    /// and whose later ones answer every job with an empty report that
    /// says it ran (#2597).
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn crashing(crashes: usize) -> Self {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let runs = AtomicUsize::new(0);
        Self::spawn_with(move |_| {
            if runs.fetch_add(1, Ordering::SeqCst) < crashes {
                panic!("Live Run's runner crashed (on purpose, in a test)");
            }
            Ok(Report {
                summary: String::from("Live Run: ok (stand-in)"),
                ..Report::default()
            })
        })
    }

    pub fn submit(&self, job: Job) {
        self.worker.send(job);
    }

    /// A finished run, nothing more for now, or what happened to a thread
    /// that ended (see [`WorkerPoll`]).
    pub fn poll(&mut self) -> WorkerPoll<Done> {
        self.worker.poll()
    }

    /// Start the runner again as Live Run is turned on, if it stopped after
    /// crashing twice or its thread has ended where no tick saw it yet;
    /// true when a fresh thread started, so what the old one was sent must
    /// be sent again.
    pub fn restart_if_down(&mut self) -> std::io::Result<bool> {
        self.worker.restart_if_down()
    }

    /// Whether it stopped after crashing twice: nothing is sent to it then.
    pub fn is_stopped(&self) -> bool {
        self.worker.is_stopped()
    }

    /// Whether its thread has ended, for a test that must see a crash no
    /// tick has seen.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn has_ended(&mut self) -> bool {
        self.worker.has_ended()
    }
}

/// The runner thread's loop. Typing outpaces runs: only the newest buffer of
/// each file matters, but every armed file with a pending job still runs (the
/// app won't resubmit a file whose text it already sent).
fn serve(
    job_rx: &Receiver<Job>,
    done_tx: &Sender<Done>,
    run_job: &dyn Fn(&Job) -> Result<Report, String>,
) {
    let mut pending: Vec<Job> = Vec::new();
    loop {
        if pending.is_empty() {
            match job_rx.recv() {
                Ok(job) => pending.push(job),
                Err(_) => return,
            }
        }
        while let Ok(newer) = job_rx.try_recv() {
            pending.retain(|j| j.path != newer.path);
            pending.push(newer);
        }
        let job = pending.remove(0);
        let outcome = run_job(&job);
        let done = Done {
            path: job.path,
            lines: job.lines,
            outcome,
        };
        if done_tx.send_to_ui(done).is_err() {
            return;
        }
    }
}

/// The file the instrumenter writes its report to: created exclusively (so a
/// pre-planted symlink at the name cannot redirect the write), owner-only,
/// and removed when the run is done with it.
struct ReportFile(PathBuf);

impl ReportFile {
    fn create() -> std::io::Result<Self> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        let name = format!(
            "croft-live-run-{}-{}-{nanos}.json",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let path = std::env::temp_dir().join(name);
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        opts.open(&path)?;
        Ok(ReportFile(path))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ReportFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// How much of a failed run's stderr is kept for its error line.
const STDERR_TAIL: usize = 16 * 1024;

/// Run one job to completion (or to the kill deadline) and parse its report.
fn run(job: &Job) -> Result<Report, String> {
    let report_file = ReportFile::create().map_err(|e| format!("Live Run: no temp file: {e}"))?;
    let cwd = job
        .path
        .parent()
        .filter(|p| p.is_dir())
        .map(Path::to_path_buf)
        .unwrap_or_else(std::env::temp_dir);
    let mut cmd = Command::new(&job.python);
    cmd.arg("-c")
        .arg(INSTRUMENTER)
        .arg(&job.path)
        .arg(report_file.path())
        .arg(RUN_BUDGET.as_secs_f64().to_string())
        .current_dir(cwd)
        // A live run must not litter the project with bytecode caches.
        .env("PYTHONDONTWRITEBYTECODE", "1");
    let mut source = job.lines.join("\n");
    source.push('\n');
    let limit = RUN_BUDGET + KILL_GRACE;
    // A session of its own, so what the script started (a server, `sleep`
    // in a subprocess) is killed with it when it ends, on time or at the
    // deadline: Live Run re-runs on every pause in typing, and each run left
    // one more behind (#2776). A program the script deliberately detaches
    // into a session of its own (`start_new_session=True`, a daemon) is out
    // of reach, as for the node probe (#2755). The source goes in on stdin only as fast as
    // the interpreter reads it, and stderr is drained while it runs, so
    // neither a script that never reads nor one that floods stderr can hold
    // the run past the deadline.
    crate::proc::Bounded {
        stdout: crate::proc::Keep::Nothing,
        stderr: crate::proc::Keep::Tail(STDERR_TAIL),
        apart: crate::proc::Apart::Session,
        limit,
        retry_busy: false,
    }
    .run_fed(&mut cmd, source.as_bytes())
    .map_err(|e| match e {
        crate::proc::RunError::Spawn(e) => {
            format!("Live Run: cannot start {}: {e}", job.python.display())
        }
        crate::proc::RunError::TimedOut => format!(
            "Live Run: killed after {}s (a call ignored the interrupt)",
            limit.as_secs()
        ),
        crate::proc::RunError::Wait(e) | crate::proc::RunError::Pipe(e) => format!("Live Run: {e}"),
        // Neither stream is kept whole, so neither can be too long.
        crate::proc::RunError::TooLong { .. } => String::from("Live Run: too much output"),
    })
    .and_then(|ran| {
        let json = std::fs::read_to_string(report_file.path()).unwrap_or_default();
        if !json.trim().is_empty() {
            return parse_report(&json);
        }
        let err = ran.stderr.text();
        let last = err.lines().rev().find(|l| !l.trim().is_empty());
        Err(match last {
            Some(line) => format!("Live Run: {}", line.trim()),
            None => String::from("Live Run: the script exited before reporting (os._exit?)"),
        })
    })
}

/// Whether Live Run can run this file at all.
pub fn supports(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|e| e.to_str()),
        Some("py") | Some("pyw")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn report(json: &str) -> Report {
        parse_report(json).expect("parses")
    }

    fn has_python3() -> bool {
        Command::new("python3")
            .arg("--version")
            .output()
            .is_ok_and(|out| out.status.success())
    }

    /// `parse_report` formats single values, loops, return/expression arrows,
    /// repeated output, trailing errors, timeouts, and statement coverage.
    #[test]
    fn parse_report_formats_values_output_errors_and_coverage() {
        let note_cases: [(&str, &str, usize, &str, Kind); 6] = [
            (
                "single assignment",
                r#"{"lines":[{"line":2,"vals":[{"k":"x","n":1,"seen":["5"],"last":"5"}]}],"error":null,"stmts":[2],"covered":[2],"stdout":"","ms":1.0}"#,
                1,
                "x = 5",
                Kind::Value,
            ),
            (
                "long loop with ellipsis",
                r#"{"lines":[{"line":1,"vals":[{"k":"i","n":10,"seen":["0","1","2"],"last":"9"}]}],"error":null,"stmts":[1],"covered":[1]}"#,
                0,
                "i = 0, 1, 2 \u{2026} 9 \u{00d7}10",
                Kind::Value,
            ),
            (
                "short loop without ellipsis",
                r#"{"lines":[{"line":1,"vals":[{"k":"i","n":2,"seen":["0","1"],"last":"1"}]}],"error":null}"#,
                0,
                "i = 0, 1 \u{00d7}2",
                Kind::Value,
            ),
            (
                "return arrow",
                r#"{"lines":[{"line":3,"vals":[{"k":"↩","n":1,"seen":["55"],"last":"55"}]}],"error":null}"#,
                2,
                "\u{21a9} 55",
                Kind::Value,
            ),
            (
                "expression arrow",
                r#"{"lines":[{"line":4,"vals":[{"k":"→","n":1,"seen":["5.0"],"last":"5.0"}]}],"error":null}"#,
                3,
                "\u{2192} 5.0",
                Kind::Value,
            ),
            (
                "repeated printed output",
                r#"{"lines":[{"line":1,"vals":[],"out":"hello","outn":3}],"error":null}"#,
                0,
                "\u{25b8} hello \u{00d7}3",
                Kind::Output,
            ),
        ];
        for (label, json, line_idx, text, kind) in note_cases {
            let r = report(json);
            assert_eq!(
                r.notes[&line_idx],
                vec![(text.to_string(), kind)],
                "{label}"
            );
        }

        // An error lands last on its line, after that line's recorded values.
        let r = report(
            r#"{"lines":[{"line":5,"vals":[{"k":"y","n":1,"seen":["1"],"last":"1"}]}],
                "error":{"line":5,"msg":"ZeroDivisionError: division by zero"},
                "stmts":[5],"covered":[5]}"#,
        );
        let note = &r.notes[&4];
        assert_eq!(note[0].1, Kind::Value);
        assert_eq!(
            note[1],
            (
                String::from("\u{2716} ZeroDivisionError: division by zero"),
                Kind::Error
            )
        );
        assert!(r.summary.contains("line 5"), "{}", r.summary);

        // A timeout gets its own kind.
        let r = report(
            r#"{"lines":[],"error":{"line":3,"msg":"still running after 3s"},"timed_out":true}"#,
        );
        assert_eq!(r.notes[&2][0].1, Kind::Timeout);

        // Ran vs never-ran coverage and missing (`null`) coverage.
        let r = report(r#"{"lines":[],"error":null,"stmts":[1,2,3],"covered":[1,3]}"#);
        assert_eq!(r.coverage[&0], Coverage::Ran);
        assert_eq!(r.coverage[&1], Coverage::NeverRan);
        assert!(r.summary.contains("2/3 statements"), "{}", r.summary);

        let r = report(r#"{"lines":[],"error":null,"stmts":[1,2],"covered":null}"#);
        assert!(r.coverage.is_empty());
    }

    /// Edited lines drop stale notes and coverage, long values elide in the
    /// middle, and only Python file extensions are supported.
    #[test]
    fn view_staleness_elide_and_file_support() {
        let view = View {
            lines: vec![String::from("x = 1"), String::from("y = 2")],
            report: report(
                r#"{"lines":[{"line":1,"vals":[{"k":"x","n":1,"seen":["1"],"last":"1"}]}],
                    "error":null,"stmts":[1,2],"covered":[1,2]}"#,
            ),
        };
        assert!(view.note(0, "x = 1").is_some());
        assert!(
            view.note(0, "x = 10").is_none(),
            "the value is for the old text"
        );
        assert_eq!(view.coverage(1, "y = 2"), Some(Coverage::Ran));
        assert_eq!(view.coverage(1, "y = 3"), None);
        assert_eq!(view.coverage(5, ""), None, "past the end of what ran");

        let long = "a".repeat(30) + &"b".repeat(30);
        let shown = elide(&long);
        assert_eq!(shown.chars().count(), MAX_VALUE_CHARS);
        assert!(shown.starts_with('a') && shown.ends_with('b'));

        for (path, expected) in [
            ("/p/a.py", true),
            ("/p/a.pyw", true),
            ("/p/a.rs", false),
            ("/p/Makefile", false),
        ] {
            assert_eq!(supports(Path::new(path)), expected, "{path}");
        }
    }

    /// End to end against a real interpreter, when the machine has one: the
    /// instrumenter and the parser must agree on the report's shape.
    #[test]
    fn runs_a_real_script_when_python3_is_available() {
        if !has_python3() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("demo.py");
        let lines: Vec<String> = [
            "total = 0",
            "for k in range(4):",
            "    total += k",
            "print('sum', total)",
            "if total > 100:",
            "    print('never')",
            "1 / 0",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let job = Job {
            path,
            lines,
            python: PathBuf::from("python3"),
        };
        let r = run(&job).expect("runs");
        assert!(
            !r.notes.contains_key(&0),
            "a literal assignment is not echoed back"
        );
        assert_eq!(r.notes[&1][0].0, "k = 0, 1, 2 \u{2026} 3 \u{00d7}4");
        assert_eq!(r.notes[&2][0].0, "total = 0, 1, 3 \u{2026} 6 \u{00d7}4");
        assert_eq!(
            r.notes[&3][0],
            (String::from("\u{25b8} sum 6"), Kind::Output)
        );
        assert_eq!(r.coverage[&5], Coverage::NeverRan);
        assert_eq!(r.notes[&6].last().unwrap().1, Kind::Error);
        assert_eq!(r.stdout, "sum 6\n");
    }

    /// The report must describe this program's reads, including the single
    /// read required by +=. A failed store produces no assignment note.
    #[test]
    fn live_run_never_replays_property_or_item_reads_to_display_assignments() {
        if !has_python3() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let script = r#"class Account:
    reads = gets = 0
    @property
    def balance(self):
        self.reads += 1
        return self.amount
    @balance.setter
    def balance(self, value):
        self.amount = value
    def __getitem__(self, key):
        self.gets += 1
        return self.amount
    def __setitem__(self, key, value):
        if key == 'bad':
            raise ValueError()
        self.amount = value

acct = Account()
acct.balance = int('100')
acct.balance: int = acct.amount + 50
acct['key'] = int('7')
acct['key'] += 3
print(acct.reads, acct.gets, acct.amount)
acct.balance, *rest, acct['key'] = (int('4'), 5, 6)
acct.balance, x = iter([8, 9])
try:
    acct['bad'] = int('42')
except ValueError:
    pass
print(acct.reads, acct.gets, acct.amount, rest, x)
"#;
        let r = run(&Job {
            path: dir.path().join("account.py"),
            lines: script.lines().map(String::from).collect(),
            python: PathBuf::from("python3"),
        })
        .unwrap();
        assert_eq!(r.stdout, "0 1 10\n0 1 8 [5] 9\n", "{}", r.summary);
        assert_eq!(r.coverage[&4], Coverage::NeverRan);
        assert_eq!(r.coverage[&5], Coverage::NeverRan);
        assert_eq!(r.notes[&18][0].0, "acct.balance = 100");
        assert_eq!(r.notes[&19][0].0, "acct.balance = 150");
        assert_eq!(r.notes[&20][0].0, "acct['key'] = 7");
        assert_eq!(
            r.notes[&23][0].0,
            "acct.balance = 4  rest = [5]  acct['key'] = 6"
        );
        assert!(!r.notes.contains_key(&26));
    }

    /// Unpacking into the same list records the pre-store unpacked elements,
    /// and writes inside an Enum body never pollute class member tracking.
    #[test]
    fn live_run_snapshots_mutated_unpacking_and_keeps_enum_namespaces_clean() {
        if !has_python3() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let script = r#"from enum import Enum

values = [10, 20]
values[1], values[0] = values

store = {}
class Mode(Enum):
    A = 1
    store['x'] = int('2')
    ONE = []
    ONE[:] = list([1])

class Rec:
    def __init__(self):
        self.inner = 0
        self.outer = 0
    @property
    def x(self):
        raise AssertionError("getter must not run")
    @x.setter
    def x(self, v):
        if v > 1:
            self.inner = v - 1
            self.x = v - 1
        self.outer = v

rec = Rec()
rec.x = int('2')
print(values, store['x'], Mode.A.value, Mode.ONE.value, rec.inner, rec.outer)
"#;
        let r = run(&Job {
            path: dir.path().join("edge_cases.py"),
            lines: script.lines().map(String::from).collect(),
            python: PathBuf::from("python3"),
        })
        .unwrap();
        assert!(
            !r.notes.values().flatten().any(|(_, k)| *k == Kind::Error),
            "unexpected error: {}",
            r.summary
        );
        assert_eq!(r.stdout, "[20, 10] 2 1 [1] 1 2\n", "{}", r.summary);
        assert_eq!(r.notes[&3][0].0, "values[1] = 10  values[0] = 20");
        assert_eq!(r.notes[&8][0].0, "store['x'] = 2");
        assert_eq!(r.notes[&10][0].0, "ONE[:] = [1]");
        assert_eq!(r.notes[&27][0].0, "rec.x = 2");
    }

    /// A script that floods stderr past the pipe's buffer still reports.
    #[test]
    fn a_script_that_floods_stderr_still_reports() {
        if !has_python3() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let job = Job {
            path: dir.path().join("loud.py"),
            lines: vec![
                String::from("import sys"),
                String::from("sys.stderr.write('x' * 1_000_000)"),
                String::from("n = len('done')"),
            ],
            python: PathBuf::from("python3"),
        };
        let started = Instant::now();
        let r = run(&job).expect("reports instead of being killed");
        assert!(started.elapsed() < RUN_BUDGET);
        assert_eq!(r.notes[&2][0].0, "n = 4");
    }

    /// #1068: Live Run installs the buffer as the real `sys.modules["__main__"]`
    /// module so `unittest.main(exit=False)`, `doctest.testmod()`, `pickle`,
    /// `typing.get_type_hints`, absent `__doc__`, and `sys.stdout.reconfigure`/
    /// `sys.stdout.buffer` behave like a normal `python3 file.py` run.
    #[test]
    fn main_module_compat_in_live_run() {
        if !has_python3() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();

        let ut_job = Job {
            path: dir.path().join("tests_demo.py"),
            lines: [
                "import unittest",
                "def net(price, tax=0.2):",
                "    return round(price * (1 + tax), 2)",
                "class TestNet(unittest.TestCase):",
                "    def test_default_tax(self):",
                "        self.assertEqual(net(10), 12.5)",
                "unittest.main(exit=False)",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
            python: PathBuf::from("python3"),
        };
        let ut = run(&ut_job).expect("unittest script runs");
        assert!(
            ut.stdout.contains("FAILED (failures=1)"),
            "failing unittest must report FAILED, got: {:?}",
            ut.stdout
        );
        assert_eq!(
            ut.coverage.get(&5),
            Some(&Coverage::Ran),
            "unittest method body must run and be covered"
        );

        let dt_job = Job {
            path: dir.path().join("doctest_demo.py"),
            lines: [
                "import doctest",
                "def add(a, b):",
                "    '''",
                "    >>> add(1, 2)",
                "    4",
                "    '''",
                "    return a + b",
                "res = doctest.testmod()",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
            python: PathBuf::from("python3"),
        };
        let dt = run(&dt_job).expect("doctest script runs");
        let res_note = dt
            .notes
            .get(&7)
            .and_then(|v| v.first())
            .map(|(s, _)| s.as_str())
            .unwrap_or("");
        assert!(
            res_note.contains("failed=1") && res_note.contains("attempted=1"),
            "doctest.testmod() must discover and run examples in __main__, got: {res_note:?}"
        );

        let compat_job = Job {
            path: dir.path().join("main_compat.py"),
            lines: [
                "from __future__ import annotations",
                "import pickle, sys, typing",
                "from dataclasses import dataclass",
                "@dataclass",
                "class Node:",
                "    val: int",
                "    nxt: typing.Optional[Node] = None",
                "blob = pickle.dumps(Node(1))",
                "restored = pickle.loads(blob)",
                "hints = typing.get_type_hints(Node)",
                "hints_ok = hints['val'] is int and 'nxt' in hints",
                "doc_is_none = __doc__ is None",
                "enc = sys.stdout.encoding",
                "sys.stdout.reconfigure(encoding='utf-8')",
                "sys.stdout.buffer.write(b'bytes-ok\\n')",
                "n_raw = sys.stdout.buffer.write(b'\\xff\\xfe')",
                "sys.stdout.buffer.write(b'tail\\xe2')",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
            python: PathBuf::from("python3"),
        };
        let r = run(&compat_job).expect("compat script runs");
        assert!(
            !r.notes
                .values()
                .flatten()
                .any(|(_, k)| matches!(k, Kind::Error)),
            "unexpected runtime error in notes: {:?}",
            r.notes
        );
        assert!(
            r.notes[&8][0].0.contains("Node(val=1, nxt=None)"),
            "pickle round-trip failed: {:?}",
            r.notes.get(&8)
        );
        assert_eq!(r.notes[&10][0].0, "hints_ok = True");
        assert_eq!(r.notes[&11][0].0, "doc_is_none = True");
        assert_eq!(r.notes[&12][0].0, "enc = 'utf-8'");
        assert_eq!(r.notes[&15][0].0, "n_raw = 2");
        assert_eq!(r.stdout, "bytes-ok\n\u{fffd}\u{fffd}tail\u{fffd}");
    }

    /// What a script starts and leaves running is killed when its run ends,
    /// not left behind: Live Run re-runs the file on every pause in typing,
    /// so a script that starts a server would otherwise leave one more each
    /// time (#2776).
    #[cfg(target_os = "linux")]
    #[test]
    fn what_a_script_leaves_running_is_killed_when_it_ends() {
        if !has_python3() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("helper.pid");
        let job = Job {
            path: dir.path().join("server.py"),
            lines: vec![
                String::from("import subprocess"),
                String::from(
                    "p = subprocess.Popen(['sleep', '30'], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)",
                ),
                format!(
                    "open({:?}, 'w').write(str(p.pid))",
                    pid_file.display().to_string()
                ),
                String::from("n = 1"),
            ],
            python: PathBuf::from("python3"),
        };
        run(&job).expect("the script reports");
        let pid: i32 = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        let alive = |pid: i32| {
            // SAFETY: signal 0 only asks whether the process exists.
            let exists = unsafe { libc::kill(pid, 0) } == 0;
            let zombie = std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .ok()
                .and_then(|stat| {
                    let after = stat.rsplit_once(')')?.1.to_owned();
                    after.split_whitespace().next().map(|state| state == "Z")
                })
                .unwrap_or(false);
            exists && !zombie
        };
        while alive(pid) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        let left = alive(pid);
        if left {
            // SAFETY: a plain signal to the helper this test's script started.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
        assert!(!left, "the script's helper outlived its run");
    }
}

//! The test runner's own tests, moved out of worker.rs (#2062).

use super::*;
use crate::widgets::testing::TestingPanel;

// ---------------------------------------------------------------------------
// Shared fixture and execution helpers
// ---------------------------------------------------------------------------

/// A user extensions folder with nothing added: the bundled runners only.
const NO_EXTENSIONS: &str = "";

/// Run `f` against `root` using default test `EpochTx` settings, returning
/// every `TestResponse` emitted on the channel.
fn run_raw(
    root: &Path,
    owners: Option<&Owners>,
    f: impl FnOnce(&Path, &EpochTx),
) -> Vec<TestResponse> {
    let (tx, rx) = std::sync::mpsc::channel();
    let etx = EpochTx {
        tx: &tx,
        epoch: 0,
        codeql: Path::new("codeql"),
        extensions: Path::new(NO_EXTENSIONS),
        control: &RunControl::default(),
        request: 1,
        owners,
        tag: None,
    };
    f(root, &etx);
    rx.try_iter().map(|(_, r)| r).collect()
}

/// What `f` sends: the cases by name and status, and the run's verdict.
fn collect_responses(
    root: &Path,
    owners: Option<&Owners>,
    f: impl FnOnce(&Path, &EpochTx),
) -> (Vec<(String, TestStatus)>, Option<Option<bool>>) {
    let mut cases = Vec::new();
    let mut finished = None;
    for r in run_raw(root, owners, f) {
        match r {
            TestResponse::Case(c) => cases.push((c.name, c.status)),
            TestResponse::Finished { ok } => finished = Some(ok),
            _ => {}
        }
    }
    (cases, finished)
}

/// Discover `root` on this thread: the names listed, and what `Finished` said.
fn discovery_of(root: &Path) -> (Vec<String>, Option<Option<bool>>) {
    let (cases, finished) = collect_responses(root, None, |r, t| discover(r, t, false));
    (cases.into_iter().map(|(n, _)| n).collect(), finished)
}

/// Run everything in `root` on this thread: the cases reported, in order.
#[cfg(unix)]
fn run_all_of(root: &Path) -> Vec<(String, TestStatus)> {
    collect_responses(root, None, run_all).0
}

/// Failure details travel with the same worker response stream as cases.
/// A later run without a traceback must not pick up old OUTPUT lines.
#[cfg(unix)]
#[test]
fn stream_failure_details_only_for_the_matching_run() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::write(
        root.join("test_sum.py"),
        "def test_sum():\n    assert 4 == 5\n",
    )
    .unwrap();
    for traceback in [true, false] {
        let responses = run_raw(root, None, |root, tx| {
            let mut script = String::from("test_sum.py::test_sum FAILED [100%]\n");
            if traceback {
                script.push_str("________ test_sum ________\nE   assert 4 == 5\ntest_sum.py:2: AssertionError\n");
            }
            let mut cmd = Command::new("printf");
            cmd.current_dir(root)
                .stdout(Stdio::piped())
                .arg("%s")
                .arg(script);
            run_streaming(tx, cmd, one(parse_pytest_line));
        });
        let mut panel = TestingPanel::new();
        for response in responses {
            match response {
                TestResponse::Case(c) => panel.apply_case(c),
                TestResponse::Failure(name, detail) => panel.set_failure(name, detail),
                _ => {}
            }
        }
        let name = "test_sum.py::test_sum";
        assert_eq!(panel.failed_names(), [name]);
        assert_eq!(
            panel.failure_reason(name),
            traceback.then_some("assert 4 == 5")
        );
        if traceback {
            assert_eq!(
                panel.failure(name).unwrap().site,
                Some((root.join("test_sum.py"), 2))
            );
        }
    }
}

/// A root that is a package with `members` beside it (#1508).
fn package_and_workspace() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace]\nmembers = [\"util\"]\n",
    )
    .unwrap();
    tmp
}

fn args_of(cmd: &Command) -> Vec<String> {
    cmd.get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect()
}

/// A user extensions folder with CodeQL added, whose runner comes with it (#1842).
#[cfg(unix)]
fn codeql_added() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("codeql")).unwrap();
    std::fs::write(
        dir.path().join("codeql/extension.toml"),
        crate::mcp::registry_index::CODEQL_MANIFEST,
    )
    .unwrap();
    dir
}

/// Running and not a zombie: a killed runner's background child is
/// reparented and may wait to be reaped.
#[cfg(unix)]
fn running(pid: i32) -> bool {
    // SAFETY: signal 0 only checks that the pid exists.
    if unsafe { libc::kill(pid, 0) } != 0 {
        return false;
    }
    std::fs::read_to_string(format!("/proc/{pid}/stat")).map_or(true, |stat| {
        !stat
            .rsplit_once(')')
            .is_some_and(|(_, rest)| rest.trim_start().starts_with('Z'))
    })
}

#[cfg(unix)]
fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !done() {
        assert!(std::time::Instant::now() < deadline, "timed out: {what}");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// A stand-in runner in `dir` and the handle that keeps it open for
/// writing, so exec says "Text file busy" until the handle is dropped.
#[cfg(unix)]
fn busy_runner(dir: &Path) -> (PathBuf, std::fs::File) {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt;
    let bin = dir.join("runner");
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o755)
        .open(&bin)
        .unwrap();
    f.write_all(b"#!/bin/sh\nexit 0\n").unwrap();
    f.flush().unwrap();
    (bin, f)
}

/// A stand-in `codeql` in `dir` that logs its arguments and prints
/// `out` (`@ROOT@` replaced by `root`), exiting nonzero when it reports
/// a failure, as `codeql test run` does.
#[cfg(unix)]
fn fake_codeql(dir: &Path, root: &Path, out: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let code = i32::from(out.contains("FAILED"));
    let script = format!(
        "#!/bin/sh\necho \"$*\" >> '{log}'\ncat <<'EOF'\n{out}EOF\nexit {code}\n",
        log = dir.join("calls.log").display(),
        out = out.replace("@ROOT@", &root.display().to_string()),
    );
    let bin = dir.join("codeql");
    std::fs::write(&bin, script).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    bin
}

/// A stand-in project venv under `root/venv`: `bin/pytest` marks pytest
/// installed, and `bin/python` is a script that saves its arguments
/// beside itself (`bin/python.args`) and then runs `body`.
#[cfg(unix)]
fn fake_venv(root: &Path, venv: &str, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    let bin = root.join(venv).join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let python = format!("echo \"$*\" > \"$0.args\"\n{body}");
    for (name, text) in [("python", python.as_str()), ("pytest", "exit 0")] {
        let p = bin.join(name);
        std::fs::write(&p, format!("#!/bin/sh\n{text}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

/// A project whose pytest `addopts` is `addopts`, with a venv python
/// that mirrors pytest's verbosity counting and `--verbosity=N` override.
#[cfg(unix)]
fn pytest_project_with_addopts(root: &Path, addopts: &str) {
    std::fs::write(
        root.join("pyproject.toml"),
        format!("[tool.pytest.ini_options]\naddopts = \"{addopts}\"\n"),
    )
    .unwrap();
    let body = format!(
        r#"shift 2
v=0
collect=0
for a in {addopts} "$@"; do
  case "$a" in
    -v) v=$((v+1)) ;;
    -vv) v=$((v+2)) ;;
    -q) v=$((v-1)) ;;
    -qq) v=$((v-2)) ;;
    --verbosity=*) v="${{a#--verbosity=}}" ;;
    --collect-only) collect=1 ;;
  esac
done
if [ "$collect" = 1 ]; then
  if [ "$v" -le -2 ]; then echo "tests/test_x.py: 2"
  elif [ "$v" -eq -1 ]; then echo "tests/test_x.py::test_a"; echo "tests/test_x.py::test_b"
  else echo "<Module tests/test_x.py>"; echo "  <Function test_a>"; echo "  <Function test_b>"
  fi
  echo "2 tests collected in 0.01s"
  exit 0
fi
if [ "$v" -ge 1 ]; then
  echo "tests/test_x.py::test_a PASSED"
  echo "tests/test_x.py::test_b FAILED"
else
  echo "tests/test_x.py .F"
fi
echo "1 failed, 1 passed in 0.01s"
exit 1"#
    );
    fake_venv(root, ".venv", &body);
}

/// The issue's maturin layout (#1408): a crate with one Rust test, and a
/// pytest project beside it whose venv python answers as pytest does.
#[cfg(unix)]
fn maturin_project(root: &Path) {
    pytest_project_with_addopts(root, "");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"fastmath\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/lib.rs"),
        "#[cfg(test)]\nmod tests {\n    #[test]\n    fn adds() {}\n}\n",
    )
    .unwrap();
}

/// A `bin` dir to stand for `PATH`: a `pytest` script, and a `python3`
/// that appends each command line it gets to `python3.log` beside
/// itself and answers `-c "import pytest"` with `probe_exit`.
#[cfg(unix)]
fn fake_path_bin(dir: &Path, probe_exit: i32) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let python = format!("echo \"$*\" >> \"$0.log\"\n[ \"$1\" = -c ] && exit {probe_exit}\nexit 0");
    for (name, text) in [("python3", python.as_str()), ("pytest", "exit 0")] {
        let p = bin.join(name);
        std::fs::write(&p, format!("#!/bin/sh\n{text}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    bin
}

/// A stand-in project venv with no `pytest` script: `bin/python` logs
/// each command line to `bin/python.log` and answers `-c "import
/// pytest"` with `probe_exit`.
#[cfg(unix)]
fn scriptless_venv(root: &Path, probe_exit: i32) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let bin = root.join(".venv").join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let python = bin.join("python");
    std::fs::write(
        &python,
        format!(
            "#!/bin/sh\necho \"$*\" >> \"$0.log\"\n[ \"$1\" = -c ] && exit {probe_exit}\nexit 0\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&python, std::fs::Permissions::from_mode(0o755)).unwrap();
    python
}

/// A venv at `dir/<name>` whose `python` and `pytest` can run.
#[cfg(unix)]
fn venv_with_pytest(dir: &Path, name: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    let bin = dir.join(name).join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    for exe in ["python", "pytest"] {
        std::fs::write(bin.join(exe), "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(bin.join(exe), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    bin.join("python")
}

/// A JS project whose `runner` (`vitest` or `jest`) is the stand-in
/// script `body` in its `node_modules/.bin`.
#[cfg(unix)]
fn fake_js_runner(root: &Path, runner: &str, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    let bin = root.join("node_modules").join(".bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(
        root.join("package.json"),
        format!("{{\"devDependencies\":{{\"{runner}\":\"*\"}}}}"),
    )
    .unwrap();
    let p = bin.join(runner);
    std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A stand-in vitest 3 for the #1504 monorepo: packages `a` and `b`
/// each hold an `x.test.ts` with the same two tests, and `b`'s second fails.
#[cfg(unix)]
fn fake_vitest_monorepo(root: &Path) {
    let r = root.display();
    let list = format!(
        r#"[{{"name":"parses input","file":"{r}/packages/a/x.test.ts","projectName":"a"}},{{"name":"rejects bad input","file":"{r}/packages/a/x.test.ts","projectName":"a"}},{{"name":"parses input","file":"{r}/packages/b/x.test.ts","projectName":"b"}},{{"name":"rejects bad input","file":"{r}/packages/b/x.test.ts","projectName":"b"}}]"#
    );
    let pass = |t: &str| {
        format!(r#"{{"ancestorTitles":[],"status":"passed","title":"{t}","failureMessages":[]}}"#)
    };
    let report = format!(
        r#"{{"testResults":[{{"name":"{r}/packages/a/x.test.ts","assertionResults":[{},{}]}},{{"name":"{r}/packages/b/x.test.ts","assertionResults":[{},{{"ancestorTitles":[],"status":"failed","title":"rejects bad input","failureMessages":["no"]}}]}}]}}"#,
        pass("parses input"),
        pass("rejects bad input"),
        pass("parses input"),
    );
    std::fs::write(root.join("list.json"), list).unwrap();
    std::fs::write(root.join("report.json"), report).unwrap();
    fake_js_runner(
        root,
        "vitest",
        "case \"$1\" in list)\n\
               case \" $* \" in *\" --json \"*) cat list.json ;;\n\
               *) echo '[a] x.test.ts > parses input'; echo '[b] x.test.ts > parses input' ;; esac\n\
               exit 0 ;; esac\n\
             echo 'ok 1 - x.test.ts > parses input # time=1ms'\n\
             echo 'ok 2 - x.test.ts > rejects bad input # time=1ms'\n\
             echo 'ok 3 - x.test.ts > parses input # time=1ms'\n\
             echo 'not ok 4 - x.test.ts > rejects bad input # time=1ms'\n\
             for a in \"$@\"; do case \"$a\" in --outputFile.json=*) cp report.json \"${a#*=}\" ;; esac; done\n\
             exit 1",
    );
}

// ---------------------------------------------------------------------------
// Worker state machine: refusals, quiet discovery, epochs, cancels, crashes
// ---------------------------------------------------------------------------

/// Refusals with no runner answer `Refused` without `Started`/`Finished`
/// (never wiping or stranding panel state); quiet discovery ends silently
/// with `QuietDiscovery`, and only its own marker or `set_root` clears
/// `discover_queued` (#1841).
#[test]
fn no_runner_refusal_and_quiet_discovery_flag_lifecycle() {
    let tmp = tempfile::tempdir().unwrap();
    let msgs = run_raw(tmp.path(), None, |root, etx| {
        run_all(root, etx);
        run_one(root, etx, "a::b");
        run_filter(root, etx, "a", false);
        run_filter(root, etx, "a", true);
        discover(root, etx, false);
    });
    assert!(!msgs.iter().any(|m| matches!(m, TestResponse::Started(_))));
    assert_eq!(
        msgs.iter()
            .filter(|m| matches!(m, TestResponse::Refused))
            .count(),
        5
    );
    assert!(
        !msgs
            .iter()
            .any(|m| matches!(m, TestResponse::Finished { .. }))
    );

    // #1841 / #955: quiet discovery with no runner emits QuietDiscovery { has_runner: false }.
    let quiet = run_raw(tmp.path(), None, |root, etx| discover(root, etx, true));
    assert!(matches!(
        quiet.as_slice(),
        [TestResponse::QuietDiscovery { has_runner: false }]
    ));

    let (mut w, tx) = TestWorker::for_test();
    let mut panel = TestingPanel::new();
    w.discover_quietly();
    assert!(w.discover_queued());
    tx.send((0, TestResponse::QuietDiscovery { has_runner: false }))
        .unwrap();
    assert!(
        w.drain(&mut panel),
        "recording the empty no-runner explanation requests one redraw"
    );
    assert!(!w.discover_queued());
    assert!(!panel.take_refusal());
    assert!(!panel.is_busy());
    tx.send((0, TestResponse::QuietDiscovery { has_runner: false }))
        .unwrap();
    assert!(!w.drain(&mut panel));

    // Earlier regular discovery's answers do not clear the queued quiet flag.
    let (mut w, tx) = TestWorker::for_test();
    let mut panel = TestingPanel::new();
    w.discover();
    w.discover_quietly();
    tx.send((0, TestResponse::Started(Activity::Discovering)))
        .unwrap();
    tx.send((0, TestResponse::Finished { ok: Some(true) }))
        .unwrap();
    tx.send((0, TestResponse::Refused)).unwrap();
    assert!(w.drain(&mut panel));
    assert!(w.discover_queued());
    tx.send((0, TestResponse::QuietDiscovery { has_runner: true }))
        .unwrap();
    tx.send((0, TestResponse::Started(Activity::Discovering)))
        .unwrap();
    assert!(w.drain(&mut panel));
    assert!(!w.discover_queued());
    assert!(panel.is_busy());

    // Re-rooting clears the old root's queued quiet discovery flag.
    let (mut w, _tx) = TestWorker::for_test();
    w.discover_quietly();
    w.set_root(PathBuf::from("/new"));
    assert!(!w.discover_queued());
}

/// Worker `drain` drops stale-epoch responses after `set_root`, does not
/// carry a stale cancel across a re-root, and suppresses coverage-missing
/// errors on cancelled coverage runs (#1534).
#[test]
fn worker_drain_handles_epoch_re_root_and_cancel_state() {
    // Stale-epoch responses dropped; new-epoch responses applied.
    {
        let (mut w, tx) = TestWorker::for_test();
        let mut panel = TestingPanel::new();
        w.set_root(PathBuf::from("/new"));
        tx.send((
            0,
            TestResponse::Case(TestCase {
                name: String::from("old_project::stale"),
                status: TestStatus::Failed,
            }),
        ))
        .unwrap();
        tx.send((0, TestResponse::Finished { ok: Some(false) }))
            .unwrap();
        assert!(!w.drain(&mut panel));
        assert!(panel.is_empty());

        tx.send((
            1,
            TestResponse::Case(TestCase {
                name: String::from("new_project::fresh"),
                status: TestStatus::Passed,
            }),
        ))
        .unwrap();
        assert!(w.drain(&mut panel));
        assert!(!panel.is_empty());
    }

    // #1534: cancel dropped by set_root does not cancel the next run.
    {
        let (mut w, tx) = TestWorker::for_test();
        let mut panel = TestingPanel::new();
        w.cancel();
        w.set_root(PathBuf::from("/new"));
        tx.send((0, TestResponse::Finished { ok: None })).unwrap();
        tx.send((1, TestResponse::Started(Activity::Running)))
            .unwrap();
        tx.send((1, TestResponse::Finished { ok: Some(true) }))
            .unwrap();
        w.drain(&mut panel);
        assert!(!panel.take_cancelled());
        assert_eq!(panel.take_finished(), Some(Some(true)));
    }

    // #1534: cancelled coverage run reports cancelled, not a coverage error.
    {
        let (mut w, tx) = TestWorker::for_test();
        let mut panel = TestingPanel::new();
        tx.send((0, TestResponse::Started(Activity::Running)))
            .unwrap();
        w.drain(&mut panel);
        w.cancel();
        tx.send((0, TestResponse::Coverage(Err(CoverageError::NoReport))))
            .unwrap();
        tx.send((0, TestResponse::Finished { ok: Some(false) }))
            .unwrap();
        w.drain(&mut panel);
        assert!(panel.take_cancelled());
        assert!(panel.take_coverage_error().is_none());
    }
}

/// #1534: a run whose test hangs (here a `codeql` that never returns,
/// with a child of its own) is cancelled: the whole process group dies,
/// the panel goes idle with the run marked cancelled, and the next run
/// goes ahead and reports its own verdict.
#[cfg(unix)]
#[test]
fn cancelling_a_hung_run_kills_its_processes_and_frees_the_worker() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::create_dir_all(root.join("test/Find")).unwrap();
    std::fs::write(
        root.join("test/qlpack.yml"),
        "name: acme/tests\nextractor: javascript\ntests: .\n",
    )
    .unwrap();
    std::fs::write(root.join("test/Find/Find.qlref"), "Find.ql\n").unwrap();
    let bin = tempfile::tempdir().unwrap();
    let hang = bin.path().join("hang");
    std::fs::write(
        &hang,
        format!(
            "#!/bin/sh\necho $$ > '{d}/runner.pid'\nsleep 1000 &\necho $! > '{d}/child.pid'\nwait\n",
            d = bin.path().display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&hang, std::fs::Permissions::from_mode(0o755)).unwrap();
    let pid = |name: &str| -> Option<i32> {
        std::fs::read_to_string(bin.path().join(name))
            .ok()?
            .trim()
            .parse()
            .ok()
    };

    let mut worker = TestWorker::spawn(root.to_path_buf());
    let mut panel = TestingPanel::new();
    let added = codeql_added();
    worker.set_extensions_dir(added.path().to_path_buf());
    worker.set_codeql_program(hang);
    worker.run_all();
    wait_until("the hung run starts", || {
        worker.drain(&mut panel);
        panel.is_busy() && pid("child.pid").is_some()
    });
    let (runner, child) = (pid("runner.pid").unwrap(), pid("child.pid").unwrap());
    worker.cancel();
    wait_until("the run ends", || {
        worker.drain(&mut panel);
        !panel.is_busy()
    });
    assert!(panel.take_cancelled(), "the end reads as cancelled");
    wait_until("the runner dies", || !running(runner));
    wait_until("the runner's child dies", || !running(child));

    let codeql = fake_codeql(
        bin.path(),
        root,
        "[1/1 comp 1.1s eval 20ms] PASSED @ROOT@/test/Find/Find.qlref\n",
    );
    worker.set_codeql_program(codeql);
    worker.run_all();
    panel.take_finished();
    let mut verdict = None;
    wait_until("the second run ends", || {
        worker.drain(&mut panel);
        verdict = panel.take_finished();
        verdict.is_some()
    });
    assert!(!panel.take_cancelled());
    assert_eq!(verdict, Some(Some(true)));
}

/// #2592: the test runner's thread crashing in the middle of a run ends the
/// run as stopped, kills the hanging runner process group, and spawns a fresh
/// thread with the same root/settings and preserved request sequence counter.
#[cfg(unix)]
#[test]
fn a_run_whose_runner_crashed_ends_and_the_next_one_runs() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::create_dir_all(root.join("test/Find")).unwrap();
    std::fs::write(
        root.join("test/qlpack.yml"),
        "name: acme/tests\nextractor: javascript\ntests: .\n",
    )
    .unwrap();
    std::fs::write(root.join("test/Find/Find.qlref"), "Find.ql\n").unwrap();
    let bin = tempfile::tempdir().unwrap();
    let hang = bin.path().join("hang");
    std::fs::write(
        &hang,
        format!(
            "#!/bin/sh\necho $$ > '{d}/runner.pid'\nsleep 1000 &\necho $! > '{d}/child.pid'\nwait\n",
            d = bin.path().display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&hang, std::fs::Permissions::from_mode(0o755)).unwrap();
    let dir = bin.path().to_path_buf();
    let pid = move |name: &str| -> Option<i32> {
        std::fs::read_to_string(dir.join(name))
            .ok()?
            .trim()
            .parse()
            .ok()
    };
    let pid_in_thread = pid.clone();

    let crashed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut worker =
        TestWorker::spawn_with(root.to_path_buf(), move |root, rx, tx, control, owners| {
            if crashed.swap(true, Ordering::SeqCst) {
                return worker_loop(root, rx, tx, control, owners);
            }
            while let Ok(sent) = rx.recv() {
                if matches!(sent.request, TestRequest::RunAll) {
                    let _ = tx.send((sent.epoch, TestResponse::Started(Activity::Running)));
                    let mut cmd = Command::new(&hang);
                    cmd.stderr(Stdio::piped());
                    let mut runner = control.spawn(sent.number, &mut cmd).unwrap().unwrap();
                    let (err, reader_tx) = (runner.stderr.take().unwrap(), tx.clone());
                    std::thread::spawn(move || {
                        for _ in BufReader::new(err).lines() {}
                        // The worker panics without waiting. Reap its child so
                        // a dead runner cannot look live on systems without /proc.
                        runner.wait().unwrap();
                        drop(reader_tx);
                    });
                    wait_until("the hung run starts", || {
                        pid_in_thread("child.pid").is_some()
                    });
                    panic!("the test runner crashed mid-run (on purpose, in a test)");
                }
            }
        });
    let mut panel = TestingPanel::new();
    let added = codeql_added();
    for _ in 0..8 {
        worker.set_extensions_dir(added.path().to_path_buf());
    }
    let codeql = fake_codeql(
        bin.path(),
        root,
        "[1/1 comp 1.1s eval 20ms] PASSED @ROOT@/test/Find/Find.qlref\n",
    );
    worker.set_codeql_program(codeql);
    worker.run_all();
    wait_until("the hung run starts", || pid("child.pid").is_some());
    let (runner, child) = (pid("runner.pid").unwrap(), pid("child.pid").unwrap());
    let mut stopped = false;
    wait_until("the run ends as stopped", || {
        worker.drain(&mut panel);
        stopped |= panel.take_stopped();
        stopped
    });
    assert!(!panel.is_busy());
    assert!(!panel.take_cancelled());
    assert!(!worker.take_stopped(), "one crash starts it again");
    wait_until("the runner dies", || !running(runner));
    wait_until("the runner's child dies", || !running(child));

    panel.take_finished();
    worker.run_all();
    let mut verdict = None;
    wait_until("the next run ends", || {
        worker.drain(&mut panel);
        verdict = panel.take_finished();
        verdict.is_some()
    });
    assert!(!panel.take_stopped());
    assert_eq!(verdict, Some(Some(true)));
}

/// #2592: a restart preserves per-test runner ownership (until `set_root`),
/// and a second crash soon after restart stops the worker (notifying once)
/// until the next user run restarts it.
#[cfg(unix)]
#[test]
fn worker_crash_recovery_preserves_owners_and_stops_on_repeat_crash() {
    // Subcase 1: owner map survives a crash and clears on set_root.
    {
        let tmp = tempfile::tempdir().unwrap();
        let none = tempfile::tempdir().unwrap();
        let crashed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut worker = TestWorker::spawn_with(
            tmp.path().to_path_buf(),
            move |root, rx, tx, control, owners| {
                if crashed.swap(true, Ordering::SeqCst) {
                    return worker_loop(root, rx, tx, control, owners);
                }
                let _ = rx.recv();
                owners.record(String::from("tests/test_x.py::test_a"), Runner::Pytest);
                panic!("the test runner crashed (on purpose, in a test)");
            },
        );
        worker.set_extensions_dir(none.path().to_path_buf());
        let mut panel = TestingPanel::new();
        let quiet_discovery_ends = |worker: &mut TestWorker, panel: &mut TestingPanel| {
            worker.discover_quietly();
            wait_until("the quiet discovery to end", || {
                worker.drain(panel);
                !worker.discover_queued()
            });
        };
        quiet_discovery_ends(&mut worker, &mut panel);
        quiet_discovery_ends(&mut worker, &mut panel);
        assert_eq!(
            worker.owners.get("tests/test_x.py::test_a"),
            Some(Runner::Pytest)
        );
        worker.set_root(tmp.path().to_path_buf());
        quiet_discovery_ends(&mut worker, &mut panel);
        assert_eq!(worker.owners.get("tests/test_x.py::test_a"), None);
    }

    // Subcase 2: repeat crash stops the worker once; next run restarts it.
    {
        let tmp = tempfile::tempdir().unwrap();
        let none = tempfile::tempdir().unwrap();
        let mut worker = TestWorker::crashing(tmp.path().to_path_buf(), 2);
        worker.set_extensions_dir(none.path().to_path_buf());
        let mut panel = TestingPanel::new();
        panel.start_single("m::a");
        worker.run_one(String::from("m::a"));
        wait_until("the runner to stop", || {
            worker.drain(&mut panel);
            worker.take_stopped()
        });
        assert!(!panel.is_busy());
        assert!(panel.take_stopped());
        assert!(panel.cases_for_test().is_empty());
        worker.drain(&mut panel);
        assert!(!worker.take_stopped(), "it says so once");

        panel.start_single("m::a");
        worker.run_one(String::from("m::a"));
        wait_until("the next run's answer", || {
            worker.drain(&mut panel);
            panel.take_refusal()
        });
        assert!(!panel.is_busy());
    }
}

/// `RunControl` (#1534 & ETXTBSY retry): a cancel covers only earlier request
/// numbers, transient "Text file busy" retries until the writer closes, and a
/// cancel aborts a busy-file wait immediately.
#[cfg(unix)]
#[test]
fn run_control_cancel_watermark_and_busy_executable_retry() {
    // Request-number cancel watermark.
    let control = RunControl::default();
    control.cancel(2);
    assert!(control.is_cancelled(1) && control.is_cancelled(2) && !control.is_cancelled(3));
    let mut cmd = Command::new("true");
    assert!(control.spawn(2, &mut cmd).is_none());
    let mut child = control.spawn(3, &mut cmd).unwrap().unwrap();
    child.wait().unwrap();
    control.finished();
    assert!(control.running.lock().unwrap().is_none());

    // Transient ETXTBSY succeeds once the writer releases the file.
    let tmp = tempfile::tempdir().unwrap();
    let (bin, f) = busy_runner(tmp.path());
    let writer = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(100));
        drop(f);
    });
    let control = RunControl::default();
    let mut child = control
        .spawn(1, &mut Command::new(bin))
        .expect("not cancelled")
        .expect("busy runner starts once writer drops handle");
    assert!(child.wait().unwrap().success());
    writer.join().unwrap();

    // Cancel aborts a busy-file wait immediately without spawning.
    let tmp = tempfile::tempdir().unwrap();
    let (bin, writer) = busy_runner(tmp.path());
    let control = RunControl::default();
    let spawner = {
        let control = control.clone();
        std::thread::spawn(move || {
            let mut cmd = Command::new(bin);
            // macOS permits exec of a file still open for writing. Supply
            // the same transient error Linux returns while the writer is held.
            #[cfg(target_os = "macos")]
            {
                use std::os::unix::process::CommandExt;
                // SAFETY: the child only constructs a raw OS error, with
                // no allocation, locks or access to shared state after fork.
                unsafe {
                    cmd.pre_exec(|| Err(std::io::Error::from_raw_os_error(libc::ETXTBSY)));
                }
            }
            control.spawn(1, &mut cmd)
        })
    };
    std::thread::sleep(std::time::Duration::from_millis(100));
    control.cancel(1);
    assert!(spawner.join().unwrap().is_none());
    drop(writer);
}

// ---------------------------------------------------------------------------
// CodeQL and Go runners
// ---------------------------------------------------------------------------

/// CodeQL tests (#578) end to end against a fake CLI: discovery lists
/// each test file without running anything, a run of the test pack
/// reports the pass and the diff failure, one test runs by its file,
/// a suite by its folder, and coverage is refused as unavailable.
#[cfg(unix)]
#[test]
fn codeql_tests_discover_run_and_refuse_coverage_with_a_fake_cli() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let write = |rel: &str, text: &str| {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    };
    write(
        "test/qlpack.yml",
        "name: acme/tests\nextractor: javascript\ntests: .\n",
    );
    write("test/Find/Find.qlref", "Find.ql\n");
    write("test/Find/Find.expected", "");
    write("test/Bad/Bad.ql", "select 1");
    write("test/Bad/Bad.expected", "");
    let bin = tempfile::tempdir().unwrap();
    let codeql = fake_codeql(
        bin.path(),
        root,
        "Executing 2 tests in 2 directories.\n\
         [1/2 comp 1.1s eval 20ms] PASSED @ROOT@/test/Find/Find.qlref\n\
         [2/2 comp 1.0s eval 18ms] FAILED(RESULT) @ROOT@/test/Bad/Bad.ql\n\
         --- expected\n+++ actual\n@@ -0,0 +1 @@\n+| 1 |\n\
         1 tests passed; 1 tests failed:\n  FAILED: @ROOT@/test/Bad/Bad.ql\n",
    );
    let added = codeql_added();
    assert_eq!(runner_for(Path::new(NO_EXTENSIONS), root), None);
    assert_eq!(runner_for(added.path(), root), Some(Runner::Codeql));
    let (tx, rx) = std::sync::mpsc::channel();
    let etx = EpochTx {
        tx: &tx,
        epoch: 0,
        codeql: &codeql,
        extensions: added.path(),
        control: &RunControl::default(),
        request: 1,
        owners: None,
        tag: None,
    };
    let drain = |rx: &Receiver<(u64, TestResponse)>| {
        let mut cases = Vec::new();
        let mut finished = None;
        for (_, r) in rx.try_iter() {
            match r {
                TestResponse::Case(c) => cases.push((c.name, c.status)),
                TestResponse::Finished { ok } => finished = Some(ok),
                _ => {}
            }
        }
        (cases, finished)
    };
    let log = || std::fs::read_to_string(bin.path().join("calls.log")).unwrap_or_default();

    discover(root, &etx, false);
    let (cases, finished) = drain(&rx);
    assert_eq!(
        cases,
        [
            (String::from("test/Bad::Bad.ql"), TestStatus::NotRun),
            (String::from("test/Find::Find.qlref"), TestStatus::NotRun),
        ]
    );
    assert_eq!(finished, Some(Some(true)));
    assert_eq!(log(), "", "discovery never shells the CLI");

    run_all(root, &etx);
    let (cases, finished) = drain(&rx);
    assert_eq!(
        cases,
        [
            (String::from("test/Find::Find.qlref"), TestStatus::Passed),
            (String::from("test/Bad::Bad.ql"), TestStatus::Failed),
        ]
    );
    assert_eq!(finished, Some(Some(false)));
    assert_eq!(log(), "test run test\n");

    run_one(root, &etx, "test/Find::Find.qlref");
    run_filter(root, &etx, "test/Bad", true);
    let _ = drain(&rx);
    assert!(
        log().ends_with("test run test/Find/Find.qlref\ntest run test/Bad\n"),
        "{}",
        log()
    );

    run_coverage(root, &etx, None);
    let msgs: Vec<TestResponse> = rx.try_iter().map(|(_, r)| r).collect();
    assert!(matches!(
        msgs.as_slice(),
        [
            TestResponse::Coverage(Err(CoverageError::Unsupported { .. })),
            TestResponse::Finished { ok: None }
        ]
    ));
}

/// End to end against a real `go` (#264): discovery lists each
/// package's tests, a run reports pass/fail/skip and subtests, one test
/// runs alone, and coverage paints the package's source. Needs Go, so it
/// is ignored by default; run it with `--ignored`.
#[test]
#[ignore]
fn go_test_discovers_runs_and_covers_a_real_module() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::write(root.join("go.mod"), "module example.com/m\n\ngo 1.21\n").unwrap();
    std::fs::create_dir(root.join("foo")).unwrap();
    std::fs::write(
        root.join("foo/foo.go"),
        "package foo\n\nfunc Add(a, b int) int {\n\tif a > 100 {\n\t\treturn 0\n\t}\n\treturn a + b\n}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("foo/foo_test.go"),
        "package foo\n\nimport \"testing\"\n\n\
         func TestAdd(t *testing.T) {\n\tt.Run(\"small one\", func(t *testing.T) {\n\t\tif Add(1, 2) != 3 {\n\t\t\tt.Fatal(\"bad\")\n\t\t}\n\t})\n}\n\n\
         func TestBad(t *testing.T) { t.Fatal(\"nope\") }\n\n\
         func TestSkip(t *testing.T) { t.Skip(\"later\") }\n",
    )
    .unwrap();
    std::fs::write(
        root.join("root_test.go"),
        "package m\n\nimport \"testing\"\n\nfunc TestRoot(t *testing.T) {}\n",
    )
    .unwrap();
    use TestStatus::*;
    let s = String::from;

    let mut listed = collect_responses(root, None, |r, t| discover(r, t, false)).0;
    listed.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        listed,
        [
            (s("./foo::TestAdd"), NotRun),
            (s("./foo::TestBad"), NotRun),
            (s("./foo::TestSkip"), NotRun),
            (s(".::TestRoot"), NotRun),
        ]
    );
    let mut all = collect_responses(root, None, run_all).0;
    all.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        all,
        [
            (s("./foo::TestAdd"), Passed),
            (s("./foo::TestAdd/small_one"), Passed),
            (s("./foo::TestBad"), Failed),
            (s("./foo::TestSkip"), Skipped),
            (s(".::TestRoot"), Passed),
        ]
    );
    let mut single =
        collect_responses(root, None, |r, t| run_one(r, t, "./foo::TestAdd/small_one")).0;
    single.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        single,
        [
            (s("./foo::TestAdd"), Passed),
            (s("./foo::TestAdd/small_one"), Passed),
        ]
    );
    let pkg = collect_responses(root, None, |r, t| run_filter(r, t, "./foo", true)).0;
    assert_eq!(pkg.len(), 4, "the whole package");

    let cov_msgs = run_raw(root, None, |r, t| run_coverage(r, t, None));
    let report = cov_msgs
        .into_iter()
        .find_map(|r| match r {
            TestResponse::Coverage(c) => Some(c),
            _ => None,
        })
        .expect("a coverage report")
        .expect("go writes a profile");
    let file = report
        .files
        .get(&root.join("foo/foo.go"))
        .expect("foo.go is covered");
    assert_eq!(file.hits.get(&7), Some(&1), "return a + b ran");
    assert_eq!(file.hits.get(&5), Some(&0), "return 0 never ran");
}

/// #1505, end to end with the real `go` when it is installed: a
/// `go.work` root lists every module's tests and Run All runs them.
#[test]
fn a_go_work_workspace_lists_and_runs_every_module() {
    if Command::new(go_binary()).arg("version").output().is_err() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let write = |rel: &str, text: &str| {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    };
    write("lib/go.mod", "module example.com/lib\n\ngo 1.21\n");
    write(
        "lib/lib_test.go",
        "package lib\n\nimport \"testing\"\n\nfunc TestAdd(t *testing.T) {}\n",
    );
    write("svc/go.mod", "module example.com/svc\n\ngo 1.21\n");
    write(
        "svc/svc_test.go",
        "package svc\n\nimport \"testing\"\n\nfunc TestSvc(t *testing.T) { t.Fatal(\"svc broken\") }\n",
    );
    write("go.work", "go 1.21\n\nuse (\n\t./lib\n\t./svc\n)\n");
    let (mut listed, finished) = discovery_of(root);
    listed.sort();
    assert_eq!(listed, ["./lib::TestAdd", "./svc::TestSvc"], "{finished:?}");

    let (mut ran, _) = collect_responses(root, None, run_all);
    ran.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        ran,
        [
            (String::from("./lib::TestAdd"), TestStatus::Passed),
            (String::from("./svc::TestSvc"), TestStatus::Failed),
        ]
    );
}

// ---------------------------------------------------------------------------
// Cargo workspace args, binary probing, and harness selection
// ---------------------------------------------------------------------------

/// Discovery, the tree, single-case and suite runs must all agree on
/// the same ids even when both the library and integration test names
/// occur in each member. Exercise Cargo's actual artifact and banner
/// formats, including a package whose directory is named differently.
#[test]
fn cargo_workspace_targets_keep_results_and_reruns_separate() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers=[\"alpha\",\"b\"]\nresolver=\"2\"\n",
    )
    .unwrap();
    for (dir, name, ok) in [("alpha", "alpha", true), ("b", "user-beta", false)] {
        let member = root.join(dir);
        std::fs::create_dir_all(member.join("src")).unwrap();
        std::fs::create_dir_all(member.join("tests")).unwrap();
        std::fs::write(
            member.join("Cargo.toml"),
            format!("[package]\nname=\"{name}\"\nversion=\"0.1.0\"\nedition=\"2021\"\n"),
        )
        .unwrap();
        std::fs::write(member.join("src/lib.rs"),format!("#[cfg(test)] mod tests {{ #[test] fn adds() {{ assert!({ok}, \"wrong sum\"); }} }}\n")).unwrap();
        std::fs::write(member.join("tests/api.rs"), "#[test] fn adds() {}\n").unwrap();
    }
    let names = [
        "alpha/lib::tests::adds",
        "alpha/tests/api::adds",
        "user-beta/lib::tests::adds",
        "user-beta/tests/api::adds",
    ];
    let (mut listed, ok) = discovery_of(root);
    assert_eq!(ok, Some(Some(true)));
    listed.sort();
    assert_eq!(listed, names);
    let mut panel = TestingPanel::new();
    for response in run_raw(root, None, run_all) {
        match response {
            TestResponse::CargoTarget(target, source) => panel.record_cargo_target(target, source),
            TestResponse::Case(case) => panel.apply_case(case),
            TestResponse::Failure(name, detail) => panel.set_failure(name, detail),
            _ => {}
        }
    }
    assert_eq!(panel.counts(), (3, 1, 0));
    assert!(panel.failure(names[0]).is_none());
    assert!(
        panel
            .failure_reason(names[2])
            .unwrap()
            .contains("wrong sum")
    );
    for name in names {
        let file = panel.cargo_source(name).unwrap();
        assert_eq!(
            panel.case_at_file("adds", Some(file)).as_deref(),
            Some(name)
        );
    }
    let (one, _) = collect_responses(root, None, |r, t| {
        assert!(run_one_case_seen(r, t, Runner::Cargo, names[0]));
    });
    assert_eq!(one, [(names[0].to_owned(), TestStatus::Passed)]);
    for (suite, i, status) in [
        ("user-beta/lib::tests", 2, TestStatus::Failed),
        ("alpha/tests/api", 1, TestStatus::Passed),
    ] {
        let (ran, _) = collect_responses(root, None, |r, t| run_filter_in(r, t, suite, true, None));
        assert_eq!(ran, [(names[i].to_owned(), status)]);
    }
    panel.reset();
    assert_eq!(panel.cargo_source(names[0]), None);
}

/// Explicit Cargo scopes never fan out to the full workspace (#1364).
#[test]
fn cargo_scoped_reruns_select_one_package_and_target() {
    let workspace = package_and_workspace();
    let name = "my-crate/bin/tool::module::adds";
    let args = cargo_one_args(name);
    assert_eq!(
        workspace_args(workspace.path(), &args),
        [
            "test",
            "--color=never",
            "-p",
            "my-crate",
            "--bin",
            "tool",
            "--",
            "module::adds",
            "--exact"
        ]
    );
    let scope = CoverageScope {
        name: name.into(),
        exact: true,
        suite: false,
        file: None,
    };
    assert_eq!(
        coverage_scope_args(Runner::Cargo, &scope),
        [
            "-p",
            "my-crate",
            "--bin",
            "tool",
            "--",
            "module::adds",
            "--exact"
        ]
    );
    assert!(cargo_selection("src/lib.rs - foo (line 4)").is_none());
    assert!(cargo_selection("abc/tests/--all::adds").is_none());
    assert!(cargo_selection("tests::adds").is_none());
}

/// Cargo coverage runs invoke `cargo llvm-cov test` with JSON artifact records
/// so unscoped runs qualify every workspace package/target and scoped runs
/// parse failure banners on bare inner names before qualifying them (#1364).
#[test]
fn cargo_coverage_qualifies_unscoped_targets_and_captures_scoped_failures() {
    let workspace = package_and_workspace();
    let dir = Path::new("/t/cov");
    let base = coverage_args(Runner::Cargo, dir);
    let base_refs: Vec<&str> = base.iter().map(String::as_str).collect();
    assert_eq!(
        workspace_args(workspace.path(), &cargo_json_args(&base_refs)),
        [
            "llvm-cov",
            "test",
            "--workspace",
            "--message-format=json-render-diagnostics",
            "--no-fail-fast",
            "--color=never",
            "--lcov",
            "--output-path",
            "/t/cov/lcov.info",
        ]
    );
    let mut scoped = base.clone();
    scoped.extend(coverage_scope_args(
        Runner::Cargo,
        &CoverageScope {
            name: String::from("user-beta/lib::tests::adds"),
            exact: true,
            suite: false,
            file: None,
        },
    ));
    let scoped_refs: Vec<&str> = scoped.iter().map(String::as_str).collect();
    assert_eq!(
        workspace_args(workspace.path(), &cargo_json_args(&scoped_refs)),
        [
            "llvm-cov",
            "test",
            "--message-format=json-render-diagnostics",
            "--no-fail-fast",
            "--color=never",
            "--lcov",
            "--output-path",
            "/t/cov/lcov.info",
            "-p",
            "user-beta",
            "--lib",
            "--",
            "tests::adds",
            "--exact",
        ]
    );

    let run_lines = |lines: &[&str], selected: Option<&str>| -> TestingPanel {
        let (tx, rx) = std::sync::mpsc::channel();
        let control = RunControl::default();
        let etx = EpochTx {
            tx: &tx,
            epoch: 0,
            codeql: Path::new("codeql"),
            extensions: Path::new(NO_EXTENSIONS),
            control: &control,
            request: 1,
            owners: None,
            tag: None,
        };
        stream_cargo_lines(
            workspace.path(),
            &etx,
            lines.iter().map(|s| (*s).to_owned()),
            false,
            selected,
        );
        let mut panel = TestingPanel::new();
        for (_, resp) in rx.try_iter() {
            match resp {
                TestResponse::CargoTarget(target, source) => {
                    panel.record_cargo_target(target, source)
                }
                TestResponse::Case(case) => panel.apply_case(case),
                TestResponse::Failure(name, detail) => panel.set_failure(name, detail),
                _ => {}
            }
        }
        panel
    };

    let alpha_art = r#"{"reason":"compiler-artifact","package_id":"path+file:///ws/alpha#0.1.0","manifest_path":"/ws/alpha/Cargo.toml","target":{"kind":["lib"],"name":"alpha","src_path":"/ws/alpha/src/lib.rs"},"profile":{"test":true},"executable":"/ws/target/llvm-cov-target/debug/deps/alpha-111"}"#;
    let beta_art = r#"{"reason":"compiler-artifact","package_id":"path+file:///ws/b#user-beta@0.1.0","manifest_path":"/ws/b/Cargo.toml","target":{"kind":["lib"],"name":"user_beta","src_path":"/ws/b/src/lib.rs"},"profile":{"test":true},"executable":"/ws/target/llvm-cov-target/debug/deps/user_beta-222"}"#;
    let finished = r#"{"reason":"build-finished","success":true}"#;

    // Unscoped workspace coverage keeps both libraries separate and attaches failure details.
    let unscoped = run_lines(
        &[
            alpha_art,
            beta_art,
            finished,
            "     Running unittests src/lib.rs (target/llvm-cov-target/debug/deps/alpha-111)",
            "test tests::adds ... ok",
            "     Running unittests src/lib.rs (target/llvm-cov-target/debug/deps/user_beta-222)",
            "test tests::adds ... FAILED",
            "failures:",
            "---- tests::adds stdout ----",
            "thread 'tests::adds' panicked at b/src/lib.rs:3:5:",
            "wrong sum",
            "failures:",
            "    tests::adds",
        ],
        None,
    );
    assert_eq!(unscoped.counts(), (1, 1, 0));
    assert_eq!(
        unscoped.cargo_source("alpha/lib::tests::adds"),
        Some(Path::new("/ws/alpha/src/lib.rs"))
    );
    assert!(
        unscoped
            .failure_reason("user-beta/lib::tests::adds")
            .unwrap()
            .contains("wrong sum")
    );

    // Scoped coverage parses the bare inner failure banner before qualifying Case and Failure.
    let scoped_panel = run_lines(
        &[
            beta_art,
            finished,
            "     Running unittests src/lib.rs (target/llvm-cov-target/debug/deps/user_beta-222)",
            "test tests::adds ... FAILED",
            "failures:",
            "---- tests::adds stdout ----",
            "thread 'tests::adds' panicked at b/src/lib.rs:3:5:",
            "wrong sum",
            "failures:",
            "    tests::adds",
        ],
        Some("user-beta/lib"),
    );
    assert_eq!(scoped_panel.counts(), (0, 1, 0));
    assert!(
        scoped_panel
            .failure_reason("user-beta/lib::tests::adds")
            .unwrap()
            .contains("wrong sum")
    );
}

/// #1508: workspace roots (mixed package+workspace and virtual) inject
/// `--workspace` into test/build/llvm-cov commands, while solo packages,
/// `--version` probes, malformed manifests, and missing manifests do not.
#[test]
fn cargo_workspace_args_include_members_only_for_workspaces() {
    let tmp = package_and_workspace();
    let root = tmp.path();
    for (args, want) in [
        (
            &["test", "--color=never", "--", "--list"][..],
            &["test", "--workspace", "--color=never", "--", "--list"][..],
        ),
        (
            &["test", "--no-fail-fast", "--color=never"][..],
            &["test", "--workspace", "--no-fail-fast", "--color=never"][..],
        ),
        (
            &[
                "test",
                "tests::util_works",
                "--color=never",
                "--",
                "--exact",
            ][..],
            &[
                "test",
                "--workspace",
                "tests::util_works",
                "--color=never",
                "--",
                "--exact",
            ][..],
        ),
        (
            &["test", "--no-run", "--message-format=json"][..],
            &["test", "--workspace", "--no-run", "--message-format=json"][..],
        ),
        (
            &["llvm-cov", "--no-fail-fast", "--lcov"][..],
            &["llvm-cov", "--workspace", "--no-fail-fast", "--lcov"][..],
        ),
    ] {
        assert_eq!(args_of(&cargo_cmd(root, args)), want);
    }
    assert_eq!(
        workspace_args(root, &["llvm-cov", "--version"]),
        ["llvm-cov", "--version"],
        "version probes stay untouched"
    );

    // Virtual manifest also receives --workspace.
    std::fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"a\", \"b\"]\n",
    )
    .unwrap();
    assert_eq!(workspace_args(root, &["test"]), ["test", "--workspace"]);

    // Negative: solo package (even with commented [workspace]), broken TOML, no manifest.
    let solo = tempfile::tempdir().unwrap();
    std::fs::write(
        solo.path().join("Cargo.toml"),
        "[package]\nname = \"solo\"\nversion = \"0.1.0\"\n# [workspace] in a comment\n",
    )
    .unwrap();
    assert_eq!(
        workspace_args(solo.path(), &["test", "--no-fail-fast"]),
        ["test", "--no-fail-fast"]
    );
    std::fs::write(solo.path().join("Cargo.toml"), "[workspace\nbroken").unwrap();
    assert_eq!(workspace_args(solo.path(), &["test"]), ["test"]);
    let none = tempfile::tempdir().unwrap();
    assert_eq!(workspace_args(none.path(), &["test"]), ["test"]);
}

/// Cargo JSON artifact lines rank unit test binaries lib > bin > integration
/// while preserving target name, `src_path`, and integration flag.
#[test]
fn cargo_json_artifact_lines_yield_the_unit_test_binary() {
    let lines = [
        r#"{"reason":"compiler-artifact","target":{"kind":["test"],"name":"cli","src_path":"/p/tests/cli.rs"},"profile":{"test":true},"executable":"/p/target/debug/deps/cli-2a2d806b06669aa7"}"#,
        r#"{"reason":"compiler-artifact","target":{"kind":["lib"],"name":"croft"},"profile":{"test":true},"executable":"/p/target/debug/deps/croft-lib00"}"#,
        r#"{"reason":"compiler-artifact","target":{"kind":["bin"],"name":"croft"},"profile":{"test":true},"executable":"/p/target/debug/deps/croft-bin00"}"#,
        r#"{"reason":"build-finished","success":true}"#,
    ];
    let got = test_binary_candidates(&lines.join("\n"));
    assert_eq!(
        got.iter().map(|c| c.path.clone()).collect::<Vec<_>>(),
        [
            PathBuf::from("/p/target/debug/deps/croft-lib00"),
            PathBuf::from("/p/target/debug/deps/croft-bin00"),
            PathBuf::from("/p/target/debug/deps/cli-2a2d806b06669aa7"),
        ]
    );
    assert_eq!(got[2].target, "cli");
    assert_eq!(got[2].src_path, PathBuf::from("/p/tests/cli.rs"));
    assert!(got[2].integration && !got[0].integration && !got[1].integration);
    assert_eq!(
        test_binary_candidates(lines[0])
            .iter()
            .map(|c| c.path.clone())
            .collect::<Vec<_>>(),
        [PathBuf::from("/p/target/debug/deps/cli-2a2d806b06669aa7")]
    );
    assert!(test_binary_candidates(lines[3]).is_empty());
    assert!(test_binary_candidates("").is_empty());
}

/// Cargo's JSON does not say which target defines a test; probing `--list`
/// picks the harness that lists the exact final segment, rejecting superstrings.
#[cfg(unix)]
#[test]
fn probe_picks_the_harness_that_actually_lists_the_test() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let script = |name: &str, body: &str| {
        let p = tmp.path().join(name);
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    };
    let empty = script("bin_harness", r#"echo "0 tests, 0 benchmarks""#);
    let has = script("lib_harness", r#"echo "module::lib_side_test: test""#);
    assert_eq!(
        binary_containing_test(&[empty.clone(), has.clone()], "lib_side_test"),
        Some(has)
    );
    assert_eq!(binary_containing_test(&[empty], "lib_side_test"), None);
    let superstring = script(
        "super_harness",
        r#"echo "module::lib_side_test_extra: test""#,
    );
    assert_eq!(
        binary_containing_test(&[superstring], "lib_side_test"),
        None,
        "a superstring name is not the test"
    );
}

/// A failed workspace build surfaces the cargo error rather than launching a
/// partial artifact from a member that compiled first.
#[test]
fn a_failed_workspace_build_is_an_error_not_a_partial_binary() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("Cargo.toml"),
        "[workspace]\nmembers = [\"good\", \"bad\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    for (pkg, body) in [
        ("good", "#[test]\nfn probed_test() {}\n"),
        ("bad", "fn broken() { missing_symbol }\n"),
    ] {
        let dir = tmp.path().join(pkg);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("Cargo.toml"),
            format!("[package]\nname = \"{pkg}\"\nversion = \"0.0.0\"\nedition = \"2021\"\n"),
        )
        .unwrap();
        std::fs::write(dir.join("src").join("lib.rs"), body).unwrap();
    }
    let err = build_test_binary(tmp.path(), "probed_test", None)
        .expect_err("a failed build must not yield a binary");
    assert!(err.to_string().contains("cargo"), "got: {err}");
}

/// Source-file disambiguation picks the exact harness when `src/lib.rs`,
/// `tests/integ.rs`, and a renamed `[[test]]` target (`tests/custom_source.rs`
/// -> `renamed_harness`) all define the same bare test name.
#[test]
fn source_file_picks_matching_lib_integration_and_renamed_harness() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join("src")).unwrap();
    std::fs::create_dir_all(tmp.path().join("tests")).unwrap();
    std::fs::write(
        tmp.path().join("Cargo.toml"),
        concat!(
            "[package]\nname = \"dup\"\nversion = \"0.0.0\"\nedition = \"2021\"\n",
            "[[test]]\nname = \"renamed_harness\"\npath = \"tests/custom_source.rs\"\n",
        ),
    )
    .unwrap();
    std::fs::write(
        tmp.path().join("src").join("lib.rs"),
        "#[cfg(test)]\nmod tests {\n    #[test]\n    fn same_name() {}\n}\n",
    )
    .unwrap();
    std::fs::write(
        tmp.path().join("tests").join("integ.rs"),
        "#[test]\nfn same_name() {}\n",
    )
    .unwrap();
    std::fs::write(
        tmp.path().join("tests").join("custom_source.rs"),
        "#[test]\nfn same_name() {}\n",
    )
    .unwrap();

    let (mut listed, _) = discovery_of(tmp.path());
    listed.sort();
    assert_eq!(
        listed,
        [
            "dup/lib::tests::same_name",
            "dup/tests/integ::same_name",
            "dup/tests/renamed_harness::same_name"
        ]
    );
    let picked =
        build_test_binary(tmp.path(), "dup/tests/renamed_harness::same_name", None).unwrap();
    assert!(
        picked
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("renamed_harness")
    );
    for (rel, prefix) in [
        ("tests/integ.rs", "integ"),
        ("src/lib.rs", "dup"),
        ("tests/custom_source.rs", "renamed_harness"),
    ] {
        let picked =
            build_test_binary(tmp.path(), "same_name", Some(&tmp.path().join(rel))).unwrap();
        let stem = picked.file_name().unwrap().to_string_lossy().to_string();
        assert!(
            stem.starts_with(prefix),
            "{rel} should pick {prefix}*, got {picked:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// JS arg builders, coverage args/lookup, and runner selection
// ---------------------------------------------------------------------------

/// Discovering test declarations must not evaluate a test module, its
/// imports, pretest hooks or the project's npm test script.
#[test]
fn node_discovery_reads_literals_without_running_the_package() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::create_dir(root.join("test")).unwrap();
    std::fs::write(
        root.join("test/cart.test.ts"),
        r#"
        import { describe, test } from 'node:test';
        // test("comment", () => {})
        describe('cart',()=>{ test("adds tax",()=>{}); test.skip(
            'later', () => {}); test(dynamic,()=>{}); });
    "#,
    )
    .unwrap();
    assert_eq!(
        runner_for(Path::new(NO_EXTENSIONS), root),
        Some(Runner::NodeTest)
    );
    std::fs::write(
        root.join("package.json"),
        r#"{"scripts":{"pretest":"touch ran","test":"node --test dist/test/*.js"}}"#,
    )
    .unwrap();
    let (ids, ok) = discovery_of(root);
    assert_eq!(ok, Some(Some(true)));
    assert_eq!(
        ids,
        [
            "test/cart.test.ts::cart::adds tax",
            "test/cart.test.ts::cart::later"
        ]
    );
    assert!(!root.join("ran").exists());
    let fallback = tempfile::tempdir().unwrap();
    std::fs::write(
        fallback.path().join("package.json"),
        r#"{"scripts":{"test":"touch ran"}}"#,
    )
    .unwrap();
    assert_eq!(discovery_of(fallback.path()).0, ["npm test"]);
    assert!(!fallback.path().join("ran").exists());
}

/// Project glob, nested suite with a space, literal punctuation, failure
/// cause and skip. No npm packages or network access needed.
#[cfg(unix)]
#[test]
fn node_npm_script_reports_leaves_and_scopes_a_rerun_before_the_glob() {
    if crate::proc::find::on_path("npm").is_none()
        || Command::new("node")
            .arg("-v")
            .output()
            .ok()
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .and_then(|v| {
                v.trim_start_matches('v')
                    .split('.')
                    .next()?
                    .parse::<u32>()
                    .ok()
            })
            .is_none_or(|major| major < 20)
    {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("dist/test")).unwrap();
    std::fs::create_dir_all(root.join("test")).unwrap();
    std::fs::write(
        root.join("package.json"),
        r#"{"type":"module","scripts":{"test":"node --test dist/test/*.js"}}"#,
    )
    .unwrap();
    let code = r#"import { describe, it } from 'node:test';
describe("shopping cart",()=>{
    it("total [tax]",()=>{});
    it("broken",()=>{ throw new Error("wrong sum"); });
    it.skip("skips",()=>{});
});
"#;
    for file in ["dist/test/cart.test.js", "test/cart.test.ts"] {
        std::fs::write(root.join(file), code).unwrap();
    }
    let listed = discovery_of(&root).0;
    assert_eq!(listed.len(), 3);
    let mut panel = TestingPanel::new();
    for response in run_raw(&root, None, run_all) {
        match response {
            TestResponse::Case(case) => panel.apply_case(case),
            TestResponse::Failure(name, detail) => panel.set_failure(name, detail),
            _ => {}
        }
    }
    assert_eq!(panel.counts(), (1, 1, 1), "{:?}", panel.cases_for_test());
    assert!(
        panel
            .failure_reason(&listed[1])
            .unwrap()
            .contains("wrong sum")
    );
    assert_eq!(
        panel.failure(&listed[1]).unwrap().site,
        Some((root.join("dist/test/cart.test.js"), 4))
    );
    // A second file contains the very same full title. A row click
    // narrows a plain Node script to its emitting file as well.
    std::fs::write(root.join("dist/test/other.test.js"), code).unwrap();
    let (one, ok) = collect_responses(&root, None, |r, t| run_one(r, t, &listed[0]));
    assert_eq!(ok, Some(Some(true)), "{one:?}");
    assert_eq!(one, [(listed[0].clone(), TestStatus::Passed)]);

    std::fs::remove_file(root.join("dist/test/other.test.js")).unwrap();
    std::fs::write(
        root.join("package.json"),
        r#"{"type":"module","scripts":{"test":"NODE_ENV=test node --test dist/test/*.js"}}"#,
    )
    .unwrap();
    let (via_npm, ok) = collect_responses(&root, None, |r, t| run_one(r, t, &listed[0]));
    assert_eq!(ok, Some(Some(true)));
    assert_eq!(via_npm, one);
    for (code, expected) in [(0, TestStatus::Passed), (1, TestStatus::Failed)] {
        let script =
            serde_json::json!({"scripts":{"test":format!("node -e \"process.exit({code})\"")}});
        std::fs::write(root.join("package.json"), script.to_string()).unwrap();
        std::fs::remove_dir_all(root.join("test")).ok();
        assert_eq!(run_all_of(&root), [(String::from("npm test"), expected)]);
    }
}

/// A real Mocha report can be preceded by console output. Pending tests
/// are skipped, and each failure carries its own JavaScript stack.
#[cfg(unix)]
#[test]
fn mocha_report_keeps_file_suite_title_and_error() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    std::fs::create_dir(root.join("test")).unwrap();
    std::fs::write(
        root.join("test/cart.js"),
        "describe('cart',()=>{ it('broken',()=>{}); it.skip('later',()=>{}); })",
    )
    .unwrap();
    fake_js_runner(
        &root,
        "mocha",
        r#"echo 'setup'
printf '%s\n' '{"failures":[{"file":"test/cart.js","title":"broken","fullTitle":"cart broken","err":{"stack":"Error: wrong sum\n    at Context.<anonymous> (test/cart.js:1:4)"}}],"pending":[{"file":"test/cart.js","fullTitle":"cart later","title":"later"}]}'
exit 1"#,
    );
    let ids = discovery_of(&root).0;
    assert_eq!(
        ids,
        ["test/cart.js::cart::broken", "test/cart.js::cart::later"]
    );
    let results = run_raw(&root, None, run_all);
    assert!(
        results
            .iter()
            .any(|event| matches!(event, TestResponse::Case(case)
            if case.name == ids[1] && case.status == TestStatus::Skipped))
    );
    assert!(
        results
            .iter()
            .any(|event| matches!(event, TestResponse::Failure(name, failure)
            if name == &ids[0] && failure.reason.contains("wrong sum")
                && failure.site == Some((root.join("test/cart.js"),1))))
    );
}

/// Regression tests for review feedback on #3151:
/// - stdout without a trailing newline does not eat the structured node:test record
/// - NODE_ENV + pretest + delegated `npm run` scripts stay file-scoped on single reruns
/// - Mocha discovery skips files importing Vitest/node:test
/// - Mocha runs preserve `--require` / globs from `scripts.test` and strip `.mocharc` `spec` on file reruns
#[cfg(unix)]
#[test]
fn node_and_mocha_scope_stdout_delegation_ownership_and_config_specs() {
    // 1. Mocha static discovery skips files owned by Vitest or node:test.
    let mixed = tempfile::tempdir().unwrap();
    std::fs::create_dir(mixed.path().join("test")).unwrap();
    std::fs::write(
        mixed.path().join("test/vitest.test.js"),
        "import { test } from 'vitest';\ntest('adds', () => {});\n",
    )
    .unwrap();
    std::fs::write(
        mixed.path().join("test/node.test.js"),
        "import { test } from 'node:test';\ntest('node adds', () => {});\n",
    )
    .unwrap();
    std::fs::write(
        mixed.path().join("test/mocha.test.js"),
        "it('mocha adds', () => {});\n",
    )
    .unwrap();
    assert_eq!(
        crate::testing::nodetest::discover_js_tests(mixed.path(), true),
        ["test/mocha.test.js::mocha adds"]
    );

    // 2. Mocha preserves scripts.test flags/globs on Run All and strips .mocharc spec on scoped reruns.
    let mocha_dir = tempfile::tempdir().unwrap();
    let mroot = mocha_dir.path().canonicalize().unwrap();
    std::fs::create_dir(mroot.join("test")).unwrap();
    std::fs::write(mroot.join("test/a.js"), "it('same', () => {});\n").unwrap();
    std::fs::write(mroot.join("test/b.js"), "it('same', () => {});\n").unwrap();
    let mocha_pkg = r#"{"devDependencies":{"mocha":"^11"},"scripts":{"test":"mocha --require ./setup.cjs test/**/*.js"}}"#;
    let log_all = mroot.join("args-all.txt");
    fake_js_runner(
        &mroot,
        "mocha",
        &format!(
            "printf '%s\\n' \"$@\" > \"{}\"\nprintf '%s\\n' '{{\"passes\":[],\"failures\":[],\"pending\":[]}}'\n",
            log_all.display()
        ),
    );
    std::fs::write(mroot.join("package.json"), mocha_pkg).unwrap();
    let _ = run_raw(&mroot, None, run_all);
    let all_args = std::fs::read_to_string(&log_all).unwrap();
    assert!(all_args.contains("--require\n./setup.cjs"), "{all_args}");
    assert!(all_args.contains("test/**/*.js"), "{all_args}");

    std::fs::write(
        mroot.join(".mocharc.json"),
        r#"{"require":"./rc-setup.cjs","spec":["test/**/*.js"]}"#,
    )
    .unwrap();
    let cfg_dump = mroot.join("stripped-cfg.json");
    let log_one = mroot.join("args-one.txt");
    fake_js_runner(
        &mroot,
        "mocha",
        &format!(
            "printf '%s\\n' \"$@\" > \"{}\"\nprev=\"\"\nfor a in \"$@\"; do\n  if [ \"$prev\" = \"--config\" ]; then cp \"$a\" \"{}\"; fi\n  prev=\"$a\"\ndone\nprintf '%s\\n' '{{\"passes\":[{{\"file\":\"test/a.js\",\"title\":\"same\",\"fullTitle\":\"same\"}}],\"failures\":[],\"pending\":[]}}'\n",
            log_one.display(),
            cfg_dump.display(),
        ),
    );
    std::fs::write(mroot.join("package.json"), mocha_pkg).unwrap();
    let _ = collect_responses(&mroot, None, |r, t| run_one(r, t, "test/a.js::same"));
    let one_args = std::fs::read_to_string(&log_one).unwrap();
    assert!(one_args.contains("--require\n./setup.cjs"), "{one_args}");
    assert!(one_args.contains("./test/a.js"), "{one_args}");
    assert!(!one_args.contains("test/**/*.js"), "{one_args}");
    let stripped: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg_dump).unwrap()).unwrap();
    assert_eq!(stripped["require"], "./rc-setup.cjs");
    assert!(stripped.get("spec").is_none(), "{stripped}");

    // 3. Node reporter newline separation, delegated `npm run`, and file-scoped NODE_ENV + pretest.
    if crate::proc::find::on_path("npm").is_none()
        || Command::new("node")
            .arg("-v")
            .output()
            .ok()
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .and_then(|v| {
                v.trim_start_matches('v')
                    .split('.')
                    .next()?
                    .parse::<u32>()
                    .ok()
            })
            .is_none_or(|major| major < 20)
    {
        return;
    }
    let node_dir = tempfile::tempdir().unwrap();
    let nroot = node_dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(nroot.join("test")).unwrap();
    std::fs::write(
        nroot.join("package.json"),
        r#"{"type":"module","scripts":{"pretest":"node -e \"require('fs').writeFileSync('pretest.ran','ok')\"","test":"npm run test:unit","test:unit":"NODE_ENV=custom_env node --test test/*.mjs"}}"#,
    )
    .unwrap();
    std::fs::write(
        nroot.join("test/a.mjs"),
        r#"import { test } from 'node:test';
import assert from 'node:assert/strict';
test('same title', () => {
    process.stdout.write('progress without newline...');
    assert.equal(process.env.NODE_ENV, 'custom_env');
});
"#,
    )
    .unwrap();
    std::fs::write(
        nroot.join("test/b.mjs"),
        r#"import { test } from 'node:test';
test('same title', () => {
    throw new Error('must not run file b');
});
"#,
    )
    .unwrap();
    let (one, ok) = collect_responses(&nroot, None, |r, t| run_one(r, t, "test/a.mjs::same title"));
    assert_eq!(ok, Some(Some(true)), "{one:?}");
    assert_eq!(
        one,
        [(String::from("test/a.mjs::same title"), TestStatus::Passed)]
    );
    assert!(nroot.join("pretest.ran").is_file(), "pretest hook must run");
}

/// Vitest and Jest arg builders (#1506): regex-escape titles, anchor exact
/// single-test describe chains (including titles containing `::`), anchor
/// describe-suite clicks, keep bare titles unanchored, and scope Jest files
/// via `--runTestsByPath`.
#[test]
fn js_arg_builders_escape_anchor_and_scope_vitest_and_jest() {
    // Single-test exact args: escaping + full describe chain anchor.
    assert_eq!(
        vitest_one_args("tests/math.test.js::math::adds (1 + 1)"),
        [
            "run",
            "tests/math.test.js",
            "-t",
            r"^math(?: | > |::)adds \(1 \+ 1\)$",
            "--reporter=tap-flat",
        ]
    );
    assert_eq!(
        jest_one_args("tests/math.test.js::math::adds (1 + 1)"),
        [
            "--runTestsByPath",
            "tests/math.test.js",
            "-t",
            r"^math(?: | > |::)adds \(1 \+ 1\)$",
            "--json",
        ]
    );

    let id = "src/math.test.js::add::works";
    let jest = jest_one_args(id);
    assert_eq!(
        jest,
        [
            "--runTestsByPath",
            "src/math.test.js",
            "-t",
            "^add(?: | > |::)works$",
            "--json",
        ]
    );
    assert_eq!(vitest_one_args(id)[3], "^add(?: | > |::)works$");
    let filter = regex::Regex::new(&jest[3]).unwrap();
    assert!(filter.is_match("add works") && filter.is_match("add > works"));
    for other in ["add works with negatives", "sub add works", "add  works"] {
        assert!(!filter.is_match(other), "{other} must not match");
    }

    // Titles containing `::` (e.g. IPv6 `::1`) remain intact and anchored.
    let ipv6_anchor = &vitest_one_args("src/net.test.js::server::connects to ::1")[3];
    let ipv6_re = regex::Regex::new(ipv6_anchor).unwrap();
    for full in ["server connects to ::1", "server > connects to ::1"] {
        assert!(ipv6_re.is_match(full), "{full} must run: {ipv6_anchor}");
    }
    for other in ["server connects to ::12", "server connects to"] {
        assert!(!ipv6_re.is_match(other), "{other} must not run");
    }

    // exact_title_anchor edge cases.
    assert_eq!(
        exact_title_anchor("src/a.test.js::works").as_deref(),
        Some("^works$")
    );
    let odd = regex::Regex::new(&exact_title_anchor("a.test.js::x.y::[1] $ok").unwrap()).unwrap();
    assert!(odd.is_match("x.y [1] $ok") && !odd.is_match("xzy [1] $ok"));
    assert_eq!(exact_title_anchor("src/math.test.js"), None);

    // Filter and suite args across vitest and jest.
    for (label, input, suite, want_vitest, want_jest) in [
        (
            "bare title unanchored",
            "works",
            false,
            &["run", "-t", "works", "--reporter=tap-flat"][..],
            &["-t", "works", "--json"][..],
        ),
        (
            "bare title with bracket escaped",
            "parses [ tokens",
            false,
            &["run", "-t", r"parses \[ tokens", "--reporter=tap-flat"][..],
            &["-t", r"parses \[ tokens", "--json"][..],
        ),
        (
            "file + non-suite group escaped",
            "tests/a.test.js::group (x)",
            false,
            &[
                "run",
                "tests/a.test.js",
                "-t",
                r"group \(x\)",
                "--reporter=tap-flat",
            ][..],
            &[
                "--runTestsByPath",
                "tests/a.test.js",
                "-t",
                r"group \(x\)",
                "--json",
            ][..],
        ),
        (
            "whole-file suite omits -t",
            "tests/a.test.js",
            true,
            &["run", "tests/a.test.js", "--reporter=tap-flat"][..],
            &["--runTestsByPath", "tests/a.test.js", "--json"][..],
        ),
        (
            "single describe suite anchored",
            "tests/a.test.js::auth",
            true,
            &[
                "run",
                "tests/a.test.js",
                "-t",
                "^auth(?: | > )",
                "--reporter=tap-flat",
            ][..],
            &[
                "--runTestsByPath",
                "tests/a.test.js",
                "-t",
                "^auth(?: | > )",
                "--json",
            ][..],
        ),
        (
            "nested describe suite anchored",
            "tests/a.test.js::group (x)::inner",
            true,
            &[
                "run",
                "tests/a.test.js",
                "-t",
                r"^group \(x\)(?: | > |::)inner(?: | > )",
                "--reporter=tap-flat",
            ][..],
            &[
                "--runTestsByPath",
                "tests/a.test.js",
                "-t",
                r"^group \(x\)(?: | > |::)inner(?: | > )",
                "--json",
            ][..],
        ),
    ] {
        assert_eq!(
            vitest_filter_args(input, suite),
            want_vitest,
            "vitest: {label}"
        );
        assert_eq!(jest_filter_args(input, suite), want_jest, "jest: {label}");
    }

    assert_eq!(
        coverage_scope_args(
            Runner::Jest,
            &CoverageScope {
                name: String::from("src/math.test.js::add::works"),
                exact: true,
                suite: false,
                file: None,
            },
        ),
        [
            "--runTestsByPath",
            "src/math.test.js",
            "-t",
            "^add(?: | > |::)works$",
        ]
    );
}

/// Coverage args, scoped narrowing (suite/exact/loose without duplicating
/// base flags), package-manager-aware install offers, and hoisted
/// `node_modules/@vitest/coverage-v8` lookup (#263).
#[test]
fn coverage_args_scopes_install_offers_and_hoisted_lookup() {
    let dir = Path::new("/t/cov");
    let py = coverage_args(Runner::Pytest, dir);
    assert!(py.contains(&"--cov-report=lcov:/t/cov/lcov.info".to_string()));
    assert!(
        py.contains(&"--cov-branch".to_string()) && py.contains(&PYTEST_RUN_VERBOSITY.to_string())
    );
    let vi = coverage_args(Runner::Vitest, dir);
    assert!(vi.contains(&"--reporter=tap-flat".to_string()));
    assert!(vi.contains(&"--coverage.reportsDirectory=/t/cov".to_string()));
    let je = coverage_args(Runner::Jest, dir);
    assert!(je.contains(&"--json".to_string()));
    assert!(je.contains(&"--coverageDirectory=/t/cov".to_string()));
    let ca = coverage_args(Runner::Cargo, dir);
    assert_eq!(ca[0], "llvm-cov");
    assert_eq!(ca.last().unwrap(), "/t/cov/lcov.info");
    assert_eq!(coverage_report(dir), Path::new("/t/cov/lcov.info"));

    // Scoped coverage narrowing.
    let scope = |name: &str, exact: bool, suite: bool| CoverageScope {
        name: name.into(),
        exact,
        suite,
        file: None,
    };
    assert_eq!(
        coverage_scope_args(Runner::Cargo, &scope("parse", false, true)),
        ["parse::"]
    );
    assert_eq!(
        coverage_scope_args(Runner::Cargo, &scope("parse::a", true, false)),
        ["parse::a", "--", "--exact"]
    );
    assert_eq!(
        coverage_scope_args(Runner::Cargo, &scope("parse", false, false)),
        ["parse"]
    );
    assert_eq!(
        coverage_scope_args(Runner::Pytest, &scope("test_x", false, true)),
        ["test_x"]
    );
    assert_eq!(
        coverage_scope_args(
            Runner::Pytest,
            &scope("tests/test_x.py::test_a", true, false)
        ),
        ["tests/test_x.py::test_a"]
    );
    assert_eq!(
        coverage_scope_args(Runner::Pytest, &scope("test_a", false, false)),
        ["-k", "test_a"]
    );
    assert_eq!(
        coverage_scope_args(Runner::Vitest, &scope("tests/a.test.js", false, true)),
        vitest_filter_args("tests/a.test.js", true)
            .into_iter()
            .filter(|a| a != "run" && !a.starts_with("--reporter="))
            .collect::<Vec<_>>()
    );
    let vi = coverage_scope_args(Runner::Vitest, &scope("tests/a.test.js::adds", true, false));
    assert!(
        !vi.iter()
            .any(|a| a == "run" || a.starts_with("--reporter="))
    );
    assert!(vi.contains(&String::from("tests/a.test.js")) && vi.contains(&String::from("-t")));
    let je = coverage_scope_args(Runner::Jest, &scope("tests/a.test.js::adds", true, false));
    assert!(!je.contains(&String::from("--json")) && je.contains(&String::from("tests/a.test.js")));

    // Package-manager install offers.
    let d = tempfile::tempdir().unwrap();
    assert_eq!(coverage_install(Runner::Jest, d.path()), None);
    assert_eq!(
        pytest_cov_install(d.path(), None),
        "mkdir .venv && python3 -m venv .venv && .venv/bin/python -m pip install pytest pytest-cov"
    );
    assert_eq!(
        pytest_cov_install(d.path(), Some(Path::new("uv"))),
        "mkdir .venv && uv venv .venv && uv pip install --python .venv/bin/python pytest pytest-cov"
    );
    std::fs::write(d.path().join("uv.lock"), "").unwrap();
    assert_eq!(
        pytest_cov_install(d.path(), Some(Path::new("uv"))),
        "uv add --dev pytest-cov"
    );
    assert_eq!(
        coverage_install(Runner::Vitest, d.path()).unwrap().1,
        "npm install -D @vitest/coverage-v8"
    );
    std::fs::write(d.path().join("pnpm-lock.yaml"), "").unwrap();
    assert_eq!(
        coverage_install(Runner::Vitest, d.path()).unwrap().1,
        "pnpm add -D @vitest/coverage-v8"
    );
    assert_eq!(
        coverage_install(Runner::Cargo, d.path()).unwrap().0,
        "cargo-llvm-cov"
    );

    // #263: hoisted @vitest/coverage-v8 in monorepo root node_modules.
    let tmp = tempfile::tempdir().unwrap();
    let pkg = tmp.path().join("packages/app");
    std::fs::create_dir_all(&pkg).unwrap();
    assert!(!coverage_tool_present(Runner::Vitest, &pkg));
    std::fs::create_dir_all(tmp.path().join("node_modules/@vitest/coverage-v8")).unwrap();
    assert!(coverage_tool_present(Runner::Vitest, &pkg));
}

#[cfg(unix)]
#[test]
fn pytest_selected_interpreter_drives_nested_tests_and_coverage_offers() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    let file = root.join("sub/test_calc.py");
    venv_with_pytest(&root, ".venv");
    venv_with_pytest(file.parent().unwrap(), ".venv");
    std::fs::write(root.join("uv.lock"), "").unwrap();
    let external = venv_with_pytest(tmp.path(), "shared ' env");
    crate::python_env::set_workspace_explicit(&root, Some(external.clone()));
    assert_eq!(pytest_launch_for(&root, Some(&file), None).0, external);
    assert_eq!(pytest_launch_on(&root, None).0, external);
    // Don't suggest modifying a system installation.
    assert_eq!(coverage_install(Runner::Pytest, &root), None);
    std::fs::write(tmp.path().join("shared ' env/pyvenv.cfg"), "uv = 0.8.17\n").unwrap();
    let (_, install) = coverage_install(Runner::Pytest, &root).unwrap();
    let words = shlex::split(&install).unwrap();
    assert!(words.contains(&external.display().to_string()));
    assert_eq!(words.last().unwrap(), "pytest-cov");
    assert!(!install.contains("uv add"));
    // A newly selected environment may still need pytest itself (#973).
    std::fs::remove_file(external.with_file_name("pytest")).unwrap();
    let install = refresh_coverage_install("pytest-cov", &root).unwrap();
    let words = shlex::split(&install).unwrap();
    assert!(words.contains(&external.display().to_string()));
    assert!(install.ends_with(" pytest pytest-cov"));
    // With pytest gone from the local venv, a discovered environment runs the
    // tests, so it is the one offered.
    crate::python_env::set_workspace_explicit(&root, None);
    std::fs::remove_file(root.join("uv.lock")).unwrap();
    std::fs::remove_file(root.join(".venv/bin/pytest")).unwrap();
    std::fs::write(root.join(".venv/bin/python"), "#!/bin/sh\nexit 1\n").unwrap();
    crate::python_env::set_workspace_discovered(&root, Some(external.clone()));
    assert_eq!(pytest_launch_on(&root, None).0, external);
    let (_, install) = coverage_install(Runner::Pytest, &root).unwrap();
    let words = shlex::split(&install).unwrap();
    assert!(words.contains(&external.display().to_string()), "{install}");
    crate::python_env::clear_workspace(&root);
}

#[cfg(unix)]
#[test]
fn pytest_coverage_install_targets_the_test_venv_with_or_without_uv_and_pip() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let uv = Some(Path::new("uv"));
    venv_with_pytest(root, "venv");
    let bin = root.join("venv/bin");
    let cfg = root.join("venv/pyvenv.cfg");
    std::fs::write(&cfg, "home = /usr/bin\nuv = 0.8.17\n").unwrap();
    assert_eq!(
        pytest_cov_install(root, uv),
        "uv pip install --python venv/bin/python pytest-cov"
    );
    assert_eq!(
        pytest_cov_install(root, None),
        "venv/bin/python -m ensurepip && venv/bin/python -m pip install pytest-cov"
    );
    std::fs::write(bin.join("pip"), "").unwrap();
    assert_eq!(
        pytest_cov_install(root, uv),
        "uv pip install --python venv/bin/python pytest-cov"
    );
    std::fs::write(&cfg, "home = /usr/bin\n").unwrap();
    assert_eq!(
        pytest_cov_install(root, uv),
        "venv/bin/python -m pip install pytest-cov"
    );
    std::fs::remove_file(bin.join("pip")).unwrap();
    // A higher-priority environment without pytest must not win.
    scriptless_venv(root, 1);
    assert_eq!(
        pytest_cov_install(root, uv),
        "uv pip install --python venv/bin/python pytest-cov"
    );
    let path = "/home/some one/bin/uv";
    let line = pytest_cov_install(root, Some(Path::new(path)));
    assert_eq!(shlex::split(&line).unwrap()[0], path);
    assert!(!pytest_cov_install(root, Some(Path::new("uv\rjunk"))).contains("junk"));
}

/// #1408: runner selection precedence — file's language, then owner that
/// listed the test or suite under `::` (disambiguating Jest vs Vitest and
/// Rust `tests::` vs pytest `tests/...`), then folder's first runner.
#[test]
fn choose_runner_and_runner_for_file_precedence() {
    let cargo_py = [Runner::Cargo, Runner::Pytest];
    let owners = BTreeMap::from([
        (String::from("tests/test_api.py::test_py"), Runner::Pytest),
        (String::from("tests::adds"), Runner::Cargo),
    ]);
    let py = Path::new("/w/tests/test_api.py");
    let rs = Path::new("/w/src/lib.rs");
    assert_eq!(
        choose_runner(&cargo_py, &owners, "test_py", Some(py)),
        Some(Runner::Pytest)
    );
    assert_eq!(
        choose_runner(&cargo_py, &owners, "adds", Some(rs)),
        Some(Runner::Cargo)
    );
    assert_eq!(
        choose_runner(&cargo_py, &owners, "tests/test_api.py::test_py", None),
        Some(Runner::Pytest)
    );
    assert_eq!(
        choose_runner(&cargo_py, &owners, "tests/test_api.py", None),
        Some(Runner::Pytest)
    );
    assert_eq!(runner_for_file(&cargo_py, Some(py)), Some(Runner::Pytest));
    assert_eq!(
        runner_for_file(
            &[Runner::Pytest, Runner::Jest],
            Some(Path::new("/w/ui/a.test.tsx"))
        ),
        Some(Runner::Jest)
    );

    // Suite matches only at `::` separator (Cargo `tests::adds`, not pytest `tests/...`).
    let py_cargo = [Runner::Pytest, Runner::Cargo];
    let sep_owners = BTreeMap::from([
        (String::from("tests/test_x.py::test_a"), Runner::Pytest),
        (String::from("tests::adds"), Runner::Cargo),
    ]);
    assert_eq!(
        choose_runner(&py_cargo, &sep_owners, "tests", None),
        Some(Runner::Cargo)
    );

    // Vitest + Jest both present: owner disambiguates JS file, else extension order.
    let js_both = [Runner::Vitest, Runner::Jest];
    let js_owners = BTreeMap::from([
        (String::from("ui/a.test.ts::adds"), Runner::Jest),
        (String::from("web/b.test.ts::subs"), Runner::Vitest),
    ]);
    let jest_file = Path::new("/w/ui/a.test.ts");
    let vitest_file = Path::new("/w/web/b.test.ts");
    assert_eq!(
        choose_runner(&js_both, &js_owners, "adds", Some(jest_file)),
        Some(Runner::Jest)
    );
    assert_eq!(
        choose_runner(&js_both, &js_owners, "subs", Some(vitest_file)),
        Some(Runner::Vitest)
    );
    assert_eq!(
        choose_runner(&js_both, &js_owners, "ui/a.test.ts::adds", Some(jest_file)),
        Some(Runner::Jest)
    );
    assert_eq!(
        choose_runner(&js_both, &BTreeMap::new(), "adds", Some(jest_file)),
        Some(Runner::Vitest)
    );

    // Fallbacks: unclaimed file, stale owner, no file, and empty runner list.
    let stale = BTreeMap::from([(String::from("x"), Runner::Go)]);
    let md = Path::new("/w/README.md");
    let go = Path::new("/w/main_test.go");
    assert_eq!(
        choose_runner(&cargo_py, &stale, "y", Some(md)),
        Some(Runner::Cargo)
    );
    assert_eq!(
        choose_runner(&cargo_py, &stale, "x", Some(go)),
        Some(Runner::Cargo)
    );
    assert_eq!(runner_for_file(&cargo_py, None), Some(Runner::Cargo));
    assert_eq!(runner_for_file(&[], Some(md)), None);
    assert_eq!(choose_runner(&[], &stale, "x", None), None);
}

// ---------------------------------------------------------------------------
// Rerun-many, maturin, pytest, and JS runners (Unix stand-ins)
// ---------------------------------------------------------------------------

/// #2078: Cancel during Rerun Failed Tests stops the whole rerun, not
/// only the test running then: `run_many` increments the request counter so
/// subsequent queued test names never start after cancel.
#[cfg(unix)]
#[test]
fn cancelling_a_rerun_of_failed_tests_stops_the_names_after_it() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::write(root.join("pyproject.toml"), "[project]\nname = \"g\"\n").unwrap();
    fake_venv(
        root,
        ".venv",
        "echo \"$*\" >> \"$0.log\"\ncase \"$*\" in *test_a*) sleep 1000;; esac\nfor a; do last=$a; done\necho \"$last PASSED\"\nexit 0",
    );
    let log = root.join(".venv/bin/python.log");
    let calls = || std::fs::read_to_string(&log).unwrap_or_default();

    let mut worker = TestWorker::spawn(root.to_path_buf());
    let mut panel = TestingPanel::new();
    worker.set_extensions_dir(PathBuf::from(NO_EXTENSIONS));
    let before = worker.requests_sent();
    let names = vec![String::from("t.py::test_a"), String::from("t.py::test_b")];
    panel.start_many(&names);
    worker.run_many(names);
    assert_eq!(worker.requests_sent(), before + 1, "the rerun is counted");
    wait_until("the first name starts", || {
        worker.drain(&mut panel);
        panel.is_busy() && calls().contains("test_a")
    });
    worker.cancel();
    wait_until("the rerun ends", || {
        worker.drain(&mut panel);
        !panel.is_busy()
    });
    assert!(panel.take_cancelled(), "the end reads as cancelled");
    assert!(
        !calls().contains("test_b"),
        "the name after the cancelled one never starts: {}",
        calls()
    );
}

/// #1535: Rerun Failed Tests runs each name even after one fails, finishes
/// once, passes only when every name reports a pass, and fails when a runner
/// exits 0 without reporting a result.
#[cfg(unix)]
#[test]
fn run_many_runs_every_name_and_fails_if_any_did() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::write(root.join("pyproject.toml"), "[project]\nname = \"g\"\n").unwrap();
    let log = root.join(".venv/bin/python.log");
    let ran = |names: &[&str]| {
        let _ = std::fs::remove_file(&log);
        let names: Vec<String> = names.iter().map(|n| n.to_string()).collect();
        let finished: Vec<Option<bool>> = run_raw(root, None, |r, t| run_many(r, t, &names))
            .into_iter()
            .filter_map(|r| match r {
                TestResponse::Finished { ok } => Some(ok),
                _ => None,
            })
            .collect();
        let calls = std::fs::read_to_string(&log).unwrap_or_default();
        (calls.lines().count(), finished)
    };

    fake_venv(
        root,
        ".venv",
        "echo \"$*\" >> \"$0.log\"\ncase \"$*\" in *test_b*) exit 1;; *test_gone*) exit 0;; esac\nfor a; do last=$a; done\necho \"$last PASSED\"\nexit 0",
    );
    assert_eq!(
        ran(&["t.py::test_a", "t.py::test_b", "t.py::test_c"]),
        (3, vec![Some(false)])
    );
    let calls = std::fs::read_to_string(&log).unwrap();
    assert!(calls.contains("t.py::test_a") && calls.contains("t.py::test_c"));
    assert_eq!(
        ran(&["t.py::test_a", "t.py::test_c"]),
        (2, vec![Some(true)])
    );
    assert_eq!(
        ran(&["t.py::test_a", "t.py::test_gone"]),
        (2, vec![Some(false)])
    );
}

/// #1408: a maturin crate routes `.py` filter runs and pytest-owned single
/// runs to pytest, lists Rust and Python tests together with owners, and runs
/// both runners on Run All.
#[cfg(unix)]
#[test]
fn maturin_crate_lists_and_runs_rust_and_python_tests() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    maturin_project(root);
    let py = root.join("tests/test_x.py");
    let owners = Owners::default();

    // Pre-discovery file-scoped run routes to pytest via extension.
    let (cases, _) = collect_responses(root, Some(&owners), |r, t| {
        run_filter_in(r, t, "test_a", false, Some(&py))
    });
    assert!(
        cases.contains(&(String::from("tests/test_x.py::test_a"), TestStatus::Passed)),
        "{cases:?}"
    );

    // Discovery lists Rust + Python together and records owners.
    let (cases, finished) = collect_responses(root, Some(&owners), |r, t| discover(r, t, false));
    let names: Vec<&str> = cases.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        names,
        [
            "tests::adds",
            "tests/test_x.py::test_a",
            "tests/test_x.py::test_b",
        ]
    );
    assert_eq!(finished, Some(Some(true)));
    assert_eq!(owners.get("tests::adds"), Some(Runner::Cargo));
    assert_eq!(owners.get("tests/test_x.py::test_a"), Some(Runner::Pytest));

    // Post-discovery single-test run routes to pytest via recorded owner.
    let (cases, _) = collect_responses(root, Some(&owners), |r, t| {
        run_one(r, t, "tests/test_x.py::test_a")
    });
    assert!(
        cases.contains(&(String::from("tests/test_x.py::test_a"), TestStatus::Passed)),
        "{cases:?}"
    );

    // Run All runs both Cargo and Pytest; pytest failure fails the run.
    let (cases, finished) = collect_responses(root, Some(&owners), run_all);
    assert!(cases.contains(&(String::from("tests::adds"), TestStatus::Passed)));
    assert!(cases.contains(&(String::from("tests/test_x.py::test_b"), TestStatus::Failed)));
    assert_eq!(finished, Some(Some(false)));
}

/// #1502 & #1503: pytest discovery and runs set verbosity explicitly so quiet
/// `addopts` (`-ra -q`, `-qq`) never hide node IDs or outcomes, and Run All
/// parses pytest-xdist worker-prefixed outcome lines.
#[cfg(unix)]
#[test]
fn pytest_discovery_and_runs_override_addopts_and_parse_xdist() {
    let expected_listed = [
        (String::from("tests/test_x.py::test_a"), TestStatus::NotRun),
        (String::from("tests/test_x.py::test_b"), TestStatus::NotRun),
    ];
    let expected_run = [
        (String::from("tests/test_x.py::test_a"), TestStatus::Passed),
        (String::from("tests/test_x.py::test_b"), TestStatus::Failed),
    ];
    for addopts in ["-ra -q", "-qq", "", "-v"] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        pytest_project_with_addopts(root, addopts);
        let (listed, finished) = collect_responses(root, None, |r, t| discover(r, t, false));
        assert_eq!(listed, expected_listed, "discover addopts {addopts:?}");
        assert_eq!(finished, Some(Some(true)), "discover addopts {addopts:?}");
        let (cases, _) = collect_responses(root, None, run_all);
        assert_eq!(cases, expected_run, "run_all addopts {addopts:?}");
        let (cases, _) = collect_responses(root, None, |r, t| run_one(r, t, "tests/test_x.py"));
        assert_eq!(cases, expected_run, "run_one addopts {addopts:?}");
    }

    // #1503: pytest-xdist (`-n auto`) prints `[gwN] [pct%] OUTCOME node_id`.
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::write(root.join("pyproject.toml"), "[project]\nname = \"x\"\n").unwrap();
    fake_venv(
        root,
        ".venv",
        "cat <<'EOF'\n\
         ============================= test session starts ==============================\n\
         created: 2/2 workers\n\
         2 workers [2 items]\n\
         \n\
         scheduling tests via LoadScheduling\n\
         \n\
         [gw0] [ 50%] PASSED tests/test_x.py::test_a \n\
         [gw1] [100%] FAILED tests/test_x.py::test_b \n\
         =========================== short test summary info ============================\n\
         FAILED tests/test_x.py::test_b - assert False\n\
         ========================= 1 failed, 1 passed in 0.61s ==========================\n\
         EOF\nexit 1",
    );
    assert_eq!(run_all_of(root), expected_run);
}

/// #845: pytest discovery treats only exit 0 and exit 5 (no tests collected)
/// as successful listings; exit 1, exit 2 (collection error), and signal
/// death report failed discovery even if test IDs were printed beforehand.
#[cfg(unix)]
#[test]
fn pytest_discovery_exit_status_and_signal_classification() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::write(root.join("pyproject.toml"), "[project]\nname = \"g\"\n").unwrap();
    assert_eq!(
        runner_for(Path::new(NO_EXTENSIONS), root),
        Some(Runner::Pytest)
    );

    for (label, script, want_cases, want_ok) in [
        (
            "exit 0 lists test",
            "echo tests/test_g.py::test_total\nexit 0",
            Some(&["tests/test_g.py::test_total"][..]),
            Some(Some(true)),
        ),
        (
            "exit 5 empty project",
            "echo 'no tests ran in 0.01s'\nexit 5",
            Some(&[][..]),
            Some(Some(true)),
        ),
        (
            "exit 2 collection error",
            "echo \"E   ModuleNotFoundError: No module named 'groceries'\" >&2\nexit 2",
            Some(&[][..]),
            Some(Some(false)),
        ),
        ("exit 1 failure", "exit 1", None, Some(Some(false))),
        (
            "killed by signal after printing id",
            "echo tests/test_g.py::test_total\nkill -9 $$",
            None,
            Some(Some(false)),
        ),
    ] {
        fake_venv(root, ".venv", script);
        let (cases, finished) = discovery_of(root);
        assert_eq!(finished, want_ok, "{label}");
        if let Some(want) = want_cases {
            assert_eq!(cases, want, "{label}");
        }
    }
}

/// #845 & #2810: pytest launches as `<venv>/bin/python -m pytest` for `.venv`,
/// `venv`, and `.env` (without probing python or PATH `python3`), falls back
/// to probing a scriptless venv's python once, skips venvs lacking pytest,
/// and picks the venv nearest the target test file for single-file runs.
#[cfg(unix)]
#[test]
fn pytest_venv_resolution_and_nearest_file_venv() {
    use std::os::unix::fs::PermissionsExt;

    // .venv, venv, and .env with bin/pytest win without probing python or PATH python3.
    let path_dir = tempfile::tempdir().unwrap();
    let path_bin = fake_path_bin(path_dir.path(), 0);
    let path_env = path_bin.clone().into_os_string();
    for venv in [".venv", "venv", ".env"] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let python = venv_with_pytest(root, venv);
        assert_eq!(
            pytest_launch_on(root, Some(&path_env)),
            (python.clone(), &["-m", "pytest"][..]),
            "{venv}"
        );
        let collect = pytest_cmd(root, &["--collect-only", "-q", "--color=no"]);
        assert_eq!(collect.get_program(), python.as_os_str());
        assert_eq!(
            args_of(&collect),
            ["-m", "pytest", "--collect-only", "-q", "--color=no"]
        );
        assert_eq!(
            args_of(&pytest_cmd(root, &["-v", "--color=no", "t.py::a"])),
            ["-m", "pytest", "-v", "--color=no", "t.py::a"]
        );
    }
    assert!(
        !path_bin.join("python3.log").exists(),
        "venv with pytest must win without probing PATH python3"
    );

    // A venv with bin/pytest does not probe its own python either.
    let tmp = tempfile::tempdir().unwrap();
    let with_script = tmp.path().join("with_script");
    let python = scriptless_venv(&with_script, 0);
    let script = python.with_file_name("pytest");
    std::fs::write(&script, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(pytest_launch_on(&with_script, None).0, python);
    assert!(!python.with_file_name("python.log").exists());

    // Scriptless venv whose python imports pytest wins without probing PATH python3.
    let scriptless_ok = tmp.path().join("scriptless_ok");
    let python = scriptless_venv(&scriptless_ok, 0);
    assert_eq!(
        pytest_launch_on(&scriptless_ok, Some(&path_env)),
        (python, &["-m", "pytest"][..])
    );
    assert!(!path_bin.join("python3.log").exists());

    // Scriptless venv whose python lacks pytest is probed once and skipped.
    let scriptless_bad = tmp.path().join("scriptless_bad");
    let bad_python = scriptless_venv(&scriptless_bad, 1);
    assert_eq!(
        pytest_launch_on(&scriptless_bad, Some(&path_env)),
        (path_bin.join("python3"), &["-m", "pytest"][..])
    );
    assert_eq!(
        std::fs::read_to_string(bad_python.with_file_name("python.log")).unwrap(),
        "-c import pytest\n"
    );

    // Non-executable stub python without pytest is not chosen.
    let stub = tmp.path().join("stub");
    let stub_bin = stub.join(".venv").join("bin");
    std::fs::create_dir_all(&stub_bin).unwrap();
    std::fs::write(stub_bin.join("python"), "").unwrap();
    assert_ne!(
        pytest_launch_on(&stub, std::env::var_os("PATH").as_deref()).0,
        stub_bin.join("python")
    );

    // #2810: single-file run uses the venv nearest that file; workspace-wide does not.
    let proj = tmp.path().join("proj");
    let svc = proj.join("svc");
    let svc_python = venv_with_pytest(&svc, "venv");
    let file = pytest_node_file(&proj, "svc/test_app.py::test_ok").unwrap();
    assert_eq!(file, svc.join("test_app.py"));
    let empty = std::ffi::OsString::new();
    assert_eq!(
        pytest_launch_for(&proj, Some(&file), Some(&empty)).0,
        svc_python
    );
    assert_ne!(pytest_launch_for(&proj, None, Some(&empty)).0, svc_python);
    assert_eq!(pytest_node_file(&proj, "test_ok"), None);
}

/// #845 & #2808: without a venv, a `python3` on PATH that imports pytest runs
/// `python3 -m pytest` (probed once per root), a `python3` lacking pytest
/// falls back to the `pytest` script, and non-executable PATH entries are
/// skipped for the next directory's executable.
#[cfg(unix)]
#[test]
fn pytest_path_fallback_probing_and_non_executable_skip() {
    use std::os::unix::fs::PermissionsExt as _;

    // python3 with pytest: module launch, cached after one probe.
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("has_pytest");
    std::fs::create_dir_all(&root).unwrap();
    let bin = fake_path_bin(tmp.path(), 0);
    let path = bin.clone().into_os_string();
    let want = (bin.join("python3"), &["-m", "pytest"][..]);
    assert_eq!(pytest_launch_on(&root, Some(&path)), want);
    assert_eq!(pytest_launch_on(&root, Some(&path)), want);
    assert_eq!(
        std::fs::read_to_string(bin.join("python3.log")).unwrap_or_default(),
        "-c import pytest\n",
        "probed once"
    );

    // python3 without pytest: falls back to pytest script on PATH.
    let tmp2 = tempfile::tempdir().unwrap();
    let root2 = tmp2.path().join("no_pytest");
    std::fs::create_dir_all(&root2).unwrap();
    let bin2 = fake_path_bin(tmp2.path(), 1);
    let path2 = bin2.clone().into_os_string();
    assert_eq!(
        pytest_launch_on(&root2, Some(&path2)),
        (bin2.join("pytest"), &[][..])
    );

    // #2808: non-executable python3/pytest on PATH are passed over.
    let tmp3 = tempfile::tempdir().unwrap();
    let (first, second) = (tmp3.path().join("a"), tmp3.path().join("b"));
    for name in ["python3", "pytest"] {
        for (dir, mode) in [(&first, 0o644), (&second, 0o755)] {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join(name), "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(dir.join(name), std::fs::Permissions::from_mode(mode))
                .unwrap();
        }
    }
    let joined = std::env::join_paths([&first, &second]).unwrap();
    assert_eq!(python3_program(Some(&joined)), second.join("python3"));
    assert_eq!(pytest_script(Some(&joined)), Some(second.join("pytest")));
}

/// #2809: a project's vitest, a `#!/usr/bin/env node` script, runs under the
/// node croft found off its own `PATH` (nvm's, here), not only under one on
/// croft's `PATH`.
#[cfg(unix)]
#[test]
fn a_js_runner_runs_under_the_node_croft_found() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let found = tmp.path().join(".nvm/versions/node/v22.1.0/bin");
    std::fs::create_dir_all(&found).unwrap();
    let node = found.join("node");
    std::fs::write(&node, "#!/bin/sh\nprintf 'the found node'\n").unwrap();
    std::fs::set_permissions(&node, std::fs::Permissions::from_mode(0o755)).unwrap();
    let root = tmp.path().join("proj");
    let bin = root.join("node_modules/.bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join("vitest"), "#!/usr/bin/env node\n").unwrap();
    std::fs::set_permissions(bin.join("vitest"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let out = js_cmd_for(&root, "vitest", &["run"], Some(&found))
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "the found node");
}

/// #845: JS projects with no test files (vitest 1.6 with `--passWithNoTests`
/// and jest) list as empty ok, while a vitest transform error exiting 1 stays
/// a failed discovery.
#[cfg(unix)]
#[test]
fn js_discovery_distinguishes_empty_projects_from_errors() {
    // Vitest empty with --passWithNoTests -> ok.
    let tmp = tempfile::tempdir().unwrap();
    fake_js_runner(
        tmp.path(),
        "vitest",
        "case \" $* \" in *\" --passWithNoTests \"*) exit 0 ;; esac\n\
         echo 'No test files found, exiting with code 1' >&2\nexit 1",
    );
    assert_eq!(
        runner_for(Path::new(NO_EXTENSIONS), tmp.path()),
        Some(Runner::Vitest)
    );
    assert_eq!(discovery_of(tmp.path()), (Vec::new(), Some(Some(true))));

    // Jest empty -> ok.
    let tmp = tempfile::tempdir().unwrap();
    fake_js_runner(tmp.path(), "jest", "exit 0");
    assert_eq!(
        runner_for(Path::new(NO_EXTENSIONS), tmp.path()),
        Some(Runner::Jest)
    );
    assert_eq!(discovery_of(tmp.path()), (Vec::new(), Some(Some(true))));

    // Vitest transform error exiting 1 -> failed discovery.
    let tmp = tempfile::tempdir().unwrap();
    fake_js_runner(
        tmp.path(),
        "vitest",
        "echo 'Error: Transform failed with 1 error' >&2\nexit 1",
    );
    assert_eq!(discovery_of(tmp.path()), (Vec::new(), Some(Some(false))));
}

/// #1504: a vitest `projects` monorepo uses the JSON report so packages with
/// identical filenames stay distinct (matching discovery IDs), while a
/// single-project config keeps streaming tap-flat.
#[cfg(unix)]
#[test]
fn vitest_projects_uses_json_report_while_single_project_streams_tap_flat() {
    // Multi-project config -> per-package JSON IDs.
    let tmp = tempfile::tempdir().unwrap();
    fake_vitest_monorepo(tmp.path());
    std::fs::write(
        tmp.path().join("vitest.config.ts"),
        "import { defineConfig } from 'vitest/config'\n\
         export default defineConfig({ test: { projects: ['packages/*'] } })\n",
    )
    .unwrap();
    let ran = run_all_of(tmp.path());
    assert_eq!(
        ran,
        [
            (
                String::from("packages/a/x.test.ts::parses input"),
                TestStatus::Passed
            ),
            (
                String::from("packages/a/x.test.ts::rejects bad input"),
                TestStatus::Passed
            ),
            (
                String::from("packages/b/x.test.ts::parses input"),
                TestStatus::Passed
            ),
            (
                String::from("packages/b/x.test.ts::rejects bad input"),
                TestStatus::Failed
            ),
        ]
    );
    let (listed, finished) = discovery_of(tmp.path());
    assert_eq!(finished, Some(Some(true)));
    assert_eq!(listed, ran.into_iter().map(|c| c.0).collect::<Vec<_>>());

    // Single-project config -> flat tap-flat stream.
    let tmp = tempfile::tempdir().unwrap();
    fake_vitest_monorepo(tmp.path());
    std::fs::write(
        tmp.path().join("vitest.config.ts"),
        "export default { test: { include: ['projects/**/*.test.ts'] } }\n",
    )
    .unwrap();
    let ran = run_all_of(tmp.path());
    assert_eq!(ran.len(), 4, "{ran:?}");
    assert!(ran.iter().all(|c| c.0.starts_with("x.test.ts::")));
    let (listed, _) = discovery_of(tmp.path());
    assert_eq!(
        listed,
        ["[a] x.test.ts::parses input", "[b] x.test.ts::parses input"]
    );
}

/// Vitest workspace/projects detection matches `projects:` / `workspace:` keys
/// in config files as well as standalone workspace/projects manifest files.
#[test]
fn vitest_projects_are_found_in_the_config_or_a_workspace_file() {
    for config in [
        "defineConfig({ test: { projects: ['packages/*'] } })",
        "export default { test: { \"projects\" : [] } }",
        "export default { test: { 'projects': [] } }",
        "defineWorkspace; export default { test: { workspace: ['a'] } }",
    ] {
        assert!(declares_vitest_projects(config), "{config}");
    }
    for config in [
        "export default { test: { include: ['projects/**'] } }",
        "const projects = ['a']",
        "export default { test: { myprojects: 1, workspaceRoot: 'x' } }",
        "",
    ] {
        assert!(!declares_vitest_projects(config), "{config}");
    }
    let tmp = tempfile::tempdir().unwrap();
    assert!(!vitest_has_projects(tmp.path()));
    std::fs::write(
        tmp.path().join("vitest.workspace.ts"),
        "export default []\n",
    )
    .unwrap();
    assert!(vitest_has_projects(tmp.path()));
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("vitest.projects.json"), "[]\n").unwrap();
    assert!(vitest_has_projects(tmp.path()));
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("vite.config.mts"), "test: { projects: [] }").unwrap();
    assert!(vitest_has_projects(tmp.path()));
}

/// #1080 review: a run-at-cursor title from `.each`/`.for` is a template;
/// its placeholders match what the runner filled in, so the cases it
/// generated run, while plain text stays escaped.
#[test]
fn an_each_title_filters_on_the_names_its_cases_get() {
    assert_eq!(title_filter_regex("doubles %i"), "doubles .*");
    assert_eq!(title_filter_regex("adds $a + $b"), r"adds .* \+ .*");
    assert_eq!(title_filter_regex("$row.user.name is ok."), r".* is ok\.");
    assert_eq!(title_filter_regex("case %# of %$"), "case .* of .*");
    assert_eq!(title_filter_regex("index $#"), "index .*");
    assert_eq!(title_filter_regex("100%% sure"), "100%%? sure");
    assert_eq!(title_filter_regex("costs $5 (net)"), r"costs \$5 \(net\)");
    assert_eq!(title_filter_regex("50% off"), "50% off");
    assert_eq!(title_filter_regex("equal values"), "equal values");

    // The expansions vitest and jest report all match; a sibling does not.
    let re = regex::Regex::new(&title_filter_regex("adds $a + $b = %i")).unwrap();
    assert!(re.is_match("math adds 1 + 2 = 3"));
    assert!(!re.is_match("math adds 1 - 2 = 3"));

    assert_eq!(
        vitest_filter_args("src/m.test.ts::doubles %i", false),
        vec![
            "run",
            "src/m.test.ts",
            "-t",
            "doubles .*",
            "--reporter=tap-flat"
        ]
    );
    assert_eq!(
        jest_filter_args("src/m.test.ts::doubles %i", false),
        vec![
            "--runTestsByPath",
            "src/m.test.ts",
            "-t",
            "doubles .*",
            "--json"
        ]
    );
}

/// #1080 review: run-at-cursor with coverage narrows a JS title to the
/// caret's file, as its plain run does, so a title other files share adds
/// neither their tests nor their coverage. Exact names, suites and other
/// runners are as they were.
#[test]
fn a_coverage_run_at_cursor_keeps_to_the_carets_file() {
    let root = Path::new("/w");
    let at_cursor = CoverageScope {
        name: String::from("equal values"),
        exact: false,
        suite: false,
        file: Some(PathBuf::from("/w/src/math.test.ts")),
    };
    let scoped = scope_to_file(root, Runner::Vitest, &at_cursor);
    assert_eq!(scoped.name, "src/math.test.ts::equal values");
    assert_eq!(
        coverage_scope_args(Runner::Vitest, &scoped),
        vec!["src/math.test.ts", "-t", "equal values"]
    );
    assert_eq!(
        scope_to_file(root, Runner::Jest, &at_cursor).name,
        "src/math.test.ts::equal values"
    );
    assert_eq!(
        scope_to_file(root, Runner::Pytest, &at_cursor),
        at_cursor,
        "only vitest and jest take a file::title name"
    );
    let exact = CoverageScope {
        name: String::from("src/math.test.ts::equal values"),
        exact: true,
        ..at_cursor.clone()
    };
    assert_eq!(scope_to_file(root, Runner::Vitest, &exact), exact);
    let no_file = CoverageScope {
        file: None,
        ..at_cursor.clone()
    };
    assert_eq!(scope_to_file(root, Runner::Vitest, &no_file), no_file);
}

/// #1383: running a single Rust doctest passes `cargo test --doc` with a
/// whitespace-free filter, the doctest's `<line>)` (for item and crate-level
/// doctests alike), without `--exact`, while regular unit tests still run
/// with `-- --exact`.
#[test]
fn cargo_one_args_routes_doctests_through_doc_without_exact() {
    assert_eq!(
        cargo_one_args("src/lib.rs - add (line 3)"),
        vec!["test", "--doc", "--color=never", "--", "3)"]
    );
    assert_eq!(
        cargo_one_args("src/lib.rs - Foo::bar (line 12) - compile fail"),
        vec!["test", "--doc", "--color=never", "--", "12)"]
    );
    assert_eq!(
        cargo_one_args("src/lib.rs - (line 3)"),
        vec!["test", "--doc", "--color=never", "--", "3)"]
    );
    assert_eq!(
        cargo_one_args("tests::adds"),
        vec!["test", "tests::adds", "--color=never", "--", "--exact"]
    );
    assert_eq!(
        coverage_scope_args(
            Runner::Cargo,
            &CoverageScope {
                name: String::from("src/lib.rs - add (line 3)"),
                exact: true,
                suite: false,
                file: None,
            },
        ),
        vec![
            String::from("--doc"),
            String::from("--"),
            String::from("3)"),
        ]
    );
    assert_eq!(
        coverage_scope_args(
            Runner::Cargo,
            &CoverageScope {
                name: String::from("src/lib.rs - (line 3)"),
                exact: true,
                suite: false,
                file: None,
            },
        ),
        vec![
            String::from("--doc"),
            String::from("--"),
            String::from("3)"),
        ]
    );
}

/// #1383: the doctests a filter also catches are each skipped by a token the
/// selected doctest's name lacks, so the skips can never catch it: a longer
/// line number ending in its own, an item's other example, the same line in
/// another file. One skip that already covers a doctest is not repeated.
#[test]
fn cargo_doctest_skips_leave_only_the_selected_doctest() {
    let listed = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
    // Greptile's case: the crate-level doctest at line 2 and a failing one at
    // line 12 that its `2)` filter also selects.
    assert_eq!(
        cargo_doctest_skips(
            "src/lib.rs - (line 2)",
            &listed(&[
                "src/lib.rs - (line 2)",
                "src/lib.rs - beta (line 12)",
                "src/lib.rs - gamma (line 112)",
                "src/other.rs - (line 2)",
            ]),
        ),
        vec!["--skip", "12)", "--skip", "src/other.rs"]
    );
    // An item's second example: its first one (line 2) is not even listed for
    // `12)`, and a doctest at line 112 is skipped by its own line.
    assert_eq!(
        cargo_doctest_skips(
            "src/lib.rs - add (line 12)",
            &listed(&["src/lib.rs - add (line 12)", "src/lib.rs - add (line 112)"]),
        ),
        vec!["--skip", "112)"]
    );
    // Nothing else selected: nothing to skip.
    assert!(
        cargo_doctest_skips("src/lib.rs - (line 2)", &listed(&["src/lib.rs - (line 2)"]))
            .is_empty()
    );
}

/// #1383: running one doctest in a multi-doctest crate (including a crate-level
/// doctest and a failing sibling its filter also catches) runs only the
/// requested case: every case the run reports is forwarded here, so a
/// sibling that ran would show up.
#[test]
fn single_doctest_run_selects_item_and_crate_level_without_unrelated_failures() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join("src")).unwrap();
    std::fs::write(
        tmp.path().join("Cargo.toml"),
        "[package]\nname = \"doctest_probe\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    std::fs::write(
        tmp.path().join("src/lib.rs"),
        concat!(
            "//! Crate doc\n",
            "//! ```\n",
            "//! assert_eq!(1 + 1, 2);\n",
            "//! ```\n",
            "\n",
            "/// Alpha\n",
            "/// ```\n",
            "/// assert_eq!(2 + 2, 4);\n",
            "/// ```\n",
            "pub fn alpha() {}\n",
            "/// Beta (line 12 shares the `2)` suffix with the crate-level test)\n",
            "/// ```\n",
            "/// assert_eq!(1, 2);\n",
            "/// ```\n",
            "pub fn beta() {}\n",
        ),
    )
    .unwrap();

    let run = |name: &str| -> (bool, Vec<TestCase>) {
        let (tx, rx) = std::sync::mpsc::channel();
        let control = RunControl::default();
        let etx = EpochTx {
            tx: &tx,
            epoch: 0,
            codeql: Path::new("codeql"),
            extensions: Path::new(NO_EXTENSIONS),
            control: &control,
            request: 1,
            owners: None,
            tag: None,
        };
        let target = tmp.path().join("target");
        let filter = cargo_doctest_filter(name).expect("a doctest name");
        let mut list = cargo_doctest_list_cmd(tmp.path(), filter);
        list.env("CARGO_TARGET_DIR", &target);
        let skips = cargo_doctest_skip_args(&etx, list, name).expect("the doctests listed");
        let mut args = cargo_one_args(name);
        args.extend(skips.iter().map(String::as_str));
        let mut cmd = cargo_cmd(tmp.path(), &args);
        cmd.env("CARGO_TARGET_DIR", &target);
        let ok = run_streaming(&etx, cmd, one(parse_test_line)).unwrap_or(false);
        let cases: Vec<TestCase> = rx
            .try_iter()
            .filter_map(|(_, r)| match r {
                TestResponse::Case(c) => Some(c),
                _ => None,
            })
            .collect();
        (ok, cases)
    };

    let (ok_alpha, cases_alpha) = run("src/lib.rs - alpha (line 7)");
    assert!(ok_alpha, "alpha passes without beta poisoning it");
    assert_eq!(
        cases_alpha,
        vec![TestCase {
            name: String::from("src/lib.rs - alpha (line 7)"),
            status: TestStatus::Passed,
        }]
    );

    let (ok_crate, cases_crate) = run("src/lib.rs - (line 2)");
    assert!(
        ok_crate,
        "crate-level doctest runs and passes even when line 12 fails"
    );
    assert_eq!(
        cases_crate,
        vec![TestCase {
            name: String::from("src/lib.rs - (line 2)"),
            status: TestStatus::Passed,
        }]
    );

    let (ok_beta, cases_beta) = run("src/lib.rs - beta (line 12)");
    assert!(!ok_beta, "failing doctest reports failure");
    assert_eq!(
        cases_beta,
        vec![TestCase {
            name: String::from("src/lib.rs - beta (line 12)"),
            status: TestStatus::Failed,
        }]
    );

    // A doctest no substring can tell apart still runs; its result is kept
    // off the selected row and out of its verdict. Shown here by the bare
    // `2)` filter, which also runs the failing line-12 doctest.
    let (tx, rx) = std::sync::mpsc::channel();
    let control = RunControl::default();
    let etx = EpochTx {
        tx: &tx,
        epoch: 0,
        codeql: Path::new("codeql"),
        extensions: Path::new(NO_EXTENSIONS),
        control: &control,
        request: 1,
        owners: None,
        tag: None,
    };
    let name = "src/lib.rs - (line 2)";
    let mut cmd = cargo_cmd(tmp.path(), &cargo_one_args(name));
    cmd.env("CARGO_TARGET_DIR", tmp.path().join("target"));
    assert_eq!(run_cargo_doctest_cmd(&etx, cmd, name), Some(true));
    let names: Vec<String> = rx
        .try_iter()
        .filter_map(|(_, r)| match r {
            TestResponse::Case(c) => Some(c.name),
            _ => None,
        })
        .collect();
    assert_eq!(names, vec![name.to_string()]);
}

/// #2021: a filter that also takes in another, failing test does not fail
/// the one that was picked.
#[test]
fn one_dotnet_test_is_judged_by_its_own_result() {
    let (tx, _rx) = std::sync::mpsc::channel();
    let control = RunControl::default();
    let etx = EpochTx {
        tx: &tx,
        epoch: 0,
        codeql: Path::new("codeql"),
        extensions: Path::new(NO_EXTENSIONS),
        control: &control,
        request: 1,
        owners: None,
        tag: None,
    };
    let sh = |script: &str| {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", script])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    };
    let run = |name: &str| {
        // The second run is for a test the first did not report.
        let first =
            "echo '  Passed reads files [1 ms]'; echo '  Failed reads files twice [1 ms]'; exit 1";
        let second = "echo '  Passed nunit one [1 ms]'; echo '  Failed reads files [1 ms]'; exit 1";
        run_dotnet_case_cmds(&etx, [sh(first), sh(second)].into_iter(), name)
    };
    assert_eq!(run("reads files"), Some(true));
    assert_eq!(run("reads files twice"), Some(false));
    assert_eq!(run("nunit one"), Some(true));
    assert_eq!(run("never reported"), Some(false));
}

//! Running tests: everything, one, several, or those matching a filter, with each
//! runner's arguments.

use super::*;
use crate::idle_wait::SendToUi;

pub(super) fn run_all(root: &Path, tx: &EpochTx) {
    // `None` (no enabled runner claims the root) must never fall through to
    // cargo: the app's entry points refuse first, and this second gate keeps
    // a disabled runner from shelling anything even if a new call site
    // forgets the check. It must also run BEFORE `Started`, which clears the
    // discovered tree — a refusal keeps the panel exactly as it was.
    // Exhaustive matches below, no `_` arm, so a future Runner variant is a
    // compile error here instead of silently cargo.
    let runners = runners_for(tx.extensions, root);
    if runners.is_empty() {
        tx.send(TestResponse::Refused);
        return;
    }
    tx.send(TestResponse::Started(Activity::Running));
    // Every runner runs, even after one fails (#1408).
    let mut ok = true;
    for runner in runners {
        ok &= run_all_with(runner, root, &tx.tagged(runner));
    }
    tx.send(TestResponse::Finished { ok: Some(ok) });
}

/// Run everything `runner` runs; whether it all passed.
pub(super) fn run_all_with(runner: Runner, root: &Path, tx: &EpochTx) -> bool {
    match runner {
        Runner::Pytest => {
            let cmd = pytest_cmd(root, &[PYTEST_RUN_VERBOSITY, "--color=no"]);
            run_streaming(tx, cmd, one(parse_pytest_line))
        }
        Runner::Vitest => run_vitest(
            tx,
            root,
            &[String::from("run"), String::from("--reporter=tap-flat")],
        ),
        Runner::Jest => {
            let cmd = js_cmd(root, "jest", &["--json"]);
            run_jest(tx, root, cmd)
        }
        Runner::NodeTest => run_node_test(tx, root, None, false, false),
        Runner::Mocha => run_mocha(tx, root, None, false, false),
        Runner::NpmScript => run_npm_test(tx, root),
        Runner::Cargo => run_cargo(
            root,
            tx,
            &["test", "--no-fail-fast", "--color=never"],
            false,
            None,
        ),
        Runner::Go => run_go(tx, root, &[String::from("./...")]),
        Runner::Dotnet => run_dotnet(tx, root, &crate::testing::dotnet::all_args()),
        Runner::Codeql => {
            let packs = crate::testing::codeqltest::test_packs(root, &codeql_markers());
            match crate::testing::codeqltest::all_args(root, &packs) {
                Some(args) => run_codeql(tx, root, &args),
                // No test pack: nothing to run, and nothing failed.
                None => Some(true),
            }
        }
    }
    .unwrap_or(false)
}

/// Run a single test by exact name: `cargo test <name> --color=never -- --exact`
/// (`--exact` stops the name being treated as a substring filter), or for
/// pytest the node ID itself, which is already exact. No `Started` is sent: the
/// app marks just this case Running and keeps the rest of the tree, so a
/// single-test run doesn't wipe the discovered list.
pub(super) fn run_one(root: &Path, tx: &EpochTx, name: &str) {
    // See run_all: `None` refuses instead of falling through to cargo, and
    // `Refused` (not a bare Finished) rolls back this case's Running mark.
    let Some(runner) = tx.choose(&runners_for(tx.extensions, root), name, None) else {
        tx.send(TestResponse::Refused);
        return;
    };
    let ok = run_one_case(root, tx, runner, name);
    tx.send(TestResponse::Finished { ok: Some(ok) });
}

/// Run each of `names` exactly, one after another, as a single run (#1535):
/// every runner can run one test by name, which no shared multi-name filter
/// spans. All are run whatever an earlier one did, and the run fails if any
/// of them did.
pub(super) fn run_many(root: &Path, tx: &EpochTx, names: &[String]) {
    let runners = runners_for(tx.extensions, root);
    if runners.is_empty() {
        tx.send(TestResponse::Refused);
        return;
    }
    let mut ok = true;
    for name in names {
        // Each test goes back to the runner that listed it (#1408).
        ok &= tx
            .choose(&runners, name, None)
            .is_some_and(|runner| run_one_case_seen(root, tx, runner, name));
    }
    tx.send(TestResponse::Finished { ok: Some(ok) });
}

/// [`run_one_case`], passed only when the runner also reported a result
/// for `name`: a test renamed since discovery matches nothing, and a
/// name-filtered runner exits cleanly having run zero tests.
pub(super) fn run_one_case_seen(root: &Path, tx: &EpochTx, runner: Runner, name: &str) -> bool {
    let (case_tx, case_rx) = std::sync::mpsc::channel::<(u64, TestResponse)>();
    std::thread::scope(|s| {
        let forward = s.spawn(|| {
            let mut seen = false;
            for (epoch, resp) in case_rx {
                if let TestResponse::Case(case) = &resp {
                    seen |= case.name == name;
                }
                let _ = tx.tx.send_to_ui((epoch, resp));
            }
            seen
        });
        let passed = {
            let etx = EpochTx {
                tx: &case_tx,
                epoch: tx.epoch,
                codeql: tx.codeql,
                extensions: tx.extensions,
                control: tx.control,
                request: tx.request,
                owners: tx.owners,
                tag: tx.tag,
            };
            run_one_case(root, &etx, runner, name)
        };
        drop(case_tx);
        let seen = forward.join().unwrap_or(false);
        passed && seen
    })
}

/// Recognise a rustdoc doctest identifier — both item doctests
/// (`src/lib.rs - add (line 3)`, `src/lib.rs - Foo::bar (line 12) - compile fail`)
/// and crate-level doctests (`src/lib.rs - (line 3)`) — and return a single
/// whitespace-free substring filter for `cargo test --doc` (#1383).
///
/// Rustdoc splits `--test-args` on whitespace, so neither the full doctest
/// name nor `--exact` can select one doctest: the filter is one token of the
/// name, its `<line>)`. That token is the one every doctest has, and every
/// other doctest it also catches (`(line 12)` for `2)`, the same line in
/// another file) has a token of its own that this name lacks, which
/// [`cargo_doctest_skips`] then skips. The item name would not do: two
/// examples on one item can share every token (`add (line 2)` is all inside
/// `add (line 12)`), so the one at line 2 could never be skipped. Regular
/// unit/integration test names are module paths (`a::b::c`) and return `None`.
pub(super) fn cargo_doctest_filter(name: &str) -> Option<&str> {
    let dash = name.find(" - ")?;
    let after_dash = &name[dash + 3..];
    let after_line = match after_dash.strip_prefix("(line ") {
        Some(rest) => rest,
        None => &after_dash[after_dash.rfind(" (line ")? + 7..],
    };
    let rel_close = after_line.find(')')?;
    let digits = &after_line[..rel_close];
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(&after_line[..=rel_close])
}

/// The libtest `--skip` arguments that leave the doctest `name` the only one
/// of `listed` (what its filter selects, by `cargo test --doc -- <filter>
/// --list`) that runs (#1383). Each other doctest is skipped by a token of its
/// own name that `name` does not contain, so the skip can never catch `name`
/// itself; one skip that already catches a doctest covers it. A doctest with
/// no such token (every token of it also in `name`) cannot be told apart by a
/// substring and still runs, its result kept off other rows by
/// [`run_cargo_doctest_cmd`].
pub(super) fn cargo_doctest_skips(name: &str, listed: &[String]) -> Vec<String> {
    let mut skips: Vec<&str> = Vec::new();
    for other in listed.iter().filter(|other| *other != name) {
        if skips.iter().any(|skip| other.contains(skip)) {
            continue;
        }
        // Last first: the line token, the one that tells two doctests of
        // one file apart.
        if let Some(token) = other.split_whitespace().rev().find(|t| !name.contains(t)) {
            skips.push(token);
        }
    }
    skips
        .into_iter()
        .flat_map(|token| [String::from("--skip"), token.to_string()])
        .collect()
}

/// `cargo test --doc -- <filter> --list`: the doctests `filter` selects.
pub(super) fn cargo_doctest_list_cmd(root: &Path, filter: &str) -> Command {
    cargo_cmd(
        root,
        &["test", "--doc", "--color=never", "--", filter, "--list"],
    )
}

/// [`cargo_doctest_skips`] for the doctest `name`, from `list` (its
/// [`cargo_doctest_list_cmd`]). The listing streams like a run, so the build
/// it may start reports progress and a cancel stops it. `None` when it did
/// not succeed (a build error, a cancel): the run ends there with that
/// failure, as the run itself would have.
pub(super) fn cargo_doctest_skip_args(
    tx: &EpochTx,
    list: Command,
    name: &str,
) -> Option<Vec<String>> {
    let listed = std::cell::RefCell::new(Vec::new());
    let ok = run_streaming_shown(
        tx,
        list,
        |_| None,
        |line| {
            listed.borrow_mut().extend(parse_list_line(line));
            Vec::new()
        },
    )?;
    ok.then(|| cargo_doctest_skips(name, &listed.into_inner()))
}

/// `cargo` arguments for running a single test by `name` (#1383): doctests
/// require `--doc` and a single whitespace-free filter after `--` (without
/// `--exact`, which rustdoc cannot match against space-separated doctest
/// identifiers), to which the caller appends the doctest's
/// [`cargo_doctest_skip_args`]; unit/integration tests keep `-- --exact`.
pub(super) fn cargo_one_args(name: &str) -> Vec<&str> {
    if let Some(scope) = cargo_selection(name) {
        let mut args = vec!["test", "--color=never"];
        args.extend(scope.flags);
        args.extend(["--", scope.filter, "--exact"]);
        return args;
    }
    if let Some(filter) = cargo_doctest_filter(name) {
        vec!["test", "--doc", "--color=never", "--", filter]
    } else {
        vec!["test", name, "--color=never", "--", "--exact"]
    }
}

/// Run a single-doctest `cargo test --doc` command, forwarding only `name` to
/// the UI and deriving pass/fail from that case's own outcome so a sibling
/// doctest sharing the substring filter never updates another row or reports
/// failure for a passing clicked doctest (#1383).
pub(super) fn run_cargo_doctest_cmd(tx: &EpochTx, cmd: Command, name: &str) -> Option<bool> {
    let target_outcome = std::cell::Cell::new(None);
    let proc_ok = run_streaming(tx, cmd, |line| {
        let Some(case) = parse_test_line(line) else {
            return Vec::new();
        };
        if case.name == name {
            target_outcome.set(Some(case.status));
            vec![case]
        } else {
            Vec::new()
        }
    })?;
    Some(match target_outcome.get() {
        Some(status) => status != TestStatus::Failed,
        None => proc_ok,
    })
}

/// One test by its exact name under `runner`, its result streamed; true
/// when the runner exited cleanly.
pub(super) fn run_one_case(root: &Path, tx: &EpochTx, runner: Runner, name: &str) -> bool {
    match runner {
        Runner::Pytest => {
            let file = pytest_node_file(root, name);
            let cmd = pytest_cmd_in(
                root,
                file.as_deref(),
                &[PYTEST_RUN_VERBOSITY, "--color=no", name],
            );
            run_streaming(tx, cmd, one(parse_pytest_line))
        }
        Runner::Vitest => run_vitest(tx, root, &vitest_one_args(name)),
        Runner::Jest => {
            let cmd = js_cmd(root, "jest", &jest_one_args(name));
            run_jest(tx, root, cmd)
        }
        Runner::NodeTest => run_node_test(tx, root, Some(name), true, false),
        Runner::Mocha => run_mocha(tx, root, Some(name), true, false),
        Runner::NpmScript => run_npm_test(tx, root),
        Runner::Cargo => {
            let mut args = cargo_one_args(name);
            match cargo_doctest_filter(name) {
                Some(filter) => {
                    match cargo_doctest_skip_args(tx, cargo_doctest_list_cmd(root, filter), name) {
                        Some(skips) => {
                            args.extend(skips.iter().map(String::as_str));
                            run_cargo_doctest_cmd(tx, cargo_cmd(root, &args), name)
                        }
                        None => Some(false),
                    }
                }
                None => run_cargo(
                    root,
                    tx,
                    &args,
                    false,
                    cargo_selection(name).map(|s| s.target),
                ),
            }
        }
        Runner::Go => run_go(tx, root, &crate::testing::gotest::one_args(name)),
        Runner::Dotnet => run_dotnet(tx, root, &crate::testing::dotnet::one_args(name)),
        Runner::Codeql => run_codeql(tx, root, &crate::testing::codeqltest::select_args(name)),
    }
    .unwrap_or(false)
}

/// Run every test matching a name filter. `suite` marks a header click: the
/// cargo arm then anchors the pattern with [`crate::testing::suite_pattern`], since a
/// bare substring like `parse` would also sweep `parse_utils::b`. pytest
/// splits the two shapes: a suite is a node-ID prefix (`tests/test_x.py`,
/// `tests/test_x.py::TestGroup`) passed positionally, a bare function name
/// (run-at-cursor) goes through `-k`, pytest's substring matcher. vitest and
/// jest anchor a suite's describe chain (see [`suite_title_anchor`]), since
/// their `-t` is an unanchored regex over the full name. Like [`run_one`],
/// the app has already marked the affected cases and shown the busy state,
/// so no `Started` is sent.
pub(super) fn run_filter(root: &Path, tx: &EpochTx, pattern: &str, suite: bool) {
    run_filter_in(root, tx, pattern, suite, None);
}

/// [`run_filter`] for a run that came from `file`, whose language picks
/// the runner (#1408).
pub(super) fn run_filter_in(
    root: &Path,
    tx: &EpochTx,
    pattern: &str,
    suite: bool,
    file: Option<&Path>,
) {
    // See run_all: `None` refuses instead of falling through to cargo, and
    // `Refused` (not a bare Finished) rolls back the filtered Running marks.
    let Some(runner) = tx.choose(&runners_for(tx.extensions, root), pattern, file) else {
        tx.send(TestResponse::Refused);
        return;
    };
    let ok = match runner {
        Runner::Pytest => {
            // A suite is always a node-ID prefix; the `.py` sniff keeps a
            // node-ID handed to a plain filter run positional too.
            // Under the venv nearest the file the tests are in (#2810).
            let cmd = if suite || pattern.contains(".py") {
                let named = pytest_node_file(root, pattern);
                pytest_cmd_in(
                    root,
                    named.as_deref().or(file),
                    &[PYTEST_RUN_VERBOSITY, "--color=no", pattern],
                )
            } else {
                pytest_cmd_in(
                    root,
                    file,
                    &[PYTEST_RUN_VERBOSITY, "--color=no", "-k", pattern],
                )
            };
            run_streaming(tx, cmd, one(parse_pytest_line))
        }
        Runner::Vitest => {
            let scoped = scope_js_pattern(root, pattern, file, suite);
            let pat = scoped.as_deref().unwrap_or(pattern);
            run_vitest(tx, root, &vitest_filter_args(pat, suite))
        }
        Runner::Jest => {
            let scoped = scope_js_pattern(root, pattern, file, suite);
            let pat = scoped.as_deref().unwrap_or(pattern);
            let cmd = js_cmd(root, "jest", &jest_filter_args(pat, suite));
            run_jest(tx, root, cmd)
        }
        Runner::NodeTest | Runner::Mocha => {
            let scoped = scope_js_pattern(root, pattern, file, suite);
            let pat = scoped.as_deref().unwrap_or(pattern);
            if runner == Runner::NodeTest {
                run_node_test(tx, root, Some(pat), false, suite)
            } else {
                run_mocha(tx, root, Some(pat), false, suite)
            }
        }
        Runner::NpmScript => run_npm_test(tx, root),
        Runner::Cargo => {
            let scope = cargo_selection(pattern);
            let mut args = vec!["test", "--no-fail-fast", "--color=never"];
            let filter = if let Some(scope) = &scope {
                args.extend_from_slice(&scope.flags);
                scope.filter
            } else {
                pattern
            };
            let anchored;
            if !filter.is_empty() {
                anchored = crate::testing::suite_pattern(filter);
                args.extend(["--", if suite { &anchored } else { filter }]);
            }
            run_cargo(root, tx, &args, false, scope.map(|s| s.target))
        }
        Runner::Go => run_go(
            tx,
            root,
            &crate::testing::gotest::filter_args(pattern, suite),
        ),
        Runner::Dotnet => run_dotnet(
            tx,
            root,
            &crate::testing::dotnet::filter_args(pattern, suite),
        ),
        // A suite is its folder; any other filter is taken as the path (or
        // id) of what to run.
        Runner::Codeql => run_codeql(tx, root, &crate::testing::codeqltest::select_args(pattern)),
    }
    .unwrap_or(false);
    tx.send(TestResponse::Finished { ok: Some(ok) });
}

/// Scope a bare JS/TS run-at-cursor title to its active test file relative to
/// `root` (`src/math.test.ts::equal values`) so Vitest/Jest run only that file
/// with `-t <title>` instead of matching every test file in the workspace
/// (#1080).
pub(super) fn scope_js_pattern(
    root: &Path,
    pattern: &str,
    file: Option<&Path>,
    suite: bool,
) -> Option<String> {
    if suite || pattern.contains("::") {
        return None;
    }
    let rel = file?.strip_prefix(root).ok()?.to_str()?;
    crate::testing::parse::is_js_test_file(rel).then(|| format!("{rel}::{pattern}"))
}

//! Discovering tests without running them: each runner's lister, streamed.

use super::*;

/// List tests without running them (`cargo test -- --list`, or pytest's
/// `--collect-only -q`), streaming each as a `NotRun` case. The cargo path
/// still compiles the test binary, hence the Discovering state. The lister's
/// exit status goes back with `Finished`, so a listing that errors (pytest's
/// exit 2 on a collection error, a build failure) reads as a failed
/// discovery rather than a project with no tests (#845).
pub(super) fn discover(root: &Path, tx: &EpochTx, quiet: bool) {
    // See run_all: refuse before `Started` so the panel keeps its tree.
    let runners = runners_for(tx.extensions, root);
    if quiet {
        tx.send(TestResponse::QuietDiscovery {
            has_runner: !runners.is_empty(),
        });
    }
    if runners.is_empty() {
        if !quiet {
            tx.send(TestResponse::Refused);
        }
        return;
    }
    tx.send(TestResponse::Started(Activity::Discovering));
    // Each runner lists its own tests into the one tree (#1408).
    let mut ok = true;
    let mut claimed_js_files = std::collections::HashSet::new();
    for runner in runners {
        ok &= discover_with_claimed(runner, root, &tx.tagged(runner), &mut claimed_js_files);
    }
    tx.send(TestResponse::Finished { ok: Some(ok) });
}

fn record_claimed_js_file(claimed: &mut std::collections::HashSet<String>, id: &str) {
    let (file, _) = js_id_parts(id);
    if is_js_file(file) {
        claimed.insert(file.replace('\\', "/"));
    }
}

fn discover_with_claimed(
    runner: Runner,
    root: &Path,
    tx: &EpochTx,
    claimed_js_files: &mut std::collections::HashSet<String>,
) -> bool {
    let not_run = |name: String| TestCase {
        name,
        status: TestStatus::NotRun,
    };
    match runner {
        Runner::Pytest => {
            let cmd = pytest_cmd(
                root,
                &["--collect-only", PYTEST_COLLECT_VERBOSITY, "--color=no"],
            );
            let show = |line: &str| Some(line.to_string());
            run_streaming_exit(tx, cmd, show, |line| {
                parse_pytest_collect_line(line)
                    .map(not_run)
                    .into_iter()
                    .collect()
            })
            // Exit 5 is pytest's "no tests were collected": a project with
            // no tests yet, which lists fine.
            .map(|code| matches!(code, Some(0 | 5)))
        }
        // `--passWithNoTests`: vitest 1 has no `list` command, reads the
        // word as a file filter and, finding no file, exits 1 without it.
        // vitest 2 and later exit 0 with no tests either way, and 1 still
        // on a file that fails to load. jest's `--listTests` exits 0 with
        // nothing to list.
        // A projects setup (#1504) lists as JSON, whose absolute files keep
        // each package's tests apart; the text listing names a test by its
        // project and a file relative to that project.
        Runner::Vitest if vitest_has_projects(root) => {
            let listed = std::cell::RefCell::new(String::new());
            let cmd = js_cmd(root, "vitest", &["list", "--json", "--passWithNoTests"]);
            let ok = run_streaming(tx, cmd, |line| {
                let mut listed = listed.borrow_mut();
                listed.push_str(line);
                listed.push('\n');
                Vec::new()
            });
            for name in parse_vitest_list_json(root, &listed.borrow()) {
                record_claimed_js_file(claimed_js_files, &name);
                tx.send(TestResponse::Case(not_run(name)));
            }
            ok
        }
        Runner::Vitest => {
            let cmd = js_cmd(root, "vitest", &["list", "--passWithNoTests"]);
            run_streaming(tx, cmd, |line| {
                parse_vitest_list_line(line)
                    .map(|name| {
                        record_claimed_js_file(claimed_js_files, &name);
                        not_run(name)
                    })
                    .into_iter()
                    .collect()
            })
        }
        // jest can only cheaply list FILES (`--listTests`, absolute paths);
        // per-test names come from the first run's `--json` document.
        Runner::Jest => {
            let cmd = js_cmd(root, "jest", &["--listTests"]);
            run_streaming(tx, cmd, |line| {
                let rel = Path::new(line.trim())
                    .strip_prefix(root)
                    .map(|p| p.display().to_string());
                match rel {
                    Ok(r) if !r.is_empty() => {
                        record_claimed_js_file(claimed_js_files, &r);
                        vec![not_run(r)]
                    }
                    _ => Vec::new(),
                }
            })
        }
        // Neither Node nor Mocha offers side-effect-free discovery.
        // Read declarations without evaluating the project or its hooks.
        Runner::NodeTest | Runner::Mocha => {
            for id in crate::testing::nodetest::discover_js_tests_excluding(
                root,
                runner == Runner::Mocha,
                claimed_js_files,
            ) {
                record_claimed_js_file(claimed_js_files, &id);
                tx.send(TestResponse::Case(not_run(id)));
            }
            Some(true)
        }
        // Fallback when package.json defines a custom `scripts.test` (#999).
        Runner::NpmScript => {
            tx.send(TestResponse::Case(not_run(String::from("npm test"))));
            Some(true)
        }
        Runner::Cargo => run_cargo(root, tx, &["test","--color=never","--","--list"], true, None),
        // `go test -list` compiles each package's tests but runs none.
        Runner::Go => {
            let modules = crate::testing::gotest::Modules::of(root);
            let cmd = go_cmd(root, &modules.expand(&["-list", ".", "./..."]));
            run_streaming_shown(tx, cmd, crate::testing::gotest::shown, |line| {
                crate::testing::gotest::parse_list_event(&modules, line)
                    .map(not_run)
                    .into_iter()
                    .collect()
            })
        }
        // `dotnet test --list-tests` builds and enumerates xUnit/NUnit/MSTest
        // cases without executing them (#2021).
        Runner::Dotnet => {
            let in_list = std::cell::Cell::new(false);
            let args = crate::testing::dotnet::discover_args();
            let cmd = dotnet_cmd(root, &args);
            run_streaming(tx, cmd, |line| {
                let mut inside = in_list.get();
                let found = crate::testing::dotnet::parse_list_line(&mut inside, line);
                in_list.set(inside);
                found.map(not_run).into_iter().collect()
            })
        }
        // Tests are files; listing them needs no CLI, and cannot fail.
        Runner::Codeql => {
            let packs = crate::testing::codeqltest::test_packs(root, &codeql_markers());
            for id in crate::testing::codeqltest::discover(root, &packs) {
                tx.send(TestResponse::Case(not_run(id)));
            }
            Some(true)
        }
    }
    // A lister that never spawned (pytest not installed) failed too.
    .unwrap_or(false)
}

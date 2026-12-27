//! Coverage runs: the LCOV each runner writes, narrowing a run to a scope, the tool that
//! measures it and installing it, and why a run produced no report.

use super::*;

/// The report every runner is asked to write: LCOV, into `dir`.
pub(super) fn coverage_report(dir: &Path) -> PathBuf {
    dir.join("lcov.info")
}

/// Which tests a coverage run covers, when not all of them (#263): `name`
/// as run-at-cursor resolved it, `exact` when it is a full test name
/// rather than a substring filter, `suite` when it is a suite from the
/// Testing tree, selected as a plain run of that suite selects it. `file`
/// is the editor file a run-at-cursor came from: as for a plain run, it
/// picks the runner and narrows a JS title to that file (#1080).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoverageScope {
    pub name: String,
    pub exact: bool,
    pub suite: bool,
    pub file: Option<PathBuf>,
}

/// `scope` as its plain run would select it: a bare vitest/jest title
/// narrowed to the test file it came from (`src/a.test.ts::title`), so a
/// title other files share adds neither their tests nor their coverage
/// (#1080). Other scopes are unchanged.
pub(super) fn scope_to_file(root: &Path, runner: Runner, scope: &CoverageScope) -> CoverageScope {
    let mut scoped = scope.clone();
    if matches!(runner, Runner::Vitest | Runner::Jest)
        && let Some(name) = scope_js_pattern(root, &scope.name, scope.file.as_deref(), scope.suite)
    {
        scoped.name = name;
    }
    scoped
}

/// The filter arguments that narrow a coverage run to `scope`: the same
/// selection a plain run of that test makes, less what [`coverage_args`]
/// already says (vitest's `run` and reporter, jest's `--json`).
pub(super) fn coverage_scope_args(runner: Runner, scope: &CoverageScope) -> Vec<String> {
    let name = scope.name.as_str();
    let drop = |args: Vec<String>, skip: &[&str]| {
        args.into_iter()
            .filter(|a| !skip.contains(&a.as_str()) && !a.starts_with("--reporter="))
            .collect::<Vec<_>>()
    };
    match runner {
        Runner::Pytest => {
            if scope.exact || scope.suite || name.contains(".py") {
                vec![name.to_string()]
            } else {
                vec![String::from("-k"), name.to_string()]
            }
        }
        Runner::Vitest => drop(
            if scope.exact {
                vitest_one_args(name)
            } else {
                vitest_filter_args(name, scope.suite)
            },
            &["run"],
        ),
        Runner::Jest => drop(
            if scope.exact {
                jest_one_args(name)
            } else {
                jest_filter_args(name, scope.suite)
            },
            &["--json"],
        ),
        // `cargo llvm-cov [TESTNAME] [-- <libtest args>]`, as `cargo test`,
        // a suite anchored as its plain run anchors it.
        Runner::Cargo => {
            if let Some(filter) = coverage_doctest_filter(runner, scope) {
                return vec![
                    String::from("--doc"),
                    String::from("--"),
                    filter.to_string(),
                ];
            }
            if let Some(target) = cargo_selection(name) {
                let mut args = target
                    .flags
                    .into_iter()
                    .map(str::to_owned)
                    .collect::<Vec<_>>();
                if !target.filter.is_empty() {
                    args.push(String::from("--"));
                    args.push(if scope.suite {
                        crate::testing::suite_pattern(target.filter)
                    } else {
                        target.filter.to_owned()
                    });
                    if scope.exact {
                        args.push(String::from("--exact"));
                    }
                }
                return args;
            }
            let name = if scope.suite {
                crate::testing::suite_pattern(name)
            } else {
                name.to_string()
            };
            let mut a = vec![name];
            if scope.exact {
                a.push(String::from("--"));
                a.push(String::from("--exact"));
            }
            a
        }
        Runner::Go => {
            if scope.exact {
                crate::testing::gotest::one_args(name)
            } else {
                crate::testing::gotest::filter_args(name, scope.suite)
            }
        }
        // Refused before any argv is built (see run_coverage).
        Runner::Dotnet | Runner::Codeql | Runner::NodeTest | Runner::Mocha | Runner::NpmScript => {
            Vec::new()
        }
    }
}

/// The doctest filter of a coverage run scoped to one Rust doctest (#1383),
/// to which [`run_coverage`] appends the doctest's skip arguments so only it
/// runs and only it is measured.
pub(super) fn coverage_doctest_filter(runner: Runner, scope: &CoverageScope) -> Option<&str> {
    (runner == Runner::Cargo && scope.exact && !scope.suite)
        .then(|| cargo_doctest_filter(&scope.name))
        .flatten()
}

/// The run-everything argv with coverage on, writing LCOV into `dir`. Each
/// keeps the output format the normal run parses, so results stream into
/// the tree as usual.
pub(super) fn coverage_args(runner: Runner, dir: &Path) -> Vec<String> {
    let dir_s = dir.display().to_string();
    let report = coverage_report(dir).display().to_string();
    let v = |args: &[&str]| args.iter().map(|a| a.to_string()).collect::<Vec<_>>();
    match runner {
        Runner::Pytest => {
            let mut a = v(&[
                PYTEST_RUN_VERBOSITY,
                "--color=no",
                "--cov=.",
                "--cov-branch",
            ]);
            a.push(format!("--cov-report=lcov:{report}"));
            a
        }
        Runner::Vitest => {
            let mut a = v(&[
                "run",
                "--reporter=tap-flat",
                "--coverage.enabled",
                "--coverage.reporter=lcov",
            ]);
            a.push(format!("--coverage.reportsDirectory={dir_s}"));
            a
        }
        Runner::Jest => {
            let mut a = v(&["--json", "--coverage", "--coverageReporters=lcov"]);
            a.push(format!("--coverageDirectory={dir_s}"));
            a
        }
        Runner::Cargo => {
            let mut a = v(&[
                "llvm-cov",
                "test",
                "--no-fail-fast",
                "--color=never",
                "--lcov",
                "--output-path",
            ]);
            a.push(report);
            a
        }
        // A Go cover profile, turned into `report` once the run ends.
        Runner::Go => vec![format!("-coverprofile={}", go_cover_profile(dir).display())],
        Runner::Dotnet | Runner::Codeql | Runner::NodeTest | Runner::Mocha | Runner::NpmScript => {
            Vec::new()
        }
    }
}

/// Where a Go coverage run writes its native profile.
pub(super) fn go_cover_profile(dir: &Path) -> PathBuf {
    dir.join("cover.out")
}

/// Install pytest-cov in the environment selected by the pytest runner.
/// Never offer a global pip install. It can modify a different interpreter
/// and is refused by externally managed Python installations (#973).
pub(super) fn pytest_cov_install(root: &Path, uv: Option<&Path>) -> String {
    // The terminal will execute this text. Quote off-PATH installations
    // (including Croft's managed uv) and exclude terminal control bytes.
    let uv = uv.and_then(crate::python_env::quote_path);
    if root.join("uv.lock").is_file() {
        return format!("{} add --dev pytest-cov", uv.as_deref().unwrap_or("uv"));
    }
    let Some(local) = crate::python_env::venv_python_in(root) else {
        // Reserve the name first. A broken venv, symlink or folder the
        // user created after seeing the offer must never be overwritten.
        return match uv {
            Some(uv) => format!(
                "mkdir .venv && {uv} venv .venv && {uv} pip install --python .venv/bin/python pytest pytest-cov"
            ),
            None => String::from(
                "mkdir .venv && python3 -m venv .venv && .venv/bin/python -m pip install pytest pytest-cov",
            ),
        };
    };

    // One project may have several venvs, only one with pytest. Restrict
    // the relative shell path to the runner's fixed list of venv names.
    let (selected, _) = pytest_launch_on(root, std::env::var_os("PATH").as_deref());
    let venv = crate::python_env::VENV_NAMES
        .into_iter()
        .find(|name| root.join(name).join("bin/python") == selected)
        .or_else(|| {
            crate::python_env::VENV_NAMES
                .into_iter()
                .find(|name| root.join(name).join("bin/python") == local)
        })
        .expect("venv_python_in uses VENV_NAMES");
    let dir = root.join(venv);
    let python = format!("{venv}/bin/python");
    install_in_env(&dir, &python, uv.as_deref())
}

fn install_in_env(dir: &Path, python: &str, uv: Option<&str>) -> String {
    let pkgs = if dir.join("bin/pytest").is_file() {
        "pytest-cov"
    } else {
        "pytest pytest-cov"
    };
    let pip = format!("{python} -m pip install {pkgs}");
    let has_pip = ["bin/pip", "bin/pip3"]
        .iter()
        .any(|name| dir.join(name).is_file());
    let made_by_uv = crate::python_env::read_small(&dir.join("pyvenv.cfg")).is_ok_and(|cfg| {
        cfg.lines().any(|line| {
            line.split_once('=')
                .is_some_and(|(key, _)| key.trim() == "uv")
        })
    });
    if (made_by_uv || !has_pip)
        && let Some(uv) = uv
    {
        format!("{uv} pip install --python {python} {pkgs}")
    } else if !has_pip {
        format!("{python} -m ensurepip && {pip}")
    } else {
        pip
    }
}

/// Recompute the install command for `tool` against the current files in
/// `root` so retrying a failed setup picks up a `.venv` created by the first
/// attempt instead of re-running `mkdir .venv` (#973).
pub fn refresh_coverage_install(tool: &str, root: &Path) -> Option<String> {
    let runner = match tool {
        "cargo-llvm-cov" => Runner::Cargo,
        "pytest-cov" => Runner::Pytest,
        "@vitest/coverage-v8" => Runner::Vitest,
        _ => return None,
    };
    coverage_install(runner, root).map(|(_, command)| command)
}

/// What `command`, an install of pytest-cov, writes to: a venv in the project,
/// the project's own dependencies, or an environment that may be shared.
pub fn pytest_cov_target(command: &str) -> PytestCovTarget {
    let local = |word: &str| {
        crate::python_env::VENV_NAMES
            .iter()
            .any(|name| word.strip_prefix(name) == Some("/bin/python"))
    };
    if command.ends_with(" add --dev pytest-cov") {
        PytestCovTarget::Dependencies
    } else if command.split(' ').any(local) {
        PytestCovTarget::ProjectVenv
    } else {
        PytestCovTarget::External
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PytestCovTarget {
    ProjectVenv,
    Dependencies,
    External,
}

/// What installs a runner's coverage tool, picked from the project's own
/// package manager. `None` for jest, whose coverage is built in.
pub(super) fn coverage_install(runner: Runner, root: &Path) -> Option<(&'static str, String)> {
    let has = |f: &str| root.join(f).exists();
    match runner {
        Runner::Cargo => Some((
            "cargo-llvm-cov",
            String::from("cargo install cargo-llvm-cov"),
        )),
        Runner::Pytest => {
            let uv = crate::lsp::install::uv_program();
            // The environment that runs the tests is the one to install
            // into. A local venv is named by its folder below.
            let selected = crate::python_env::explicit_interpreter(root).or_else(|| {
                let (runs, _) = pytest_launch_on(root, std::env::var_os("PATH").as_deref());
                let external = crate::python_env::discovered_interpreter(root)
                    .or_else(crate::python_env::user_default_interpreter)?;
                (external == runs).then_some(external)
            });
            let line = if let Some(py) = selected {
                // A manual system Python choice is valid for running tests.
                // Only offer to install into a real virtual environment.
                let dir = crate::python_env::env_root_for_python(&py)?;
                if !dir.join("pyvenv.cfg").is_file() && !dir.join("conda-meta").is_dir() {
                    return None;
                }
                let python = crate::python_env::quote_path(&py)?;
                let uv = uv.as_deref().and_then(crate::python_env::quote_path);
                install_in_env(&dir, &python, uv.as_deref())
            } else {
                pytest_cov_install(root, uv.as_deref())
            };
            Some(("pytest-cov", line))
        }
        Runner::Vitest => Some((
            "@vitest/coverage-v8",
            if has("pnpm-lock.yaml") {
                String::from("pnpm add -D @vitest/coverage-v8")
            } else if has("yarn.lock") {
                String::from("yarn add -D @vitest/coverage-v8")
            } else {
                String::from("npm install -D @vitest/coverage-v8")
            },
        )),
        // Coverage is built into `go test`; CodeQL, .NET and lightweight JS runners have none to install.
        Runner::Jest
        | Runner::Go
        | Runner::Dotnet
        | Runner::Codeql
        | Runner::NodeTest
        | Runner::Mocha
        | Runner::NpmScript => None,
    }
}

/// Whether the runner's coverage tool can run here.
pub(super) fn coverage_tool_present(runner: Runner, root: &Path) -> bool {
    match runner {
        Runner::Cargo => cargo_cmd(root, &["llvm-cov", "--version"])
            .status()
            .is_ok_and(|s| s.success()),
        Runner::Pytest => pytest_cmd(root, &["--help"])
            .output()
            .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("--cov")),
        // Node resolves a package from the nearest `node_modules` up the
        // tree, so a monorepo's hoisted install at the repository root counts.
        Runner::Vitest => root.ancestors().any(|dir| {
            ["coverage-v8", "coverage-istanbul"]
                .iter()
                .any(|p| dir.join("node_modules/@vitest").join(p).is_dir())
        }),
        Runner::Jest
        | Runner::Go
        | Runner::Dotnet
        | Runner::Codeql
        | Runner::NodeTest
        | Runner::Mocha
        | Runner::NpmScript => true,
    }
}

/// Run everything with coverage (#263). A missing tool is reported before
/// anything runs, with the command that installs it; the tree is left as
/// it was.
pub(super) fn run_coverage(root: &Path, tx: &EpochTx, scope: Option<&CoverageScope>) {
    // A scoped run goes to the runner that owns its test, as a plain run
    // of it does (#1408): a pytest case in a maturin crate is pytest-cov's.
    let runner = match scope {
        Some(scope) => tx.choose(
            &runners_for(tx.extensions, root),
            &scope.name,
            scope.file.as_deref(),
        ),
        None => runner_for(tx.extensions, root),
    };
    let Some(runner) = runner else {
        tx.send(TestResponse::Refused);
        return;
    };
    // Runners without an integrated LCOV emitter say so cleanly.
    if let Some(label) = match runner {
        Runner::Dotnet => Some(".NET tests"),
        Runner::Codeql => Some("CodeQL tests"),
        Runner::NodeTest => Some("node:test"),
        Runner::Mocha => Some("Mocha"),
        Runner::NpmScript => Some("npm test"),
        _ => None,
    } {
        tx.send(TestResponse::Coverage(Err(CoverageError::Unsupported {
            runner: label,
        })));
        tx.send(TestResponse::Finished { ok: None });
        return;
    }
    if !coverage_tool_present(runner, root)
        && let Some((tool, install)) = coverage_install(runner, root)
    {
        {
            tx.send(TestResponse::Coverage(Err(CoverageError::Missing {
                tool,
                install,
            })));
            tx.send(TestResponse::Finished { ok: None });
            return;
        }
    }
    let dir = std::env::temp_dir().join(format!("croft-coverage-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(&dir);
    // A scoped run, like `run_one`, leaves the rest of the tree as it is:
    // the app has already marked what it runs.
    if scope.is_none() {
        tx.send(TestResponse::Started(Activity::Running));
    }
    let mut args = coverage_args(runner, &dir);
    match scope {
        Some(scope) => {
            args.extend(coverage_scope_args(
                runner,
                &scope_to_file(root, runner, scope),
            ));
            // The doctest filter also catches other doctests; their tests
            // must not run, or their code lands in this one's report.
            if let Some(filter) = coverage_doctest_filter(runner, scope) {
                let list = cargo_doctest_list_cmd(root, filter);
                match cargo_doctest_skip_args(tx, list, &scope.name) {
                    Some(skips) => args.extend(skips),
                    None => {
                        tx.send(TestResponse::Coverage(Err(CoverageError::NoReport)));
                        tx.send(TestResponse::Finished { ok: Some(false) });
                        return;
                    }
                }
            }
        }
        // The other runners run everything by default; `go test` only the
        // package in the current directory.
        None if runner == Runner::Go => args.push(String::from("./...")),
        None => {}
    }

    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let ok = match runner {
        Runner::Pytest => run_streaming(tx, pytest_cmd(root, &args), one(parse_pytest_line)),
        Runner::Vitest => {
            let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
            run_vitest(tx, root, &args)
        }
        Runner::Jest => run_jest(tx, root, js_cmd(root, "jest", &args)),
        Runner::Cargo => run_cargo(
            root,
            tx,
            &args,
            false,
            scope
                .and_then(|s| cargo_selection(&s.name))
                .map(|s| s.target),
        ),
        Runner::Go => run_go(tx, root, &args),
        Runner::Dotnet | Runner::Codeql | Runner::NodeTest | Runner::Mocha | Runner::NpmScript => {
            None
        }
    }
    .unwrap_or(false);
    let lcov = if runner == Runner::Go {
        std::fs::read_to_string(go_cover_profile(&dir)).map(|profile| {
            let modules = crate::testing::gotest::Modules::of(root);
            crate::testing::gotest::cover_profile_to_lcov(&profile, &modules)
        })
    } else {
        std::fs::read_to_string(coverage_report(&dir))
    };
    let report = lcov
        .map(|text| crate::testing::coverage::Coverage::from_lcov(&text, root))
        .map_err(|_| CoverageError::NoReport);
    tx.send(TestResponse::Coverage(report));
    tx.send(TestResponse::Finished { ok: Some(ok) });
}

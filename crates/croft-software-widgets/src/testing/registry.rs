//! Data-driven test-runner registry.
//!
//! Mirrors `dap::registry`: which test tool the Testing view drives for a
//! workspace is read from `[[test_runners]]` blocks in the bundled + user
//! extension manifests, not a hardcoded detection ladder. A runner whose
//! contributing extension is disabled in the Extensions panel is skipped, so
//! the Testing view stays empty for that project type — the same
//! "disabled = opt-out" toggle the viewers, LSP servers, and debug adapters
//! use.
//!
//! The run *mechanisms* themselves (cargo libtest / pytest / vitest / jest —
//! their commands, parsers, and binary resolution) are heterogeneous and stay
//! native in `worker.rs`; the manifest's `kind` field only selects which of
//! those croft drives. So a third party can retarget an existing mechanism
//! onto new marker files from a manifest, but cannot introduce a brand-new
//! runner without Rust — exactly the boundary the debug adapters draw.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use super::worker::Runner;
use crate::ext_manifest::{self as manifest, RunnerKindDecl, TestRunnerDecl};

/// Map a manifest's declared runner kind onto the run mechanism croft drives.
fn kind_of(decl: RunnerKindDecl) -> Runner {
    match decl {
        RunnerKindDecl::Cargo => Runner::Cargo,
        RunnerKindDecl::Pytest => Runner::Pytest,
        RunnerKindDecl::Vitest => Runner::Vitest,
        RunnerKindDecl::Jest => Runner::Jest,
        RunnerKindDecl::NodeTest => Runner::NodeTest,
        RunnerKindDecl::Mocha => Runner::Mocha,
        RunnerKindDecl::Go => Runner::Go,
        RunnerKindDecl::Dotnet => Runner::Dotnet,
        RunnerKindDecl::Codeql => Runner::Codeql,
    }
}

/// Whether `root`'s package.json names any of `deps` in its dependencies or
/// devDependencies. The dep check (not mere package.json presence) is the
/// signal: plenty of repos carry a package.json only for docs tooling.
fn package_declares(root: &Path, deps: &[String]) -> bool {
    if deps.is_empty() {
        return false;
    }
    let Ok(text) = std::fs::read_to_string(root.join("package.json")) else {
        return false;
    };
    let Ok(pkg) = serde_json::from_str::<serde_json::Value>(&text) else {
        return false;
    };
    ["devDependencies", "dependencies"].iter().any(|section| {
        pkg.get(section)
            .and_then(|d| d.as_object())
            .is_some_and(|d| deps.iter().any(|dep| d.contains_key(dep)))
    })
}

/// Whether `name` matches pytest's default test-file or fixture conventions
/// (`conftest.py`, `test_*.py`, `*_test.py`) (#955).
fn is_pytest_file_name(name: &str) -> bool {
    name == "conftest.py"
        || (name.ends_with(".py") && (name.starts_with("test_") || name.ends_with("_test.py")))
}

/// Bounded scan for pytest files in `dir`: at the workspace root (`at_root`),
/// checks direct files and recurses only into `tests/` or `test/`; inside
/// those folders, scans up to `depth` nested directories while skipping
/// hidden/build folders and symlinks (#955).
fn dir_has_pytest_file(dir: &Path, at_root: bool, depth: usize, budget: &mut usize) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        if *budget == 0 {
            return false;
        }
        *budget -= 1;
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if (ft.is_file() || (ft.is_symlink() && entry.path().is_file()))
            && is_pytest_file_name(name)
        {
            return true;
        }
        if depth > 0 && ft.is_dir() {
            let enter = if at_root {
                matches!(name, "tests" | "test")
            } else {
                !name.starts_with('.')
                    && !matches!(name, "__pycache__" | "node_modules" | "venv" | "target")
            };
            if enter && dir_has_pytest_file(&entry.path(), false, depth - 1, budget) {
                return true;
            }
        }
    }
    false
}

/// Whether `root` holds pytest test files (`test_*.py`, `*_test.py`) directly
/// or under `tests/` / `test/`, even without `pyproject.toml` or `pytest.ini`
/// (#955).
fn has_pytest_files(root: &Path) -> bool {
    let mut budget = 512;
    dir_has_pytest_file(root, true, 2, &mut budget)
}

/// Whether the workspace at `root` matches one runner declaration: any marker
/// file exists, or package.json names one of its dependency markers. CodeQL's
/// markers are pack files, and every CodeQL repo has those: only one that
/// declares a test pack, at the root or a few folders below, counts.
fn decl_matches(decl: &TestRunnerDecl, root: &Path) -> bool {
    if decl.kind == RunnerKindDecl::Codeql {
        return !super::codeqltest::test_packs(root, &decl.markers).is_empty();
    }
    if decl.kind == RunnerKindDecl::NodeTest {
        return super::nodetest::is_node_test_project(root);
    }
    if decl
        .markers
        .iter()
        .any(|m| !m.starts_with("*.") && root.join(m).is_file())
        || crate::ext_manifest::languages::has_suffix_marker(root, &decl.markers)
        || package_declares(root, &decl.package_deps)
    {
        return true;
    }
    decl.kind == RunnerKindDecl::Pytest && decl.id == "test-pytest" && has_pytest_files(root)
}

/// The runner for `root` from `sources`, skipping any whose extension id is in
/// `disabled`. First enabled match wins (bundled order: cargo, then the JS
/// runners, then pytest — a mixed repo's root is usually the crate). Pure over
/// sources/prefs (testable against a tempdir without touching real prefs).
fn resolve(sources: &[String], disabled: &BTreeSet<String>, root: &Path) -> Option<Runner> {
    resolve_all(sources, disabled, root).first().copied()
}

/// Every runner that claims `root`, in [`resolve`]'s order and each once
/// (#1408): a maturin crate is a Cargo and a pytest project at once, and a
/// Python backend with a JS frontend is both pytest and Vitest or Jest.
fn resolve_all(sources: &[String], disabled: &BTreeSet<String>, root: &Path) -> Vec<Runner> {
    let mut found = Vec::new();
    let mut disabled_js_runner = false;
    for manifest in sources.iter().filter_map(|s| manifest::parse(s).ok()) {
        let is_disabled = disabled.contains(&manifest.id);
        for d in manifest.test_runners {
            if !decl_matches(&d, root) {
                continue;
            }
            let runner = kind_of(d.kind);
            if is_disabled {
                if matches!(
                    runner,
                    Runner::Vitest | Runner::Jest | Runner::NodeTest | Runner::Mocha
                ) {
                    disabled_js_runner = true;
                }
                continue;
            }
            if !found.contains(&runner) {
                found.push(runner);
            }
        }
    }
    // Fallback (#999): when package.json has a real `scripts.test` and no
    // dedicated JS runner claimed the workspace (nor was disabled), offer
    // `npm test`.
    let has_js = found.iter().any(|r| {
        matches!(
            r,
            Runner::Vitest | Runner::Jest | Runner::NodeTest | Runner::Mocha
        )
    });
    if !has_js && !disabled_js_runner && super::nodetest::package_test_script(root).is_some() {
        found.push(Runner::NpmScript);
    }
    found
}

/// Extension names whose `[[test_runners]]` match `root` but are currently
/// disabled in prefs (#999). Used so the "no runner" status only mentions a
/// disabled extension when one actually matches this workspace.
fn resolve_disabled_names(
    sources: &[String],
    disabled: &BTreeSet<String>,
    root: &Path,
) -> Vec<String> {
    let mut names = Vec::new();
    for manifest in sources.iter().filter_map(|s| manifest::parse(s).ok()) {
        if !disabled.contains(&manifest.id) {
            continue;
        }
        if manifest.test_runners.iter().any(|d| decl_matches(d, root))
            && !names.contains(&manifest.name)
        {
            names.push(manifest.name);
        }
    }
    names
}

/// Accurate status-bar message when no enabled test runner claims `root`
/// (#999): mentions a disabled extension ONLY when a matching runner's
/// extension is disabled; otherwise names the supported runners.
pub fn no_runner_status_for(extensions_dir: &Path, root: &Path) -> String {
    let disabled = crate::prefs::Prefs::load_or_default().disabled_extensions;
    no_runner_status_from(&all_sources(extensions_dir), &disabled, root)
}

fn no_runner_status_from(sources: &[String], disabled: &BTreeSet<String>, root: &Path) -> String {
    let off = resolve_disabled_names(sources, disabled, root);
    if off.is_empty() {
        String::from(crate::testing::NO_RUNNER_STATUS)
    } else {
        format!(
            "No test runner detected in this workspace ({} disabled in Extensions)",
            off.join(", ")
        )
    }
}

/// Bundled + user manifest sources, in load order: the user's added
/// extensions, under `extensions_dir`, come last. That puts CodeQL's runner,
/// which comes with the CodeQL extension (#1842), after the bundled ones: a
/// CodeQL repo often carries other projects' marker files too, and those
/// runners should keep claiming them.
fn all_sources(extensions_dir: &Path) -> Vec<String> {
    let mut sources: Vec<String> = manifest::BUNDLED_MANIFESTS
        .iter()
        .map(|s| s.to_string())
        .collect();
    sources.extend(manifest::read_extension_sources(extensions_dir));
    sources
}

/// The test runner for a workspace root from the *enabled* extensions, or
/// `None` when no enabled runner claims it (the Testing view stays empty
/// instead of shelling a tool that would error). Reads prefs + manifests fresh
/// on each call — detection runs on discover/run, never per keystroke, so a
/// panel toggle takes effect on the next discovery.
pub fn runner_for(extensions_dir: &Path, root: &Path) -> Option<Runner> {
    let disabled = crate::prefs::Prefs::load_or_default().disabled_extensions;
    resolve(&all_sources(extensions_dir), &disabled, root)
}

/// The package folders a JS monorepo at `root` declares (#1520): the root
/// `package.json`'s `workspaces` (a list, or `{ "packages": [...] }`), else
/// `pnpm-workspace.yaml`'s `packages:` list, else `packages/*` and `apps/*`.
/// A pattern is a folder or a folder ending in `/*`; `node_modules` and
/// negated (`!`) patterns are skipped. Sorted, existing folders only.
fn workspace_packages(root: &Path) -> Vec<PathBuf> {
    let mut patterns: Vec<String> = std::fs::read_to_string(root.join("package.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|pkg| {
            let ws = pkg.get("workspaces")?;
            let list = ws.as_array().or_else(|| ws.get("packages")?.as_array())?;
            Some(
                list.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect(),
            )
        })
        .unwrap_or_default();
    if patterns.is_empty()
        && let Ok(text) = std::fs::read_to_string(root.join("pnpm-workspace.yaml"))
    {
        let mut in_packages = false;
        for line in text.lines() {
            let trimmed = line.trim();
            if !line.starts_with([' ', '\t', '-']) {
                in_packages = trimmed == "packages:";
                continue;
            }
            if in_packages && let Some(item) = trimmed.strip_prefix('-') {
                patterns.push(item.trim().trim_matches(['\'', '"']).to_owned());
            }
        }
    }
    if patterns.is_empty() {
        patterns = vec![String::from("packages/*"), String::from("apps/*")];
    }
    let mut dirs = BTreeSet::new();
    for pattern in &patterns {
        let pattern = pattern.trim_start_matches("./").trim_end_matches('/');
        if pattern.starts_with('!') || pattern.split('/').any(|c| c == "node_modules") {
            continue;
        }
        match pattern.strip_suffix("/*") {
            Some(parent) if !parent.contains('*') => {
                let Ok(entries) = std::fs::read_dir(root.join(parent)) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir() && entry.file_name() != "node_modules" {
                        dirs.insert(path);
                    }
                }
            }
            None if !pattern.contains('*') => {
                let path = root.join(pattern);
                if path.is_dir() {
                    dirs.insert(path);
                }
            }
            _ => {}
        }
    }
    dirs.into_iter().collect()
}

/// The folder the Testing view runs in for workspace folder `root` with
/// `file` focused (#1520). `root` itself when a runner claims it, as
/// always. Otherwise, as in a monorepo whose packages each declare their
/// own vitest or jest: the nearest folder between `file` and `root` that a
/// runner claims, else the first workspace package one claims, else `root`
/// (which then reports no runner). Pure over `sources` and `disabled`.
fn resolve_test_root(
    sources: &[String],
    disabled: &BTreeSet<String>,
    root: &Path,
    file: Option<&Path>,
) -> PathBuf {
    if resolve(sources, disabled, root).is_some() {
        return root.to_path_buf();
    }
    let claimed = |dir: &Path| resolve(sources, disabled, dir).is_some();
    let in_package = file
        .and_then(Path::parent)
        .filter(|dir| dir.starts_with(root))
        .and_then(|dir| {
            dir.ancestors()
                .take_while(|d| *d != root)
                .filter(|d| {
                    d.strip_prefix(root)
                        .is_ok_and(|rel| !rel.components().any(|c| c.as_os_str() == "node_modules"))
                })
                .find(|d| claimed(d))
                .map(Path::to_path_buf)
        });
    in_package
        .or_else(|| workspace_packages(root).into_iter().find(|d| claimed(d)))
        .unwrap_or_else(|| root.to_path_buf())
}

/// [`resolve_test_root`] over the enabled extensions.
pub fn test_root_for(extensions_dir: &Path, root: &Path, file: Option<&Path>) -> PathBuf {
    let disabled = crate::prefs::Prefs::load_or_default().disabled_extensions;
    resolve_test_root(&all_sources(extensions_dir), &disabled, root, file)
}

/// Every enabled runner that claims `root` (#1408), [`runner_for`]'s first.
pub fn runners_for(extensions_dir: &Path, root: &Path) -> Vec<Runner> {
    let disabled = crate::prefs::Prefs::load_or_default().disabled_extensions;
    resolve_all(&all_sources(extensions_dir), &disabled, root)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bundled() -> Vec<String> {
        manifest::BUNDLED_MANIFESTS
            .iter()
            .map(|s| s.to_string())
            .collect()
    }

    fn none() -> BTreeSet<String> {
        BTreeSet::new()
    }

    /// #1408: a folder with `Cargo.toml` and `pyproject.toml` (a maturin
    /// crate) has both runners, Cargo first; Python with a Vitest frontend
    /// has both too.
    #[test]
    fn a_folder_with_two_languages_has_both_runners() {
        let s = bundled();
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("Cargo.toml"), "[package]\n").unwrap();
        std::fs::write(tmp.path().join("pyproject.toml"), "[project]\n").unwrap();
        assert_eq!(
            resolve_all(&s, &none(), tmp.path()),
            vec![Runner::Cargo, Runner::Pytest]
        );
        assert_eq!(resolve(&s, &none(), tmp.path()), Some(Runner::Cargo));

        let web = tempfile::tempdir().unwrap();
        std::fs::write(web.path().join("pyproject.toml"), "[project]\n").unwrap();
        std::fs::write(
            web.path().join("package.json"),
            r#"{ "devDependencies": { "vitest": "^2" } }"#,
        )
        .unwrap();
        let both = resolve_all(&s, &none(), web.path());
        assert!(
            both.contains(&Runner::Pytest) && both.contains(&Runner::Vitest),
            "{both:?}"
        );
    }

    /// #1408, negative: one language is one runner, a runner two markers
    /// claim is listed once, and a disabled runner is not listed at all.
    #[test]
    fn one_language_is_one_runner_and_a_disabled_one_is_left_out() {
        let s = bundled();
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("pyproject.toml"), "[project]\n").unwrap();
        std::fs::write(tmp.path().join("pytest.ini"), "[pytest]\n").unwrap();
        assert_eq!(resolve_all(&s, &none(), tmp.path()), vec![Runner::Pytest]);
        std::fs::write(tmp.path().join("Cargo.toml"), "[package]\n").unwrap();
        let cargo_off = BTreeSet::from([String::from("test-cargo")]);
        assert_eq!(
            resolve_all(&s, &cargo_off, tmp.path()),
            vec![Runner::Pytest]
        );
    }

    #[test]
    fn bundled_manifests_prefer_cargo_then_python_markers() {
        let s = bundled();
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(
            resolve(&s, &none(), tmp.path()),
            None,
            "no manifest, no runner"
        );
        std::fs::write(tmp.path().join("pyproject.toml"), "[project]\n").unwrap();
        assert_eq!(resolve(&s, &none(), tmp.path()), Some(Runner::Pytest));
        std::fs::write(tmp.path().join("Cargo.toml"), "[package]\n").unwrap();
        assert_eq!(resolve(&s, &none(), tmp.path()), Some(Runner::Cargo));

        let py = tempfile::tempdir().unwrap();
        std::fs::write(py.path().join("pytest.ini"), "[pytest]\n").unwrap();
        assert_eq!(resolve(&s, &none(), py.path()), Some(Runner::Pytest));
    }

    /// #955: pytest runs without pyproject.toml / pytest.ini when the folder
    /// has `conftest.py`, `test_*.py`, `*_test.py`, or a `tests/` folder with
    /// them; plain Python scripts without test files still detect no runner.
    #[test]
    fn pytest_is_detected_from_conftest_and_pytest_file_patterns() {
        let s = bundled();

        // Plain Python module without test files: still no runner.
        let plain = tempfile::tempdir().unwrap();
        std::fs::write(plain.path().join("orders.py"), "x = 1\n").unwrap();
        assert_eq!(resolve(&s, &none(), plain.path()), None);

        // `conftest.py` alone is a pytest marker.
        let with_conftest = tempfile::tempdir().unwrap();
        std::fs::write(with_conftest.path().join("conftest.py"), "").unwrap();
        assert_eq!(
            resolve(&s, &none(), with_conftest.path()),
            Some(Runner::Pytest)
        );

        // Root `test_*.py` and `*_test.py`.
        let root_test = tempfile::tempdir().unwrap();
        std::fs::write(
            root_test.path().join("test_orders.py"),
            "def test_a(): pass\n",
        )
        .unwrap();
        assert_eq!(resolve(&s, &none(), root_test.path()), Some(Runner::Pytest));

        let suffix_test = tempfile::tempdir().unwrap();
        std::fs::write(
            suffix_test.path().join("orders_test.py"),
            "def test_a(): pass\n",
        )
        .unwrap();
        assert_eq!(
            resolve(&s, &none(), suffix_test.path()),
            Some(Runner::Pytest)
        );

        // `tests/unit/test_orders.py` without root manifests.
        let nested = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(nested.path().join("tests/unit")).unwrap();
        std::fs::write(
            nested.path().join("tests/unit/test_orders.py"),
            "def test_a(): pass\n",
        )
        .unwrap();
        assert_eq!(resolve(&s, &none(), nested.path()), Some(Runner::Pytest));

        // Disabling `test-pytest` still disables pattern detection.
        let off = BTreeSet::from([String::from("test-pytest")]);
        assert_eq!(resolve(&s, &off, nested.path()), None);
    }

    #[test]
    fn bundled_manifests_identify_js_runners_from_package_json() {
        let s = bundled();
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("package.json"),
            r#"{"devDependencies":{"vitest":"^3.0.0"}}"#,
        )
        .unwrap();
        assert_eq!(resolve(&s, &none(), tmp.path()), Some(Runner::Vitest));
        std::fs::write(
            tmp.path().join("package.json"),
            r#"{"devDependencies":{"jest":"^30.0.0"}}"#,
        )
        .unwrap();
        assert_eq!(resolve(&s, &none(), tmp.path()), Some(Runner::Jest));
        // A package.json naming neither runner detects nothing (docs tooling,
        // a plain library) instead of shelling a tool that isn't there.
        std::fs::write(
            tmp.path().join("package.json"),
            r#"{"dependencies":{"react":"^19.0.0"}}"#,
        )
        .unwrap();
        assert_eq!(resolve(&s, &none(), tmp.path()), None);
        // A config file marks the runner when the dep is hoisted away.
        std::fs::write(tmp.path().join("vitest.config.ts"), "").unwrap();
        assert_eq!(resolve(&s, &none(), tmp.path()), Some(Runner::Vitest));
        // Cargo still outranks JS at a mixed root.
        std::fs::write(tmp.path().join("Cargo.toml"), "[package]\n").unwrap();
        assert_eq!(resolve(&s, &none(), tmp.path()), Some(Runner::Cargo));

        let jest_cfg = tempfile::tempdir().unwrap();
        std::fs::write(jest_cfg.path().join("package.json"), "{}").unwrap();
        std::fs::write(jest_cfg.path().join("jest.config.js"), "").unwrap();
        assert_eq!(resolve(&s, &none(), jest_cfg.path()), Some(Runner::Jest));
    }

    #[test]
    fn a_go_module_routes_to_go_test() {
        let s = bundled();
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("go.mod"), "module example.com/m\n").unwrap();
        assert_eq!(resolve(&s, &none(), tmp.path()), Some(Runner::Go));
        let off: BTreeSet<String> = [String::from("test-go")].into();
        assert_eq!(resolve(&s, &off, tmp.path()), None);
    }

    /// #1505: a multi-module repo held together by a root `go.work` is a
    /// Go project too, though the root has no `go.mod`.
    #[test]
    fn a_go_work_root_routes_to_go_test() {
        let s = bundled();
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("go.work"), "go 1.24\n\nuse ./lib\n").unwrap();
        assert_eq!(resolve(&s, &none(), tmp.path()), Some(Runner::Go));
        let off: BTreeSet<String> = [String::from("test-go")].into();
        assert_eq!(resolve(&s, &off, tmp.path()), None);
    }

    #[test]
    fn a_codeql_test_pack_routes_to_codeql_but_a_query_pack_does_not() {
        // CodeQL's runner comes with the CodeQL extension (#1842).
        let mut s = bundled();
        s.push(crate::mcp::registry_index::CODEQL_MANIFEST.to_string());
        let tmp = tempfile::tempdir().unwrap();
        let write = |rel: &str, text: &str| {
            let p = tmp.path().join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        };
        // A plain query pack is not a test project.
        write(
            "src/qlpack.yml",
            "name: acme/queries\ndependencies:\n  codeql/go-all: '*'\n",
        );
        write("src/Find.ql", "select 1");
        assert_eq!(resolve(&s, &none(), tmp.path()), None);
        // A test pack below the root is.
        write(
            "test/qlpack.yml",
            "name: acme/tests\nextractor: go\ntests: .\n",
        );
        assert_eq!(resolve(&s, &none(), tmp.path()), Some(Runner::Codeql));
        assert_eq!(
            resolve(&bundled(), &none(), tmp.path()),
            None,
            "not built in: only with CodeQL added"
        );
        let off: BTreeSet<String> = [String::from("codeql")].into();
        assert_eq!(resolve(&s, &off, tmp.path()), None);
        // Another project's marker at the root still wins.
        write("go.mod", "module example.com/m\n");
        assert_eq!(resolve(&s, &none(), tmp.path()), Some(Runner::Go));
    }

    #[test]
    fn a_disabled_runner_extension_stops_claiming_its_projects() {
        let s = bundled();
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("Cargo.toml"), "[package]\n").unwrap();
        std::fs::write(tmp.path().join("pyproject.toml"), "[project]\n").unwrap();
        let mut disabled = BTreeSet::new();
        disabled.insert("test-cargo".to_string());
        // Cargo no longer claims the root, so the next enabled match wins...
        assert_eq!(resolve(&s, &disabled, tmp.path()), Some(Runner::Pytest));
        // ...and with pytest off too, nothing does.
        disabled.insert("test-pytest".to_string());
        assert_eq!(resolve(&s, &disabled, tmp.path()), None);
    }

    #[test]
    fn a_user_manifest_can_retarget_a_built_in_mechanism_to_new_markers() {
        let mut s = bundled();
        // A third-party manifest pointing the pytest mechanism at nox projects.
        s.push(
            r#"
id = "test-nox"
name = "Nox Test Runner"
api_version = 1
[[test_runners]]
id = "test-nox"
label = "pytest (nox)"
kind = "pytest"
markers = ["noxfile.py"]
"#
            .to_string(),
        );
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("noxfile.py"), "").unwrap();
        assert_eq!(resolve(&s, &none(), tmp.path()), Some(Runner::Pytest));
    }

    /// The issue's monorepo: vitest only in `packages/math`.
    fn vitest_monorepo(root: &Path) -> PathBuf {
        let math = root.join("packages/math");
        std::fs::create_dir_all(math.join("src")).unwrap();
        std::fs::write(
            root.join("package.json"),
            r#"{"name":"vmono","private":true,"workspaces":["packages/*"]}"#,
        )
        .unwrap();
        std::fs::write(
            math.join("package.json"),
            r#"{"name":"math","type":"module","devDependencies":{"vitest":"^5.0.3"}}"#,
        )
        .unwrap();
        std::fs::write(math.join("vitest.config.ts"), "export default {};\n").unwrap();
        std::fs::write(math.join("src/add.test.ts"), "test('adds', () => {});\n").unwrap();
        std::fs::create_dir_all(root.join("packages/docs")).unwrap();
        std::fs::write(
            root.join("packages/docs/package.json"),
            r#"{"name":"docs"}"#,
        )
        .unwrap();
        math
    }

    /// #1520: a monorepo whose root declares no runner tests in the package
    /// that declares one: the focused file's, else the first such package.
    #[test]
    fn a_package_that_declares_its_own_runner_is_the_test_root() {
        let s = bundled();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let math = vitest_monorepo(root);
        assert_eq!(resolve(&s, &none(), root), None);
        let test = math.join("src/add.test.ts");
        assert_eq!(resolve_test_root(&s, &none(), root, Some(&test)), math);
        assert_eq!(resolve_test_root(&s, &none(), root, None), math);
        let readme = root.join("README.md");
        assert_eq!(resolve_test_root(&s, &none(), root, Some(&readme)), math);
    }

    /// #1520: jest in a pnpm workspace's `apps/web`, and the focused file
    /// picks between two packages on different runners.
    #[test]
    fn pnpm_packages_and_the_focused_package_pick_the_runner() {
        let s = bundled();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let math = vitest_monorepo(root);
        std::fs::write(
            root.join("package.json"),
            r#"{"name":"vmono","private":true}"#,
        )
        .unwrap();
        std::fs::write(
            root.join("pnpm-workspace.yaml"),
            "packages:\n  - 'apps/*'\n  - \"packages/*\"\n  - '!**/test/**'\n",
        )
        .unwrap();
        let web = root.join("apps/web");
        std::fs::create_dir_all(&web).unwrap();
        std::fs::write(web.join("jest.config.js"), "module.exports = {};\n").unwrap();
        assert_eq!(
            workspace_packages(root),
            vec![web.clone(), root.join("packages/docs"), math.clone()]
        );
        assert_eq!(resolve_test_root(&s, &none(), root, None), web);
        assert_eq!(resolve(&s, &none(), &web), Some(Runner::Jest));
        let test = math.join("src/add.test.ts");
        assert_eq!(resolve_test_root(&s, &none(), root, Some(&test)), math);
        assert_eq!(resolve(&s, &none(), &math), Some(Runner::Vitest));
    }

    /// #1520, negative: a root a runner claims stays the test root; a
    /// package under `node_modules`, a disabled runner, a file outside the
    /// folder and a repo with no runner anywhere all leave the root.
    #[test]
    fn the_root_stays_the_test_root_unless_only_a_package_has_a_runner() {
        let s = bundled();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let math = vitest_monorepo(root);
        let test = math.join("src/add.test.ts");

        let disabled: BTreeSet<String> = s
            .iter()
            .filter_map(|m| manifest::parse(m).ok())
            .filter(|m| {
                m.test_runners
                    .iter()
                    .any(|d| d.kind == RunnerKindDecl::Vitest)
            })
            .map(|m| m.id)
            .collect();
        assert!(!disabled.is_empty());
        assert_eq!(resolve_test_root(&s, &disabled, root, Some(&test)), root);

        let other = tempfile::tempdir().unwrap();
        let dep = other.path().join("node_modules/lib");
        std::fs::create_dir_all(&dep).unwrap();
        std::fs::write(dep.join("vitest.config.ts"), "export default {};\n").unwrap();
        std::fs::write(dep.join("x.test.ts"), "").unwrap();
        assert_eq!(
            resolve_test_root(&s, &none(), other.path(), Some(&dep.join("x.test.ts"))),
            other.path()
        );
        assert_eq!(
            resolve_test_root(&s, &none(), other.path(), Some(&test)),
            other.path(),
            "a file in another folder is not this folder's package"
        );

        std::fs::write(
            root.join("package.json"),
            r#"{"private":true,"workspaces":["packages/*"],"devDependencies":{"jest":"29"}}"#,
        )
        .unwrap();
        assert_eq!(resolve(&s, &none(), root), Some(Runner::Jest));
        assert_eq!(resolve_test_root(&s, &none(), root, Some(&test)), root);
    }

    /// #1520: `workspaces` in its object form, and patterns croft does not
    /// expand, are read without guessing.
    #[test]
    fn workspace_packages_reads_the_object_form_and_skips_what_it_cannot_expand() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for d in ["libs/a", "libs/b", "tools", "deep/x/y"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        std::fs::write(
            root.join("package.json"),
            r#"{"workspaces":{"packages":["libs/*","./tools/","deep/**","!libs/b","node_modules/*"]}}"#,
        )
        .unwrap();
        assert_eq!(
            workspace_packages(root),
            vec![root.join("libs/a"), root.join("libs/b"), root.join("tools")]
        );
        let bare = tempfile::tempdir().unwrap();
        assert!(workspace_packages(bare.path()).is_empty());
    }

    /// #2021: `.csproj`, `.sln`, and `.slnx` projects resolve to `Runner::Dotnet`
    /// through wildcard marker matching, and disabling `test-dotnet` turns it off.
    #[test]
    fn bundled_manifest_detects_dotnet_projects_by_csproj_and_sln() {
        let s = bundled();
        for marker in ["App.csproj", "Solution.sln", "Solution.slnx", "Lib.fsproj"] {
            let tmp = tempfile::tempdir().unwrap();
            std::fs::write(tmp.path().join(marker), "<Project/>").unwrap();
            assert_eq!(
                resolve(&s, &none(), tmp.path()),
                Some(Runner::Dotnet),
                "marker {marker}"
            );
            let disabled: BTreeSet<String> = ["test-dotnet".to_string()].into();
            assert_eq!(resolve(&s, &disabled, tmp.path()), None);
        }
    }

    /// #999: node:test, mocha, npm test fallback, and accurate no-runner status.
    #[test]
    fn node_test_mocha_npm_fallback_and_disabled_status_message() {
        let s = bundled();

        // 1. node:test via package.json script
        let node_proj = tempfile::tempdir().unwrap();
        std::fs::write(
            node_proj.path().join("package.json"),
            r#"{"scripts":{"test":"node --test dist/test/*.js"}}"#,
        )
        .unwrap();
        assert_eq!(
            resolve(&s, &none(), node_proj.path()),
            Some(Runner::NodeTest)
        );
        // Disabling test-node does NOT silently fall back to npm test, and reports test-node disabled.
        let node_off = BTreeSet::from([String::from("test-node")]);
        assert_eq!(resolve(&s, &node_off, node_proj.path()), None);
        let msg = no_runner_status_from(&s, &node_off, node_proj.path());
        assert!(
            msg.contains("Node Test Runner") && msg.contains("disabled"),
            "{msg}"
        );

        // 2. mocha via devDependencies and .mocharc.json
        let mocha_proj = tempfile::tempdir().unwrap();
        std::fs::write(
            mocha_proj.path().join("package.json"),
            r#"{"devDependencies":{"mocha":"^10.0.0"}}"#,
        )
        .unwrap();
        assert_eq!(resolve(&s, &none(), mocha_proj.path()), Some(Runner::Mocha));

        // 3. npm test fallback for unknown JS test scripts (e.g. uvu/ava)
        let npm_proj = tempfile::tempdir().unwrap();
        std::fs::write(
            npm_proj.path().join("package.json"),
            r#"{"scripts":{"test":"uvu tests"}}"#,
        )
        .unwrap();
        assert_eq!(
            resolve(&s, &none(), npm_proj.path()),
            Some(Runner::NpmScript)
        );

        // 4. Empty folder with no disabled extension lists supported runners, NOT "is its extension enabled?"
        let empty = tempfile::tempdir().unwrap();
        let plain = no_runner_status_from(&s, &none(), empty.path());
        assert_eq!(plain, crate::testing::NO_RUNNER_STATUS);
        assert!(!plain.contains("extension enabled"), "{plain}");
        assert!(
            plain.contains("node:test") && plain.contains("mocha"),
            "{plain}"
        );
    }
}

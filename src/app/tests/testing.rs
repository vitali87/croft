//! The Testing view: test discovery, runs, coverage and debugging a test.

use super::*;

/// Clicking a test's gutter play glyph runs that test by name, while
/// Alt+clicking the same glyph routes to the debugger instead of Go to
/// Definition.
#[test]
fn gutter_play_glyph_click_runs_and_alt_click_debugs_test() {
    use crossterm::event::{MouseButton, MouseEventKind};
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("Cargo.toml"),
        "[package]\nname = \"t\"\nversion = \"0.0.0\"\n",
    )
    .unwrap();
    let f = tmp.path().join("t.rs");
    std::fs::write(&f, "#[test]\nfn my_case() { assert!(true); }\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&f).unwrap();
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    term.draw(|frame| app.render(frame)).unwrap();

    let col = app.editor.last_inner.x;
    let row = app.editor.last_inner.y + 1;

    // Alt+click routes to the debugger (occupy build slot so no real cargo build spawns).
    let (_tx, rx) = std::sync::mpsc::channel();
    app.pending_test_debug = Some((rx, String::from("other"), tmp.path().to_path_buf()));
    let mut alt_click = mouse(MouseEventKind::Down(MouseButton::Left), col, row);
    alt_click.modifiers = KeyModifiers::ALT;
    app.handle_mouse(alt_click);
    assert!(
        app.status == "A test binary is already building"
            || app.status.starts_with("lldb-dap not found"),
        "Alt+click on the gutter play glyph must debug that test, got {:?}",
        app.status
    );

    // Plain click on the same glyph runs that test by name.
    app.pending_test_debug = None;
    app.status.clear();
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), col, row));
    assert_eq!(
        app.status, "Running test my_case",
        "the glyph click must start that test by name"
    );
}

/// #856, #1535, #2900: switching workspace roots cancels any pending test debug
/// build, rebinds `test_worker` and `active_test_root`, clears stale panel
/// results, `last_test_run`, and `test_run_status`, discards foreign debug
/// binaries finishing late, and direct `rebind_test_root` forgets `last_test_run`.
#[test]
fn workspace_root_change_resets_testing_worker_panel_runs_and_debug_builds() {
    use crate::testing::model::{TestCase, TestStatus};
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let (a, b) = (root.join("a"), root.join("b"));
    for dir in [&a, &b] {
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("jest.config.js"), "export default {};\n").unwrap();
        std::fs::write(dir.join("src/a.test.ts"), "test('a', () => {});\n").unwrap();
    }

    let mut app = App::new(a.clone()).unwrap();
    assert_eq!(app.test_worker.root(), a);
    app.testing.apply_case(TestCase {
        name: String::from("tests/test_x.py::test_a"),
        status: TestStatus::Failed,
    });
    assert!(!app.testing.is_empty());
    app.last_test_run = Some(LastTestRun::One(String::from("adds")));
    app.await_test_run_outcome(String::from("adds"));
    assert!(app.test_run_status.is_some());
    let (_tx, rx) = std::sync::mpsc::channel();
    app.pending_test_debug = Some((rx, String::from("my_case"), a));

    app.change_workspace_root(b.clone());
    app.settle_workspace_load();
    assert!(app.pending_test_debug.is_none(), "pending build cancelled");
    assert_eq!(app.test_worker.root(), b);
    assert_eq!(app.active_test_root, b);
    assert!(app.testing.is_empty(), "old project's tests dropped");
    assert_eq!(app.testing.failed_count(), 0);
    assert_eq!(app.last_test_run, None, "old project's last run cleared");
    assert!(
        app.test_run_status.is_none(),
        "abandoned run status cleared"
    );

    app.rerun_last_test_run();
    assert_eq!(app.active_test_root, b);
    assert_eq!(app.status, "Rerun Last Run: no test has run yet");

    // A test binary finishing for a foreign workspace root is discarded, never launched.
    let (tx, rx) = std::sync::mpsc::channel();
    app.pending_test_debug = Some((
        rx,
        String::from("my_case"),
        std::path::PathBuf::from("/somewhere/else"),
    ));
    tx.send(Ok(std::path::PathBuf::from(
        "/somewhere/else/target/debug/deps/x-abc123",
    )))
    .unwrap();
    assert!(app.drain_pending_test_debug());
    assert!(app.debug.sessions.is_empty());
    assert!(app.status.contains("workspace changed"), "{}", app.status);
    assert!(app.pending_test_debug.is_none());

    // Direct `rebind_test_root` also clears `last_test_run` (#1535).
    let (_cargo_tmp, mut cargo_app) = testing_app(&[("parse::a", TestStatus::NotRun)]);
    cargo_app.run_suite(String::from("parse"));
    assert_eq!(
        cargo_app.last_test_run,
        Some(LastTestRun::Suite("parse".into()))
    );
    let other = tempfile::tempdir().unwrap();
    cargo_app.rebind_test_root(other.path().to_path_buf());
    assert_eq!(cargo_app.last_test_run, None);
    cargo_app.run_command(crate::widgets::command_palette::Command::TestingRerunLast);
    assert_eq!(cargo_app.status, "Rerun Last Run: no test has run yet");
}

/// #843 on the path the issue took: on desktop Linux, `Ctrl`+`K` `B` with the
/// caret in the editor opens Testing and leaves the line alone. Before the
/// fix `Ctrl`+`K` killed the rest of the line and `b` was typed in its place.
#[cfg(not(target_os = "macos"))]
#[test]
fn ctrl_k_b_opens_testing_and_leaves_the_line_off_macos() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "notes.txt", "DATA = Path(\"data\")");
    app.editor.cursor_col = 0;
    app.handle_key(key(KeyCode::Char('k'), KeyModifiers::CONTROL))
        .unwrap();
    app.handle_key(key(KeyCode::Char('b'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(
        app.editor.lines[0], "DATA = Path(\"data\")",
        "nothing killed, nothing typed"
    );
    assert_eq!(app.sidebar_view, SidebarView::Testing);
}

/// #1639: `Cmd+K Enter` reaches Run Test at Cursor (leaving a preview tab as a
/// preview), test runs save unsaved buffers first, and a unique leaf name
/// resolves to its exact full test name without touching prefix siblings.
#[test]
fn run_test_at_cursor_chord_unique_leaf_and_save_before_run() {
    use crate::testing::model::{TestCase, TestStatus};

    // Cmd+K Enter lands in the Testing handler rather than Keep Open.
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let f = tmp.path().join("a.rs");
    std::fs::write(&f, "x").unwrap();
    app.editor.open_preview(&f).unwrap();
    assert!(app.editor.is_preview(app.editor.active_index()));
    app.handle_key(key(KeyCode::Char('k'), KeyModifiers::SUPER))
        .unwrap();
    assert!(app.cmd_k_leader.is_some());
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.status, "Run Test at Cursor: no function at the caret");
    assert!(app.editor.is_preview(app.editor.active_index()));

    // Unsaved edits are written before running all tests or a uniquely resolved leaf.
    let (tmp, mut app, file) = app_with_unsaved_pinned_file("lib.rs");
    std::fs::write(
        tmp.path().join("Cargo.toml"),
        "[package]\nname = \"t\"\nversion = \"0.0.0\"\n",
    )
    .unwrap();
    app.run_all_tests();
    assert_ne!(app.status, crate::testing::NO_RUNNER_STATUS);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "new\nold\n");

    app.editor.insert_str("newer\n");
    for n in ["parse::run", "other::run_fast"] {
        app.testing.apply_case(TestCase {
            name: n.into(),
            status: TestStatus::NotRun,
        });
    }
    app.run_named_test(String::from("run"));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "new\nnewer\nold\n");
    assert_eq!(
        app.status, "Running test parse::run",
        "a unique leaf resolves to its full name for an exact run"
    );
    assert_eq!(
        app.testing.status_of("other::run_fast"),
        Some(TestStatus::NotRun),
        "a test merely containing the leaf must stay untouched"
    );
}

/// #1841: a workspace with no enabled test runner refuses every run gesture,
/// while opening the Testing view defers discovery to the worker without
/// duplicating in-flight requests or showing a refusal status.
#[test]
fn no_runner_refuses_runs_and_defers_discovery_to_worker() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("notes.txt"), "no project here\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    fn assert_refused(app: &mut App, label: &str) {
        assert!(!app.testing.is_busy(), "{label} must not start");
        assert!(
            app.status.contains("No test runner"),
            "{label} must say why it refused: {:?}",
            app.status
        );
        app.status.clear();
    }
    app.run_all_tests();
    assert_refused(&mut app, "run-all");
    app.run_test(String::from("some::test"));
    assert_refused(&mut app, "single run");
    app.run_suite(String::from("suite"));
    assert_refused(&mut app, "suite run");
    app.run_named_test(String::from("named"));
    assert_refused(&mut app, "named run");

    let sent = app.test_worker.requests_sent();
    app.open_testing_view();
    assert_eq!(app.sidebar_view, SidebarView::Testing);
    assert!(app.test_worker.discover_queued());
    app.open_testing_view();
    app.set_sidebar_view(SidebarView::Explorer);
    app.open_testing_view();
    assert_eq!(
        app.test_worker.requests_sent(),
        sent + 1,
        "reopening before the worker answers must not queue another discovery"
    );
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(500),
        "the worker to find no runner",
        || {
            app.test_worker.drain(&mut app.testing);
            !app.test_worker.discover_queued()
        },
    );
    assert!(!app.testing.take_refusal(), "opening the view says nothing");
    assert!(!app.testing.is_busy());
    assert!(!app.status.contains("No test runner"), "{:?}", app.status);
}

/// #1520, #1973: monorepo Testing follow works out the folder off the UI
/// thread (never re-running on the UI thread when Testing is shown), tracks the
/// focused package, keeps root when no runner exists, and detects a runner
/// marker added under the already-open file on refresh.
#[test]
fn monorepo_testing_follow_runs_off_ui_thread_tracks_focus_and_detects_new_marker() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    std::fs::write(
        root.join("package.json"),
        r#"{"name":"vmono","private":true,"workspaces":["packages/*"]}"#,
    )
    .unwrap();
    for (name, marker) in [("math", "vitest.config.ts"), ("web", "jest.config.js")] {
        let pkg = root.join("packages").join(name);
        std::fs::create_dir_all(pkg.join("src")).unwrap();
        std::fs::write(pkg.join(marker), "export default {};\n").unwrap();
        std::fs::write(pkg.join("src/a.test.ts"), "test('a', () => {});\n").unwrap();
    }
    let mut app = App::new(root.clone()).unwrap();
    app.sidebar_view = SidebarView::Testing;
    let worked_out_here = TEST_ROOTS_WORKED_OUT_HERE.with(|n| n.get());

    // First tick schedules off-thread resolution and stays bound until it lands.
    app.drain_git_responses();
    assert!(app.test_root_pending.is_some());
    assert_eq!(app.active_test_root, root);

    settle_test_root(&mut app);
    let math = root.join("packages/math");
    assert_eq!(app.active_test_root, math);
    assert_eq!(app.test_worker.root(), math);
    assert!(app.test_worker.discover_queued());
    assert_eq!(
        TEST_ROOTS_WORKED_OUT_HERE.with(|n| n.get()),
        worked_out_here,
        "landing with Testing shown must not work the folder out again on the UI thread"
    );
    assert!(app.testing_runner_available(), "{}", app.status);

    // Focusing another package's file follows it.
    app.editor
        .open_pinned(&root.join("packages/web/src/a.test.ts"))
        .unwrap();
    settle_test_root(&mut app);
    assert_eq!(app.active_test_root, root.join("packages/web"));
    assert_eq!(app.test_worker.root(), root.join("packages/web"));

    // No runner anywhere keeps root and reports NO_RUNNER_STATUS; adding a
    // runner marker under the open file is picked up on refresh.
    let tmp2 = tempfile::tempdir().unwrap();
    let root2 = tmp2.path().canonicalize().unwrap();
    std::fs::write(
        root2.join("package.json"),
        r#"{"name":"vmono","private":true,"workspaces":["packages/*"]}"#,
    )
    .unwrap();
    std::fs::create_dir_all(root2.join("packages/docs")).unwrap();
    std::fs::write(
        root2.join("packages/docs/package.json"),
        r#"{"name":"docs"}"#,
    )
    .unwrap();
    let pkg = root2.join("packages/math");
    std::fs::create_dir_all(pkg.join("src")).unwrap();
    std::fs::write(pkg.join("src/a.test.ts"), "test('a', () => {});\n").unwrap();
    let mut app = App::new(root2.clone()).unwrap();
    app.editor.open_pinned(&pkg.join("src/a.test.ts")).unwrap();
    settle_test_root(&mut app);
    assert_eq!(app.active_test_root, root2);
    assert!(!app.testing_runner_available());
    assert_eq!(app.status, crate::testing::NO_RUNNER_STATUS);

    std::fs::write(pkg.join("vitest.config.ts"), "export default {};\n").unwrap();
    app.drain_git_responses();
    assert!(app.testing_runner_available(), "{}", app.status);
    assert_eq!(app.active_test_root, pkg);
    assert_eq!(app.test_worker.root(), pkg);
}

/// A monorepo whose `math` package runs vitest and `web` package runs
/// jest, each with one test file, the app bound to `math` with its follow
/// settled, then `web`'s test file focused and one tick run, so the follow
/// for it is still being worked out. Returns the app, the `web` package
/// and the tempdir that holds them.
fn focused_web_while_bound_to_math() -> (App, PathBuf, tempfile::TempDir) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    std::fs::write(
        root.join("package.json"),
        r#"{"name":"vmono","private":true,"workspaces":["packages/*"]}"#,
    )
    .unwrap();
    for (name, marker) in [("math", "vitest.config.ts"), ("web", "jest.config.js")] {
        let pkg = root.join("packages").join(name);
        std::fs::create_dir_all(pkg.join("src")).unwrap();
        std::fs::write(pkg.join(marker), "export default {};\n").unwrap();
        std::fs::write(pkg.join("src/a.test.ts"), "test('a', () => {});\n").unwrap();
    }
    let mut app = App::new(root.clone()).unwrap();
    settle_test_root(&mut app);
    assert_eq!(app.active_test_root, root.join("packages/math"));
    let web = root.join("packages/web");
    app.editor.open_pinned(&web.join("src/a.test.ts")).unwrap();
    app.drain_git_responses();
    assert_eq!(app.active_test_root, root.join("packages/math"));
    (app, web, tmp)
}

/// #1973: while an off-thread package follow is still pending, requesting a
/// run settles onto the newly focused package, `Rerun Last Run` clears and
/// refuses to run the old package's test, and clicking a stale Testing row
/// refuses to run it in the new package.
#[test]
fn testing_actions_while_follow_pending_settle_before_running() {
    use crate::testing::model::{TestCase, TestStatus};
    use crate::widgets::testing::RowHit;
    use crossterm::event::{MouseButton, MouseEventKind};

    // 1. Run check settles onto the newly focused package.
    let (mut app, web, _tmp) = focused_web_while_bound_to_math();
    assert!(app.testing_runner_available(), "{}", app.status);
    assert_eq!(app.active_test_root, web);
    assert_eq!(app.test_worker.root(), web);

    // 2. Rerun Last Run settles first and forgets the old package's last run.
    let (mut app, web, _tmp) = focused_web_while_bound_to_math();
    app.last_test_run = Some(LastTestRun::One(String::from("adds")));
    app.rerun_last_test_run();
    assert_eq!(app.active_test_root, web);
    assert_eq!(app.last_test_run, None, "{}", app.status);
    assert_eq!(app.status, "Rerun Last Run: no test has run yet");

    // 3. Clicking a stale row from the previous package settles and runs nothing.
    let (mut app, web, _tmp) = focused_web_while_bound_to_math();
    app.testing.apply_case(TestCase {
        name: String::from("adds"),
        status: TestStatus::Passed,
    });
    app.sidebar_view = SidebarView::Testing;
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let area = app.testing.last_area;
    let (x, y) = (area.y..area.y + area.height)
        .flat_map(|y| (area.x..area.x + area.width).map(move |x| (x, y)))
        .find(|&(x, y)| app.testing.hit_at(x, y) == Some(RowHit::RunCase("adds".into())))
        .expect("the row's run glyph");
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: x,
        row: y,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(app.active_test_root, web);
    assert_eq!(
        app.status,
        "Testing moved to the focused file's folder; that test was not run"
    );
    assert_eq!(app.last_test_run, None);
}

/// A cargo workspace whose Testing tree holds `cases`, each with its status.
fn testing_app(cases: &[(&str, crate::testing::model::TestStatus)]) -> (tempfile::TempDir, App) {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("Cargo.toml"),
        "[package]\nname = \"t\"\nversion = \"0.0.0\"\n",
    )
    .unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    for (name, status) in cases {
        app.testing.apply_case(crate::testing::model::TestCase {
            name: (*name).into(),
            status: *status,
        });
    }
    (tmp, app)
}

/// #1535: palette exposes the four everyday Testing commands; Rerun Failed
/// targets only failed cases (refusing when none failed); Rerun Last repeats
/// the previous suite (refusing before any run); suite and file runs anchor to
/// their module without sweeping prefix-sharing siblings and refuse crate roots.
#[test]
fn testing_run_suite_file_rerun_failed_and_rerun_last_commands() {
    use crate::testing::model::{TestCase, TestStatus};
    use crate::widgets::command_palette::Command;

    let titles: Vec<&str> = crate::widgets::command_palette::ALL_COMMANDS
        .iter()
        .map(|c| c.title())
        .collect();
    for t in [
        "Testing: Run All Tests",
        "Testing: Run Tests in Current File",
        "Testing: Rerun Failed Tests",
        "Testing: Rerun Last Run",
    ] {
        assert!(titles.contains(&t), "{t} missing");
    }

    // Rerun Last before any run, and Rerun Failed with nothing failed.
    let (_tmp, mut app) = testing_app(&[("parse::a", TestStatus::Passed)]);
    app.run_command(Command::TestingRerunLast);
    assert_eq!(app.status, "Rerun Last Run: no test has run yet");
    assert!(!app.testing.is_busy());
    app.run_command(Command::TestingRerunFailed);
    assert_eq!(app.status, "Rerun Failed Tests: no test has failed");
    assert!(!app.testing.is_busy());
    assert_eq!(app.testing.status_of("parse::a"), Some(TestStatus::Passed));
    assert_eq!(app.last_test_run, None);

    // Rerun Failed runs only the failed cases in tree order.
    let (_tmp, mut app) = testing_app(&[
        ("parse::a", TestStatus::Failed),
        ("parse::b", TestStatus::Passed),
        ("lex::c", TestStatus::Failed),
    ]);
    app.run_command(Command::TestingRerunFailed);
    assert_eq!(app.testing.status_of("parse::a"), Some(TestStatus::Running));
    assert_eq!(app.testing.status_of("lex::c"), Some(TestStatus::Running));
    assert_eq!(app.testing.status_of("parse::b"), Some(TestStatus::Passed));
    assert_eq!(app.status, "Running 2 tests");
    assert_eq!(
        app.last_test_run,
        Some(LastTestRun::Many(vec!["lex::c".into(), "parse::a".into()]))
    );

    // Suite run anchors on `parse::`, Rerun Last repeats that suite, and Run File
    // targets the open module while refusing crate roots.
    let (tmp, mut app) = testing_app(&[
        ("parse::a", TestStatus::NotRun),
        ("parse_utils::b", TestStatus::NotRun),
        ("lex::b", TestStatus::NotRun),
    ]);
    app.run_suite(String::from("parse"));
    assert_eq!(app.testing.status_of("parse::a"), Some(TestStatus::Running));
    assert_eq!(
        app.testing.status_of("parse_utils::b"),
        Some(TestStatus::NotRun),
        "a prefix-sharing sibling suite must stay untouched"
    );
    app.testing.apply_case(TestCase {
        name: "parse::a".into(),
        status: TestStatus::Passed,
    });
    app.testing.on_finished(Some(true));

    app.run_command(Command::TestingRerunLast);
    assert_eq!(app.testing.status_of("parse::a"), Some(TestStatus::Running));
    assert_eq!(app.testing.status_of("lex::b"), Some(TestStatus::NotRun));
    app.testing.on_finished(Some(true));

    app.testing.apply_case(TestCase {
        name: "parse::a".into(),
        status: TestStatus::NotRun,
    });
    let parse_rs = tmp.path().join("src/parse.rs");
    std::fs::create_dir_all(parse_rs.parent().unwrap()).unwrap();
    std::fs::write(&parse_rs, "#[test]\nfn a() {}\n").unwrap();
    app.open_file_at_launch(&parse_rs);
    app.run_command(Command::TestingRunFile);
    assert_eq!(app.status, "Running tests in parse");
    assert_eq!(app.testing.status_of("parse::a"), Some(TestStatus::Running));
    assert_eq!(
        app.testing.status_of("parse_utils::b"),
        Some(TestStatus::NotRun)
    );
    app.testing.on_finished(Some(true));

    let main_rs = tmp.path().join("src/main.rs");
    std::fs::write(&main_rs, "fn main() {}\n").unwrap();
    app.open_file_at_launch(&main_rs);
    app.run_command(Command::TestingRunFile);
    assert_eq!(
        app.status,
        "Run Tests in Current File: the runner cannot pick out this file's tests; use Run All Tests"
    );
    assert!(!app.testing.is_busy());
}

/// #1534, #1535: cancelling when idle says so; while a run is busy, palette
/// commands and direct run methods refuse with clear messages without starting
/// a second run, and `s` in Testing cancels it.
#[test]
fn testing_busy_guards_and_cancel_test_run() {
    use crate::testing::model::TestStatus;
    use crate::widgets::command_palette::Command;
    let (_tmp, mut app) = testing_app(&[
        ("parse::a", TestStatus::Failed),
        ("lex::b", TestStatus::NotRun),
    ]);

    app.cancel_test_run();
    assert_eq!(app.status, "No test run in progress");

    app.run_suite(String::from("parse"));
    assert!(app.testing.is_busy());
    for cmd in [
        Command::TestingRunAll,
        Command::TestingRunFile,
        Command::TestingRerunFailed,
        Command::TestingRerunLast,
    ] {
        app.status.clear();
        app.run_command(cmd);
        assert_eq!(app.status, "Tests are already running", "{cmd:?}");
    }
    assert_eq!(app.testing.status_of("lex::b"), Some(TestStatus::NotRun));
    assert_eq!(app.last_test_run, Some(LastTestRun::Suite("parse".into())));

    app.status.clear();
    app.run_all_tests();
    assert_eq!(app.status, TEST_RUN_IN_PROGRESS);
    app.status.clear();
    app.run_test(String::from("m::a"));
    assert_eq!(app.status, TEST_RUN_IN_PROGRESS);

    app.handle_testing_key(key(KeyCode::Char('s'), KeyModifiers::NONE));
    assert_eq!(app.status, "Cancelling test run");
}

/// #1535: `file_test_suite` maps file paths to runner-specific suite names
/// across single crates, multi-crate Cargo workspaces, Pytest, Go, Jest/Vitest,
/// and files outside the workspace.
#[test]
fn file_test_suite_maps_paths_across_runners_and_workspace_members() {
    use crate::testing::worker::Runner;
    let root = Path::new("/w");
    let at = |r, p: &str| super::file_test_suite(r, root, &root.join(p));
    assert_eq!(at(Runner::Cargo, "src/parse.rs").as_deref(), Some("parse"));
    assert_eq!(at(Runner::Cargo, "src/a/b.rs").as_deref(), Some("a::b"));
    assert_eq!(at(Runner::Cargo, "src/a/b/mod.rs").as_deref(), Some("a::b"));
    assert_eq!(at(Runner::Cargo, "src/main.rs"), None);
    assert_eq!(at(Runner::Cargo, "src/lib.rs"), None);
    assert_eq!(at(Runner::Cargo, "src/bin/tool.rs"), None);
    assert_eq!(at(Runner::Cargo, "tests/it.rs"), None);
    assert_eq!(at(Runner::Cargo, "README.md"), None);
    assert_eq!(
        at(Runner::Pytest, "tests/test_x.py").as_deref(),
        Some("tests/test_x.py")
    );
    assert_eq!(
        at(Runner::Go, "pkg/a/a_test.go").as_deref(),
        Some("./pkg/a")
    );
    assert_eq!(at(Runner::Go, "a_test.go").as_deref(), Some("."));
    assert_eq!(at(Runner::Jest, "src/a.test.ts"), None);
    assert_eq!(at(Runner::Vitest, "src/a.test.ts"), None);
    assert_eq!(at(Runner::Dotnet, "Tests/CalcTests.cs"), None);
    assert_eq!(
        super::file_test_suite(Runner::Pytest, root, Path::new("/elsewhere/t.py")),
        None,
        "a file outside the workspace"
    );

    // Cargo workspace member resolves modules relative to its own package.
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path();
    let member = ws.join("crates/foo");
    std::fs::create_dir_all(member.join("src/a")).unwrap();
    std::fs::write(member.join("Cargo.toml"), "[package]\nname = \"foo\"\n").unwrap();
    let ws_at = |p: &str| super::file_test_suite(Runner::Cargo, ws, &ws.join(p));
    assert_eq!(ws_at("crates/foo/src/parser.rs").as_deref(), Some("parser"));
    assert_eq!(ws_at("crates/foo/src/a/b.rs").as_deref(), Some("a::b"));
    assert_eq!(ws_at("crates/foo/src/lib.rs"), None);
    assert_eq!(ws_at("crates/bar/src/x.rs"), None);
}

/// #1408: in a polyglot (maturin) crate, `test_runner_for_file` picks Pytest
/// for `.py` and Cargo for `.rs`, while a single-runner folder keeps its runner
/// regardless of the focused file's extension.
#[test]
fn test_runner_for_file_picks_language_in_polyglot_and_falls_back_in_single_runner() {
    use crate::testing::worker::Runner;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("tests")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"fastmath\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    std::fs::write(
        root.join("pyproject.toml"),
        "[project]\nname = \"fastmath\"\n",
    )
    .unwrap();
    std::fs::write(root.join("src/lib.rs"), "#[test]\nfn adds() {}\n").unwrap();
    std::fs::write(
        root.join("tests/test_api.py"),
        "def test_python_side():\n    assert 1 + 2 == 3\n",
    )
    .unwrap();
    let mut app = App::new(root.clone()).unwrap();
    app.editor
        .open_pinned(&root.join("tests/test_api.py"))
        .unwrap();
    assert_eq!(
        app.test_runner_for_file(&root, app.editor.path.as_deref()),
        Some(Runner::Pytest)
    );
    app.editor.open_pinned(&root.join("src/lib.rs")).unwrap();
    assert_eq!(
        app.test_runner_for_file(&root, app.editor.path.as_deref()),
        Some(Runner::Cargo)
    );

    // One-language folder keeps its runner for any focused file.
    let tmp2 = tempfile::tempdir().unwrap();
    let root2 = tmp2.path().canonicalize().unwrap();
    std::fs::write(root2.join("pyproject.toml"), "[project]\nname = \"p\"\n").unwrap();
    std::fs::write(root2.join("notes.rs"), "fn main() {}\n").unwrap();
    let mut app = App::new(root2.clone()).unwrap();
    app.editor.open_pinned(&root2.join("notes.rs")).unwrap();
    assert_eq!(
        app.test_runner_for_file(&root2, app.editor.path.as_deref()),
        Some(Runner::Pytest)
    );
}

/// Clicking a test's name greps the workspace for its `fn`; that walk runs
/// on a background thread and the editor jump lands via the drain, so a big
/// workspace can't freeze the render loop. Covers hit and miss.
#[test]
fn a_test_name_click_jumps_to_source_via_the_background_locator() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("Cargo.toml"),
        "[package]\nname = \"t\"\nversion = \"0.0.0\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(tmp.path().join("src")).unwrap();
    let lib = tmp.path().join("src/lib.rs");
    std::fs::write(
        &lib,
        "#[cfg(test)]\nmod tests {\n    #[test]\n    fn target_case() { assert!(true); }\n}\n",
    )
    .unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    app.jump_to_test_source(String::from("tests::target_case"));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        app.sync_explorer_panels();
        if app.editor.path.as_deref() == Some(lib.as_path()) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the locator result never arrived; editor at {:?}",
            app.editor.path
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(app.editor.cursor_row, 3, "caret lands on `fn target_case`");

    app.jump_to_test_source(String::from("nope::missing"));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        app.sync_explorer_panels();
        if app
            .status
            .contains("No source found for test nope::missing")
        {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the miss status never arrived, status {:?}",
            app.status
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// #373: the site must be found in AUTHENTIC runner output, summary and
/// all. libtest reprints every failing test's name in a trailing
/// `failures:` block, so a scan anchored on "the last line mentioning the
/// name" lands after every stdout block and finds nothing — the feature
/// silently does nothing for the ecosystem it was written for. This is
/// the regression test for that.
#[test]
fn the_failure_site_survives_a_whole_cargo_test_run() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join("src")).unwrap();
    std::fs::write(tmp.path().join("src/lib.rs"), "a\nb\nc\n").unwrap();
    std::fs::write(tmp.path().join("src/other.rs"), "x\ny\nz\n").unwrap();
    let app = App::new(tmp.path().to_path_buf()).unwrap();

    crate::output::clear(crate::output::CHANNEL_TESTS);
    for line in [
        "   Compiling demo v0.1.0",
        "    Finished test profile [unoptimized + debuginfo]",
        "     Running unittests src/lib.rs",
        "",
        "running 2 tests",
        "test tests::adds_two ... FAILED",
        "test tests::adds ... FAILED",
        "",
        "failures:",
        "",
        "---- tests::adds_two stdout ----",
        "thread 'tests::adds_two' panicked at src/other.rs:2:5:",
        "assertion `left == right` failed",
        "",
        "---- tests::adds stdout ----",
        "thread 'tests::adds' panicked at src/lib.rs:3:5:",
        "assertion failed: false",
        "note: run with `RUST_BACKTRACE=1` to display a backtrace",
        "",
        "failures:",
        "    tests::adds",
        "    tests::adds_two",
        "",
        "test result: FAILED. 0 passed; 2 failed; 0 ignored; 0 measured",
    ] {
        crate::output::push(
            crate::output::CHANNEL_TESTS,
            crate::output::OutputLevel::Info,
            line,
        );
    }

    // The trailing summary must not swallow the block, and each test must
    // get ITS OWN assertion — not the other's.
    let adds = app
        .failure_site_of("tests::adds")
        .expect("the site survives the summary that follows every block");
    assert_eq!(
        (adds.file.to_string_lossy().into_owned(), adds.line),
        (String::from("src/lib.rs"), 3)
    );
    let two = app
        .failure_site_of("tests::adds_two")
        .expect("and so does the other test's");
    assert_eq!(
        (two.file.to_string_lossy().into_owned(), two.line),
        (String::from("src/other.rs"), 2),
        "a name that is a PREFIX of another must not borrow its block"
    );

    // And a test that did not fail has no block at all.
    assert!(app.failure_site_of("tests::passes").is_none());
}

/// A test-built App never reads the developer's own settings layers: a
/// preference in the real `config.json` (say, the TIMELINE hidden) must not
/// steer app tests. Workspace layers under the test root still load.
#[test]
fn a_test_built_app_reads_no_user_settings_layer() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let user_dir = crate::paths::real_config_dir();
    // At startup and again on a live settings reload.
    for when in ["startup", "reload"] {
        if when == "reload" {
            app.remerge_settings();
        }
        let leaked: Vec<_> = app
            .settings_chain
            .iter()
            .filter(|p| p.starts_with(&user_dir))
            .collect();
        assert!(
            leaked.is_empty(),
            "{when}: user layers read under test: {leaked:?}"
        );
        assert!(
            app.settings_chain
                .contains(&crate::config_layers::workspace_config_path(tmp.path())),
            "{when}: the workspace layer must still load: {:?}",
            app.settings_chain
        );
        assert!(
            app.settings_provenance.values().all(|k| !matches!(
                k,
                crate::config_layers::LayerKind::User | crate::config_layers::LayerKind::UserLocal
            )),
            "{when}: a setting came from a user layer: {:?}",
            app.settings_provenance
        );
    }
}

/// #263: coverage reports mark the gutter lane and status readout, dim on
/// external file reload or buffer edit, offer tool install when missing, clear
/// on `CoverageClear`, and open the report tab (or say when no coverage exists).
#[test]
fn coverage_marks_gutter_dims_on_edit_or_reload_opens_report_and_clears() {
    use crate::testing::coverage::{Coverage, LineCov};
    use crate::widgets::command_palette::Command;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let file = root.join("f.rs");
    std::fs::write(&file, "fn a() {}\nfn b() {}\n").unwrap();
    let mut app = App::new(root.clone()).unwrap();
    app.editor.open_pinned(&file).unwrap();

    // Showing the report before any coverage exists explains how to get one.
    app.run_command(Command::TestingShowCoverageReport);
    assert!(app.status.contains("No coverage yet"), "{}", app.status);

    // Delivering LCOV marks covered/uncovered gutter bars and 50% status readout.
    let lcov = "SF:f.rs\nDA:1,3\nDA:2,0\nend_of_record\n";
    app.testing
        .on_coverage(Ok(Coverage::from_lcov(lcov, &root)));
    assert!(app.sync_coverage());
    let lens = app
        .editor
        .coverage
        .clone()
        .expect("the open file is covered");
    assert_eq!(lens.lines.get(&0), Some(&LineCov::Covered));
    assert_eq!(lens.lines.get(&1), Some(&LineCov::Uncovered));
    assert!(!lens.stale);

    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 30)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let bar_x = app.editor.last_inner.x + app.editor.last_gutter_width;
    let y = app.editor.last_inner.y;
    let buf = term.backend().buffer();
    assert_eq!(buf[(bar_x, y)].symbol(), "\u{258c}");
    assert_ne!(
        buf[(bar_x, y)].fg,
        buf[(bar_x, y + 1)].fg,
        "covered and uncovered differ"
    );
    let status_row: String = (0..120).map(|x| buf[(x, 29)].symbol()).collect();
    assert!(status_row.contains("50% covered"), "{status_row}");

    // An external rewrite of the clean file dims its marks.
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(&file, "fn b() {}\n\nfn a() {}\n").unwrap();
    assert!(app.reload_open_file_after_external_change());
    app.sync_coverage();
    assert!(
        app.editor.coverage.as_ref().unwrap().stale,
        "the reloaded file's marks are stale"
    );

    // Fresh coverage dims on an in-buffer edit, missing tool offers install, Clear removes all.
    app.testing
        .on_coverage(Ok(Coverage::from_lcov(lcov, &root)));
    assert!(app.sync_coverage());
    assert!(!app.editor.coverage.as_ref().unwrap().stale);
    app.editor.insert_char('x');
    app.sync_coverage();
    assert!(
        app.editor.coverage.as_ref().unwrap().stale,
        "an edit dims the marks"
    );

    app.testing
        .on_coverage(Err(crate::testing::worker::CoverageError::Missing {
            tool: "cargo-llvm-cov",
            install: String::from("cargo install cargo-llvm-cov"),
        }));
    app.sync_coverage();
    assert!(app.status.contains("cargo-llvm-cov"), "{}", app.status);
    assert_eq!(
        app.coverage_install,
        Some((
            "cargo-llvm-cov",
            String::from("cargo install cargo-llvm-cov")
        ))
    );

    app.run_command(Command::CoverageClear);
    assert!(app.editor.coverage.is_none() && app.testing.coverage.is_none());

    // Show Coverage Report opens the last run as a tab, least covered file first.
    let active_root = app.active_test_root.clone();
    app.testing.coverage = Some(Coverage::from_lcov(
        "SF:a.rs\nDA:1,1\nDA:2,0\nend_of_record\n",
        &active_root,
    ));
    app.run_command(Command::TestingShowCoverageReport);
    assert_eq!(
        app.editor.path.as_deref(),
        Some(Path::new("Coverage Report"))
    );
    assert_eq!(app.editor.lines[0], "Coverage: 50.0% of 2 lines");
    assert!(
        app.editor.lines[2].ends_with(" a.rs"),
        "{:?}",
        app.editor.lines
    );
}

/// #973: `Testing: Install Coverage Tool` tracks its terminal pane's command
/// completion so the status bar settles to finished or failed instead of
/// staying stuck on `"Installing: ..."`.
#[test]
fn coverage_install_tracks_pane_exit_and_replaces_installing_status() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.testing
        .on_coverage(Err(crate::testing::worker::CoverageError::Missing {
            tool: "demo-cov",
            install: String::from("echo install-check"),
        }));
    app.sync_coverage();
    app.install_coverage_tool();
    assert_eq!(app.status, "Installing: echo install-check");
    let pane_idx = app.active_terminal;
    assert_eq!(app.terminals[pane_idx].label(), "coverage install");

    // Non-zero exit replaces "Installing: ..." with a failure status.
    app.terminals[pane_idx].finish_command_for_test(Some(1), std::time::Duration::from_millis(500));
    app.drain_terminal_bells();
    assert!(
        app.status.contains("demo-cov install failed (exit 1"),
        "expected failure status, got: {}",
        app.status
    );

    // Zero exit replaces "Installing: ..." with a finished status.
    app.install_coverage_tool();
    let pane_idx2 = app.active_terminal;
    app.terminals[pane_idx2]
        .finish_command_for_test(Some(0), std::time::Duration::from_millis(200));
    app.drain_terminal_bells();
    assert!(
        app.status.contains("demo-cov install finished (exit 0"),
        "expected finished status, got: {}",
        app.status
    );

    let other = tempfile::tempdir().unwrap();
    app.reset_testing_to(other.path().to_path_buf());
    app.install_coverage_tool();
    assert_eq!(app.status, "No coverage tool is missing");
}

/// #973: retrying `Testing: Install Coverage Tool` recomputes the offer
/// against the current environment so a `.venv` created during a failed first
/// attempt is reused instead of failing at `mkdir .venv`, while an unrelated
/// `.venv` directory without a Python binary is still never overwritten.
#[cfg(unix)]
#[test]
fn coverage_install_regenerates_command_on_retry_after_venv_creation() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let mut app = App::new(root.to_path_buf()).unwrap();
    app.testing
        .on_coverage(Err(crate::testing::worker::CoverageError::Missing {
            tool: "pytest-cov",
            install: String::from(
                "mkdir .venv && uv venv .venv && uv pip install --python .venv/bin/python pytest pytest-cov",
            ),
        }));
    app.sync_coverage();

    // No venv yet: keeps the `mkdir .venv` guard.
    let (_, first) = app.resolve_coverage_install().unwrap();
    assert!(first.starts_with("mkdir .venv && "), "{first}");

    // Unrelated `.venv` folder with no interpreter: still keeps `mkdir .venv`.
    std::fs::create_dir(root.join(".venv")).unwrap();
    let (_, unrelated) = app.resolve_coverage_install().unwrap();
    assert!(unrelated.starts_with("mkdir .venv && "), "{unrelated}");

    // Once the first attempt has created `.venv/bin/python`, retrying targets
    // that environment directly without `mkdir .venv`.
    let bin = root.join(".venv/bin");
    std::fs::create_dir_all(&bin).unwrap();
    let python = bin.join("python");
    std::fs::write(&python, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&python, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(root.join(".venv/pyvenv.cfg"), "home = /usr/bin\n").unwrap();
    std::fs::write(bin.join("pip"), "").unwrap();

    let (_, retry) = app.resolve_coverage_install().unwrap();
    assert!(
        !retry.contains("mkdir .venv"),
        "retry must not re-run mkdir .venv: {retry}"
    );
    assert!(
        retry.contains(".venv/bin/python") && retry.contains("pytest pytest-cov"),
        "retry must install pytest and pytest-cov into .venv: {retry}"
    );

    // Another environment picked since the offer may be shared with other
    // projects, so the changed command is shown before it can run (#1373).
    let shared = tempfile::tempdir().unwrap();
    std::fs::create_dir(shared.path().join("bin")).unwrap();
    std::fs::copy(&python, shared.path().join("bin/python")).unwrap();
    std::fs::write(shared.path().join("pyvenv.cfg"), "home = /usr/bin\n").unwrap();
    let picked = shared.path().join("bin/python");
    crate::python_env::set_workspace_explicit(root, Some(picked.clone()));
    let panes = app.terminals.len();
    app.install_coverage_tool();
    assert!(
        app.status.contains("Install again to run: "),
        "{}",
        app.status
    );
    assert!(app.status.contains(&picked.display().to_string()));
    assert_eq!(app.terminals.len(), panes);
    app.install_coverage_tool();
    assert!(app.status.starts_with("Installing: "), "{}", app.status);

    // Back on the project, the install edits its dependencies instead.
    std::fs::write(root.join("uv.lock"), "").unwrap();
    crate::python_env::clear_workspace(root);
    let panes = app.terminals.len();
    app.install_coverage_tool();
    assert!(
        app.status.contains("Install again to run: "),
        "{}",
        app.status
    );
    assert!(
        app.status.ends_with(" add --dev pytest-cov"),
        "{}",
        app.status
    );
    assert_eq!(app.terminals.len(), panes);
    app.install_coverage_tool();
    assert!(app.status.starts_with("Installing: "), "{}", app.status);
}

/// Acceptance for #263 against real pytest-cov: "Run All Tests with
/// Coverage" on a pytest project marks the tested file's lines, uncovered
/// branch-free lines red, and reports a percentage. Set
/// `CROFT_TEST_PYTEST_COV_PYTHON` to a venv python with pytest and
/// pytest-cov; the test links that venv in as the project's `.venv`.
#[test]
#[ignore = "needs pytest and pytest-cov; set CROFT_TEST_PYTEST_COV_PYTHON"]
fn a_real_pytest_cov_run_marks_the_covered_file() {
    use crate::testing::coverage::LineCov;
    let python = std::path::PathBuf::from(std::env::var("CROFT_TEST_PYTEST_COV_PYTHON").unwrap());
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    std::os::unix::fs::symlink(
        python.parent().and_then(Path::parent).unwrap(),
        root.join(".venv"),
    )
    .unwrap();
    std::fs::write(
        root.join("pyproject.toml"),
        "[project]\nname = \"t\"\nversion = \"0\"\n",
    )
    .unwrap();
    std::fs::write(
        root.join("calc.py"),
        "def add(a, b):\n    return a + b\n\n\ndef unused():\n    return 0\n",
    )
    .unwrap();
    std::fs::write(
        root.join("test_calc.py"),
        "from calc import add\n\n\ndef test_add():\n    assert add(1, 2) == 3\n",
    )
    .unwrap();
    let mut app = App::new(root.clone()).unwrap();
    app.editor.open(&root.join("calc.py")).unwrap();
    app.run_all_tests_with_coverage();
    let end = std::time::Instant::now() + std::time::Duration::from_secs(120);
    while app.editor.coverage.is_none() {
        assert!(std::time::Instant::now() < end, "status: {}", app.status);
        let _ = app.test_worker.drain(&mut app.testing);
        app.sync_coverage();
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let lens = app.editor.coverage.clone().unwrap();
    assert_eq!(
        lens.lines.get(&1),
        Some(&LineCov::Covered),
        "`return a + b` ran"
    );
    assert_eq!(
        lens.lines.get(&5),
        Some(&LineCov::Uncovered),
        "`return 0` never ran"
    );
    assert!(
        lens.percent.is_some_and(|p| p > 0.0 && p < 100.0),
        "{:?}",
        lens.percent
    );
}

/// #263: the Testing tree's coverage glyphs run their row with coverage,
/// marking just that scope as running, as a plain run of it would.
#[test]
fn a_rows_coverage_glyph_runs_that_scope_with_coverage() {
    use crate::testing::model::{TestCase, TestStatus};
    use crate::widgets::testing::RowHit;
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("Cargo.toml"),
        "[package]\nname = \"t\"\nversion = \"0.0.0\"\n",
    )
    .unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    for n in ["parse::a", "parse::b", "other::c"] {
        app.testing.apply_case(TestCase {
            name: n.into(),
            status: TestStatus::Passed,
        });
    }
    app.set_sidebar_view(SidebarView::Testing);
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let area = app.testing.last_area;
    let x = area.x + area.width - 5;
    let click = |app: &mut App, want: RowHit| {
        let y = (area.y..area.y + area.height)
            .find(|&y| app.testing.hit_at(x, y) == Some(want.clone()))
            .unwrap_or_else(|| panic!("no {want:?} glyph"));
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        });
    };

    click(&mut app, RowHit::CoverSuite("parse".into()));
    assert_eq!(app.status, "Running suite parse with coverage");
    assert_eq!(app.testing.status_of("parse::a"), Some(TestStatus::Running));
    assert_eq!(app.testing.status_of("parse::b"), Some(TestStatus::Running));
    assert_eq!(app.testing.status_of("other::c"), Some(TestStatus::Passed));
    app.testing.on_finished(Some(true));

    click(&mut app, RowHit::CoverCase("other::c".into()));
    assert_eq!(app.status, "Running test other::c with coverage");
    assert_eq!(app.testing.status_of("other::c"), Some(TestStatus::Running));
    app.testing.on_finished(Some(true));

    // The header's glyph runs everything with coverage.
    let all = app.testing.last_cover_all;
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: all.x,
        row: all.y,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(app.status, "Running tests with coverage");
}

/// #263: watch mode toggles via the row eye glyph, reruns after debounce on
/// source saves without moving the sidebar, reports newly red tests, and
/// ignores saves to gitignored files.
#[test]
fn watch_mode_reruns_on_save_ignores_gitignored_and_reports_red() {
    use crate::testing::model::{TestCase, TestStatus};
    use crate::testing::watch::WatchScope;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    git_init(&root);
    std::fs::write(root.join(".gitignore"), "*.log\nout/\n").unwrap();
    std::fs::create_dir_all(root.join("out")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"t\"\nversion = \"0.0.0\"\n",
    )
    .unwrap();
    let src = root.join("lib.rs");
    std::fs::write(&src, "fn a() {}\n").unwrap();
    let mut app = App::new(root.clone()).unwrap();
    for n in ["parse::a", "parse::b"] {
        app.testing.apply_case(TestCase {
            name: n.into(),
            status: TestStatus::Passed,
        });
    }
    app.set_sidebar_view(SidebarView::Testing);
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    term.draw(|f| app.render(f)).unwrap();

    // Find parse::a's eye where it is drawn, and click it.
    let area = app.testing.last_area;
    let x = area.x + area.width - 3;
    let y = (area.y..area.y + area.height)
        .find(|&y| {
            app.testing.hit_at(x, y)
                == Some(crate::widgets::testing::RowHit::ToggleWatch(
                    WatchScope::Test("parse::a".into()),
                ))
        })
        .expect("parse::a has an eye");
    assert_eq!(term.backend().buffer()[(x, y)].symbol(), "\u{ea70}");
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: x,
        row: y,
        modifiers: KeyModifiers::NONE,
    });
    assert!(
        app.testing
            .watch
            .is_watching(&WatchScope::Test("parse::a".into()))
    );

    // Gitignored saves do not schedule a watched rerun.
    let later = std::time::Instant::now() + std::time::Duration::from_secs(5);
    for ignored in ["run.log", "out/gen.rs"] {
        app.record_history_snapshot_of(&root.join(ignored), Default::default(), None);
        assert_eq!(
            app.testing.watch.take_due(later, false),
            None,
            "{ignored} is ignored"
        );
    }

    // Saving a real source file reruns parse::a after debounce without moving the sidebar.
    app.set_sidebar_view(SidebarView::Explorer);
    app.editor.open(&src).unwrap();
    app.editor.insert_char('x');
    app.save();
    assert!(!app.tick_test_watch(), "not before the debounce");
    std::thread::sleep(crate::testing::watch::DEBOUNCE + std::time::Duration::from_millis(50));
    assert!(app.tick_test_watch());
    assert_eq!(app.testing.status_of("parse::a"), Some(TestStatus::Running));
    assert_eq!(app.testing.status_of("parse::b"), Some(TestStatus::Passed));
    assert_eq!(app.sidebar_view, SidebarView::Explorer);

    // The rerun ends red: status names the failed test.
    app.testing.apply_case(TestCase {
        name: "parse::a".into(),
        status: TestStatus::Failed,
    });
    app.testing.on_finished(Some(false));
    app.tick_test_watch();
    assert!(
        app.status.contains("Watched tests failed: parse::a"),
        "{}",
        app.status
    );
}

/// #845: after a failed discovery, clicking the output hint or pressing `o`
/// inside the Testing view opens OUTPUT on the Test Runner channel, whereas
/// pressing `o` while the editor has focus still types `'o'` into the buffer.
#[test]
fn failed_discovery_output_hint_and_o_key_routing() {
    use crate::output::{CHANNEL_TESTS, OutputLevel};
    crate::output::push(
        CHANNEL_TESTS,
        OutputLevel::Info,
        "E   ModuleNotFoundError: No module named 'groceries'",
    );
    let other = "app-test-runner-output-other";
    crate::output::push(other, OutputLevel::Info, "unrelated");
    let mut app = editor_app_with_lines(&["ab"]);
    app.set_sidebar_view(SidebarView::Testing);
    app.testing
        .on_busy_started(crate::testing::model::Activity::Discovering);
    app.testing.on_finished(Some(false));
    draw(&mut app, 100, 30);
    let hint = app.testing.last_output_hint;
    assert!(hint.width > 0, "the failed discovery points at its output");
    assert_eq!(app.bottom_panel_tab, BottomPanelTab::Terminal);

    // With Editor focused, `o` types a character and leaves the bottom panel alone.
    app.focus_pane(Pane::Editor);
    app.editor.cursor_col = 2;
    app.handle_key(key(KeyCode::Char('o'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.lines, vec!["abo"]);
    assert_eq!(app.bottom_panel_tab, BottomPanelTab::Terminal);

    // Clicking the hint or pressing `o` in Testing opens OUTPUT > Test Runner.
    left_click(&mut app, hint.x, hint.y);
    assert_eq!(app.bottom_panel_tab, BottomPanelTab::Output);
    assert_eq!(app.output.selected_name().as_deref(), Some(CHANNEL_TESTS));

    app.output.sync();
    assert!(app.output.select_by_name(other));
    app.bottom_panel_tab = BottomPanelTab::Problems;
    app.focus_pane(Pane::Tree);
    app.handle_key(key(KeyCode::Char('o'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.bottom_panel_tab, BottomPanelTab::Output);
    assert_eq!(app.output.selected_name().as_deref(), Some(CHANNEL_TESTS));
}

/// #856, #1639: against a stand-in CodeQL runner, test runs settle their
/// `"Running …"` status to pass/fail/fatal outcomes without clobbering newer
/// statuses, preserve the outcome even after an unsaved-file warning, keep
/// unavailable-coverage reasons intact, and avoid scheduling watched reruns
/// from the pre-run save.
#[cfg(unix)]
#[test]
fn stand_in_test_run_outcomes_unsaved_warning_watch_save_and_coverage_refusal() {
    let mut s = CodeqlStandIn::new();

    // Unavailable coverage run keeps its refusal reason and restores the row.
    s.app
        .run_scope_with_coverage(String::from("test/Find::Find.qlref"), false);
    assert_eq!(
        s.app.status,
        "Running test test/Find::Find.qlref with coverage"
    );
    s.finish();
    assert_eq!(s.app.status, "Coverage is not available for CodeQL tests");
    assert_eq!(
        s.app.testing.status_of("test/Find::Find.qlref"),
        Some(crate::testing::model::TestStatus::NotRun)
    );

    // Pass, failure, fatal runner error, and non-clobbering of newer status.
    s.will(STAND_IN_PASS, 0);
    s.app.run_named_test(String::from("Find.qlref"));
    assert_eq!(s.app.status, "Running test test/Find::Find.qlref");
    s.finish();
    assert!(
        s.app.status.starts_with("Find.qlref passed ("),
        "{}",
        s.app.status
    );

    s.will(
        "[1/1 comp 1s eval 9ms] FAILED(RESULT) @ROOT@/test/Find/Find.qlref\n\
         --- expected\n+++ actual\n+| 1 |\n",
        1,
    );
    s.app.run_named_test(String::from("Find.qlref"));
    s.finish();
    assert!(
        s.app.status.starts_with("Find.qlref failed ("),
        "{}",
        s.app.status
    );

    s.will("A fatal error occurred: no pack here\n", 2);
    s.app.run_named_test(String::from("Find.qlref"));
    s.finish();
    assert_eq!(s.app.status, "Run failed — see OUTPUT › Test Runner");

    s.will(STAND_IN_PASS, 0);
    s.app.run_named_test(String::from("Find.qlref"));
    s.app.status = String::from("Saved Find.ql");
    s.finish();
    assert_eq!(s.app.status, "Saved Find.ql");

    // Unsaved warning prefix still settles to the test outcome when finished.
    let file = PathBuf::from(&s.root).join("test/Find/Find.ql");
    assert!(file.starts_with(&s.app.active_test_root));
    std::fs::write(&file, "old\n").unwrap();
    s.app.editor.open_pinned(&file).unwrap();
    s.app.editor.insert_str("new\n");
    s.app.save_before_debug = false;
    s.app.run_named_test(String::from("Find.qlref"));
    assert_eq!(
        s.app.status,
        "Find.ql has unsaved changes: the test run uses the file on disk - Running test test/Find::Find.qlref"
    );
    s.finish();
    assert!(
        s.app.status.starts_with("Find.qlref passed ("),
        "{}",
        s.app.status
    );

    // Pre-run save under watch mode writes the file without scheduling a watched rerun.
    s.app.save_before_debug = true;
    s.app
        .testing
        .watch
        .toggle(crate::testing::watch::WatchScope::All);
    s.app.run_named_test(String::from("Find.qlref"));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "new\nold\n");
    assert_eq!(s.app.testing.watch.due_at(), None);
    s.finish();
    assert!(!s.app.testing.is_busy());
    assert_eq!(s.app.testing.watch.due_at(), None);
}

/// #263 against real pytest-cov: "Run Test at Cursor with Coverage" runs
/// only the caret's test, so code that only another test reaches stays
/// uncovered. Set `CROFT_TEST_PYTEST_COV_PYTHON` as for the whole-run test.
#[test]
#[ignore = "needs pytest and pytest-cov; set CROFT_TEST_PYTEST_COV_PYTHON"]
fn a_real_scoped_coverage_run_covers_only_the_test_at_the_cursor() {
    use crate::testing::coverage::LineCov;
    let python = std::path::PathBuf::from(std::env::var("CROFT_TEST_PYTEST_COV_PYTHON").unwrap());
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    std::os::unix::fs::symlink(
        python.parent().and_then(Path::parent).unwrap(),
        root.join(".venv"),
    )
    .unwrap();
    std::fs::write(
        root.join("pyproject.toml"),
        "[project]\nname = \"t\"\nversion = \"0\"\n",
    )
    .unwrap();
    std::fs::write(
        root.join("calc.py"),
        "def add(a, b):\n    return a + b\n\n\ndef sub(a, b):\n    return a - b\n",
    )
    .unwrap();
    std::fs::write(
        root.join("test_calc.py"),
        "from calc import add, sub\n\n\ndef test_add():\n    assert add(1, 2) == 3\n\n\ndef test_sub():\n    assert sub(3, 2) == 1\n",
    )
    .unwrap();
    let mut app = App::new(root.clone()).unwrap();
    app.editor.open(&root.join("test_calc.py")).unwrap();
    app.editor.cursor_row = 4; // inside test_add
    app.run_command(crate::widgets::command_palette::Command::RunTestAtCursorWithCoverage);
    assert!(app.status.contains("with coverage"), "{}", app.status);
    let end = std::time::Instant::now() + std::time::Duration::from_secs(120);
    while app.testing.coverage.is_none() {
        assert!(std::time::Instant::now() < end, "status: {}", app.status);
        let _ = app.test_worker.drain(&mut app.testing);
        app.sync_coverage();
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let cov = app.testing.coverage.clone().unwrap();
    let calc = cov
        .files
        .get(&root.join("calc.py"))
        .expect("calc.py measured");
    assert_eq!(calc.line(2), Some(LineCov::Covered), "`return a + b` ran");
    assert_eq!(
        calc.line(6),
        Some(LineCov::Uncovered),
        "only test_sub reaches `return a - b`"
    );
}

/// #263 against a real cargo-llvm-cov: "Run All Tests with Coverage" on a
/// crate marks the lines its test ran green and a function no test calls
/// red, with a percentage between. Needs `cargo llvm-cov` (and the
/// `llvm-tools-preview` component it drives).
#[test]
#[ignore = "needs cargo-llvm-cov"]
fn a_real_cargo_llvm_cov_run_marks_the_covered_file() {
    use crate::testing::coverage::LineCov;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"t\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/lib.rs"),
        // Two literals, not one continued across a line: a continuation
        // line opening with `#[` reads as an attribute to the doc gate's
        // line classifier, which then never sees the closing quote.
        concat!(
            "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n\npub fn unused() -> i32 {\n    0\n}\n\n",
            "#[cfg(test)]\nmod tests {\n    #[test]\n    fn adds() {\n        assert_eq!(super::add(1, 2), 3);\n    }\n}\n",
        ),
    )
    .unwrap();
    let mut app = App::new(root.clone()).unwrap();
    app.editor.open(&root.join("src/lib.rs")).unwrap();
    app.run_all_tests_with_coverage();
    let end = std::time::Instant::now() + std::time::Duration::from_secs(300);
    while app.editor.coverage.is_none() {
        assert!(std::time::Instant::now() < end, "status: {}", app.status);
        let _ = app.test_worker.drain(&mut app.testing);
        app.sync_coverage();
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let lens = app.editor.coverage.clone().unwrap();
    assert_eq!(lens.lines.get(&1), Some(&LineCov::Covered), "`a + b` ran");
    assert_eq!(
        lens.lines.get(&5),
        Some(&LineCov::Uncovered),
        "`unused`'s body never ran: {:?}",
        lens.lines
    );
    assert!(
        lens.percent.is_some_and(|p| p > 0.0 && p < 100.0),
        "{:?}",
        lens.percent
    );
}

/// #2592: a test run whose runner crashed ends and the status line says
/// why; a runner that crashed again soon after says how to start it.
#[test]
fn a_test_run_whose_runner_crashed_says_so() {
    use crate::testing::worker::TestWorker;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    for (crashes, said) in [(1, TEST_RUNNER_CRASHED), (2, TEST_RUNNER_STOPPED)] {
        app.test_worker = TestWorker::crashing(tmp.path().to_path_buf(), crashes);
        app.testing
            .on_busy_started(crate::testing::model::Activity::Running);
        app.test_worker.run_all();
        crate::test_budget::await_spawned(
            std::time::Duration::from_secs(5),
            "the crash to be reported",
            || {
                app.test_worker.drain(&mut app.testing);
                app.say_why_test_runs_ended();
                app.status == said
            },
        );
        assert!(!app.testing.is_busy(), "the run ended");
    }
}

/// #2067: the Testing view wears the chosen theme and shows that it has
/// focus, like every other side-bar view. It used to keep Croft Loch's
/// colours and never light up, whatever the theme and focus.
#[test]
fn testing_view_follows_the_theme_and_shows_focus() {
    use crate::theme::Theme;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    for theme in [Theme::DARK_BLUE, Theme::BLACK] {
        assert_ne!(theme, Theme::LOCH);
        app.apply_theme_visuals(theme);
        // The Search view, focused, is the frame every side-bar view shares.
        app.set_sidebar_view(SidebarView::Search);
        let search = draw_buffer(&mut app, 100, 30);
        app.set_sidebar_view(SidebarView::Testing);
        let testing = draw_buffer(&mut app, 100, 30);
        let area = app.testing.last_area;
        assert!(area.width > 2 && area.height > 2, "Testing drawn: {area:?}");
        let bottom = area.y + area.height - 1;
        let right = area.x + area.width - 1;
        for (x, y) in [
            (area.x, bottom),
            (right, bottom),
            (area.x, area.y + area.height / 2),
        ] {
            let (t, s) = (&testing[(x, y)], &search[(x, y)]);
            assert_eq!(
                (t.symbol(), t.fg, t.bg),
                (s.symbol(), s.fg, s.bg),
                "{theme:?}: the Testing view's frame at ({x}, {y}) matches the Search view's"
            );
        }
        // Without focus too, the frame is the Search view's.
        app.focus_pane(Pane::Editor);
        let testing = draw_buffer(&mut app, 100, 30);
        app.set_sidebar_view(SidebarView::Search);
        app.focus_pane(Pane::Editor);
        let search = draw_buffer(&mut app, 100, 30);
        for (x, y) in [(area.x, area.y), (right, area.y)] {
            let (t, s) = (&testing[(x, y)], &search[(x, y)]);
            assert_eq!(
                (t.symbol(), t.fg, t.bg),
                (s.symbol(), s.fg, s.bg),
                "{theme:?}: unfocused, the Testing view's frame at ({x}, {y}) matches the Search view's"
            );
        }
    }
}

/// #1071: Run Test at Cursor (and gutter play) on a pytest test must build a
/// positional `file.py::[Class::]test_fn` node ID instead of falling back to
/// `pytest -k <name>`, so parametrized functions do not run sibling `*_suffix`
/// tests and duplicate names across files run only the active file's test.
#[test]
fn pytest_run_at_cursor_targets_exact_node_id_for_parametrized_and_shared_names() {
    use crate::testing::model::{TestCase, TestStatus};
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::write(root.join("pyproject.toml"), "[tool.pytest.ini_options]\n").unwrap();
    std::fs::create_dir_all(root.join("tests/unit")).unwrap();
    let pricing = root.join("tests/unit/test_pricing.py");
    let smoke = root.join("tests/test_smoke.py");
    std::fs::write(
        &pricing,
        "\
import pytest

def test_net_default():
    assert True

@pytest.mark.parametrize(\"total,people,expected\", [(10, 2, 5), (9, 3, 3)])
def test_split(total, people, expected):
    assert total // people == expected

def test_split_rounding():
    assert False

class TestNet:
    def test_zero(self):
        assert True
",
    )
    .unwrap();
    std::fs::write(&smoke, "def test_net_default():\n    assert True\n").unwrap();

    let mut app = App::new(root.to_path_buf()).unwrap();
    app.editor.open_pinned(&pricing).unwrap();

    let seed = |app: &mut App| {
        app.testing.reset();
        for name in [
            "tests/unit/test_pricing.py::test_net_default",
            "tests/unit/test_pricing.py::test_split[10-2-5]",
            "tests/unit/test_pricing.py::test_split[9-3-3]",
            "tests/unit/test_pricing.py::test_split_rounding",
            "tests/test_smoke.py::test_net_default",
        ] {
            app.testing.apply_case(TestCase {
                name: name.into(),
                status: TestStatus::NotRun,
            });
        }
        app.testing.on_finished(Some(true));
    };

    // 1. Parametrized function `test_split`: runs its positional node ID,
    // marking only its parametrized leaves Running and leaving
    // `test_split_rounding` untouched.
    seed(&mut app);
    app.editor.cursor_row = 7; // inside `def test_split`
    app.run_test_at_cursor();
    assert_eq!(
        app.last_test_run,
        Some(LastTestRun::Filter(
            String::from("tests/unit/test_pricing.py::test_split"),
            Some(pricing.clone()),
        ))
    );
    assert_eq!(
        app.testing
            .status_of("tests/unit/test_pricing.py::test_split[10-2-5]"),
        Some(TestStatus::Running)
    );
    assert_eq!(
        app.testing
            .status_of("tests/unit/test_pricing.py::test_split[9-3-3]"),
        Some(TestStatus::Running)
    );
    assert_eq!(
        app.testing
            .status_of("tests/unit/test_pricing.py::test_split_rounding"),
        Some(TestStatus::NotRun),
        "sibling test_split_rounding must not be matched by test_split"
    );

    // 2. Duplicate function name across two files: targets only the active
    // file's `test_net_default` via exact run_one, leaving `test_smoke.py` alone.
    seed(&mut app);
    app.editor.cursor_row = 3; // inside `def test_net_default`
    app.run_test_at_cursor();
    assert_eq!(
        app.last_test_run,
        Some(LastTestRun::One(String::from(
            "tests/unit/test_pricing.py::test_net_default"
        )))
    );
    assert_eq!(
        app.testing
            .status_of("tests/unit/test_pricing.py::test_net_default"),
        Some(TestStatus::Running)
    );
    assert_eq!(
        app.testing
            .status_of("tests/test_smoke.py::test_net_default"),
        Some(TestStatus::NotRun),
        "other file's same-named test must not be marked Running"
    );

    // 3. Method inside `class TestNet:` even before discovery populates the
    // tree: builds the full class-qualified positional pytest node ID.
    app.testing.reset();
    app.testing.on_finished(Some(true));
    app.editor.cursor_row = 14; // inside `TestNet::test_zero`
    app.run_test_at_cursor();
    assert_eq!(
        app.last_test_run,
        Some(LastTestRun::Filter(
            String::from("tests/unit/test_pricing.py::TestNet::test_zero"),
            Some(pricing.clone()),
        ))
    );

    // 4. Newly added file whose path shares a suffix with an already-discovered
    // file must run its own relative path, never the older discovered file.
    std::fs::create_dir_all(root.join("other/tests")).unwrap();
    let nested_smoke = root.join("other/tests/test_smoke.py");
    std::fs::write(&nested_smoke, "def test_net_default():\n    assert True\n").unwrap();
    seed(&mut app);
    app.editor.open_pinned(&nested_smoke).unwrap();
    app.editor.cursor_row = 0;
    app.run_test_at_cursor();
    assert_eq!(
        app.last_test_run,
        Some(LastTestRun::Filter(
            String::from("other/tests/test_smoke.py::test_net_default"),
            Some(nested_smoke.clone()),
        )),
        "suffix-matching tests/test_smoke.py must not hijack other/tests/test_smoke.py"
    );

    // 5. Multiline class header (`class TestNet(\n    object,\n):`) retains
    // its enclosing class name in the constructed node ID.
    let multiline = root.join("tests/test_multiline.py");
    std::fs::write(
        &multiline,
        "class TestNet(\n    object,\n):\n    def test_zero(self):\n        assert True\n",
    )
    .unwrap();
    app.testing.reset();
    app.testing.on_finished(Some(true));
    app.editor.open_pinned(&multiline).unwrap();
    app.editor.cursor_row = 3;
    app.run_test_at_cursor();
    assert_eq!(
        app.last_test_run,
        Some(LastTestRun::Filter(
            String::from("tests/test_multiline.py::TestNet::test_zero"),
            Some(multiline),
        ))
    );
}

/// #1073: when a watched test turns red while an unrelated test earlier in the
/// tree is already red, the watch notice and Go to First Failure must name the
/// watched failure that just ran rather than the stale failure.
#[test]
fn watch_mode_newly_red_names_watched_failure_over_stale_tree_failure() {
    use crate::testing::model::{TestCase, TestStatus};
    use crate::testing::watch::WatchScope;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    // Initial full run: `a_stale` fails, `z_watched` passes.
    app.testing.apply_case(TestCase {
        name: String::from("tests/test_pricing.py::test_a_stale"),
        status: TestStatus::Failed,
    });
    app.testing.apply_case(TestCase {
        name: String::from("tests/test_pricing.py::test_z_watched"),
        status: TestStatus::Passed,
    });
    app.testing.on_finished(Some(false));
    app.testing.take_finished();

    // Watch `test_z_watched`, trigger its rerun, and let it fail.
    let watched = String::from("tests/test_pricing.py::test_z_watched");
    app.testing.watch.toggle(WatchScope::Test(watched.clone()));
    let now = std::time::Instant::now();
    app.testing
        .watch
        .on_saved(&tmp.path().join("x.py"), tmp.path(), now);
    assert_eq!(
        app.testing
            .watch
            .take_due(now + crate::testing::watch::DEBOUNCE, false),
        Some(WatchScope::Test(watched.clone()))
    );
    app.testing.start_single(&watched);
    app.testing.apply_case(TestCase {
        name: watched.clone(),
        status: TestStatus::Failed,
    });
    app.testing.on_finished(Some(false));

    assert!(app.tick_test_watch());
    assert_eq!(
        app.status,
        format!("Watched tests failed: {watched} (Testing: Go to First Failure)")
    );
    assert_eq!(app.testing.first_failed(), Some(watched.clone()));

    // Once the watched test passes again, Go to First Failure falls back to
    // the remaining red test in the tree.
    let now_pass = std::time::Instant::now();
    app.testing
        .watch
        .on_saved(&tmp.path().join("x.py"), tmp.path(), now_pass);
    app.testing
        .watch
        .take_due(now_pass + crate::testing::watch::DEBOUNCE, false);
    app.testing.start_single(&watched);
    app.testing.apply_case(TestCase {
        name: watched.clone(),
        status: TestStatus::Passed,
    });
    app.testing.on_finished(Some(true));
    app.tick_test_watch();
    assert_eq!(
        app.testing.first_failed(),
        Some(String::from("tests/test_pricing.py::test_a_stale"))
    );

    // If a watched single-test rerun fails without producing a case result
    // (e.g. syntax/import error), it must NOT blame the unrelated stale test.
    let now2 = std::time::Instant::now();
    app.testing
        .watch
        .on_saved(&tmp.path().join("x.py"), tmp.path(), now2);
    app.testing
        .watch
        .take_due(now2 + crate::testing::watch::DEBOUNCE, false);
    app.testing.start_single(&watched);
    app.testing.on_finished(Some(false));
    assert!(app.tick_test_watch());
    // Mirror the production tick (`tick_debugger_and_tests`), which consumes
    // the one-shot `failed_run` notification latch right after `tick_test_watch`.
    assert!(app.testing.take_failed_run());
    assert_eq!(app.status, "Watched tests failed");
    assert_eq!(
        app.testing.first_failed(),
        None,
        "Go to First Failure must not open an unrelated stale failure when the watched run failed without case results"
    );
}

/// #982: failing test reasons from the test worker are surfaced as
/// diagnostics in PROBLEMS/editor at the failure line, shown in Testing: Go to
/// First Failure's status line, and cleared once the test passes.
#[test]
fn failed_test_reason_surfaces_in_problems_editor_and_go_to_first_failure() {
    use crate::testing::model::{TestCase, TestStatus};
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join("src")).unwrap();
    let lib = tmp.path().join("src/lib.rs");
    std::fs::write(
        &lib,
        "pub fn add(a: i32, b: i32) -> i32 { a + b }\n\
         #[cfg(test)]\n\
         mod tests {\n\
             #[test]\n\
             fn adds_wrong() {\n\
                 assert_eq!(super::add(2, 2), 5, \"math is broken\");\n\
             }\n\
         }\n",
    )
    .unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    assert!(app.open_file_at_launch(&lib));

    app.testing.apply_case(TestCase {
        name: String::from("tests::adds_wrong"),
        status: TestStatus::Failed,
    });
    let block = [
        "---- tests::adds_wrong stdout ----",
        "thread 'tests::adds_wrong' panicked at src/lib.rs:6:9:",
        "assertion `left == right` failed: math is broken",
        "  left: 4",
        " right: 5",
        "note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace",
        "",
        "failures:",
        "    tests::adds_wrong",
    ]
    .join("\n");
    let failure = crate::testing::failure_site::Failure::read(tmp.path(), &block).unwrap();
    app.testing.set_failure("tests::adds_wrong".into(), failure);
    app.testing.on_finished(Some(false));
    app.tick_test_watch();

    // 1. TestingPanel caches the concise failure reason.
    assert!(
        app.testing
            .failure_reason("tests::adds_wrong")
            .is_some_and(|r| r.contains("math is broken") && r.contains("left: 4")),
        "panel reason: {:?}",
        app.testing.failure_reason("tests::adds_wrong")
    );

    // 2. PROBLEMS & editor diagnostics hold an Error diagnostic on line 6 (0-based 5).
    let diags = app
        .lsp
        .diagnostics
        .get(&lib)
        .and_then(|m| m.get("Test Runner"))
        .expect("Test Runner diagnostic published for failed test");
    assert_eq!(diags.len(), 1);
    assert_eq!(diags[0].start_line, 5);
    assert!(
        diags[0].message.contains("adds_wrong") && diags[0].message.contains("math is broken"),
        "{}",
        diags[0].message
    );

    app.show_tree = true;
    app.sidebar_view = SidebarView::Testing;
    let area = ratatui::layout::Rect::new(0, 0, 36, 14);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    app.testing
        .draw(&crate::widgets::view_cx::ViewCx::default(), area, &mut buf);
    let hint = (0..area.height)
        .find_map(|row| app.ui_tooltip_text_at(8, row))
        .unwrap();
    assert!(
        hint.contains("math is broken") && hint.contains("lib.rs:6"),
        "{hint}"
    );

    // 3. Testing: Go to First Failure jumps straight to the panic line and
    //    names the reason in the status bar.
    app.go_to_first_failed_test();
    assert_eq!(app.editor.path.as_deref(), Some(lib.as_path()));
    assert_eq!(app.editor.cursor_row, 5);
    assert!(
        app.status.contains("adds_wrong") && app.status.contains("math is broken"),
        "status should explain failure: {}",
        app.status
    );

    // 4. Once the test passes on rerun, the Test Runner diagnostic clears.
    app.testing.apply_case(TestCase {
        name: String::from("tests::adds_wrong"),
        status: TestStatus::Passed,
    });
    app.testing.on_finished(Some(true));
    app.tick_test_watch();
    assert!(
        app.lsp
            .diagnostics
            .get(&lib)
            .and_then(|m| m.get("Test Runner"))
            .is_none(),
        "passing test must clear stale Test Runner diagnostic"
    );
    assert_eq!(app.testing.failure_reason("tests::adds_wrong"), None);
}

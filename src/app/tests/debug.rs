//! Run and Debug: launch configurations, breakpoints, debug sessions and the
//! adapters behind them.

use super::*;

#[test]
fn cmd_k_shift_enter_debugs_instead_of_running_the_test_at_cursor() {
    // The Shift arm must precede the plain-Enter run arm, or the chord
    // silently RUNS the test it was asked to DEBUG.
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("t.rs");
    std::fs::write(&f, "#[test]\nfn my_case() { assert!(true); }\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&f).unwrap();
    app.editor.cursor_row = 1;
    assert!(app.handle_cmd_k_chord(key(KeyCode::Enter, KeyModifiers::SHIFT)));
    // The tmp root has no manifest, so the debug path reports the missing
    // runner — the run path would have said "Running test my_case".
    assert_eq!(app.status, "No test runner detected in this workspace");
    assert!(
        !app.testing.is_busy(),
        "the debug chord must not start a run"
    );
}

/// `debug_stop` immediately clears active panel state and skips post-debug
/// tasks on an internal relaunch stop, while a naturally ended session retains
/// its console tail until a fresh idle state clears it.
#[test]
fn debug_stop_clears_panel_skips_post_tasks_and_ended_session_retains_console() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.run_debug.debug_active = true;
    app.run_debug.feedback = Some("Paused (breakpoint)".into());
    app.run_debug.debug_rows = vec![crate::widgets::run_debug::DebugRow {
        indent: 0,
        kind: crate::widgets::run_debug::DebugRowKind::Header {
            title: "CALL STACK".into(),
        },
    }];
    app.debug_stop();
    assert!(
        !app.run_debug.debug_active,
        "panel must deactivate the instant the session stops"
    );
    assert!(
        app.run_debug.debug_rows.is_empty(),
        "stale call-stack/variables rows must be cleared on stop"
    );
    assert!(
        app.run_debug.feedback.is_none(),
        "stale 'Paused' feedback must be cleared so the empty state is clean"
    );

    // Console output stays visible after a session ends, and clears when idle.
    app.debug.console = vec![
        crate::ansi_text::AnsiLine::plain("hello from program"),
        crate::ansi_text::AnsiLine::plain("all done"),
    ];
    app.run_debug.session_ended = true;
    app.refresh_debug_panel();
    assert!(
        app.run_debug
            .console_tail
            .contains(&crate::ansi_text::AnsiLine::plain("all done")),
        "the ended session's console output must stay visible"
    );
    app.run_debug.session_ended = false;
    app.refresh_debug_panel();
    assert!(
        app.run_debug.console_tail.is_empty(),
        "the idle Run panel must not show stale console output"
    );

    // Internal stop before relaunch runs no post-debug cleanup task.
    let (_tmp, mut app) = app_with_cleanup_task();
    app.debug.sessions.push("A", stub_member(false));
    app.debug.post_tasks = vec![(app.active_workspace_root(), String::from("cleanup"))];
    app.debug_stop();
    assert_eq!(last_task_label(&app), None);
}

/// LLDB adapter discovery ranks unversioned `lldb-dap` highest then newest
/// version (preferring `lldb-dap` over `lldb-vscode`), the missing-adapter
/// hint matches the host OS, and relative LLDB programs resolve against cwd.
#[test]
fn lldb_adapter_ranking_missing_hint_and_program_resolution() {
    for non_match in ["lldb", "lldb-dap-", "lldb-dapper", "clangd"] {
        assert_eq!(lldb_dap_rank(non_match), None, "{non_match}");
    }
    let unversioned = lldb_dap_rank("lldb-dap").expect("bare name must rank");
    let v18 = lldb_dap_rank("lldb-dap-18").expect("versioned name must rank");
    let v17 = lldb_dap_rank("lldb-dap-17").expect("versioned name must rank");
    let legacy_v18 = lldb_dap_rank("lldb-vscode-18").expect("legacy name must rank");
    assert!(unversioned > v18, "unversioned outranks versioned");
    assert!(v18 > v17, "newer LLVM release wins");
    assert!(v18 > legacy_v18, "lldb-dap beats legacy lldb-vscode");

    let msg = lldb_dap_missing_message();
    assert!(msg.contains("lldb-dap not found"), "{msg}");
    if cfg!(target_os = "macos") {
        assert!(
            msg.contains("Xcode"),
            "macOS hint should mention Xcode: {msg}"
        );
    } else {
        assert!(
            !msg.contains("Xcode"),
            "non-macOS hint must not mention Xcode: {msg}"
        );
    }

    let tmp = tempfile::tempdir().unwrap();
    let cwd = tmp.path().join("proj");
    std::fs::create_dir_all(cwd.join("target/debug")).unwrap();
    std::fs::write(cwd.join("target/debug/app"), b"bin").unwrap();
    let resolved = resolve_lldb_program("target/debug/app", &cwd).expect("exists under cwd");
    assert_eq!(resolved, cwd.join("target/debug/app"));
    assert!(resolved.is_absolute());
    let err = resolve_lldb_program("target/release/app", &cwd).unwrap_err();
    assert!(
        err.contains(&cwd.join("target/release/app").display().to_string()),
        "{err}"
    );
    let abs = cwd.join("target/debug/app");
    assert_eq!(
        resolve_lldb_program(&abs.to_string_lossy(), Path::new("/somewhere/else")).unwrap(),
        abs
    );
}

/// The Run/Debug OSC-1337 headline icon overlay arms a one-shot terminal clear
/// and resets `last_emitted` whenever it moves within the visible panel, the
/// user switches away from Run/Debug, or a paused session takes over the panel.
#[test]
fn run_debug_icon_overlay_clears_on_hide_move_and_session_takeover() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.show_tree = true;
    app.overlays
        .run_debug
        .set_image("\x1b]1337;File=inline=1:AAAA\x07".to_string());
    let empty_buf = ratatui::buffer::Buffer::empty(app.last_frame_area);

    // 1. Moving within the visible panel arms one clear and resets last_emitted.
    app.set_sidebar_view(SidebarView::RunDebug);
    app.run_debug.last_icon_cell = Some((10, 5));
    app.flush_run_debug_icon_overlay(&empty_buf);
    assert_eq!(app.overlays.run_debug.last_emitted(), Some((10, 5)));
    app.run_debug.last_icon_cell = Some((3, 2));
    app.flush_run_debug_icon_overlay(&empty_buf);
    assert!(app.consume_run_debug_image_clear(), "move arms clear");
    assert!(!app.consume_run_debug_image_clear(), "clear is one-shot");
    assert_eq!(app.overlays.run_debug.last_emitted(), None);

    // 2. Switching away arms one clear and flushing while hidden clears tracking silently.
    app.run_debug.last_icon_cell = Some((6, 4));
    app.flush_run_debug_icon_overlay(&empty_buf);
    assert!(app.overlays.run_debug.was_emitted());
    app.set_sidebar_view(SidebarView::Explorer);
    assert!(app.consume_run_debug_image_clear(), "leaving arms clear");
    assert!(!app.consume_run_debug_image_clear(), "clear is one-shot");
    app.overlays.run_debug.mark_emitted_at((10, 5));
    app.flush_run_debug_icon_overlay(&empty_buf);
    assert_eq!(
        app.overlays.run_debug.last_emitted(),
        None,
        "flush on a hidden panel resets last_emitted"
    );

    // 3. Paused session taking over (`last_icon_cell = None`) evicts the icon.
    app.set_sidebar_view(SidebarView::RunDebug);
    app.overlays.run_debug.mark_emitted_at((5, 5));
    app.run_debug.last_icon_cell = None;
    app.flush_run_debug_icon_overlay(&empty_buf);
    assert!(app.consume_run_debug_image_clear(), "takeover arms clear");
    assert!(!app.overlays.run_debug.was_emitted());
}

/// #1544: a left click in the breakpoint lane toggles a breakpoint without
/// moving the caret, and drags starting in the lane never select text, while a
/// subsequent text drag selects as usual.
#[test]
fn breakpoint_lane_click_toggles_and_drag_does_not_select() {
    use crossterm::event::{MouseButton, MouseEventKind};
    let (mut app, _tmp, f) = app_with_painted_file("l1\nl2\nl3\nl4\nl5\n");
    let lane = app.editor.last_inner.x;
    let y = app.editor.last_inner.y;
    let row = y + 2;

    // Click toggles set, then remove, without moving the caret.
    click_and_release(&mut app, lane, row);
    assert_eq!(app.editor.breakpoint_lines(&f), vec![3u32]);
    assert_eq!(app.status, "Breakpoint set at line 3");
    assert_eq!(app.editor.cursor_row, 0, "the caret stays on line 1");
    app.editor_click.clear();
    click_and_release(&mut app, lane, row);
    assert!(app.editor.breakpoint_lines(&f).is_empty());
    assert_eq!(app.status, "Breakpoint removed from line 3");
    assert_eq!(app.editor.cursor_row, 0);

    // Drag starting in the breakpoint lane toggles without moving caret or selecting.
    let text_x = lane + app.editor.last_gutter_width + 1;
    app.editor_click.clear();
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), lane, row));
    app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), lane, row));
    app.handle_mouse(mouse(
        MouseEventKind::Drag(MouseButton::Left),
        text_x,
        y + 3,
    ));
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), text_x, y + 3));
    assert_eq!(app.editor.breakpoint_lines(&f), vec![3u32]);
    assert_eq!(app.editor.cursor_row, 0);
    assert!(
        app.editor.selection.is_none_or(|s| !s.has_area()),
        "no selection from the caret to the clicked line"
    );

    // Subsequent text drag still selects normally.
    app.editor_click.clear();
    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        text_x,
        y + 1,
    ));
    app.handle_mouse(mouse(
        MouseEventKind::Drag(MouseButton::Left),
        text_x + 1,
        y + 1,
    ));
    app.handle_mouse(mouse(
        MouseEventKind::Up(MouseButton::Left),
        text_x + 1,
        y + 1,
    ));
    assert!(
        app.editor.selection.is_some_and(|s| s.has_area()),
        "a text drag after the lane gesture still selects"
    );
}

/// #611: gutter right-click prompts set conditional breakpoints and logpoints
/// via the popup prompt (not the status line), and the palette's Hit Count
/// prompt sets and clears `hit_condition`.
#[test]
fn breakpoint_condition_logpoint_and_hit_count_prompts() {
    use crossterm::event::{MouseButton, MouseEventKind};
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("prog.py");
    std::fs::write(&f, "l1\nl2\nl3\nl4\nl5\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&f).unwrap();
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    term.draw(|frame| app.render(frame)).unwrap();

    let gutter_col = app.editor.last_inner.x;
    let base_y = app.editor.last_inner.y;
    let open_gutter_prompt = |app: &mut App, row: u16, label: &str| {
        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Right),
            gutter_col,
            row,
        ));
        let idx = app
            .context_menu
            .as_ref()
            .unwrap()
            .items
            .iter()
            .position(|e| menu_label(e) == label)
            .unwrap_or_else(|| panic!("menu must offer {label}"));
        app.context_menu.as_mut().unwrap().selected = idx;
        app.handle_menu_key(key(KeyCode::Enter, KeyModifiers::NONE));
    };
    let type_and_enter = |app: &mut App, text: &str| {
        for c in text.chars() {
            app.handle_key(key(KeyCode::Char(c), KeyModifiers::NONE))
                .unwrap();
        }
        app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
            .unwrap();
    };

    // 1. Conditional breakpoint on line 3 via popup prompt.
    open_gutter_prompt(&mut app, base_y + 2, "Add Conditional Breakpoint\u{2026}");
    assert!(matches!(
        app.prompt.as_ref().expect("popup prompt").kind,
        PromptKind::BreakpointCondition { line: 3, .. }
    ));
    type_and_enter(&mut app, "x > 1");
    assert!(app.prompt.is_none());
    assert_eq!(app.editor.breakpoint_lines(&f), vec![3u32]);

    // 2. Logpoint on line 4 via popup prompt (with no condition).
    open_gutter_prompt(&mut app, base_y + 3, "Add Logpoint");
    assert!(matches!(
        app.prompt.as_ref().expect("logpoint popup").kind,
        PromptKind::Logpoint { line: 4, .. }
    ));
    type_and_enter(&mut app, "x is {x}");
    assert!(app.prompt.is_none());
    assert_eq!(app.editor.breakpoint_lines(&f), vec![3u32, 4u32]);

    let lines = app.editor.breakpoints.get(&f).cloned().unwrap();
    let specs = app.editor.source_breakpoints(&f, &lines);
    let cond = specs.iter().find(|s| s.line == 3).unwrap();
    assert_eq!(cond.condition.as_deref(), Some("x > 1"));
    let logp = specs.iter().find(|s| s.line == 4).unwrap();
    assert_eq!(logp.log_message.as_deref(), Some("x is {x}"));
    assert_eq!(logp.condition, None);

    // 3. Hit count breakpoint on line 2 via command palette, then blank clears it.
    app.editor.cursor_row = 1;
    app.run_command(crate::widgets::command_palette::Command::DebugAddHitCountBreakpoint);
    assert!(matches!(
        app.prompt.as_ref().map(|p| &p.kind),
        Some(PromptKind::HitCondition { line: 2, .. })
    ));
    app.commit_hit_condition(f.clone(), 2, " 5 ");
    let lines = app.editor.breakpoints.get(&f).cloned().unwrap();
    assert!(lines.contains(&2));
    let specs = app.editor.source_breakpoints(&f, &lines);
    assert_eq!(
        specs
            .iter()
            .find(|s| s.line == 2)
            .unwrap()
            .hit_condition
            .as_deref(),
        Some("5")
    );
    app.commit_hit_condition(f.clone(), 2, "");
    let specs = app.editor.source_breakpoints(&f, &lines);
    assert_eq!(
        specs.iter().find(|s| s.line == 2).unwrap().hit_condition,
        None,
        "blank clears hit condition"
    );
}

#[test]
fn toggle_inline_values_clears_trailers_on_disable() {
    let mut app = editor_app_with_lines(&["def f():", "    x = 1"]);
    assert!(
        app.inline_values_enabled,
        "inline values are on by default (VS Code debug.inlineValues: auto)"
    );
    // Simulate a stop having populated trailers, then disable: every editor
    // must drop them immediately, not on the next stop.
    app.editor.inline_values.insert(1, String::from("x = 1"));
    app.run_command(crate::widgets::command_palette::Command::ToggleInlineValues);
    assert!(!app.inline_values_enabled);
    assert!(
        app.editor
            .editors
            .iter()
            .all(|e| e.inline_values.is_empty()),
        "disabling clears the trailers in every editor"
    );
    app.run_command(crate::widgets::command_palette::Command::ToggleInlineValues);
    assert!(app.inline_values_enabled, "round trip");
}

/// A stand-in adapter that writes every request croft sends it to `log`
/// and never answers, so a test reads exactly what a click asked for.
pub(super) fn recording_member(log: &std::path::Path) -> crate::dap::session::DapSession {
    crate::dap::session::DapSession::launch_with(
        "sh",
        &[String::from("-c"), format!("cat > '{}'", log.display())],
        std::path::Path::new("."),
        serde_json::json!({"seq": 2, "type": "request", "command": "launch", "arguments": {}}),
        std::collections::BTreeMap::new(),
    )
    .expect("sh spawns")
}

/// An app on the Run and Debug view with one session, paused (thread 1
/// stopped) or running, its requests recorded to the returned log.
fn debug_toolbar_app(
    paused: bool,
) -> (
    tempfile::TempDir,
    App,
    ratatui::Terminal<ratatui::backend::TestBackend>,
    std::path::PathBuf,
) {
    use crate::dap::session::SessionPhase;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let log = tmp.path().join("requests.log");
    let mut session = recording_member(&log);
    // Thread 1 is known either way, so a step the toolbar let through
    // while running would reach the adapter.
    session.stopped_thread = Some(1);
    session.phase = if paused {
        SessionPhase::Stopped
    } else {
        SessionPhase::Running
    };
    app.debug.sessions.push("app.py", session);
    app.set_sidebar_view(SidebarView::RunDebug);
    app.refresh_debug_panel();
    let term = draw_terminal(&mut app, 120, 32);
    (tmp, app, term, log)
}

/// The screen cell of a toolbar button, found the way a pointer finds it.
fn debug_control_cell(
    app: &App,
    control: crate::widgets::run_debug::DebugControl,
) -> Option<(u16, u16)> {
    let area = app.run_debug.last_area;
    (area.y..area.y + area.height)
        .flat_map(|y| (area.x..area.x + area.width).map(move |x| (x, y)))
        .find(|&(x, y)| app.run_debug.debug_control_painted_at(x, y) == Some(control))
}

/// Wait for the adapter's log to hold a request for `command`.
fn adapter_got(log: &std::path::Path, command: &str) -> bool {
    let needle = format!("\"command\":\"{command}\"");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if std::fs::read_to_string(log).is_ok_and(|s| s.contains(&needle)) {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    false
}

/// #1545: while paused the Run and Debug toolbar shows keybinding tooltips for
/// every control, hides Pause, and clicking Step Over / Step Into / Step Out /
/// Continue / Stop sends the matching DAP request.
#[test]
fn debug_toolbar_paused_controls_tooltips_and_stop() {
    use crate::widgets::run_debug::DebugControl;
    use crossterm::event::{MouseButton, MouseEventKind};
    for (idx, (control, command)) in [
        (DebugControl::StepOver, "next"),
        (DebugControl::StepInto, "stepIn"),
        (DebugControl::StepOut, "stepOut"),
        (DebugControl::Continue, "continue"),
        (DebugControl::Stop, "disconnect"),
    ]
    .into_iter()
    .enumerate()
    {
        let (_tmp, mut app, _term, log) = debug_toolbar_app(true);
        if idx == 0 {
            for (btn, tip) in [
                (DebugControl::Continue, "Continue (F5)"),
                (DebugControl::StepOver, "Step Over (F10)"),
                (DebugControl::StepInto, "Step Into (F11)"),
                (DebugControl::StepOut, "Step Out (Shift+F11)"),
                (DebugControl::Restart, "Restart (Ctrl+Shift+F5)"),
                (DebugControl::Stop, "Stop (Shift+F5)"),
            ] {
                let (bx, by) = debug_control_cell(&app, btn).unwrap();
                assert_eq!(app.ui_tooltip_at(bx, by), Some(tip));
            }
            assert!(
                debug_control_cell(&app, DebugControl::Pause).is_none(),
                "a paused session offers Continue, not Pause"
            );
        }
        let (x, y) = debug_control_cell(&app, control)
            .unwrap_or_else(|| panic!("{control:?} is on the toolbar"));
        app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), x, y));
        assert!(adapter_got(&log, command), "{control:?} sends {command}");
        app.debug_stop();
    }
}

/// #1545: with no session there is no toolbar; while running Pause sends
/// `pause` and steps are disabled; at `SIDEBAR_WIDTH_MIN` the toolbar wraps
/// onto a second row keeping every button clickable.
#[test]
fn debug_toolbar_running_narrow_wrap_and_no_session() {
    use crate::widgets::run_debug::DebugControl;
    use crossterm::event::{MouseButton, MouseEventKind};

    // 1. No session: no toolbar controls painted.
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.set_sidebar_view(SidebarView::RunDebug);
    app.refresh_debug_panel();
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 32)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    for control in DebugControl::toolbar(true)
        .into_iter()
        .chain([DebugControl::Pause])
    {
        assert_eq!(debug_control_cell(&app, control), None, "{control:?}");
    }

    // 2. Running session: Pause works, Step Over is greyed out and sends nothing.
    let (_tmp, mut app, _term, log) = debug_toolbar_app(false);
    assert!(debug_control_cell(&app, DebugControl::Continue).is_none());
    let (sx, sy) = debug_control_cell(&app, DebugControl::StepOver).expect("Step Over is shown");
    assert_eq!(app.run_debug.debug_control_at(sx, sy), None, "greyed out");
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), sx, sy));
    let (x, y) = debug_control_cell(&app, DebugControl::Pause).expect("Pause leads while running");
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), x, y));
    assert!(adapter_got(&log, "pause"));
    let sent = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(!sent.contains("\"command\":\"next\""), "{sent}");
    app.debug_stop();

    // 3. Minimum sidebar width wraps controls onto a second row and keeps Stop clickable.
    let (_tmp, mut app, mut term, log) = debug_toolbar_app(true);
    app.sidebar_width = SIDEBAR_WIDTH_MIN;
    term.draw(|f| app.render(f)).unwrap();
    let cells: Vec<_> = DebugControl::toolbar(true)
        .into_iter()
        .map(|control| {
            debug_control_cell(&app, control)
                .unwrap_or_else(|| panic!("{control:?} is on the narrow toolbar"))
        })
        .collect();
    assert!(
        cells.iter().any(|&(_, y)| y != cells[0].1),
        "the buttons wrap onto a second row: {cells:?}"
    );
    let (x, y) = debug_control_cell(&app, DebugControl::Stop).unwrap();
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), x, y));
    assert!(adapter_got(&log, "disconnect"));
    app.debug_stop();
}

/// #864: Python debuggee interpreter discovery stays inside the workspace root
/// (ignoring parent venvs), prefers the nearest sub-project venv (matching Run
/// regardless of PATH), and for launch.json uses cwd's venv for `module` (even
/// when `program` is also set), program's venv for `program`, or explicit `python`.
#[test]
fn python_debuggee_venv_discovery_for_f5_and_launch_json() {
    use crate::dap::configs::{SubstCtx, debugpy_request, parse_launch_json, resolve};

    // 1. Venv above workspace root is never picked for debuggee or Run.
    let outer = tempfile::tempdir().unwrap();
    let outside = make_venv(outer.path(), ".venv");
    let root = outer.path().join("proj");
    let pkg = root.join("src").join("pkg");
    std::fs::create_dir_all(&pkg).unwrap();
    let file = pkg.join("main.py");
    std::fs::write(&file, b"import requests\n").unwrap();
    assert_eq!(super::debuggee_python(&pkg, &root, None), None);
    let bare = super::project_python_for(&pkg, &root);
    assert_ne!(bare, outside);
    assert_eq!(bare.file_name().and_then(|n| n.to_str()), Some("python3"));
    assert!(!bare.to_string_lossy().contains("debug-venv"));

    let ctx = SubstCtx {
        workspace_folder: root.clone(),
        ..Default::default()
    };
    let request_of = |json: &str| {
        let cfg = parse_launch_json(json, ".vscode/launch.json").remove(0);
        let rc = resolve(&cfg, &ctx).unwrap();
        let cwd = rc.cwd.clone().unwrap_or_else(|| root.clone());
        let adapter = Path::new("/home/u/.croft/debug-venv/bin/python");
        debugpy_request(
            &rc,
            &super::config_project_python(&rc, &cwd, &root, adapter),
        )
    };
    let program_cfg =
        r#"[{"name":"P","type":"python","program":"${workspaceFolder}/app/main.py"}]"#;
    let fallback = request_of(program_cfg)["arguments"]["python"][0]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        fallback.ends_with("python3") && !fallback.contains("debug-venv"),
        "no venv: python3, got {fallback}"
    );

    // 2. Root `.venv` matches Run, wins even with empty PATH, and drives launch.json.
    let root_venv = make_venv(&root, ".venv");
    assert_eq!(super::project_python_for(&pkg, &root), root_venv);
    assert_eq!(
        super::debuggee_python(&pkg, &root, std::env::var_os("PATH").as_deref()),
        Some(root_venv.clone())
    );
    let empty_path = std::env::join_paths([root.join("empty-bin")]).unwrap();
    assert_eq!(
        super::debuggee_python(&pkg, &root, Some(&empty_path)),
        Some(root_venv.clone())
    );
    let req = crate::dap::session::launch_request(
        &file,
        &super::project_python_for(&pkg, &root),
        &root,
        false,
    );
    assert_eq!(req["arguments"]["python"][0], &*root_venv.to_string_lossy());
    let spec = App::run_spec_for(&file, &root).unwrap();
    assert_eq!(spec.program, root_venv.to_string_lossy());
    assert_eq!(spec.cwd, root);
    assert_eq!(req["arguments"]["cwd"], &*spec.cwd.to_string_lossy());
    assert_eq!(
        request_of(program_cfg)["arguments"]["python"][0],
        &*root_venv.to_string_lossy()
    );

    // 3. Nearer venv beats root `.venv` for sub-project files, module cwd, and program dir;
    //    `module` + `program` drops `program` and uses cwd's venv; explicit `python` wins.
    let svc = root.join("svc");
    std::fs::create_dir_all(&svc).unwrap();
    let svc_venv = make_venv(&svc, "venv");
    assert_eq!(
        super::debuggee_python(&svc, &root, None),
        Some(svc_venv.clone())
    );
    assert_eq!(super::project_python_for(&svc, &root), svc_venv);
    assert_eq!(
        super::debuggee_python(&root, &root, None),
        Some(root_venv.clone())
    );
    let module = request_of(r#"[{"name":"M","type":"python","module":"svc.main","cwd":"svc"}]"#);
    assert_eq!(
        module["arguments"]["python"][0],
        &*svc_venv.to_string_lossy()
    );
    assert_eq!(module["arguments"]["cwd"], &*svc.to_string_lossy());
    let tools = root.join("tools");
    std::fs::create_dir_all(&tools).unwrap();
    let tools_venv = make_venv(&tools, ".venv");
    let both = request_of(
        r#"[{"name":"T","type":"python","module":"pytest","program":"tools/helper.py"}]"#,
    );
    assert_eq!(both["arguments"]["module"], "pytest");
    assert!(both["arguments"].get("program").is_none());
    assert_eq!(
        both["arguments"]["python"][0],
        &*root_venv.to_string_lossy(),
        "module launch uses cwd's venv, not the dropped program's"
    );
    assert_eq!(
        request_of(r#"[{"name":"P","type":"python","program":"tools/helper.py"}]"#)["arguments"]["python"]
            [0],
        &*tools_venv.to_string_lossy()
    );
    assert_eq!(
        request_of(
            r#"[{"name":"E","type":"python","program":"app/main.py","python":"/opt/py/bin/python3.9"}]"#
        )["arguments"]["python"],
        "/opt/py/bin/python3.9"
    );
}

/// A stand-in venv interpreter ([`make_venv`]) whose `pyvenv.cfg` says it
/// is Python `version`.
fn make_venv_of(dir: &Path, venv_name: &str, version: &str) -> PathBuf {
    let py = make_venv(dir, venv_name);
    std::fs::write(
        dir.join(venv_name).join("pyvenv.cfg"),
        format!("home = /usr/bin\ninclude-system-site-packages = false\nversion = {version}\n"),
    )
    .unwrap();
    py
}

/// #1373: Python: Select Interpreter saves a per-workspace choice that
/// overrides an in-tree `.venv`, shows the active interpreter in the status
/// bar on Python files, and opens the picker when that chip is clicked.
#[cfg(unix)]
#[test]
fn select_python_interpreter_overrides_venv_persists_and_shows_status_chip() {
    use crate::widgets::command_palette::Command;
    use crate::widgets::list_picker::ListPurpose;

    let tmp = tempfile::tempdir().unwrap();
    let cfg = tmp.path().join("cfg");
    let ws = tmp.path().join("oproj");
    std::fs::create_dir_all(&ws).unwrap();
    let in_tree_py = make_venv_of(&ws, ".venv", "3.10.1");
    let external_env = tmp.path().join("oenv");
    let external_py = make_venv_of(tmp.path(), "oenv", "3.11.7");
    let script = ws.join("report.py");
    std::fs::write(&script, "print('hi')\n").unwrap();

    let mut app = App::new(ws.clone()).unwrap();
    app.config_dir = cfg.clone();
    app.editor.open_pinned(&script).unwrap();
    app.sync_open_file_poll_mtime();

    // Before selecting, in-tree `.venv` wins.
    assert_eq!(super::project_python_for(&ws, &ws), in_tree_py);

    // Run Python: Select Interpreter -> choose "Enter interpreter path…" -> type `/tmp/.../oenv`.
    app.run_command(Command::SelectPythonInterpreter);
    let picker = app
        .list_picker
        .as_ref()
        .expect("Select Interpreter opens ListPicker");
    assert_eq!(picker.purpose, ListPurpose::PythonInterpreter);
    assert_eq!(picker.rows[0].id, "enter_path");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(app.input_prompt.is_some());
    for c in external_env.display().to_string().chars() {
        app.handle_key(key(KeyCode::Char(c), KeyModifiers::NONE))
            .unwrap();
    }
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();

    // Saved override beats in-tree `.venv` for debug/run and persists to disk.
    assert_eq!(super::project_python_for(&ws, &ws), external_py);
    let spec = App::run_spec_for(&script, &ws).unwrap();
    assert_eq!(spec.program, external_py.to_string_lossy());
    assert!(cfg.join("python_interpreters.json").is_file());

    // Status bar renders `3.11 (oenv)` on the Python file and clicking it opens the picker.
    let backend = ratatui::backend::TestBackend::new(160, 40);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let buf = term.backend().buffer();
    let last_y = buf.area.height - 1;
    let row: String = (0..buf.area.width)
        .map(|x| buf[(x, last_y)].symbol())
        .collect();
    assert!(
        row.contains("3.11 (oenv)"),
        "expected interpreter chip in status bar, got: {row:?}"
    );
    let hit = app.status_hits.python_interpreter;
    assert!(hit.width > 0, "interpreter chip must record a hit area");

    app.handle_mouse(crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
        column: hit.x + 1,
        row: hit.y,
        modifiers: KeyModifiers::NONE,
    });
    assert!(
        app.list_picker
            .as_ref()
            .is_some_and(|p| p.purpose == ListPurpose::PythonInterpreter),
        "clicking the interpreter chip opens Python: Select Interpreter"
    );
    assert_eq!(
        crate::notebook_kernel::notebook_python(&ws, &ws, None),
        external_py
    );
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    // A notebook in no workspace folder runs on the primary one's Python, so
    // its restart starts a new session on the choice too, once the old one is
    // told to stop.
    let outside = tmp.path().join("outside.ipynb");
    let cells = r#"{"cells":[{"cell_type":"code","source":"1"}],"nbformat":4,"metadata":{}}"#;
    std::fs::write(&outside, cells).unwrap();
    let (run, _kernel, requests) = crate::notebook_kernel::NotebookRun::for_test();
    app.notebook_kernels.insert(outside.clone(), run);
    app.kernel_pythons.insert(outside.clone(), None);
    app.select_python_interpreter(Some(external_py.clone()));
    let before = app.editor.path.clone().unwrap();
    app.editor.open(&outside).unwrap();
    app.notebook_kernel_request(crate::notebook_kernel::Request::Restart);
    let asked = requests.recv_timeout(std::time::Duration::from_secs(10));
    assert!(
        matches!(asked, Ok(crate::notebook_kernel::Request::Shutdown)),
        "{asked:?}"
    );
    app.notebook_kernels.clear();
    app.editor.open(&before).unwrap();
    app.select_python_interpreter(Some(ws.join("missing")));
    assert_eq!(
        crate::python_env::explicit_interpreter(&ws),
        Some(external_py.clone())
    );
    crate::python_env::clear_workspace(&ws);
    app.load_saved_python_interpreter_for_root(&ws);
    assert_eq!(
        crate::python_env::explicit_interpreter(&ws),
        Some(external_py)
    );
    app.run_command(Command::SelectPythonInterpreter);
    app.handle_key(key(KeyCode::Down, KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(super::project_python_for(&ws, &ws), in_tree_py);
    assert_eq!(
        crate::python_env::saved_interpreter_for(&cfg.join("python_interpreters.json"), &ws),
        None
    );

    crate::python_env::clear_workspace(&ws);
}

#[test]
fn select_python_interpreter_targets_active_workspace_folder_in_multi_root() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = tmp.path().join("cfg");
    let primary = tmp
        .path()
        .join("primary")
        .canonicalize()
        .unwrap_or_else(|_| {
            std::fs::create_dir_all(tmp.path().join("primary")).unwrap();
            tmp.path().join("primary").canonicalize().unwrap()
        });
    let secondary = tmp.path().join("secondary");
    std::fs::create_dir_all(&secondary).unwrap();
    let secondary = secondary.canonicalize().unwrap();

    let primary_py = make_venv_of(&primary, ".venv", "3.10.2");
    let secondary_py = make_venv_of(&secondary, ".venv", "3.11.4");
    let alt_env_py = make_venv_of(tmp.path(), "alt-sec", "3.12.5");
    let primary_script = primary.join("main.py");
    let secondary_script = secondary.join("worker.py");
    std::fs::write(&primary_script, "print('p')\n").unwrap();
    std::fs::write(&secondary_script, "print('s')\n").unwrap();

    let mut app = App::new(primary.clone()).unwrap();
    app.config_dir = cfg.clone();
    app.add_workspace_folder(secondary.clone());
    app.settle_workspace_load();

    // Open secondary folder's Python file and select an override.
    app.editor.open_pinned(&secondary_script).unwrap();
    app.select_python_interpreter(Some(alt_env_py.clone()));

    // Secondary folder gets the override; primary folder keeps its own `.venv`.
    assert_eq!(
        super::project_python_for(&secondary, &secondary),
        alt_env_py
    );
    assert_eq!(super::project_python_for(&primary, &primary), primary_py);
    assert_eq!(
        App::run_spec_for(&secondary_script, &secondary)
            .unwrap()
            .program,
        alt_env_py.to_string_lossy()
    );

    // Status chip follows the active file's owning folder.
    assert!(
        app.python_status_for_active_root()
            .contains("3.12 (alt-sec)"),
        "{}",
        app.python_status_for_active_root()
    );
    app.editor.open_pinned(&primary_script).unwrap();
    assert!(
        app.python_status_for_active_root().contains("3.10 (.venv)"),
        "{}",
        app.python_status_for_active_root()
    );

    // Re-adding the secondary folder in a fresh App restores its saved choice.
    crate::python_env::clear_workspace(&secondary);
    assert_eq!(
        super::project_python_for(&secondary, &secondary),
        secondary_py
    );
    let mut app2 = App::new(primary.clone()).unwrap();
    app2.config_dir = cfg;
    app2.add_workspace_folder(secondary.clone());
    app2.settle_workspace_load();
    assert_eq!(
        super::project_python_for(&secondary, &secondary),
        alt_env_py
    );
    app2.editor.open_pinned(&secondary_script).unwrap();
    assert!(
        app2.python_status_for_active_root()
            .contains("3.12 (alt-sec)"),
        "{}",
        app2.python_status_for_active_root()
    );

    // A folder inside another is its own workspace: clearing its choice goes
    // back to its own environment, not to the outer folder's choice.
    let nested = primary.join("service");
    std::fs::create_dir_all(&nested).unwrap();
    let nested_py = make_venv_of(&nested, ".venv", "3.13.1");
    app2.editor.open_pinned(&primary_script).unwrap();
    app2.select_python_interpreter(Some(alt_env_py.clone()));
    assert_eq!(super::project_python_for(&nested, &nested), alt_env_py);
    app2.add_workspace_folder(nested.clone());
    app2.settle_workspace_load();
    assert_eq!(super::project_python_for(&nested, &nested), nested_py);

    crate::python_env::clear_workspace(&nested);
    crate::python_env::clear_workspace(&primary);
    crate::python_env::clear_workspace(&secondary);
}

/// #864: `debuggee_python_note` refuses interpreters below debugpy's 3.10
/// floor, notes 3.10–3.13 with the 3.14 attach floor, stays silent for 3.14+
/// or unreadable versions, and F5 refuses an under-floor `.venv` before
/// spawning an adapter.
#[test]
fn python_debuggee_version_notes_and_f5_floor_refusal() {
    let tmp = tempfile::tempdir().unwrap();
    for (dir_name, version, expected) in [
        (
            "py39",
            Some("3.9.18"),
            Err(String::from(
                "Python 3.9 (py39) is too old to debug: debugpy needs 3.10+",
            )),
        ),
        (
            "venv",
            Some("3.10.0"),
            Ok(Some(String::from(
                "under Python 3.10 (venv); attach needs 3.14+",
            ))),
        ),
        (
            "py312",
            Some("3.12.4"),
            Ok(Some(String::from(
                "under Python 3.12 (py312); attach needs 3.14+",
            ))),
        ),
        ("py314", Some("3.14.0"), Ok(None)),
        ("py315", Some("3.15.1"), Ok(None)),
        ("unknown", None, Ok(None)),
    ] {
        let py = match version {
            Some(v) => make_venv_of(tmp.path(), dir_name, v),
            None => make_venv(tmp.path(), dir_name),
        };
        assert_eq!(super::debuggee_python_note(&py), expected, "{dir_name}");
    }

    // End-to-end F5 refusal on a project `.venv` older than 3.10.
    let proj = tempfile::tempdir().unwrap();
    let root = proj.path().canonicalize().unwrap();
    make_venv_of(&root, ".venv", "3.9.18");
    let file = root.join("main.py");
    std::fs::write(&file, "print('hi')\n").unwrap();
    let mut app = App::new(root).unwrap();
    app.editor.open(&file).unwrap();
    app.debug_start_or_continue();
    let started = !app.debug.sessions.is_empty();
    if started {
        app.debug_stop();
    }
    assert_eq!(
        app.status, "Python 3.9 (.venv) is too old to debug: debugpy needs 3.10+",
        "a session started: {started}"
    );
    assert!(!started);
    assert!(app.run_debug.feedback_is_error);
}

/// #864, #1398: `launch_request_python` reads string/array `python` or legacy
/// `pythonPath`, resolving relative paths against `cwd`, `program`'s folder, or
/// adapter folder while keeping bare/absolute paths as written; `debug_test_python`
/// checks a debug-test config's interpreter over the project or debug venv.
#[test]
fn launch_and_debug_test_python_interpreter_extraction() {
    use crate::dap::configs::{SubstCtx, parse_launch_json, resolve, with_debug_test_config};
    use serde_json::json;

    let root = Path::new("/work/proj");
    for (label, args, expected) in [
        (
            "string python",
            json!({ "python": "/opt/py/bin/python3.9" }),
            Some("/opt/py/bin/python3.9"),
        ),
        (
            "array python",
            json!({ "python": ["/p/.venv/bin/python", "-X", "dev"] }),
            Some("/p/.venv/bin/python"),
        ),
        (
            "legacy pythonPath",
            json!({ "pythonPath": "/legacy/python" }),
            Some("/legacy/python"),
        ),
        ("no python", json!({ "program": "a.py" }), None),
        (
            "relative to cwd",
            json!({ "python": ".venv/bin/python", "cwd": "/work/proj/api" }),
            Some("/work/proj/api/.venv/bin/python"),
        ),
        (
            "relative to program dir",
            json!({ "python": ["venv/bin/python", "-X", "dev"], "program": "/work/proj/tools/run.py" }),
            Some("/work/proj/tools/venv/bin/python"),
        ),
        (
            "relative to adapter dir for module",
            json!({ "python": "./py/bin/python", "module": "pytest" }),
            Some("/work/proj/py/bin/python"),
        ),
        (
            "bare name stays PATH lookup",
            json!({ "python": "python3", "cwd": "/work/proj/api" }),
            Some("python3"),
        ),
        (
            "absolute stays as written",
            json!({ "python": "/opt/py/bin/python3.12", "cwd": "/work/proj/api" }),
            Some("/opt/py/bin/python3.12"),
        ),
    ] {
        assert_eq!(
            super::launch_request_python(&json!({ "arguments": args }), root),
            expected.map(PathBuf::from),
            "{label}"
        );
    }

    let ctx = SubstCtx {
        workspace_folder: root.to_path_buf(),
        ..Default::default()
    };
    let base = |py: &str| {
        crate::dap::session::pytest_debug_launch_request(Path::new(py), root, "test_mode")
    };
    let cfgs = parse_launch_json(
        r#"[{ "name": "T", "type": "debugpy", "purpose": ["debug-test"],
              "python": "/opt/py314/bin/python" }]"#,
        ".vscode/launch.json",
    );
    let rc = resolve(&cfgs[0], &ctx).unwrap();
    let adapter = Path::new("/debug-venv/bin/python");
    assert_eq!(
        super::debug_test_python(
            &with_debug_test_config(base("/work/proj/.venv/bin/python"), &rc),
            root,
            adapter,
            true
        ),
        Some(PathBuf::from("/opt/py314/bin/python"))
    );
    assert_eq!(
        super::debug_test_python(
            &with_debug_test_config(base("/debug-venv/bin/python"), &rc),
            root,
            adapter,
            false
        ),
        Some(PathBuf::from("/opt/py314/bin/python")),
        "a config's python is checked even when no project one was found"
    );
    assert_eq!(
        super::debug_test_python(&base("/debug-venv/bin/python"), root, adapter, false),
        None
    );
    assert_eq!(
        super::debug_test_python(&base("/work/proj/.venv/bin/python"), root, adapter, true),
        Some(PathBuf::from("/work/proj/.venv/bin/python"))
    );
}

/// #864, #2808: with no project venv, `debuggee_python` returns `None` when
/// PATH lacks a runnable `python3`, skips non-executable `python3` entries,
/// and picks the first executable `python3` on PATH.
#[cfg(unix)]
#[test]
fn debuggee_python_path_fallback_skips_non_executable_python3() {
    use std::os::unix::fs::PermissionsExt as _;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    let pkg = root.join("pkg");
    std::fs::create_dir_all(&pkg).unwrap();
    let empty = tmp.path().join("empty-bin");
    std::fs::create_dir_all(&empty).unwrap();
    let no_python = std::env::join_paths([&empty]).unwrap();
    assert_eq!(super::debuggee_python(&pkg, &root, Some(&no_python)), None);
    assert_eq!(super::debuggee_python(&pkg, &root, None), None, "no PATH");

    let (non_exec, exec) = (tmp.path().join("a"), tmp.path().join("b"));
    for (dir, mode) in [(&non_exec, 0o644), (&exec, 0o755)] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("python3"), b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(dir.join("python3"), std::fs::Permissions::from_mode(mode))
            .unwrap();
    }
    let path = std::env::join_paths([&empty, &non_exec, &exec]).unwrap();
    assert_eq!(
        super::debuggee_python(&pkg, &root, Some(&path)),
        Some(exec.join("python3"))
    );
}

/// #1400: F5 and Debug Test save all dirty tabs before launching (even when
/// Run and Debug is hidden, surfacing errors on the status bar), while
/// `save_before_debug = false` warns without saving, externally modified files
/// are never overwritten blind, and clean files are left untouched.
#[test]
fn save_before_debug_saves_dirty_tabs_and_respects_disabled_conflicts_and_clean_files() {
    // 1. Active dirty tab is saved by F5, and launch errors reach the status bar
    //    even with Explorer focused (Run/Debug hidden).
    let (_tmp, mut app, file) = app_with_unsaved_pinned_file("notes.txt");
    app.set_sidebar_view(SidebarView::Explorer);
    app.debug_start_or_continue();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "new\nold\n");
    assert!(!app.editor.dirty);
    assert!(
        app.status.starts_with("No debugger for .txt files"),
        "the launch itself still runs and reports on the status bar: {}",
        app.status
    );

    // 2. Non-active dirty tabs are saved too.
    let (tmp, mut app, helper) = app_with_unsaved_pinned_file("helper.txt");
    let main = tmp.path().canonicalize().unwrap().join("main.txt");
    std::fs::write(&main, "main\n").unwrap();
    app.editor.open_pinned(&main).unwrap();
    app.debug_start_or_continue();
    assert_eq!(std::fs::read_to_string(&helper).unwrap(), "new\nold\n");
    assert_eq!(app.unsaved_count(), 0);

    // 3. Debug Test saves dirty buffers before launching too.
    let (_tmp, mut app, file) = app_with_unsaved_pinned_file("test_x.txt");
    app.debug_named_test(String::from("test_x"));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "new\nold\n");
    assert_eq!(app.status, "No test runner detected in this workspace");

    // 4. `save_before_debug = false` leaves disk alone, warns, and still launches.
    let (_tmp, mut app, file) = app_with_unsaved_pinned_file("notes.txt");
    app.save_before_debug = false;
    app.debug_start_or_continue();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "old\n");
    assert!(app.editor.dirty);
    assert!(
        app.status
            .starts_with("notes.txt has unsaved changes: the launch uses the file on disk"),
        "{}",
        app.status
    );
    assert!(
        app.status.contains("No debugger for .txt files"),
        "{}",
        app.status
    );

    // 5. Externally modified file on disk is never overwritten blind.
    let (_tmp, mut app, file) = app_with_unsaved_pinned_file("notes.txt");
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(&file, "theirs, changed elsewhere\n").unwrap();
    app.debug_start_or_continue();
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "theirs, changed elsewhere\n"
    );
    assert!(app.editor.dirty);
    assert!(
        app.status.contains("notes.txt has unsaved changes"),
        "{}",
        app.status
    );

    // 6. With nothing unsaved, F5 writes nothing and omits any unsaved warning.
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let file = root.join("notes.txt");
    std::fs::write(&file, "old\n").unwrap();
    let stamp = std::fs::metadata(&file).unwrap().modified().unwrap();
    let mut app = App::new(root).unwrap();
    app.editor.open_pinned(&file).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    app.debug_start_or_continue();
    assert_eq!(std::fs::metadata(&file).unwrap().modified().unwrap(), stamp);
    assert!(!app.status.contains("unsaved"), "{}", app.status);
}

// #865: with croft older than its checkout, the status bar offered a
// rebuild on F9, and F9 then started `cargo install` instead of toggling a
// breakpoint - and was swallowed while the build ran, and re-exec'd croft
// once it landed. Bare F9 is Toggle Breakpoint in every one of those states.
#[test]
fn f9_toggles_a_breakpoint_whatever_the_updater_is_doing() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("app.py");
    std::fs::write(&file, "x = 1\ny = 2\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&file).unwrap();
    let marked = |app: &App| {
        app.editor
            .breakpoints
            .get(&file)
            .is_some_and(|lines| lines.contains(&1))
    };

    // A rebuild on offer.
    app.local_drift = Some(String::from("def456"));
    assert!(app.update_armed());
    let _ = app.handle_key(key(KeyCode::F(9), KeyModifiers::NONE));
    assert!(marked(&app), "F9 set a breakpoint: {}", app.status);
    assert!(app.self_install.is_none(), "and started no rebuild");

    // A rebuild running: F9 is not swallowed.
    app.self_install = Some(crate::update_watch::SelfInstall::preloaded(&[]));
    let _ = app.handle_key(key(KeyCode::F(9), KeyModifiers::NONE));
    assert!(!marked(&app), "F9 removed it again: {}", app.status);

    // The rebuild landed: F9 still does not relaunch.
    app.self_install = None;
    app.update_status = UpdateStatus::Ready;
    let _ = app.handle_key(key(KeyCode::F(9), KeyModifiers::NONE));
    assert!(marked(&app), "{}", app.status);
    assert!(
        !app.pending_reexec && !app.quit,
        "F9 never relaunches croft"
    );
}

#[test]
fn bare_f10_reaches_the_shell_when_terminal_is_focused_with_no_debug_session() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    // A pane that prints back the raw bytes it reads: F10 must arrive as
    // \x1b[21~, which `cat -v` renders as ^[[21~. That sentinel never appears
    // in the script text, so the echoed run-label header cannot fake a pass.
    let script = "stty raw -echo; dd bs=1 count=5 2>/dev/null | cat -v; sleep 60";
    app.terminals[0] = crate::widgets::terminal::PtyTerminal::new_running(
        "/bin/sh",
        &[String::from("-c"), String::from(script)],
        tmp.path(),
    )
    .unwrap();
    app.focus_pane(Pane::Terminal);
    let _ = app.handle_key(key(KeyCode::F(10), KeyModifiers::NONE));
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "F10 to reach the PTY rather than being swallowed",
        || {
            app.terminals[0]
                .grid_lines()
                .0
                .iter()
                .any(|l| l.contains("^[[21~"))
        },
    );
}

#[test]
fn debug_a_cargo_test_builds_off_the_ui_thread() {
    // A cold `cargo test --no-run` takes minutes; running it on the UI
    // thread froze the whole TUI (no keys, no redraw, no PTY pumping, no
    // cancel) and the "Building…" status could never even paint before the
    // launch overwrote it. The request must return immediately and the
    // result arrive through the tick drain.
    let tmp = tempfile::tempdir().unwrap();
    // A Cargo project cargo rejects instantly (no src/), so the background
    // build fails fast and deterministically.
    std::fs::write(
        tmp.path().join("Cargo.toml"),
        "[package]\nname = \"x\"\nversion = \"0.0.0\"\n",
    )
    .unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.start_test_binary_build(tmp.path().to_path_buf(), String::from("my_case"), None);
    assert_eq!(
        app.status, "Building test binary for my_case",
        "the request returns with the progress status showing"
    );
    // A second request while one is pending is refused, not stacked.
    app.start_test_binary_build(tmp.path().to_path_buf(), String::from("other"), None);
    assert_eq!(app.status, "A test binary is already building");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !app.drain_pending_test_debug() {
        assert!(
            std::time::Instant::now() < deadline,
            "the build result never arrived through the drain"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        app.status.starts_with("Test build failed"),
        "a broken crate surfaces the build error, got: {}",
        app.status
    );
    assert!(
        app.pending_test_debug.is_none(),
        "the pending slot frees for the next request"
    );
}

#[test]
fn add_watch_via_the_palette_prompt_then_clear_all() {
    use crate::widgets::input_prompt::InputPurpose;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.run_command(crate::widgets::command_palette::Command::DebugAddWatch);
    let prompt = app
        .input_prompt
        .as_ref()
        .expect("Debug: Add Watch Expression must open an input prompt");
    assert_eq!(prompt.purpose, InputPurpose::AddWatch);
    append_and_submit_prompt(&mut app, "len(cart)");
    assert!(app.input_prompt.is_none(), "submitting closes the prompt");
    assert_eq!(app.watch_exprs, vec!["len(cart)"]);
    assert!(app.status.contains("Watching len(cart)"));

    // Duplicates are refused silently, whitespace trimmed.
    app.add_watch_expression(String::from("  len(cart)  "));
    assert_eq!(app.watch_exprs.len(), 1, "no duplicate watches");

    app.add_watch_expression(String::from("t"));
    app.watch_vals
        .insert(String::from("t"), (String::from("9.99"), true));
    app.remove_watch_expression(0);
    assert_eq!(
        app.watch_exprs,
        vec!["t"],
        "removal is by display index, later rows keep their values"
    );
    assert!(app.watch_vals.contains_key("t"));

    app.run_command(crate::widgets::command_palette::Command::DebugClearWatch);
    assert!(app.watch_exprs.is_empty() && app.watch_vals.is_empty());
    assert!(app.status.contains("Removed 1 watch expression"));
}

/// #250: the debug config picker lists active-file, launch configs, and Add
/// Configuration, surfaces unsupported adapter types cleanly, resets to active
/// file when chosen, and the config row counts both configurations and
/// compounds (including compounds-only workspaces).
#[test]
fn debug_config_picker_and_row_count_configs_and_compounds() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join(".vscode")).unwrap();
    std::fs::write(
        tmp.path().join(".vscode/launch.json"),
        r#"{ "configurations": [
            { "name": "API", "type": "python", "request": "launch", "program": "api.py" },
            { "name": "Javan", "type": "java", "program": "Main.java" }
        ]}"#,
    )
    .unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.open_debug_config_picker();
    let picker = app.list_picker.as_ref().expect("picker open");
    assert_eq!(
        picker.rows.len(),
        4,
        "zero-config entry + the two configs + Add Configuration"
    );
    assert!(picker.rows[0].label.contains("active file"));
    assert!(picker.rows[1].label.contains("API"));

    app.list_picker.as_mut().unwrap().selected = 2;
    app.confirm_list_picker();
    assert_eq!(app.selected_debug_config.as_deref(), Some("Javan"));
    assert!(
        app.run_debug.feedback_is_error,
        "unsupported type is an error: {:?}",
        app.run_debug.feedback
    );
    assert!(
        app.status.contains("unsupported type \"java\""),
        "{}",
        app.status
    );

    app.open_debug_config_picker();
    app.list_picker.as_mut().unwrap().selected = 0;
    app.confirm_list_picker();
    assert_eq!(app.selected_debug_config, None);

    // Config row counts configurations + compounds, and stays visible in a
    // compounds-only workspace.
    let mixed = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(mixed.path().join(".croft")).unwrap();
    std::fs::write(
        mixed.path().join(".croft/launch.json"),
        r#"{"configurations":[{"name":"Server","type":"python","program":"s.py"}],
            "compounds":[{"name":"Full Stack","configurations":["Server"]}]}"#,
    )
    .unwrap();
    let mut app = App::new(mixed.path().to_path_buf()).unwrap();
    app.refresh_run_debug();
    assert_eq!(app.run_debug.config_count, 2);

    let only = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(only.path().join(".croft")).unwrap();
    std::fs::write(
        only.path().join(".croft/launch.json"),
        r#"{"configurations":[],
            "compounds":[{"name":"Orphan","configurations":["Nothing"]}]}"#,
    )
    .unwrap();
    let mut app2 = App::new(only.path().to_path_buf()).unwrap();
    app2.refresh_run_debug();
    assert_eq!(
        app2.run_debug.config_count, 1,
        "a compounds-only workspace must still get a config row"
    );
}

/// Two workspaces, each with one launch.json configuration of its own and,
/// in the first, a compound over it.
fn two_workspaces_with_launch_configs() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
    for (dir, launch) in [
        (
            &a,
            r#"{"configurations":[{"name":"Run API","type":"python","program":"a.py"}],
                "compounds":[{"name":"Stack","configurations":["Run API"]}]}"#,
        ),
        (
            &b,
            r#"[ { "name": "Serve", "type": "python", "program": "b.py" } ]"#,
        ),
    ] {
        std::fs::create_dir_all(dir.join(".croft")).unwrap();
        std::fs::write(dir.join(".croft/launch.json"), launch).unwrap();
    }
    (tmp, a, b)
}

/// #2902: `refresh_run_debug` syncs the config row, and switching workspaces
/// forgets any picked configuration or compound and immediately recounts
/// entries when Run and Debug is already shown.
#[test]
fn workspace_switch_clears_picked_debug_target_and_recounts_entries() {
    let (_tmp, a, b) = two_workspaces_with_launch_configs();

    // 1. Picked launch configuration is synced and forgotten on switch.
    let mut app = App::new(a.clone()).unwrap();
    app.selected_debug_config = Some(String::from("Run API"));
    app.refresh_run_debug();
    assert_eq!(app.run_debug.config_count, 2);
    assert_eq!(app.run_debug.selected_config.as_deref(), Some("Run API"));
    app.change_workspace_root(b.clone());
    app.settle_workspace_load();
    assert_eq!(app.selected_debug_config, None);
    assert_eq!(app.run_debug.selected_config, None, "before any refresh");
    app.refresh_run_debug();
    assert_eq!(app.run_debug.selected_config, None);
    assert_eq!(app.run_debug.config_count, 1);

    // 2. Picked compound is forgotten on switch too.
    let mut app = App::new(a.clone()).unwrap();
    app.selected_debug_compound = Some(String::from("Stack"));
    app.refresh_run_debug();
    assert_eq!(app.run_debug.selected_config.as_deref(), Some("Stack"));
    app.change_workspace_root(b.clone());
    app.settle_workspace_load();
    app.refresh_run_debug();
    assert_eq!(app.selected_debug_compound, None);
    assert_eq!(app.run_debug.selected_config, None);

    // 3. Switching while Run and Debug is shown immediately updates the count.
    let mut app = App::new(a).unwrap();
    app.set_sidebar_view(SidebarView::RunDebug);
    assert_eq!(app.run_debug.config_count, 2);
    app.change_workspace_root(b);
    app.settle_workspace_load();
    assert_eq!(app.run_debug.config_count, 1);
    assert_eq!(app.run_debug.selected_config, None);
}

/// Compound launch reports only sessions that actually started (never
/// "showing ?"), and preserves the name and reason of any member skipped for
/// declaring its own `preLaunchTask`.
#[test]
fn compound_launch_reports_failed_and_task_skipped_members_accurately() {
    // 1. Unresolvable member never joins the live set and is not counted as started (6597c04).
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join(".vscode")).unwrap();
    std::fs::write(
        tmp.path().join(".vscode/launch.json"),
        r#"{ "configurations": [
            { "name": "Server", "type": "python", "request": "launch", "program": "s.py" },
            { "name": "Broken", "type": "no-such-debugger", "request": "launch", "program": "b.py" },
            { "name": "Client", "type": "python", "request": "launch", "program": "c.py",
              "preLaunchTask": "build-client" }
        ],
        "compounds": [
            { "name": "Mixed", "configurations": ["Server", "Broken"] },
            { "name": "Pair", "configurations": ["Server", "Client"] }
        ]}"#,
    )
    .unwrap();
    let start_mixed = |tooling: std::sync::Arc<dyn crate::dap::install::DebugTooling>| {
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.debug.tooling = tooling;
        pick_debug_row(&mut app, "Mixed");
        let live = app.debug.sessions.names();
        let reported = app
            .run_debug
            .feedback
            .clone()
            .unwrap_or_else(|| app.status.clone());
        (live, reported)
    };
    let missing_adapter = crate::dap::install::Ready::Python(tmp.path().join("no-such-python"));
    let (live, reported) = start_mixed(std::sync::Arc::new(HeldTooling {
        release: std::sync::Mutex::new(std::sync::mpsc::channel().1),
        ready: std::sync::Mutex::new(Some(missing_adapter.clone())),
        will_be: missing_adapter.clone(),
        fail: None,
        prepared: std::sync::atomic::AtomicUsize::new(0),
        looks_ready_early: std::sync::atomic::AtomicBool::new(false),
        rust_asked: std::sync::Mutex::new(Vec::new()),
    }));
    assert!(live.is_empty(), "neither member can start: {live:?}");
    assert!(
        reported.contains("started no sessions"),
        "an empty set is reported as empty, never as live sessions: {reported}"
    );
    assert!(
        !reported.contains("showing ?"),
        "no session is described that cannot be named: {reported}"
    );

    let (release, held) = std::sync::mpsc::channel();
    let (live, reported) = start_mixed(std::sync::Arc::new(HeldTooling {
        release: std::sync::Mutex::new(held),
        ready: std::sync::Mutex::new(None),
        will_be: missing_adapter,
        fail: None,
        prepared: std::sync::atomic::AtomicUsize::new(0),
        looks_ready_early: std::sync::atomic::AtomicBool::new(false),
        rust_asked: std::sync::Mutex::new(Vec::new()),
    }));
    drop(release);
    assert!(
        !live.contains(&"Broken".to_string()),
        "the unresolvable member never joins the set: {live:?}"
    );
    assert!(live.is_empty(), "nothing has started yet: {live:?}");
    assert!(
        reported.contains("setting up the debugger for Server"),
        "the waiting member is named: {reported}"
    );
    assert!(
        !reported.contains("of 2") && !reported.contains("showing ?"),
        "no session is counted or described before one exists: {reported}"
    );

    // 2. Member skipped for its own preLaunchTask stays named in surviving feedback.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    pick_debug_row(&mut app, "Pair");
    let reported = app
        .run_debug
        .feedback
        .clone()
        .unwrap_or_else(|| app.status.clone());
    assert!(
        reported.contains("Client") && reported.contains("preLaunchTask"),
        "the skipped member and reason stay named: {reported}"
    );
    assert!(
        !app.debug.sessions.names().contains(&"Client".to_string()),
        "the skipped member is not running: {:?}",
        app.debug.sessions.names()
    );
    app.debug_stop();
}

/// #310 defers compounds that need SEVERAL debug sessions at once. A compound
/// naming ONE configuration needs exactly one session, which croft has run
/// since #250 — so refusing it cites a limitation that does not apply and
/// tells the user something false about their own launch.json.
///
/// `parse_compounds` rejects only an EMPTY member list, so a one-member
/// compound parses and reaches the launch site, where the `Ok(_)` arm reports
/// the #310 message without ever consulting `configurations.len()`. This is a
/// relocated-decision leftover: the member list is resolved, then the arm that
/// consumes it answers a question about session count without reading it.
#[test]
fn a_single_member_compound_launches_rather_than_citing_the_multi_session_limit() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join(".vscode")).unwrap();
    std::fs::write(
        tmp.path().join(".vscode/launch.json"),
        r#"{ "configurations": [
            { "name": "Server", "type": "python", "request": "launch", "program": "s.py" },
            { "name": "Client", "type": "python", "request": "launch", "program": "c.py" }
        ],
        "compounds": [
            { "name": "Just Server", "configurations": ["Server"] },
            { "name": "Both", "configurations": ["Server", "Client"] },
            { "name": "Tasked", "configurations": ["Server"], "preLaunchTask": "build" }
        ]}"#,
    )
    .unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    // The debugger tooling is pinned rather than read from this machine:
    // `~/.croft/debug-venv` is built in the background by whichever test
    // first asks for it (#2803), so with the machine's tooling a member could
    // fail, start, or wait for that build depending on the order the suite
    // ran in, and the waiting case matched neither branch below. Pinned to a
    // Python adapter that cannot run, every member fails to start, so the
    // report must say no session started.
    let missing_adapter = crate::dap::install::Ready::Python(tmp.path().join("no-such-python"));
    app.debug.tooling = std::sync::Arc::new(HeldTooling {
        release: std::sync::Mutex::new(std::sync::mpsc::channel().1),
        ready: std::sync::Mutex::new(Some(missing_adapter.clone())),
        will_be: missing_adapter,
        fail: None,
        prepared: std::sync::atomic::AtomicUsize::new(0),
        looks_ready_early: std::sync::atomic::AtomicBool::new(false),
        rust_asked: std::sync::Mutex::new(Vec::new()),
    });

    pick_debug_row(&mut app, "Just Server");
    assert!(
        !app.status.contains("#310"),
        "a one-member compound needs ONE session, so the multi-session \
         deferral does not apply to it: {}",
        app.status
    );
    // #567: it selects the COMPOUND, not its member.
    assert_eq!(app.selected_debug_compound.as_deref(), Some("Just Server"));
    assert_eq!(app.selected_debug_config, None);
    if let Some(feedback) = app.run_debug.feedback.as_deref() {
        assert!(
            !feedback.contains("#310") && !feedback.contains("several debug sessions"),
            "a one-member compound must not be refused for needing several sessions: {feedback}"
        );
    }

    pick_debug_row(&mut app, "Both");
    let live = app.debug.sessions.names();
    if live.is_empty() {
        assert!(
            app.status.contains("started no sessions"),
            "no adapter: the compound says so rather than claiming sessions: {}",
            app.status
        );
    } else {
        assert_eq!(
            live,
            vec!["Server", "Client"],
            "with an adapter, both members run in launch.json order: {}",
            app.status
        );
        assert_eq!(
            app.debug.sessions.focused_name(),
            Some("Server"),
            "the FIRST member takes focus"
        );
        assert!(
            app.status.contains(&format!("{} session(s)", live.len())),
            "the count names the sessions that exist: {}",
            app.status
        );
        assert!(
            !app.status.contains("showing ?"),
            "and the focused session is identified: {}",
            app.status
        );
    }
    assert!(
        !app.status.contains("#310"),
        "and no longer defers to the session limit: {}",
        app.status
    );
    app.debug_stop();

    // #318: missing compound preLaunchTask names the missing task and cites no #318.
    let mut fresh = App::new(tmp.path().to_path_buf()).unwrap();
    pick_debug_row(&mut fresh, "Tasked");
    assert!(
        fresh.status.contains("\"build\" not found"),
        "{}",
        fresh.status
    );
    assert!(!fresh.status.contains("#318"), "{}", fresh.status);
    assert!(fresh.pending_debug_launch.is_none());
    assert!(fresh.debug.sessions.is_empty());
}

/// #318: a compound's `preLaunchTask` parks the launch until it exits 0, then
/// chains into the member's own `preLaunchTask` (aborting on non-zero exit),
/// while malformed `presentation.hidden` is refused naming the sub-key (and
/// all members for a multi-member compound).
#[test]
fn compound_pre_launch_task_parks_chains_member_task_and_refuses_malformed_presentation() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join(".vscode")).unwrap();
    std::fs::write(
        tmp.path().join(".vscode/tasks.json"),
        r#"{ "version": "2.0.0", "tasks": [
            { "label": "compound-build", "type": "shell", "command": "true 1" },
            { "label": "member-build", "type": "shell", "command": "true 2" }
        ]}"#,
    )
    .unwrap();
    std::fs::write(
        tmp.path().join(".vscode/launch.json"),
        r#"{ "configurations": [
            { "name": "Server", "type": "python", "request": "launch",
              "program": "s.py", "preLaunchTask": "member-build" },
            { "name": "Client", "type": "python", "request": "launch", "program": "c.py" }
        ],
        "compounds": [
            { "name": "Tasked", "configurations": ["Server"], "preLaunchTask": "compound-build" },
            { "name": "Presented", "configurations": ["Server"],
              "presentation": { "hidden": "true" } },
            { "name": "PresentedPair", "configurations": ["Server", "Client"],
              "presentation": { "hidden": "true" } }
        ]}"#,
    )
    .unwrap();

    // 1. Compound preLaunchTask parks, then chains into member's preLaunchTask,
    //    and non-zero exit aborts instead of launching.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    pick_debug_row(&mut app, "Tasked");
    assert!(
        !app.run_debug.feedback_is_error,
        "progress, not a refusal: {:?}",
        app.run_debug.feedback
    );
    assert!(
        app.status.contains("compound-build") && app.status.contains("exits 0"),
        "{}",
        app.status
    );
    assert!(app.debug.sessions.is_empty());
    let parked = app
        .pending_debug_launch
        .take()
        .expect("the compound's task parked the launch");

    app.resume_pending_launch(Some(0), parked.step);
    let second = app
        .pending_debug_launch
        .as_ref()
        .expect("the member's own preLaunchTask parks in turn");
    assert!(app.status.contains("member-build"), "{}", app.status);
    assert!(!app.run_debug.feedback_is_error);
    assert!(matches!(
        second.step,
        crate::app::PendingLaunchStep::Resolved(_)
    ));

    let second = app.pending_debug_launch.take().expect("still parked");
    app.resume_pending_launch(Some(1), second.step);
    assert!(
        app.run_debug.feedback_is_error && app.status.contains("exited 1"),
        "a non-zero task aborts the launch: {}",
        app.status
    );
    assert!(app.debug.sessions.is_empty());

    // 2. Malformed presentation.hidden refuses with the qualified sub-key.
    let mut fresh = App::new(tmp.path().to_path_buf()).unwrap();
    pick_debug_row(&mut fresh, "Presented");
    assert!(fresh.run_debug.feedback_is_error);
    assert!(
        fresh.status.contains("presentation.hidden"),
        "{}",
        fresh.status
    );
    assert!(
        !fresh
            .status
            .replace("presentation.hidden", "")
            .contains("presentation"),
        "parent named only in qualified path: {}",
        fresh.status
    );
    assert!(!fresh.status.contains("preLaunchTask"), "{}", fresh.status);
    assert!(fresh.pending_debug_launch.is_none() && fresh.debug.sessions.is_empty());

    // 3. Same refusal on a multi-member compound names every member.
    let mut pair = App::new(tmp.path().to_path_buf()).unwrap();
    pick_debug_row(&mut pair, "PresentedPair");
    assert!(pair.run_debug.feedback_is_error);
    assert!(
        pair.status.contains("Server") && pair.status.contains("Client"),
        "{}",
        pair.status
    );
    assert!(pair.debug.sessions.is_empty());
}

/// #1412: a preLaunchTask written the way VS Code labels auto-detected
/// tasks (`npm: build`, `tsc: build - tsconfig.json`) runs the task croft
/// detected, with no tasks.json; a label that names nothing still refuses,
/// and suggests the near match.
#[test]
fn a_pre_launch_task_with_a_vs_code_label_runs_the_detected_task() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path();
    std::fs::write(
        p.join("package.json"),
        r#"{ "name": "ts1", "scripts": { "build": "tsc" } }"#,
    )
    .unwrap();
    std::fs::write(p.join("tsconfig.json"), "{}").unwrap();
    std::fs::create_dir_all(p.join(".vscode")).unwrap();
    std::fs::write(
        p.join(".vscode/launch.json"),
        r#"{ "configurations": [
            { "type": "node", "request": "launch", "name": "Npm",
              "program": "${workspaceFolder}/dist/main.js", "preLaunchTask": "npm: build" },
            { "type": "node", "request": "launch", "name": "Tsc",
              "program": "${workspaceFolder}/dist/main.js", "preLaunchTask": "tsc: build - tsconfig.json" },
            { "type": "node", "request": "launch", "name": "Bare",
              "program": "${workspaceFolder}/dist/main.js", "preLaunchTask": "build" }
        ]}"#,
    )
    .unwrap();
    let launch = |name: &str| {
        let mut app = App::new(p.to_path_buf()).unwrap();
        let cfg = crate::dap::configs::discover_configs(p)
            .into_iter()
            .find(|c| c.name == name)
            .unwrap();
        app.launch_debug_config(&cfg);
        app
    };
    let app = launch("Npm");
    assert_eq!(
        app.pending_debug_launch
            .as_ref()
            .map(|l| l.command.as_str()),
        Some("npm run build"),
        "{}",
        app.status
    );
    let app = launch("Tsc");
    assert_eq!(
        app.pending_debug_launch
            .as_ref()
            .map(|l| l.command.as_str()),
        Some("tsc -p tsconfig.json"),
        "{}",
        app.status
    );
    let app = launch("Bare");
    assert!(app.pending_debug_launch.is_none());
    assert!(
        app.status
            .contains("preLaunchTask \"build\" not found (did you mean \"npm run build\"?)"),
        "{}",
        app.status
    );
}

/// #1541: a workspace whose launch config waits on a `watch` task, as the
/// usual TypeScript setup does. The stand-in watcher prints tsc's watch
/// banners around `build`'s lines and then keeps running, as `tsc --watch`
/// does. The config debugs a program that is not there, so a launch that
/// went ahead is told apart by its "does not exist" error.
fn watch_task_workspace(background: bool, build: &str) -> (tempfile::TempDir, App) {
    let script = format!(
        "sleep 1; echo 'Starting compilation in watch mode...'; {build} echo 'Found 0 errors. Watching for file changes.'; sleep 30"
    );
    watch_task_workspace_with(background, &script, serde_json::json!("$tsc-watch"))
}

/// [`watch_task_workspace`] with the watcher's whole script and matcher.
fn watch_task_workspace_with(
    background: bool,
    script: &str,
    matcher: serde_json::Value,
) -> (tempfile::TempDir, App) {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join(".vscode")).unwrap();
    let task = serde_json::json!({
        "version": "2.0.0",
        "tasks": [{
            "label": "watch", "type": "shell", "command": "sh", "args": ["-c", script],
            "isBackground": background, "problemMatcher": matcher
        }]
    });
    std::fs::write(tmp.path().join(".vscode/tasks.json"), task.to_string()).unwrap();
    std::fs::write(
        tmp.path().join(".vscode/launch.json"),
        r#"{ "configurations": [ { "name": "Built", "type": "lldb", "request": "launch",
             "program": "/nope/bin", "preLaunchTask": "watch" } ] }"#,
    )
    .unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    pick_debug_row(&mut app, "Built");
    (tmp, app)
}

/// #1541: a background watch `preLaunchTask` launches once its first build
/// ends cleanly (leaving the watcher pane open), and an `activeOnStart`
/// watcher launches on its first `endsPattern` without a `beginsPattern`.
#[test]
fn watch_pre_launch_task_launches_on_clean_first_build_and_active_on_start() {
    // 1. Standard `$tsc-watch` first build settles the launch while watcher stays open.
    let (_tmp, mut app) = watch_task_workspace(true, "");
    assert!(app.pending_debug_launch.is_some(), "{}", app.status);
    assert!(
        app.status.contains("when its first build ends"),
        "{}",
        app.status
    );
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE * 4,
        "the watcher's first build to settle the launch",
        || {
            app.drain_terminal_bells();
            app.pending_debug_launch.is_none()
        },
    );
    assert!(
        app.status.contains("program /nope/bin does not exist"),
        "the launch went ahead: {}",
        app.status
    );
    assert!(
        app.terminals.iter().any(|t| t.label().contains("watch")),
        "the watcher's pane is left open"
    );

    // 2. `activeOnStart` background matcher settles on its first end banner.
    let (_tmp, mut app) = watch_task_workspace_with(
        true,
        "echo 'Found 0 errors. Watching for file changes.'; sleep 300",
        serde_json::json!({
            "base": "$tsc",
            "background": {
                "activeOnStart": true,
                "beginsPattern": "^File change detected",
                "endsPattern": "Watching for file changes\\."
            }
        }),
    );
    assert!(
        app.status.contains("when its first build ends"),
        "{}",
        app.status
    );
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE * 4,
        "the watcher's first build end to settle the launch",
        || {
            app.drain_terminal_bells();
            app.pending_debug_launch.is_none()
        },
    );
    assert!(
        app.status.contains("program /nope/bin does not exist"),
        "the launch went ahead: {}",
        app.status
    );
}

/// #1541: `PreLaunchWait::of` classifies tasks by `isBackground` + matcher,
/// a watch first build with errors blocks launching, and a non-background task
/// still waits for process exit even after diagnostics arrive.
#[test]
fn watch_pre_launch_task_blocks_on_errors_and_ordinary_task_waits_for_exit() {
    // 1. PreLaunchWait classification matrix.
    let task = |background: bool, matcher: Option<serde_json::Value>| crate::tasks::Task {
        label: String::from("t"),
        command: String::from("t"),
        source: String::from("tasks.json"),
        is_build: false,
        is_default: false,
        problem_matcher: matcher,
        runs_pytest: false,
        is_background: background,
        vscode: None,
    };
    let watch = Some(serde_json::json!("$tsc-watch"));
    for (bg, matcher, expected) in [
        (false, watch.clone(), PreLaunchWait::Exit),
        (true, watch, PreLaunchWait::FirstBuild),
        (
            true,
            Some(serde_json::json!("$tsc")),
            PreLaunchWait::Untracked,
        ),
        (true, None, PreLaunchWait::Untracked),
        (false, None, PreLaunchWait::Exit),
    ] {
        assert_eq!(PreLaunchWait::of(&task(bg, matcher)), expected);
    }

    // 2. Watch first build with errors aborts without launching.
    let err_line = r#"echo "src/index.ts(1,5): error TS2322: Type 'string' is not assignable to type 'number'.";"#;
    let (_tmp, mut app) = watch_task_workspace(true, err_line);
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE * 4,
        "the watcher's first build to settle the launch",
        || {
            app.drain_terminal_bells();
            app.pending_debug_launch.is_none()
        },
    );
    assert!(app.run_debug.feedback_is_error);
    assert!(
        app.status.contains("finished with 1 error"),
        "{}",
        app.status
    );
    assert!(!app.status.contains("does not exist"), "{}", app.status);

    // 3. Ordinary (non-background) task stays parked waiting for exit.
    let (_tmp, mut app) = watch_task_workspace(false, err_line);
    assert!(app.status.contains("when it exits 0"), "{}", app.status);
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE * 4,
        "the watcher's build to reach PROBLEMS",
        || {
            app.drain_terminal_bells();
            !app.build_diagnostics.is_empty()
        },
    );
    assert!(
        app.pending_debug_launch.is_some(),
        "still waiting: {}",
        app.status
    );
    assert!(
        !app.run_debug.feedback_is_error,
        "{:?}",
        app.run_debug.feedback
    );
}

/// #373: "Debug This Test" breaks where the test last failed, without the
/// user setting a breakpoint — and takes that breakpoint back out when the
/// session ends, so it never outlives the run that asked for it.
#[test]
fn debugging_a_test_breaks_at_its_last_failure_and_cleans_up_after() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join("src")).unwrap();
    let src = tmp.path().join("src/lib.rs");
    std::fs::write(&src, "fn a() {}\nfn b() {}\nassert!(false);\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    // The runner's output for a failing test, as it reaches the channel.
    crate::output::clear(crate::output::CHANNEL_TESTS);
    for line in [
        "---- tests::adds stdout ----",
        "thread 'tests::adds' panicked at src/lib.rs:3:5:",
        "assertion failed: false",
    ] {
        crate::output::push(
            crate::output::CHANNEL_TESTS,
            crate::output::OutputLevel::Info,
            line,
        );
    }

    let site = app
        .failure_site_of("tests::adds")
        .expect("the panic line names a place in the user's own code");
    assert_eq!(site.line, 3);
    assert_eq!(site.resolve(tmp.path()), Some((src.clone(), 3)));

    // Arming sets the breakpoint and says where.
    assert!(app.editor.breakpoints.is_empty());
    app.arm_failure_breakpoint("tests::adds", tmp.path());
    assert_eq!(
        app.editor.breakpoints.get(&src).map(|l| l.contains(&3)),
        Some(true),
        "the assertion's line carries a breakpoint the user never set"
    );
    assert!(app.capture_session_state().breakpoints.is_empty());
    // The note rides on whichever launch message the user actually sees:
    // setting it as the status here would be overwritten moments later.
    assert!(
        app.with_failure_note(String::from("Building"))
            .contains("breaking at lib.rs:3 where it last failed"),
        "{}",
        app.with_failure_note(String::from("Building"))
    );

    // Disarming takes back exactly that one, leaving no empty entry, and
    // drops the note with it.
    app.disarm_failure_breakpoint();
    assert_eq!(app.with_failure_note(String::from("Building")), "Building");
    assert!(
        app.editor.breakpoints.is_empty(),
        "the temporary breakpoint does not outlive its session"
    );

    // A breakpoint the USER set at the same line is theirs: arming must not
    // adopt it, and disarming must not delete their work.
    app.editor
        .breakpoints
        .entry(src.clone())
        .or_default()
        .insert(3);
    app.arm_failure_breakpoint("tests::adds", tmp.path());
    app.disarm_failure_breakpoint();
    assert_eq!(
        app.editor.breakpoints.get(&src).map(|l| l.contains(&3)),
        Some(true),
        "the user's own breakpoint survives a debug session that shared its line"
    );
    app.editor.breakpoints.clear();

    // A failure in a dependency names nothing actionable, so nothing is set.
    crate::output::clear(crate::output::CHANNEL_TESTS);
    for line in [
        "---- tests::deps stdout ----",
        "thread 'tests::deps' panicked at /Users/me/.cargo/registry/src/x-1.0/lib.rs:9:1:",
    ] {
        crate::output::push(
            crate::output::CHANNEL_TESTS,
            crate::output::OutputLevel::Info,
            line,
        );
    }
    assert!(app.failure_site_of("tests::deps").is_none());
    app.arm_failure_breakpoint("tests::deps", tmp.path());
    assert!(
        app.editor.breakpoints.is_empty(),
        "a location inside a dependency is not offered as a breakpoint"
    );

    // The palette carries the command that reaches all of this.
    assert!(
        crate::widgets::command_palette::ALL_COMMANDS
            .contains(&crate::widgets::command_palette::Command::DebugTestAtCursor)
    );
}

/// #318: `presentation.hidden` excludes both configurations and compounds from
/// `config_count` and the picker (and unhiding restores them), while
/// `presentation.order` and hiding preserve each remaining row's original
/// unsorted index / `compound:{i}` id.
#[test]
fn launch_presentation_hidden_and_order_filter_and_preserve_row_ids() {
    // 1. Hidden configuration and hidden compound leave both count and picker;
    //    unhiding the compound restores it.
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join(".croft")).unwrap();
    std::fs::write(
        tmp.path().join(".croft/launch.json"),
        r#"{
          "configurations": [
            { "name": "Shown", "type": "lldb", "request": "launch", "program": "/bin/ls" },
            { "name": "Hid", "type": "lldb", "request": "launch", "program": "/bin/ls",
              "presentation": { "hidden": true } }
          ],
          "compounds": [
            { "name": "OnlyHidden", "configurations": ["Shown"],
              "presentation": { "hidden": true } }
          ]
        }"#,
    )
    .unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.refresh_run_debug();
    assert_eq!(
        crate::dap::configs::discover_configs(tmp.path()).len(),
        2,
        "fixture: both configurations parse, so the count isolates hiding"
    );
    assert_eq!(
        app.run_debug.config_count, 1,
        "only the visible configuration counts; hidden config and hidden compound do not"
    );
    app.open_debug_config_picker();
    let picker = app.list_picker.as_ref().expect("the picker opened");
    let labels: Vec<String> = picker.rows.iter().map(|r| r.label.clone()).collect();
    assert!(labels.iter().any(|l| l.starts_with("Shown")), "{labels:?}");
    assert!(!labels.iter().any(|l| l.starts_with("Hid")), "{labels:?}");
    assert!(
        !picker.rows.iter().any(|r| r.id.starts_with("compound:")),
        "no compound rows: {:?}",
        picker.rows.iter().map(|r| &r.id).collect::<Vec<_>>()
    );

    // Unhiding the compound brings it into both the count and the picker.
    std::fs::write(
        tmp.path().join(".croft/launch.json"),
        r#"{
          "configurations": [
            { "name": "Shown", "type": "lldb", "request": "launch", "program": "/bin/ls" }
          ],
          "compounds": [
            { "name": "OnlyHidden", "configurations": ["Shown"],
              "presentation": { "hidden": false } }
          ]
        }"#,
    )
    .unwrap();
    let mut shown = App::new(tmp.path().to_path_buf()).unwrap();
    shown.refresh_run_debug();
    assert_eq!(shown.run_debug.config_count, 2);
    shown.open_debug_config_picker();
    assert!(
        shown
            .list_picker
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .any(|r| r.id.starts_with("compound:"))
    );

    // 2. Reordering configs via `presentation.order` and hiding a middle
    //    compound leave every row id pointing at its original unsorted index.
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join(".croft")).unwrap();
    std::fs::write(
        tmp.path().join(".croft/launch.json"),
        r#"{
          "configurations": [
            { "name": "First", "type": "lldb", "request": "launch", "program": "/bin/ls" },
            { "name": "Second", "type": "lldb", "request": "launch", "program": "/bin/ls" },
            { "name": "Last", "type": "lldb", "request": "launch", "program": "/bin/ls",
              "presentation": { "order": 1 } }
          ],
          "compounds": [
            { "name": "FirstC",  "configurations": ["First"] },
            { "name": "HiddenC", "configurations": ["First"], "presentation": { "hidden": true } },
            { "name": "ThirdC",  "configurations": ["First"] }
          ]
        }"#,
    )
    .unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.open_debug_config_picker();
    let rows: Vec<(String, String)> = app
        .list_picker
        .as_ref()
        .expect("the picker opened")
        .rows
        .iter()
        .map(|r| (r.id.clone(), r.label.clone()))
        .collect();
    let configs = crate::dap::configs::discover_configs(tmp.path());
    let cfg_rows: Vec<&(String, String)> = rows
        .iter()
        .filter(|(id, _)| id != "active" && id != "add" && !id.starts_with("compound:"))
        .collect();
    let ordered: Vec<&str> = cfg_rows
        .iter()
        .map(|(_, label)| label.split(' ').next().unwrap_or_default())
        .collect();
    assert_eq!(ordered, ["Last", "First", "Second"]);
    for (id, label) in cfg_rows {
        let idx: usize = id.parse().expect("a configuration row's id is its index");
        assert!(
            label.starts_with(&configs[idx].name),
            "row {id:?} says {label:?} but index {idx} is {:?}",
            configs[idx].name
        );
    }
    let compound_rows: Vec<&(String, String)> = rows
        .iter()
        .filter(|(id, _)| id.starts_with("compound:"))
        .collect();
    assert_eq!(compound_rows.len(), 2, "{compound_rows:?}");
    assert!(!compound_rows.iter().any(|(_, l)| l.contains("HiddenC")));
    assert_eq!(compound_rows[0].0, "compound:0");
    assert!(compound_rows[0].1.contains("FirstC"));
    assert_eq!(
        compound_rows[1].0, "compound:2",
        "ThirdC keeps index 2 across the hidden row, not 1"
    );
    assert!(compound_rows[1].1.contains("ThirdC"));
}

/// Pick the row of the open list picker whose id is `id`.
fn pick_row_id(app: &mut App, id: &str) {
    let picker = app.list_picker.as_mut().expect("a picker is open");
    picker.selected = picker
        .rows
        .iter()
        .position(|r| r.id == id)
        .unwrap_or_else(|| panic!("no row {id}"));
    app.confirm_list_picker();
}

/// Sets the open prompt's value to `value`, replacing whatever it holds,
/// and presses Enter. [`append_and_submit_prompt`] adds to the value
/// instead.
fn replace_and_submit_prompt(app: &mut App, value: &str) {
    app.input_prompt.as_mut().expect("a prompt is open").value = value.to_string();
    app.submit_input_prompt();
}

/// #250: Debug: Add Configuration… walks launch and attach fields from either
/// the picker or the command palette, retries invalid args/ports without
/// losing progress, and writes entries to `.croft/launch.json`.
#[test]
fn add_debug_configuration_wizard_writes_launch_and_attach_entries() {
    // 1. Python launch configuration via the picker's "add" row.
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.open_debug_config_picker();
    pick_row_id(&mut app, "add");
    pick_row_id(&mut app, "python");
    pick_row_id(&mut app, "launch");
    let prompt = app.input_prompt.as_ref().expect("the name is asked");
    assert_eq!(prompt.value, "Launch Python", "seeded with a name");
    replace_and_submit_prompt(&mut app, "Serve");
    assert_eq!(app.input_prompt.as_ref().unwrap().value, "${file}");
    replace_and_submit_prompt(&mut app, "${workspaceFolder}/api.py");
    replace_and_submit_prompt(&mut app, "--port \"80 00");
    assert!(app.status.contains("quote"), "{}", app.status);
    assert_eq!(
        app.input_prompt.as_ref().unwrap().value,
        "--port \"80 00",
        "the refused value is offered back to fix"
    );
    replace_and_submit_prompt(&mut app, "--port 8000");
    replace_and_submit_prompt(&mut app, "");
    replace_and_submit_prompt(&mut app, "DEBUG=1");
    replace_and_submit_prompt(&mut app, "");
    assert!(app.input_prompt.is_none(), "the draft is complete");
    assert!(app.status.contains("Added \"Serve\""), "{}", app.status);
    assert_eq!(app.selected_debug_config.as_deref(), Some("Serve"));
    let cfgs = crate::dap::configs::discover_configs(tmp.path());
    assert_eq!(cfgs.len(), 1);
    assert_eq!(cfgs[0].source, ".croft/launch.json");
    let written: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(tmp.path().join(".croft/launch.json")).unwrap(),
    )
    .unwrap();
    let entry = &written["configurations"][0];
    assert_eq!(entry["program"], "${workspaceFolder}/api.py");
    assert_eq!(entry["args"], serde_json::json!(["--port", "8000"]));
    assert_eq!(entry["env"]["DEBUG"], "1");
    assert!(entry.get("cwd").is_none() && entry.get("preLaunchTask").is_none());
    app.open_debug_config_picker();
    assert!(
        app.list_picker
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .any(|r| r.label.starts_with("Serve")),
        "and the picker lists it"
    );

    // 2. Node attach configuration via the command palette validates port.
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.run_command(crate::widgets::command_palette::Command::AddDebugConfig);
    pick_row_id(&mut app, "node");
    pick_row_id(&mut app, "attach");
    replace_and_submit_prompt(&mut app, "Web");
    replace_and_submit_prompt(&mut app, "nope");
    assert!(app.status.contains("Not a port"), "{}", app.status);
    replace_and_submit_prompt(&mut app, "9229");
    assert!(app.input_prompt.is_none());
    let cfgs = crate::dap::configs::discover_configs(tmp.path());
    assert_eq!(
        (cfgs.len(), cfgs[0].request),
        (1, crate::dap::configs::RequestKind::Attach)
    );
}

/// #1425: read the opened file, respect display names, and repeat a
/// selection from its own file even when another folder has that name.
#[test]
fn workspace_launch_picker_repeat_and_folder_tasks_follow_the_declaring_file() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let api = base.join("api");
    let web = base.join("web");
    let file = base.join("team.code-workspace");
    for root in [&api, &web] {
        std::fs::create_dir_all(root.join(".vscode")).unwrap();
        std::fs::write(
            root.join(".vscode/tasks.json"),
            r#"{"tasks":[{"label":"prepare","type":"shell","command":"true"}]}"#,
        )
        .unwrap();
    }
    std::fs::write(
        api.join(".vscode/launch.json"),
        r#"[{"name":"Serve","type":"primary-adapter"}]"#,
    )
    .unwrap();
    let web_launch = web.join(".vscode/launch.json");
    let web_configs = r#"{"configurations":[
        {"name":"Serve","type":"secondary-adapter"},
        {"name":"Worker","type":"debugpy","program":"${workspaceFolder}/worker.py","preLaunchTask":"prepare","postDebugTask":"cleanup"}
    ]}"#;
    std::fs::write(&web_launch, web_configs).unwrap();
    std::fs::write(
        &file,
        r#"{
        // The alias need not be the directory's basename.
        "folders":[{"path":"api"},{"path":"web","name":"Frontend"}],
        "launch":{
            "configurations":[
                {"name":"Workspace app","type":"debugpy","program":"${workspaceFolder:Frontend}/main.py","preLaunchTask":"prepare"},
                {"name":"Hidden","type":"debugpy","presentation":{"hidden":true}},
            ],
            "compounds":[{"name":"Web only","configurations":[{"folder":"Frontend","name":"Worker"}]}],
        }
    }"#,
    )
    .unwrap();

    let mut app = App::new(base.clone()).unwrap();
    app.open_workspace_file(&file);
    app.settle_workspace_load();
    app.refresh_run_debug();
    assert_eq!(app.run_debug.config_count, 5);
    app.open_debug_config_picker();
    let rows = &app.list_picker.as_ref().unwrap().rows;
    assert_eq!(rows.len(), 7);
    assert!(
        rows.iter().any(
            |r| r.label.starts_with("Workspace app") && r.label.contains("team.code-workspace")
        )
    );
    assert!(
        rows.iter()
            .any(|r| r.label.starts_with("Web only") && r.label.contains("team.code-workspace"))
    );
    assert!(
        rows.iter()
            .any(|r| r.label.contains("Frontend/.vscode/launch.json"))
    );
    assert!(!rows.iter().any(|r| r.label.contains("Hidden")));
    let index = rows
        .iter()
        .position(|r| r.label.contains("secondary-adapter"))
        .unwrap();
    app.list_picker.as_mut().unwrap().selected = index;
    app.confirm_list_picker();
    assert!(app.status.contains("secondary-adapter"), "{}", app.status);

    std::fs::write(
        &web_launch,
        web_configs.replace("secondary-adapter", "edited-adapter"),
    )
    .unwrap();
    app.start_selected_debug();
    assert!(app.status.contains("edited-adapter"), "{}", app.status);
    pick_debug_row(&mut app, "Workspace app");
    let PendingLaunchStep::Resolved(rc) = &app.pending_debug_launch.as_ref().unwrap().step else {
        panic!("workspace app")
    };
    assert_eq!(rc.program.as_deref(), web.join("main.py").to_str());
    assert_eq!(rc.cwd.as_deref(), Some(api.as_path()));

    pick_debug_row(&mut app, "Web only");
    let PendingLaunchStep::Resolved(rc) = &app.pending_debug_launch.as_ref().unwrap().step else {
        panic!("web worker")
    };
    assert_eq!(rc.program.as_deref(), web.join("worker.py").to_str());
    assert_eq!(rc.cwd.as_deref(), Some(web.as_path()));
    assert_eq!(
        app.debug.post_tasks,
        [(web.clone(), String::from("cleanup"))]
    );

    // Re-reading the workspace drops a removed definition. A normal
    // directory switch also forgets all workspace-file metadata.
    std::fs::write(&file, r#"{"folders":[{"path":"api"},{"path":"web"}]}"#).unwrap();
    app.refresh_run_debug();
    assert_eq!(app.run_debug.config_count, 3);
    app.change_workspace_root(web.clone());
    app.settle_workspace_load();
    assert!(app.workspace_file.is_none());
    assert!(app.selected_debug_compound.is_none());
    assert!(app.debug.selected_origin.is_none());
}

/// #1425, #1414: in a multi-root workspace, a compound member naming another
/// folder resolves its program and `preLaunchTask` in that folder, and a
/// parked JS launch keeps the workspace folder it was resolved against even if
/// the active editor moves to another root while its task runs.
#[test]
fn multi_root_parked_launches_keep_their_folder_for_compounds_and_js() {
    use crate::dap::configs;

    // 1. Compound member from another folder launches from that folder (#1425).
    let tmp = tempfile::tempdir().unwrap();
    let api = tmp.path().join("api");
    let web = tmp.path().join("web");
    for d in [&api, &web] {
        std::fs::create_dir_all(d.join(".vscode")).unwrap();
    }
    std::fs::write(
        api.join(".vscode/launch.json"),
        r#"{ "configurations": [
            { "name": "Run api", "type": "python", "request": "launch", "program": "${workspaceFolder}/main.py" }
        ],
        "compounds": [
            { "name": "Web only", "configurations": [{ "folder": "web", "name": "Run web" }] }
        ]}"#,
    )
    .unwrap();
    std::fs::write(
        web.join(".vscode/launch.json"),
        r#"{ "configurations": [
            { "name": "Run web", "type": "python", "request": "launch", "program": "${workspaceFolder}/main.py", "preLaunchTask": "serve" }
        ]}"#,
    )
    .unwrap();
    std::fs::write(
        web.join(".vscode/tasks.json"),
        r#"{ "version": "2.0.0", "tasks": [
            { "label": "serve", "type": "shell", "command": "sleep 30" }
        ]}"#,
    )
    .unwrap();
    let mut app = App::new(api.clone()).unwrap();
    app.roots.add(web.clone());
    pick_debug_row(&mut app, "Web only");
    assert!(
        !app.status.contains("no launch.json declares"),
        "status: {}",
        app.status
    );
    let pending = app
        .pending_debug_launch
        .as_ref()
        .expect("web's preLaunchTask parks the launch");
    let PendingLaunchStep::Resolved(rc) = &pending.step else {
        panic!("the member itself is parked behind its task");
    };
    assert_eq!(rc.name, "Run web");
    assert_eq!(
        rc.program.as_deref(),
        Some(web.join("main.py").to_string_lossy().as_ref())
    );

    // 2. Parked JS launch preserves the root it was resolved against (#1414).
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("alpha");
    let b = tmp.path().join("beta");
    std::fs::create_dir_all(a.join(".vscode")).unwrap();
    std::fs::create_dir(&b).unwrap();
    std::fs::write(b.join("other.js"), "1;\n").unwrap();
    std::fs::write(
        a.join(".vscode/tasks.json"),
        r#"{ "version": "2.0.0", "tasks": [
            { "label": "tsc", "type": "shell", "command": "true" }
        ]}"#,
    )
    .unwrap();
    let mut app = App::new(a.clone()).unwrap();
    app.add_workspace_folder(b.clone());
    app.settle_workspace_load();
    let root = app.active_workspace_root();
    let cfg = configs::parse_launch_json(
        r#"{ "configurations": [
            { "name": "TS", "type": "node", "request": "launch",
              "program": "${workspaceFolder}/dist/main.js", "preLaunchTask": "tsc" }
        ]}"#,
        "launch.json",
    )
    .remove(0);
    app.launch_debug_config(&cfg);
    let parked = app
        .pending_debug_launch
        .take()
        .expect("the preLaunchTask parked the launch");
    let PendingLaunchStep::Resolved(rc) = parked.step else {
        panic!("a config's own task parks the resolved config");
    };
    app.editor.path = Some(b.canonicalize().unwrap().join("other.js"));
    assert_ne!(app.active_workspace_root(), root, "active root moved");
    let req =
        configs::with_workspace_folder(configs::js_request(&rc), &app.active_workspace_root());
    assert_eq!(
        req["arguments"]["__workspaceFolder"],
        serde_json::json!(root.to_string_lossy()),
        "the launch carries the root the config was resolved against"
    );
}

/// A launch waits for the transitive input, then the prerequisite and
/// finally the root command. Editor changes while it waits must not change
/// what it runs, and a stopped launch cannot be revived by a late mark.
#[test]
fn chained_launch_freezes_editor_state_and_prompts_for_dependency_inputs() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let vscode = root.join(".vscode");
    std::fs::create_dir(&vscode).unwrap();
    let source = root.join("app.py");
    std::fs::write(&source, "one\ntwo\n").unwrap();
    std::fs::write(
        vscode.join("tasks.json"),
        r#"{
        "inputs":[{"id":"mode","type":"promptString","description":"Build mode"}],
        "tasks":[
            {"label":"prepare","command":"echo ${input:mode}"},
            {"label":"before","dependsOn":"prepare","command":"echo ${relativeFile} ${lineNumber}"}
        ]
    }"#,
    )
    .unwrap();
    std::fs::write(
        vscode.join("launch.json"),
        r#"[{
        "name":"Run after build","type":"debugpy","program":"${file}","preLaunchTask":"before"
    }]"#,
    )
    .unwrap();
    let mut app = App::new(root).unwrap();
    assert!(app.open_file_at_launch(&source));
    app.editor.cursor_row = 1;
    launch_named_1424(&mut app, "Run after build");
    assert_eq!(app.input_prompt.as_ref().unwrap().title, "Build mode");
    assert!(app.pending_task_chains.is_empty());
    app.input_prompt.as_mut().unwrap().value = String::from("fast");
    app.submit_input_prompt();
    assert!(app.input_prompt.is_none());
    assert!(app.pending_debug_launch.is_none());
    assert_eq!(app.pending_task_chains.len(), 1);
    app.editor.cursor_row = 0;
    let pane = app
        .terminals
        .iter()
        .find(|t| t.label() == "Task: prepare")
        .unwrap()
        .uid();
    assert!(app.settle_task_chains(&[(pane, String::from("echo fast"), Some(0))], &[], &[]));
    let wait = app
        .pending_debug_launch
        .as_ref()
        .expect("root starts after prepare");
    assert_eq!(wait.command, "echo app.py 2");
    assert!(app.pending_task_chains.is_empty());

    launch_named_1424(&mut app, "Run after build");
    app.input_prompt.as_mut().unwrap().value = String::from("other");
    app.submit_input_prompt();
    assert_eq!(app.pending_task_chains.len(), 1);
    app.debug_stop_by_user();
    assert!(app.pending_task_chains.is_empty());
    assert!(app.pending_debug_launch.is_none());
}

/// #1424: a launch.json `inputs` workspace. "Run with args" uses
/// `${input:envName}` twice and `${input:userName}` once, and its
/// preLaunchTask uses `${input:envName}` too.
fn inputs_workspace_1424() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join(".vscode")).unwrap();
    std::fs::write(
        tmp.path().join(".vscode/tasks.json"),
        r#"{ "version": "2.0.0", "tasks": [
            { "label": "build", "type": "shell", "command": "echo", "args": ["${input:envName}"] },
            { "label": "greet", "type": "shell", "command": "echo", "args": ["${input:who}"] }
        ],
        "inputs": [
            { "id": "who", "type": "promptString", "description": "Who", "default": "world" }
        ]}"#,
    )
    .unwrap();
    std::fs::write(
        tmp.path().join(".vscode/launch.json"),
        r#"{ "configurations": [
            { "name": "Run with args", "type": "python", "request": "launch",
              "program": "${workspaceFolder}/app.py", "preLaunchTask": "build",
              "args": ["--env", "${input:envName}", "--user", "${input:userName}", "${input:envName}"] },
            { "name": "Typo", "type": "python", "request": "launch", "program": "app.py",
              "args": ["${input:nope}"] },
            { "name": "Secret", "type": "python", "request": "launch", "program": "app.py",
              "args": ["${input:token}"] }
        ],
        "inputs": [
            { "id": "envName", "type": "pickString", "description": "Environment",
              "options": ["dev", "staging", "prod"], "default": "staging" },
            { "id": "userName", "type": "promptString", "description": "User to run as",
              "default": "alice" },
            { "id": "token", "type": "promptString", "description": "Token", "password": true }
        ]}"#,
    )
    .unwrap();
    tmp
}

fn launch_named_1424(app: &mut App, name: &str) {
    let cfg = crate::dap::configs::discover_configs(&app.active_workspace_root())
        .into_iter()
        .find(|c| c.name == name)
        .expect("config declared");
    app.launch_debug_config(&cfg);
}

/// #1424: launch and task `inputs` ask each input once with defaults, pass
/// answers to args/preLaunchTask/compound members, cancel cleanly on Esc,
/// name unknown ids, mask passwords, shell-quote task answers, and re-prompt
/// on Rerun Last Task.
#[test]
fn launch_and_task_inputs_prompt_deduplicate_quote_and_handle_cancel_or_errors() {
    use crate::widgets::input_prompt::InputPurpose;
    use crate::widgets::list_picker::ListPurpose;
    let tmp = inputs_workspace_1424();

    // 1. Each input is asked once (pickString then promptString) and feeds both args and task.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    launch_named_1424(&mut app, "Run with args");
    let picker = app.list_picker.as_ref().expect("the pick list is open");
    assert_eq!(picker.purpose, ListPurpose::LaunchInput);
    assert_eq!(picker.title, "Environment");
    let labels: Vec<_> = picker.rows.iter().map(|r| r.label.as_str()).collect();
    assert_eq!(labels, ["dev", "staging", "prod"]);
    assert_eq!(
        picker.selected_row().map(|r| r.id.as_str()),
        Some("staging"),
        "the default is selected"
    );
    assert!(app.pending_debug_launch.is_none(), "nothing starts yet");
    app.list_picker.as_mut().unwrap().selected = 2;
    app.confirm_list_picker();
    let prompt = app.input_prompt.as_ref().expect("then the text box");
    assert!(matches!(prompt.purpose, InputPurpose::LaunchInput));
    assert_eq!(prompt.title, "User to run as");
    assert_eq!(prompt.value, "alice", "prefilled with the default");
    assert!(!prompt.masked);
    app.input_prompt.as_mut().unwrap().value = String::from("bob");
    app.submit_input_prompt();
    assert!(
        app.input_prompt.is_none() && app.list_picker.is_none(),
        "envName, used three times, was asked for once"
    );
    let pending = app
        .pending_debug_launch
        .as_ref()
        .unwrap_or_else(|| panic!("the launch waits on its task: {}", app.status));
    assert_eq!(pending.command, "echo prod", "the task got the answer too");
    let PendingLaunchStep::Resolved(rc) = &pending.step else {
        panic!("a resolved config waits on the task");
    };
    assert_eq!(rc.args, ["--env", "prod", "--user", "bob", "prod"]);

    // 2. Esc cancels cleanly, unknown input is named, and password inputs mask.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    launch_named_1424(&mut app, "Run with args");
    assert!(app.list_picker.is_some());
    app.handle_list_picker_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.list_picker.is_none() && app.input_prompt.is_none());
    assert!(app.pending_debug_launch.is_none() && app.debug.sessions.is_empty());
    assert!(
        !app.run_debug.feedback_is_error && !app.status.contains("input"),
        "no error on Esc: {:?} / {}",
        app.run_debug.feedback,
        app.status
    );
    launch_named_1424(&mut app, "Typo");
    assert!(app.list_picker.is_none() && app.input_prompt.is_none());
    assert!(app.run_debug.feedback_is_error);
    assert!(
        app.status.contains("${input:nope}") && app.status.contains("no \"inputs\" entry"),
        "{}",
        app.status
    );
    assert!(app.pending_debug_launch.is_none() && app.debug.sessions.is_empty());
    launch_named_1424(&mut app, "Secret");
    assert!(
        app.input_prompt.as_ref().expect("asks for token").masked,
        "a password is not shown"
    );

    // 3. Task inputs shell-quote their answer and re-prompt with default on rerun.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let task = crate::tasks::discover_tasks(tmp.path())
        .into_iter()
        .find(|t| t.label == "greet")
        .unwrap();
    assert!(app.run_project_task(task).is_none(), "asks first");
    assert_eq!(
        app.input_prompt.as_ref().map(|p| p.value.as_str()),
        Some("world")
    );
    app.input_prompt.as_mut().unwrap().value = String::from("a b; touch x");
    app.submit_input_prompt();
    let ran = app.last_task.clone().expect("the task ran");
    assert_eq!(
        app.task_command_line(&ran).unwrap(),
        "echo 'a b; touch x'",
        "{}",
        app.status
    );
    app.rerun_last_task();
    assert_eq!(
        app.input_prompt.as_ref().map(|p| p.value.as_str()),
        Some("world"),
        "asked again, prefilled with default: {}",
        app.status
    );

    // 4. Compound member resolution sees pre-collected compound answers.
    let mut cfg = crate::dap::configs::discover_configs(tmp.path())
        .into_iter()
        .find(|c| c.name == "Run with args")
        .unwrap();
    cfg.answers
        .insert(String::from("envName"), String::from("dev"));
    cfg.answers
        .insert(String::from("userName"), String::from("bob"));
    assert!(
        matches!(app.launch_member_into_set(&cfg), MemberOutcome::TaskUnrun),
        "the member saw its answers: {}",
        app.status
    );
}

/// Open the debug picker and confirm the row whose label starts with
/// `label`, which starts that configuration as the user's click does.
fn pick_debug_row(app: &mut App, label: &str) {
    app.open_debug_config_picker();
    let idx = app
        .list_picker
        .as_ref()
        .expect("picker open")
        .rows
        .iter()
        .position(|r| r.label.starts_with(label))
        .unwrap_or_else(|| panic!("{label} is listed"));
    app.list_picker.as_mut().unwrap().selected = idx;
    app.confirm_list_picker();
}

/// A workspace with two configs and compounds with and without a task. The
/// task never finishes on its own, so a parked launch stays parked.
fn compound_workspace() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join(".vscode")).unwrap();
    std::fs::write(
        tmp.path().join(".vscode/tasks.json"),
        r#"{ "version": "2.0.0", "tasks": [
            { "label": "build", "type": "shell", "command": "true" }
        ]}"#,
    )
    .unwrap();
    std::fs::write(
        tmp.path().join(".vscode/launch.json"),
        r#"{ "configurations": [
            { "name": "Server", "type": "python", "request": "launch", "program": "s.py" },
            { "name": "Client", "type": "python", "request": "launch", "program": "c.py" }
        ],
        "compounds": [
            { "name": "Tasked", "configurations": ["Server"], "preLaunchTask": "build" },
            { "name": "Both", "configurations": ["Server", "Client"] }
        ]}"#,
    )
    .unwrap();
    tmp
}

/// #567: selecting a compound replaces a stale config target so Restart
/// relaunches the compound behind its task, choosing a config afterwards
/// clears compound selection, and newer compound or zero-config launches drop
/// any older parked task launch.
#[test]
fn compound_selection_restart_and_superseding_parked_launches() {
    let tmp = compound_workspace();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.selected_debug_config = Some(String::from("Client"));

    pick_debug_row(&mut app, "Tasked");
    assert_eq!(app.selected_debug_compound.as_deref(), Some("Tasked"));
    assert_eq!(
        app.selected_debug_config, None,
        "the compound replaces the old target"
    );
    app.refresh_run_debug();
    assert_eq!(app.run_debug.selected_config.as_deref(), Some("Tasked"));

    // Restart re-runs the compound behind its preLaunchTask, not a stale config.
    app.pending_debug_launch = None;
    app.debug_restart();
    assert!(
        app.pending_debug_launch.is_some() && app.status.contains("compound preLaunchTask"),
        "restart re-runs the compound behind its own task: {}",
        app.status
    );

    // Direct compound launch drops the older parked task.
    pick_debug_row(&mut app, "Both");
    assert!(
        app.pending_debug_launch.is_none(),
        "the newer compound launch supersedes the parked one"
    );
    app.debug_stop();

    // Zero-config launch drops an older parked task too.
    pick_debug_row(&mut app, "Tasked");
    assert!(app.pending_debug_launch.is_some());
    pick_debug_row(&mut app, "Debug active file");
    assert!(app.pending_debug_launch.is_none());

    // Choosing a configuration afterwards drops the compound selection.
    pick_debug_row(&mut app, "Tasked");
    pick_debug_row(&mut app, "Server");
    assert_eq!(app.selected_debug_compound, None);
    assert_eq!(app.selected_debug_config.as_deref(), Some("Server"));
    app.debug_stop();
}

/// A stand-in adapter that sends each JSON DAP message in `messages`, framed
/// with its byte length, and then idles.
fn stub_emitting(messages: &[&str]) -> crate::dap::session::DapSession {
    let mut script = String::new();
    for m in messages {
        script.push_str(&format!(
            "printf 'Content-Length: %d\\r\\n\\r\\n%s' {} '{}'; ",
            m.len(),
            m
        ));
    }
    script.push_str("sleep 30");
    crate::dap::session::DapSession::launch_with(
        "sh",
        &[String::from("-c"), script],
        std::path::Path::new("."),
        serde_json::json!({"seq": 2, "type": "request", "command": "launch", "arguments": {}}),
        std::collections::BTreeMap::new(),
    )
    .expect("sh spawns")
}

/// Poll until `done` holds or two seconds pass.
fn poll_until(app: &mut App, done: impl Fn(&App) -> bool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while !done(app) && std::time::Instant::now() < deadline {
        app.poll_dap();
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// #1426: Alt+F9 maps to each adapter's own raised-exception filters (both
/// after and before `initialize`), and reports unchanged when an adapter has
/// no raised-exceptions filter.
#[test]
fn raised_exceptions_toggle_adapts_to_adapter_filters_before_and_after_init() {
    let tmp = tempfile::tempdir().unwrap();

    // 1. Node (`all` + `uncaught`) toggles on and back off.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.debug.sessions.push(
        "Node",
        stub_emitting(&[
            r#"{"seq":1,"type":"response","request_seq":1,"success":true,"command":"initialize","body":{"exceptionBreakpointFilters":[{"filter":"all","label":"Caught Exceptions"},{"filter":"uncaught","label":"Uncaught Exceptions"}]}}"#,
        ]),
    );
    poll_until(&mut app, |a| {
        a.debug
            .sessions
            .focused()
            .is_some_and(|s| !s.capabilities.is_null())
    });
    app.debug_toggle_raised_exceptions();
    assert_eq!(app.status, "Breaking on raised exceptions (and uncaught)");
    assert_eq!(
        app.debug.sessions.focused().unwrap().exception_filters,
        vec![String::from("uncaught"), String::from("all")]
    );
    app.debug_toggle_raised_exceptions();
    assert_eq!(app.status, "Breaking on uncaught exceptions only");
    app.debug_stop();

    // 2. Adapter without raised filter leaves exception filters unchanged.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.debug.sessions.push(
        "Go",
        stub_emitting(&[
            r#"{"seq":1,"type":"response","request_seq":1,"success":true,"command":"initialize","body":{"supportsConditionalBreakpoints":true}}"#,
        ]),
    );
    poll_until(&mut app, |a| {
        a.debug
            .sessions
            .focused()
            .is_some_and(|s| !s.capabilities.is_null())
    });
    app.debug_toggle_raised_exceptions();
    assert_eq!(
        app.status,
        "This debugger has no filter for raised exceptions; exception breakpoints are unchanged"
    );
    assert_eq!(
        app.debug.sessions.focused().unwrap().exception_filters,
        vec![String::from("uncaught")]
    );
    app.debug_stop();

    // 3. Toggled before `initialize`, LLDB translates once capabilities arrive.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.debug.sessions.push(
        "LLDB",
        stub_emitting(&[
            r#"{"seq":1,"type":"response","request_seq":1,"success":true,"command":"initialize","body":{"exceptionBreakpointFilters":[{"filter":"cpp_catch","label":"C++ Catch"},{"filter":"cpp_throw","label":"C++ Throw"},{"filter":"objc_catch","label":"Objective-C Catch"},{"filter":"objc_throw","label":"Objective-C Throw"}]}}"#,
        ]),
    );
    app.debug_toggle_raised_exceptions();
    assert!(app.status.starts_with("Breaking on raised exceptions"));
    poll_until(&mut app, |a| {
        a.debug
            .sessions
            .focused()
            .is_some_and(|s| !s.capabilities.is_null())
    });
    assert_eq!(
        app.debug.sessions.focused().unwrap().exception_filters,
        vec![String::from("cpp_throw"), String::from("objc_throw")]
    );
    app.debug_stop();
}

/// #975: Alt+F9 works before any debug session starts, persists per workspace,
/// carries into every new session during configuration, and BREAKPOINTS lists
/// checkable exception filters both at rest and for the active adapter.
#[test]
fn raised_exceptions_can_be_toggled_before_session_persists_and_shows_in_breakpoints() {
    let tmp = tempfile::tempdir().unwrap();
    let store = tmp.path().join("sessions");
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.session_dir = Some(store.clone());

    // 1. Before any session: Alt+F9 arms raised exceptions instead of refusing,
    //    persists to disk, and reflects in the idle BREAKPOINTS checkboxes.
    app.debug_toggle_raised_exceptions();
    assert_eq!(app.status, "Breaking on raised exceptions (and uncaught)");
    assert_eq!(app.debug.exception_prefs.raised, Some(true));
    app.set_sidebar_view(SidebarView::RunDebug);
    let term = draw_terminal(&mut app, 112, 36);
    let (x, y) = find_painted(&term, "Uncaught Exceptions", 0..112).expect("idle checkbox");
    left_click(&mut app, x, y);
    assert_eq!(app.debug.exception_prefs.uncaught, Some(false));
    assert_eq!(app.debug.exception_prefs.raised, Some(true));
    left_click(&mut app, x, y);
    assert_eq!(app.debug.exception_prefs.uncaught, Some(true));
    app.save_session_for_next_launch().unwrap();
    assert!(
        app.run_debug
            .exception_filters
            .iter()
            .any(|f| f.id == "raised" && f.enabled),
        "idle BREAKPOINTS must show Raised Exceptions checked"
    );

    // 2. A fresh App loading the same workspace store restores the choice and
    //    applies it to a new debugpy session during `initialize` -> `initialized`.
    let mut app2 = App::new(tmp.path().to_path_buf()).unwrap();
    app2.session_dir = Some(store.clone());
    // Launch before the background read has been polled, as a fast F5 can do.
    app2.read_saved_session(false);
    app2.adopt_debug_session(
        "Python",
        stub_emitting(&[
            r#"{"seq":1,"type":"response","request_seq":1,"success":true,"command":"initialize","body":{"exceptionBreakpointFilters":[{"filter":"raised","label":"Raised Exceptions"},{"filter":"uncaught","label":"Uncaught Exceptions","default":true},{"filter":"userUnhandled","label":"User Uncaught Exceptions"}]}}"#,
        ]),
        LaunchSlot::Replace,
    );
    poll_until(&mut app2, |a| {
        a.debug
            .sessions
            .focused()
            .is_some_and(|s| !s.capabilities.is_null())
    });
    let filters = app2
        .debug
        .sessions
        .focused()
        .unwrap()
        .exception_filters
        .clone();
    assert!(
        filters.contains(&String::from("raised")) && filters.contains(&String::from("uncaught")),
        "new session must inherit saved raised+uncaught filters: {filters:?}"
    );
    // BREAKPOINTS lists the adapter's real filters (including userUnhandled).
    app2.sync_breakpoint_list();
    assert_eq!(app2.run_debug.exception_filters.len(), 3);
    assert!(
        app2.run_debug
            .exception_filters
            .iter()
            .any(|f| f.id == "userUnhandled" && !f.enabled)
    );
    // Clicking/toggling `userUnhandled` updates the live session and persists.
    app2.set_sidebar_view(SidebarView::RunDebug);
    app2.focus_pane(Pane::Tree);
    app2.refresh_debug_panel();
    draw(&mut app2, 120, 40);
    use crate::widgets::run_debug::DebugRowKind;
    let index = app2.run_debug.debug_rows.iter().position(|row| {
        matches!(&row.kind, DebugRowKind::ExceptionFilter { id, .. } if id == "userUnhandled")
    }).expect("the adapter-specific filter");
    let y = (0..40)
        .find(|&y| app2.run_debug.debug_row_at(y) == Some(index))
        .unwrap();
    let x = app2.run_debug.last_area.x + 3;
    left_click(&mut app2, x, y);
    assert_eq!(app2.run_debug.row_cursor, Some(index));
    press_in_run_debug(&mut app2, KeyCode::Char(' '));
    assert!(
        !app2
            .debug
            .sessions
            .focused()
            .unwrap()
            .has_exception_filter("userUnhandled")
    );
    press_in_run_debug(&mut app2, KeyCode::Enter);
    assert!(
        app2.debug
            .sessions
            .focused()
            .unwrap()
            .has_exception_filter("userUnhandled")
    );
    app2.save_session_for_next_launch().unwrap();
    let reloaded =
        crate::session_state::SessionState::load(&app2.saved_session_path().unwrap()).unwrap();
    assert_eq!(
        reloaded.exception_prefs.overrides.get("userUnhandled"),
        Some(&true)
    );

    // 3. A second session (run 2) STILL inherits `raised` + `userUnhandled`.
    app2.adopt_debug_session(
        "Python 2",
        stub_emitting(&[
            r#"{"seq":1,"type":"response","request_seq":1,"success":true,"command":"initialize","body":{"exceptionBreakpointFilters":[{"filter":"raised","label":"Raised Exceptions"},{"filter":"uncaught","label":"Uncaught Exceptions","default":true},{"filter":"userUnhandled","label":"User Uncaught Exceptions"}]}}"#,
        ]),
        LaunchSlot::Replace,
    );
    poll_until(&mut app2, |a| {
        a.debug
            .sessions
            .focused()
            .is_some_and(|s| !s.capabilities.is_null())
    });
    let run2 = app2
        .debug
        .sessions
        .focused()
        .unwrap()
        .exception_filters
        .clone();
    assert!(
        run2.contains(&String::from("raised"))
            && run2.contains(&String::from("uncaught"))
            && run2.contains(&String::from("userUnhandled")),
        "run 2 must preserve all saved exception filters: {run2:?}"
    );
}

/// #1421: expensive scopes start collapsed and toggle open/closed on click,
/// cheap scopes stay open without chevrons, and two expensive scopes sharing a
/// name toggle independently by index.
#[test]
fn expensive_scopes_toggle_independently_while_cheap_scopes_stay_open() {
    // initialize and launch use 1 and 2, then the stop asks for the stack
    // and threads. Only the scopes response to that frame's request (5)
    // belongs in the panel.
    const STACK: &str = r#"{"seq":2,"type":"response","request_seq":3,"success":true,"command":"stackTrace","body":{"stackFrames":[{"id":7,"name":"work"}]}}"#;
    const STALE: &str = r#"{"seq":4,"type":"response","request_seq":9,"success":true,"command":"scopes","body":{"scopes":[]}}"#;
    use crate::widgets::run_debug::DebugRowKind;
    let tmp = tempfile::tempdir().unwrap();

    // 1. Cheap vs expensive scope toggle.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.debug.sessions.push(
        "Node",
        stub_emitting(&[
            STOPPED_EVENT,
            STACK,
            r#"{"seq":3,"type":"response","request_seq":5,"success":true,"command":"scopes","body":{"scopes":[{"name":"Local: work","variablesReference":10,"expensive":false},{"name":"Global","variablesReference":20,"expensive":true}]}}"#,
            STALE,
        ]),
    );
    poll_until(&mut app, |a| {
        a.debug
            .sessions
            .focused()
            .is_some_and(|s| s.scopes.len() == 2)
    });
    app.refresh_debug_panel();
    let scope_rows = |app: &App| -> Vec<(String, Option<bool>)> {
        app.run_debug
            .debug_rows
            .iter()
            .filter_map(|r| match &r.kind {
                DebugRowKind::Scope { name, open, .. } => Some((name.clone(), *open)),
                _ => None,
            })
            .collect()
    };
    assert_eq!(
        scope_rows(&app),
        vec![
            (String::from("Local: work"), None),
            (String::from("Global"), Some(false)),
        ]
    );
    let global = app
        .run_debug
        .debug_rows
        .iter()
        .position(|r| matches!(&r.kind, DebugRowKind::Scope { name, .. } if name == "Global"))
        .unwrap();
    app.debug_panel_click(global);
    assert_eq!(
        scope_rows(&app),
        vec![
            (String::from("Local: work"), None),
            (String::from("Global"), Some(true)),
        ]
    );
    assert!(
        app.debug
            .sessions
            .focused()
            .unwrap()
            .open_expensive_scopes
            .contains(&(String::from("Global"), 0))
    );
    app.debug_panel_click(global);
    assert_eq!(scope_rows(&app)[1], (String::from("Global"), Some(false)));
    let local = app
        .run_debug
        .debug_rows
        .iter()
        .position(|r| matches!(&r.kind, DebugRowKind::Scope { name, .. } if name == "Local: work"))
        .unwrap();
    app.debug_panel_click(local);
    assert_eq!(scope_rows(&app)[0], (String::from("Local: work"), None));
    app.debug_stop();

    // 2. Two expensive scopes sharing a name open separately by index.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.debug.sessions.push(
        "Node",
        stub_emitting(&[
            STOPPED_EVENT,
            STACK,
            r#"{"seq":3,"type":"response","request_seq":5,"success":true,"command":"scopes","body":{"scopes":[{"name":"Global","variablesReference":20,"expensive":true},{"name":"Global","variablesReference":30,"expensive":true}]}}"#,
            STALE,
        ]),
    );
    poll_until(&mut app, |a| {
        a.debug
            .sessions
            .focused()
            .is_some_and(|s| s.scopes.len() == 2)
    });
    app.refresh_debug_panel();
    let opens = |app: &App| -> Vec<Option<bool>> {
        scope_rows(app).into_iter().map(|(_, open)| open).collect()
    };
    assert_eq!(opens(&app), [Some(false), Some(false)]);
    let second = app
        .run_debug
        .debug_rows
        .iter()
        .position(|r| matches!(&r.kind, DebugRowKind::Scope { index: 1, .. }))
        .unwrap();
    app.debug_panel_click(second);
    assert_eq!(opens(&app), [Some(false), Some(true)]);
    app.debug_stop();
}

/// A stand-in debug adapter for #1546 that stops at once in `main` (called
/// from `<module>`), with one local, `payload`, whose shown value is cut.
/// An `evaluate` in the `clipboard` context answers the whole value, any
/// other context the cut one. `clipboard` says whether it advertises
/// `supportsClipboardContext`.
fn copy_value_adapter(dir: &Path, clipboard: bool) -> crate::dap::session::DapSession {
    let script = format!(
        r#"
import json, sys
CLIP = {clip}
seq = [1000]
def read():
    length = None
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        line = line.strip()
        if not line:
            break
        if line.lower().startswith(b"content-length:"):
            length = int(line.split(b":")[1])
    return json.loads(sys.stdin.buffer.read(length))
def send(msg):
    seq[0] += 1
    msg["seq"] = seq[0]
    body = json.dumps(msg).encode()
    sys.stdout.buffer.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
    sys.stdout.buffer.flush()
def reply(req, body=None):
    send({{"type": "response", "request_seq": req["seq"], "success": True,
          "command": req["command"], "body": body or {{}}}})
while True:
    req = read()
    if req is None:
        break
    c = req["command"]
    if c == "initialize":
        reply(req, {{"supportsClipboardContext": CLIP,"supportsCompletionsRequest": True}})
        send({{"type": "event", "event": "initialized"}})
    elif c == "configurationDone":
        reply(req)
        send({{"type": "event", "event": "stopped", "body": {{"reason": "breakpoint", "threadId": 1}}}})
    elif c == "threads":
        reply(req, {{"threads": [{{"id": 1, "name": "MainThread"}}]}})
    elif c == "stackTrace":
        reply(req, {{"stackFrames": [
            {{"id": 11, "name": "main", "source": {{"path": "/w/s.py"}}, "line": 6}},
            {{"id": 12, "name": "<module>", "source": {{"path": "/w/s.py"}}, "line": 9}}]}})
    elif c == "scopes":
        reply(req, {{"scopes": [{{"name": "Locals", "variablesReference": 5}}]}})
    elif c == "variables":
        reply(req, {{"variables": [{{"name": "payload", "value": "'{{\"user\": \"ada\"...", "type": "str",
            "variablesReference": 0, "evaluateName": "payload"}}]}})
    elif c == "completions":
        args = req["arguments"]
        assert args["frameId"] == 11 and args["column"] == 3 and args["text"] == "it"
        reply(req, {{"targets": [
            {{"label": "items", "start": 1, "length": 2, "sortText": "b"}},
            {{"label": "item", "start": 1, "length": 2, "sortText": "a"}}]}})
    elif c == "evaluate":
        ctx = req["arguments"].get("context")
        expr = req["arguments"].get("expression")
        if ctx != "clipboard":
            result = "CUT"
        elif expr == "payload":
            result = "'{{\"user\": \"ada\", \"token\": \"FULL\"}}'"
        else:
            result = "FULL " + expr
        reply(req, {{"result": result, "variablesReference": 0}})
    elif c == "disconnect":
        reply(req)
        break
    else:
        reply(req)
"#,
        clip = if clipboard { "True" } else { "False" }
    );
    let path = dir.join("fake_dap.py");
    std::fs::write(&path, script).unwrap();
    crate::dap::session::DapSession::launch_with(
        "python3",
        &[path.display().to_string()],
        dir,
        serde_json::json!({"type": "request", "command": "launch", "arguments": {}}),
        std::collections::BTreeMap::new(),
    )
    .expect("python3 spawns")
}

/// An app paused in [`copy_value_adapter`], its VARIABLES filled in.
fn app_paused_with_a_payload(dir: &Path, clipboard: bool) -> Option<App> {
    if !has_python3() {
        return None;
    }
    let mut app = App::new(dir.to_path_buf()).unwrap();
    app.debug
        .sessions
        .push("P", copy_value_adapter(dir, clipboard));
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(500),
        "the stop and its variables",
        || {
            app.poll_dap();
            app.refresh_debug_panel();
            debug_row_index(&app, "payload").is_some()
        },
    );
    Some(app)
}

/// The index of the debug-panel row named `name`: a variable, a watch
/// expression or a frame.
fn debug_row_index(app: &App, name: &str) -> Option<usize> {
    use crate::widgets::run_debug::DebugRowKind;
    app.run_debug.debug_rows.iter().position(|r| match &r.kind {
        DebugRowKind::Variable { name: n, .. } => n == name,
        DebugRowKind::Watch { expression, .. } => expression == name,
        DebugRowKind::Frame { name: n, .. } => n == name,
        _ => false,
    })
}

fn debug_menu_labels(items: &[(String, MenuAction)]) -> Vec<&str> {
    items.iter().map(|(label, _)| label.as_str()).collect()
}

/// Run the menu entry labelled `label` of debug-panel row `idx`.
fn run_debug_menu_entry(app: &mut App, idx: usize, label: &str) {
    let action = app
        .debug_row_menu(idx)
        .into_iter()
        .find(|(l, _)| l == label)
        .unwrap_or_else(|| panic!("no {label} entry"))
        .1;
    let root = app.tree.root.clone();
    app.dispatch_menu_action(action, root);
}

/// #1422: Tab asks about the selected frame and caret. Accepting an item
/// edits the draft. Late answers and Escape must leave it alone.
#[test]
fn debug_repl_completion_picker_accepts_by_key_or_click_and_discards_late_replies() {
    let tmp = tempfile::tempdir().unwrap();
    let Some(mut app) = app_paused_with_a_payload(tmp.path(), false) else {
        return;
    };
    app.show_tree = true;
    app.set_sidebar_view(SidebarView::RunDebug);
    app.focus_pane(Pane::Tree);
    app.refresh_debug_panel();
    let open = |app: &mut App| {
        app.run_debug.clear_repl();
        app.handle_paste("it");
        press_in_run_debug(app, KeyCode::Tab);
        crate::test_budget::await_spawned(
            std::time::Duration::from_secs(2),
            "completion list",
            || {
                app.poll_dap();
                draw_screen(app, 120, 32).contains("COMPLETIONS  1/2")
            },
        );
    };
    open(&mut app);
    press_in_run_debug(&mut app, KeyCode::Down);
    assert!(draw_screen(&mut app, 120, 32).contains("› items"));
    press_in_run_debug(&mut app, KeyCode::Enter);
    assert_eq!(app.run_debug.repl_input, "items");
    assert!(app.debug.console.is_empty());
    open(&mut app);
    let y = draw_screen(&mut app, 120, 32)
        .lines()
        .position(|line| line.contains("› item"))
        .unwrap();
    let x = app.run_debug.last_area.x + 4;
    left_click(&mut app, x, y as u16);
    assert_eq!(app.run_debug.repl_input, "item");
    open(&mut app);
    press_in_run_debug(&mut app, KeyCode::Esc);
    assert_eq!(app.sidebar_view, SidebarView::RunDebug);
    assert_eq!(app.run_debug.repl_input, "it");
    press_in_run_debug(&mut app, KeyCode::Tab);
    press_in_run_debug(&mut app, KeyCode::Char('x'));
    app.debug
        .sessions
        .focused_mut()
        .unwrap()
        .evaluate("barrier", "repl");
    poll_until(&mut app, |a| {
        a.debug.console.iter().any(|l| l.text.contains("barrier"))
    });
    assert!(app.debug.console.iter().any(|l| l.text.contains("barrier")));
    assert!(!draw_screen(&mut app, 120, 32).contains("COMPLETIONS"));
    assert_eq!(app.run_debug.repl_input, "itx");
    app.debug_stop();
}

/// Recalled input keeps an unsent draft and its caret. Bracketed and
/// clipboard pastes edit the same prompt without evaluating anything.
#[test]
fn debug_repl_history_paste_and_caret_share_the_live_prompt() {
    let (_tmp, mut app, _term, log) = debug_toolbar_app(true);
    app.focus_pane(Pane::Tree);
    for expr in ["a", "a", "b"] {
        app.handle_paste(expr);
        press_in_run_debug(&mut app, KeyCode::Enter);
    }
    for code in [
        KeyCode::Char('a'),
        KeyCode::Char('b'),
        KeyCode::Left,
        KeyCode::Char('X'),
    ] {
        press_in_run_debug(&mut app, code);
    }
    assert_eq!(app.run_debug.repl_input, "aXb");
    for (code, text) in [
        (KeyCode::Up, "b"),
        (KeyCode::Up, "a"),
        (KeyCode::Up, "a"),
        (KeyCode::Down, "b"),
        (KeyCode::Down, "aXb"),
    ] {
        press_in_run_debug(&mut app, code);
        assert_eq!(app.run_debug.repl_input, text);
    }
    assert_eq!(app.run_debug.repl_caret(), 2);
    app.handle_paste("📦\r\n\t漢");
    assert_eq!(app.run_debug.repl_input, "aX📦\n\t漢b");
    // The test terminal stores a blank continuation cell after a wide glyph.
    let screen = draw_screen(&mut app, 120, 32);
    assert!(
        screen
            .lines()
            .any(|s| s.replace(' ', "").contains("aX📦↵⇥漢b")),
        "{screen}"
    );
    app.handle_key(key(KeyCode::Char('a'), KeyModifiers::CONTROL))
        .unwrap();
    assert_eq!(app.run_debug.repl_caret(), 0);
    app.clipboard_reader = || Some(String::from("max(items)"));
    app.handle_key(key(KeyCode::Char('v'), KeyModifiers::CONTROL))
        .unwrap();
    assert_eq!(app.run_debug.repl_input, "max(items)aX📦\n\t漢b");
    app.handle_key(key(KeyCode::Char('e'), KeyModifiers::CONTROL))
        .unwrap();
    assert_eq!(
        app.run_debug.repl_caret(),
        app.run_debug.repl_input.chars().count()
    );
    let (_, named) = app.debug.sessions.iter_named_mut_indexed().next().unwrap();
    named
        .backlog
        .push(crate::dap::session::DapEvent::Evaluated {
            context: "repl".into(),
            expression: "price = 7\nprice * 3".into(),
            result: "21".into(),
            success: true,
            variables_ref: 0,
        });
    app.poll_dap();
    let lines: Vec<_> = app.debug.console.iter().map(|l| l.text.as_str()).collect();
    assert!(
        lines.ends_with(&["❯ price = 7", "  price * 3", "21"]),
        "{lines:?}"
    );
    app.debug_stop();
    crate::test_budget::await_spawned(std::time::Duration::from_secs(2), "three requests", || {
        std::fs::read_to_string(&log)
            .is_ok_and(|s| s.matches("\"command\":\"evaluate\"").count() >= 3)
    });
    let requests = std::fs::read_to_string(log).unwrap();
    assert_eq!(requests.matches("\"command\":\"evaluate\"").count(), 3);
    assert!(!requests.contains("max(items)"));
}

/// #1405 review fix: clicking or activating the already-selected thread in a
/// paused multithreaded session is a no-op and must not wipe watch references
/// or Console Results, while switching to another thread still clears them.
#[test]
fn reselecting_current_thread_preserves_watch_and_console_result_handles() {
    use crate::dap::session::{DapEvent, SessionPhase};
    use crate::widgets::run_debug::DebugRowKind;

    let tmp = tempfile::tempdir().unwrap();
    let log = tmp.path().join("requests.log");
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let mut session = recording_member(&log);
    session.phase = SessionPhase::Stopped;
    session.stopped_thread = Some(1);
    session.selected_frame = Some(10);
    session.threads = vec![(1, String::from("Main")), (2, String::from("Worker"))];
    app.debug.sessions.replace_with("d.py", session);
    app.watch_exprs = vec![String::from("data")];
    let (_, named) = app.debug.sessions.iter_named_mut_indexed().next().unwrap();
    named.backlog.push(DapEvent::Evaluated {
        context: String::from("watch"),
        expression: String::from("data"),
        result: String::from("{'k': 1}"),
        success: true,
        variables_ref: 7,
    });
    named.backlog.push(DapEvent::Evaluated {
        context: String::from("repl"),
        expression: String::from("obj"),
        result: String::from("[1, 2]"),
        success: true,
        variables_ref: 11,
    });
    app.poll_dap();

    let thread1_idx = app
        .run_debug
        .debug_rows
        .iter()
        .position(|r| matches!(r.kind, DebugRowKind::Thread { id: 1, .. }))
        .expect("thread 1 row");
    app.debug_panel_click(thread1_idx);
    app.refresh_debug_panel();
    assert_eq!(app.watch_refs.get("data"), Some(&7));
    assert_eq!(app.debug.repl_results.len(), 1);
    assert_eq!(app.debug.repl_results[0].variables_ref, 11);

    let thread2_idx = app
        .run_debug
        .debug_rows
        .iter()
        .position(|r| matches!(r.kind, DebugRowKind::Thread { id: 2, .. }))
        .expect("thread 2 row");
    app.debug_panel_click(thread2_idx);
    assert!(app.watch_refs.is_empty());
    assert!(app.debug.repl_results.is_empty());
    assert_eq!(
        app.debug.sessions.focused().unwrap().stopped_thread,
        Some(2)
    );
}

/// #1405: an `evaluate` response with `variablesReference: 7` on a watch
/// produces an expandable watch row with a chevron; expanding it sends
/// `variables` for reference 7 and renders its children under the watch row;
/// a watch with `variablesReference: 0` stays a leaf; structured REPL results
/// expand the same way; and hovering/selecting a watch row exposes its full
/// unclipped value.
#[test]
fn expandable_watch_and_repl_results_fetch_children_and_show_full_value() {
    use crate::dap::session::{DapEvent, SessionPhase, Variable};
    use crate::widgets::run_debug::DebugRowKind;

    let tmp = tempfile::tempdir().unwrap();
    let log = tmp.path().join("requests.log");
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let mut session = recording_member(&log);
    session.phase = SessionPhase::Stopped;
    session.stopped_thread = Some(1);
    session.selected_frame = Some(10);
    app.debug.sessions.replace_with("d.py", session);
    app.show_tree = true;
    app.set_sidebar_view(SidebarView::RunDebug);
    app.focus_pane(Pane::Tree);

    // Watch one structured expression (`data["users"]`) and one leaf (`n`).
    app.watch_exprs = vec![String::from("data[\"users\"]"), String::from("n")];
    let full_val = String::from(
        "[{'name': 'ann', 'age': 31}, {'name': 'bob', 'age': 25}, {'name': 'cara', 'age': 29}]",
    );
    let (_, named) = app.debug.sessions.iter_named_mut_indexed().next().unwrap();
    named.backlog.push(DapEvent::Evaluated {
        context: String::from("watch"),
        expression: String::from("data[\"users\"]"),
        result: full_val.clone(),
        success: true,
        variables_ref: 7,
    });
    named.backlog.push(DapEvent::Evaluated {
        context: String::from("watch"),
        expression: String::from("n"),
        result: String::from("2"),
        success: true,
        variables_ref: 0,
    });
    // Also evaluate a structured REPL expression in the Debug Console.
    named.backlog.push(DapEvent::Evaluated {
        context: String::from("repl"),
        expression: String::from("data"),
        result: String::from("{'users': [...], 'n': 2}"),
        success: true,
        variables_ref: 11,
    });
    app.poll_dap();

    let watch_idx = app
        .run_debug
        .debug_rows
        .iter()
        .position(|r| {
            matches!(
                &r.kind,
                DebugRowKind::Watch {
                    expression,
                    reference: 7,
                    expandable: true,
                    expanded: false,
                    ..
                } if expression == "data[\"users\"]"
            )
        })
        .expect("structured watch row must be marked expandable with reference 7");

    assert!(
        app.run_debug.debug_rows.iter().any(|r| {
            matches!(
                &r.kind,
                DebugRowKind::Watch {
                    expression,
                    reference: 0,
                    expandable: false,
                    expanded: false,
                    ..
                } if expression == "n"
            )
        }),
        "watch with variablesReference: 0 must stay a leaf"
    );

    let repl_idx = app
        .run_debug
        .debug_rows
        .iter()
        .position(|r| {
            matches!(
                &r.kind,
                DebugRowKind::ReplResult {
                    expression,
                    reference: 11,
                    expanded: false,
                    ..
                } if expression == "data"
            )
        })
        .expect("structured REPL result must appear as expandable row");

    assert!(repl_idx > watch_idx);
    // Draw in a narrow sidebar so the watch value clips, and verify the hover
    // tooltip surfaces the full unclipped value.
    let screen = draw_screen(&mut app, 100, 30);
    assert!(
        screen.contains("▸ data[\"users\"] ="),
        "expandable watch row must render a chevron:\n{screen}"
    );
    assert!(
        screen.contains("▸ ❯ data ="),
        "expandable REPL row must render a chevron:\n{screen}"
    );
    let watch_y = (0..30)
        .find(|&y| app.run_debug.debug_row_at(y) == Some(watch_idx))
        .expect("watch row is drawn");
    let tip = app.ui_tooltip_text_at(app.run_debug.last_area.x + 4, watch_y);
    assert_eq!(
        tip.as_deref(),
        Some(format!("data[\"users\"] = {full_val}").as_str()),
        "hovering a clipped watch row must show its full value in a tooltip"
    );

    // While the pointer rests on this row, a new result must replace its
    // tooltip, even though neither the expression nor its position changed.
    use crossterm::event::MouseEventKind;
    let x = app.run_debug.last_area.x + 4;
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        column: x,
        row: watch_y,
        modifiers: KeyModifiers::NONE,
    });
    app.poll_ui_tooltip();
    app.ui_tooltip = Some(crate::widgets::hover_popup::HoverPopup::new_compact(
        app.ui_tooltip_label.as_deref().unwrap().to_string(),
        (x, watch_y),
    ));
    let users = String::from("data[\"users\"]");
    app.watch_vals.insert(users.clone(), ("[new]".into(), true));
    app.refresh_debug_panel();
    draw(&mut app, 100, 30);
    assert!(app.poll_ui_tooltip());
    assert_eq!(
        app.ui_tooltip_label.as_deref(),
        Some("data[\"users\"] = [new]")
    );
    app.watch_vals.insert(users, (full_val.clone(), true));
    app.refresh_debug_panel();
    draw(&mut app, 100, 30);
    // Expanding the watch row sends `variables` for reference 7 and selects its full value.
    app.run_debug.row_cursor = Some(watch_idx);
    press_in_run_debug(&mut app, KeyCode::Enter);
    assert_eq!(app.status, format!("data[\"users\"] = {full_val}"));
    let (_, named) = app.debug.sessions.iter_named_mut_indexed().next().unwrap();
    named.backlog.push(DapEvent::Evaluated {
        context: "watch".into(),
        expression: "data[\"users\"]".into(),
        result: "[updated]".into(),
        success: true,
        variables_ref: 7,
    });
    app.poll_dap();
    assert_eq!(app.status, "data[\"users\"] = [updated]");
    // Also expand the REPL result row (reference 11).
    let repl_idx = app
        .run_debug
        .debug_rows
        .iter()
        .position(|r| matches!(&r.kind, DebugRowKind::ReplResult { reference: 11, .. }))
        .unwrap();
    app.debug_panel_click(repl_idx);

    // Populate returned children for refs 7 and 11 and refresh: both render
    // variable child rows directly underneath their parent rows.
    if let Some(session) = app.debug.sessions.focused_mut() {
        session.variables.insert(
            7,
            vec![
                Variable {
                    name: String::from("0"),
                    value: String::from("{'name': 'ann', 'age': 31}"),
                    type_name: String::from("dict"),
                    variables_ref: 8,
                    evaluate_name: Some(String::from("data[\"users\"][0]")),
                },
                Variable {
                    name: String::from("1"),
                    value: String::from("{'name': 'bob', 'age': 25}"),
                    type_name: String::from("dict"),
                    variables_ref: 9,
                    evaluate_name: Some(String::from("data[\"users\"][1]")),
                },
            ],
        );
        session.variables.insert(
            11,
            vec![Variable {
                name: String::from("'n'"),
                value: String::from("2"),
                type_name: String::from("int"),
                variables_ref: 0,
                evaluate_name: Some(String::from("data['n']")),
            }],
        );
    }
    app.refresh_debug_panel();

    let watch_pos = app
        .run_debug
        .debug_rows
        .iter()
        .position(|r| {
            matches!(
                &r.kind,
                DebugRowKind::Watch {
                    reference: 7,
                    expanded: true,
                    ..
                }
            )
        })
        .expect("watch row stays marked expanded");
    assert!(
        matches!(
            &app.run_debug.debug_rows[watch_pos + 1].kind,
            DebugRowKind::Variable { name, reference: 8, expandable: true, .. } if name == "0"
        ),
        "first watch child must render directly under the expanded watch row"
    );
    assert!(
        matches!(
            &app.run_debug.debug_rows[watch_pos + 2].kind,
            DebugRowKind::Variable { name, reference: 9, expandable: true, .. } if name == "1"
        ),
        "second watch child must render under the expanded watch row"
    );

    let repl_pos = app
        .run_debug
        .debug_rows
        .iter()
        .position(|r| {
            matches!(
                &r.kind,
                DebugRowKind::ReplResult {
                    reference: 11,
                    expanded: true,
                    ..
                }
            )
        })
        .expect("REPL result row stays marked expanded");
    assert!(
        matches!(
            &app.run_debug.debug_rows[repl_pos + 1].kind,
            DebugRowKind::Variable { name, value, .. } if name == "'n'" && value == "2"
        ),
        "REPL result child must render directly under the expanded REPL row"
    );

    assert!(
        matches!(
            &app.debug_row_menu(repl_pos)[0].1,
            MenuAction::CopyDebugValue {
                expression: None,
                ..
            }
        ),
        "copying a result must never repeat the command"
    );
    // A debugger can return the same object again as one of its own
    // descendants. Show the back edge once, without recursing through it.
    app.debug.sessions.focused_mut().unwrap().variables.insert(
        8,
        vec![Variable {
            name: "owner".into(),
            value: "[...]".into(),
            type_name: "list".into(),
            variables_ref: 7,
            evaluate_name: None,
        }],
    );
    app.debug.expanded.extend([7, 8]);
    app.refresh_debug_panel();
    let back_edge = debug_row_index(&app, "owner").unwrap();
    assert!(matches!(
        &app.run_debug.debug_rows[back_edge].kind,
        DebugRowKind::Variable {
            parent_ref: 8,
            expandable: false,
            ..
        }
    ));
    assert!(app.run_debug.debug_rows.len() < 30);

    // The next stop uses different ids. An open watch reopens and asks
    // for the new children, the old console result disappears.
    let (_, named) = app.debug.sessions.iter_named_mut_indexed().next().unwrap();
    named.backlog.push(DapEvent::Continued);
    named.backlog.push(DapEvent::Stopped {
        thread_id: 1,
        reason: "step".into(),
    });
    named.backlog.push(DapEvent::Evaluated {
        context: "watch".into(),
        expression: "data[\"users\"]".into(),
        result: "[{}]".into(),
        success: true,
        variables_ref: 17,
    });
    app.poll_dap();
    assert!(app.debug.repl_results.is_empty());
    assert!(app.debug.expanded.is_empty());
    assert!(app.run_debug.debug_rows.iter().any(|r| matches!(
        r.kind,
        DebugRowKind::Watch {
            reference: 17,
            expanded: true,
            ..
        }
    )));
    app.remove_watch_expression(0);
    assert!(app.watch_expanded.is_empty() && app.watch_refs.is_empty());
    // Stop the session so the recording adapter flushes stdin, then confirm
    // `variables` requests were sent for both references 7 and 11.
    app.debug_stop();
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(2),
        "adapter log contains variables requests for watch refs 7 and 17 and REPL ref 11",
        || {
            std::fs::read_to_string(&log)
                .map(|w| {
                    w.contains("\"command\":\"variables\"")
                        && w.contains("\"variablesReference\":7")
                        && w.contains("\"variablesReference\":11")
                        && w.contains("\"variablesReference\":17")
                })
                .unwrap_or(false)
        },
    );
}

/// #976: the console and both assignment requests update the same stopped
/// frame. Count watch evaluations as well, since a watch can have side effects.
#[test]
fn debug_repl_evaluation_refreshes_variables_and_set_variable_updates_row() {
    if !has_python3() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let script = tmp.path().join("work.py");
    std::fs::write(&script, "total = 1\nprint(total)\n").unwrap();
    let log = tmp.path().join("requests.jsonl");
    let adapter = tmp.path().join("fake.py");
    std::fs::write(
        &adapter,
        r#"import json, sys
total = "1"
seq = 0
def send(**msg):
    global seq
    seq += 1
    raw = json.dumps(dict(seq=seq, **msg)).encode()
    sys.stdout.buffer.write(f"Content-Length: {len(raw)}\r\n\r\n".encode() + raw)
    sys.stdout.buffer.flush()
while True:
    header = sys.stdin.buffer.readline()
    if not header:
        break
    length = int(header.split(b":")[1])
    while sys.stdin.buffer.readline().strip():
        pass
    req = json.loads(sys.stdin.buffer.read(length))
    with open(sys.argv[1], "a") as f:
        f.write(json.dumps(req) + "\n")
    cmd = req["command"]
    args = req.get("arguments", {})
    body = {}
    ok = True
    if cmd == "initialize":
        body = dict(supportsSetVariable=True, supportsSetExpression=True)
    elif cmd == "threads":
        body = dict(threads=[dict(id=1, name="main")])
    elif cmd == "stackTrace":
        body = dict(stackFrames=[dict(id=10, name="work", line=2, source=dict(path=sys.argv[2]))])
    elif cmd == "scopes":
        body = dict(scopes=[dict(name="Locals", variablesReference=100)])
    elif cmd == "variables":
        body = dict(variables=[dict(name="total", value=total, type="int",
                                    variablesReference=0, evaluateName="obj.total")])
    elif cmd == "evaluate":
        if args["context"] == "repl" and args["expression"] == "total = 100":
            total = "100"
        body = dict(result=str(int(total) * 10) if args["context"] == "watch" else "")
    elif cmd in ("setVariable", "setExpression"):
        ok = args["value"].isdigit()
        if ok:
            total = args["value"]
            body = dict(value=total, type="int", variablesReference=0)
    send(type="response", request_seq=req["seq"], success=ok, command=cmd, body=body,
         message="" if ok else "integer required")
    if cmd == "initialize":
        send(type="event", event="initialized")
    elif cmd == "configurationDone":
        send(type="event", event="stopped", body=dict(reason="breakpoint", threadId=1))
    elif cmd == "disconnect":
        break
"#,
    )
    .unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    assert!(app.open_file_at_launch(&script));
    let session = crate::dap::session::DapSession::launch_with(
        "python3",
        &[
            adapter.display().to_string(),
            log.display().to_string(),
            script.display().to_string(),
        ],
        tmp.path(),
        serde_json::json!({"type": "request", "command": "launch", "arguments": {}}),
        std::collections::BTreeMap::new(),
    )
    .unwrap();
    app.adopt_debug_session("Fake", session, LaunchSlot::Replace);
    app.add_watch_expression(String::from("total * 10"));
    app.inline_values_enabled = true;
    let check = |app: &mut App, value: &str| {
        let watch = format!("{value}0");
        let ready = |a: &App| {
            a.debug
                .sessions
                .focused()
                .and_then(|s| s.lookup_local("total"))
                .is_some_and(|v| v.value == value)
                && a.watch_vals.get("total * 10") == Some(&(watch.clone(), true))
                && a.editor.inline_values.get(&1) == Some(&format!("total = {value}"))
        };
        poll_until(app, ready);
        assert!(
            ready(app),
            "expected {value}, watches {:?}, inline {:?}",
            app.watch_vals,
            app.editor.inline_values
        );
    };
    check(&mut app, "1");
    app.run_debug.repl_input = String::from("total = 100");
    app.debug_repl_submit();
    check(&mut app, "100");

    let idx = debug_row_index(&app, "total").unwrap();
    run_debug_menu_entry(&mut app, idx, "Set Value");
    let prompt = app.input_prompt.as_mut().unwrap();
    assert_eq!(prompt.value, "100");
    prompt.value = String::from("250");
    app.submit_input_prompt();
    check(&mut app, "250");

    app.sidebar_view = SidebarView::RunDebug;
    app.show_tree = true;
    app.focus_pane(Pane::Tree);
    app.run_debug.row_cursor = Some(idx);
    app.debug.sessions.focused_mut().unwrap().capabilities["supportsSetVariable"] = false.into();
    press_in_run_debug(&mut app, KeyCode::F(2));
    app.input_prompt.as_mut().unwrap().value = String::from("bad");
    app.submit_input_prompt();
    poll_until(&mut app, |a| a.status.contains("integer required"));
    assert!(app.status.contains("integer required"), "{}", app.status);
    check(&mut app, "250");
    press_in_run_debug(&mut app, KeyCode::Enter);
    app.input_prompt.as_mut().unwrap().value = String::from("90");
    app.submit_input_prompt();
    check(&mut app, "90");
    let requests: Vec<serde_json::Value> = std::fs::read_to_string(log)
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    let writes: Vec<_> = requests
        .iter()
        .filter(|r| matches!(r["command"].as_str(), Some("setVariable" | "setExpression")))
        .collect();
    assert_eq!(writes.len(), 3);
    assert_eq!(writes[0]["command"], "setVariable");
    assert_eq!(
        writes[0]["arguments"],
        serde_json::json!({"name":"total","variablesReference":100,"value":"250"})
    );
    assert_eq!(writes[2]["command"], "setExpression");
    assert_eq!(
        writes[2]["arguments"],
        serde_json::json!({"expression":"obj.total","frameId":10,"value":"90"})
    );
    assert_eq!(
        requests
            .iter()
            .filter(|r| r["arguments"]["context"] == "watch")
            .count(),
        4
    );
    app.debug_stop();
}

/// A prompt left open across a step cannot assign to reused ids. Without
/// capabilities neither the menu nor F2 offers a write.
#[test]
fn set_debug_variable_rejects_unsupported_and_stale_targets() {
    let tmp = tempfile::tempdir().unwrap();
    let Some(mut app) = app_paused_with_a_payload(tmp.path(), false) else {
        return;
    };
    let idx = debug_row_index(&app, "payload").unwrap();
    assert!(!debug_menu_labels(&app.debug_row_menu(idx)).contains(&"Set Value"));
    app.sidebar_view = SidebarView::RunDebug;
    app.show_tree = true;
    app.focus_pane(Pane::Tree);
    app.run_debug.row_cursor = Some(idx);
    press_in_run_debug(&mut app, KeyCode::F(2));
    assert!(app.input_prompt.is_none());
    let session = app.debug.sessions.focused_mut().unwrap();
    session.capabilities = serde_json::Value::Null;
    assert!(
        session
            .variable_target(5, "payload", Some("payload"))
            .is_none()
    );
    session.capabilities["supportsSetExpression"] = true.into();
    assert!(session.variable_target(5, "payload", None).is_none());
    run_debug_menu_entry(&mut app, idx, "Set Value");
    app.input_prompt.as_mut().unwrap().value = "42".into();
    app.debug.sessions.focused_mut().unwrap().load_frame(11);
    poll_until(&mut app, |a| {
        a.debug
            .sessions
            .focused()
            .unwrap()
            .lookup_local("payload")
            .is_some()
    });
    assert!(
        app.debug
            .sessions
            .focused()
            .unwrap()
            .lookup_local("payload")
            .is_some()
    );
    app.submit_input_prompt();
    assert!(
        app.status.contains("Could not set payload"),
        "{}",
        app.status
    );
    app.debug_stop();
}

/// #1546: variable, watch, and frame context menus copy full values via the
/// `clipboard` context (with the latest request winning), copy expressions,
/// add/remove watch entries, and copy the full call stack.
#[test]
fn debug_row_menus_copy_value_expression_watch_and_call_stack() {
    let tmp = tempfile::tempdir().unwrap();
    let Some(mut app) = app_paused_with_a_payload(tmp.path(), true) else {
        return;
    };
    let idx = debug_row_index(&app, "payload").unwrap();
    assert_eq!(
        debug_menu_labels(&app.debug_row_menu(idx)),
        ["Copy Value", "Copy as Expression", "Add to Watch"]
    );

    // Copy Value fetches the full value from the adapter in `clipboard` context.
    crate::clipboard::test_clip::mock_write("before");
    run_debug_menu_entry(&mut app, idx, "Copy Value");
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(500),
        "the clipboard evaluate",
        || {
            app.poll_dap();
            crate::clipboard::test_clip::mock_read().as_deref() != Some("before")
        },
    );
    assert_eq!(
        crate::clipboard::test_clip::mock_read().as_deref(),
        Some(r#"'{"user": "ada", "token": "FULL"}'"#)
    );
    assert!(
        app.status.starts_with("Copied value"),
        "status: {}",
        app.status
    );

    // A second Copy Value supersedes an earlier pending clipboard evaluate.
    crate::clipboard::test_clip::mock_write("before");
    run_debug_menu_entry(&mut app, idx, "Copy Value");
    app.copy_debug_value(Some(String::from("other")), String::from("shown"));
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(500),
        "both clipboard evaluates",
        || {
            app.poll_dap();
            crate::clipboard::test_clip::mock_read().as_deref() != Some("before")
        },
    );
    assert_eq!(
        crate::clipboard::test_clip::mock_read().as_deref(),
        Some("FULL other")
    );

    // Copy as Expression and Add to Watch use `evaluateName`.
    crate::clipboard::test_clip::mock_write("before");
    run_debug_menu_entry(&mut app, idx, "Copy as Expression");
    assert_eq!(
        crate::clipboard::test_clip::mock_read().as_deref(),
        Some("payload")
    );
    run_debug_menu_entry(&mut app, idx, "Add to Watch");
    assert_eq!(app.watch_exprs, ["payload"]);
    assert!(
        debug_row_index(&app, "payload").is_some(),
        "the WATCH section lists it"
    );
    app.remove_watch_expression(0);

    // Watch row offers Copy Value, Copy Expression, and Remove Expression.
    app.add_watch_expression(String::from("len(payload)"));
    app.refresh_debug_panel();
    let watch_idx = debug_row_index(&app, "len(payload)").unwrap();
    let watch_labels: Vec<String> = app
        .debug_row_menu(watch_idx)
        .into_iter()
        .map(|(l, _)| l)
        .collect();
    assert_eq!(
        watch_labels,
        ["Copy Value", "Copy Expression", "Remove Expression"]
    );
    crate::clipboard::test_clip::mock_write("before");
    run_debug_menu_entry(&mut app, watch_idx, "Copy Expression");
    assert_eq!(
        crate::clipboard::test_clip::mock_read().as_deref(),
        Some("len(payload)")
    );
    run_debug_menu_entry(&mut app, watch_idx, "Remove Expression");
    assert!(app.watch_exprs.is_empty());

    // Frame row's Copy Call Stack copies every frame innermost first.
    app.refresh_debug_panel();
    let frame_idx = debug_row_index(&app, "<module>").unwrap();
    crate::clipboard::test_clip::mock_write("before");
    run_debug_menu_entry(&mut app, frame_idx, "Copy Call Stack");
    let copied = crate::clipboard::test_clip::mock_read();
    app.debug_stop();
    assert_eq!(
        copied.as_deref(),
        Some("main (/w/s.py:6)\n<module> (/w/s.py:9)")
    );
}

/// #1546 negative: an adapter without `supportsClipboardContext` copies the
/// shown value immediately; headers, scopes, and out-of-range rows offer no
/// menu, and variables without `evaluateName` offer only Copy Value.
#[test]
fn debug_row_menus_without_clipboard_support_or_evaluate_name() {
    use crate::widgets::run_debug::{DebugRow, DebugRowKind};

    // 1. Adapter lacking `supportsClipboardContext` copies the shown value immediately.
    let tmp = tempfile::tempdir().unwrap();
    if let Some(mut app) = app_paused_with_a_payload(tmp.path(), false) {
        crate::clipboard::test_clip::mock_write("before");
        let idx = debug_row_index(&app, "payload").unwrap();
        run_debug_menu_entry(&mut app, idx, "Copy Value");
        let copied = crate::clipboard::test_clip::mock_read();
        app.debug_stop();
        assert_eq!(copied.as_deref(), Some(r#"'{"user": "ada"..."#));
    }

    // 2. Non-expression rows and variables lacking `evaluateName`.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.run_debug.debug_rows = vec![
        DebugRow {
            indent: 0,
            kind: DebugRowKind::Header {
                title: String::from("VARIABLES"),
            },
        },
        DebugRow {
            indent: 1,
            kind: DebugRowKind::Scope {
                name: String::from("Locals"),
                index: 0,
                open: None,
            },
        },
        DebugRow {
            indent: 2,
            kind: DebugRowKind::Variable {
                parent_ref: 1,
                reference: 0,
                expandable: false,
                expanded: false,
                name: String::from("n"),
                value: String::from("42"),
                type_name: String::from("int"),
                evaluate_name: None,
            },
        },
    ];
    assert!(app.debug_row_menu(0).is_empty());
    assert!(app.debug_row_menu(1).is_empty());
    assert!(app.debug_row_menu(9).is_empty(), "past the last row");
    assert_eq!(debug_menu_labels(&app.debug_row_menu(2)), ["Copy Value"]);
    crate::clipboard::test_clip::mock_write("before");
    run_debug_menu_entry(&mut app, 2, "Copy Value");
    assert_eq!(
        crate::clipboard::test_clip::mock_read().as_deref(),
        Some("42"),
        "no session: the shown value is copied as it is"
    );
}

const STOPPED_EVENT: &str =
    r#"{"seq":1,"type":"event","event":"stopped","body":{"reason":"breakpoint","threadId":1}}"#;
const EXITED_EVENT: &str = r#"{"seq":1,"type":"event","event":"exited","body":{"exitCode":0}}"#;
const TERMINATED_EVENT: &str = r#"{"seq":2,"type":"event","event":"terminated"}"#;

/// #567: a background member's output reaches the console tagged with its name
/// without stealing focus, while a background stop focuses the exact member
/// that stopped (even when compound member names repeat) and replays the stop.
#[test]
fn background_member_output_tags_name_and_stop_focuses_exact_member() {
    // 1. Background output is tagged `[A]` and leaves focus on `B`.
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.debug.sessions.push(
        "A",
        stub_emitting(&[
            r#"{"seq":1,"type":"event","event":"output","body":{"category":"stdout","output":"hello from A\n"}}"#,
        ]),
    );
    app.debug.sessions.push("B", stub_member(false));
    app.debug.sessions.focus(1);
    poll_until(&mut app, |a| {
        a.debug
            .console
            .iter()
            .any(|l| l.text.contains("hello from A"))
    });
    assert!(
        app.debug
            .console
            .iter()
            .any(|l| l.text == "[A] hello from A"),
        "console: {:?}",
        app.debug.console
    );
    assert_eq!(
        app.debug.sessions.focused_name(),
        Some("B"),
        "output alone does not steal focus"
    );
    app.debug_stop();

    // 2. A background stop focuses the stopped member and replays the stop handler.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.debug
        .sessions
        .push("A", stub_emitting(&[STOPPED_EVENT]));
    app.debug.sessions.push("B", stub_member(false));
    app.debug.sessions.focus(1);
    poll_until(&mut app, |a| a.debug.sessions.focused_name() == Some("A"));
    assert_eq!(app.debug.sessions.focused_name(), Some("A"));
    assert!(app.status.contains("A stopped"), "status: {}", app.status);
    assert_eq!(
        app.run_debug.feedback.as_deref(),
        Some("Paused (breakpoint)"),
        "the stop replays through the normal handler once A is focused"
    );
    app.debug_stop();

    // 3. Duplicate member names focus the specific index that stopped.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.debug.sessions.push("A", stub_member(false));
    app.debug
        .sessions
        .push("A", stub_emitting(&[STOPPED_EVENT]));
    app.debug.sessions.push("B", stub_member(false));
    app.debug.sessions.focus(2);
    poll_until(&mut app, |a| a.debug.sessions.focused_index() != 2);
    assert_eq!(
        app.debug.sessions.focused_index(),
        1,
        "the second A stopped"
    );
    app.debug_stop();
}

/// #567: same-poll member lifecycle races — a background stop still lands on
/// the right member when an earlier one terminates alongside, `exited` +
/// `terminated` in one poll removes the member only once, and a focused member
/// terminating alongside another member stopping is still removed.
#[test]
fn poll_dap_handles_simultaneous_member_exits_and_stops_across_sessions() {
    let tmp = tempfile::tempdir().unwrap();

    // 1. Earlier member ends in the same poll a later member stops.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.debug.sessions.push(
        "Gone",
        stub_emitting(&[r#"{"seq":1,"type":"event","event":"terminated"}"#]),
    );
    app.debug
        .sessions
        .push("Stops", stub_emitting(&[STOPPED_EVENT]));
    app.debug.sessions.push("Watched", stub_member(false));
    app.debug.sessions.focus(2);
    poll_until(&mut app, |a| {
        a.debug.sessions.len() == 2 && a.debug.sessions.focused_name() == Some("Stops")
    });
    assert_eq!(app.debug.sessions.names(), vec!["Stops", "Watched"]);
    assert_eq!(app.debug.sessions.focused_name(), Some("Stops"));
    app.debug_stop();

    // 2. Both `exited` and `terminated` in one poll remove `A` only once.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.debug
        .sessions
        .push("A", stub_emitting(&[EXITED_EVENT, TERMINATED_EVENT]));
    app.debug.sessions.push("B", stub_member(false));
    app.debug.sessions.push("C", stub_member(false));
    app.debug.sessions.focus(2);
    std::thread::sleep(std::time::Duration::from_millis(300));
    poll_until(&mut app, |a| {
        !a.debug.sessions.names().contains(&String::from("A"))
    });
    assert_eq!(
        app.debug.sessions.names(),
        vec![String::from("B"), String::from("C")]
    );
    app.debug_stop();

    // 3. Focused member terminating as a background member stops is still removed.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.debug
        .sessions
        .push("S", stub_emitting(&[STOPPED_EVENT]));
    app.debug
        .sessions
        .push("F", stub_emitting(&[TERMINATED_EVENT]));
    app.debug.sessions.focus(1);
    std::thread::sleep(std::time::Duration::from_millis(300));
    poll_until(&mut app, |a| {
        a.debug.sessions.names() == vec![String::from("S")]
    });
    assert_eq!(
        app.debug.sessions.names(),
        vec![String::from("S")],
        "F ended and must go"
    );
    app.debug_stop();
}

/// #567: `switch_debug_session` reports when only one session runs, cycles
/// members (and matches its keybinding), and replays a queued background stop
/// once that member takes focus.
#[test]
fn switch_debug_session_cycles_members_and_replays_queued_stop() {
    use crate::dap::session::DapEvent;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.debug.sessions.push("A", stub_member(false));
    app.switch_debug_session();
    assert_eq!(app.status, "Only one debug session is running");
    app.debug.sessions.push("B", stub_member(false));
    assert_eq!(app.debug.sessions.focused_name(), Some("B"));

    // Queue a stop on background member A; it stays dormant until switched to.
    let (_, a) = app
        .debug
        .sessions
        .iter_named_mut_indexed()
        .find(|(i, _)| *i == 0)
        .unwrap();
    a.backlog.push(DapEvent::Stopped {
        thread_id: 1,
        reason: String::from("exception"),
    });
    app.poll_dap();
    assert_ne!(
        app.run_debug.feedback.as_deref(),
        Some("Paused (exception)"),
        "not replayed while A is in the background"
    );

    app.switch_debug_session();
    assert_eq!(app.debug.sessions.focused_name(), Some("A"));
    assert!(
        app.status.starts_with("Debugging A"),
        "status: {}",
        app.status
    );
    app.poll_dap();
    assert_eq!(
        app.run_debug.feedback.as_deref(),
        Some("Paused (exception)")
    );
    app.switch_debug_session();
    assert_eq!(app.debug.sessions.focused_name(), Some("B"));
    assert!(is_switch_debug_session_key(key(
        KeyCode::Char('g'),
        KeyModifiers::SUPER | KeyModifiers::ALT | KeyModifiers::SHIFT,
    )));
    assert!(!is_switch_debug_session_key(key(
        KeyCode::Char('g'),
        KeyModifiers::SUPER | KeyModifiers::ALT,
    )));
    app.debug_stop();
}

/// A stand-in debug adapter (#864) that stops on an exception as soon as it
/// is configured, advertising `exceptionInfo`. With `answer_at_once` it
/// answers that request as it comes; otherwise it holds the answer until
/// `continue`, then prints `MARKER`, after which the late answer has been
/// read.
fn exception_stop_adapter(dir: &Path, answer_at_once: bool) -> crate::dap::session::DapSession {
    let script = format!(
        r#"
import json, sys
AT_ONCE = {at_once}
seq = [1000]
held = []
def read():
    length = None
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        line = line.strip()
        if not line:
            break
        if line.lower().startswith(b"content-length:"):
            length = int(line.split(b":")[1])
    return json.loads(sys.stdin.buffer.read(length))
def send(msg):
    seq[0] += 1
    msg["seq"] = seq[0]
    body = json.dumps(msg).encode()
    sys.stdout.buffer.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
    sys.stdout.buffer.flush()
def reply(req, body=None):
    send({{"type": "response", "request_seq": req["seq"], "success": True,
          "command": req["command"], "body": body or {{}}}})
def answer(req):
    reply(req, {{"exceptionId": "KeyError", "description": "'x'"}})
while True:
    req = read()
    if req is None:
        break
    c = req["command"]
    if c == "initialize":
        reply(req, {{"supportsExceptionInfoRequest": True}})
        send({{"type": "event", "event": "initialized"}})
    elif c == "configurationDone":
        reply(req)
        send({{"type": "event", "event": "stopped", "body": {{"reason": "exception", "threadId": 1}}}})
    elif c == "exceptionInfo":
        if AT_ONCE:
            answer(req)
        else:
            held.append(req)
    elif c == "continue":
        reply(req)
        for h in held:
            answer(h)
        send({{"type": "event", "event": "output", "body": {{"category": "stdout", "output": "MARKER\n"}}}})
    elif c == "disconnect":
        reply(req)
        break
    else:
        reply(req)
"#,
        at_once = if answer_at_once { "True" } else { "False" }
    );
    let path = dir.join("fake_dap.py");
    std::fs::write(&path, script).unwrap();
    crate::dap::session::DapSession::launch_with(
        "python3",
        &[path.display().to_string()],
        dir,
        serde_json::json!({"type": "request", "command": "launch", "arguments": {}}),
        std::collections::BTreeMap::new(),
    )
    .expect("python3 spawns")
}

/// #864: an `exceptionInfo` answer arriving while stopped names the exception
/// on the status line and panel, whereas a late answer arriving after Continue
/// must not say "Paused" or surface the stale exception.
#[test]
fn exception_info_names_exception_while_stopped_and_ignores_late_answer_after_continue() {
    use crate::dap::session::SessionPhase;
    if !has_python3() {
        return;
    }

    // 1. Answered while stopped: names the exception on status and panel.
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.debug
        .sessions
        .push("P", exception_stop_adapter(tmp.path(), true));
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(500),
        "the exception to be named",
        || {
            app.poll_dap();
            app.status.contains("KeyError")
        },
    );
    let feedback = app.run_debug.feedback.clone();
    let status = app.status.clone();
    app.debug_stop();
    assert_eq!(status, "Paused on exception: KeyError: 'x'");
    assert_eq!(
        feedback.as_deref(),
        Some("Paused (exception): KeyError: 'x'")
    );

    // 2. Held until after Continue: late answer must not overwrite running state.
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.debug
        .sessions
        .push("P", exception_stop_adapter(tmp.path(), false));
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(500),
        "the exception stop",
        || {
            app.poll_dap();
            app.debug
                .sessions
                .focused()
                .is_some_and(|s| s.phase == SessionPhase::Stopped)
        },
    );
    app.debug_start_or_continue();
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(500),
        "the late answer and the marker after it",
        || {
            app.poll_dap();
            app.debug.console.iter().any(|l| l.text == "MARKER")
        },
    );
    let status = app.status.clone();
    let feedback = app.run_debug.feedback.clone().unwrap_or_default();
    app.debug_stop();
    assert!(!status.contains("Paused"), "status: {status}");
    assert!(!feedback.contains("KeyError"), "feedback: {feedback}");
}

/// #1403: both kinds of rejection keep the original stop. The menu
/// uses its clicked line even if the caret is somewhere else, and an
/// action left over from an old stop is harmless.
#[test]
fn jump_to_cursor_moves_the_marker_only_after_the_adapter_stops() {
    use crate::widgets::command_palette::Command;
    if !has_python3() {
        return;
    }
    let (tmp, src, _, session) = crate::dap::session::tests::goto_targets_session(true, false);
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    assert!(app.open_file_at_launch(&src));
    app.focus_pane(Pane::Editor);
    let title = "Debug: Jump to Cursor";
    assert!(!run_palette_row_titled(&mut app, title));
    app.run_command(Command::DebugJumpToCursor);
    assert_eq!(app.status, "Jump to Cursor: no debug session");
    app.debug.sessions.push("app.py", session);
    let start = (src.clone(), 1);
    poll_until(&mut app, |a| a.editor.stop_line.as_ref() == Some(&start));
    assert_eq!(app.editor.stop_line.as_ref(), Some(&start));

    app.editor.cursor_row = 4;
    assert!(run_palette_row_titled(&mut app, title));
    poll_until(&mut app, |a| a.status == "Can't jump to line 5");
    assert_eq!(app.status, "Can't jump to line 5");
    assert_eq!(app.editor.stop_line.as_ref(), Some(&start));

    app.editor.cursor_row = 5;
    app.handle_key(key(
        KeyCode::F(10),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ))
    .unwrap();
    poll_until(&mut app, |a| a.status == "Can't jump to line 6");
    assert_eq!(app.status, "Can't jump to line 6");
    assert_eq!(app.editor.stop_line.as_ref(), Some(&start));

    app.open_text_menu(6, 0, (10, 10));
    let menu = app.context_menu.take().unwrap();
    assert!(menu_action_of(&menu.items, "Run to Cursor").is_some());
    let action = menu_action_of(&menu.items, "Jump to Cursor")
        .unwrap()
        .clone();
    app.dispatch_menu_action(action.clone(), src.clone());
    let jumped = (src.clone(), 7);
    poll_until(&mut app, |a| a.editor.stop_line.as_ref() == Some(&jumped));
    assert_eq!(app.editor.stop_line.as_ref(), Some(&jumped));
    assert_eq!(app.run_debug.feedback.as_deref(), Some("Paused (goto)"));
    app.dispatch_menu_action(action, src.clone());
    assert!(app.status.contains("paused frame changed"));

    app.debug.sessions.focused_mut().unwrap().capabilities = serde_json::json!({});
    app.open_text_menu(6, 0, (10, 10));
    let menu = app.context_menu.take().unwrap();
    assert!(menu_action_of(&menu.items, "Run to Cursor").is_some());
    assert!(menu_action_of(&menu.items, "Jump to Cursor").is_none());
    assert!(!run_palette_row_titled(&mut app, title));
    app.run_command(Command::DebugJumpToCursor);
    assert_eq!(
        app.status,
        "Jump to Cursor is not supported by this debugger"
    );
    app.debug_stop();
}

/// #1543, #611: Continue/Step/Step Into Target commands are listed & bindable;
/// Continue and Run to Cursor report cleanly with no session; paused Step Out
/// sends `stepOut`, and Step Into Target opens a picker for multiple calls and
/// steps directly without a picker for one or zero targets.
#[test]
fn step_and_run_to_cursor_commands_palette_and_step_into_target() {
    use crate::widgets::command_palette::{ALL_COMMANDS, Command};
    for (title, id) in [
        ("Debug: Continue", "continue"),
        ("Debug: Step Into", "step_into"),
        ("Debug: Step Out", "step_out"),
        ("Debug: Step Into Target", "step_into_target"),
    ] {
        let cmd = Command::from_id(id).unwrap_or_else(|| panic!("no command {id}"));
        assert_eq!(cmd.title(), title);
        assert!(ALL_COMMANDS.contains(&cmd));
    }
    assert_eq!(
        Command::from_id("step_into").unwrap().keybinding_hint(),
        "F11"
    );
    assert_eq!(
        Command::from_id("step_out").unwrap().keybinding_hint(),
        "Shift+F11"
    );

    // No-session guards for Continue and Run to Cursor (+ Ctrl+F10 key predicate).
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "a.py", "x = 1\n");
    assert!(run_palette_row_titled(&mut app, "Debug: Continue"));
    assert!(app.debug.sessions.is_empty());
    assert_eq!(app.status, "No debug session to continue");
    assert!(is_run_to_cursor_key(key(
        KeyCode::F(10),
        KeyModifiers::CONTROL
    )));
    assert!(!is_run_to_cursor_key(key(
        KeyCode::F(10),
        KeyModifiers::NONE
    )));
    app.debug_run_to_cursor();
    assert_eq!(app.status, "Run to Cursor: no debug session");

    // Paused session: Step Out, Step Into Target picker (3 calls), and direct
    // stepIn with 1 or 0 targets (no picker).
    let log = tmp.path().join("requests.log");
    let mut session = recording_member(&log);
    session.phase = crate::dap::session::SessionPhase::Stopped;
    session.stopped_thread = Some(1);
    app.debug.sessions.push("app.py", session);
    let sent = |needle: &str| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if std::fs::read_to_string(&log).is_ok_and(|s| s.contains(needle)) {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        false
    };
    assert!(run_palette_row_titled(&mut app, "Debug: Step Out"));
    assert!(sent("\"command\":\"stepOut\""));

    app.offer_step_in_targets(
        vec![
            (1, String::from("load('data.csv')")),
            (2, String::from("scale(2)")),
            (3, String::from("transform(...)")),
        ],
        0,
    );
    let picker = app
        .list_picker
        .as_ref()
        .expect("several calls open a picker");
    assert_eq!(picker.title, "Step Into Target");
    let labels: Vec<&str> = picker.rows.iter().map(|r| r.label.as_str()).collect();
    assert_eq!(labels, ["load('data.csv')", "scale(2)", "transform(...)"]);
    app.handle_key(key(KeyCode::Down, KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(
        sent("\"targetId\":2"),
        "{:?}",
        std::fs::read_to_string(&log)
    );

    // One target or zero targets step immediately without opening a picker.
    app.offer_step_in_targets(vec![(9, String::from("only()"))], 0);
    assert!(app.list_picker.is_none());
    app.offer_step_in_targets(Vec::new(), 0);
    assert!(app.list_picker.is_none());
    // A reply tagged with a superseded inspection never steps or opens a picker.
    app.offer_step_in_targets(vec![(11, String::from("stale()"))], 999);
    app.offer_step_in_targets(Vec::new(), 999);
    assert!(app.list_picker.is_none());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut text = String::new();
    while std::time::Instant::now() < deadline {
        text = std::fs::read_to_string(&log).unwrap_or_default();
        if text.matches("\"command\":\"stepIn\"").count() >= 3 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    app.debug_stop();
    assert!(text.contains("\"targetId\":9"), "{text}");
    assert!(!text.contains("\"targetId\":11"), "{text}");
    assert_eq!(text.matches("\"command\":\"stepIn\"").count(), 3, "{text}");
}

/// #2753: the BREAKPOINTS list orders entries by file then line, clicking opens
/// the target file at its 0-based row, `✕` removes a breakpoint and its
/// condition, and two `✕` clicks in one burst remove the two clicked entries.
#[test]
fn breakpoints_list_orders_jumps_removes_and_handles_burst_clicks() {
    let (_tmp, mut app, a, _b) = app_with_breakpoints();
    let shown: Vec<(String, Option<String>)> = app
        .breakpoint_items()
        .into_iter()
        .map(|i| (i.label, i.detail))
        .collect();
    assert_eq!(
        shown,
        vec![
            (String::from("a.rs:1"), None),
            (String::from("a.rs:3"), Some(String::from("if n > 2"))),
            (String::from("b.rs:4"), Some(String::from("log at {i}"))),
        ]
    );

    // Clicking a row jumps to line 1 (row 0) of its file.
    app.sync_breakpoint_list();
    let first_idx = app
        .run_debug
        .breakpoints
        .iter()
        .position(|i| i.label == "a.rs:1")
        .unwrap();
    app.breakpoint_list_click(first_idx, false);
    assert_eq!(app.editor.path.as_deref(), Some(a.as_path()));
    assert_eq!(app.editor.cursor_row, 0, "line 1, 0-based");

    // Removing a conditional breakpoint drops both the breakpoint and its condition.
    let cond_idx = app
        .run_debug
        .breakpoints
        .iter()
        .position(|i| i.label == "a.rs:3")
        .unwrap();
    app.breakpoint_list_click(cond_idx, true);
    assert!(!app.editor.breakpoints[&a].contains(&3));
    assert!(
        app.editor.breakpoints[&a].contains(&1),
        "only that one goes"
    );
    assert!(
        !app.editor.breakpoint_conditions.contains_key(&a),
        "removing the last condition also removes its empty map"
    );
    assert_eq!(app.run_debug.breakpoints.len(), 2, "the list follows");

    // Two `✕` clicks in one burst remove the two drawn rows, not a shifted row.
    let (_tmp2, mut app, a, b) = app_with_breakpoints();
    app.set_sidebar_view(SidebarView::RunDebug);
    app.sync_breakpoint_list();
    let term = draw_terminal(&mut app, 100, 40);
    let buf = term.backend().buffer();
    let remove_cell = |label: &str| {
        let (_, y) = find_painted(&term, label, 0..100).unwrap_or_else(|| panic!("{label} drawn"));
        let x = (0..100)
            .find(|&x| buf[(x, y)].symbol() == "\u{2715}")
            .unwrap_or_else(|| panic!("{label}'s remove button drawn"));
        (x, y)
    };
    let (first, second) = (remove_cell("a.rs:1"), remove_cell("a.rs:3"));
    left_click(&mut app, first.0, first.1);
    left_click(&mut app, second.0, second.1);
    assert!(
        !app.editor.breakpoints.contains_key(&a),
        "a.rs:1 and a.rs:3 are gone: {:?}",
        app.editor.breakpoints
    );
    assert!(
        app.editor.breakpoints[&b].contains(&4),
        "b.rs:4 was never clicked"
    );
}

fn resolved_attach(json: &str) -> crate::dap::configs::ResolvedConfig {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join(".vscode")).unwrap();
    std::fs::write(tmp.path().join(".vscode/launch.json"), json).unwrap();
    let cfg = crate::dap::configs::discover_configs(tmp.path())
        .into_iter()
        .next()
        .expect("one config");
    let ctx = crate::dap::configs::SubstCtx {
        workspace_folder: tmp.path().to_path_buf(),
        ..Default::default()
    };
    crate::dap::configs::resolve(&cfg, &ctx).expect("resolves")
}

/// #1418, #1417: Go remote attach validates missing fields and connects to a
/// headless Delve port, and Python remote attach talks directly to a listening
/// debugpy port.
#[test]
fn remote_attach_reaches_headless_delve_and_debugpy_port() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let rc = resolved_attach(
        r#"{ "configurations": [ { "name": "Bare", "type": "go", "request": "attach" } ] }"#,
    );
    app.launch_resolved_config(rc);
    assert!(
        app.status.contains(
            r#"config "Bare": a go attach needs a "processId", or "mode": "remote" with a "port""#
        ),
        "{}",
        app.status
    );
    let rc = resolved_attach(
        r#"{ "configurations": [ { "name": "No port", "type": "go", "request": "attach", "mode": "remote" } ] }"#,
    );
    app.launch_resolved_config(rc);
    assert!(
        app.status
            .contains(r#"config "No port": a go remote attach needs a "port""#),
        "{}",
        app.status
    );
    assert!(app.debug.sessions.is_empty());

    let (port, server) = crate::dap::session::tests::headless_delve(2);
    let rc = resolved_attach(&format!(
        r#"{{ "configurations": [ {{ "name": "Connect to server", "type": "go", "request": "attach",
             "mode": "remote", "host": "127.0.0.1", "port": {port} }} ] }}"#
    ));
    app.launch_resolved_config(rc);
    let got = server.join().unwrap();
    assert_eq!(got[1]["command"], "attach");
    assert_eq!(got[1]["arguments"]["mode"], "remote");
    assert!(!app.debug.sessions.is_empty(), "{}", app.status);
    app.debug_stop();

    // Python Remote Attach (`attach` + `connect`) reaches the listening port.
    let (port, server) = crate::dap::session::tests::listening_adapter(1);
    let py_tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(py_tmp.path().join(".vscode")).unwrap();
    std::fs::write(
        py_tmp.path().join(".vscode/launch.json"),
        format!(
            r#"{{ "configurations": [ {{ "name": "Python: Remote Attach", "type": "debugpy",
                 "request": "attach", "connect": {{ "host": "127.0.0.1", "port": {port} }} }} ] }}"#
        ),
    )
    .unwrap();
    let mut app = App::new(py_tmp.path().to_path_buf()).unwrap();
    let cfg = crate::dap::configs::discover_configs(py_tmp.path()).remove(0);
    app.launch_debug_config(&cfg);
    assert!(
        !app.debug.sessions.is_empty() && !app.run_debug.feedback_is_error,
        "{}",
        app.status
    );
    assert!(
        app.status.contains("Attached: Python: Remote Attach"),
        "{}",
        app.status
    );
    let got = server.join().unwrap();
    assert_eq!(
        got.first().map(|m| m["command"].clone()),
        Some(serde_json::json!("initialize")),
        "croft's own initialize reached the port"
    );
    app.debug_stop();
}

/// #250, #1419: `${command:pickProcess}` opens the process picker for lldb
/// (excluding croft's own pid and taking the parked attach once) and is refused
/// on non-lldb configs; an lldb attach requires a pid, `program`, or
/// `attachCommands`.
#[test]
fn lldb_attach_validation_and_pick_process_picker() {
    use crate::widgets::list_picker::ListPurpose;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    // 1. lldb pickProcess opens the AttachProcess picker and parks once.
    let rc = resolved_attach(
        r#"{ "configurations": [ { "name": "Attach", "type": "lldb", "request": "attach",
             "processId": "${command:pickProcess}" } ] }"#,
    );
    app.launch_resolved_config(rc);
    let picker = app.list_picker.as_ref().expect("the picker opens");
    assert!(matches!(picker.purpose, ListPurpose::AttachProcess));
    assert!(
        !picker.rows.is_empty(),
        "this test process's siblings are listed"
    );
    assert!(
        picker.rows.iter().all(|r| r.id.parse::<i64>().is_ok()),
        "every row id is a pid"
    );
    assert!(
        !picker
            .rows
            .iter()
            .any(|r| r.id == std::process::id().to_string()),
        "croft does not offer itself"
    );
    assert!(
        app.debug.sessions.is_empty(),
        "nothing launched before the pick"
    );
    let (rc, _) = app.take_pending_attach(4242).expect("the attach is parked");
    assert_eq!(rc.process_id, Some(4242));
    assert!(
        app.take_pending_attach(4242).is_none(),
        "taken once, not twice"
    );
    app.list_picker = None;

    // 2. pickProcess on a non-lldb adapter is refused.
    let rc = resolved_attach(
        r#"{ "configurations": [ { "name": "Py", "type": "python", "request": "attach",
             "processId": "${command:pickProcess}" } ] }"#,
    );
    app.launch_resolved_config(rc);
    assert!(app.list_picker.is_none());
    assert!(
        app.status.contains("pickProcess")
            || app
                .run_debug
                .feedback
                .as_deref()
                .unwrap_or("")
                .contains("pickProcess"),
        "status: {} / feedback: {:?}",
        app.status,
        app.run_debug.feedback
    );

    // 3. lldb attach validation (and program / attachCommands launches when lldb-dap exists).
    let rc = resolved_attach(
        r#"{ "configurations": [ { "name": "Nothing", "type": "lldb", "request": "attach" } ] }"#,
    );
    app.launch_resolved_config(rc);
    if lldb_dap_path().is_none() {
        assert!(app.debug.sessions.is_empty());
        return;
    }
    assert!(
        app.status.contains(
            r#"config "Nothing": an lldb attach needs a numeric "processId", a "program" or "attachCommands""#
        ),
        "{}",
        app.status
    );
    assert!(app.debug.sessions.is_empty());
    for config in [
        r#"{ "name": "By name", "type": "lldb", "request": "attach", "program": "/no/such/app", "waitFor": true }"#,
        r#"{ "name": "Remote", "type": "lldb", "request": "attach", "attachCommands": ["gdb-remote 127.0.0.1:9"] }"#,
    ] {
        let rc = resolved_attach(&format!(r#"{{ "configurations": [ {config} ] }}"#));
        app.launch_resolved_config(rc);
        assert!(!app.status.contains("needs a numeric"), "{}", app.status);
        assert!(!app.debug.sessions.is_empty(), "{config} starts a session");
        app.debug_stop();
    }
}

/// #567, #867: `stopAll: true` stops sibling sessions when either a background
/// or focused member ends and preserves its explanation; `stopAll: false`
/// leaves siblings running; a refused `stopAll: true` compound never taints an
/// already-running set.
#[test]
fn compound_stop_all_controls_sibling_shutdown_and_ignores_refused_compound() {
    let tmp = tempfile::tempdir().unwrap();

    // 1. stopAll: true with background member ending stops the whole set.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.debug.sessions.push("A", stub_member(true));
    app.debug.sessions.push("B", stub_member(false));
    app.debug.sessions.focus(1);
    app.debug.stop_all = true;
    poll_until_shrinks(&mut app, 2);
    assert!(
        app.debug.sessions.is_empty(),
        "A ending takes B with it: {:?}",
        app.debug.sessions.names()
    );
    assert!(app.status.contains("stopAll"), "{}", app.status);

    // 2. stopAll: true with focused member ending keeps the stopAll explanation.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.debug.sessions.push("A", stub_member(true));
    app.debug.sessions.push("B", stub_member(false));
    app.debug.sessions.focus(0);
    app.debug.stop_all = true;
    poll_until_shrinks(&mut app, 2);
    assert!(
        app.debug.sessions.is_empty(),
        "{:?}",
        app.debug.sessions.names()
    );
    assert_eq!(
        app.status,
        "A ended — stopAll stopped the rest of the compound"
    );

    // 3. stopAll: false leaves siblings running.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.debug.sessions.push("A", stub_member(true));
    app.debug.sessions.push("B", stub_member(false));
    app.debug.sessions.focus(1);
    poll_until_shrinks(&mut app, 2);
    assert_eq!(app.debug.sessions.names(), vec!["B"]);
    app.debug_stop();

    // 4. A refused stopAll: true compound leaves the running set and its stop_all untouched.
    std::fs::create_dir_all(tmp.path().join(".vscode")).unwrap();
    std::fs::write(
        tmp.path().join(".vscode/launch.json"),
        r#"{"version":"0.2.0","configurations":[],
            "compounds":[{"name":"Bad","configurations":["Missing"],"stopAll":true}]}"#,
    )
    .unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.debug.sessions.push("A", stub_member(true));
    app.debug.sessions.push("B", stub_member(false));
    app.debug.sessions.focus(1);
    let compound = crate::dap::configs::discover_compounds(tmp.path())
        .into_iter()
        .find(|c| c.name == "Bad")
        .expect("the compound parses");
    assert!(compound.stop_all);
    app.launch_compound(&compound);
    assert_eq!(
        app.debug.sessions.len(),
        2,
        "the refusal leaves the set running"
    );
    poll_until_shrinks(&mut app, 2);
    assert_eq!(
        app.debug.sessions.names(),
        vec!["B"],
        "A ending must not take B: the running set never asked for stopAll"
    );
    app.debug_stop();
}

/// #867: when a session ends on its own, both the panel and status line report
/// "Debug session ended" (or flag a missed breakpoint when breakpoints were set
/// and never hit), written once so subsequent user status updates survive polls.
#[test]
fn session_end_status_reports_plain_or_missed_breakpoint_once() {
    assert_eq!(
        debug_end_message(true, false),
        "Program exited without hitting a breakpoint"
    );
    assert_eq!(debug_end_message(true, true), "Debug session ended");
    assert_eq!(debug_end_message(false, false), "Debug session ended");

    // Plain termination updates feedback and status once; later status survives polls.
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.debug.sessions.push("out.py", stub_member(true));
    app.status = String::from("Debugging out.py — F5 continue · F10 step over · Shift+F5 stop");
    poll_until_shrinks(&mut app, 1);
    assert!(app.debug.sessions.is_empty(), "the stub terminated");
    assert_eq!(
        app.run_debug.feedback.as_deref(),
        Some("Debug session ended")
    );
    assert_eq!(app.status, "Debug session ended");
    app.status = String::from("Saved out.py");
    for _ in 0..5 {
        app.poll_dap();
    }
    assert_eq!(app.status, "Saved out.py");

    // Termination with a breakpoint set that was never hit says so on the status line.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor
        .breakpoints
        .entry(tmp.path().join("out.py"))
        .or_default()
        .insert(1);
    app.debug.sessions.push("out.py", stub_member(true));
    app.status = String::from("Debugging out.py — F5 continue · F10 step over · Shift+F5 stop");
    poll_until_shrinks(&mut app, 1);
    assert!(app.debug.sessions.is_empty(), "the stub terminated");
    assert_eq!(app.status, "Program exited without hitting a breakpoint");
}

/// #1547: a stand-in adapter for a program paused in `app.py`: the first stop
/// is a breakpoint on line 3, and every `next` or `continue` stops on line 3
/// again; with `sourceless_step` a `next` stops in a frame with no source.
fn stop_adapter(dir: &Path, sourceless_step: bool) -> crate::dap::session::DapSession {
    let app_py = dir.join("app.py");
    std::fs::write(
        &app_py,
        "total = 0\nfor n in range(3):\n    total += n\nprint(total)\n",
    )
    .unwrap();
    let script = format!(
        r#"
import json, sys
seq = [1000]
stepped = [False]
sourceless = {sourceless}
def read():
    length = None
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        line = line.strip()
        if not line:
            break
        if line.lower().startswith(b"content-length:"):
            length = int(line.split(b":")[1])
    return json.loads(sys.stdin.buffer.read(length))
def send(msg):
    seq[0] += 1
    msg["seq"] = seq[0]
    body = json.dumps(msg).encode()
    sys.stdout.buffer.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
    sys.stdout.buffer.flush()
def reply(req, body=None):
    send({{"type": "response", "request_seq": req["seq"], "success": True,
          "command": req["command"], "body": body or {{}}}})
def stop(reason):
    send({{"type": "event", "event": "stopped", "body": {{"reason": reason, "threadId": 1}}}})
while True:
    req = read()
    if req is None:
        break
    c = req["command"]
    if c == "initialize":
        reply(req)
        send({{"type": "event", "event": "initialized"}})
    elif c == "configurationDone":
        reply(req)
        stop("breakpoint")
    elif c == "threads":
        reply(req, {{"threads": [{{"id": 1, "name": "main"}}]}})
    elif c == "stackTrace":
        if sourceless and stepped[0]:
            reply(req, {{"stackFrames": [{{"id": 2, "name": "memcpy", "line": 0, "column": 0}}],
                        "totalFrames": 1}})
        else:
            reply(req, {{"stackFrames": [{{"id": 1, "name": "<module>", "line": 3, "column": 1,
                        "source": {{"path": {path}}}}}], "totalFrames": 1}})
    elif c == "next":
        stepped[0] = True
        reply(req)
        stop("step")
    elif c == "continue":
        reply(req)
        stop("breakpoint")
    elif c == "disconnect":
        reply(req)
        break
    else:
        reply(req)
"#,
        path = serde_json::to_string(&app_py.display().to_string()).unwrap(),
        sourceless = if sourceless_step { "True" } else { "False" },
    );
    let path = dir.join("loop_dap.py");
    std::fs::write(&path, script).unwrap();
    crate::dap::session::DapSession::launch_with(
        "python3",
        &[path.display().to_string()],
        dir,
        serde_json::json!({"type": "request", "command": "launch", "arguments": {}}),
        std::collections::BTreeMap::new(),
    )
    .expect("python3 spawns")
}

fn has_python3() -> bool {
    std::process::Command::new("python3")
        .arg("--version")
        .output()
        .is_ok()
}

/// Poll the adapter until screen reader mode has a new event past `seen`,
/// and return it.
fn await_a11y_event(app: &mut App, seen: Option<u64>) -> String {
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(500),
        "the pause's announcement",
        || {
            app.poll_dap();
            app.a11y_event.as_ref().map(|(n, _)| *n) > seen
        },
    );
    app.update_announcer();
    app.announcer.line.clone()
}

/// #1547: in screen reader mode, every breakpoint/step/continue stop is read
/// with file, line and text (even on the same line), sourceless frames name
/// the frame instead of a stale file, and pauses with screen reader off are
/// not recorded.
#[test]
fn screen_reader_announces_every_debug_stop_sourceless_frames_and_stays_silent_when_off() {
    if !has_python3() {
        return;
    }

    // 1. Initial breakpoint, same-line step, Continue, and re-hit breakpoint.
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.screen_reader = true;
    app.debug
        .sessions
        .push("P", stop_adapter(tmp.path(), false));
    let initial = await_a11y_event(&mut app, None);
    assert!(
        initial.contains("Paused on breakpoint, app.py line 3: total += n"),
        "said: {initial}"
    );
    let first = app.a11y_event.as_ref().map(|(n, _)| *n);

    app.debug_step("next");
    let said = await_a11y_event(&mut app, first);
    assert!(
        said.contains("Paused on step, app.py line 3"),
        "said: {said}"
    );
    let stepped = app.a11y_event.as_ref().map(|(n, _)| *n);

    app.debug_start_or_continue();
    assert_eq!(
        app.a11y_event.as_ref().map(|(_, e)| e.as_str()),
        Some("Continued")
    );
    app.update_announcer();
    assert!(
        app.announcer.line.contains("Continued"),
        "{}",
        app.announcer.line
    );
    let continued = app.a11y_event.as_ref().map(|(n, _)| *n);
    assert!(continued > stepped);

    let said = await_a11y_event(&mut app, continued);
    app.debug_stop();
    assert!(
        said.contains("Paused on breakpoint, app.py line 3: total += n"),
        "said: {said}"
    );

    // 2. Sourceless step names the frame (`memcpy`) rather than the previous file.
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.screen_reader = true;
    app.debug.sessions.push("P", stop_adapter(tmp.path(), true));
    await_a11y_event(&mut app, None);
    let first = app.a11y_event.as_ref().map(|(n, _)| *n);
    app.debug_step("next");
    let said = await_a11y_event(&mut app, first);
    app.debug_stop();
    assert!(said.contains("Paused on step, in memcpy"), "said: {said}");
    assert!(!said.contains("app.py"), "said: {said}");

    // 3. With screen reader mode off, pauses record no stale a11y event.
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.screen_reader = false;
    app.debug
        .sessions
        .push("P", stop_adapter(tmp.path(), false));
    crate::test_budget::await_spawned(std::time::Duration::from_millis(500), "the stop", || {
        app.poll_dap();
        app.editor.stop_line.is_some()
    });
    app.debug_stop();
    assert_eq!(app.a11y_event, None);
}

/// #1547: finished Run All announces counts and first failure, whereas a
/// filtered run whose outcome already hit the status line adds only the first
/// failure.
#[test]
fn screen_reader_announces_test_run_outcomes_and_first_failure() {
    use crate::testing::model::{Activity, TestCase, TestStatus};
    let tmp = tempfile::tempdir().unwrap();

    // 1. Run All announces summary counts and first failure.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.screen_reader = true;
    app.testing.on_busy_started(Activity::Running);
    for (name, status) in [
        ("m::a", TestStatus::Passed),
        ("m::b", TestStatus::Failed),
        ("m::c", TestStatus::Skipped),
    ] {
        app.testing.apply_case(TestCase {
            name: name.to_string(),
            status,
        });
    }
    app.testing.on_finished(Some(false));
    app.tick_test_watch();
    app.update_announcer();
    assert!(
        app.announcer
            .line
            .contains("Tests finished: 1 failed, 1 passed, 1 skipped. First failure: m::b"),
        "said: {}",
        app.announcer.line
    );

    // 2. Filtered run with a status outcome adds only its first failure.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.screen_reader = true;
    app.testing.start_filter("m::");
    app.status = String::from("Running suite m");
    app.await_test_run_outcome(String::from("suite m"));
    app.testing.apply_case(TestCase {
        name: String::from("m::b"),
        status: TestStatus::Failed,
    });
    app.testing.on_finished(Some(false));
    app.tick_test_watch();
    assert!(app.status.starts_with("suite m failed"), "{}", app.status);
    assert_eq!(
        app.a11y_event.as_ref().map(|(_, e)| e.as_str()),
        Some("First failure: m::b")
    );
}

/// #567: whether a background or focused compound member ends, the status and
/// panel report rebuild from the remaining live sessions, and a full stop
/// clears the active compound name.
#[test]
fn compound_member_ending_updates_report_for_background_and_focused_member() {
    let tmp = tempfile::tempdir().unwrap();

    // 1. Background member ends while B is focused.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.debug.sessions.push("A", stub_member(true));
    app.debug.sessions.push("B", stub_member(false));
    app.debug.sessions.focus(1);
    app.debug.compound = Some(String::from("Stack"));
    app.run_debug.feedback = Some(String::from("Debugging compound Stack: A, B"));
    poll_until_shrinks(&mut app, 2);
    assert_eq!(app.debug.sessions.names(), vec!["B"]);
    assert_eq!(
        app.run_debug.feedback.as_deref(),
        Some("Debugging compound Stack: B (A ended)")
    );
    assert!(
        app.status.starts_with("A ended — showing B; running: B"),
        "{}",
        app.status
    );
    app.debug_stop();
    assert_eq!(app.debug.compound, None, "a full stop forgets the compound");

    // 2. Focused member A ends and names B as the session now shown.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.debug.sessions.push("A", stub_member(true));
    app.debug.sessions.push("B", stub_member(false));
    app.debug.sessions.focus(0);
    app.debug.compound = Some(String::from("Stack"));
    poll_until_shrinks(&mut app, 2);
    assert_eq!(app.debug.sessions.names(), vec!["B"]);
    assert!(
        app.status.starts_with("A ended — showing B; running: B"),
        "{}",
        app.status
    );
    app.debug_stop();
}

/// #611, #939: function breakpoints deduplicate, carry over to every newly
/// adopted session (both Replace and compound Add), and clear cleanly.
#[test]
fn function_breakpoints_deduplicate_clear_and_propagate_to_sessions() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.commit_function_breakpoint(String::from("apply_discount"));
    app.commit_function_breakpoint(String::from("apply_discount"));
    let want = vec![String::from("apply_discount")];
    assert_eq!(app.function_breakpoints, want, "no duplicates");

    app.adopt_debug_session("orders.py", stub_member(false), LaunchSlot::Replace);
    assert_eq!(
        app.debug.sessions.focused().unwrap().function_breakpoints,
        want
    );
    app.adopt_debug_session("worker", stub_member(false), LaunchSlot::Add);
    assert_eq!(app.debug.sessions.len(), 2, "a compound member is added");
    for session in app.debug.sessions.iter_mut() {
        assert_eq!(session.function_breakpoints, want);
    }
    app.debug_stop();

    app.debug_clear_function_breakpoints();
    assert!(app.function_breakpoints.is_empty());
}

#[cfg(unix)]
#[test]
fn debugging_a_codeql_query_stops_at_its_first_breakpoint() {
    // #578: Debug Query quick-evaluates the predicate at the first
    // breakpoint; with none it runs the whole query.
    use crate::widgets::command_palette::Command;
    let _guard = relay_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let home = tempfile::tempdir().unwrap();
    with_relay_home(home.path(), || {
        let tmp = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let mut app = codeql_query_fixture(
            tmp.path(),
            "import python\n\npredicate isCall(Call c) { exists(c) }\n\nfrom Call c\nwhere isCall(c)\nselect c\n",
        );
        app.codeql_jobs.program = fake_query_server(
            bin.path(),
            r#"{"resultType": 0, "message": "", "evaluationTime": 1}"#,
            "\"c\"\n",
        );
        let query = tmp.path().join("q.ql");
        // A breakpoint on a line with no predicate is refused with why.
        app.editor
            .breakpoints
            .entry(query.clone())
            .or_default()
            .insert(7);
        app.run_command(Command::CodeqlDebugQuery);
        assert!(
            app.status
                .starts_with("No predicate at the breakpoint on line 7"),
            "{}",
            app.status
        );
        // On the `where` line: the called predicate.
        app.editor
            .breakpoints
            .entry(query.clone())
            .or_default()
            .insert(6);
        app.run_command(Command::CodeqlDebugQuery);
        assert_eq!(
            app.status,
            "Running Quick evaluation of isCall (breakpoint on line 6) on app\u{2026}"
        );
        wait_for_codeql(&mut app);
        let requests = std::fs::read_to_string(bin.path().join("requests.jsonl")).unwrap();
        let run: serde_json::Value =
            serde_json::from_str(requests.lines().last().unwrap()).unwrap();
        assert_eq!(
            run["params"]["body"]["target"]["quickEval"]["quickEvalPos"]["line"],
            6
        );
        assert_eq!(
            run["params"]["body"]["target"]["quickEval"]["quickEvalPos"]["column"],
            7
        );
        // Without breakpoints the whole query runs, as Run Query does.
        app.editor.open(&query).unwrap();
        app.editor.breakpoints.clear();
        app.run_command(Command::CodeqlDebugQuery);
        assert_eq!(app.status, "Running q.ql on app\u{2026}");
        wait_for_codeql(&mut app);
    });
}

/// #264: an adapter that refuses to start the program (delve and a Go too
/// old for it) ends the debug session with its reason in the status and
/// the Run and Debug feedback, not "Debug session ended", and not a
/// session left Initializing.
#[test]
fn a_refused_debug_launch_says_why() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let refused = r#"{"seq":1,"type":"response","request_seq":2,"success":false,"command":"launch","message":"Failed to launch","body":{"error":{"id":3000,"format":"Failed to launch /w: Go version go1.24.7 is too old for this version of Delve"}}}"#;
    app.debug.sessions.push("go", stub_emitting(&[refused]));
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(10),
        "the refusal to end the session",
        || {
            app.poll_dap();
            app.debug.sessions.is_empty()
        },
    );
    assert!(
        app.status
            .starts_with("Could not start debugging: Failed to launch /w: Go version"),
        "{}",
        app.status
    );
    assert!(app.run_debug.feedback_is_error);
    assert!(
        app.run_debug
            .feedback
            .as_deref()
            .is_some_and(|f| f.contains("too old for this version of Delve"))
    );
}

/// Drive the app's debug machinery (the preLaunchTask pane and the adapter)
/// until the focused session is stopped with `local` loaded, or `secs` pass.
fn debug_until_local(app: &mut App, local: &str, secs: u64) -> Option<String> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    while std::time::Instant::now() < deadline {
        app.drain_terminal_bells();
        app.poll_dap();
        // A launch parked on a setup job (the Rust formatters, #998) starts
        // when the tick settles it.
        app.poll_debug_setups();
        if let Some(v) = app
            .debug
            .sessions
            .focused()
            .and_then(|s| s.lookup_local(local))
        {
            return Some(v.value.clone());
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    None
}

/// #250, against a real debugpy: a VS Code launch.json config with `args`
/// and an `envFile` launches the program with both, so a breakpoint after
/// they are read sees their values. Needs `~/.croft/debug-venv`.
#[test]
#[ignore = "requires ~/.croft/debug-venv (uv + debugpy)"]
fn a_launch_json_python_config_passes_args_and_env_file() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    std::fs::write(
        root.join("app.py"),
        "import os, sys\nwho = sys.argv[1]\ngreeting = os.environ[\"GREETING\"]\nprint(f\"{greeting}, {who}\")\n",
    )
    .unwrap();
    std::fs::write(root.join(".env"), "GREETING=hi from envFile\n").unwrap();
    std::fs::create_dir_all(root.join(".vscode")).unwrap();
    std::fs::write(
        root.join(".vscode/launch.json"),
        r#"{ "version": "0.2.0", "configurations": [
            // Written for VS Code: comments, and keys croft does not map.
            { "name": "Py", "type": "debugpy", "request": "launch",
              "program": "${workspaceFolder}/app.py", "args": ["croft"],
              "envFile": "${workspaceFolder}/.env", "console": "integratedTerminal",
              "justMyCode": true }
        ]}"#,
    )
    .unwrap();
    let mut app = App::new(root.clone()).unwrap();
    app.editor
        .breakpoints
        .entry(root.join("app.py"))
        .or_default()
        .insert(4);
    pick_debug_row(&mut app, "Py");
    let greeting = debug_until_local(&mut app, "greeting", 90);
    let who = app
        .debug
        .sessions
        .focused()
        .and_then(|s| s.lookup_local("who"))
        .map(|v| v.value.clone());
    app.debug_stop();
    assert_eq!(
        greeting.as_deref(),
        Some("'hi from envFile'"),
        "status {:?}, feedback {:?}",
        app.status,
        app.run_debug.feedback
    );
    assert_eq!(who.as_deref(), Some("'croft'"));
}

/// #864 against a real debugpy: F5 on a script importing a module only the
/// project's `.venv` has stopped with "Paused (exception)" on line 1, since
/// the program ran under croft's debug venv. It now reaches its breakpoint
/// with the module's value, and the exception it raises next is named.
/// Needs `~/.croft/debug-venv` and a `python3` with `venv`.
#[test]
#[ignore = "requires ~/.croft/debug-venv (uv + debugpy)"]
fn f5_debugs_a_script_against_the_project_venv_and_names_its_exception() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let made = std::process::Command::new("python3")
        .args(["-m", "venv", "--without-pip"])
        .arg(root.join(".venv"))
        .output()
        .unwrap();
    assert!(
        made.status.success(),
        "{}",
        String::from_utf8_lossy(&made.stderr)
    );
    let site = std::process::Command::new(root.join(".venv/bin/python"))
        .args([
            "-c",
            "import sysconfig; print(sysconfig.get_path('purelib'))",
        ])
        .output()
        .unwrap();
    let site = PathBuf::from(String::from_utf8(site.stdout).unwrap().trim());
    std::fs::write(site.join("croftdep.py"), "VALUE = 42\n").unwrap();
    let file = root.join("main.py");
    std::fs::write(
        &file,
        "import croftdep\nvalue = croftdep.VALUE\nraise ValueError(f\"boom {value}\")\n",
    )
    .unwrap();
    let mut app = App::new(root.clone()).unwrap();
    app.editor.open(&file).unwrap();
    app.editor
        .breakpoints
        .entry(file.clone())
        .or_default()
        .insert(3);
    app.debug_start_or_continue();
    let value = debug_until_local(&mut app, "value", 90);
    assert_eq!(
        value.as_deref(),
        Some("42"),
        "status {:?}, feedback {:?}",
        app.status,
        app.run_debug.feedback
    );
    app.debug_start_or_continue();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while std::time::Instant::now() < deadline
        && !app
            .run_debug
            .feedback
            .as_deref()
            .is_some_and(|f| f.contains("ValueError"))
    {
        app.poll_dap();
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let feedback = app.run_debug.feedback.clone();
    let status = app.status.clone();
    app.debug_stop();
    assert_eq!(
        feedback.as_deref(),
        Some("Paused (exception): ValueError: boom 42"),
        "status {status:?}"
    );
    assert!(status.contains("ValueError: boom 42"), "{status}");
}

/// A real `python3 -m venv --without-pip` at `dir`, and its purelib
/// site-packages directory.
fn real_venv(dir: &Path) -> PathBuf {
    let made = std::process::Command::new("python3")
        .args(["-m", "venv", "--without-pip"])
        .arg(dir)
        .output()
        .unwrap();
    assert!(
        made.status.success(),
        "{}",
        String::from_utf8_lossy(&made.stderr)
    );
    let site = std::process::Command::new(dir.join("bin/python"))
        .args([
            "-c",
            "import sysconfig; print(sysconfig.get_path('purelib'))",
        ])
        .output()
        .unwrap();
    PathBuf::from(String::from_utf8(site.stdout).unwrap().trim())
}

/// #864 against a real debugpy: F5 under a project venv older than 3.14
/// names its version, on the status line and as the Debug Console's first
/// line, and still debugs. Skipped when `python3` is already 3.14+.
/// Needs `~/.croft/debug-venv` and a `python3` with `venv`.
#[test]
#[ignore = "requires ~/.croft/debug-venv (uv + debugpy)"]
fn f5_names_a_project_python_older_than_3_14() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    real_venv(&root.join(".venv"));
    let version = std::process::Command::new(root.join(".venv/bin/python"))
        .args(["-c", "import sys; print('%d.%d' % sys.version_info[:2])"])
        .output()
        .unwrap();
    let version = String::from_utf8(version.stdout)
        .unwrap()
        .trim()
        .to_string();
    let (major, minor) = version.split_once('.').unwrap();
    let minor: u32 = minor.parse().unwrap();
    if major != "3" || !(10..14).contains(&minor) {
        eprintln!("python3 is {version}: nothing to name");
        return;
    }
    let file = root.join("main.py");
    std::fs::write(&file, "x = 1\n").unwrap();
    let mut app = App::new(root.clone()).unwrap();
    app.editor.open(&file).unwrap();
    app.debug_start_or_continue();
    let started = !app.debug.sessions.is_empty();
    let status = app.status.clone();
    let console = app.debug.console.clone();
    app.debug_stop();
    let want = format!("Debugging main.py under Python {version} (.venv); attach needs 3.14+");
    assert!(started, "{status}");
    assert!(status.starts_with(&want), "{status}");
    assert!(
        status.contains("F10 step over"),
        "the key hints stay: {status}"
    );
    assert_eq!(
        console.first().map(|l| l.text.as_str()),
        Some(want.as_str()),
        "{console:?}"
    );
}

/// Run a minimal pytest module against the active file. Put the stop inside
/// the user's test because debugpy can exclude site-packages under justMyCode. The
/// breakpoint is restored from a closed tab (#1049).
fn debug_pytest_prefix(select_external: bool) -> String {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let root = base.join("project");
    let svc = root.join("svc");
    std::fs::create_dir_all(&svc).unwrap();
    std::fs::write(root.join("pytest.ini"), "[pytest]\n").unwrap();
    let local = real_venv(&svc.join("venv"));
    let external = base.join("shared env");
    let site = if select_external {
        real_venv(&external)
    } else {
        local
    };
    let pytest = site.join("pytest");
    std::fs::create_dir_all(&pytest).unwrap();
    std::fs::write(pytest.join("__init__.py"), "").unwrap();
    let main = pytest.join("__main__.py");
    // justMyCode skips the venv's site-packages. Stop in the user's
    // project, exactly where a real test or one of its helpers lives.
    std::fs::write(
        &main,
        "import runpy\nrunpy.run_path('svc/check_prefix.py')\n",
    )
    .unwrap();
    let helper = svc.join("check_prefix.py");
    std::fs::write(&helper, "import sys\nprefix = sys.prefix\nprint(prefix)\n").unwrap();
    let test = svc.join("test_app.py");
    std::fs::write(&test, "def test_prefix():\n    assert True\n").unwrap();
    let mut initial = App::new(root.clone()).unwrap();
    initial.editor.open_pinned(&helper).unwrap();
    initial.debug_toggle_breakpoint_line(3);
    initial.editor.close_tab(0);
    initial.settle_bookmarks();
    let state = initial.capture_session_state();
    drop(initial);
    let mut app = App::new(root.clone()).unwrap();
    if select_external {
        crate::python_env::set_workspace_explicit(&root, Some(external.join("bin/python")));
    }
    let _ = app.apply_session_state(&state);
    app.editor.open(&test).unwrap();
    app.editor.cursor_row = 1;
    assert!(!app.editor.breakpoints.contains_key(&helper));
    app.debug_test_at_cursor();
    let prefix = debug_until_local(&mut app, "prefix", 90);
    let status = app.status.clone();
    app.debug_stop();
    crate::python_env::clear_workspace(&root);
    prefix.unwrap_or_else(|| panic!("no stop in pytest; status {status:?}"))
}

/// #864: Debug Test at Cursor finds the venv nearest the test file.
#[test]
#[ignore = "requires ~/.croft/debug-venv (uv + debugpy)"]
fn debug_test_at_cursor_runs_pytest_under_the_nearest_venv() {
    let prefix = debug_pytest_prefix(false);
    assert!(prefix.contains("svc/venv"), "sys.prefix {prefix}");
}

/// #1373: a workspace choice overrides the nested venv for Debug Test too.
#[test]
#[ignore = "requires ~/.croft/debug-venv (uv + debugpy)"]
fn debug_test_at_cursor_runs_pytest_under_the_selected_python_interpreter() {
    let prefix = debug_pytest_prefix(true);
    assert!(prefix.contains("shared env"), "sys.prefix {prefix}");
}

/// #250, against a real lldb-dap: a Rust binary that needs a CLI argument
/// and an env var is debugged from a config whose `cargo build`
/// preLaunchTask builds it first. Needs cargo and lldb-dap.
#[test]
#[ignore = "requires cargo and lldb-dap"]
fn a_launch_json_rust_config_builds_first_and_passes_args_and_env() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"t\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/main.rs"),
        "fn main() {\n    let n: i32 = std::env::args().nth(1).unwrap().parse().unwrap();\n    \
         let k: i32 = std::env::var(\"K\").unwrap().parse().unwrap();\n    \
         println!(\"{}\", n + k);\n}\n",
    )
    .unwrap();
    std::fs::create_dir_all(root.join(".vscode")).unwrap();
    std::fs::write(
        root.join(".vscode/tasks.json"),
        r#"{ "version": "2.0.0", "tasks": [
            { "label": "cargo build", "type": "shell", "command": "cargo build" }
        ]}"#,
    )
    .unwrap();
    std::fs::write(
        root.join(".vscode/launch.json"),
        r#"{ "configurations": [
            { "name": "Rs", "type": "lldb", "request": "launch",
              "program": "${workspaceFolder}/target/debug/t", "args": ["35"],
              "env": { "K": "7" }, "cwd": "${workspaceFolder}",
              "preLaunchTask": "cargo build", "sourceLanguages": ["rust"] }
        ]}"#,
    )
    .unwrap();
    let mut app = App::new(root.clone()).unwrap();
    app.editor
        .breakpoints
        .entry(root.join("src/main.rs"))
        .or_default()
        .insert(4);
    pick_debug_row(&mut app, "Rs");
    assert!(
        app.pending_debug_launch.is_some(),
        "the launch waits for the build: {}",
        app.status
    );
    let k = debug_until_local(&mut app, "k", 240);
    let n = app
        .debug
        .sessions
        .focused()
        .and_then(|s| s.lookup_local("n"))
        .map(|v| v.value.clone());
    app.debug_stop();
    assert!(
        root.join("target/debug/t").is_file(),
        "the preLaunchTask built the binary"
    );
    assert_eq!(
        k.as_deref(),
        Some("7"),
        "status {:?}, feedback {:?}",
        app.status,
        app.run_debug.feedback
    );
    assert_eq!(n.as_deref(), Some("35"));
}

/// #250, against a real vscode-js-debug: a `request: attach` config with a
/// `port` attaches to a running Node server and stops at a breakpoint in
/// it. Needs node and `~/.croft/js-debug`.
#[test]
#[ignore = "requires node and ~/.croft/js-debug"]
fn a_launch_json_node_attach_config_attaches_by_port() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    std::fs::write(
        root.join("server.js"),
        "let n = 0;\nsetInterval(() => {\n  n += 1;\n  const label = `tick ${n}`;\n  if (label === '') console.log(label);\n}, 100);\n",
    )
    .unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut node = std::process::Command::new("node")
        .arg(format!("--inspect=127.0.0.1:{port}"))
        .arg(root.join("server.js"))
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("node runs");
    std::fs::create_dir_all(root.join(".vscode")).unwrap();
    std::fs::write(
        root.join(".vscode/launch.json"),
        format!(
            r#"{{ "configurations": [
                {{ "name": "Attach", "type": "node", "request": "attach",
                  "port": {port}, "skipFiles": ["<node_internals>/**"] }}
            ]}}"#
        ),
    )
    .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(500));
    let mut app = App::new(root.clone()).unwrap();
    app.editor
        .breakpoints
        .entry(root.join("server.js"))
        .or_default()
        .insert(5);
    pick_debug_row(&mut app, "Attach");
    let label = debug_until_local(&mut app, "label", 90);
    app.debug_stop();
    let _ = node.kill();
    let _ = node.wait();
    let label = label.unwrap_or_else(|| {
        panic!(
            "no stop: status {:?}, feedback {:?}",
            app.status, app.run_debug.feedback
        )
    });
    assert!(label.contains("tick "), "{label}");
}

/// Feed `events` (DAP `output` bodies' `output` strings, JSON-escaped) to a
/// stub debug session and poll until `done` holds for the Debug Console.
fn debug_console_after(outputs: &[&str], done: impl Fn(&App) -> bool) -> App {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let events: Vec<String> = outputs
        .iter()
        .enumerate()
        .map(|(i, out)| {
            format!(
                r#"{{"seq":{},"type":"event","event":"output","body":{{"category":"stdout","output":"{out}"}}}}"#,
                i + 1
            )
        })
        .collect();
    let refs: Vec<&str> = events.iter().map(String::as_str).collect();
    app.debug.sessions.push("P", stub_emitting(&refs));
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(500),
        "the program's output to reach the Debug Console",
        || {
            app.poll_dap();
            done(&app)
        },
    );
    app.debug_stop();
    app
}

fn console_line<'a>(app: &'a App, text: &str) -> &'a crate::ansi_text::AnsiLine {
    app.debug
        .console
        .iter()
        .find(|l| l.text == text)
        .unwrap_or_else(|| panic!("no {text:?} in {:?}", app.debug.console))
}

/// The colour at byte `at` of a console line.
fn console_fg(line: &crate::ansi_text::AnsiLine, at: usize) -> Option<crate::ansi_text::AnsiColor> {
    line.spans
        .iter()
        .find(|s| s.start <= at && at < s.end)
        .and_then(|s| s.style.fg)
}

/// The Debug Console lines from the first one containing `tag` on.
fn console_from<'a>(app: &'a App, tag: &str) -> Vec<&'a str> {
    let lines: Vec<&str> = app.debug.console.iter().map(|l| l.text.as_str()).collect();
    let start = lines
        .iter()
        .position(|l| l.contains(tag))
        .unwrap_or_else(|| panic!("no {tag:?} in {lines:?}"));
    lines[start..].to_vec()
}

fn mirrored(text: &str) -> usize {
    crate::output::snapshot(crate::output::CHANNEL_DEBUG_CONSOLE)
        .unwrap_or_default()
        .iter()
        .filter(|l| l.text == text)
        .count()
}

/// #867, #932: Debug Console mirrors whole stdout lines and REPL results once
/// to OUTPUT's Debug Console channel while skipping telemetry, joins chunked
/// output and blank lines, redraws `\r` progress lines in place, flushes open
/// lines on stop, and splits multiline REPL results into separate lines.
#[test]
fn debug_console_mirrors_chunks_progress_repl_and_skips_telemetry() {
    use crate::dap::session::DapEvent;

    // 1. Wide stdout and REPL echo/result mirror once; telemetry is skipped.
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let tag = format!("mirror-{}", std::process::id());
    let wide = format!("{tag} {}", "wide ".repeat(40));
    let telemetry = format!(
        r#"{{"seq":1,"type":"event","event":"output","body":{{"category":"telemetry","output":"{tag} ptvsd"}}}}"#
    );
    let printed = format!(
        r#"{{"seq":2,"type":"event","event":"output","body":{{"category":"stdout","output":"{wide}\n"}}}}"#
    );
    app.debug
        .sessions
        .push("P", stub_emitting(&[&telemetry, &printed]));
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(500),
        "the program's output to reach the Debug Console channel",
        || {
            app.poll_dap();
            mirrored(&wide) > 0
        },
    );
    for _ in 0..5 {
        app.poll_dap();
    }
    let (_, p) = app.debug.sessions.iter_named_mut_indexed().next().unwrap();
    p.backlog.push(DapEvent::Evaluated {
        context: String::from("repl"),
        expression: format!("describe('{tag}')"),
        result: format!("'{tag} described'"),
        success: true,
        variables_ref: 0,
    });
    p.backlog.push(DapEvent::Evaluated {
        context: String::from("repl"),
        expression: String::from("inventory['missing']"),
        result: String::from(
            "Traceback (most recent call last):\n  File \"<string>\", line 1, in <module>\n\nKeyError: 'missing'\n",
        ),
        success: false,
        variables_ref: 0,
    });
    app.poll_dap();
    let in_panel = app.debug.console.iter().filter(|l| l.text == wide).count();
    app.debug_stop();
    let channel = crate::output::snapshot(crate::output::CHANNEL_DEBUG_CONSOLE).unwrap_or_default();
    assert_eq!(mirrored(&wide), 1, "each stdout line mirrors once");
    assert_eq!(in_panel, 1, "and the panel keeps its own copy");
    assert!(
        !channel
            .iter()
            .any(|l| l.text.contains(&format!("{tag} ptvsd"))),
        "telemetry is not mirrored"
    );
    assert!(mirrored(&format!("❯ describe('{tag}')")) >= 1, "REPL echo");
    assert!(mirrored(&format!("'{tag} described'")) >= 1, "REPL result");
    assert_eq!(
        console_from(&app, "inventory"),
        [
            "❯ inventory['missing']",
            "Traceback (most recent call last):",
            "  File \"<string>\", line 1, in <module>",
            "",
            "KeyError: 'missing'",
        ]
    );

    // 2. Chunked events join into whole lines before mirroring and keep blanks.
    let tag = format!("chunks-{}", std::process::id());
    let app = debug_console_after(
        &[
            &format!("Loading {tag}..."),
            r" ok\n",
            r"\n",
            r"Section 2\n",
            "print: i =",
            r" 0\n",
        ],
        |a| a.debug.console.iter().any(|l| l.text == "print: i = 0"),
    );
    let loaded = format!("Loading {tag}... ok");
    assert_eq!(
        console_from(&app, &tag),
        [loaded.as_str(), "", "Section 2", "print: i = 0"]
    );
    assert_eq!(mirrored(&loaded), 1, "OUTPUT gets the whole line");
    assert_eq!(mirrored(&format!("Loading {tag}...")), 0);

    // 3. Carriage returns redraw progress in place and open lines flush on stop.
    let tag = format!("progress-{}", std::process::id());
    let app = debug_console_after(
        &[
            &format!(r"\r 10% {tag}"),
            &format!(r"\r 60% {tag}"),
            &format!(r"\r100% {tag}\n"),
            &format!("waiting {tag}"),
        ],
        |a| {
            a.debug
                .console
                .iter()
                .any(|l| l.text.starts_with("waiting"))
        },
    );
    let done = format!("100% {tag}");
    let waiting = format!("waiting {tag}");
    assert_eq!(console_from(&app, &tag), [done.as_str(), waiting.as_str()]);
    assert_eq!(
        mirrored(&format!(" 60% {tag}")),
        0,
        "a redraw is not a line"
    );
    assert_eq!(mirrored(&waiting), 1, "the open line is flushed at the end");
}

/// #1501: Debug Console parses SGR colour/bold codes into spans (stripping them
/// in OUTPUT), carries colour across newlines and split escape events, leaves
/// plain bracket text untouched, and keeps croft's REPL lines unstyled.
#[test]
fn debug_console_parses_ansi_colours_across_events_and_keeps_plain_and_repl_unstyled() {
    use crate::ansi_text::AnsiColor;
    use crate::dap::session::DapEvent;

    // 1. SGR red + bold render as spans while OUTPUT gets plain text.
    let tag = format!("ansi-{}", std::process::id());
    let printed = format!("FAILED tests/test_a.py::test_x - {tag}");
    let app = debug_console_after(
        &[&format!(
            r"\u001b[31mFAILED\u001b[0m tests/test_a.py::\u001b[1mtest_x\u001b[0m - {tag}\n"
        )],
        |a| a.debug.console.iter().any(|l| l.text.contains(&tag)),
    );
    let line = console_line(&app, &printed);
    assert_eq!(
        console_fg(line, 0),
        Some(AnsiColor::Indexed(1)),
        "FAILED is red"
    );
    assert_eq!(console_fg(line, 7), None, "the reset ends it");
    let bold = line
        .spans
        .iter()
        .find(|s| &line.text[s.start..s.end] == "test_x")
        .expect("test_x is its own run");
    assert!(bold.style.bold, "{:?}", line.spans);
    assert!(
        mirrored(&printed) >= 1,
        "OUTPUT's Debug Console channel gets the plain text"
    );

    // 2. Colour persists across lines and sequences split across events.
    let tag = format!("carry-{}", std::process::id());
    let app = debug_console_after(
        &[r"\u001b[3", &format!(r"2m{tag} ok\nstill\u001b[0m plain\n")],
        |a| a.debug.console.iter().any(|l| l.text.contains("plain")),
    );
    let first = console_line(&app, &format!("{tag} ok"));
    assert_eq!(console_fg(first, 0), Some(AnsiColor::Indexed(2)));
    let second = console_line(&app, "still plain");
    assert_eq!(
        console_fg(second, 0),
        Some(AnsiColor::Indexed(2)),
        "carried"
    );
    assert_eq!(console_fg(second, 6), None, "until the reset");
    assert!(
        !app.debug
            .console
            .iter()
            .any(|l| l.text.contains('\u{1b}') || l.text.contains("[3")),
        "{:?}",
        app.debug.console
    );

    // 3. Literal `[31m` stays plain and unreset program colour does not leak into REPL lines.
    let tag = format!("plain-{}", std::process::id());
    let mut app = debug_console_after(
        &[&format!(r"[31m is just text {tag}\n\u001b[35mleft on\n")],
        |a| a.debug.console.iter().any(|l| l.text.ends_with("left on")),
    );
    let plain = console_line(&app, &format!("[31m is just text {tag}"));
    assert_eq!(
        plain.spans.iter().map(|s| s.style).collect::<Vec<_>>(),
        vec![crate::ansi_text::AnsiStyle::default()]
    );
    app.debug.sessions.push("Q", stub_emitting(&[]));
    let (_, q) = app.debug.sessions.iter_named_mut_indexed().next().unwrap();
    q.backlog.push(DapEvent::Evaluated {
        context: String::from("repl"),
        expression: String::from("1 + 1"),
        result: String::from("2"),
        success: true,
        variables_ref: 0,
    });
    app.poll_dap();
    app.debug_stop();
    let echo = console_line(&app, "❯ 1 + 1");
    assert_eq!(console_fg(echo, 0), None, "{:?}", echo.spans);
    assert_eq!(console_fg(console_line(&app, "2"), 0), None);
}

/// #1501, #932: each session and each output category keeps its own stream —
/// session A's unreset colour and cut escape never bleed into session B, and
/// a background member's `stderr` never splits its open `stdout` line.
#[test]
fn debug_console_isolates_streams_by_session_and_category() {
    use crate::ansi_text::AnsiColor;

    // 1. Session A's red colour and cut `\x1b[3` escape stay isolated from session B.
    let tag = format!("streams-{}", std::process::id());
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let a_event = format!(
        r#"{{"seq":1,"type":"event","event":"output","body":{{"category":"stdout","output":"\u001b[31mred from A {tag}\n\u001b[3"}}}}"#
    );
    app.debug.sessions.push("A", stub_emitting(&[&a_event]));
    let a_line = format!("red from A {tag}");
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(500),
        "session A's output to reach the Debug Console",
        || {
            app.poll_dap();
            app.debug.console.iter().any(|l| l.text == a_line)
        },
    );
    let b_event = format!(
        r#"{{"seq":1,"type":"event","event":"output","body":{{"category":"stdout","output":"hello from B {tag}\n"}}}}"#
    );
    app.debug.sessions.push("B", stub_emitting(&[&b_event]));
    let b_line = format!("hello from B {tag}");
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(500),
        "session B's output to reach the Debug Console",
        || {
            app.poll_dap();
            app.debug
                .console
                .iter()
                .any(|l| l.text.contains(&format!("from B {tag}")))
        },
    );
    app.debug_stop();
    let b = console_line(&app, &b_line);
    assert_eq!(console_fg(b, 0), None, "A's red stays in A: {:?}", b.spans);
    assert_eq!(
        console_fg(console_line(&app, &a_line), 0),
        Some(AnsiColor::Indexed(1)),
        "A's own line is red"
    );

    // 2. Background member keeps `stdout` and `stderr` streams separate under `[A]`.
    let tag = format!("categories-{}", std::process::id());
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let event = |seq: usize, category: &str, output: &str| {
        format!(
            r#"{{"seq":{seq},"type":"event","event":"output","body":{{"category":"{category}","output":"{output}"}}}}"#
        )
    };
    let events = [
        event(1, "stdout", &format!("Loading {tag}...")),
        event(2, "stderr", &format!(r"warning {tag}\n")),
        event(3, "stdout", r" ok\n"),
    ];
    let refs: Vec<&str> = events.iter().map(String::as_str).collect();
    app.debug.sessions.push("A", stub_emitting(&refs));
    app.debug.sessions.push("B", stub_emitting(&[]));
    let loaded = format!("[A] Loading {tag}... ok");
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(500),
        "the background member's line to be finished",
        || {
            app.poll_dap();
            app.debug.console.iter().any(|l| l.text == loaded)
        },
    );
    app.debug_stop();
    let warning = format!("[A] warning {tag}");
    assert_eq!(
        console_from(&app, &tag),
        [loaded.as_str(), warning.as_str()]
    );
}

/// #1410: a browser croft launches has a screen to open on only locally
/// with a display; over SSH, or on Linux with no X or Wayland display, it
/// runs headless.
#[test]
fn a_browser_runs_headless_only_where_there_is_no_display() {
    let none = |_: &str| false;
    let x11 = |k: &str| k == "DISPLAY";
    let wayland = |k: &str| k == "WAYLAND_DISPLAY";
    assert!(crate::app::no_display(true, true, x11), "over SSH");
    assert!(
        crate::app::no_display(false, true, none),
        "Linux, no display"
    );
    assert!(!crate::app::no_display(false, true, x11));
    assert!(!crate::app::no_display(false, true, wayland));
    assert!(
        !crate::app::no_display(false, false, none),
        "macOS has a display with no DISPLAY set"
    );
}

/// #1391, #1392: bare node and lldb launches are refused naming the fields
/// they need; CodeLLDB `cargo` launches queue builds for single configs and
/// multi-member compounds, and Stop Debugging drops pending cargo builds.
#[test]
fn cargo_launches_and_bare_launch_config_refusals() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join(".vscode")).unwrap();
    std::fs::write(
        tmp.path().join(".vscode/launch.json"),
        r#"{ "configurations": [
            { "name": "BareNode", "type": "node", "request": "launch" },
            { "type": "lldb", "request": "launch", "name": "Debug executable 'rc'",
              "cargo": { "args": ["build", "--bin=rc", "--package=rc"],
                         "filter": { "name": "rc", "kind": "bin" } },
              "cwd": "${workspaceFolder}" },
            { "type": "lldb", "request": "launch", "name": "BareLldb" },
            { "type": "lldb", "request": "launch", "name": "A",
              "cargo": { "args": ["build", "--bin=a"] } },
            { "type": "lldb", "request": "launch", "name": "B",
              "cargo": { "args": ["build", "--bin=b"] } }
        ],
        "compounds": [ { "name": "Both", "configurations": ["A", "B"] } ] }"#,
    )
    .unwrap();
    let launch = |name: &str| {
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        let cfg = crate::dap::configs::discover_configs(tmp.path())
            .into_iter()
            .find(|c| c.name == name)
            .unwrap();
        app.launch_debug_config(&cfg);
        app
    };

    // Bare node launch names every accepted target field.
    let app = launch("BareNode");
    assert!(app.run_debug.feedback_is_error);
    assert!(
        app.status.contains(
            "config \"BareNode\": a node launch needs a \"program\", a \"runtimeExecutable\" or a \"command\""
        ),
        "{}",
        app.status
    );
    assert!(app.debug.sessions.is_empty());

    // Single CodeLLDB cargo launch queues its build; bare lldb is refused.
    let app = launch("Debug executable 'rc'");
    assert!(
        !app.pending_program_launches.is_empty() && !app.run_debug.feedback_is_error,
        "{}",
        app.status
    );
    assert!(
        app.status
            .contains("building with cargo build --bin=rc --package=rc"),
        "{}",
        app.status
    );
    let app = launch("BareLldb");
    assert!(app.pending_program_launches.is_empty());
    assert!(app.run_debug.feedback_is_error);
    assert!(
        app.status.contains("an lldb launch needs a \"program\""),
        "{}",
        app.status
    );

    // Compound with two cargo members queues both and Stop drops them.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let compound = crate::dap::configs::discover_compounds(tmp.path())
        .into_iter()
        .find(|c| c.name == "Both")
        .unwrap();
    app.launch_compound(&compound);
    assert_eq!(app.pending_program_launches.len(), 2, "{}", app.status);
    assert!(!app.run_debug.feedback_is_error, "{}", app.status);
    assert!(app.status.contains("building A, B"), "{}", app.status);
    app.debug_stop_by_user();
    assert!(app.pending_program_launches.is_empty());

    // Debugging a test drops a launch still building, which would replace
    // the test's session when its build ends.
    let mut app = launch("Debug executable 'rc'");
    assert_eq!(app.pending_program_launches.len(), 1, "{}", app.status);
    app.debug_named_test_now(String::from("test_adds"));
    assert!(app.pending_program_launches.is_empty());
}

/// A CMake project whose `main.cpp` needs its include folder and a second
/// translation unit (#1359), as the issue's fixture.
fn cmake_debug_project(root: &Path) -> PathBuf {
    for (rel, text) in [
        (
            "include/geom.hpp",
            "#pragma once\nnamespace geom { double twice(double); }\n",
        ),
        (
            "src/geom.cpp",
            "#include \"geom.hpp\"\nnamespace geom { double twice(double x) { return 2*x; } }\n",
        ),
        (
            "src/main.cpp",
            "#include <cstdio>\n#include \"geom.hpp\"\nint main() { std::printf(\"%f\\n\", geom::twice(2)); }\n",
        ),
        (
            "CMakeLists.txt",
            "cmake_minimum_required(VERSION 3.10)\nproject(cp CXX)\nset(CMAKE_EXPORT_COMPILE_COMMANDS ON)\nadd_executable(app src/main.cpp src/geom.cpp)\ntarget_include_directories(app PRIVATE include)\n",
        ),
    ] {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, text).unwrap();
    }
    root.join("src/main.cpp")
}

/// Wait out F5's C/C++ build (#1359).
fn finished_debug_build(
    app: &mut App,
) -> (
    PathBuf,
    Result<crate::cpp_build::Built, crate::cpp_build::Failed>,
) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(300);
    loop {
        if let Some(done) = app.take_debug_build() {
            return done;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the debug build never finished"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// #1359: F5 on `src/main.cpp` in a configured CMake project builds the target
/// off the UI thread (both in the primary root and in an added workspace
/// folder) instead of compiling `main.cpp` alone or leaving `src/main.dbg`.
#[test]
fn f5_cmake_debug_build_targets_primary_and_added_workspace_folders() {
    use crate::lsp::manager::is_on_path;
    if !(is_on_path("cmake") && is_on_path("c++")) {
        return;
    }
    let _guard = relay_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    let main = cmake_debug_project(&root);
    let configured = std::process::Command::new("cmake")
        .arg("-S")
        .arg(&root)
        .arg("-B")
        .arg(root.join("build"))
        .output()
        .unwrap();
    assert!(configured.status.success(), "{configured:?}");
    let primary = tmp.path().join("primary");
    std::fs::create_dir_all(&primary).unwrap();
    with_relay_home(tmp.path(), || {
        // 1. Primary workspace root builds its target and runs cleanly.
        let mut app = App::new(root.clone()).unwrap();
        app.begin_debug_build(&main);
        assert_eq!(app.status, "Building main.cpp for debugging…");
        let (source, built) = finished_debug_build(&mut app);
        assert_eq!(source, main);
        let built = built.unwrap_or_else(|f| panic!("{}\n{}", f.summary, f.output));
        assert_eq!(
            built.binary.canonicalize().unwrap(),
            root.join("build/app").canonicalize().unwrap()
        );
        assert!(built.how.starts_with("cmake --build"), "{}", built.how);
        assert!(built.how.ends_with("(target app)"), "{}", built.how);
        let ran = std::process::Command::new(&built.binary).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&ran.stdout).trim(), "4.000000");
        assert!(!root.join("src/main.dbg").exists(), "nothing lands in src/");

        // 2. Added workspace folder builds its own project, not the primary root's.
        let mut multi = App::new(primary.clone()).unwrap();
        multi.roots.add(root.clone());
        multi.begin_debug_build(&main);
        let (_, built) = finished_debug_build(&mut multi);
        let built = built.unwrap_or_else(|f| panic!("{}\n{}", f.summary, f.output));
        assert_eq!(
            built.binary.canonicalize().unwrap(),
            root.join("build/app").canonicalize().unwrap()
        );
    });
}

/// #1359, negative: a build that fails says so on the status line and keeps
/// the compiler's whole output in OUTPUT, and a new F5 drops a build still
/// running rather than launching it later.
#[test]
fn a_failed_debug_build_says_why_and_keeps_its_output() {
    use crate::lsp::manager::is_on_path;
    if !is_on_path("c++") {
        return;
    }
    let _guard = relay_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    // Not configured: no build folder, so main.cpp builds alone and
    // cannot find geom.hpp.
    let main = cmake_debug_project(&root);
    with_relay_home(tmp.path(), || {
        let mut app = App::new(root.clone()).unwrap();
        app.begin_debug_build(&main);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        while !app.poll_debug_build() {
            assert!(
                std::time::Instant::now() < deadline,
                "the build never ended"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(
            app.status.starts_with("Build for debug failed: c++ failed"),
            "{}",
            app.status
        );
        assert!(app.status.contains("geom.hpp"), "{}", app.status);
        assert!(
            app.status
                .ends_with("(full output in OUTPUT › Debug Build)")
        );
        assert!(app.run_debug.feedback_is_error);
        let lines = crate::output::snapshot("Debug Build").expect("the build's output is kept");
        assert!(lines.iter().any(|l| l.text.contains("geom.hpp")));
        assert!(!root.join("src/main.dbg").exists());
        assert!(!app.poll_debug_build(), "a finished build reports once");

        app.begin_debug_build(&main);
        app.editor.path = None;
        app.start_debug_session();
        assert!(
            app.debug.build.is_none(),
            "a new F5 drops the running build"
        );
        assert_eq!(app.status, "Open a file to debug");

        // Stop while the build runs: it never launches.
        app.begin_debug_build(&main);
        app.debug_stop_by_user();
        assert!(app.debug.build.is_none(), "Stop drops the running build");
        assert!(!app.poll_debug_build());
    });
}

/// Press `code` with no modifiers in the Run and Debug side bar.
fn press_in_run_debug(app: &mut App, code: KeyCode) {
    app.handle_key(key(code, KeyModifiers::NONE)).unwrap();
}

/// #2748: in a paused session, clicking a debug row puts the keyboard cursor
/// on it, and Tab + arrows walk past headers to `payload`, where Shift+F10
/// opens the same context menu as a right-click so Add to Watch runs by key.
#[test]
fn debug_panel_keyboard_walk_context_menu_and_row_click() {
    let tmp = tempfile::tempdir().unwrap();
    let Some(mut app) = app_paused_with_a_payload(tmp.path(), false) else {
        return;
    };
    app.sidebar_view = SidebarView::RunDebug;
    app.show_tree = true;
    app.focus_pane(Pane::Tree);
    draw(&mut app, 120, 40);
    let payload = debug_row_index(&app, "payload").unwrap();

    // Clicking a row puts the keyboard cursor on it, as in VS Code.
    let y = (0..40)
        .find(|&y| app.run_debug.debug_row_at(y) == Some(payload))
        .expect("payload's row is drawn");
    let x = app.run_debug.last_area.x + 3;
    left_click(&mut app, x, y);
    assert_eq!(app.run_debug.row_cursor, Some(payload));

    // Esc hands keys back to the prompt, then Tab walks from the top to payload.
    press_in_run_debug(&mut app, KeyCode::Esc);
    assert_eq!(app.run_debug.row_cursor, None);
    press_in_run_debug(&mut app, KeyCode::Tab);
    let first = app
        .run_debug
        .row_cursor
        .expect("Tab hands the rows the keys");
    assert!(!matches!(
        app.run_debug.debug_rows[first].kind,
        crate::widgets::run_debug::DebugRowKind::Header { .. }
    ));
    while app.run_debug.row_cursor != Some(payload) {
        let before = app.run_debug.row_cursor;
        press_in_run_debug(&mut app, KeyCode::Down);
        assert_ne!(app.run_debug.row_cursor, before, "Down moves on to payload");
    }
    app.handle_key(key(KeyCode::F(10), KeyModifiers::SHIFT))
        .unwrap();
    let menu = app
        .context_menu
        .as_ref()
        .expect("Shift+F10 opens the row's menu");
    let labels: Vec<String> = menu
        .items
        .iter()
        .filter_map(|e| match e {
            MenuEntry::Item { label, .. } => Some(label.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(labels, ["Copy Value", "Copy as Expression", "Add to Watch"]);
    press_in_run_debug(&mut app, KeyCode::Down);
    press_in_run_debug(&mut app, KeyCode::Down);
    press_in_run_debug(&mut app, KeyCode::Enter);
    assert_eq!(app.watch_exprs, ["payload"]);
    app.debug_stop();
}

/// Debug rows standing in for a paused session's (#2748): two section
/// headers around a frame, a scope and two variables, then a watch, the
/// add row and a breakpoint.
fn app_with_debug_rows(root: &Path) -> App {
    use crate::widgets::run_debug::{DebugRow, DebugRowKind};
    let mut app = App::new(root.to_path_buf()).unwrap();
    app.sidebar_view = SidebarView::RunDebug;
    app.show_tree = true;
    app.focus_pane(Pane::Tree);
    let row = |indent, kind| DebugRow { indent, kind };
    let variable = |name: &str| DebugRowKind::Variable {
        parent_ref: 1,
        reference: 0,
        expandable: false,
        expanded: false,
        name: name.into(),
        value: "1".into(),
        type_name: "int".into(),
        evaluate_name: Some(name.into()),
    };
    let file = root.join("s.py");
    std::fs::write(&file, "a = 1\nb = 2\n").unwrap();
    app.editor.breakpoints.entry(file).or_default().insert(2);
    app.sync_breakpoint_list();
    app.watch_exprs = vec![String::from("a + b")];
    app.run_debug.debug_active = true;
    app.run_debug.debug_rows = vec![
        row(
            0,
            DebugRowKind::Header {
                title: "CALL STACK".into(),
            },
        ),
        row(
            1,
            DebugRowKind::Frame {
                id: 1,
                selected: true,
                name: "main".into(),
                location: "s.py:2".into(),
            },
        ),
        row(
            0,
            DebugRowKind::Header {
                title: "VARIABLES".into(),
            },
        ),
        row(
            1,
            DebugRowKind::Scope {
                name: "Locals".into(),
                index: 0,
                open: None,
            },
        ),
        row(2, variable("a")),
        row(2, variable("b")),
        row(
            0,
            DebugRowKind::Header {
                title: "WATCH".into(),
            },
        ),
        row(
            1,
            DebugRowKind::Watch {
                index: 0,
                expression: "a + b".into(),
                value: "3".into(),
                available: true,
                changed: false,
                pending: false,
                reference: 0,
                expandable: false,
                expanded: false,
            },
        ),
        row(1, DebugRowKind::WatchAdd),
        row(
            0,
            DebugRowKind::Header {
                title: "BREAKPOINTS".into(),
            },
        ),
        row(
            1,
            DebugRowKind::Breakpoint {
                index: 0,
                path: root.join("s.py"),
                line: 2,
            },
        ),
    ];
    draw(&mut app, 120, 40);
    app
}

/// Scrolling a tall VARIABLES tree works with either the prompt or the
/// rows focused. A rebuild must not snap the viewport back (#962).
#[test]
fn debug_tree_wheel_paging_drag_and_collapse() {
    use crate::widgets::run_debug::DebugRowKind;
    use crossterm::event::{MouseButton, MouseEventKind};
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_debug_rows(tmp.path());
    assert_eq!(app.run_debug.last_scrollbar, Rect::default());
    let rows = app.run_debug.debug_rows.clone();
    let mut expanded = rows.clone();
    expanded.splice(
        5..5,
        (0..80).map(|i| {
            let mut row = rows[4].clone();
            if let DebugRowKind::Variable { name, .. } = &mut row.kind {
                *name = format!("key_{i:02}");
            }
            row
        }),
    );
    app.run_debug.replace_rows(expanded.clone());
    draw(&mut app, 120, 40);
    let bar = app.run_debug.last_scrollbar;
    assert_eq!(bar.width, 1);
    let page = app.run_debug.last_debug_rows_shown;
    assert_eq!(page, usize::from(bar.height));
    assert!(page > 5 && page < 40);
    let x = bar.x - 8;
    let y = bar.y + 4;
    app.run_debug.repl_input = "invoice".into();
    press_in_run_debug(&mut app, KeyCode::PageDown);
    assert_eq!(app.run_debug.debug_scroll, page);
    assert_eq!(app.run_debug.row_cursor, None);
    press_in_run_debug(&mut app, KeyCode::PageUp);
    assert_eq!(app.run_debug.debug_scroll, 0);
    assert_eq!(app.run_debug.repl_input, "invoice");

    app.run_debug.put_row_cursor(4);
    wheel(&mut app, MouseEventKind::ScrollDown, x, y);
    assert_eq!(app.run_debug.debug_scroll, 3);
    assert_eq!(app.run_debug.debug_row_at(y), Some(4), "last frame");
    wheel(&mut app, MouseEventKind::ScrollDown, x, y);
    app.run_debug.replace_rows(expanded.clone());
    draw(&mut app, 120, 40);
    assert_eq!(app.run_debug.debug_scroll, 6);
    assert_eq!(app.run_debug.row_cursor, Some(6));
    assert_eq!(app.run_debug.debug_row_at(y), Some(10));

    let end = bar.y + bar.height - 1;
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), bar.x, end));
    assert_eq!(app.run_debug.debug_scroll, expanded.len() - page);
    draw(&mut app, 120, 40);
    assert_eq!(app.run_debug.debug_row_at(end), Some(expanded.len() - 1));
    assert_eq!(app.run_debug.debug_row_at(end + 1), None);
    app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), x, bar.y));
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), x, bar.y));
    assert_eq!(app.run_debug.debug_scroll, 0);
    assert_eq!(app.watch_exprs, ["a + b"]);

    press_in_run_debug(&mut app, KeyCode::End);
    draw(&mut app, 120, 40);
    assert_eq!(app.run_debug.debug_scroll, expanded.len() - page);
    wheel(&mut app, MouseEventKind::ScrollDown, x, y);
    assert_eq!(app.run_debug.debug_scroll, expanded.len() - page);
    wheel(&mut app, MouseEventKind::ScrollUp, x, y);
    assert_eq!(app.run_debug.debug_scroll, expanded.len() - page - 3);
    draw(&mut app, 120, 48);
    assert_eq!(
        app.run_debug.debug_scroll + app.run_debug.last_debug_rows_shown,
        expanded.len()
    );
    app.run_debug.replace_rows(rows);
    draw(&mut app, 120, 40);
    assert_eq!(app.run_debug.debug_scroll, 0);
    assert_eq!(app.run_debug.last_scrollbar, Rect::default());
    assert_eq!(app.run_debug.repl_input, "invoice");
}

/// #2748: debug rows skip section headers on navigation, hand keys back on
/// Esc/typing/Backspace/prompt-click without deleting watches, and Delete
/// removes the selected watch or breakpoint.
#[test]
fn debug_rows_navigation_delete_and_prompt_handoff() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_debug_rows(tmp.path());
    let cursor = |app: &App| app.run_debug.row_cursor;
    assert_eq!(cursor(&app), None, "the prompt has the keys at first");
    press_in_run_debug(&mut app, KeyCode::Tab);
    assert_eq!(cursor(&app), Some(1), "Tab: the frame, under its header");
    press_in_run_debug(&mut app, KeyCode::Down);
    assert_eq!(cursor(&app), Some(3), "Down skips the VARIABLES header");
    press_in_run_debug(&mut app, KeyCode::Down);
    press_in_run_debug(&mut app, KeyCode::Down);
    assert_eq!(cursor(&app), Some(5));
    press_in_run_debug(&mut app, KeyCode::Left);
    assert_eq!(cursor(&app), Some(3), "Left: the scope `b` sits under");
    press_in_run_debug(&mut app, KeyCode::End);
    assert_eq!(cursor(&app), Some(10), "End: the breakpoint");
    press_in_run_debug(&mut app, KeyCode::Up);
    assert_eq!(cursor(&app), Some(8), "Up skips the BREAKPOINTS header");
    press_in_run_debug(&mut app, KeyCode::Home);
    assert_eq!(cursor(&app), Some(1));
    press_in_run_debug(&mut app, KeyCode::Up);
    assert_eq!(cursor(&app), Some(1), "the first row stays put");
    press_in_run_debug(&mut app, KeyCode::Esc);
    assert_eq!(cursor(&app), None, "Esc: back to the prompt");
    assert_eq!(app.sidebar_view, SidebarView::RunDebug, "the view stays");
    app.handle_key(key(KeyCode::BackTab, KeyModifiers::SHIFT))
        .unwrap();
    assert_eq!(cursor(&app), Some(10), "Shift+Tab enters at the last row");
    press_in_run_debug(&mut app, KeyCode::Char('x'));
    assert_eq!(cursor(&app), None, "typing goes to the prompt");
    assert_eq!(app.run_debug.repl_input, "x");

    // Backspace edits the prompt without deleting a watch, and clicking the
    // prompt returns focus to it.
    app.run_debug.repl_input = String::from("ab");
    press_in_run_debug(&mut app, KeyCode::Tab);
    app.run_debug.row_cursor = Some(7);
    press_in_run_debug(&mut app, KeyCode::Backspace);
    assert_eq!(app.watch_exprs, ["a + b"], "the watch stays");
    assert_eq!(cursor(&app), None);
    assert_eq!(app.run_debug.repl_input, "a", "Backspace edited the prompt");
    press_in_run_debug(&mut app, KeyCode::Tab);
    assert!(cursor(&app).is_some());
    let area = app.run_debug.last_prompt_area;
    left_click(&mut app, area.x + 3, area.y);
    assert_eq!(cursor(&app), None, "the prompt has the keys");

    // Delete on a watch removes the watch; on a breakpoint removes the breakpoint.
    press_in_run_debug(&mut app, KeyCode::Tab);
    app.run_debug.row_cursor = Some(7);
    press_in_run_debug(&mut app, KeyCode::Delete);
    assert!(app.watch_exprs.is_empty(), "the watch is gone");
    let mut app = app_with_debug_rows(tmp.path());
    press_in_run_debug(&mut app, KeyCode::BackTab);
    assert_eq!(app.run_debug.row_cursor, Some(10));
    press_in_run_debug(&mut app, KeyCode::Delete);
    assert!(app.editor.breakpoints.is_empty(), "the breakpoint is gone");
}

/// A stand-in for the debugger tooling (#2803): nothing is ready until a
/// launch has it prepared, and preparing waits until the test lets it go,
/// then makes `will_be` ready, or fails with `fail`.
struct HeldTooling {
    release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    ready: std::sync::Mutex<Option<crate::dap::install::Ready>>,
    will_be: crate::dap::install::Ready,
    fail: Option<String>,
    prepared: std::sync::atomic::AtomicUsize,
    /// Looks ready as soon as preparing starts, before it is done, as the
    /// debug venv's `python` is there before debugpy is installed.
    looks_ready_early: std::sync::atomic::AtomicBool,
    /// The folders asked for their Rust formatters (#998), held like a
    /// preparing until released.
    rust_asked: std::sync::Mutex<Vec<PathBuf>>,
}

impl crate::dap::install::DebugTooling for HeldTooling {
    fn ready(&self, _: crate::dap::install::Tooling) -> Option<crate::dap::install::Ready> {
        self.ready.lock().unwrap().clone()
    }

    fn prepare(&self, _: crate::dap::install::Tooling) -> Result<(), String> {
        if self
            .looks_ready_early
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            *self.ready.lock().unwrap() = Some(self.will_be.clone());
        }
        self.prepared
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let _ = self.release.lock().unwrap().recv();
        if let Some(why) = &self.fail {
            return Err(why.clone());
        }
        *self.ready.lock().unwrap() = Some(self.will_be.clone());
        Ok(())
    }

    fn rust_formatters(&self, cwd: &Path) -> Vec<String> {
        self.rust_asked.lock().unwrap().push(cwd.to_path_buf());
        let _ = self.release.lock().unwrap().recv();
        vec![String::from(
            "command script import \"/sysroot/lib/rustlib/etc/lldb_lookup.py\"",
        )]
    }
}

/// An app with `name` open in a fresh folder and the debugger tooling held
/// by a [`HeldTooling`]; the sender lets its preparing go.
fn app_with_held_tooling(
    name: &str,
    will_be: impl FnOnce(&Path) -> crate::dap::install::Ready,
    fail: Option<&str>,
) -> (
    tempfile::TempDir,
    App,
    std::sync::Arc<HeldTooling>,
    std::sync::mpsc::Sender<()>,
) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let file = root.join(name);
    std::fs::write(&file, "print('hi')\n").unwrap();
    let mut app = App::new(root.clone()).unwrap();
    app.editor.open_pinned(&file).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let tooling = std::sync::Arc::new(HeldTooling {
        release: std::sync::Mutex::new(rx),
        ready: std::sync::Mutex::new(None),
        will_be: will_be(&root),
        fail: fail.map(String::from),
        prepared: std::sync::atomic::AtomicUsize::new(0),
        looks_ready_early: std::sync::atomic::AtomicBool::new(false),
        rust_asked: std::sync::Mutex::new(Vec::new()),
    });
    app.debug.tooling = tooling.clone();
    (tmp, app, tooling, tx)
}

/// Poll the debugger setups until one settles.
fn settle_debug_setup(app: &mut App) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !app.poll_debug_setups() {
        assert!(
            std::time::Instant::now() < deadline,
            "the debugger setup never settled"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// Wait until the held tooling's preparing has started.
fn preparing_started(tooling: &HeldTooling) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while tooling.prepared.load(std::sync::atomic::Ordering::SeqCst) == 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "preparing never started"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// #2803: debugger setup runs off the UI thread; a second F5 shares the same
/// setup job even if the venv already looks ready mid-install, and a JS setup
/// failure reports its error once settled.
#[test]
fn debugger_setup_waits_off_ui_thread_shares_job_even_if_early_ready_and_reports_errors() {
    // 1. Python setup runs off-thread and a second F5 waits on the same job.
    let (_tmp, mut app, tooling, release) = app_with_held_tooling(
        "main.py",
        |root| crate::dap::install::Ready::Python(root.join("no-such-python")),
        None,
    );
    app.start_debug_session();
    assert_eq!(app.status, "Setting up the Python debugger…");
    assert!(app.debug.sessions.is_empty());
    app.start_debug_session();
    assert_eq!(app.status, "Setting up the Python debugger…");
    release.send(()).unwrap();
    settle_debug_setup(&mut app);
    assert_eq!(
        tooling.prepared.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "both launches waited on one setup"
    );
    assert!(
        app.status.starts_with("Failed to start debugger"),
        "launch ran once ready: {}",
        app.status
    );

    // 2. A debugger that looks ready mid-setup (venv python present before
    //    debugpy finishes) still makes a second F5 wait on the active setup.
    let (_tmp, mut app, tooling, release) = app_with_held_tooling(
        "main.py",
        |root| crate::dap::install::Ready::Python(root.join("no-such-python")),
        None,
    );
    tooling
        .looks_ready_early
        .store(true, std::sync::atomic::Ordering::SeqCst);
    app.start_debug_session();
    preparing_started(&tooling);
    app.status.clear();
    app.start_debug_session();
    assert_eq!(
        app.status, "Setting up the Python debugger…",
        "the second F5 waits for the setup, and says so"
    );
    assert_eq!(app.parked_setup_launches(), 1);
    release.send(()).unwrap();
    settle_debug_setup(&mut app);
    assert!(
        app.status.starts_with("Failed to start debugger"),
        "the launch ran once the setup was done: {}",
        app.status
    );

    // 3. A JavaScript setup failure surfaces its error once settled.
    let (_tmp, mut app, _tooling, release) = app_with_held_tooling(
        "main.js",
        |root| crate::dap::install::Ready::Js {
            node: String::from("node"),
            server: root.join("dapDebugServer.js"),
        },
        Some("Debugger setup failed: offline"),
    );
    app.start_debug_session();
    assert_eq!(app.status, "Setting up the JavaScript debugger…");
    release.send(()).unwrap();
    settle_debug_setup(&mut app);
    assert_eq!(app.status, "Debugger setup failed: offline");
    assert!(app.run_debug.feedback_is_error);
}

/// #2803: a launch parked waiting for debugger setup is dropped by Stop, by a
/// newer Debug Test launch, and by switching workspaces.
#[test]
fn debugger_setup_parked_launch_dropped_by_stop_debug_test_and_workspace_switch() {
    // 1. Stop drops a waiting launch; setup still finishes silently.
    let (_tmp, mut app, _tooling, release) = app_with_held_tooling(
        "main.py",
        |root| crate::dap::install::Ready::Python(root.join("no-such-python")),
        None,
    );
    app.start_debug_session();
    app.debug_stop_by_user();
    app.status.clear();
    release.send(()).unwrap();
    settle_debug_setup(&mut app);
    assert_eq!(app.status, "", "nothing launched after Stop");

    // 2. Debug Test supersedes an older waiting JS launch.
    let (tmp, mut app, _tooling, release) = app_with_held_tooling(
        "main.js",
        |root| crate::dap::install::Ready::Js {
            node: String::from("node"),
            server: root.join("dapDebugServer.js"),
        },
        None,
    );
    app.start_debug_session();
    assert_eq!(app.parked_setup_launches(), 1);
    let notes = tmp.path().canonicalize().unwrap().join("notes.txt");
    std::fs::write(&notes, "").unwrap();
    app.editor.open_pinned(&notes).unwrap();
    app.debug_named_test_now(String::from("test_adds"));
    assert_eq!(
        app.parked_setup_launches(),
        0,
        "the older launch no longer waits to replace the test"
    );
    release.send(()).unwrap();
    settle_debug_setup(&mut app);
    assert!(app.debug.sessions.is_empty(), "nothing older started");

    // 3. Switching workspaces drops a waiting launch.
    let (_tmp, mut app, _tooling, _release) = app_with_held_tooling(
        "main.py",
        |root| crate::dap::install::Ready::Python(root.join("no-such-python")),
        None,
    );
    app.start_debug_session();
    assert_eq!(app.parked_setup_launches(), 1);
    let other = tempfile::tempdir().unwrap();
    app.change_workspace_root(other.path().to_path_buf());
    app.settle_workspace_load();
    assert_eq!(app.parked_setup_launches(), 0);
}

/// A compound of two Python members, both waiting for the debugger, with
/// `stop_all` as given, and a member `A` already running that ends at once.
fn compound_with_members_waiting_for_setup(
    stop_all: bool,
) -> (tempfile::TempDir, App, std::sync::mpsc::Sender<()>) {
    let (tmp, mut app, _tooling, release) = app_with_held_tooling(
        "s.py",
        |root| crate::dap::install::Ready::Python(root.join("no-such-python")),
        None,
    );
    let root = tmp.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join(".vscode")).unwrap();
    std::fs::write(
        root.join(".vscode/launch.json"),
        format!(
            r#"{{"version":"0.2.0","configurations":[
                {{"name":"P1","type":"python","request":"launch","program":"s.py"}},
                {{"name":"P2","type":"python","request":"launch","program":"s.py"}}],
              "compounds":[{{"name":"Set","configurations":["P1","P2"],"stopAll":{stop_all}}}]}}"#
        ),
    )
    .unwrap();
    let compound = crate::dap::configs::discover_compounds(&root)
        .into_iter()
        .find(|c| c.name == "Set")
        .expect("the compound parses");
    app.launch_compound(&compound);
    assert_eq!(app.parked_setup_launches(), 2, "{}", app.status);
    app.debug.sessions.push("A", stub_member(true));
    app.debug.sessions.focus(0);
    poll_until_shrinks(&mut app, 1);
    (tmp, app, release)
}

/// #2803: compounds with members waiting for setup keep naming members
/// skipped for their own preLaunchTask, drop waiting members on `stopAll: true`
/// when a sibling ends, and keep them waiting when `stopAll: false`.
#[test]
fn compound_members_waiting_for_debugger_setup_handle_skips_and_stop_all() {
    // 1. Waiting compound still names a skipped member in feedback and status.
    let (_tmp, mut app, _tooling, release) = app_with_held_tooling(
        "s.py",
        |root| crate::dap::install::Ready::Python(root.join("no-such-python")),
        None,
    );
    let root = app.workspace_root().to_path_buf();
    std::fs::create_dir_all(root.join(".vscode")).unwrap();
    std::fs::write(
        root.join(".vscode/launch.json"),
        r#"{ "configurations": [
            { "name": "Server", "type": "python", "request": "launch", "program": "s.py" },
            { "name": "Client", "type": "python", "request": "launch", "program": "c.py",
              "preLaunchTask": "build-client" }
        ],
        "compounds": [
            { "name": "Pair", "configurations": ["Server", "Client"] }
        ]}"#,
    )
    .unwrap();
    pick_debug_row(&mut app, "Pair");
    let feedback = app.run_debug.feedback.clone().unwrap_or_default();
    for (what, line) in [("feedback", &feedback), ("status", &app.status)] {
        assert!(
            line.contains("setting up the debugger for Server"),
            "staging: Server waits for its debugger ({what}): {line}"
        );
        assert!(
            line.contains("Client") && line.contains("preLaunchTask"),
            "the skipped member is named ({what}): {line}"
        );
    }
    release.send(()).unwrap();
    settle_debug_setup(&mut app);

    // 2. stopAll: true stops members still waiting for their debugger.
    let (_tmp, mut app, release) = compound_with_members_waiting_for_setup(true);
    assert_eq!(app.parked_setup_launches(), 0);
    assert_eq!(
        app.status,
        "A ended — stopAll stopped the rest of the compound"
    );
    release.send(()).unwrap();
    settle_debug_setup(&mut app);
    assert!(app.debug.sessions.is_empty(), "no member started after");

    // 3. stopAll: false keeps waiting members parked when a sibling ends.
    let (_tmp, app, _release) = compound_with_members_waiting_for_setup(false);
    assert_eq!(app.parked_setup_launches(), 2, "the rest still wait");
    assert_eq!(
        app.status,
        "A ended — the rest start when their debugger is set up · Shift+F5 stops all"
    );
}

/// #2943: Run and Debug opens from Cmd+Shift+D or the activity-bar icon,
/// keeps its launch-config row clickable on non-runnable files, and refreshes
/// runnability when opening or switching files while preserving feedback.
#[test]
fn run_debug_sidebar_open_config_row_and_file_switch_refresh() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join(".croft")).unwrap();
    std::fs::write(
        tmp.path().join(".croft/launch.json"),
        r#"{"configurations":[
            {"name":"API","type":"python","program":"api.py"},
            {"name":"Worker","type":"python","program":"worker.py"}
        ]}"#,
    )
    .unwrap();
    let readme = tmp.path().join("README.md");
    let script = tmp.path().join("hello.py");
    std::fs::write(&readme, "# docs\n").unwrap();
    std::fs::write(&script, "print('hi')\n").unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&readme).unwrap();
    app.show_tree = true;
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
    term.draw(|f| app.render(f)).unwrap();

    // Activity-bar click switches to Run & Debug; Cmd+Shift+D jumps from Editor.
    let run_icon = app.sidebar_areas.activity_icons[ActivityIcon::RunDebug];
    assert!(run_icon.height > 0, "run-debug icon must be laid out");
    left_click(&mut app, run_icon.x, run_icon.y);
    assert_eq!(app.sidebar_view, SidebarView::RunDebug);
    app.set_sidebar_view(SidebarView::Explorer);
    app.focus_pane(Pane::Editor);
    app.handle_key(key(
        KeyCode::Char('d'),
        KeyModifiers::SUPER | KeyModifiers::SHIFT,
    ))
    .unwrap();
    assert_eq!(app.sidebar_view, SidebarView::RunDebug);

    // Non-runnable file still exposes a clickable launch config row.
    assert_eq!(app.run_debug.active_file.as_deref(), Some(readme.as_path()));
    assert!(!app.run_debug.runnable);
    assert_eq!(app.run_debug.config_count, 2);
    term.draw(|f| app.render(f)).unwrap();
    let screen = screen_text(&term);
    assert!(
        screen.contains("2 debug entries"),
        "config row must stay visible on non-runnable file:\n{screen}"
    );
    assert_eq!(
        app.run_debug.last_button_area,
        ratatui::layout::Rect::default()
    );
    let cfg = app.run_debug.last_config_area;
    assert!(cfg.width > 0, "config row must record its clickable rect");
    left_click(&mut app, cfg.x + 1, cfg.y);
    assert!(
        app.list_picker.is_some(),
        "clicking the config row on a non-runnable file opens the debug config picker"
    );
    app.list_picker = None;

    // Opening a runnable file refreshes runnability while staying on the same
    // file preserves launch feedback.
    app.editor.open_pinned(&script).unwrap();
    app.sync_open_file_poll_mtime();
    assert_eq!(app.run_debug.active_file.as_deref(), Some(script.as_path()));
    assert!(
        app.run_debug.runnable,
        "switching to hello.py refreshes runnability"
    );
    app.run_debug.feedback = Some(String::from("launch note"));
    term.draw(|f| app.render(f)).unwrap();
    assert_eq!(
        app.run_debug.feedback.as_deref(),
        Some("launch note"),
        "same-file render must not clear feedback"
    );
    assert!(
        screen_text(&term).contains("Run hello.py"),
        "Run button reflects the newly active file"
    );

    // Direct tab selection refreshes on next render too.
    app.editor.select(0);
    term.draw(|f| app.render(f)).unwrap();
    assert_eq!(app.run_debug.active_file.as_deref(), Some(readme.as_path()));
    assert!(
        !app.run_debug.runnable,
        "switching back to README.md clears runnability"
    );

    // Deferred sync after a debug session ends updates active_file / runnability
    // without wiping session-end feedback.
    app.run_debug.debug_active = true;
    app.editor.select(1);
    app.sync_open_file_poll_mtime();
    assert_eq!(
        app.run_debug.active_file.as_deref(),
        Some(readme.as_path()),
        "live session defers idle panel refresh"
    );
    app.run_debug.debug_active = false;
    app.run_debug.session_ended = true;
    app.run_debug.feedback = Some(String::from("Program exited"));
    app.run_debug.feedback_is_error = false;
    term.draw(|f| app.render(f)).unwrap();
    assert_eq!(app.run_debug.active_file.as_deref(), Some(script.as_path()));
    assert!(app.run_debug.runnable);
    assert_eq!(
        app.run_debug.feedback.as_deref(),
        Some("Program exited"),
        "deferred post-session sync preserves session-end feedback"
    );
}

/// A Run request must not attach to a process or execute the wrong file
/// after the selected configuration is deleted (#1404).
#[test]
fn run_without_debugging_refuses_attach_and_stale_selections() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join(".vscode")).unwrap();
    std::fs::write(
        root.join(".vscode/launch.json"),
        r#"[{"name":"Remote","type":"debugpy","request":"attach","port":12345}]"#,
    )
    .unwrap();
    let mut app = app_with_open_file(&root, "wrong.py", "pass\n");
    app.selected_debug_config = Some("Remote".into());
    let previous = app.terminals.len();
    app.handle_key(key(KeyCode::F(5), KeyModifiers::ALT))
        .unwrap();
    assert!(app.status.contains("Use F5 to attach"), "{}", app.status);
    assert!(app.debug.sessions.is_empty());
    std::fs::remove_file(root.join(".vscode/launch.json")).unwrap();
    assert!(run_palette_row_titled(
        &mut app,
        "Debug: Run Without Debugging"
    ));
    assert!(app.status.contains("no longer exists"), "{}", app.status);
    assert_eq!(app.terminals.len(), previous);
    assert!(app.selected_debug_config.is_none());
    assert!(app.debug.sessions.is_empty());
}

/// Run Without Debugging keeps Stop and Restart on the toolbar without
/// offering pause or step commands to a program running freely.
#[test]
fn run_without_debugging_toolbar_keeps_restart_and_stop_only() {
    use crate::widgets::run_debug::DebugControl;
    let (_tmp, mut app, _, _) = debug_toolbar_app(false);
    app.debug.sessions.focused_mut().unwrap().no_debug = true;
    app.refresh_debug_panel();
    let _term = draw_terminal(&mut app, 120, 32);
    for control in DebugControl::toolbar(false) {
        assert_eq!(
            debug_control_cell(&app, control).is_some(),
            matches!(control, DebugControl::Stop | DebugControl::Restart)
        );
    }
    app.debug_pause();
    assert!(app.status.contains("Pause is unavailable"));
    app.debug_stop();
}

/// #1404: with a launch.json configuration selected, the Run button's label
/// and action (and `Debug: Run Without Debugging`) launch the configuration
/// with `noDebug: true` and its `args`/`env` instead of running the bare
/// active file; with no configuration selected, the button still runs the
/// active file; and a terminated `noDebug` session reports "Run ended"
/// instead of "Program exited without hitting a breakpoint".
#[test]
fn run_without_debugging_follows_selected_config_and_falls_back_to_active_file() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let app_py = root.join("app.py");
    std::fs::write(&app_py, "print('hi')\n").unwrap();
    std::fs::create_dir_all(root.join(".vscode")).unwrap();
    std::fs::write(
        root.join(".vscode/tasks.json"),
        r#"{
            "version": "2.0.0",
            "tasks": [{ "label": "prep", "type": "shell", "command": "echo prep" }]
        }"#,
    )
    .unwrap();
    std::fs::write(
        root.join(".vscode/launch.json"),
        r#"{
            "version": "0.2.0",
            "configurations": [{
                "name": "App (dev)",
                "type": "debugpy",
                "request": "launch",
                "program": "${workspaceFolder}/app.py",
                "args": ["--port", "8000"],
                "env": { "APP_MODE": "dev" },
                "preLaunchTask": "prep",
                "stopOnEntry": true
            }]
        }"#,
    )
    .unwrap();

    let mut app = App::new(root.clone()).unwrap();
    app.editor.open(&app_py).unwrap();
    app.set_sidebar_view(SidebarView::RunDebug);
    assert_eq!(app.run_debug.button_label(), "Run app.py");

    // 1) No config selected -> Run button runs the active file in a terminal.
    let panes_before = app.terminals.len();
    app.run_debug_button_action();
    assert!(
        app.pending_debug_launch.is_none(),
        "with no config selected, Run must not start a launch.json launch"
    );
    assert!(
        app.terminals.len() > panes_before,
        "with no config selected, Run must launch the active file in a terminal"
    );

    // 2) With "App (dev)" selected -> button says "Run App (dev)" and runs the
    //    config through the launch.json pipeline with `noDebug: true`.
    app.selected_debug_config = Some(String::from("App (dev)"));
    app.refresh_run_debug();
    assert_eq!(app.run_debug.button_label(), "Run App (dev)");

    app.run_debug_button_action();
    let parked = app
        .pending_debug_launch
        .take()
        .expect("selected config runs through launch_debug_config and parks on preLaunchTask");
    let crate::app::PendingLaunchStep::Resolved(rc) = parked.step else {
        panic!("expected PendingLaunchStep::Resolved");
    };
    assert!(rc.no_debug, "Run Without Debugging must set no_debug");
    assert!(
        !rc.stop_on_entry,
        "Run Without Debugging must override stopOnEntry"
    );
    assert_eq!(rc.args, ["--port", "8000"]);
    assert_eq!(rc.env.get("APP_MODE").map(String::as_str), Some("dev"));
    let req = crate::dap::configs::debugpy_request(&rc, std::path::Path::new("/usr/bin/python3"));
    assert_eq!(req["arguments"]["noDebug"], true);
    assert_eq!(
        req["arguments"]["args"],
        serde_json::json!(["--port", "8000"])
    );
    assert_eq!(req["arguments"]["env"]["APP_MODE"], "dev");

    // 3) Terminating a `noDebug` session reports "Run ended" even when editor
    //    breakpoints are present (never "Program exited without hitting a breakpoint").
    app.editor
        .breakpoints
        .entry(app_py.clone())
        .or_default()
        .insert(1);
    let mut session = stub_emitting(&[r#"{"seq":1,"type":"event","event":"terminated"}"#]);
    session.no_debug = true;
    app.debug.sessions.replace_with("App (dev)", session);
    poll_until(&mut app, |a| a.debug.sessions.is_empty());
    assert_eq!(app.run_debug.feedback.as_deref(), Some("Run ended"));
    assert_eq!(app.status, "Run ended");
}

/// #1032: a DAP `runInTerminal` reverse request spawns the debuggee in a new
/// focused croft terminal pane with the requested cwd/env, replies with its
/// `processId`, and accepts interactive stdin typed into that terminal.
#[test]
fn dap_run_in_terminal_spawns_interactive_terminal_and_replies_with_pid() {
    let tmp = tempfile::tempdir().unwrap();
    use crate::test_budget::await_spawned;
    use std::time::Duration;
    let reply_path = tmp.path().join("dap-reply.log");
    std::fs::write(tmp.path().join("marker"), "HERE").unwrap();
    let req_json = serde_json::json!({
        "seq": 9,
        "type": "request",
        "command": "runInTerminal",
        "arguments": {
            "kind": "integrated",
            "title": "Ask Debug",
            "cwd": tmp.path().to_string_lossy(),
            "args": [
                "/bin/sh",
                "-c",
                r#"IFS= read -r name; printf 'GOT:%s:%s:%s:%s\n' "$GREETING" "$name" "$(cat marker)" "${HOME-unset}""#
            ],
            "env": { "GREETING": "HELLO", "HOME": null }
        }
    })
    .to_string();
    // A fake adapter records all replies in its own working directory.
    let script = format!(
        "printf 'Content-Length: %d\\r\\n\\r\\n%s' {} '{}'; cat > dap-reply.log",
        req_json.len(),
        req_json.replace('\'', "'\\''"),
    );
    for (background, switch_mid_poll) in [(false, false), (true, false), (true, true)] {
        let session = crate::dap::session::DapSession::launch_with(
            "sh",
            &[String::from("-c"), script.clone()],
            tmp.path(),
            serde_json::json!({"type": "request", "command": "launch", "arguments": {"console":"integratedTerminal"}}),
            std::collections::BTreeMap::new(),
        )
        .expect("fake adapter spawns");

        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        let initial_terms = app.terminals.len();
        app.set_bottom_panel_tab(BottomPanelTab::Problems);
        let initial_focus = app.focus;
        app.debug.sessions.push("Ask", session);
        if background {
            app.debug.sessions.push("Other", stub_member(false));
            app.debug.sessions.focus(usize::from(!switch_mid_poll));
        }
        if switch_mid_poll {
            // The second member stopped just as Ask requested a terminal.
            let mut events = Vec::new();
            await_spawned(Duration::from_millis(750), "a terminal request", || {
                events.extend(app.debug.sessions.focused_mut().unwrap().poll());
                !events.is_empty()
            });
            app.refocus_debug_session(1, &mut events);
            assert_eq!(app.terminals.len(), initial_terms + 1);
        } else {
            await_spawned(
                Duration::from_millis(750),
                "the debug terminal to open",
                || {
                    app.poll_dap();
                    app.terminals.len() > initial_terms
                },
            );
        }
        if background {
            assert!(app.focus == initial_focus);
            assert_eq!(app.bottom_panel_tab, BottomPanelTab::Problems);
            assert_eq!(app.debug.sessions.focused_name(), Some("Other"));
        } else {
            assert!(app.focus == Pane::Terminal);
            assert!(app.show_terminal);
            assert_eq!(app.bottom_panel_tab, BottomPanelTab::Terminal);
            assert_eq!(app.active_terminal, initial_terms);
        }
        let term = &mut app.terminals[initial_terms];
        term.write_input(b"croft\r");
        await_spawned(
            Duration::from_millis(750),
            "the debuggee to read stdin",
            || term.visible_text().contains("GOT:HELLO:croft:HERE:unset"),
        );
        await_spawned(
            Duration::from_millis(500),
            "the adapter to receive the PID",
            || {
                std::fs::read_to_string(&reply_path)
                    .unwrap_or_default()
                    .contains("\"processId\"")
            },
        );
        let reply = std::fs::read_to_string(&reply_path).unwrap();
        assert!(reply.contains("\"request_seq\":9"), "{reply}");
        assert!(reply.contains("\"success\":true"), "{reply}");
        assert!(reply.contains("\"command\":\"runInTerminal\""), "{reply}");
        app.debug_stop();
        std::fs::remove_file(&reply_path).unwrap();
    }
}

/// #1032: a program whose adapter did not end it after Stop, as when its
/// connection broke, is ended by croft once the grace period is over.
#[test]
fn stopping_ends_a_terminal_program_its_adapter_left_running() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let mut open = |label: &str| {
        let term =
            PtyTerminal::new_running_with_env("cat", &[], tmp.path(), &[], Some(label.to_string()))
                .unwrap();
        let uid = term.uid();
        app.terminals.push(term);
        uid
    };
    let (debugged, other) = (open("debugged"), open("other"));
    let mut session = stub_member(false);
    session.terminal_panes.push(debugged);
    app.debug.sessions.push("Ask", session);
    app.debug_stop();
    let exited = |app: &mut App, uid: u64| {
        let term = app.terminals.iter_mut().find(|t| t.uid() == uid).unwrap();
        term.poll_exit();
        term.has_exited()
    };
    let now = std::time::Instant::now();
    app.end_leftover_terminals(now);
    assert!(!exited(&mut app, debugged), "the adapter gets its time");
    app.end_leftover_terminals(now + crate::app::debugger::TERMINAL_END_GRACE);
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(750),
        "the program to be ended",
        || exited(&mut app, debugged),
    );
    assert!(!exited(&mut app, other), "no other pane is touched");

    // The same when the adapter ends the session itself, for a member in the
    // background too, and in a pane closed meanwhile (Undo Close holds it).
    for background in [false, true] {
        let mut ended = stub_emitting(&[r#"{"seq":1,"type":"event","event":"terminated"}"#]);
        let left = app.terminals.pop().unwrap();
        ended.terminal_panes.push(left.uid());
        app.closed_terminals.push(crate::app::ClosedTerminal {
            term: left,
            idx: 0,
            closed_at: std::time::Instant::now(),
        });
        app.debug.sessions.push("Ends", ended);
        if background {
            app.debug.sessions.push("Runs", stub_member(false));
            app.debug.sessions.focus(1);
        }
        let members = app.debug.sessions.len();
        poll_until(&mut app, |a| a.debug.sessions.len() < members);
        app.end_leftover_terminals(
            std::time::Instant::now() + crate::app::debugger::TERMINAL_END_GRACE,
        );
        let term = &mut app.closed_terminals.last_mut().unwrap().term;
        crate::test_budget::await_spawned(
            std::time::Duration::from_millis(750),
            "the program in the closed pane to be ended",
            || {
                term.poll_exit();
                term.has_exited()
            },
        );
    }
}

/// #1032: a compound's later members add their terminals without taking the
/// keyboard from the member the debugger shows.
#[test]
fn a_background_members_terminal_leaves_the_focused_one_active() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let term = |label: &str| {
        PtyTerminal::new_running_with_env("cat", &[], tmp.path(), &[], Some(label.to_string()))
            .unwrap()
    };
    let before = app.terminals.len();
    app.show_debug_terminal(term("first"), true);
    let shown = app.active_terminal;
    assert!(app.focus == Pane::Terminal);
    app.show_debug_terminal(term("second"), false);
    assert_eq!(app.terminals.len(), before + 2);
    assert_eq!(app.active_terminal, shown);
    assert!(app.focus == Pane::Terminal);
}

/// The macOS system adapter can launch a target but fail to attach to
/// its own terminal launcher. Its dedicated PTY must outlive setup, get
/// keyboard focus and close when the target exits (#1032).
#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires lldb-dap (Xcode Command Line Tools) + cc"]
fn lldb_terminal_launch_reads_stdin_and_closes_the_pane_on_exit() {
    use crate::test_budget::await_spawned;
    use std::time::Duration;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    std::fs::write(
        root.join("ask.c"),
        r#"#include <stdio.h>
int main(void) {
    char name[64];
    fprintf(stderr, "Enter name: ");
    if (!fgets(name, sizeof(name), stdin)) return 1;
    printf("Hello %s", name);
    return 0;
}"#,
    )
    .unwrap();
    assert!(
        std::process::Command::new("cc")
            .args(["-g", "ask.c", "-o", "ask"])
            .current_dir(&root)
            .status()
            .unwrap()
            .success()
    );
    std::fs::create_dir(root.join(".vscode")).unwrap();
    std::fs::write(root.join(".vscode/launch.json"),
        r#"{"configurations":[{"name":"Ask","type":"lldb","program":"${workspaceFolder}/ask","terminal":"integrated"}]}"#).unwrap();
    let mut app = App::new(root).unwrap();
    pick_debug_row(&mut app, "Ask");
    assert!(app.focus == Pane::Terminal, "{}", app.status);
    let pane = app.active_terminal;
    await_spawned(Duration::from_secs(6), "LLDB's input prompt", || {
        app.poll_dap();
        app.terminals[pane].visible_text().contains("Enter name:")
    });
    app.terminals[pane].write_input(b"Grace Hopper\r");
    await_spawned(
        Duration::from_secs(6),
        "the end of the LLDB session and terminal",
        || {
            app.poll_dap();
            app.terminals[pane].poll_exit();
            app.debug.sessions.is_empty() && app.terminals[pane].has_exited()
        },
    );
    assert!(
        app.terminals[pane]
            .visible_text()
            .contains("Hello Grace Hopper")
    );
}

/// #1031: stopping in another file (Step Into, breakpoint, exception) opens it
/// (reusing any open tab across groups, otherwise the preview slot), centers
/// the stopped line, sets the stop arrow, lets the user switch tabs without
/// being yanked back on later ticks, and switches files when selecting a frame
/// in CALL STACK.
#[test]
fn debugger_stop_and_call_stack_selection_open_and_reveal_other_files() {
    if !has_python3() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let main_py = tmp.path().join("main2.py");
    let helper_py = tmp.path().join("helper.py");
    std::fs::write(
        &main_py,
        "from helper import util\nvalue = util(20)\nprint('value', value)\n",
    )
    .unwrap();
    std::fs::write(
        &helper_py,
        "def util(n):\n    doubled = n * 2\n    return doubled + 1\n",
    )
    .unwrap();

    // Stand-in adapter: initial stop on main2.py:2, stepIn stops on helper.py:2
    // with main2.py:2 as caller frame 2.
    let script = format!(
        r#"
import json, sys
seq = [0]
stepped = [False]
def read():
    hdr = {{}}
    while True:
        line = sys.stdin.buffer.readline()
        if not line: return None
        if line in (b"\r\n", b"\n"): break
        k, _, v = line.decode().partition(":")
        hdr[k.strip().lower()] = v.strip()
    n = int(hdr.get("content-length", "0"))
    return json.loads(sys.stdin.buffer.read(n))
def send(msg):
    seq[0] += 1
    msg["seq"] = seq[0]
    body = json.dumps(msg).encode()
    sys.stdout.buffer.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
    sys.stdout.buffer.flush()
def reply(req, body=None):
    send({{"type": "response", "request_seq": req["seq"], "success": True,
          "command": req["command"], "body": body or {{}}}})
def stop(reason):
    send({{"type": "event", "event": "stopped", "body": {{"reason": reason, "threadId": 1}}}})
while True:
    req = read()
    if req is None: break
    c = req["command"]
    if c == "initialize":
        reply(req)
        send({{"type": "event", "event": "initialized"}})
    elif c == "configurationDone":
        reply(req)
        stop("breakpoint")
    elif c == "threads":
        reply(req, {{"threads": [{{"id": 1, "name": "main"}}]}})
    elif c == "stackTrace":
        if stepped[0]:
            reply(req, {{"stackFrames": [
                {{"id": 10, "name": "util", "line": 2, "column": 1, "source": {{"path": {helper}}}}},
                {{"id": 11, "name": "<module>", "line": 2, "column": 1, "source": {{"path": {main}}}}}
            ], "totalFrames": 2}})
        else:
            reply(req, {{"stackFrames": [
                {{"id": 1, "name": "<module>", "line": 2, "column": 1, "source": {{"path": {main}}}}}
            ], "totalFrames": 1}})
    elif c == "stepIn":
        stepped[0] = True
        reply(req)
        stop("step")
    elif c == "disconnect":
        reply(req)
        break
    else:
        reply(req)
"#,
        main = serde_json::to_string(&main_py.display().to_string()).unwrap(),
        helper = serde_json::to_string(&helper_py.display().to_string()).unwrap(),
    );
    let dap_script = tmp.path().join("cross_file_dap.py");
    std::fs::write(&dap_script, script).unwrap();
    let session = crate::dap::session::DapSession::launch_with(
        "python3",
        &[dap_script.display().to_string()],
        tmp.path(),
        serde_json::json!({"type": "request", "command": "launch", "arguments": {}}),
        std::collections::BTreeMap::new(),
    )
    .expect("python3 spawns");

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&main_py).unwrap();
    app.debug.sessions.push("P", session);

    // 1. Initial stop on main2.py:2 reveals line 2 with stop arrow.
    crate::test_budget::await_spawned(std::time::Duration::from_secs(2), "initial stop", || {
        app.poll_dap();
        app.editor.stop_line.as_ref().map(|(_, l)| *l) == Some(2)
    });
    assert_eq!(app.editor.path.as_deref(), Some(main_py.as_path()));
    assert_eq!(app.editor.cursor_row, 1);

    // 2. Step Into util in helper.py opens helper.py in the preview slot,
    //    moves caret to line 2, and moves the stop arrow there.
    app.debug_step("stepIn");
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(2),
        "step into helper.py",
        || {
            app.poll_dap();
            app.editor.path.as_deref() == Some(helper_py.as_path())
                && app.editor.stop_line.as_ref().map(|(_, l)| *l) == Some(2)
        },
    );
    assert_eq!(app.editor.cursor_row, 1);
    assert!(app.editor.preview, "opened cross-file stop in preview slot");
    assert_eq!(
        app.editor.editors[0].stop_line, None,
        "previous tab's stop arrow must be cleared"
    );

    // 3. Manually switching tabs while paused must not yank back on later ticks.
    app.editor.select(0);
    assert_eq!(app.editor.path.as_deref(), Some(main_py.as_path()));
    app.poll_dap();
    assert_eq!(
        app.editor.path.as_deref(),
        Some(main_py.as_path()),
        "manual tab switch while paused must not be undone by poll_dap"
    );

    // 4. Clicking the caller frame (main2.py:2) and callee frame (helper.py:2)
    //    in CALL STACK reveals each frame's file without duplicating tabs.
    app.refresh_debug_panel();
    let helper_row = app
        .run_debug
        .debug_rows
        .iter()
        .position(|r| {
            matches!(
                r.kind,
                crate::widgets::run_debug::DebugRowKind::Frame { id: 10, .. }
            )
        })
        .expect("util frame row");
    let main_row = app
        .run_debug
        .debug_rows
        .iter()
        .position(|r| {
            matches!(
                r.kind,
                crate::widgets::run_debug::DebugRowKind::Frame { id: 11, .. }
            )
        })
        .expect("caller frame row");

    app.debug_panel_click(helper_row);
    assert_eq!(app.editor.path.as_deref(), Some(helper_py.as_path()));
    assert_eq!(app.editor.tab_count(), 2, "reuses existing helper.py tab");
    assert_eq!(app.editor.stop_line.as_ref().map(|(_, l)| *l), Some(2));
    // Seed a stale inline value on helper.py and verify switching frames to
    // main2.py clears it so previous-frame trailers never linger (#1031).
    app.editor.inline_values.insert(1, String::from("x = 42"));
    assert!(!app.editor.inline_values.is_empty());

    app.debug_panel_click(main_row);
    assert_eq!(app.editor.path.as_deref(), Some(main_py.as_path()));
    assert_eq!(app.editor.tab_count(), 2, "reuses existing main2.py tab");
    assert_eq!(app.editor.stop_line.as_ref().map(|(_, l)| *l), Some(2));
    let helper_tab = app
        .editor
        .editors
        .iter()
        .find(|e| e.path.as_deref() == Some(helper_py.as_path()))
        .expect("helper tab open");
    assert!(
        helper_tab.inline_values.is_empty(),
        "selecting a frame in another file must clear stale inline values on the previous file"
    );

    // 5. Revealing a line midway through a brand-new preview file centers it
    //    using the active group's viewport height rather than falling back to
    //    5 lines from the top (#1031).
    let long_py = tmp.path().join("long.py");
    let body: String = (1..=80).map(|i| format!("x_{i} = {i}\n")).collect();
    std::fs::write(&long_py, body).unwrap();
    app.editor.last_inner = ratatui::layout::Rect::new(0, 0, 80, 30);
    app.reveal_debug_location(&long_py, 50);
    assert_eq!(app.editor.path.as_deref(), Some(long_py.as_path()));
    assert_eq!(app.editor.cursor_row, 49);
    assert!(
        app.editor.scroll <= 36 && app.editor.scroll >= 32,
        "new preview tab should center line 50 in 30-row viewport (scroll ~34), got {}",
        app.editor.scroll
    );

    app.debug_stop();
}

/// The fixture only needs a small executable. macOS keeps true in /usr/bin.
fn lldb_fixture_executable() -> &'static str {
    if Path::new("/usr/bin/true").is_file() {
        "/usr/bin/true"
    } else {
        "/bin/true"
    }
}

/// #998: F5 on an lldb config for a Rust program never waits on `rustc` in
/// the key press: the launch parks while a job asks the program's folder
/// for its toolchain's LLDB formatters, and starts once the job answers. A
/// program outside any Cargo project starts at once, asking nothing.
#[test]
fn a_rust_lldb_launch_waits_for_its_formatters_off_the_ui_thread() {
    let (_tmp, mut app, tooling, release) = app_with_held_tooling(
        "main.rs",
        |root| crate::dap::install::Ready::Python(root.join("no-such-python")),
        None,
    );
    let root = app.active_workspace_root();
    std::fs::write(root.join("Cargo.toml"), "[package]\nname = \"app\"\n").unwrap();
    let program = root.join("target/debug/app");
    std::fs::create_dir_all(program.parent().unwrap()).unwrap();
    std::fs::copy(lldb_fixture_executable(), &program).unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let c_program = elsewhere.path().join("c_app");
    std::fs::copy(lldb_fixture_executable(), &c_program).unwrap();
    std::fs::create_dir_all(root.join(".vscode")).unwrap();
    std::fs::write(
        root.join(".vscode/launch.json"),
        serde_json::json!({ "configurations": [
            { "name": "Rs", "type": "lldb", "request": "launch",
              "program": "${workspaceFolder}/target/debug/app" },
            { "name": "C", "type": "lldb", "request": "launch",
              "program": c_program, "cwd": elsewhere.path() }
        ]})
        .to_string(),
    )
    .unwrap();
    launch_named_1424(&mut app, "Rs");
    if lldb_dap_path().is_none() {
        assert!(
            app.status.starts_with("lldb-dap not found"),
            "{}",
            app.status
        );
        return;
    }
    assert_eq!(app.status, "Loading the Rust formatters for the debugger…");
    assert!(
        app.debug.sessions.is_empty(),
        "nothing starts while it waits"
    );
    assert_eq!(app.parked_setup_launches(), 1);
    release.send(()).unwrap();
    settle_debug_setup(&mut app);
    assert_eq!(*tooling.rust_asked.lock().unwrap(), vec![root.clone()]);
    assert!(
        app.status.starts_with("Debugging Rs"),
        "it started once the formatters were known: {}",
        app.status
    );
    assert!(!app.debug.sessions.is_empty());
    assert!(
        app.debug.rust_formatters.is_none(),
        "the answer was for that launch alone"
    );
    app.debug_stop();

    launch_named_1424(&mut app, "C");
    assert!(app.status.starts_with("Debugging C"), "{}", app.status);
    assert_eq!(
        tooling.rust_asked.lock().unwrap().len(),
        1,
        "C asks nothing"
    );
    app.debug_stop();
}

/// #998 review: a Rust lldb launch with no `cwd` runs in the workspace
/// folder it was started from. Focusing a file in another folder while it
/// waits for its formatters moves neither the folder asked for them nor the
/// folder the adapter starts in, where relative paths in `initCommands`
/// resolve.
#[test]
fn a_rust_lldb_launch_keeps_its_folder_while_it_waits_for_formatters() {
    let (_tmp, mut app, tooling, release) = app_with_held_tooling(
        "main.rs",
        |root| crate::dap::install::Ready::Python(root.join("no-such-python")),
        None,
    );
    let root = app.active_workspace_root();
    std::fs::write(root.join("Cargo.toml"), "[package]\nname = \"app\"\n").unwrap();
    let program = root.join("target/debug/app");
    std::fs::create_dir_all(program.parent().unwrap()).unwrap();
    std::fs::copy(lldb_fixture_executable(), &program).unwrap();
    std::fs::create_dir_all(root.join(".vscode")).unwrap();
    std::fs::write(
        root.join(".vscode/launch.json"),
        serde_json::json!({ "configurations": [
            { "name": "Rs", "type": "lldb", "request": "launch",
              "program": "${workspaceFolder}/target/debug/app",
              "initCommands": ["platform shell touch adapter-dir.marker"] }
        ]})
        .to_string(),
    )
    .unwrap();
    let other_tmp = tempfile::tempdir().unwrap();
    let other = other_tmp.path().canonicalize().unwrap();
    std::fs::write(other.join("notes.txt"), "notes\n").unwrap();
    app.add_workspace_folder(other.clone());
    app.settle_workspace_load();

    launch_named_1424(&mut app, "Rs");
    if lldb_dap_path().is_none() {
        assert!(
            app.status.starts_with("lldb-dap not found"),
            "{}",
            app.status
        );
        return;
    }
    assert_eq!(app.parked_setup_launches(), 1);
    // The user focuses a file in the other folder while the launch waits.
    app.editor.open_pinned(&other.join("notes.txt")).unwrap();
    assert_eq!(
        app.active_workspace_root(),
        other,
        "staging: the active folder moved"
    );
    release.send(()).unwrap();
    settle_debug_setup(&mut app);
    assert!(
        app.status.starts_with("Debugging Rs"),
        "it started without waiting again: {}",
        app.status
    );
    assert_eq!(
        *tooling.rust_asked.lock().unwrap(),
        vec![root.clone()],
        "the formatters were asked of the folder the launch started in"
    );
    // The adapter runs in that folder too: the file its `initCommands`
    // name by a relative path lands there.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !root.join("adapter-dir.marker").exists() && !other.join("adapter-dir.marker").exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "lldb-dap never ran the initCommands"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        root.join("adapter-dir.marker").exists(),
        "the adapter started in the folder the launch started in"
    );
    assert!(!other.join("adapter-dir.marker").exists());
    app.debug_stop();
}

/// #997: F5 on a Rust file starts its build on a thread and returns, as a
/// C/C++ file's does (#1359), so a cold `cargo build` or a held Cargo lock
/// never freezes the editor; the program lands through the same
/// `poll_debug_build`. A loose file keeps the build quick (`rustc -g`).
#[test]
fn f5_on_a_rust_file_builds_it_off_the_ui_thread() {
    use crate::lsp::manager::is_on_path;
    if lldb_dap_path().is_none() || !is_on_path("rustc") {
        return;
    }
    let _guard = relay_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    std::fs::create_dir_all(&root).unwrap();
    let main = root.join("solo.rs");
    std::fs::write(&main, "fn main() { println!(\"hi\"); }\n").unwrap();
    with_relay_home(tmp.path(), || {
        let mut app = App::new(root.clone()).unwrap();
        app.editor.open_pinned(&main).unwrap();
        app.start_debug_session();
        assert_eq!(app.status, "Building solo.rs for debugging…");
        assert!(app.debug.build.is_some(), "F5 returns while it builds");
        assert!(
            app.debug.sessions.is_empty(),
            "nothing launches before the build lands"
        );
        let (source, built) = finished_debug_build(&mut app);
        assert_eq!(source, main);
        let built = built.unwrap_or_else(|f| panic!("{}\n{}", f.summary, f.output));
        assert_eq!(built.how, "rustc -g");
        assert!(built.binary.is_file(), "{}", built.binary.display());
        assert!(
            built.binary.starts_with(tmp.path().join(".cache")),
            "the program lands in croft's cache: {}",
            built.binary.display()
        );
    });
}

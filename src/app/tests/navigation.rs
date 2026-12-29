//! Getting around: go back and forward, breadcrumbs, the outline, symbols
//! and file links.

use super::*;

/// SGR mouse reporting carries only shift/meta/ctrl — there is no super bit
/// (crossterm `parse_cb`), so Cmd+click and Option+click are the same event and
/// Go to Definition cannot share ALT with VS Code's multi-cursor. ALT is the
/// caret modifier; CTRL is go-to, matching the terminal pane's file/URL click.
#[test]
fn alt_click_adds_a_caret_and_ctrl_click_goes_to_definition() {
    use crossterm::event::{MouseButton, MouseEventKind};
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("t.rs");
    std::fs::write(&f, "fn main() {}\nlet x = 1;\nlet y = 2;\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&f).unwrap();
    let backend = ratatui::backend::TestBackend::new(100, 30);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    term.draw(|frame| app.render(frame)).unwrap();

    // A body column clear of the gutter, on a different row from the caret.
    let col = app.editor.last_inner.x + 8;
    let row = app.editor.last_inner.y + 2;

    let mut alt = mouse(MouseEventKind::Down(MouseButton::Left), col, row);
    alt.modifiers = KeyModifiers::ALT;
    app.handle_mouse(alt);
    assert!(
        !app.editor.carets.is_empty(),
        "Alt+click must add a secondary caret, not go to definition"
    );

    // Ctrl+click is go-to-definition. With no language server attached the
    // jump cannot land, so what is pinned is that it does NOT add a caret.
    let before = app.editor.carets.len();
    let mut ctrl = mouse(MouseEventKind::Down(MouseButton::Left), col, row + 1);
    ctrl.modifiers = KeyModifiers::CONTROL;
    app.handle_mouse(ctrl);
    assert_eq!(
        app.editor.carets.len(),
        before,
        "Ctrl+click is Go to Definition and must never add a caret"
    );
}

/// #257 + #804: Ctrl+click in a rendered ANSI log scans escape-free visible
/// text to open `path:line` and select `path:start-end` line ranges, ignores
/// non-file lookalikes (`host.com:443`), and leaves plain clicks as selection drags.
#[test]
fn rendered_log_ctrl_click_opens_file_refs_and_line_ranges() {
    let tmp = tempfile::tempdir().unwrap();
    let first = tmp.path().join("first.rs");
    let second = tmp.path().join("second.rs");
    let range_file = tmp.path().join("t.py");
    std::fs::write(&first, "a\nb\nc\n").unwrap();
    std::fs::write(&second, "one\ntwo\nthree\nfour\nfive\nsix\nseven\n").unwrap();
    std::fs::write(&range_file, "l1\nl2\nl3\nline four\nl5\nl6\n").unwrap();

    // Zero-width SGR run longer than the path so visible column and raw byte
    // offset diverge for the second reference.
    let esc = "\x1b[1;3;4;38;2;255;0;0m".repeat(second.display().to_string().len() / 10 + 4);
    let log = tmp.path().join("build.log");
    std::fs::write(
        &log,
        format!(
            "{}:1 {esc}then {}:7 end\nconnecting to host.com:443\n\x1b[1mt.py:2-4\x1b[0m has the case\n",
            first.display(),
            second.display()
        ),
    )
    .unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&log).unwrap();
    assert!(
        app.editor.log.is_some(),
        "the log must open in the rendered view"
    );

    let backend = ratatui::backend::TestBackend::new(200, 30);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    term.draw(|frame| app.render(frame)).unwrap();
    let body = app.editor.log.as_ref().unwrap().last_body;

    let visible = |app: &App, line: usize| -> String {
        app.editor
            .log
            .as_ref()
            .unwrap()
            .visible_text(line)
            .expect("line is parsed")
            .to_string()
    };

    // #257: visible column lands inside an escape in raw bytes, proving escape-free mapping.
    let text = visible(&app, 0);
    let at = text.find("second.rs").expect("visible after stripping");
    let raw = std::fs::read_to_string(&log).unwrap();
    let raw_line = raw.lines().next().unwrap();
    assert!(
        crate::file_ref::file_ref_at(raw_line, at)
            .is_none_or(|fr| fr.path != second.display().to_string()),
        "raw-bytes scan at column {at} must not already find second.rs"
    );
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: body.x + u16::try_from(at).unwrap(),
        row: body.y,
        modifiers: KeyModifiers::CONTROL,
    });
    assert_eq!(app.editor.path.as_deref(), Some(second.as_path()));
    assert_eq!(app.editor.cursor_row, 6, "`:7` is 0-based row 6");

    // #804: `t.py:2-4` opens and selects lines 2 through 4 whole.
    app.editor.open(&log).unwrap();
    term.draw(|frame| app.render(frame)).unwrap();
    let body = app.editor.log.as_ref().unwrap().last_body;
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: body.x + 6,
        row: body.y + 2,
        modifiers: KeyModifiers::CONTROL,
    });
    assert_eq!(app.editor.path.as_deref(), Some(range_file.as_path()));
    let sel = app.editor.selection.expect("the range is selected");
    assert_eq!(sel.normalised(), ((1, 0), (3, 9)), "lines 2 to 4, whole");
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (1, 0));
    assert!(app.status.ends_with(":2-4"), "{}", app.status);

    // Non-file lookalike (`host.com:443`) must not navigate and falls through to drag.
    app.editor.open(&log).unwrap();
    term.draw(|frame| app.render(frame)).unwrap();
    let body = app.editor.log.as_ref().unwrap().last_body;
    let host_line = visible(&app, 1);
    let hat = host_line.find("host.com").expect("lookalike on line 1");
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: body.x + u16::try_from(hat).unwrap(),
        row: body.y + 1,
        modifiers: KeyModifiers::CONTROL,
    });
    assert_eq!(app.editor.path.as_deref(), Some(log.as_path()));
    assert!(app.editor.log.as_ref().is_some_and(|l| l.dragging));

    // Plain click without Ctrl stays in the log and starts a selection drag.
    app.editor.open(&log).unwrap();
    term.draw(|frame| app.render(frame)).unwrap();
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: body.x + u16::try_from(at).unwrap(),
        row: body.y,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(app.editor.path.as_deref(), Some(log.as_path()));
    assert!(app.editor.log.as_ref().is_some_and(|l| l.dragging));
}

#[test]
fn a_prefix_click_defers_to_the_builtin_for_a_file_reference_too() {
    // The built-in Ctrl+click tries `terminal_url_click` OR
    // `terminal_file_click`. A swallow guard that consults only the URL half
    // still eats the file jump -- the same defect one branch over, which is
    // exactly the shape that produced this PR's major 2. Both arms or neither.
    use crossterm::event::{MouseButton, MouseEventKind};
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("target_file.rs"), "fn main() {}\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.keymap = crate::keymap::Keymap::from_json(
        r#"[{"key": "ctrl+double_click", "command": "toggle_word_wrap", "when": "terminal"}]"#,
    );
    let backend = ratatui::backend::TestBackend::new(120, 40);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    term.draw(|f| app.render(f)).unwrap();

    let area = app.terminals[0].last_area;
    assert!(
        area.width > 12 && area.height > 2,
        "terminal must be laid out"
    );
    app.terminals[0].feed_bytes_for_test(b"a prompt got here first\r\ntarget_file.rs:1:1\r\n");
    term.draw(|f| app.render(f)).unwrap();

    let (col, row) = cell_carrying(&app.terminals[0], "target_file.rs:1:1")
        .expect("the pane must carry THIS test's file reference");
    let has_ref = app.terminals[0]
        .line_text_at(col, row)
        .is_some_and(|(t, c)| crate::file_ref::file_ref_at(&t, c).is_some());
    assert!(
        has_ref,
        "the cell must carry a file reference, or this test cannot distinguish \
         the file arm from the URL arm"
    );

    let mut ctrl = mouse(MouseEventKind::Down(MouseButton::Left), col, row);
    ctrl.modifiers = KeyModifiers::CONTROL;
    app.handle_mouse(ctrl);

    assert!(
        app.editor
            .path
            .as_deref()
            .is_some_and(|p| p.ends_with("target_file.rs")),
        "the prefix click must fall through to the built-in file jump, but the \
         editor holds {:?}",
        app.editor.path.as_deref()
    );
}

/// #991: Ctrl+click in a terminal opens bare file paths (`Makefile`,
/// `shop/cart.py`), pytest node IDs (`tests/test_pricing.py::test_total` at
/// the test's line), and non-ASCII `path:line` references (`shop/données.py:2`).
#[test]
fn terminal_ctrl_click_opens_bare_paths_pytest_nodes_and_unicode_refs() {
    use crossterm::event::{MouseButton, MouseEventKind};
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::create_dir_all(root.join("shop")).unwrap();
    std::fs::create_dir_all(root.join("tests")).unwrap();
    std::fs::write(root.join("Makefile"), "all:\n\techo hi\n").unwrap();
    std::fs::write(root.join("shop/données.py"), "x = 1\ny = 2\n").unwrap();
    std::fs::write(
        root.join("tests/test_pricing.py"),
        "def helper():\n    pass\n\ndef test_total():\n    assert True\n",
    )
    .unwrap();
    std::fs::write(
        root.join("tests/test_cart.py"),
        "class TestFirst:\n    def test_total(self):\n        pass\n\n\
         class TestSecond:\n    def test_total(self):\n        pass\n",
    )
    .unwrap();

    let mut app = App::new(root.to_path_buf()).unwrap();
    app.show_terminal = true;
    app.focus_pane(Pane::Terminal);
    let backend = ratatui::backend::TestBackend::new(120, 30);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    app.terminals[0].feed_bytes_for_test(
        " M Makefile\r\nFAILED tests/test_pricing.py::test_total\r\nsee shop/données.py:2\r\n\
         FAILED tests/test_cart.py::TestSecond::test_total[price::usd]\r\n"
            .as_bytes(),
    );
    term.draw(|f| app.render(f)).unwrap();

    let click = |app: &mut App, needle: &str| {
        let (col, row) = cell_carrying(&app.terminals[0], needle)
            .unwrap_or_else(|| panic!("pane must carry {needle:?}"));
        let mut ev = mouse(MouseEventKind::Down(MouseButton::Left), col, row);
        ev.modifiers = KeyModifiers::CONTROL;
        app.handle_mouse(ev);
    };

    click(&mut app, "Makefile");
    assert!(
        app.editor
            .path
            .as_deref()
            .is_some_and(|p| p.ends_with("Makefile")),
        "bare Makefile opens: {:?}",
        app.editor.path
    );

    click(&mut app, "tests/test_pricing.py::test_total");
    assert!(
        app.editor
            .path
            .as_deref()
            .is_some_and(|p| p.ends_with("test_pricing.py")),
        "pytest node opens file: {:?}",
        app.editor.path
    );
    assert_eq!(
        app.editor.cursor_row, 3,
        "jumps to `def test_total():` (line 4)"
    );

    click(&mut app, "shop/données.py:2");
    assert!(
        app.editor
            .path
            .as_deref()
            .is_some_and(|p| p.ends_with("données.py")),
        "unicode path:line opens file: {:?}",
        app.editor.path
    );
    assert_eq!(app.editor.cursor_row, 1, "jumps to line 2 (0-based 1)");

    // The class picks which `test_total`, and the `::` inside the
    // parameter ID is not taken for the test's name.
    click(&mut app, "test_cart.py::TestSecond");
    assert!(
        app.editor
            .path
            .as_deref()
            .is_some_and(|p| p.ends_with("test_cart.py")),
        "pytest node opens file: {:?}",
        app.editor.path
    );
    assert_eq!(
        app.editor.cursor_row, 5,
        "TestSecond's `def test_total` (line 6), not TestFirst's"
    );
}

#[test]
fn cmd_click_on_a_file_line_reference_in_the_terminal_opens_the_file_there() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join("src")).unwrap();
    std::fs::write(tmp.path().join("src/probe.rs"), "one\ntwo\nthree\nfour\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    // Render once so `terminal.last_inner` / `last_area` are populated and
    // mouse coordinates map to grid cells like on a live click.
    let backend = ratatui::backend::TestBackend::new(120, 40);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    app.terminal_mut().focused = true;
    term.draw(|f| app.render(f)).unwrap();

    let reference = "src/probe.rs:3:2";
    app.terminal_mut()
        .write_input(format!("printf 'ref {reference}\\n'\r").as_bytes());
    let is_output_line = |l: &str| l.trim_start().starts_with("ref src/probe.rs");
    let started = std::time::Instant::now();
    while started.elapsed() < std::time::Duration::from_secs(30) {
        if app.terminal().visible_text().lines().any(is_output_line) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    term.draw(|f| app.render(f)).unwrap();
    let snapshot = app.terminal().visible_text();
    let row_idx = snapshot
        .lines()
        .position(is_output_line)
        .unwrap_or_else(|| panic!("shell must print the reference; got:\n{snapshot}"));
    let line = snapshot.lines().nth(row_idx).unwrap();
    let col = line.find("probe.rs").unwrap() + 2;

    let inner = app.terminal().last_inner;
    app.handle_mouse(crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
        column: inner.x + col as u16,
        row: inner.y + row_idx as u16,
        modifiers: KeyModifiers::SUPER,
    });

    // Canonicalize both sides: on macOS the pane cwd resolves through the
    // /var -> /private/var symlink while tempdir reports the alias.
    let opened = app
        .editor
        .path
        .as_deref()
        .map(|p| p.canonicalize().unwrap_or_else(|_| p.to_path_buf()));
    assert_eq!(
        opened,
        Some(
            tmp.path()
                .join("src/probe.rs")
                .canonicalize()
                .expect("probe file exists")
        ),
        "Cmd+click on path:line:col must open the file (status: {})",
        app.status
    );
    assert_eq!(app.editor.cursor_row, 2, "line 3 is 0-based row 2");
    assert_eq!(app.editor.cursor_col, 1, "col 2 is 0-based col 1");
    assert!(
        matches!(app.focus, Pane::Editor),
        "the jump must focus the editor"
    );
}

/// #317, the reported gesture end to end: a ctrl+click that matches no link
/// falls past the URL and file arms into the built-in selection path. That
/// path used to arm the double-click tracker regardless of modifiers, so the
/// user's NEXT ordinary click at the same cell classified as a double and
/// word-selected text they never double-clicked.
///
/// The probe word is deliberately link-free and path-free, so the ctrl+click
/// genuinely reaches the fall-through arm rather than being consumed above it
/// - a click that IS consumed would make this test pass without the fix.
#[test]
fn a_ctrl_click_that_opens_nothing_does_not_arm_the_terminal_double_click() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let backend = ratatui::backend::TestBackend::new(140, 50);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    app.focus_pane(Pane::Terminal);
    let probe = format!("croftmodclick{}", std::process::id());
    await_terminal_probe(&mut app, &probe);
    term.draw(|f| app.render(f)).unwrap();
    let snap = app.terminal().visible_text();
    let row_idx = snap
        .lines()
        .position(|l| l.contains(&probe))
        .expect("probe must render");
    let line = snap.lines().nth(row_idx).unwrap();
    let mid_col = line.find(&probe).unwrap() + probe.len() / 2;
    let inner = app.terminal().last_inner;
    let screen_y = inner.y + row_idx as u16;
    let screen_x = inner.x + mid_col as u16;

    let click = |app: &mut App, modifiers| {
        app.handle_mouse(crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: screen_x,
            row: screen_y,
            modifiers,
        });
    };

    // Unmatched ctrl+click followed by a plain click must not word-select.
    click(&mut app, KeyModifiers::CONTROL);
    click(&mut app, KeyModifiers::NONE);

    let sel = app.terminal().selection_text();
    assert!(
        !sel.contains(&probe),
        "a plain click after an unmatched ctrl+click must not word-select; got {sel:?}"
    );

    // Two plain clicks still word-select at the same cell.
    click(&mut app, KeyModifiers::NONE);
    let sel = app.terminal().selection_text();
    assert!(
        sel.contains(&probe) || probe.contains(&sel),
        "two ordinary clicks must still word-select; got {sel:?}"
    );
}

/// Go Back, as Ctrl+- types it.
fn press_go_back(app: &mut App) {
    app.handle_key(key(KeyCode::Char('-'), KeyModifiers::CONTROL))
        .unwrap();
}

/// #210: Go Back / Go Forward chords (`Ctrl+-`, `Ctrl+Shift+-`, legacy
/// `Ctrl+_`), definition-jump position restoration, empty-history no-op, and
/// Go to Last Edit Location (`Cmd+K Cmd+Q`).
#[test]
fn nav_back_forward_chords_definition_jump_and_last_edit() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.rs");
    let b = tmp.path().join("b.rs");
    std::fs::write(&a, "fn main() {}\nlet x = helper();\nfn a3() {}\n").unwrap();
    std::fs::write(
        &b,
        "fn b() {}\nfn b2() {}\nfn b3() {}\nfn b4() {}\nfn b5() {}\nfn b6() {}\n",
    )
    .unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&a).unwrap();
    app.focus_pane(Pane::Editor);

    // Empty history is a no-op.
    app.editor.cursor_row = 0;
    app.nav_back();
    assert_eq!(app.editor.path.as_deref(), Some(a.as_path()));

    // Definition jump records origin (row, col); Ctrl+- goes back, Ctrl+Shift+- goes forward.
    app.editor.cursor_row = 1;
    app.editor.cursor_col = 8;
    app.go_to_definition(b.clone(), 5, 3);
    assert_eq!(app.editor.path.as_deref(), Some(b.as_path()));
    assert_eq!(app.editor.cursor_row, 5);

    press_go_back(&mut app);
    assert_eq!(app.editor.path.as_deref(), Some(a.as_path()));
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (1, 8));

    app.handle_key(key(
        KeyCode::Char('-'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ))
    .unwrap();
    assert_eq!(app.editor.path.as_deref(), Some(b.as_path()));
    assert_eq!(app.editor.cursor_row, 5, "forward restores position");

    // Legacy Ctrl+_ (0x1F without Shift) stays Go Back, never forward.
    app.handle_key(key(KeyCode::Char('_'), KeyModifiers::CONTROL))
        .unwrap();
    assert_eq!(
        app.editor.path.as_deref(),
        Some(a.as_path()),
        "bare Ctrl+_ (legacy Ctrl+-) must still go back"
    );

    // #210: Cmd+K Cmd+Q returns to the last edited file and row.
    app.editor.cursor_row = 2;
    app.editor.cursor_col = 0;
    app.handle_key(key(KeyCode::Char('x'), KeyModifiers::NONE))
        .unwrap();
    app.editor.open_pinned(&b).unwrap();
    assert_eq!(app.editor.path.as_deref(), Some(b.as_path()));

    app.handle_key(key(KeyCode::Char('k'), KeyModifiers::SUPER))
        .unwrap();
    app.handle_key(key(KeyCode::Char('q'), KeyModifiers::SUPER))
        .unwrap();
    assert_eq!(app.editor.path.as_deref(), Some(a.as_path()));
    assert_eq!(app.editor.cursor_row, 2);
}

/// #1561: Go Forward after Go Back keeps both files open, and a failed Go Back
/// to an unopenable target leaves the current preview tab a preview.
#[test]
fn nav_back_forward_preview_tab_preservation_and_unopenable_target() {
    let (_tmp, mut app, mc, main, mh) = preview_nav_fixture();
    app.editor.open_preview(&main).unwrap();
    app.go_to_definition(mh.clone(), 1, 4);
    app.nav_back();
    app.nav_forward();
    assert_eq!(app.editor.path.as_deref(), Some(mh.as_path()));
    assert_eq!(open_tab_paths(&app), [mc, main, mh]);

    // Failed Go Back to a directory leaves the preview tab as a preview.
    let (tmp, mut app, _mc, main, _mh) = preview_nav_fixture();
    let doomed = tmp.path().join("doomed");
    std::fs::create_dir(&doomed).unwrap();
    app.nav.record(NavLoc {
        path: doomed,
        row: 0,
        col: 0,
    });
    app.editor.open_preview(&main).unwrap();
    app.nav_back();
    assert_eq!(app.editor.path.as_deref(), Some(main.as_path()));
    assert!(app.editor.is_preview(app.editor.active_index()));
}

/// #1635: navigation history records opens from Quick Open, Search, Explorer,
/// and Go to Line in order (with Forward returning), while plain in-file
/// cursor movement records nothing.
#[test]
fn nav_history_records_file_opens_and_go_to_line_not_cursor_motion() {
    let at = |app: &App| (app.editor.path.clone(), app.editor.cursor_row);

    // In-file key motions record no Go Back location.
    let (_tmp, mut app, a, b) = nav_switch_fixture();
    for code in [
        KeyCode::PageDown,
        KeyCode::PageDown,
        KeyCode::Down,
        KeyCode::Up,
    ] {
        app.handle_key(key(code, KeyModifiers::NONE)).unwrap();
    }
    app.handle_key(key(KeyCode::End, KeyModifiers::CONTROL))
        .unwrap();
    press_go_back(&mut app);
    assert_eq!(app.status, "No previous location");
    assert_eq!(app.editor.path.as_deref(), Some(a.as_path()));

    // Go to Line, then Quick Open, then Back twice walks both in order; Forward returns.
    app.editor.cursor_row = 39;
    quick_open_typing(&mut app, ":80");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.cursor_row, 79, "{}", app.status);
    quick_open_typing(&mut app, "b.txt");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.path.as_deref(), Some(b.as_path()));
    press_go_back(&mut app);
    assert_eq!(at(&app), (Some(a.clone()), 79));
    press_go_back(&mut app);
    assert_eq!(at(&app), (Some(a), 39));
    app.run_command(crate::widgets::command_palette::Command::NavigateForward);
    app.run_command(crate::widgets::command_palette::Command::NavigateForward);
    assert_eq!(
        app.editor.path.as_deref(),
        Some(b.as_path()),
        "{}",
        app.status
    );

    // Search result open records prior location.
    let (_tmp, mut app, a, b) = nav_switch_fixture();
    app.set_sidebar_view(SidebarView::Search);
    app.search.query = String::from("needle");
    app.search.run_query();
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.path.as_deref(), Some(b.as_path()));
    press_go_back(&mut app);
    assert_eq!(at(&app), (Some(a), 39), "{}", app.status);

    // Explorer Enter open records prior location.
    let (_tmp, mut app, a, b) = nav_switch_fixture();
    app.set_sidebar_view(SidebarView::Explorer);
    app.focus_pane(Pane::Tree);
    app.tree.selected = app
        .tree
        .nodes
        .iter()
        .position(|n| n.path == b)
        .expect("b.txt is listed");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.path.as_deref(), Some(b.as_path()));
    press_go_back(&mut app);
    assert_eq!(at(&app), (Some(a), 39), "{}", app.status);
}

// --- Workspace symbol search (# in Quick Open) ------------------------------

fn ws_item(
    name: &str,
    path: &std::path::Path,
    line: u32,
) -> crate::lsp::manager::WorkspaceSymbolItem {
    crate::lsp::manager::WorkspaceSymbolItem {
        name: name.to_string(),
        kind: crate::lsp::manager::OutlineKind::Function,
        path: path.to_path_buf(),
        line,
        character: 0,
        container: None,
    }
}

/// Workspace symbol picker: keystroke debounce, dropping replies for superseded
/// or stale request IDs, clearing unsupported notices on empty query, and Enter
/// opening the selected symbol at its line.
#[test]
fn workspace_symbols_debounce_stale_drops_and_enter_jump() {
    let tmp = tempfile::tempdir().unwrap();
    let other = tmp.path().join("b.rs");
    std::fs::write(&other, "line0\nline1\nfn target() {}\n").unwrap();
    let mut app = app_with_open_file(tmp.path(), "a.rs", "fn main() {}");
    let a_file = tmp.path().join("a.rs");

    // Debounce: typing does not dispatch synchronously; settles after window.
    app.open_workspace_symbols("");
    if let Some(p) = app.workspace_symbols.as_mut() {
        p.query.push('a');
    }
    app.workspace_symbols_requery();
    assert!(
        app.ws_symbols_request_id.is_none(),
        "a keystroke must not dispatch workspace/symbol synchronously"
    );
    std::thread::sleep(std::time::Duration::from_millis(250));
    app.workspace_symbols_dispatch_due();
    let id = app
        .ws_symbols_request_id
        .expect("the settled query dispatched");

    // Editing the query supersedes the in-flight request so its reply is dropped.
    if let Some(p) = app.workspace_symbols.as_mut() {
        p.query.push('b');
    }
    app.workspace_symbols_requery();
    assert!(
        !app.apply_workspace_symbols(id, Vec::new(), false),
        "reply for superseded query must be dropped"
    );

    // Clearing the query clears a stale unsupported notice.
    if let Some(p) = app.workspace_symbols.as_mut() {
        p.unsupported = true;
        p.query.clear();
    }
    app.workspace_symbols_requery();
    assert!(!app.workspace_symbols.as_ref().unwrap().unsupported);

    // Stale request ID is dropped while matching ID populates results.
    app.close_workspace_symbols();
    app.open_workspace_symbols("ma");
    app.ws_symbols_request_id = Some(7);
    assert!(!app.apply_workspace_symbols(3, vec![ws_item("old", &a_file, 0)], false));
    assert!(app.workspace_symbols.as_ref().unwrap().results.is_empty());
    assert!(app.apply_workspace_symbols(7, vec![ws_item("main", &a_file, 0)], false));
    assert_eq!(app.workspace_symbols.as_ref().unwrap().results.len(), 1);

    // Enter closes the picker and opens the selected symbol's file at its line.
    app.close_workspace_symbols();
    app.open_workspace_symbols("target");
    app.ws_symbols_request_id = Some(1);
    assert!(app.apply_workspace_symbols(1, vec![ws_item("target", &other, 2)], false));
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(app.workspace_symbols.is_none(), "Enter closes the picker");
    assert_eq!(app.editor.path.as_deref(), Some(other.as_path()));
    assert_eq!(app.editor.cursor_row, 2);
}

/// Ctrl+Shift+H on a tiny host window: the popup clamps inverted
/// (min > max) below 40 columns or 10 rows and `Ord::clamp` panics,
/// taking the raw-mode TUI down.
#[test]
fn the_history_popup_survives_a_tiny_frame() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.focus_pane(Pane::Terminal);
    app.open_command_history();
    let backend = ratatui::backend::TestBackend::new(30, 8);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    term.draw(|f| app.render(f)).unwrap();
}

/// A top-level [`sym`].
fn outline_sym(
    name: &str,
    kind: crate::lsp::manager::OutlineKind,
    start: u32,
    end: u32,
) -> crate::lsp::manager::OutlineSymbol {
    sym(name, kind, 0, start, end)
}

/// Outline settlement (plain text empty-loaded, tree-sitter immediate, small
/// Python synchronous), Cmd+Shift+O Go to Symbol, and reply guards (active file,
/// exact request seq rather than larger seq, stale edit seq preserving tree-sitter).
#[test]
fn outline_sync_settlement_tree_sitter_and_staleness_guards() {
    use crate::lsp::manager::{OutlineKind, OutlineSymbol};
    let tmp = tempfile::tempdir().unwrap();

    // Non-served plain text settles to loaded + empty instead of "Loading".
    let mut txt_app = app_with_open_file(tmp.path(), "notes.txt", "hello\nworld\n");
    let notes_path = txt_app.editor.path.clone().unwrap();
    txt_app.sync_outline();
    assert_eq!(txt_app.outline.path.as_ref(), Some(&notes_path));
    assert!(txt_app.outline.is_empty());
    assert!(txt_app.outline.loaded());

    // Source file populates immediately from tree-sitter without an LSP, and Cmd+Shift+O works.
    let mut rs_app = app_with_open_file(
        tmp.path(),
        "demo.rs",
        "struct S;\n\nfn alpha() {}\n\nfn beta() {}\n",
    );
    rs_app.sync_outline();
    assert!(rs_app.outline.loaded() && !rs_app.outline.is_empty());
    rs_app.focus_pane(Pane::Editor);
    rs_app
        .handle_key(key(
            KeyCode::Char('O'),
            KeyModifiers::SUPER | KeyModifiers::SHIFT,
        ))
        .unwrap();
    assert!(
        rs_app.go_to_symbol.is_some(),
        "Cmd+Shift+O opens Go to Symbol"
    );

    // Small source file lands synchronously in the same tick without spawning a worker.
    let mut small_app = app_with_open_file(tmp.path(), "small.py", &python_module(50));
    note_edit_for_outline(&mut small_app);
    small_app.sync_outline();
    assert_eq!(small_app.outline.symbols().len(), 50);
    assert!(small_app.outline_parse.is_none());

    // Outline replies apply only for the active file.
    let mut app = app_with_open_file(tmp.path(), "a.rs", "fn a() {}\n");
    let active = app.editor.path.clone().unwrap();
    let syms = vec![outline_sym("a", OutlineKind::Function, 0, 0)];
    let other = tmp.path().join("b.rs");
    assert!(!app.apply_outline_symbols(other, 0, syms.clone()));
    assert!(app.outline.path.is_none());
    assert!(app.apply_outline_symbols(active.clone(), 0, syms));
    assert_eq!(app.outline.path.as_ref(), Some(&active));
    assert!(!app.outline.is_empty());

    // Replies match exact outstanding request seq, not the larger seq from a prior group.
    let mut seq_app = app_with_open_file(tmp.path(), "seq.rs", "fn a() {}\n");
    let seq_active = seq_app.editor.path.clone().unwrap();
    seq_app.outline_synced = Some((seq_active.clone(), OutlineSeq::Server(1)));
    let stale_group = vec![outline_sym(
        "from_the_old_group",
        OutlineKind::Function,
        0,
        0,
    )];
    assert!(!seq_app.apply_outline_symbols(seq_active.clone(), 40, stale_group));
    assert!(seq_app.outline.is_empty());
    let fresh_group = vec![outline_sym("outstanding", OutlineKind::Function, 0, 0)];
    assert!(seq_app.apply_outline_symbols(seq_active, 1, fresh_group));
    assert!(!seq_app.outline.is_empty());

    // Older documentSymbol edit seq must not clobber fresher tree-sitter ranges.
    let hello = tmp.path().join("hello.rs");
    std::fs::write(
        &hello,
        "fn hello_there() {\n    let a = 1;\n    let b = 2;\n}\n",
    )
    .unwrap();
    let mut stale_app = App::new(tmp.path().to_path_buf()).unwrap();
    stale_app.open_file_at_launch(&hello);
    stale_app.lsp.last_seen.insert(hello.clone(), 7);
    stale_app.sync_outline();
    assert!(
        stale_app
            .outline
            .symbols()
            .iter()
            .any(|s| s.name == "hello_there")
    );
    let stale_symbol = OutlineSymbol {
        name: String::from("hello_there"),
        detail: None,
        kind: OutlineKind::Function,
        depth: 0,
        line: 0,
        character: 3,
        range_start_line: 0,
        range_end_line: 0,
        range_start_character: 0,
        range_end_character: u32::MAX,
    };
    assert!(!stale_app.apply_outline_symbols(hello.clone(), 3, vec![stale_symbol.clone()]));
    assert!(
        stale_app
            .outline
            .symbols()
            .iter()
            .any(|s| s.name == "hello_there" && s.range_end_line >= 3),
        "fresh tree-sitter ranges must survive stale reply"
    );
    assert!(stale_app.apply_outline_symbols(hello, 7, vec![stale_symbol]));
}

/// Tick `sync_outline` until the outline holds a symbol named `name`.
fn sync_outline_until_symbol(app: &mut App, name: &str) {
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(60),
        "the off-thread outline parse",
        || {
            app.sync_outline();
            app.outline.symbols().iter().any(|s| s.name == name)
        },
    );
}

#[test]
fn typing_in_a_large_file_does_not_reparse_its_outline_on_the_ui_thread() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "big.py", &python_module(60_000));
    note_edit_for_outline(&mut app);
    sync_outline_until_symbol(&mut app, "f59999");
    app.editor.cursor_row = app.editor.lines.len() - 1;
    app.editor.cursor_col = 0;
    for c in "def added(): pass".chars() {
        app.editor.insert_char(c);
    }
    note_edit_for_outline(&mut app);
    // What an inline re-parse would cost, measured here and now, so the
    // check below holds on a busy machine (#2672).
    let path = app.editor.path.clone().unwrap();
    let started = std::time::Instant::now();
    let parsed = crate::outline_syntax::symbols_for_lines(&path, &app.editor.lines);
    let parse = started.elapsed();
    assert!(
        parsed.iter().any(|s| s.name == "added"),
        "the reference parse sees the edit"
    );
    let started = std::time::Instant::now();
    app.sync_outline();
    let took = started.elapsed();
    assert!(
        took * 2 < parse,
        "a keystroke's outline sync took {took:?}, against {parse:?} for one parse: \
         the parse ran on the UI thread"
    );
    assert!(
        app.outline.symbols().iter().any(|s| s.name == "f59999"),
        "the previous outline stays until the new one lands"
    );
    sync_outline_until_symbol(&mut app, "added");
}

#[test]
fn a_burst_of_typing_in_a_large_file_ends_on_the_outline_of_its_last_key() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "big.py", &python_module(20_000));
    note_edit_for_outline(&mut app);
    sync_outline_until_symbol(&mut app, "f19999");
    app.editor.cursor_row = app.editor.lines.len() - 1;
    for c in "def burst(): pass".chars() {
        app.editor.insert_char(c);
        note_edit_for_outline(&mut app);
        app.sync_outline();
    }
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(60),
        "the parse of the last keystroke",
        || {
            app.sync_outline();
            app.outline_parse.is_none() && app.outline_parsed_for == app.outline_synced
        },
    );
    assert!(app.outline.symbols().iter().any(|s| s.name == "burst"));
    app.sync_outline();
    assert!(
        app.outline_parse.is_none(),
        "with no new edit, no new parse"
    );
}

/// Explorer OUTLINE mouse interactions: clicking the header toggles collapse,
/// clicking a symbol row jumps the caret, and dragging the overflowing
/// scrollbar is not hijacked by the sidebar splitter.
#[test]
fn outline_header_row_click_and_scrollbar_drag() {
    use crate::lsp::manager::{OutlineKind, OutlineSymbol};
    use crossterm::event::{MouseButton, MouseEventKind};
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "a.rs", "fn a() {}\nfn b() {}\nfn c() {}\n");
    app.explorer_views = Default::default();
    let active = app.editor.path.clone().unwrap();
    app.apply_outline_symbols(
        active.clone(),
        0,
        vec![
            outline_sym("a", OutlineKind::Function, 0, 0),
            outline_sym("b", OutlineKind::Function, 1, 1),
            outline_sym("c", OutlineKind::Function, 2, 2),
        ],
    );
    assert!(app.outline.collapsed, "starts collapsed");

    // Clicking the header expands the OUTLINE section.
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 50)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let hdr = app.outline.last_area;
    assert!(hdr.height > 0, "outline must have rendered");
    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        hdr.x + 2,
        hdr.y,
    ));
    assert!(!app.outline.collapsed, "clicking header expands section");

    // Clicking the second symbol row ("b", line 1) jumps the editor caret there.
    app.editor.cursor_row = 0;
    term.draw(|f| app.render(f)).unwrap();
    let area = app.outline.last_area;
    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        area.x + 2,
        area.y + 2,
    ));
    assert_eq!(app.editor.cursor_row, 1);

    // Overflowing outline draws a scrollbar whose drag is not hijacked by sidebar splitter.
    let syms: Vec<_> = (0..200u32)
        .map(|i| OutlineSymbol {
            name: format!("f{i}"),
            detail: None,
            kind: OutlineKind::Function,
            depth: 0,
            line: i,
            character: 0,
            range_start_line: i,
            range_end_line: i,
            range_start_character: 0,
            range_end_character: u32::MAX,
        })
        .collect();
    app.outline.set_symbols(active, syms);
    let mut small_term =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    small_term.draw(|frame| app.render(frame)).unwrap();
    let bar = app.outline.last_scrollbar;
    assert!(bar.width > 0 && bar.height > 0, "scrollbar must render");
    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        bar.x,
        bar.y + bar.height - 1,
    ));
    assert!(!matches!(app.gesture, Some(Gesture::Splitter(_))));
    assert_eq!(app.gesture, Some(Gesture::Scrollbar(Bar::Outline)));
}

/// Secondary Outline bar: independent scroll offsets from Explorer's Outline,
/// clicking a row jumps when primary sidebar is hidden, and clicking its header
/// or blank trailing rows moves nothing and does not fold it.
#[test]
fn secondary_outline_click_scroll_isolation_and_header_noop() {
    use crossterm::event::MouseEventKind;

    // Wheeling either Outline host leaves the other's scroll offset untouched.
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _) = secondary_outline_app(&tmp, 60);
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(160, 45)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let (left, right) = outline_hosts(&app);
    assert!(find_painted(&term, "sym_000", left.clone()).is_some());
    let (x, y) = find_painted(&term, "sym_005", right.clone()).expect("secondary rows");
    wheel(&mut app, MouseEventKind::ScrollDown, x, y);
    term.draw(|f| app.render(f)).unwrap();
    assert!(find_painted(&term, "sym_000", right.clone()).is_none());
    assert!(find_painted(&term, "sym_000", left.clone()).is_some());

    let (x, y) = find_painted(&term, "sym_002", left.clone()).expect("explorer rows");
    wheel(&mut app, MouseEventKind::ScrollDown, x, y);
    wheel(&mut app, MouseEventKind::ScrollDown, x, y);
    term.draw(|f| app.render(f)).unwrap();
    assert!(find_painted(&term, "sym_000", left).is_none());
    assert!(find_painted(&term, "sym_003", right).is_some());

    // Clicking a secondary Outline row jumps even with primary sidebar hidden.
    let tmp2 = tempfile::tempdir().unwrap();
    let (mut app, _) = secondary_outline_app(&tmp2, 30);
    app.toggle_side_bar();
    app.outline.collapsed = true;
    app.editor.cursor_row = 58;
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(160, 45)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let (_, right) = outline_hosts(&app);
    let (x, y) = find_painted(&term, "sym_010", right).expect("sym_010 in secondary bar");
    left_click(&mut app, x + 2, y);
    assert_eq!(app.editor.cursor_row, 20);

    // Clicking secondary header or blank rows below symbols moves nothing and stays open.
    let tmp3 = tempfile::tempdir().unwrap();
    let (mut app, _) = secondary_outline_app(&tmp3, 3);
    app.toggle_side_bar();
    app.outline.collapsed = true;
    app.editor.cursor_row = 3;
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(160, 45)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let (_, right) = outline_hosts(&app);
    let (x, y) = find_painted(&term, "OUTLINE", right.clone()).expect("secondary header");
    left_click(&mut app, x + 1, y);
    let (sx, sy) = find_painted(&term, "sym_002", right.clone()).unwrap();
    left_click(&mut app, sx, sy + 10);
    assert_eq!(app.editor.cursor_row, 3, "neither click moved the caret");
    term.draw(|f| app.render(f)).unwrap();
    assert!(
        find_painted(&term, "sym_000", right).is_some(),
        "header click must not fold secondary Outline away"
    );
}

/// Wait for the OUTLINE to show the scrubbed commit's own symbols (#371),
/// which the builder parses on its own thread with the finished view.
fn settle_scrub_outline(app: &mut App) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        app.drain_scrub_views();
        app.sync_outline();
        let commit = app
            .scrub
            .scrubber
            .as_ref()
            .and_then(|s| s.commit())
            .map(|c| c.hash.clone());
        if commit.is_some() && app.scrub.outline_key.as_ref().map(|(_, c)| c.clone()) == commit {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the scrubbed commit's outline was never built"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[test]
fn the_outline_and_breadcrumbs_follow_the_scrubbed_commit() {
    // #371: while scrubbing, the Outline lists the file as it was at the
    // commit on screen, the breadcrumbs follow the historical caret, a
    // symbol jump lands in the history, and leaving brings the live
    // outline back.
    let tmp = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| git_ok(tmp.path(), args);
    git_init_with_identity(tmp.path());
    let file = tmp.path().join("lib.rs");
    std::fs::write(&file, "fn alpha() {\n    let a = 1;\n}\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "alpha"]);
    std::fs::write(
        &file,
        "fn beta() {\n}\n\nfn alpha() {\n    let a = 1;\n}\n\nfn gamma() {\n}\n",
    )
    .unwrap();
    git(&["commit", "-q", "-am", "beta and gamma"]);

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&file).unwrap();
    let names = |app: &App| -> Vec<String> {
        app.outline
            .symbols()
            .iter()
            .map(|s| s.name.clone())
            .collect()
    };
    app.sync_outline();
    assert_eq!(
        names(&app),
        ["beta", "alpha", "gamma"],
        "control: live outline"
    );

    app.scrub_history();
    assert!(app.handle_scrubber_key(KeyCode::Left), "HEAD");
    assert!(app.handle_scrubber_key(KeyCode::Left), "the root commit");
    settle_scrub_outline(&mut app);
    assert_eq!(names(&app), ["alpha"], "the commit's outline");

    // A jump to `alpha` lands in the historical view, where it is line 0,
    // and the breadcrumbs name it from there.
    let target = app.outline.jump_target(0).unwrap().1;
    assert!(app.jump_in_scrub_view(target));
    assert_eq!(app.scrub.view.as_ref().unwrap().cursor_row, 0);
    app.editor.cursor_row = 7; // the live caret, inside `gamma`
    let crumbs: Vec<String> = app
        .build_breadcrumbs()
        .into_iter()
        .map(|c| c.label)
        .collect();
    assert_eq!(
        crumbs.last().map(String::as_str),
        Some("alpha"),
        "{crumbs:?}"
    );

    // Switching to a file that did not exist at this commit: its outline
    // is its own (none), never the previous file's history under its name.
    let other = tmp.path().join("other.rs");
    std::fs::write(&other, "fn zeta() {}\n").unwrap();
    app.editor.open(&other).unwrap();
    app.sync_outline();
    assert!(names(&app).is_empty(), "{:?}", names(&app));
    app.editor.open(&file).unwrap();
    app.sync_outline();
    assert_eq!(names(&app), ["alpha"]);

    assert!(
        app.handle_scrubber_key(KeyCode::Home),
        "back to the working tree"
    );
    app.sync_outline();
    assert_eq!(
        names(&app),
        ["beta", "alpha", "gamma"],
        "the live outline is back"
    );
    assert!(!app.jump_in_scrub_view(0), "no history on screen");
}

/// A workspace with `files` (empty) and `open` open in the editor.
fn c_workspace(files: &[&str], open: &str) -> (tempfile::TempDir, App) {
    let tmp = tempfile::tempdir().unwrap();
    for f in files {
        let p = tmp.path().join(f);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, format!("// {f}\n")).unwrap();
    }
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&tmp.path().join(open)).unwrap();
    app.focus_pane(Pane::Editor);
    (tmp, app)
}

/// #1360: Switch Header/Source (`Alt+O` and palette) round-trips between
/// `src/` and `include/`, preserves unsaved edits, resolves across multi-root
/// folders and cold indexes, and reports missing counterparts or non-C files.
#[test]
fn switch_header_source_resolution_dirty_buffers_and_errors() {
    use crate::widgets::command_palette::Command;

    // Round-trip src/geom.cpp <-> include/geom.hpp while keeping unsaved edits.
    let (tmp, mut app) = c_workspace(&["src/geom.cpp", "include/geom.hpp"], "src/geom.cpp");
    app.editor.lines[0] = String::from("int unsaved;");
    app.editor.dirty = true;
    app.handle_key(key(KeyCode::Char('o'), KeyModifiers::ALT))
        .unwrap();
    assert_eq!(
        app.editor.path.as_deref(),
        Some(tmp.path().join("include/geom.hpp").as_path()),
        "{}",
        app.status
    );
    assert_eq!(app.editor.lines[0], "// include/geom.hpp");
    app.handle_key(key(KeyCode::Char('o'), KeyModifiers::ALT))
        .unwrap();
    assert_eq!(
        app.editor.path.as_deref(),
        Some(tmp.path().join("src/geom.cpp").as_path())
    );
    assert_eq!(app.editor.lines[0], "int unsaved;");
    assert!(app.editor.dirty);

    // No counterpart reports cleanly.
    let (tmp, mut app) = c_workspace(&["main.cpp"], "main.cpp");
    app.run_command(Command::SwitchHeaderSource);
    assert_eq!(app.status, "No header/source counterpart for main.cpp");
    assert_eq!(
        app.editor.path.as_deref(),
        Some(tmp.path().join("main.cpp").as_path())
    );

    // Non-C-family file is untouched by Alt+O and explained by the palette command.
    let (tmp, mut app) = c_workspace(&["geom.py", "geom.h"], "geom.py");
    app.handle_key(key(KeyCode::Char('o'), KeyModifiers::ALT))
        .unwrap();
    assert_eq!(
        app.editor.path.as_deref(),
        Some(tmp.path().join("geom.py").as_path())
    );
    app.run_command(Command::SwitchHeaderSource);
    assert_eq!(
        app.status,
        "Switch Header/Source works on C, C++ and Objective-C files"
    );

    // Cold file-finder index still builds on demand to find counterparts anywhere.
    let (tmp, mut app) = c_workspace(&["lib/geom.cpp", "api/geom.hpp"], "lib/geom.cpp");
    app.file_finder_index = None;
    app.file_finder_index_job = None;
    app.handle_key(key(KeyCode::Char('o'), KeyModifiers::ALT))
        .unwrap();
    assert_eq!(
        app.editor.path.as_deref(),
        Some(tmp.path().join("api/geom.hpp").as_path()),
        "{}",
        app.status
    );

    // Multi-root secondary folder resolves against the root that owns the file.
    let primary = tempfile::tempdir().unwrap();
    let secondary = tempfile::tempdir().unwrap();
    for f in ["src/foo.cpp", "include/foo.hpp"] {
        let p = secondary.path().join(f);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, format!("// {f}\n")).unwrap();
    }
    let mut app = App::new(primary.path().to_path_buf()).unwrap();
    app.roots.add(secondary.path().to_path_buf());
    app.file_finder_index = Some(std::sync::Arc::new(Vec::new()));
    app.file_finder_index_job = None;
    app.editor
        .open(&secondary.path().join("src/foo.cpp"))
        .unwrap();
    app.focus_pane(Pane::Editor);
    app.handle_key(key(KeyCode::Char('o'), KeyModifiers::ALT))
        .unwrap();
    assert_eq!(
        app.editor.path.as_deref(),
        Some(secondary.path().join("include/foo.hpp").as_path()),
        "{}",
        app.status
    );
}

/// An outline symbol spanning `(line, col)` to `(line, col)`.
fn sym_span(
    name: &str,
    depth: u16,
    start: (u32, u32),
    end: (u32, u32),
) -> crate::lsp::manager::OutlineSymbol {
    crate::lsp::manager::OutlineSymbol {
        range_start_character: start.1,
        range_end_character: end.1,
        character: start.1,
        ..sym(
            name,
            crate::lsp::manager::OutlineKind::Field,
            depth,
            start.0,
            end.0,
        )
    }
}

/// Pure breadcrumb symbol-chain computation (outermost-first nesting, single-line
/// siblings vs multi-line scopes, #1221) and `sibling_symbols` parent grouping.
#[test]
fn breadcrumb_symbol_chain_and_sibling_symbols_computation() {
    use crate::lsp::manager::OutlineKind::{Class, Function, Method, Struct};

    // Outermost-first enclosing symbols.
    let nested = [
        sym("Widget", Class, 0, 0, 20),
        sym("build", Method, 1, 2, 8),
        sym("paint", Method, 1, 10, 18),
    ];
    assert_eq!(breadcrumb_symbol_chain(&nested, 4, 0), [0, 1]);
    assert_eq!(breadcrumb_symbol_chain(&nested, 15, 0), [0, 2]);
    assert_eq!(breadcrumb_symbol_chain(&nested, 0, 0), [0]);
    assert!(breadcrumb_symbol_chain(&nested, 30, 0).is_empty());

    // #1221: symbols sharing one line are siblings, not nested.
    let one_line = [
        sym_span("Item", 0, (0, 0), (0, 51)),
        sym_span("id", 1, (0, 24), (0, 35)),
        sym_span("cents", 1, (0, 36), (0, 50)),
    ];
    assert_eq!(breadcrumb_symbol_chain(&one_line, 0, 0), [0]);
    assert_eq!(breadcrumb_symbol_chain(&one_line, 0, 40), [0, 2]);
    assert_eq!(breadcrumb_symbol_chain(&one_line, 0, 26), [0, 1]);

    let minified = [
        sym_span("f0", 0, (0, 0), (0, 30)),
        sym_span("f1", 0, (0, 31), (0, 61)),
        sym_span("f2", 0, (0, 62), (0, 92)),
    ];
    assert_eq!(breadcrumb_symbol_chain(&minified, 0, 40), [1]);
    assert!(breadcrumb_symbol_chain(&minified, 1, 0).is_empty());

    // Negative (#1221): multi-line scopes chain across columns inside the body.
    let multi_line = [
        sym_span("Cart", 0, (11, 0), (20, 1)),
        sym_span("total", 1, (16, 2), (18, 3)),
    ];
    assert_eq!(breadcrumb_symbol_chain(&multi_line, 17, 0), [0, 1]);
    assert_eq!(breadcrumb_symbol_chain(&multi_line, 17, 40), [0, 1]);
    assert_eq!(breadcrumb_symbol_chain(&multi_line, 16, 0), [0]);
    assert_eq!(breadcrumb_symbol_chain(&multi_line, 16, 2), [0, 1]);
    assert!(breadcrumb_symbol_chain(&multi_line, 21, 0).is_empty());

    // Sibling grouping keeps methods under their enclosing struct only.
    let grouped = [
        sym("S", Struct, 0, 0, 9),
        sym("a", Method, 1, 1, 1),
        sym("b", Method, 1, 2, 2),
        sym("T", Struct, 0, 10, 19),
        sym("c", Method, 1, 11, 11),
        sym("free", Function, 0, 20, 20),
    ];
    assert_eq!(sibling_symbols(&grouped, 2), [1, 2]);
    assert_eq!(sibling_symbols(&grouped, 4), [4]);
    assert_eq!(sibling_symbols(&grouped, 0), [0, 3, 5]);
    assert!(sibling_symbols(&grouped, 9).is_empty());
}

#[test]
fn breadcrumbs_mark_an_external_launch_path_as_absolute() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("project");
    std::fs::create_dir(&workspace).unwrap();
    let external = dir.path().join("notes.txt");
    std::fs::write(&external, "outside").unwrap();
    let mut app = App::new(workspace).unwrap();
    assert!(app.open_file_at_launch(&external));
    let crumbs = app.build_breadcrumbs();
    assert!(crumbs[0].label.starts_with(std::path::MAIN_SEPARATOR));
    assert_eq!(crumbs.last().unwrap().label, "notes.txt");
    assert_eq!(crumbs.len(), app.breadcrumb_targets().len());
}

/// #1608: `build_breadcrumbs`, file/folder/symbol crumb pickers, keyboard bar
/// traversal (`Ctrl+Shift+.`, Left/Right clamping, cross-pane focus, empty
/// status, and narrow-bar clipping).
#[test]
fn breadcrumbs_build_pickers_and_keyboard_navigation() {
    use crate::lsp::manager::OutlineKind;
    use crate::widgets::command_palette::Command;

    // build_breadcrumbs lists path segments (target: None) then symbol chain.
    let tmp = tempfile::tempdir().unwrap();
    let sub = tmp.path().join("src");
    std::fs::create_dir_all(&sub).unwrap();
    let f = sub.join("m.rs");
    std::fs::write(&f, "fn a() {}\nfn b() {\n    x\n}\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&f).unwrap();
    app.outline
        .set_symbols(f, vec![sym("b", OutlineKind::Function, 0, 1, 3)]);
    app.editor.cursor_row = 2;
    let crumbs = app.build_breadcrumbs();
    let labels: Vec<&str> = crumbs.iter().map(|c| c.label.as_str()).collect();
    assert_eq!(labels, ["src", "m.rs", "b"]);
    assert_eq!(crumbs[0].target, None);
    assert_eq!(crumbs[2].target, Some((1, 0)));

    // File crumb lists its folder with file selected; empty subfolder reports empty.
    let (mut app, _tmp) = app_on_src_f2("// f2.rs\n");
    click_crumb(&mut app, 1);
    let menu = app.context_menu.as_ref().expect("f2.rs picker");
    assert_eq!(menu_labels(&menu.items)[menu.selected], "f2.rs");
    app.context_menu.as_mut().unwrap().selected = 0;
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(app.context_menu.is_none());
    assert!(app.status.ends_with("sub is empty"), "{}", app.status);
    assert!(app.editor.path.as_deref().unwrap().ends_with("src/f2.rs"));

    // Keyboard bar walk: Ctrl+. is not breadcrumbs; Ctrl+Shift+. focuses last crumb.
    app.handle_key(key(KeyCode::Char('.'), KeyModifiers::CONTROL))
        .unwrap();
    assert!(app.context_menu.as_ref().is_none_or(|m| m.crumb.is_none()));
    app.context_menu = None;
    app.handle_key(key(
        KeyCode::Char('.'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ))
    .unwrap();
    let crumb = |app: &App| app.context_menu.as_ref().and_then(|m| m.crumb);
    assert_eq!(crumb(&app), Some(1));
    app.handle_key(key(KeyCode::Left, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(crumb(&app), Some(0));
    app.handle_key(key(KeyCode::Left, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(crumb(&app), Some(0), "Left stops at first crumb");
    app.handle_key(key(KeyCode::Right, KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Right, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(crumb(&app), Some(1), "Right stops at last crumb");
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(app.context_menu.is_none());
    assert_eq!(
        Command::from_id("breadcrumbs_focus_and_select"),
        Some(Command::FocusBreadcrumbs)
    );

    // Works from Explorer pane too and transfers focus to Editor.
    app.focus_pane(Pane::Tree);
    app.handle_key(key(
        KeyCode::Char('.'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ))
    .unwrap();
    assert_eq!(crumb(&app), Some(1));
    assert!(app.focus == Pane::Editor);

    // Empty editor reports "No breadcrumbs to focus".
    let empty_tmp = tempfile::tempdir().unwrap();
    let mut empty = App::new(empty_tmp.path().to_path_buf()).unwrap();
    empty.run_command(Command::FocusBreadcrumbs);
    assert!(empty.context_menu.is_none());
    assert_eq!(empty.status, "No breadcrumbs to focus");

    // Symbol crumb lists siblings under the same parent only.
    let (mut app, tmp) = app_on_src_f2(
        "struct S;\nimpl S {\n    fn a() {}\n    fn b() {\n    }\n    fn c() {}\n}\nfn free() {}\n",
    );
    let f2 = tmp.path().join("src/f2.rs");
    app.outline.set_symbols(
        f2,
        vec![
            sym("S", OutlineKind::Struct, 0, 1, 6),
            sym("a", OutlineKind::Method, 1, 2, 2),
            sym("b", OutlineKind::Method, 1, 3, 4),
            sym("c", OutlineKind::Method, 1, 5, 5),
            sym("free", OutlineKind::Function, 0, 7, 7),
        ],
    );
    app.editor.cursor_row = 3;
    draw(&mut app, 100, 30);
    let bc_labels: Vec<&str> = app
        .editor
        .breadcrumbs
        .iter()
        .map(|c| c.label.as_str())
        .collect();
    assert_eq!(bc_labels, ["src", "f2.rs", "S", "b"]);
    click_crumb(&mut app, 3);
    let menu = app.context_menu.as_ref().expect("b picker");
    assert_eq!(menu_labels(&menu.items), ["a", "b", "c"]);
    assert_eq!(menu.selected, 1);
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    click_crumb(&mut app, 2);
    let menu = app.context_menu.as_ref().expect("S picker");
    assert_eq!(menu_labels(&menu.items), ["S", "free"]);
    assert_eq!(menu.selected, 0);

    // Narrow bar focuses the last crumb that fit instead of failing.
    let narrow_tmp = tempfile::tempdir().unwrap();
    let mut dir = narrow_tmp.path().to_path_buf();
    for name in [
        "alpha_folder",
        "beta_folder",
        "gamma_folder",
        "delta_folder",
    ] {
        dir.push(name);
    }
    std::fs::create_dir_all(&dir).unwrap();
    let deep = dir.join("the_file_at_the_end.rs");
    std::fs::write(&deep, "// end\n").unwrap();
    let mut app = App::new(narrow_tmp.path().to_path_buf()).unwrap();
    app.show_tree = false;
    app.editor.open(&deep).unwrap();
    app.focus_pane(Pane::Editor);
    draw(&mut app, 50, 20);
    let n = app.editor.breadcrumbs.len();
    assert!(app.editor.breadcrumb_anchor(n - 1).is_none());
    let last = (0..n)
        .rev()
        .find(|&i| app.editor.breadcrumb_anchor(i).is_some())
        .expect("some crumb on screen");
    app.handle_key(key(
        KeyCode::Char('.'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ))
    .unwrap();
    assert_eq!(app.context_menu.as_ref().and_then(|m| m.crumb), Some(last));
}

fn crumb_picker_labels(app: &App) -> Vec<String> {
    app.context_menu
        .as_ref()
        .map(|m| {
            m.items
                .iter()
                .filter_map(|e| match e {
                    MenuEntry::Item { label, .. } => Some(label.clone()),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Breadcrumb picker scrolling in a long folder (#1608) and type-to-filter
/// (case-insensitive matching, empty Enter no-op, two-stage Esc, fresh reopen,
/// and opening the filtered selection).
#[test]
fn breadcrumb_picker_scrolling_and_type_filtering() {
    // Long picker keeps highlight on screen while scrolling down and up.
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    for k in 0..40 {
        std::fs::write(src.join(format!("f{k:02}.rs")), "\n").unwrap();
    }
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&src.join("f35.rs")).unwrap();
    app.focus_pane(Pane::Editor);
    draw(&mut app, 100, 20);
    click_crumb(&mut app, 1);
    let shown = |app: &mut App| {
        let screen = draw_screen(app, 100, 20);
        let r = app.menu_rect().unwrap();
        let sel = app.context_menu.as_ref().unwrap().selected;
        let y = (r.y + 1..r.y + r.height - 1)
            .find(|&y| app.menu_item_at(r.x + 2, y) == Some(sel))
            .expect("highlight on screen");
        let line = screen.lines().nth(y as usize).unwrap().to_string();
        assert!(line.contains(&format!("f{sel:02}.rs")), "{line}");
        y
    };
    assert_eq!(app.context_menu.as_ref().unwrap().selected, 35);
    shown(&mut app);
    for _ in 0..10 {
        app.handle_key(key(KeyCode::Down, KeyModifiers::NONE))
            .unwrap();
    }
    assert_eq!(app.context_menu.as_ref().unwrap().selected, 39);
    let bottom = shown(&mut app);
    app.handle_key(key(KeyCode::Up, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(shown(&mut app), bottom - 1);
    for _ in 0..40 {
        app.handle_key(key(KeyCode::Up, KeyModifiers::NONE))
            .unwrap();
    }
    let top = shown(&mut app);
    assert_eq!(top, app.menu_rect().unwrap().y + 1);

    // Type-to-filter, two-step Esc, fresh reopen, and Enter on filtered match.
    let ftmp = tempfile::tempdir().unwrap();
    for f in ["alpha.rs", "beta.rs", "gamma.txt"] {
        std::fs::write(ftmp.path().join(f), "x\n").unwrap();
    }
    let mut app = App::new(ftmp.path().to_path_buf()).unwrap();
    app.editor
        .open_preview(&ftmp.path().join("alpha.rs"))
        .unwrap();
    draw(&mut app, 100, 30);
    app.open_breadcrumb_picker(0);
    assert_eq!(crumb_picker_labels(&app).len(), 3);

    for c in "RS".chars() {
        app.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::SHIFT))
            .unwrap();
    }
    assert_eq!(crumb_picker_labels(&app), ["alpha.rs", "beta.rs"]);

    app.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE))
        .unwrap();
    assert!(crumb_picker_labels(&app).is_empty());
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(app.context_menu.is_some(), "Enter on empty list stays open");

    app.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(crumb_picker_labels(&app).len(), 2);

    // First Esc clears filter; second Esc dismisses picker.
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(crumb_picker_labels(&app).len(), 3);
    assert!(app.context_menu.is_some());
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(app.context_menu.is_none());

    // Reopening starts unfiltered.
    app.open_breadcrumb_picker(0);
    app.handle_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(crumb_picker_labels(&app).len(), 1);
    app.open_breadcrumb_picker(0);
    assert_eq!(crumb_picker_labels(&app).len(), 3, "old filter is gone");

    // Enter opens the filtered row rather than index 0 of the unfiltered list.
    for c in "gam".chars() {
        app.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE))
            .unwrap();
    }
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(app.context_menu.is_none());
    assert!(
        app.editor
            .path
            .as_ref()
            .is_some_and(|p| p.ends_with("gamma.txt"))
    );
}

/// Bookmark navigation chords (`Cmd+Alt+.` / `Cmd+Alt+,`), unmarked-file
/// status explanation, and status counting marks separately from line numbers.
#[test]
fn bookmark_navigation_chords_and_status() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "notes.rs", "1\n2\n3\n4\n5\n6\n");
    let next = key(KeyCode::Char('.'), KeyModifiers::SUPER | KeyModifiers::ALT);
    let prev = key(KeyCode::Char(','), KeyModifiers::SUPER | KeyModifiers::ALT);

    // Unmarked file leaves caret put and explains why.
    app.editor.cursor_row = 1;
    app.handle_editor_key(next);
    assert_eq!(app.editor.cursor_row, 1);
    assert!(app.status.contains("No bookmarks"), "was {:?}", app.status);

    // Stepping forward and backward across two bookmarks reports count and line.
    for row in [1, 4] {
        app.editor.cursor_row = row;
        app.editor.toggle_bookmark();
    }
    app.editor.cursor_row = 0;
    app.handle_editor_key(next);
    assert_eq!(app.editor.cursor_row, 1);
    assert_eq!(app.status, "Bookmark 1 of 2 (line 2)");
    app.handle_editor_key(next);
    assert_eq!(app.editor.cursor_row, 4);
    assert_eq!(app.status, "Bookmark 2 of 2 (line 5)");
    app.handle_editor_key(prev);
    assert_eq!(app.editor.cursor_row, 1);
}

/// Bookmarks stay unified across multiple tabs and splits of one file, clear
/// everywhere together, and map onto matching lines when splits have divergent
/// unsaved edits.
#[test]
fn bookmarks_sync_across_splits_and_tabs() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.txt");
    std::fs::write(&a, "one\ntwo\nthree\nfour\n").unwrap();

    // A mark added in a second tab adds to the first tab's marks rather than replacing them.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&a).unwrap();
    app.toggle_bookmark();
    app.editor.open_in_new_tab(&a).unwrap();
    app.editor.cursor_row = 2;
    app.toggle_bookmark();
    for ed in &app.editor.editors {
        assert_eq!(ed.bookmarked_lines(), [1, 3]);
    }

    // Two splits share one set of bookmarks, and clearing clears both + session.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&a).unwrap();
    app.toggle_bookmark();
    app.split_editor();
    app.editor.cursor_row = 2;
    app.toggle_bookmark();
    assert_eq!(app.editor.bookmarked_lines(), [1, 3]);
    let other_marks = |app: &App| {
        app.editor_layout
            .inactive_groups()
            .next()
            .unwrap()
            .editors
            .iter()
            .find(|e| e.path.as_deref() == Some(a.as_path()))
            .expect("first split still shows a.txt")
            .bookmarked_lines()
    };
    assert_eq!(other_marks(&app), [1, 3]);
    assert_eq!(app.all_bookmarks().get(&a).map(|s| s.len()), Some(2));

    app.clear_bookmarks();
    assert!(other_marks(&app).is_empty());
    assert!(app.capture_session_state().bookmarks.is_empty());

    // Divergent unsaved edits: mark lands on its matching text line in each split.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&a).unwrap();
    app.toggle_bookmark();
    app.split_editor();
    app.editor.cursor_row = 0;
    app.editor.cursor_col = 0;
    app.editor.insert_str("zero\n");
    app.editor.cursor_row = 2;
    app.toggle_bookmark();
    assert_eq!(app.editor.bookmarked_lines(), [2, 3]);
    assert_eq!(other_marks(&app), [1, 2]);
}

/// Bookmarks survive closing a file's last tab (mapping dirty buffers back to
/// saved lines), clearing after reopen, bulk tab closes, closing a split's
/// last tab, and HEAD diffs replacing or pruning a tab's split group.
#[test]
fn bookmarks_persist_across_tab_closes_diffs_bulk_closes_and_splits() {
    use crate::widgets::command_palette::Command;
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.txt");
    let b = tmp.path().join("b.txt");
    std::fs::write(&a, "one\ntwo\nthree\n").unwrap();
    std::fs::write(&b, "x\n").unwrap();
    let saved_marks = |app: &App| -> Option<Vec<usize>> {
        app.capture_session_state()
            .bookmarks
            .get(&a)
            .map(|s| s.iter().copied().collect())
    };

    // Closing last tab keeps marks in session; reopen restores; clearing stays cleared.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&a).unwrap();
    app.editor.cursor_row = 1;
    app.toggle_bookmark();
    app.editor.open_in_new_tab(&b).unwrap();
    let a_tab = app
        .editor
        .editors
        .iter()
        .position(|e| e.path.as_deref() == Some(a.as_path()))
        .unwrap();
    assert!(app.editor.close_tab(a_tab));
    app.settle_bookmarks();
    assert_eq!(saved_marks(&app), Some(vec![2]));

    app.editor.open_in_new_tab(&a).unwrap();
    assert!(app.settle_bookmarks());
    assert_eq!(app.editor.bookmarked_lines(), [2]);
    app.clear_bookmarks();
    let a_tab = app.editor.active_index();
    assert!(app.editor.close_tab(a_tab));
    app.settle_bookmarks();
    assert!(app.capture_session_state().bookmarks.is_empty());

    // Closing a dirty tab with an inserted top line records its mark on the saved line.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&a).unwrap();
    app.editor.cursor_row = 0;
    app.editor.cursor_col = 0;
    app.editor.insert_str("zero\n");
    app.editor.cursor_row = 2;
    app.toggle_bookmark();
    assert_eq!(app.editor.bookmarked_lines(), [3]);
    app.editor.open_in_new_tab(&b).unwrap();
    let a_tab = app
        .editor
        .editors
        .iter()
        .position(|e| e.path.as_deref() == Some(a.as_path()))
        .unwrap();
    assert!(app.editor.editors[a_tab].dirty);
    assert!(app.editor.close_tab(a_tab));
    app.settle_bookmarks();
    assert_eq!(saved_marks(&app), Some(vec![2]));

    // HEAD diff replacing a file's tab preserves its bookmarks.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&a).unwrap();
    app.editor.cursor_row = 1;
    app.toggle_bookmark();
    app.editor
        .open_head_diff_with_text(PathBuf::from("a.txt@HEAD"), "one\nthree\n", &a, true)
        .unwrap();
    app.settle_bookmarks();
    assert_eq!(saved_marks(&app), Some(vec![2]));

    // Moving a replacing diff out of its split group (pruning the group) keeps its marks.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&b).unwrap();
    app.split_editor_dir(crate::app::editor_layout::SplitDir::Horizontal, true);
    app.editor.open_in_new_tab(&a).unwrap();
    assert!(app.editor.close_tab(0));
    app.editor.cursor_row = 1;
    app.toggle_bookmark();
    app.editor
        .open_head_diff_with_text(PathBuf::from("a.txt@HEAD"), "one\nthree\n", &a, true)
        .unwrap();
    app.move_active_editor_to_group(Some(0), crate::app::editor_layout::Dir::Left);
    app.settle_bookmarks();
    assert_eq!(saved_marks(&app), Some(vec![2]));

    // Bulk closes (Close Others, Close to the Right, Close Saved) keep marks.
    type Close = fn(&mut App);
    let closes: [(&str, Close); 3] = [
        ("Close Others", |app| {
            app.editor.close_others(0);
        }),
        ("Close to the Right", |app| {
            app.editor.close_to_right(0);
        }),
        ("Close Saved", |app| {
            app.editor.close_saved();
        }),
    ];
    for (name, close) in closes {
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.editor.open(&b).unwrap();
        app.editor.open_in_new_tab(&a).unwrap();
        app.editor.cursor_row = 1;
        app.toggle_bookmark();
        close(&mut app);
        assert!(
            !app.editor
                .editors
                .iter()
                .any(|e| e.path.as_deref() == Some(a.as_path())),
            "{name} closed a.txt"
        );
        app.settle_bookmarks();
        assert_eq!(saved_marks(&app), Some(vec![2]), "{name} kept a.txt's mark");
    }

    // Closing a split's last tab via CloseEditor collapses the split while keeping marks.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&b).unwrap();
    app.split_editor();
    app.editor.open(&a).unwrap();
    app.editor.cursor_row = 2;
    app.toggle_bookmark();
    app.run_command(Command::CloseEditor);
    assert!(!app.editor_layout.is_split());
    assert_eq!(saved_marks(&app), Some(vec![3]));
}

/// #254: document links refuse non-web and malformed URIs, open `file://`
/// (case-insensitively and trimmed) while recording nav history, and resolve
/// web links via `document_link_at`.
#[test]
fn document_links_validate_schemes_open_files_and_record_nav_history() {
    use crate::lsp::manager::DocumentLinkItem;
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.rs");
    let b = tmp.path().join("b.rs");
    std::fs::write(&a, "// link here\n").unwrap();
    std::fs::write(&b, "fn target() {}\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&a).unwrap();
    app.focus_pane(Pane::Editor);

    for hostile in [
        "vscode://file/etc/passwd",
        "VSCode://file/etc/passwd",
        "cursor://file/etc/passwd",
        "javascript:alert(1)",
        "mailto:a@b.c",
        "ssh://host/x",
        "  HTTP-ish-but-not://x",
    ] {
        app.open_document_link(hostile);
        assert!(
            app.status.starts_with("Refused to open non-web link:"),
            "{hostile} must be refused, got {:?}",
            app.status
        );
    }

    for malformed in [
        "https://example.com\nopen\tevil",
        "https://exa\u{0}mple.com",
        "file:///etc/hosts\nopen\tevil",
    ] {
        app.open_document_link(malformed);
        assert!(
            app.status.starts_with("Refused to open malformed link:"),
            "{malformed:?} must be refused, got {:?}",
            app.status
        );
    }

    // file:// link opens in the editor and records Back history at the caret.
    app.editor.cursor_row = 0;
    app.editor.cursor_col = 4;
    let target = lsp_types::Url::from_file_path(&b).unwrap();
    app.editor.apply_document_links(
        a.clone(),
        vec![DocumentLinkItem {
            line: 0,
            character: 3,
            end_line: 0,
            end_character: 12,
            target: target.to_string(),
        }],
    );
    app.open_document_link(target.as_ref());
    assert_eq!(
        app.editor.path.as_deref().and_then(|p| p.file_name()),
        Some(std::ffi::OsStr::new("b.rs"))
    );
    let back = app.nav.back(None).expect("jump recorded Back location");
    assert_eq!(back.path.file_name(), Some(std::ffi::OsStr::new("a.rs")));
    assert_eq!((back.row, back.col), (0, 4));

    // Upper-case FILE:// and whitespace-padded file:// both open cleanly.
    for variant in [
        target.as_ref().replacen("file://", "FILE://", 1),
        format!("  {}  ", target.as_ref()),
    ] {
        app.editor.open_pinned(&a).unwrap();
        app.open_document_link(&variant);
        assert_eq!(
            app.editor.path.as_deref().and_then(|p| p.file_name()),
            Some(std::ffi::OsStr::new("b.rs")),
            "{variant:?} must open"
        );
    }

    // Editor-side document_link_at lookup used by Ctrl+click dispatch.
    app.editor.open_pinned(&a).unwrap();
    app.editor.apply_document_links(
        a,
        vec![DocumentLinkItem {
            line: 0,
            character: 3,
            end_line: 0,
            end_character: 12,
            target: String::from("https://example.com"),
        }],
    );
    assert_eq!(
        app.editor.document_link_at(0, 5),
        Some("https://example.com")
    );
}

/// #369: symbol tab opening beside its file, clipped rendering, identity
/// deduplication (same-line symbols, two spellings, documented vs item line,
/// same-named methods on different lines), and file opens never landing in a
/// symbol tab.
#[test]
fn symbol_tab_opening_clipping_and_identity_dedup() {
    use crate::widgets::command_palette::Command;

    // Opens beside its file, slices to EOF, paints only its symbol, and dedups reopen.
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, file) = app_with_symbol_tab_on_b(&tmp);
    assert_eq!(app.editor.editors.len(), 2);
    assert_eq!(app.editor.active_index(), 1);
    let tab = &app.editor.editors[1];
    assert_eq!(tab.path.as_deref(), Some(file.as_path()));
    let view = tab.symbol_view.as_ref().expect("symbol tab");
    assert_eq!((view.name.as_str(), view.first, view.last), ("b", 3, 5));
    let text = tab.lines.join("\n");
    assert_eq!(
        &text[view.range.start..view.range.end],
        "fn b() {\n    2\n}"
    );
    assert_eq!(tab.cursor_row, 4);

    app.editor.scroll = 0;
    let screen = draw_screen(&mut app, 100, 30);
    assert!(screen.contains("b \u{b7} two.rs"), "screen:\n{screen}");
    assert!(screen.contains("fn b() {"), "screen:\n{screen}");
    assert!(!screen.contains("fn a() {"), "screen:\n{screen}");

    app.editor.select(0);
    app.editor.cursor_row = 5;
    app.run_command(Command::OpenAsSymbolTab);
    assert_eq!(app.editor.editors.len(), 2);
    assert_eq!(app.editor.active_index(), 1);

    // Opening a file never lands inside its sole remaining symbol tab.
    app.editor.close_tab(0);
    assert!(app.editor.editors[0].symbol_view.is_some());
    app.open_at_utf16(&file, 0, 0).unwrap();
    assert!(app.editor.symbol_view.is_none());
    assert_eq!(app.editor.cursor_row, 0);
    assert_eq!(app.editor.editors.len(), 2);

    // Two symbols starting on one line get a tab each and track renames independently.
    let one_file = tmp.path().join("one.rs");
    std::fs::write(&one_file, "impl S { fn m() {} }\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&one_file).unwrap();
    app.open_symbol_tab_for("S".into(), 0, 0);
    app.editor.select(0);
    app.open_symbol_tab_for("m".into(), 0, 0);
    let sym_names = |app: &App| -> Vec<String> {
        let mut names: Vec<String> = app
            .editor
            .editors
            .iter()
            .filter_map(|e| e.symbol_view.as_ref().map(|v| v.name.clone()))
            .collect();
        names.sort();
        names
    };
    assert_eq!(sym_names(&app), ["S", "m"]);
    app.editor.select(0);
    app.open_symbol_tab_for("S".into(), 0, 0);
    assert_eq!(sym_names(&app).len(), 2);
    assert_eq!(
        app.editor.symbol_view.as_ref().map(|v| v.name.as_str()),
        Some("S")
    );
    app.editor.select(0);
    let col = app.editor.lines[0].find("m()").unwrap();
    app.editor.cursor_row = 0;
    app.editor.cursor_col = col;
    app.editor.delete_forward();
    app.editor.insert_char('n');
    app.sync_symbol_views();
    assert_eq!(sym_names(&app), ["S", "n"]);

    // One symbol under two spellings (`Foo` vs `impl Foo`) gets one tab.
    let foo_file = tmp.path().join("foo.rs");
    std::fs::write(&foo_file, "impl Foo {\n    fn a() {}\n}\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&foo_file).unwrap();
    app.open_symbol_tab_for("Foo".into(), 0, 2);
    app.editor.select(0);
    app.open_symbol_tab_for("impl Foo".into(), 0, 2);
    assert_eq!(
        app.editor
            .editors
            .iter()
            .filter(|e| e.symbol_view.is_some())
            .count(),
        1
    );

    // Documented symbol opened from item line vs doc-comment line gets one tab.
    let doc_file = tmp.path().join("doc.rs");
    std::fs::write(&doc_file, "/// doc\nfn foo() {}\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&doc_file).unwrap();
    app.open_symbol_tab_for("foo".into(), 1, 1);
    app.editor.select(0);
    app.open_symbol_tab_for("foo".into(), 0, 1);
    assert_eq!(
        app.editor
            .editors
            .iter()
            .filter(|e| e.symbol_view.is_some())
            .count(),
        1
    );
    assert!(app.editor.symbol_view.is_some());

    // Same-named symbols on different lines get a tab each.
    let news_file = tmp.path().join("news.rs");
    std::fs::write(
        &news_file,
        "impl A {\n    fn new() {}\n}\nimpl B {\n    fn new() {}\n}\n",
    )
    .unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&news_file).unwrap();
    app.open_symbol_tab_for("new".into(), 1, 1);
    app.editor.select(0);
    app.open_symbol_tab_for("new".into(), 4, 4);
    assert_eq!(
        app.editor
            .editors
            .iter()
            .filter(|e| e.symbol_view.is_some())
            .count(),
        2
    );
}

/// #369: opening a symbol tab from an OUTLINE right-click, scroll clamping so
/// short symbols stay anchored at the top, and minimap rendering/mapping/repaint
/// across same-length symbol tabs.
#[test]
fn symbol_tab_outline_right_click_scroll_and_minimap() {
    use crate::widgets::command_palette::Command;

    // Right-clicking an OUTLINE row opens that symbol's tab, and scroll clamps to symbol start.
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("two.rs");
    std::fs::write(&file, "fn a() {\n    1\n}\nfn b() {\n    2\n}").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&file).unwrap();
    if !app.explorer_views.is_visible(ExplorerView::Outline) {
        app.toggle_explorer_view(ExplorerView::Outline);
    }
    app.outline.collapsed = false;
    let symbols = app.compute_syntax_outline(&file);
    app.outline.set_symbols(file.clone(), symbols);
    draw_screen(&mut app, 100, 30);
    let area = app.outline.last_area;
    let row = (area.y..area.y + area.height)
        .find(|&y| {
            app.outline
                .row_at(y)
                .is_some_and(|i| app.outline.symbols()[i].name == "b")
        })
        .expect("b has an OUTLINE row");
    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Right),
        area.x + 2,
        row,
    ));
    let menu = app.context_menu.as_mut().expect("row context menu");
    let idx = menu
        .items
        .iter()
        .position(|e| menu_label(e) == "Open Symbol in Its Own Tab")
        .expect("menu offers symbol tab");
    menu.selected = idx;
    app.handle_menu_key(key(KeyCode::Enter, KeyModifiers::NONE));
    let view = app.editor.symbol_view.as_ref().expect("symbol tab opened");
    assert_eq!((view.name.as_str(), view.first, view.last), ("b", 3, 5));

    // A short symbol never scrolls its tail off a pane it fits.
    app.sync_symbol_views();
    app.editor.cursor_row = 5;
    app.editor.cursor_col = 0;
    app.editor.scroll = 5;
    draw_screen(&mut app, 100, 30);
    assert_eq!(app.editor.scroll, 3);

    // Minimap draws and maps only the symbol's lines.
    let mm_file = tmp.path().join("mm.rs");
    std::fs::write(&mm_file, "fn a() {\n    1\n}\n  fn b() {\n    2\n  }").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&mm_file).unwrap();
    let (bg, fg) = ((0, 0, 0), (255, 255, 255));
    let lit = |buf: &[u8]| buf[0] != 0;
    assert!(lit(&app.editor.minimap_rgba(4, 3, 3, bg, fg)));
    app.editor.cursor_row = 4;
    app.run_command(Command::OpenAsSymbolTab);
    assert_eq!(app.editor.minimap_span(), (3, 6));
    assert!(!lit(&app.editor.minimap_rgba(4, 3, 3, bg, fg)));
    app.minimap.img_rect = Rect::new(0, 0, 2, 3);
    app.cell_pixel = Some((1, 1));
    app.minimap.content_h = 3;
    app.minimap_scroll_to_row(0);
    assert_eq!(app.editor.cursor_row, 3);

    // Switching between two same-length symbol tabs repaints minimap and offsets selection.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.cell_pixel = Some((8, 16));
    app.inline_protocol = crate::iterm2_inline::InlineImageProtocol::Kitty;
    app.editor.open_pinned(&file).unwrap();
    app.open_symbol_tab_for("a".into(), 0, 2);
    app.editor.select(0);
    app.open_symbol_tab_for("b".into(), 3, 5);
    let tab = |app: &App, name: &str| {
        app.editor
            .editors
            .iter()
            .position(|e| e.symbol_view.as_ref().is_some_and(|v| v.name == name))
            .unwrap()
    };
    let (a, b) = (tab(&app, "a"), tab(&app, "b"));
    let strip = Rect::new(100, 1, 6, 20);
    app.editor.select(a);
    app.update_minimap_overlay(strip);
    assert_eq!(app.minimap.base.as_ref().map(|m| m.sig.5), Some((0, 3)));
    app.editor.select(b);
    app.update_minimap_overlay(strip);
    assert_eq!(app.minimap.base.as_ref().map(|m| m.sig.5), Some((3, 6)));
    app.editor.selection = Some(crate::widgets::editor::EditorSelection {
        anchor: (3, 0),
        head: (4, 2),
    });
    app.update_minimap_overlay(strip);
    let layout = app.overlays.minimap.layout().expect("laid out");
    assert_eq!((layout.top, layout.selection), (0, Some((0, 1))));
}

/// #369: caret/edit bounds, multi-cursor clamping (`select_all_occurrences`,
/// `add_cursor_above`, `add_cursor_below`, `select_next_occurrence`),
/// duplicating a symbol's last line, and Enter on symbol edges.
#[test]
fn symbol_tab_caret_bounds_multi_cursor_and_edge_edits() {
    use crate::widgets::command_palette::Command;

    // Caret/edit bounds and multi-cursor containment in `fn b`.
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _) = app_with_symbol_tab_on_b(&tmp);
    app.sync_symbol_views();
    let before = app.editor.lines.clone();

    app.editor.cursor_row = 3;
    app.editor.cursor_col = 0;
    app.handle_key(key(KeyCode::Up, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.cursor_row, 3);
    app.handle_key(key(KeyCode::Backspace, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.lines, before);
    app.handle_key(key(KeyCode::Up, KeyModifiers::ALT)).unwrap();
    assert_eq!(app.editor.lines, before);

    app.editor.cursor_row = 5;
    app.editor.cursor_col = 0;
    app.handle_key(key(KeyCode::Down, KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::End, KeyModifiers::NONE))
        .unwrap();
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (5, 1));
    app.handle_key(key(KeyCode::Delete, KeyModifiers::NONE))
        .unwrap();
    app.editor.cursor_row = 5;
    app.handle_key(key(KeyCode::Down, KeyModifiers::ALT))
        .unwrap();
    assert_eq!(app.editor.lines, before);

    // Multi-cursor commands stay within the symbol and dedup/drop outside carets.
    app.editor.cursor_row = 3;
    app.editor.cursor_col = 0;
    assert_eq!(app.editor.select_all_occurrences_of_word_at_cursor(), 1);
    assert!(app.editor.carets.is_empty());
    app.editor.selection = None;
    app.editor.add_cursor_above();
    assert!(app.editor.carets.is_empty());
    for row in [0, 1] {
        app.editor
            .carets
            .push(crate::widgets::editor::EditorSelection::new(row, 0));
    }
    app.editor.clamp_to_symbol_view();
    assert!(app.editor.carets.is_empty());
    let (row, col) = (app.editor.cursor_row, app.editor.cursor_col);
    for (r, c) in [(4, 0), (4, 0), (row, col)] {
        app.editor
            .carets
            .push(crate::widgets::editor::EditorSelection::new(r, c));
    }
    app.editor.clamp_to_symbol_view();
    assert_eq!(app.editor.carets.len(), 1);
    app.editor.carets.clear();
    app.editor.cursor_row = 3;
    app.editor.cursor_col = 0;
    assert_eq!(app.editor.select_next_occurrence(), 1);
    assert_eq!(app.editor.select_next_occurrence(), 1);
    assert!(app.editor.carets.is_empty());
    app.editor.selection = None;

    // Inside edit works normally.
    app.editor.cursor_row = 4;
    app.editor.cursor_col = 5;
    app.handle_key(key(KeyCode::Char('0'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.lines[4], "    20");

    // Enter at symbol end grows clip; Enter at symbol start in file tab shifts clip down.
    app.editor.cursor_row = 5;
    app.editor.cursor_col = 1;
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Char('z'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.lines[6], "z");
    assert_eq!(app.editor.cursor_row, 6);
    let view = app.editor.editors[1].symbol_view.as_ref().unwrap();
    assert_eq!((view.first, view.last), (3, 6));

    app.editor.select(0);
    app.editor.cursor_row = 3;
    app.editor.cursor_col = 0;
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    let view = app.editor.editors[1].symbol_view.as_ref().unwrap();
    assert_eq!((view.first, view.last), (4, 7));

    // In `fn a` tab: Add Cursor Below stops at symbol end, and duplicating last line grows clip.
    let tmp2 = tempfile::tempdir().unwrap();
    let file = tmp2.path().join("two.rs");
    std::fs::write(&file, "fn a() {\n    1\n}\nfn b() {\n    2\n}").unwrap();
    let mut app = App::new(tmp2.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&file).unwrap();
    app.editor.cursor_row = 1;
    app.run_command(Command::OpenAsSymbolTab);
    app.sync_symbol_views();
    assert_eq!(app.editor.symbol_clip(), Some((0, 3)));
    app.editor.cursor_row = 2;
    app.editor.cursor_col = 0;
    app.editor.add_cursor_below();
    assert!(app.editor.carets.is_empty(), "fn b is not the tab's");

    app.editor.duplicate_lines_down();
    app.sync_symbol_views();
    assert_eq!(
        app.editor.lines[..5],
        ["fn a() {", "    1", "}", "}", "fn b() {"]
    );
    let view = app.editor.symbol_view.as_ref().expect("still symbol tab");
    assert_eq!((view.first, view.last), (0, 3));
    assert_eq!(app.editor.cursor_row, 3);
}

/// #369: symbol tab mirroring with its file tab, tracking moves/renames/deletes,
/// preserving an LSP rename landing before a keystroke, and keeping collaborator
/// edge edits outside the symbol clip.
#[test]
fn symbol_tab_mirroring_rename_and_collab_edge() {
    // Mirroring, shift on edit above, save sync, rename retitle, and delete-in-file close.
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, file) = app_with_symbol_tab_on_b(&tmp);
    app.sync_symbol_views();

    app.editor.cursor_row = 4;
    app.editor.cursor_col = 5;
    app.handle_key(key(KeyCode::Char('7'), KeyModifiers::NONE))
        .unwrap();
    assert!(!app.sync_symbol_views());
    assert_eq!(app.editor.editors[0].lines[4], "    27");
    assert!(app.editor.editors[0].dirty);

    app.editor.select(0);
    app.editor.cursor_row = 0;
    app.editor.cursor_col = 0;
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    app.sync_symbol_views();
    let tab = &app.editor.editors[1];
    assert_eq!(tab.lines, app.editor.editors[0].lines);
    let view = tab.symbol_view.as_ref().unwrap();
    assert_eq!((view.first, view.last), (4, 6));

    app.editor.editors[0].save_to_disk().unwrap();
    app.sync_symbol_views();
    assert!(!app.editor.editors[1].dirty);
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "\nfn a() {\n    1\n}\nfn b() {\n    27\n}"
    );

    app.editor.select(1);
    app.editor.cursor_row = 4;
    app.editor.cursor_col = 4;
    app.handle_key(key(KeyCode::Char('x'), KeyModifiers::NONE))
        .unwrap();
    app.sync_symbol_views();
    assert_eq!(
        app.editor.editors[1].symbol_view.as_ref().unwrap().name,
        "bx"
    );

    app.editor.select(0);
    let kept: Vec<String> = app.editor.lines[..4].to_vec();
    app.editor.replace_all_lines(kept);
    app.sync_symbol_views();
    assert_eq!(app.editor.editors.len(), 1);
    assert!(app.editor.editors[0].symbol_view.is_none());
    assert!(app.status.contains("bx") && app.status.contains("gone"));

    // LSP rename landing before a keystroke in the symbol tab survives the mirror.
    let tmp2 = tempfile::tempdir().unwrap();
    let (mut app, file) = app_with_symbol_tab_on_b(&tmp2);
    app.sync_symbol_views();
    app.focus = Pane::Editor;
    let edits = vec![(
        file.clone(),
        vec![crate::widgets::editor::TextSpanEdit {
            start: (0, 3),
            end: (0, 4),
            new_text: String::from("renamed"),
            utf16: false,
        }],
    )];
    app.apply_rename_edits(&edits).unwrap();
    app.handle_key(key(KeyCode::Char('x'), KeyModifiers::NONE))
        .unwrap();
    app.sync_symbol_views();
    let file_tab = app
        .editor
        .editors
        .iter()
        .find(|t| t.symbol_view.is_none() && t.path.as_deref() == Some(file.as_path()))
        .expect("file tab");
    assert!(
        file_tab.lines[0].contains("renamed"),
        "{:?}",
        file_tab.lines
    );
    assert!(
        file_tab.lines.iter().any(|l| l.contains('x')),
        "{:?}",
        file_tab.lines
    );

    // Collaborator edit at the symbol's top edge stays above the symbol.
    let tmp3 = tempfile::tempdir().unwrap();
    let (mut app, _) = app_with_symbol_tab_on_b(&tmp3);
    app.sync_symbol_views();
    for ed in app.editor.editors.iter_mut() {
        ed.apply_span_edits(&[crate::widgets::editor::TextSpanEdit {
            start: (3, 0),
            end: (3, 0),
            new_text: String::from("\n"),
            utf16: false,
        }]);
        ed.cursor_row = 4;
        ed.cursor_col = 0;
        ed.collab_doc_gen = 1;
        ed.collab_synced_seq = ed.edit_seq;
    }
    app.sync_symbol_views();
    let view = app.editor.editors[1].symbol_view.as_ref().unwrap();
    assert_eq!((view.first, view.last), (4, 6));
}

/// #369: saving from a symbol tab (Cmd+S and focus-change auto-save) writes
/// once and cleans both tabs with no conflict, and session capture keeps a
/// symbol tab only when it is the file's sole remaining tab.
#[test]
fn symbol_tab_saving_and_session_capture() {
    // Cmd+S in the symbol tab saves and cleans both tabs without disk conflict.
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, file) = app_with_symbol_tab_on_b(&tmp);
    app.sync_symbol_views();
    app.editor.cursor_row = 4;
    app.editor.cursor_col = 5;
    app.handle_key(key(KeyCode::Char('7'), KeyModifiers::NONE))
        .unwrap();
    assert!(app.editor.editors[0].dirty);
    app.handle_key(key(KeyCode::Char('s'), KeyModifiers::SUPER))
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "fn a() {\n    1\n}\nfn b() {\n    27\n}"
    );
    assert!(!app.editor.editors[1].dirty && !app.editor.editors[0].dirty);
    assert!(!app.reload_open_file_after_external_change());
    assert!(app.input_prompt.is_none());

    // Focus-change auto-save writes once and cleans both tabs.
    let tmp2 = tempfile::tempdir().unwrap();
    let (mut app, file) = app_with_symbol_tab_on_b(&tmp2);
    app.sync_symbol_views();
    app.editor.cursor_row = 4;
    app.editor.cursor_col = 5;
    app.handle_key(key(KeyCode::Char('7'), KeyModifiers::NONE))
        .unwrap();
    app.sync_symbol_views();
    assert!(app.editor.editors.iter().all(|e| e.dirty));
    app.focus = Pane::Tree;
    assert!(app.sweep_auto_save(false));
    assert!(std::fs::read_to_string(&file).unwrap().contains("27"));
    for e in &app.editor.editors {
        assert!(!e.dirty && !e.disk_conflict);
    }
    assert!(app.input_prompt.is_none());

    // Session capture drops symbol tab while file tab is open, keeps it when sole tab.
    let tmp3 = tempfile::tempdir().unwrap();
    let (mut app, file) = app_with_symbol_tab_on_b(&tmp3);
    let state = app.capture_session_state();
    assert_eq!(state.tabs.len(), 1);
    assert_eq!(state.active_tab, 0);

    app.editor.close_tab(0);
    app.editor.lines[4] = "    9".into();
    app.editor.dirty = true;
    let state = app.capture_session_state();
    assert_eq!(state.tabs.len(), 1);
    assert_eq!(state.tabs[0].path.as_ref(), Some(&file));
    assert!(
        state.tabs[0]
            .unsaved_text
            .as_deref()
            .unwrap()
            .contains("    9")
    );
}

/// #369: symbol-tab orphan lifecycle when its symbol vanishes — closes when a
/// file tab exists or buffer is clean, converts to a whole-file tab when dirty
/// (keeping next keystrokes beside a sibling tab), and folds duplicate split
/// groups down to a single file tab.
#[test]
fn symbol_tab_orphan_lifecycle_when_symbol_is_deleted() {
    use crate::widgets::command_palette::Command;

    // Deleting symbol in symbol tab while file tab exists closes symbol tab.
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _) = app_with_symbol_tab_on_b(&tmp);
    app.sync_symbol_views();
    app.handle_key(key(KeyCode::Char('a'), KeyModifiers::SUPER))
        .unwrap();
    app.handle_key(key(KeyCode::Backspace, KeyModifiers::NONE))
        .unwrap();
    app.sync_symbol_views();
    assert_eq!(app.editor.editors.len(), 1, "{}", app.status);
    assert!(app.status.contains("that symbol is gone"), "{}", app.status);
    assert!(app.editor.symbol_view.is_none());

    // Clean orphaned symbol tab closes when external reload removes its symbol.
    let tmp2 = tempfile::tempdir().unwrap();
    let (mut app, file) = app_with_symbol_tab_on_b(&tmp2);
    app.sync_symbol_views();
    app.editor.close_tab(0);
    assert!(app.editor.symbol_view.is_some() && !app.editor.dirty);
    std::fs::write(&file, "fn a() {\n    1\n}\n").unwrap();
    app.editor.reload_if_clean().unwrap().unwrap();
    app.sync_symbol_views();
    assert!(app.editor.editors.iter().all(|e| e.path.is_none()));
    assert!(app.status.contains("that symbol is gone"), "{}", app.status);

    // Dirty orphaned symbol tab survives as whole-file tab keeping out-of-clip edits.
    let tmp3 = tempfile::tempdir().unwrap();
    let (mut app, file) = app_with_symbol_tab_on_b(&tmp3);
    app.sync_symbol_views();
    app.editor.select(0);
    app.editor.cursor_row = 1;
    app.editor.cursor_col = 5;
    app.handle_key(key(KeyCode::Char('9'), KeyModifiers::NONE))
        .unwrap();
    app.sync_symbol_views();
    app.editor.close_tab(0);
    assert!(app.editor.symbol_view.is_some() && app.editor.dirty);
    app.handle_key(key(KeyCode::Char('a'), KeyModifiers::SUPER))
        .unwrap();
    app.handle_key(key(KeyCode::Backspace, KeyModifiers::NONE))
        .unwrap();
    app.sync_symbol_views();
    assert_eq!(app.editor.editors.len(), 1);
    assert!(app.editor.symbol_view.is_none() && app.editor.dirty);
    assert_eq!(app.editor.path.as_deref(), Some(file.as_path()));
    assert_eq!(app.editor.lines[1], "    19");
    assert!(app.status.contains("whole file"), "{}", app.status);

    // Kept orphan beside a sibling symbol tab preserves immediately following keys.
    let tmp4 = tempfile::tempdir().unwrap();
    let (mut app, file) = app_with_symbol_tab_on_b(&tmp4);
    app.sync_symbol_views();
    app.editor.select(0);
    app.editor.cursor_row = 0;
    app.editor.cursor_col = 0;
    app.run_command(Command::OpenAsSymbolTab);
    app.sync_symbol_views();
    let whole = |app: &App| {
        app.editor
            .editors
            .iter()
            .position(|e| e.symbol_view.is_none())
    };
    app.editor.close_tab(whole(&app).expect("file tab"));
    let b_idx = app
        .editor
        .editors
        .iter()
        .position(|e| e.symbol_view.as_ref().is_some_and(|v| v.name == "b"))
        .expect("b tab");
    app.editor.select(b_idx);
    app.focus_pane(Pane::Editor);
    app.handle_key(key(KeyCode::Char('a'), KeyModifiers::SUPER))
        .unwrap();
    app.handle_key(key(KeyCode::Backspace, KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Char('x'), KeyModifiers::NONE))
        .unwrap();
    let kept = whole(&app).expect("b tab became file tab");
    assert_eq!(
        app.editor.editors[kept].path.as_deref(),
        Some(file.as_path())
    );
    assert!(app.editor.editors[kept].lines.iter().any(|l| l == "x"));

    // Same symbol open in two groups with no file tab collapses to one file tab.
    let tmp5 = tempfile::tempdir().unwrap();
    let (mut app, file) = app_with_symbol_tab_on_b(&tmp5);
    app.sync_symbol_views();
    app.split_editor();
    app.editor.cursor_row = 4;
    app.run_command(Command::OpenAsSymbolTab);
    app.sync_symbol_views();
    let file_tab_idx = |tabs: &crate::widgets::editor::EditorTabs| {
        tabs.editors
            .iter()
            .position(|e| e.symbol_view.is_none())
            .expect("file tab")
    };
    let i = file_tab_idx(&app.editor);
    app.editor.close_tab(i);
    let other = app.editor_layout.inactive_groups_mut().next().unwrap();
    let i = file_tab_idx(other);
    other.close_tab(i);
    app.focus_pane(Pane::Editor);
    app.handle_key(key(KeyCode::Char('a'), KeyModifiers::SUPER))
        .unwrap();
    app.handle_key(key(KeyCode::Backspace, KeyModifiers::NONE))
        .unwrap();
    assert!(app.editor_layout.inactive_groups().next().is_none());
    assert_eq!(app.editor.editors.len(), 1);
    let kept = &app.editor.editors[0];
    assert!(kept.symbol_view.is_none() && kept.dirty);
    assert_eq!(kept.path.as_deref(), Some(file.as_path()));
    assert!(app.status.contains("whole file"), "{}", app.status);
}

/// Opens `impl S` and `fn m` as symbol tabs, closes the file tab, deletes
/// m's line from the impl tab one Backspace at a time (m goes on the last
/// one), then presses undo once in the impl tab or in the m tab (by then
/// the file's tab); hands back the line undo left.
fn undo_once_after_m_goes(in_kept: bool) -> String {
    fn tab(app: &App, name: &str) -> Option<usize> {
        app.editor
            .editors
            .iter()
            .position(|e| e.symbol_view.as_ref().is_some_and(|v| v.name == name))
    }
    let m_line = "    fn m() {}";
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("s.rs");
    std::fs::write(&file, format!("impl S {{\n{m_line}\n}}\n")).unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&file).unwrap();
    for row in [1, 0] {
        app.editor.select(0);
        app.editor.cursor_row = row;
        app.editor.cursor_col = 0;
        app.run_command(crate::widgets::command_palette::Command::OpenAsSymbolTab);
        app.sync_symbol_views();
    }
    let i = app
        .editor
        .editors
        .iter()
        .position(|e| e.symbol_view.is_none())
        .expect("the file tab");
    app.editor.close_tab(i);
    let imp = tab(&app, "S").expect("the impl tab");
    app.editor.select(imp);
    app.editor.cursor_row = 1;
    app.editor.cursor_col = m_line.chars().count();
    app.focus_pane(Pane::Editor);
    for _ in 0..m_line.chars().count() {
        app.handle_key(key(KeyCode::Backspace, KeyModifiers::NONE))
            .unwrap();
    }
    assert!(tab(&app, "m").is_none(), "m is gone");
    let kept = app
        .editor
        .editors
        .iter()
        .position(|e| e.symbol_view.is_none())
        .expect("the m tab became the file tab");
    assert_eq!(
        app.editor.editors[kept].lines[1], "",
        "the kept tab mirrors the emptied line"
    );
    let at = if in_kept {
        kept
    } else {
        tab(&app, "S").expect("the impl tab")
    };
    app.editor.select(at);
    app.handle_key(key(KeyCode::Char('z'), KeyModifiers::SUPER))
        .unwrap();
    app.editor.lines[1].clone()
}

/// #369: a method's symbol tab kept as the file's tab while the impl tab's
/// Backspaces delete the method keeps taking one undo step per Backspace,
/// so one undo there walks back as far as it does in the impl tab. m goes
/// on the last Backspace, in the pass that last mirrored it: the kept tab
/// must stay a mirror member (its `mirror_seq` kept), or its undo is
/// overwritten by the impl tab's text.
#[test]
fn a_kept_orphan_undoes_the_backspaces_that_deleted_its_symbol_like_its_sibling() {
    let in_impl = undo_once_after_m_goes(false);
    assert_ne!(
        in_impl, "",
        "undo in the impl tab restores part of the line"
    );
    assert_eq!(undo_once_after_m_goes(true), in_impl);
}

/// #369: Alt+Enter in the workspace-symbol picker opens the symbol tab even
/// when the server names the file through a symlink.
///
/// The jump lands on the tab already open under the real path, so the
/// landed check has to compare the two spellings by their canonical form.
#[cfg(unix)]
#[test]
fn alt_enter_on_a_symlinked_symbol_still_opens_its_tab() {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let file = root.join("two.rs");
    std::fs::write(&file, "fn a() {\n    1\n}\nfn b() {\n    2\n}").unwrap();
    let link = root.join("link.c");
    std::os::unix::fs::symlink(&file, &link).unwrap();
    let mut app = App::new(root).unwrap();
    app.editor.open_pinned(&file).unwrap();
    app.open_workspace_symbols("b");
    app.ws_symbols_request_id = Some(1);
    app.apply_workspace_symbols(1, vec![ws_item("b", &link, 3)], false);
    app.handle_key(key(KeyCode::Enter, KeyModifiers::ALT))
        .unwrap();
    let view = app
        .editor
        .symbol_view
        .as_ref()
        .expect("the symbol tab opened");
    assert_eq!(view.name, "b");
}

// ---- LSP Go to Definition / Declaration / Type Definition / Peek (#1302, #2062) ----

/// `m.py` open with the caret on `undefined_name`, as in the issue.
fn jump_app(dir: &std::path::Path) -> App {
    std::fs::write(
        dir.join("m.py"),
        "total = 42\nprint(total + undefined_name)\n",
    )
    .unwrap();
    let mut app = App::new(dir.to_path_buf()).unwrap();
    app.editor.open_pinned(&dir.join("m.py")).unwrap();
    app.focus_pane(Pane::Editor);
    app.editor.cursor_row = 1;
    app.editor.cursor_col = 16;
    app.status = String::from("Jumped to m.py line 2");
    app
}

/// #1302 + #2062: empty definition/declaration/type-definition replies report
/// not-found and clear request IDs, stale replies are dropped, Alt+F12 peek
/// opens the peek popup without moving the caret, and F12 jumps to found targets.
#[test]
fn lsp_jump_and_peek_replies_handle_empty_stale_and_found_targets() {
    use crate::lsp::manager::{DeclarationResult, DefinitionResult, TypeDefinitionResult};
    let tmp = tempfile::tempdir().unwrap();
    let mut app = jump_app(tmp.path());
    let path = app.editor.path.clone().unwrap();

    // Empty replies report not-found, redraw, and clear request IDs.
    app.request_definition_at_cursor();
    let id = app.definition_request_id.expect("F12 sent a request");
    app.lsp
        .manager
        .as_ref()
        .unwrap()
        .push_definition_for_test(DefinitionResult {
            request_id: id,
            target: None,
        });
    assert!(app.drain_lsp_definition());
    assert_eq!(app.status, "No definition found");
    assert_eq!(app.definition_request_id, None);

    app.request_declaration_at_cursor();
    let id = app.declaration_request_id.expect("declaration request");
    app.lsp
        .manager
        .as_ref()
        .unwrap()
        .push_declaration_for_test(DeclarationResult {
            request_id: id,
            target: None,
            unsupported: false,
        });
    assert!(app.drain_lsp_declaration());
    assert_eq!(app.status, "No declaration found");
    assert_eq!(app.declaration_request_id, None);

    app.request_type_definition_at_cursor();
    let id = app
        .type_definition_request_id
        .expect("type definition request");
    app.lsp
        .manager
        .as_ref()
        .unwrap()
        .push_type_definition_for_test(TypeDefinitionResult {
            request_id: id,
            target: None,
            unsupported: false,
        });
    assert!(app.drain_lsp_type_definition());
    assert_eq!(app.status, "No type definition found");
    assert_eq!(app.type_definition_request_id, None);

    // Stale reply is dropped; matching reply jumps without reporting not-found.
    app.status = String::from("Jumped to m.py line 2");
    app.request_definition_at_cursor();
    let id = app.definition_request_id.expect("F12 sent a request");
    app.lsp
        .manager
        .as_ref()
        .unwrap()
        .push_definition_for_test(DefinitionResult {
            request_id: id + 1000,
            target: None,
        });
    assert!(!app.drain_lsp_definition(), "stale reply is dropped");
    assert_eq!(app.status, "Jumped to m.py line 2");
    assert_eq!(app.definition_request_id, Some(id));

    app.lsp
        .manager
        .as_ref()
        .unwrap()
        .push_definition_for_test(DefinitionResult {
            request_id: id,
            target: Some((path.clone(), 0, 0)),
        });
    assert!(app.drain_lsp_definition());
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (0, 0));
    assert_ne!(app.status, "No definition found");

    // #2062: Alt+F12 peek opens peek popup leaving caret in place; F12 jumps without popup.
    app.editor.cursor_row = 1;
    app.editor.cursor_col = 16;
    let caret = (app.editor.cursor_row, app.editor.cursor_col);
    app.handle_key(key(KeyCode::F(12), KeyModifiers::ALT))
        .unwrap();
    let peek = app
        .peek_definition_request_id
        .expect("Alt+F12 sent a peek request");
    assert_eq!(app.definition_request_id, None);
    app.lsp
        .manager
        .as_ref()
        .unwrap()
        .push_definition_for_test(DefinitionResult {
            request_id: peek,
            target: Some((path.clone(), 0, 0)),
        });
    assert!(app.drain_lsp_definition());
    assert!(app.peek_popup.is_some());
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), caret);
    assert_eq!(app.peek_definition_request_id, None);

    app.peek_popup = None;
    app.peek_target = None;
    app.request_definition_at_cursor();
    let jump = app.definition_request_id.expect("F12 sent a request");
    app.lsp
        .manager
        .as_ref()
        .unwrap()
        .push_definition_for_test(DefinitionResult {
            request_id: jump,
            target: Some((path, 0, 0)),
        });
    assert!(app.drain_lsp_definition());
    assert!(app.peek_popup.is_none());
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (0, 0));
}

/// #2062, a guard before the LSP reply mailbox (card 7): a caret resting on
/// one spot asks for its highlights once, after the idle wait, and not again
/// on every tick, whether or not the reply has come back.
#[test]
fn a_resting_caret_asks_for_its_highlights_once() {
    use crate::lsp::manager::{DocumentHighlightsResult, OccurrenceItem};
    let tmp = tempfile::tempdir().unwrap();
    let mut app = jump_app(tmp.path());
    app.tick_occurrences();
    assert!(
        app.occurrences_request.is_none(),
        "nothing is asked before the caret has rested"
    );
    app.occ_observed_at = std::time::Instant::now() - std::time::Duration::from_secs(1);
    app.tick_occurrences();
    let id = app
        .occurrences_request
        .as_ref()
        .map(|r| r.id)
        .expect("one request once the caret has rested");
    for _ in 0..20 {
        app.tick_occurrences();
    }
    assert_eq!(
        app.occurrences_request.as_ref().map(|r| r.id),
        Some(id),
        "no second request while the reply is out"
    );
    app.lsp
        .manager
        .as_ref()
        .unwrap()
        .push_document_highlights_for_test(DocumentHighlightsResult {
            request_id: id,
            items: vec![OccurrenceItem {
                start_line: 1,
                start_char: 14,
                end_line: 1,
                end_char: 28,
                write: false,
            }],
        });
    assert!(app.drain_lsp_document_highlights(), "the reply paints");
    for _ in 0..20 {
        app.tick_occurrences();
    }
    assert_eq!(
        app.occurrences_request.as_ref().map(|r| r.id),
        Some(id),
        "and none after it, while the caret stays put"
    );
}

/// #3311: a jump past the end of the file names the line it landed on.
#[test]
fn a_jump_past_the_last_line_says_where_it_landed() {
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("five.txt");
    std::fs::write(&f, "1\n2\n3\n4\n5\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&f).unwrap();
    let go = |app: &mut App, typed: &str| {
        app.open_go_to_symbol();
        for c in typed.chars() {
            app.handle_go_to_symbol_key(key(KeyCode::Char(c), KeyModifiers::NONE));
        }
        app.handle_go_to_symbol_key(key(KeyCode::Enter, KeyModifiers::NONE));
        (app.editor.cursor_row + 1, app.status.clone())
    };
    assert_eq!(
        go(&mut app, ":3"),
        (3, String::from("Jumped to five.txt line 3"))
    );
    let (row, status) = go(&mut app, ":999");
    assert_eq!(row, 5);
    assert_eq!(
        status,
        "Jumped to five.txt line 5, the last one (there is no line 999)"
    );

    use crate::widgets::input_prompt::{InputPrompt, InputPurpose};
    for (typed, said) in [
        ("2", "Line 2"),
        ("40", "Line 5, the last one (there is no line 40)"),
        ("2:9", "Line 2, column 2"),
    ] {
        app.open_input_prompt(InputPrompt::new(InputPurpose::GoToLine, "Go to Line", ""));
        for c in typed.chars() {
            app.handle_key(key(KeyCode::Char(c), KeyModifiers::NONE))
                .unwrap();
        }
        app.submit_input_prompt();
        assert_eq!(app.status, said, "{typed}");
    }
}

/// #3310: bookmarks and breakpoints follow their file through a rename, of
/// the file or its folder, open or not, and through its undo.
#[test]
fn marks_follow_a_renamed_file() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("dir");
    std::fs::create_dir(&dir).unwrap();
    let (a, b) = (dir.join("a.py"), dir.join("b.py"));
    std::fs::write(&a, "1\n2\n3\n").unwrap();
    std::fs::write(&b, "1\n2\n3\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.focus_pane(Pane::Tree);
    for f in [&b, &a] {
        app.editor.open(f).unwrap();
        app.toggle_bookmark_at(2);
        app.editor.cursor_row = 2;
        app.debug_toggle_breakpoint();
    }
    let marks = |app: &App| {
        let mut all: Vec<(PathBuf, Vec<usize>)> = app
            .all_bookmarks()
            .into_iter()
            .map(|(p, set)| (p, set.into_iter().collect()))
            .collect();
        all.sort();
        let mut stops: Vec<PathBuf> = app.all_breakpoints().into_keys().collect();
        stops.sort();
        assert_eq!(
            all.iter().map(|(p, _)| p.clone()).collect::<Vec<_>>(),
            stops
        );
        all
    };
    let at = |paths: [&PathBuf; 2]| paths.map(|p| (p.clone(), vec![2])).to_vec();
    assert_eq!(marks(&app), at([&a, &b]));

    let to = tmp.path().join("to");
    std::fs::create_dir(&to).unwrap();
    assert!(app.apply_paste_or_drop(&to, std::slice::from_ref(&a), ExplorerClipMode::Cut));
    let moved = to.join("a.py");
    assert_eq!(marks(&app), at([&b, &moved]));
    assert_eq!(app.editor.path.as_deref(), Some(moved.as_path()));
    assert_eq!(app.editor.bookmarked_lines(), [2]);
    // Edits keep moving the marks at the new name.
    app.editor.cursor_row = 0;
    app.editor.cursor_col = 0;
    app.editor.insert_str("0\n");
    assert_eq!(app.editor.bookmarked_lines(), [3]);
    assert!(app.editor.undo());
    assert_eq!(app.editor.bookmarked_lines(), [2]);

    app.undo_explorer_op();
    assert_eq!(marks(&app), at([&a, &b]));

    // A folder takes the marks of every file in it.
    assert!(app.apply_paste_or_drop(&to, std::slice::from_ref(&dir), ExplorerClipMode::Cut));
    assert_eq!(
        marks(&app),
        at([&to.join("dir/a.py"), &to.join("dir/b.py")])
    );
}

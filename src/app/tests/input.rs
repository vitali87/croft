//! Mouse and keyboard handling no single feature owns: clicks, drags, focus
//! and modifiers.

use super::*;

#[test]
fn shift_alt_drag_starts_a_column_selection() {
    use crossterm::event::{MouseButton, MouseEventKind};
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("t.rs");
    std::fs::write(&f, "aaaaaaaa\nbbbbbbbb\ncccccccc\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&f).unwrap();
    let backend = ratatui::backend::TestBackend::new(100, 30);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    term.draw(|frame| app.render(frame)).unwrap();

    // Clear of the gutter: the sign margin / line-number columns are not
    // buffer positions, so begin_box_select would refuse there.
    let col = app.editor.last_inner.x + 8;
    let row = app.editor.last_inner.y;
    let mut down = mouse(MouseEventKind::Down(MouseButton::Left), col, row);
    down.modifiers = KeyModifiers::ALT | KeyModifiers::SHIFT;
    app.handle_mouse(down);
    assert!(
        app.editor.box_selecting(),
        "Shift+Alt press must anchor a column selection"
    );
    // Drag DOWN AND ACROSS. A drag that only moves vertically produces
    // zero-width selections on every row, which an implementation that ignored
    // the anchor column entirely would also satisfy.
    let mut drag = mouse(MouseEventKind::Drag(MouseButton::Left), col + 3, row + 2);
    drag.modifiers = KeyModifiers::ALT | KeyModifiers::SHIFT;
    app.handle_mouse(drag);
    assert!(
        app.editor.carets.len() >= 2,
        "Shift+Alt+drag must build a column of carets, got {}",
        app.editor.carets.len()
    );
    // The head row's span lives in `selection`; the rows above it are carets.
    // Every one must cover the SAME three columns — that is what makes it a
    // column selection rather than a stack of bare cursors.
    let head = app
        .editor
        .selection
        .expect("the head row must span columns");
    assert_eq!(
        head.head.1 - head.anchor.1,
        3,
        "head row must span 3 columns"
    );
    for c in &app.editor.carets {
        assert_eq!(
            (c.anchor.1, c.head.1),
            (head.anchor.1, head.head.1),
            "every row of a column selection covers the same columns"
        );
    }
}

/// All three At Click commands refuse keyboard invocations (`last_mouse_pos ==
/// None`) and refuse non-text views (such as a hex view) with their own
/// command-specific statuses, rather than acting on unseen buffer coordinates.
#[test]
fn at_click_commands_refuse_keyboard_invocation_and_non_text_views() {
    use crate::widgets::command_palette::Command;
    let tmp = tempfile::tempdir().unwrap();
    let bin = tmp.path().join("a.bin");
    std::fs::write(&bin, [0u8, 1, 2, 3, 4, 5, 6, 7]).unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    // Keyboard invocation leaves `last_mouse_pos` None; each command refuses
    // rather than guessing at the caret.
    for (cmd, want) in [
        (
            Command::MouseAddCursorAtClick,
            "Mouse: Add Cursor at Click needs a mouse binding",
        ),
        (
            Command::MouseGoToDefinitionAtClick,
            "Mouse: Go to Definition at Click needs a mouse binding",
        ),
        (
            Command::MouseOpenLinkAtClick,
            "Mouse: Open Link at Click needs a mouse binding",
        ),
    ] {
        app.last_mouse_pos = None;
        app.status.clear();
        app.run_command(cmd);
        assert_eq!(app.status, want, "{cmd:?} must refuse a keyboard call");
    }

    // With a non-text view open and a real click position, each arm must hit
    // its own `has_non_text_view` guard instead of mapping coordinates through
    // the text layout.
    app.editor.hex = Some(crate::hex::HexView::open(&bin).unwrap());
    assert!(
        app.editor.has_non_text_view(),
        "precondition: fixture must open a non-text view"
    );
    app.last_mouse_pos = Some((10, 10));

    for (cmd, want) in [
        (Command::MouseAddCursorAtClick, "No cursors in this view"),
        (
            Command::MouseGoToDefinitionAtClick,
            "No definitions in this view",
        ),
        (Command::MouseOpenLinkAtClick, "No links in this view"),
    ] {
        app.status = String::from("untouched");
        app.run_command(cmd);
        assert_eq!(
            app.status, want,
            "{cmd:?} must refuse on a non-text view rather than acting on a \
             buffer position the user cannot see"
        );
    }
}

/// Modified double-clicks use `ModifiedClickTracker`: two stationary
/// `ctrl+click`s fire a bound `ctrl+double_click`, while dragging away between
/// clicks clears the tracker so returning to the origin does not fire.
#[test]
fn modified_double_click_fires_on_pair_and_clears_on_drag() {
    use crossterm::event::{MouseButton, MouseEventKind};
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.keymap = crate::keymap::Keymap::from_json(
        r#"[{"key": "ctrl+double_click", "command": "toggle_word_wrap", "when": "terminal"}]"#,
    );
    let backend = ratatui::backend::TestBackend::new(120, 40);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    term.draw(|f| app.render(f)).unwrap();

    let area = app.terminals[0].last_area;
    assert!(
        area.width > 4 && area.height > 2,
        "terminal must be laid out"
    );
    let (col, row) = (area.x + 2, area.y + 1);
    let ctrl_down = |c, r| {
        let mut ev = mouse(MouseEventKind::Down(MouseButton::Left), c, r);
        ev.modifiers = KeyModifiers::CONTROL;
        ev
    };

    // First ctrl+click arms the modified tracker without firing; second fires
    // the double and clears the tracker.
    let before = app.editor.wrap_enabled();
    app.handle_mouse(ctrl_down(col, row));
    assert_eq!(
        app.editor.wrap_enabled(),
        before,
        "the first click of the pair is not yet a double"
    );
    app.handle_mouse(ctrl_down(col, row));
    assert_ne!(
        app.editor.wrap_enabled(),
        before,
        "ctrl+double_click must be reachable, not permanently dead"
    );

    // Dragging well away cancels the pending pair so clicking back at the
    // origin does not fire.
    let after_double = app.editor.wrap_enabled();
    app.handle_mouse(ctrl_down(col, row));
    let mut drag = mouse(MouseEventKind::Drag(MouseButton::Left), col + 20, row + 3);
    drag.modifiers = KeyModifiers::CONTROL;
    app.handle_mouse(drag);
    app.handle_mouse(mouse(
        MouseEventKind::Up(MouseButton::Left),
        col + 20,
        row + 3,
    ));
    app.handle_mouse(ctrl_down(col, row));
    assert_eq!(
        app.editor.wrap_enabled(),
        after_double,
        "a modified click that dragged away must not pair with the click it \
         returns to, but the double fired"
    );
}

#[test]
fn an_unmatched_modified_click_does_not_arm_the_tracker() {
    // The shape that actually reaches the built-in `terminal_click.record`,
    // which has no modifier guard: a modified click that CLASSIFIES, matches
    // no binding, and is NOT the first half of a bound double-click. Binding
    // `alt+double_click` and clicking with CTRL gives exactly that — the
    // swallow branch declines (the bound double is ALT, the click is CTRL, so
    // `is_double_click_prefix` is false for this gesture), and the dispatch
    // falls through to the built-in for real.
    //
    // If `record` armed on it, the user's next ordinary click would select a
    // word they never gestured for.
    use crossterm::event::{MouseButton, MouseEventKind};
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.keymap = crate::keymap::Keymap::from_json(
        r#"[{"key": "alt+double_click", "command": "toggle_word_wrap", "when": "terminal"}]"#,
    );
    let backend = ratatui::backend::TestBackend::new(120, 40);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    term.draw(|f| app.render(f)).unwrap();

    let area = app.terminals[0].last_area;
    assert!(
        area.width > 4 && area.height > 2,
        "terminal must be laid out"
    );
    // A line of output IN FRONT of the token, so the ordering that used to
    // break these tests is the one this test always runs (#397), and the
    // payload row opens with a shell-shaped prefix so `cell_carrying` must
    // match the token span rather than the whole row.
    app.terminals[0].feed_bytes_for_test(
        b"a prompt got here first\r\nbash-5.2$ hello_world_token some other text\r\n",
    );
    term.draw(|f| app.render(f)).unwrap();
    let (col, row) = cell_carrying(&app.terminals[0], "hello_world_token")
        .expect("the pane must show THIS test's token, or there is no word to mis-select");

    // Precondition: the CTRL click must match nothing and not be a double-click
    // prefix, so it falls all the way through to the built-in.
    let ctrl_gesture = crate::keymap::Gesture {
        kind: crate::keymap::GestureKind::Click,
        mods: KeyModifiers::CONTROL,
    };
    assert!(
        app.keymap
            .command_for_mouse(ctrl_gesture, crate::keymap::MouseContext::Terminal)
            .is_none(),
        "ctrl+click must match nothing, or this never reaches the built-in"
    );
    assert!(
        !app.keymap
            .is_double_click_prefix(ctrl_gesture, crate::keymap::MouseContext::Terminal),
        "ctrl+click must NOT be a double-click prefix here, or the swallow \
         branch returns first and the built-in is never reached"
    );

    let mut ctrl = mouse(MouseEventKind::Down(MouseButton::Left), col, row);
    ctrl.modifiers = KeyModifiers::CONTROL;
    app.handle_mouse(ctrl);

    // A following PLAIN click must be a fresh single click, not the second
    // half of a double the modified click armed.
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), col + 1, row));
    let selected = app.terminal().selection_text();
    assert!(
        !selected.contains("hello_world_token"),
        "a plain click after an unmatched ctrl+click must not select a WORD: \
         the ctrl+click must not have armed the double-click tracker, but \
         selection was {selected:?}"
    );

    // Positive control: one more plain click pairs with the plain click above
    // (`is_double` allows a one-column drift) and selects the exact word.
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), col, row));
    assert_eq!(
        app.terminal().selection_text(),
        "hello_world_token",
        "a PLAIN click pairing with the plain click above must select the \
         word: the tracker arms on plain clicks and refuses only modified \
         ones, and without this the negative above proves nothing"
    );
}

/// An OSC 8 hyperlink's URI is invisible: the pane shows "CLICK-ME" while
/// the cell carries whatever the printing program chose — including a
/// file:// or custom-scheme URI that `open`/`xdg-open` would hand to an
/// arbitrary application. Only web links may open; anything else is
/// refused with the REAL destination surfaced in the status line.
#[test]
fn cmd_clicking_a_non_web_hyperlink_refuses_instead_of_opening() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let backend = ratatui::backend::TestBackend::new(120, 40);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    app.terminal_mut().focused = true;
    term.draw(|f| app.render(f)).unwrap();

    let script = "printf 'ref \\033]8;;file:///nonexistent-croft-probe\\033\\\\CLICK-ME\\033]8;;\\033\\\\\\n'";
    app.terminal_mut()
        .write_input(format!("{script}\r").as_bytes());
    // Locate the linked cell in the click's own coordinate space
    // (`hyperlink_at` viewport rows), not via `visible_text`, whose
    // logical-line joining shifts row indices past any soft wrap.
    let linked_cell = |app: &App| -> Option<(usize, usize)> {
        (0..40usize).find_map(|r| {
            (0..120usize)
                .find(|&c| {
                    app.terminal().hyperlink_at(r, c).as_deref()
                        == Some("file:///nonexistent-croft-probe")
                })
                .map(|c| (r, c))
        })
    };
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "the shell to paint the linked cell",
        || linked_cell(&app).is_some(),
    );
    term.draw(|f| app.render(f)).unwrap();
    let (row_idx, col) = linked_cell(&app).expect("shell must print the linked text");

    let inner = app.terminal().last_inner;
    app.handle_mouse(crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
        column: inner.x + col as u16,
        row: inner.y + row_idx as u16,
        modifiers: KeyModifiers::SUPER,
    });

    assert!(
        !app.status.starts_with("Opened"),
        "a file:// hyperlink must never reach the system opener (status: {})",
        app.status
    );
    assert!(
        app.status.contains("file:///nonexistent-croft-probe"),
        "the refusal must surface the real destination (status: {})",
        app.status
    );
}

/// Terminal input protocol setup requests `DISAMBIGUATE_ESCAPE_CODES` without
/// `REPORT_ALL_KEYS_AS_ESCAPE_CODES`, and enables focus reporting (mode 1004)
/// on takeover while turning it off on every restore path.
#[test]
fn terminal_input_protocol_flags_and_focus_reports() {
    use crossterm::event::KeyboardEnhancementFlags;
    let flags = keyboard_enhancement_flags();
    assert!(
        flags.contains(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES),
        "Cmd / modifier delivery requires DISAMBIGUATE_ESCAPE_CODES"
    );
    assert!(
        !flags.contains(KeyboardEnhancementFlags::REPORT_ALL_KEYS_AS_ESCAPE_CODES),
        "we should not opt into REPORT_ALL_KEYS_AS_ESCAPE_CODES"
    );

    let takeover = String::from_utf8(takeover_mode_seq()).unwrap();
    assert!(
        takeover.contains("\x1b[?1004h"),
        "takeover must enable focus reports: {takeover:?}"
    );
    let restore = String::from_utf8_lossy(TERMINAL_RESTORE_SEQ);
    assert!(
        restore.contains("\x1b[?1004l"),
        "the restore sequence must disable focus reports"
    );
    assert!(
        !restore.contains("\x1b[?1004h"),
        "restoring must never re-enable them"
    );
}

/// Screencast Mode (`Ctrl+Shift+F8`): lights clicked cells until `CLICK_LIT_FOR`,
/// shows typed keys and the palette command beside Enter above the Zen hint
/// until `LINGER`, and toggles cleanly off without tripping the performance HUD.
#[test]
fn screencast_mode_displays_keys_clicks_and_fades() {
    use crossterm::event::MouseButton;
    let (mut app, _tmp, col, row) = app_with_open_file_and_editor_cell();
    let lit = |app: &mut App| {
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        term.draw(|f| app.render(f)).unwrap();
        term.backend().buffer()[(col, row)].bg == app.theme.accent()
    };

    press(&mut app, MouseButton::Left, (col, row));
    assert!(!lit(&mut app), "only while Screencast Mode is on");

    app.handle_key(key(
        KeyCode::F(8),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ))
    .unwrap();
    assert!(app.screencast.is_on(), "{}", app.status);

    press(&mut app, MouseButton::Left, (col, row));
    assert!(lit(&mut app), "a click lights the cell it landed on");
    let click_now = std::time::Instant::now();
    assert!(app.screencast.expire(click_now + screencast::CLICK_LIT_FOR));
    assert!(!lit(&mut app), "the click highlight fades");

    assert!(run_palette_row_titled(&mut app, "View: Toggle Zen Mode"));
    let screen = draw_screen(&mut app, 120, 30);
    assert!(
        screen.contains(" View: Toggle Zen Mode   Enter  View: Toggle Zen Mode"),
        "the query typed, then Enter and what it ran:\n{screen}"
    );
    assert!(
        screen.contains(zen_hint_text()),
        "the keys sit above the Zen hint, not over it:\n{screen}"
    );
    let now = std::time::Instant::now();
    assert!(!app.screencast.expire(now));
    assert!(app.screencast.expire(now + screencast::LINGER));
    assert!(!draw_screen(&mut app, 120, 30).contains("Enter  View"));

    app.handle_key(key(
        KeyCode::F(8),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ))
    .unwrap();
    assert!(!app.screencast.is_on());
    assert_eq!(app.status, "Screencast Mode off");
    assert!(
        app.perf.status_span().is_none(),
        "Ctrl+Shift+F8 is not the performance HUD"
    );
}

/// Screencast Mode never puts a secret on screen: what is typed into a
/// masked prompt, or into the shell (sudo reads a password with echo off),
/// is left out, while the keys around it show.
#[test]
fn screencast_mode_leaves_out_typing_into_a_password_field_or_the_shell() {
    use crate::widgets::input_prompt::{InputPrompt, InputPurpose};
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.toggle_screencast_mode();
    app.input_prompt = Some(InputPrompt::new(InputPurpose::NewWorktreeLane, "Token", "").masked());
    for c in "hunter2".chars() {
        app.handle_key(key(KeyCode::Char(c), KeyModifiers::NONE))
            .unwrap();
    }
    app.handle_key(key(KeyCode::Char('q'), KeyModifiers::ALT))
        .unwrap();
    assert_eq!(
        app.input_prompt.as_ref().unwrap().value,
        "hunter2q",
        "the field took the Alt-held character as part of the secret"
    );
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(app.input_prompt.is_none(), "Esc closed the prompt");
    assert_eq!(app.screencast.row_text(200), " Esc ");

    app.focus = Pane::Terminal;
    for c in "s3cret".chars() {
        app.handle_key(key(KeyCode::Char(c), KeyModifiers::NONE))
            .unwrap();
    }
    app.handle_key(key(KeyCode::Char('c'), KeyModifiers::CONTROL))
        .unwrap();
    assert_eq!(app.screencast.row_text(200), " Esc   Ctrl+C ");
    // `Cmd+K` leads in the shell too. A second key that completes no chord
    // only ends the wait, as in VS Code, and a character is still left out:
    // it may be the start of a secret typed after a stray Cmd+K. One that
    // completes a chord is shown.
    let cmd = if cfg!(target_os = "macos") {
        "Cmd"
    } else {
        "Super"
    };
    app.handle_key(key(KeyCode::Char('k'), KeyModifiers::SUPER))
        .unwrap();
    app.handle_key(key(KeyCode::Char('?'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(
        app.screencast.row_text(200),
        format!(" Esc   Ctrl+C   {cmd}+K "),
        "the ? is left out"
    );
    assert!(
        app.status.ends_with("is not a command."),
        "the ? only ended the wait"
    );
    app.handle_key(key(KeyCode::Char('k'), KeyModifiers::SUPER))
        .unwrap();
    app.handle_key(key(KeyCode::Char('k'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(
        app.screencast.row_text(200),
        format!(" Esc   Ctrl+C   {cmd}+K   {cmd}+K K "),
        "Cmd+K K cleared the terminal"
    );

    app.focus = Pane::Editor;
    for c in "ok".chars() {
        app.handle_key(key(KeyCode::Char(c), KeyModifiers::NONE))
            .unwrap();
    }
    assert!(
        app.screencast.row_text(200).ends_with(" ok "),
        "typing in the editor shows"
    );
}

/// A click on the cell being edited keeps the edit open: nothing commits.
#[test]
fn a_click_on_the_cell_being_edited_keeps_editing() {
    let (_tmp, _p, mut app) = prices_xlsx_app();
    app.handle_sheet_key(key(KeyCode::Right, KeyModifiers::NONE));
    type_into_sheet(&mut app, "5");
    let (x, y) = sheet_cell_on_screen(&app, 0, 1);
    left_click(&mut app, x, y);
    let view = app.editor.sheet.as_ref().unwrap();
    assert!(view.editing.is_some());
    assert!(view.cell_edits.is_empty() && !app.editor.dirty);
}

/// `parse_dropped_paths` accepts single paths, user-named PNGs under temp dirs,
/// `file://` URLs, backslash-escaped spaces, quoted paths, newline- and
/// space-separated multi-file drops (including non-ASCII names), and rejects
/// plain text or nonexistent paths.
#[test]
fn parse_dropped_paths_handles_urls_escaping_quotes_multifile_and_rejects_nonpaths() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let dropped = root.join("dropped.txt");
    let temp_dir = root.join("T");
    std::fs::create_dir_all(&temp_dir).unwrap();
    let user_png = temp_dir.join("my_screenshot.png");
    let with_space = root.join("with space.txt");
    let a = root.join("a.txt");
    let b = root.join("b.txt");
    let mp3_a = root.join("02 Аленький цветочек.mp3");
    let mp3_b = root.join("03 Буратино.mp3");
    let plain = root.join("plain.txt");

    std::fs::write(&dropped, "hi").unwrap();
    std::fs::write(&user_png, b"\x89PNG\r\n\x1a\n").unwrap();
    std::fs::write(&with_space, "hi").unwrap();
    std::fs::write(&a, "1").unwrap();
    std::fs::write(&b, "2").unwrap();
    std::fs::write(&mp3_a, "x").unwrap();
    std::fs::write(&mp3_b, "y").unwrap();
    std::fs::write(&plain, "x").unwrap();

    let base = root.to_string_lossy();
    let single_cases = [
        (
            "single absolute path",
            format!("{}\n", dropped.display()),
            dropped.clone(),
        ),
        (
            "user PNG under temp dir (only iTerm2.<rand>.png is filtered)",
            format!("{}\n", user_png.display()),
            user_png.clone(),
        ),
        (
            "file:// URL with %20",
            format!("file://{base}/with%20space.txt"),
            with_space.clone(),
        ),
        (
            "backslash-escaped space",
            format!("{base}/with\\ space.txt"),
            with_space.clone(),
        ),
        (
            "double-quoted path with space",
            format!("\"{}\"", with_space.display()),
            with_space.clone(),
        ),
    ];
    for (label, payload, expected) in single_cases {
        assert_eq!(parse_dropped_paths(&payload), [expected], "{label}");
    }

    let multi_cases = [
        (
            "newline-separated multi-file drop",
            format!("{}\n{}\n", a.display(), b.display()),
            [a.clone(), b.clone()],
        ),
        (
            "space-separated iTerm2 Finder drop with backslash-escaped Cyrillic spaces",
            format!("{base}/02\\ Аленький\\ цветочек.mp3 {base}/03\\ Буратино.mp3"),
            [mp3_a.clone(), mp3_b.clone()],
        ),
        (
            "mixed unquoted and double-quoted paths",
            format!("{} \"{}\"", plain.display(), with_space.display()),
            [plain.clone(), with_space.clone()],
        ),
    ];
    for (label, payload, expected) in multi_cases {
        let parsed = parse_dropped_paths(&payload);
        assert_eq!(parsed.len(), expected.len(), "{label}: got {parsed:?}");
        for want in &expected {
            assert!(
                parsed.contains(want),
                "{label}: missing {want:?} in {parsed:?}"
            );
        }
    }

    for (label, payload) in [
        (
            "plain text is not hijacked",
            "hello world this is some text",
        ),
        (
            "nonexistent path is skipped",
            "/this/path/definitely/does/not/exist",
        ),
    ] {
        assert!(parse_dropped_paths(payload).is_empty(), "{label}");
    }
}

/// #414: `normalise_dropped_token` decodes percent-encoded UTF-8 `file://`
/// URLs without Latin-1 mojibake, preserves literal `+` and malformed `%`
/// escapes, drops invalid/truncated UTF-8 escapes, and `is_pure_path_payload`
/// separates Finder drag-drops from text pastes containing paths.
#[test]
fn dropped_token_normalisation_and_pure_path_payload_detection() {
    use std::path::PathBuf;
    for (label, input, expected) in [
        (
            "percent-encoded UTF-8",
            "file:///tmp/caf%C3%A9/%E4%B8%AD%E6%96%87.txt",
            Some("/tmp/caf\u{e9}/\u{4e2d}\u{6587}.txt"),
        ),
        (
            "literal non-ASCII in URL",
            "file:///tmp/caf\u{e9}",
            Some("/tmp/caf\u{e9}"),
        ),
        (
            "percent-encoded space",
            "file:///tmp/a%20b",
            Some("/tmp/a b"),
        ),
        ("single-quoted path", "'/tmp/x y'", Some("/tmp/x y")),
        (
            "plus is literal in file URL",
            "file:///tmp/a+b",
            Some("/tmp/a+b"),
        ),
        ("non-hex percent", "file:///tmp/a%zzb", Some("/tmp/a%zzb")),
        (
            "short trailing percent",
            "file:///tmp/a%2",
            Some("/tmp/a%2"),
        ),
        ("bare trailing percent", "file:///tmp/a%", Some("/tmp/a%")),
        ("invalid UTF-8 byte dropped", "file:///tmp/%FF", None),
        ("truncated UTF-8 lead dropped", "file:///tmp/%C3", None),
    ] {
        assert_eq!(
            super::normalise_dropped_token(input),
            expected.map(PathBuf::from),
            "{label}: {input}"
        );
    }

    for (payload, expected) in [
        ("/Users/v/Documents/foo.txt", true),
        ("/Users/v/a.txt /Users/v/b.txt", true),
        ("'/Users/v/with space.txt'", true),
        ("cat /etc/hosts", false),
        ("see /Users/v/foo.txt please", false),
        ("relative/path.txt", false),
        ("", false),
    ] {
        assert_eq!(
            super::is_pure_path_payload(payload),
            expected,
            "{payload:?}"
        );
    }
}

/// Finder drag-drops route by focused pane and active sidebar view: moving
/// into the workspace on Explorer, queueing an scp copy onto Remote Explorer
/// (or reporting no host), and pasting the path into a focused Terminal or
/// Editor even when the Remote sidebar is open.
#[test]
fn finder_drop_routes_by_focused_pane_and_sidebar_view() {
    let workspace = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let exp_src = outside.path().join("dragged.txt");
    let term_src = outside.path().join("term_dragged.txt");
    let edit_src = outside.path().join("e.txt");
    let scp_src = outside.path().join("scp_dragged.txt");
    let nohost_src = outside.path().join("nohost.txt");
    std::fs::write(&exp_src, "hello").unwrap();
    std::fs::write(&term_src, "hello").unwrap();
    std::fs::write(&edit_src, "x").unwrap();
    std::fs::write(&scp_src, "hello").unwrap();
    std::fs::write(&nohost_src, "hi").unwrap();

    let mut app = App::new(workspace.path().to_path_buf()).unwrap();

    // Explorer focused: moves the file into the workspace.
    app.focus_pane(Pane::Tree);
    app.set_sidebar_view(SidebarView::Explorer);
    app.handle_paste(&format!("{}\n", exp_src.display()));
    let dest = workspace.path().join("dragged.txt");
    assert!(dest.exists(), "file should land in the workspace");
    assert!(
        !exp_src.exists(),
        "Finder drop into Explorer must move, not copy"
    );
    assert_eq!(std::fs::read_to_string(&dest).unwrap(), "hello");

    // Remote sidebar active with a host configured: focus wins.
    app.remote.targets = vec![crate::remote::RemoteTarget {
        alias: String::from("alpha"),
        host_name: Some(String::from("alpha.example.com")),
        user: Some(String::from("vitali")),
    }];
    app.remote.selected = 0;
    app.set_sidebar_view(SidebarView::Remote);

    // Terminal focused: forwards to terminal, no scp, no editor leak.
    app.show_terminal = true;
    app.focus_pane(Pane::Terminal);
    let editor_before = app.editor.lines.clone();
    app.handle_paste(&format!("{}\n", term_src.display()));
    assert!(
        app.take_pending_scp_uploads().is_empty(),
        "terminal-focused drop must not queue an scp upload"
    );
    assert_eq!(
        app.editor.lines, editor_before,
        "terminal-focused drop must not leak the path into the editor"
    );
    assert!(
        term_src.exists(),
        "terminal drop must not move or delete source"
    );
    app.pending_terminal_paste = None;

    // Editor focused: inserts the path into the editor, no scp.
    app.focus_pane(Pane::Editor);
    app.handle_paste(&format!("{}\n", edit_src.display()));
    assert!(
        app.take_pending_scp_uploads().is_empty(),
        "editor-focused drop must not queue an scp upload"
    );
    assert!(
        app.editor.lines.iter().any(|l| l.contains("e.txt")),
        "editor-focused drop should insert the dropped path, was: {:?}",
        app.editor.lines
    );

    // Remote tree focused with target: queues an scp copy and keeps source.
    app.focus_pane(Pane::Tree);
    app.handle_paste(&format!("{}\n", scp_src.display()));
    let queued = app.take_pending_scp_uploads();
    assert_eq!(queued.len(), 1, "one scp upload should be queued");
    assert_eq!(queued[0].alias, "alpha");
    assert_eq!(queued[0].src, scp_src);
    assert!(scp_src.exists(), "scp must copy, not move");

    // Remote tree focused with no target: reports clear status, keeps source.
    app.remote.targets.clear();
    app.remote.selected = 0;
    app.handle_paste(&format!("{}\n", nohost_src.display()));
    assert!(app.take_pending_scp_uploads().is_empty());
    assert!(
        app.status.contains("no Remote Explorer host"),
        "status must explain the failure, was: {:?}",
        app.status
    );
    assert!(
        nohost_src.exists(),
        "with no host the source file must be left intact"
    );
}

/// #1585, negative: an Esc that clears a selection, a key between the two,
/// two Escapes too far apart, or Escapes typed into a terminal do not
/// leave Zen.
#[test]
fn an_esc_that_did_something_is_not_half_of_esc_esc() {
    let (_tmp, mut app) = zen_app();
    app.toggle_zen_mode();
    app.handle_key(key(KeyCode::Right, KeyModifiers::SHIFT))
        .unwrap();
    assert!(app.editor.selection.is_some(), "precondition: a selection");
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(app.editor.selection.is_none(), "the first Esc cleared it");
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(
        app.zen_mode(),
        "the Esc that cleared the selection did not count"
    );

    app.zen_esc_at = None;
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Right, KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(app.zen_mode(), "a key between the Escapes breaks the pair");

    app.zen_esc_at = None;
    let t = std::time::Instant::now();
    app.note_idle_zen_esc(t);
    app.note_idle_zen_esc(t + ZEN_ESC_WINDOW + std::time::Duration::from_millis(1));
    assert!(app.zen_mode(), "too far apart");

    app.zen_esc_at = None;
    app.focus = Pane::Terminal;
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(
        app.zen_mode(),
        "Escapes for a terminal program stay its own"
    );
}

/// Clicking an annotated span pops its note, but that branch used to
/// return before the mouse-up cleanup: the zero-area selection the
/// mouse-down planted stayed painted as a one-cell highlight and the
/// pane-drag latch stayed armed.
#[test]
fn clicking_an_annotated_span_still_clears_the_click_selection() {
    use crossterm::event::{MouseButton, MouseEventKind};
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    // A SILENT pane (#477): a child that prints nothing cannot race the grid
    // and scroll the annotation off the clicked row under load.
    app.terminals[0] = crate::widgets::terminal::PtyTerminal::new_running(
        "/bin/sh",
        &[String::from("-c"), String::from("sleep 30")],
        tmp.path(),
    )
    .unwrap();
    app.focus_pane(Pane::Terminal);
    let backend = ratatui::backend::TestBackend::new(100, 30);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    app.terminals[0].feed_bytes_for_test(b"annotated words here\r\n");
    let line = app.terminals[0]
        .find_captured_line("annotated words here", None)
        .expect("the fed text is on the grid");
    assert!(
        line >= 0,
        "with no scrollback the text sits on a viewport row, got line {line}"
    );
    let clock = app.terminals[0].scroll_clock();
    app.terminals[0].add_annotation(line, clock, 0, 15, String::from("the note"));
    let inner = app.terminals[0].last_inner;
    let (cx, cy) = (inner.x + 2, inner.y + line as u16);
    assert!(
        app.terminals[0]
            .line_text_at(cx, cy)
            .is_some_and(|(text, idx)| text.starts_with("annotated words here") && idx == 2),
        "the click must land ON the annotated text, or the popup assertion is vacuous"
    );
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), cx, cy));
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), cx, cy));
    assert!(app.hover.popup.is_some(), "the click must pop the note");
    assert!(
        app.terminals[0].selection().is_none(),
        "the zero-area click selection must not stay painted"
    );
}

/// Voice transcripts are held for one drain so a mic cancel tap arriving
/// either before the first drain or after the drain that received the
/// transcript cancels cleanly without typing, while an uncanceled transcript
/// types on the following drain.
#[test]
fn voice_transcript_cancel_timing_and_delivery() {
    let (mut app, _tmp, _f) = app_with_painted_file("x\n");
    app.focus = Pane::Editor;

    // Cancel before drain: transcript dropped, not typed.
    app.voice_handle = Some(crate::voice::VoiceHandle::finished(
        crate::voice::VoiceMsg::Transcript(String::from("hello")),
    ));
    app.toggle_voice_input();
    assert!(
        app.drain_voice(),
        "draining the canceled result must redraw"
    );
    assert_eq!(app.editor.lines[0], "x", "a canceled transcript was typed");
    assert_eq!(app.status, "Voice input canceled");
    assert!(app.voice_handle.is_none(), "the session must be over");

    // Cancel read after the drain that received the transcript still wins.
    app.voice_handle = Some(crate::voice::VoiceHandle::finished(
        crate::voice::VoiceMsg::Transcript(String::from("hello")),
    ));
    app.drain_voice();
    assert_eq!(
        app.editor.lines[0], "x",
        "typed before queued input was read"
    );
    assert!(
        app.voice_handle.is_some(),
        "the tap must still find the session"
    );
    app.toggle_voice_input();
    assert!(app.drain_voice(), "dropping the result must redraw");
    assert_eq!(app.editor.lines[0], "x", "a canceled transcript was typed");
    assert_eq!(app.status, "Voice input canceled");
    assert!(
        app.voice_handle.is_none(),
        "the tap must not start a new session"
    );

    // Control: with no cancel tap, the transcript types on the second drain.
    app.voice_handle = Some(crate::voice::VoiceHandle::finished(
        crate::voice::VoiceMsg::Transcript(String::from("hello")),
    ));
    app.drain_voice();
    assert!(app.drain_voice(), "typing the transcript must redraw");
    assert_eq!(app.editor.lines[0], "hellox");
    assert!(app.voice_handle.is_none());
}

/// #2602: a session whose reader crashed before it had a result ends, the
/// status line says so, and the next tap starts a session instead of
/// cancelling the dead one again.
#[test]
fn a_voice_session_whose_reader_crashed_ends_and_the_next_tap_starts_one() {
    let (mut app, _tmp, _f) = app_with_painted_file("x\n");
    app.focus = Pane::Editor;
    app.voice_handle = Some(crate::voice::VoiceHandle::crashed());
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(5),
        "the crashed session to end",
        || {
            app.drain_voice();
            app.voice_handle.is_none()
        },
    );
    assert_eq!(app.status, VOICE_READER_CRASHED);
    assert!(!app.voice_canceling);
    app.toggle_voice_input();
    assert_ne!(
        app.status, "Voice input canceled",
        "the tap starts a session rather than cancel the dead one"
    );
    assert!(!app.voice_canceling);
}

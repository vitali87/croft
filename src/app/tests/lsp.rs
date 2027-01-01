//! Language-server features: completion, hover, go to definition, rename,
//! code actions, formatting and diagnostics.

use super::*;

// ---- Document highlights & call / type hierarchy -----------------------------

#[test]
fn caret_move_clears_lsp_occurrence_tints_and_edits_already_did() {
    // The occurrences tick keeps a resting caret's tints and drops them the
    // moment the caret moves; a reply for the old spot must also be dropped
    // (the in-flight request is cancelled on move).
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("occ.txt");
    std::fs::write(&file, "one two\nthree\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.open_at(&file, 0, 0).unwrap();
    app.tick_occurrences(); // observe the caret's resting spot
    app.editor
        .apply_occurrences(vec![crate::lsp::manager::OccurrenceItem {
            start_line: 0,
            start_char: 0,
            end_line: 0,
            end_char: 3,
            write: false,
        }]);
    app.tick_occurrences();
    assert_eq!(
        app.editor.occurrence_count_for_test(),
        1,
        "a resting caret must keep its tints across ticks"
    );
    app.editor.cursor_col = 4;
    let changed = app.tick_occurrences();
    assert!(changed, "the clearing tick must report a redraw");
    assert_eq!(
        app.editor.occurrence_count_for_test(),
        0,
        "moving the caret must drop the old symbol's tints"
    );
}

/// #613: Cmd+K Shift+U/D fire supertypes/subtypes without closing tabs, and a
/// late call-hierarchy reply does not clobber an already open context menu.
#[test]
fn hierarchy_chords_and_late_reply_menu_guard() {
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("a.py");
    std::fs::write(&f, "class A:\n    pass\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&f).unwrap();
    assert!(app.handle_cmd_k_chord(key(KeyCode::Char('U'), KeyModifiers::SHIFT)));
    let first = app.call_hierarchy_request_id.expect("supertypes armed");
    // CSI-u hosts report Shift+D as a lowercase char with SHIFT.
    assert!(app.handle_cmd_k_chord(key(KeyCode::Char('d'), KeyModifiers::SHIFT)));
    let second = app.call_hierarchy_request_id.expect("subtypes armed");
    assert!(second > first);
    assert_eq!(
        app.editor.tab_count(),
        1,
        "the tab survived: no close arm ran"
    );

    let items = vec![(
        String::from("caller — a.rs:1"),
        MenuAction::GoToLocation {
            path: tmp.path().join("a.rs"),
            line: 0,
            col: 0,
        },
    )];
    let other = ContextMenu::flat((1, 1), items.clone(), tmp.path().to_path_buf());
    app.context_menu = Some(other);
    let menu_before = app.context_menu.as_ref().map(|m| m.items.len());
    app.present_call_hierarchy_menu(items.clone(), "incoming calls");
    assert_eq!(
        app.context_menu.as_ref().map(|m| m.items.len()),
        menu_before,
        "an open menu survives a late reply"
    );
    assert_eq!(app.status, "Call hierarchy ready, but another menu is open");

    app.context_menu = None;
    app.present_call_hierarchy_menu(items, "incoming calls");
    assert!(
        app.context_menu.is_some(),
        "a free slot presents the picker"
    );
    assert_eq!(app.status, "1 incoming calls");
}

// ---- Hover: text composition, diagnostics, caret hover, touch & scroll -------

/// `let n = compute(1);` in a `.txt` file stood up by hand, the caret at
/// `col`. No language server has the file, so the worker answers each hover
/// request with nothing; [`await_hover_reply`] waits for that answer.
fn caret_hover_app(col: usize) -> (App, tempfile::TempDir) {
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("notes.txt");
    std::fs::write(&f, "let n = compute(1);\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.path = Some(f);
    app.editor.lines = vec![String::from("let n = compute(1);")];
    app.editor.last_inner = ratatui::layout::Rect::new(0, 0, 80, 25);
    app.editor.last_gutter_width = 2;
    app.editor.cursor_col = col;
    app.focus_pane(Pane::Editor);
    (app, tmp)
}

fn answer_hover(app: &App, request_id: u64, text: &str) {
    app.lsp
        .manager
        .as_ref()
        .unwrap()
        .push_hover_for_test(crate::lsp::manager::HoverResult {
            request_id,
            text: Some(lsp_types::MarkupContent {
                kind: lsp_types::MarkupKind::PlainText,
                value: text.to_string(),
            }),
        });
}

/// Drain until the worker's answer to the pending hover request lands.
fn await_hover_reply(app: &mut App) {
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(200),
        "the LSP worker to answer the hover request",
        || app.drain_lsp_hover(),
    );
}

fn diagnose_compute(app: &mut App) {
    use crate::lsp::manager::{Diagnostic, DiagnosticSeverity};
    let path = app.editor.path.clone().unwrap();
    app.editor.apply_diagnostics(
        path,
        vec![Diagnostic {
            start_line: 0,
            start_char: 8,
            end_line: 0,
            end_char: 15,
            severity: DiagnosticSeverity::Error,
            message: String::from("cannot find function `compute` in this scope"),
            tags: Default::default(),
            code: None,
            origin: None,
        }],
    );
}

const COMPUTE_PROBLEM: &str = "Error: cannot find function `compute` in this scope";

fn app_with_long_hover() -> (
    App,
    tempfile::TempDir,
    ratatui::Terminal<ratatui::backend::TestBackend>,
) {
    let (mut app, tmp, col, row) = app_with_open_file_and_editor_cell();
    let doc = (1..=40)
        .map(|i| format!("doc line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    app.hover.popup = Some(crate::widgets::hover_popup::HoverPopup::new(
        doc,
        (col, row),
    ));
    let term = draw_terminal(&mut app, 100, 30);
    (app, tmp, term)
}

/// `format_diagnostics` labels messages with errors first, and `compose_hover`
/// stacks diagnostics above type info across all presence combinations.
#[test]
fn hover_text_formats_diagnostics_and_composes_with_type_info() {
    use crate::lsp::manager::DiagnosticSeverity;
    let diags = [
        (DiagnosticSeverity::Warning, String::from("unused variable")),
        (DiagnosticSeverity::Error, String::from("type mismatch")),
    ];
    assert_eq!(
        format_diagnostics(&diags),
        Some(String::from(
            "Error: type mismatch\n\nWarning: unused variable"
        )),
        "errors must come before warnings and each line is labelled by severity"
    );
    assert_eq!(
        format_diagnostics(&[]),
        None,
        "no diagnostics must produce no block"
    );

    // VS Code (PR microsoft/vscode#166560) renders marker hovers on top.
    for (label, diag_text, type_text, expected) in [
        (
            "both stacked with divider",
            Some("Error: type mismatch"),
            Some("const x: number"),
            Some("Error: type mismatch\n────────\nconst x: number"),
        ),
        (
            "diagnostic only",
            Some("Error: type mismatch"),
            None,
            Some("Error: type mismatch"),
        ),
        (
            "type info only",
            None,
            Some("const x: number"),
            Some("const x: number"),
        ),
        ("neither", None, None, None),
    ] {
        assert_eq!(
            compose_hover(diag_text, type_text).as_deref(),
            expected,
            "{label}"
        );
    }
}

/// Diagnostics show on punctuation synchronously without LSP and on squiggled
/// words when no language server serves the file (#1518).
#[test]
fn hover_on_punctuation_and_unserved_word_surfaces_diagnostics() {
    use crate::lsp::manager::{Diagnostic, DiagnosticSeverity};
    use ratatui::layout::Rect;
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("dot.ts");
    std::fs::write(&f, "a.b\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    // Stand the editor up directly: the `.` at char 1 is not a word, so this
    // path never depends on a language server being attached.
    app.editor.path = Some(f.clone());
    app.editor.lines = vec![String::from("a.b")];
    app.editor.last_inner = Rect::new(0, 0, 80, 25);
    app.editor.last_gutter_width = 2;
    app.editor.apply_diagnostics(
        f,
        vec![Diagnostic {
            start_line: 0,
            start_char: 1,
            end_line: 0,
            end_char: 2,
            severity: DiagnosticSeverity::Error,
            message: String::from("unexpected token"),
            tags: Default::default(),
            code: None,
            origin: None,
        }],
    );
    // text_x = x(0) + gutter(2) + 1 = 3, so cell col 4 is char 1 (the `.`).
    app.hover_at_cell(4, 0);
    let popup = app
        .hover
        .popup
        .as_ref()
        .expect("hovering a squiggle must surface a popup even without an LSP reply");
    assert_eq!(popup.lines, ["Error: unexpected token"]);

    // Pointer dwell over a squiggled word in a file no server serves.
    let (mut app, _tmp) = caret_hover_app(0);
    diagnose_compute(&mut app);
    // text_x = gutter(2) + 1, so cell col 12 is char 9, inside `compute`.
    let past = std::time::Instant::now() - HOVER_DELAY * 2;
    app.hover.dwell.on_move(past, 12, 0);
    app.poll_hover();
    assert!(app.hover.request_id.is_some());
    await_hover_reply(&mut app);
    let popup = app.hover.popup.as_ref().expect("the problem shows");
    assert_eq!(popup.lines, [COMPUTE_PROBLEM]);
}

/// #1518: keyboard Show Hover opens at the caret, falls back to diagnostics or
/// reports absence without clobbering newer status, accepts word-end positions,
/// and binds Ctrl+K Ctrl+I (Cmd+K Cmd+I on macOS) without breaking Ctrl+K I.
#[test]
fn show_hover_at_caret_handles_word_boundaries_replies_and_chords() {
    use crate::widgets::command_palette::Command;

    // Reply opens at caret anchor and dismisses on the next key.
    let (mut app, _tmp) = caret_hover_app(10);
    let caret = app
        .editor
        .cursor_screen_pos()
        .expect("the caret is on screen");
    app.run_command(Command::ShowHover);
    let id = app
        .hover
        .request_id
        .expect("a word at the caret asks the server");
    assert_eq!(app.hover.word, Some((0, 8, 15)), "about `compute`");
    await_hover_reply(&mut app);
    answer_hover(&app, id, "fn compute(x: i32) -> i32");
    assert!(app.drain_lsp_hover());
    let popup = app.hover.popup.as_ref().expect("the reply opens the popup");
    assert_eq!(popup.lines, ["fn compute(x: i32) -> i32"]);
    assert_eq!(popup.anchor, caret);
    app.handle_key(key(KeyCode::Right, KeyModifiers::NONE))
        .unwrap();
    assert!(app.hover.popup.is_none(), "the next key closes it");

    // Empty reply says there is no hover, preserves a newer status, and shows a
    // diagnostic when one covers the word.
    app.editor.cursor_col = 10;
    app.run_command(Command::ShowHover);
    assert!(app.hover.request_id.is_some(), "a word still asks");
    await_hover_reply(&mut app);
    assert!(app.hover.popup.is_none());
    assert_eq!(app.status, "No hover information at the caret");

    app.run_command(Command::ShowHover);
    app.status = String::from("Saved notes.txt");
    await_hover_reply(&mut app);
    assert_eq!(
        app.status, "Saved notes.txt",
        "empty reply leaves newer status alone"
    );

    diagnose_compute(&mut app);
    app.run_command(Command::ShowHover);
    await_hover_reply(&mut app);
    let popup = app.hover.popup.as_ref().expect("the problem shows");
    assert_eq!(popup.lines, [COMPUTE_PROBLEM]);

    // Just past `compute` (on `(`) still reads `compute`; on `=` says none.
    let (mut app, _tmp) = caret_hover_app(15);
    app.run_command(Command::ShowHover);
    assert!(app.hover.request_id.is_some());
    assert_eq!(app.hover.word, Some((0, 8, 15)));
    app.editor.cursor_col = 6;
    app.run_command(Command::ShowHover);
    assert_eq!(app.hover.request_id, None);
    assert!(app.hover.popup.is_none());
    assert_eq!(app.status, "No hover information at the caret");

    // Ctrl+K Ctrl+I (Cmd+K Cmd+I on macOS) shows hover; plain Ctrl+K I broadcasts.
    let (mut app, _tmp) = caret_hover_app(10);
    let cmd = if cfg!(target_os = "macos") {
        KeyModifiers::SUPER
    } else {
        KeyModifiers::CONTROL
    };
    assert!(app.handle_cmd_k_chord(key(KeyCode::Char('i'), cmd)));
    assert!(
        app.hover.request_id.is_some(),
        "the chord asks for the hover"
    );
    assert!(!app.pending_broadcast_enable);
    assert!(!app.status.contains("Broadcast"), "{}", app.status);
    assert!(app.handle_cmd_k_chord(key(KeyCode::Char('i'), KeyModifiers::NONE)));
    assert!(
        app.status.starts_with("Broadcast input needs"),
        "plain Ctrl+K I keeps broadcast input: {}",
        app.status
    );
}

/// Show Hover is not hijacked by an already-running pointer dwell, and a reply
/// landing after a paste over the same span is dropped via `edit_seq`.
#[test]
fn show_hover_guards_against_pointer_dwell_and_stale_paste_replies() {
    use crate::widgets::command_palette::Command;

    // Pointer resting on `let` before ShowHover must not replace the caret's ask.
    let (mut app, _tmp) = caret_hover_app(10);
    let past = std::time::Instant::now() - HOVER_DELAY * 2;
    app.hover.dwell.on_move(past, 3, 0);
    app.run_command(Command::ShowHover);
    let id = app.hover.request_id;
    let anchor = app.hover.anchor;
    app.poll_hover();
    assert_eq!(app.hover.request_id, id, "still the caret's request");
    assert_eq!(app.hover.anchor, anchor);
    assert_eq!(app.hover.word, Some((0, 8, 15)), "still about `compute`");

    // Pasting `average` over `compute` preserves the span; edit_seq rejects the reply.
    let (mut app, _tmp) = caret_hover_app(10);
    app.run_command(Command::ShowHover);
    let id = app.hover.request_id.expect("a request");
    await_hover_reply(&mut app);
    app.editor.selection = Some(crate::widgets::editor::EditorSelection {
        anchor: (0, 8),
        head: (0, 15),
    });
    app.handle_paste("average");
    assert_eq!(app.editor.lines[0], "let n = average(1);");
    assert_eq!(app.hover.request_id, Some(id), "still pending");
    answer_hover(&app, id, "fn compute(x: i32) -> i32");
    assert!(!app.drain_lsp_hover(), "the stale reply is dropped");
    assert!(app.hover.popup.is_none());
}

#[test]
fn the_swallowed_prefix_click_dismisses_the_hover_and_tab_tooltip() {
    // A gesture that matches nothing itself but is the first half of a bound
    // double takes the swallow early-return branch and must still tear down
    // hover and tab-tooltip overlays.
    use crossterm::event::{MouseButton, MouseEventKind};
    let (mut app, _tmp) = tree_app_with_keymap(
        r#"[{"key": "ctrl+double_click", "command": "quick_open", "when": "editor"}]"#,
    );
    app.hover.popup = Some(crate::widgets::hover_popup::HoverPopup::new(
        String::from("stale hover"),
        (1, 1),
    ));
    app.tab_tooltip = Some(crate::widgets::hover_popup::HoverPopup::new(
        String::from("stale tab tooltip"),
        (1, 1),
    ));

    let mut ev = mouse(
        MouseEventKind::Down(MouseButton::Left),
        app.editor.last_inner.x + 4,
        app.editor.last_inner.y + 1,
    );
    ev.modifiers = KeyModifiers::CONTROL;
    app.handle_mouse(ev);

    assert!(
        app.file_finder.is_none(),
        "the prefix click must NOT fire the bound double's command"
    );
    assert!(
        app.hover.popup.is_none(),
        "a swallowed prefix click must dismiss the hover it painted over"
    );
    assert!(app.tab_tooltip.is_none(), "and the tab tooltip with it");
}

/// Touch tap arms hover dwell across finger release, drag/scroll cancel it,
/// and a press-and-hold popup survives release until the next tap.
#[test]
fn touch_tap_drag_scroll_and_hold_hover_lifecycle() {
    use crossterm::event::{MouseButton, MouseEventKind};
    let (mut app, _tmp, col, row) = app_with_open_file_and_editor_cell();

    // Tap arms dwell and release keeps it armed.
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), col, row));
    assert_eq!(app.hover.dwell.cell(), Some((col, row)));
    assert!(
        app.hover
            .dwell
            .due(std::time::Instant::now() + HOVER_DELAY, HOVER_DELAY),
        "the tap-armed dwell must come due HOVER_DELAY after the press"
    );
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), col, row));
    assert_eq!(
        app.hover.dwell.cell(),
        Some((col, row)),
        "lifting the finger must not cancel the pending dwell"
    );

    // Drag and scroll cancel a tap-armed dwell.
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), col, row));
    app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), col + 3, row));
    assert_eq!(app.hover.dwell.cell(), None, "drag cancels dwell");
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), col, row));
    app.handle_mouse(mouse(MouseEventKind::ScrollDown, col, row));
    assert_eq!(app.hover.dwell.cell(), None, "scroll cancels dwell");

    // Press-and-hold popup survives Up, dismissed by the next Down.
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), col, row));
    app.hover.popup = Some(crate::widgets::hover_popup::HoverPopup::new(
        String::from("int"),
        (col, row),
    ));
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), col, row));
    assert!(
        app.hover.popup.is_some(),
        "releasing the press must not dismiss the popup it just summoned"
    );
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), col, row));
    assert!(
        app.hover.popup.is_none(),
        "the next tap dismisses the previous popup"
    );
}

/// #1254: moving onto a long hover keeps it open, scrolling over it scrolls its
/// viewport instead of dismissing, and scrolling outside dismisses it.
#[test]
fn long_hover_popup_scrolls_under_pointer_and_closes_outside() {
    use crossterm::event::MouseEventKind;
    let (mut app, _tmp, mut term) = app_with_long_hover();
    let area = app.hover.popup.as_ref().unwrap().last_area;
    assert!(area.height > 2, "the popup painted");
    let (x, y) = (area.x + 3, area.y + 2);

    app.handle_mouse(mouse(MouseEventKind::Moved, x, y));
    assert!(
        app.hover.popup.is_some(),
        "the pointer crossing onto the popup keeps it open"
    );

    app.handle_mouse(mouse(MouseEventKind::ScrollDown, x, y));
    let after_down = app
        .hover
        .popup
        .as_ref()
        .expect("the wheel keeps the popup open")
        .scroll;
    assert!(after_down > 0, "and scrolls it down");
    app.handle_mouse(mouse(MouseEventKind::ScrollUp, x, y));
    assert!(app.hover.popup.as_ref().unwrap().scroll < after_down);
    term.draw(|frame| app.render(frame)).unwrap();
    assert!(app.hover.popup.is_some());

    let outside_x = if area.x > 2 {
        area.x - 2
    } else {
        area.right() + 2
    };
    app.handle_mouse(mouse(MouseEventKind::ScrollDown, outside_x, area.y + 1));
    assert!(
        app.hover.popup.is_none(),
        "scrolling the editor dismisses the hover"
    );
}

// ---- Go to Definition, preview tabs, location pickers & peek -----------------

/// #1561: Go to Definition opens and focuses the target and promotes a preview
/// tab only on a successful cross-file jump; failed or same-file jumps keep it
/// as a reusable preview, and Go Back returns without closing the definition.
#[test]
fn go_to_definition_opens_target_and_promotes_preview_tab_only_on_cross_file_jump() {
    let (tmp, mut app, mc, main, mh) = preview_nav_fixture();
    app.editor.open_preview(&main).unwrap();
    assert!(app.editor.is_preview(app.editor.active_index()));

    // A failed jump leaves the preview tab as a preview.
    let gone = tmp.path().join("gone_dir");
    std::fs::create_dir(&gone).unwrap();
    app.go_to_definition(gone, 0, 0);
    assert_eq!(app.editor.path.as_deref(), Some(main.as_path()));
    assert_eq!(open_tab_paths(&app), vec![mc.clone(), main.clone()]);
    assert!(
        app.editor.is_preview(app.editor.active_index()),
        "failed jump keeps the preview"
    );

    // A same-file jump moves the caret without promoting the preview tab.
    app.go_to_definition(main.clone(), 1, 0);
    assert_eq!(app.editor.cursor_row, 1);
    assert!(app.editor.is_preview(app.editor.active_index()));
    app.editor.open_preview(&mh).unwrap();
    assert_eq!(
        open_tab_paths(&app),
        vec![mc.clone(), mh.clone()],
        "the preview slot is still reused after a same-file jump"
    );

    // Cross-file jump promotes the origin preview tab, lands caret, focuses editor.
    app.editor.open_preview(&main).unwrap();
    app.editor.cursor_row = 1;
    app.focus_pane(Pane::Tree);
    app.go_to_definition(mh.clone(), 1, 4);
    assert_eq!(app.editor.path.as_deref(), Some(mh.as_path()));
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (1, 4));
    assert!(matches!(app.focus, Pane::Editor));
    assert_eq!(
        open_tab_paths(&app),
        vec![mc.clone(), main.clone(), mh.clone()],
        "the origin file stays open"
    );
    let main_idx = open_tab_paths(&app)
        .iter()
        .position(|p| *p == main)
        .unwrap();
    assert!(
        !app.editor.is_preview(main_idx),
        "and is promoted out of preview"
    );

    app.nav_back();
    assert_eq!(app.editor.path.as_deref(), Some(main.as_path()));
    assert_eq!(app.editor.cursor_row, 1);
    assert_eq!(
        open_tab_paths(&app),
        vec![mc, main, mh],
        "Go Back does not close the definition"
    );
}

/// A tab opened through a symlink and a language server's canonical path
/// for the same file are one file: the jump stays inside the tab, so it
/// stays a preview.
#[cfg(unix)]
#[test]
fn a_definition_at_the_canonical_path_of_a_symlinked_preview_stays_a_preview() {
    let (tmp, mut app, mc, main, _mh) = preview_nav_fixture();
    let link = tmp.path().join("link.c");
    std::os::unix::fs::symlink(&main, &link).unwrap();
    app.editor.open_preview(&link).unwrap();
    app.go_to_definition(main.canonicalize().unwrap(), 1, 0);
    assert_eq!(app.editor.cursor_row, 1);
    assert_eq!(open_tab_paths(&app), vec![mc, link]);
    assert!(app.editor.is_preview(app.editor.active_index()));
}

/// #843: Go to Implementations without an open file sends nothing; location
/// pickers list workspace-relative jump items and preselect the reference under
/// the caret.
#[test]
fn location_picker_lists_implementations_and_preselects_caret_reference() {
    use crate::widgets::command_palette::Command;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.run_command(Command::GoToImplementations);
    assert!(app.implementation_request_id.is_none());

    let foo = tmp.path().join("foo.rs");
    let bar = tmp.path().join("sub").join("bar.rs");
    app.open_location_picker(
        vec![(foo.clone(), 4, 2), (bar.clone(), 0, 0)],
        "implementations",
    );
    let menu = app
        .context_menu
        .as_ref()
        .expect("multiple implementations open a picker");
    assert_eq!(menu.items.len(), 2);
    assert_eq!(menu_label(&menu.items[0]), "foo.rs:5");
    assert!(matches!(
        menu.items[0].action(),
        Some(MenuAction::GoToLocation { path, line: 4, col: 2 }) if path == &foo
    ));
    assert_eq!(
        menu_label(&menu.items[1]),
        format!("sub{}bar.rs:1", std::path::MAIN_SEPARATOR)
    );
    assert!(matches!(
        menu.items[1].action(),
        Some(MenuAction::GoToLocation { path, line: 0, col: 0 }) if path == &bar
    ));

    let a = tmp.path().join("a.rs");
    std::fs::write(&a, "let x = x + x;\nfoo(x);\n").unwrap();
    app.editor.open(&a).unwrap();
    let targets = vec![
        (a.clone(), 0, 4),
        (a.clone(), 0, 8),
        (a.clone(), 0, 12),
        (a.clone(), 1, 4),
        (tmp.path().join("b.rs"), 1, 4),
    ];
    for (label, row, col, expected) in [
        ("second x on line 1", 0, 9, 1),
        ("same file on line 2, not b.rs", 1, 4, 3),
        ("line with no reference defaults to 0", 5, 4, 0),
    ] {
        app.context_menu = None;
        app.editor.cursor_row = row;
        app.editor.cursor_col = col;
        app.open_location_picker(targets.clone(), "references");
        assert_eq!(
            app.context_menu.as_ref().unwrap().selected,
            expected,
            "{label}"
        );
    }
}

/// Peek Definition clamps excerpt windows cleanly and supports Esc cancel,
/// Enter jump, and pass-through dismissal on regular navigation keys.
#[test]
fn peek_definition_excerpt_and_popup_interactions() {
    let lines: Vec<String> = (1..=20).map(|i| format!("line-{i}")).collect();
    assert_eq!(
        {
            let (s, ex) = peek_excerpt(&lines, 10, 4, 12);
            (s, ex.len())
        },
        (6, 12),
        "centered window: 4 above, 7 below"
    );
    assert_eq!(
        {
            let (s, ex) = peek_excerpt(&lines, 1, 4, 12);
            (s, ex.len())
        },
        (0, 12),
        "top of file clamps"
    );
    assert_eq!(
        {
            let (s, ex) = peek_excerpt(&lines, 19, 4, 12);
            (s, ex.len())
        },
        (8, 12),
        "bottom of file pulls window up"
    );
    let short: Vec<String> = (1..=3).map(|i| format!("s{i}")).collect();
    assert_eq!(
        {
            let (s, ex) = peek_excerpt(&short, 1, 4, 12);
            (s, ex.len())
        },
        (0, 3),
        "short file returns whole"
    );
    assert!(peek_excerpt(&[], 0, 4, 12).1.is_empty());

    let tmp = tempfile::tempdir().unwrap();
    let other = tmp.path().join("lib.rs");
    let body: String = (1..=30)
        .map(|i| {
            if i == 15 {
                String::from("fn the_answer() -> u32 {\n")
            } else {
                format!("// filler {i}\n")
            }
        })
        .collect();
    std::fs::write(&other, &body).unwrap();
    let here = tmp.path().join("main.rs");
    std::fs::write(&here, "fn main() { the_answer(); }\n// next line\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&here).unwrap();
    app.focus_pane(Pane::Editor);

    app.open_peek_popup(other.clone(), 14, 3);
    let text = app
        .peek_popup
        .as_ref()
        .expect("peek popup opens")
        .lines
        .join("\n");
    assert!(text.starts_with("lib.rs:15"), "was {text:?}");
    assert!(text.contains("\u{25b6}15  fn the_answer"), "was {text:?}");
    assert!(text.contains("Enter jumps"), "was {text:?}");

    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(app.peek_popup.is_none() && app.peek_target.is_none());
    assert_eq!(app.editor.path.as_deref(), Some(here.as_path()));

    app.open_peek_popup(other.clone(), 14, 3);
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(app.peek_popup.is_none());
    assert_eq!(app.editor.path.as_deref(), Some(other.as_path()));
    assert_eq!(app.editor.cursor_row, 14);

    app.editor.open_pinned(&here).unwrap();
    app.editor.cursor_row = 0;
    app.open_peek_popup(other, 14, 3);
    app.handle_key(key(KeyCode::Down, KeyModifiers::NONE))
        .unwrap();
    assert!(app.peek_popup.is_none(), "a plain key dismisses the glance");
    assert_eq!(
        app.editor.cursor_row, 1,
        "and Down keeps its normal editor meaning"
    );
}

/// #616: Peek References clears stale requests when no file is open, wraps with
/// Up/Down across references, and jumps on Enter.
#[test]
fn peek_references_steps_through_matches_and_guards_no_file() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    assert!(app.editor.path.is_none());
    app.references_request_id = Some(7);
    app.peek_references_at_cursor();
    assert!(!app.references_want_peek);
    assert_eq!(app.references_request_id, None);

    let a = tmp.path().join("a.rs");
    let b = tmp.path().join("b.rs");
    std::fs::write(&a, "fn f() {}\nfn g() { f(); }\n").unwrap();
    std::fs::write(&b, "fn h() {\n    f();\n}\n").unwrap();
    app.editor.open_pinned(&a).unwrap();
    app.focus_pane(Pane::Editor);
    app.peek_refs = Some((vec![(a.clone(), 1, 9), (b.clone(), 1, 4)], 0));
    app.show_peeked_reference();
    let text = |app: &App| app.peek_popup.as_ref().expect("popup").lines.join("\n");
    assert!(text(&app).starts_with("Reference 1 of 2"), "{}", text(&app));
    assert!(text(&app).contains("a.rs:2"));

    let press = |app: &mut App, code| app.handle_key(key(code, KeyModifiers::NONE)).unwrap();
    press(&mut app, KeyCode::Down);
    assert!(text(&app).starts_with("Reference 2 of 2"));
    assert!(text(&app).contains("b.rs:2"));
    press(&mut app, KeyCode::Down);
    assert!(text(&app).starts_with("Reference 1 of 2"), "wraps");
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Enter);
    assert!(app.peek_popup.is_none() && app.peek_refs.is_none());
    assert_eq!(app.editor.path.as_deref(), Some(b.as_path()));
    assert_eq!(app.editor.cursor_row, 1);
}

// ---- Key predicates, F-key routing & non-text view guards --------------------

/// Quick Fix, Change All Occurrences, Peek References, and Go to References
/// key predicates match only their intended modifier chords.
#[test]
fn lsp_key_predicates_match_expected_modifiers() {
    for (label, mods, expected) in [
        ("Cmd+.", KeyModifiers::SUPER, true),
        ("Ctrl+.", KeyModifiers::CONTROL, true),
        ("plain .", KeyModifiers::NONE, false),
        (
            "Cmd+Shift+.",
            KeyModifiers::SUPER | KeyModifiers::SHIFT,
            false,
        ),
        ("Alt+.", KeyModifiers::ALT, false),
    ] {
        assert_eq!(
            is_quick_fix_key(key(KeyCode::Char('.'), mods)),
            expected,
            "quick fix {label}"
        );
    }
    for (label, mods, expected) in [
        ("Cmd+F2", KeyModifiers::SUPER, true),
        ("Ctrl+F2", KeyModifiers::CONTROL, true),
        ("Alt+F2", KeyModifiers::ALT, true),
        ("plain F2", KeyModifiers::NONE, false),
    ] {
        assert_eq!(
            is_change_all_occurrences_key(key(KeyCode::F(2), mods)),
            expected,
            "change all occurrences {label}"
        );
    }
    assert!(is_peek_references_key(key(
        KeyCode::F(12),
        KeyModifiers::ALT | KeyModifiers::SHIFT
    )));
    assert!(!is_peek_references_key(key(
        KeyCode::F(12),
        KeyModifiers::SHIFT
    )));
    assert!(is_go_to_references_key(key(
        KeyCode::F(12),
        KeyModifiers::SHIFT
    )));
}

/// #1618: default F12, Shift+F12, and F2 still drive definition, references,
/// and rename without a keymap, while Ctrl+F2 in a CSV grid does not edit.
#[test]
fn default_lsp_f_keys_route_to_navigation_and_rename() {
    let (mut app, tmp) = lsp_nav_app("[]");
    app.handle_key(key(KeyCode::F(12), KeyModifiers::NONE))
        .unwrap();
    assert!(app.definition_request_id.is_some(), "F12");
    app.handle_key(key(KeyCode::F(12), KeyModifiers::SHIFT))
        .unwrap();
    assert!(app.references_request_id.is_some(), "Shift+F12");
    app.handle_key(key(KeyCode::F(2), KeyModifiers::NONE))
        .unwrap();
    assert!(app.prepare_rename_request.is_some(), "F2");

    let mut app = app_with_open_file(tmp.path(), "notes.txt", "Lee\n");
    app.status.clear();
    app.handle_editor_key(key(KeyCode::F(2), KeyModifiers::NONE));
    assert!(
        app.status == "No language server for this file" || app.status == "Preparing rename…",
        "F2 went to Rename Symbol: {:?}",
        app.status
    );
    assert_eq!(app.editor.lines[0], "Lee");

    let csv = tmp.path().join("people.csv");
    std::fs::write(&csv, "id,name\n2,Lee\n").unwrap();
    app.editor.open(&csv).unwrap();
    app.handle_editor_key(key(KeyCode::F(2), KeyModifiers::CONTROL));
    assert!(
        app.editor.sheet.as_ref().unwrap().editing.is_none(),
        "Ctrl+F2 is not the grid's edit key"
    );
}

/// #916: LSP, line-editing, and cursor-align commands refuse read-only hex and
/// Markdown preview views without sending requests, dirtying tabs, or mutating
/// hidden Markdown source.
#[test]
fn text_and_lsp_commands_refuse_non_text_views_and_markdown_preview() {
    use crate::widgets::command_palette::Command;

    let (mut app, tmp) = lsp_nav_app(
        r#"[
            { "key": "ctrl+alt+d", "command": "go_to_definition" },
            { "key": "ctrl+alt+r", "command": "rename_symbol" }
        ]"#,
    );
    let bin = tmp.path().join("a.bin");
    std::fs::write(&bin, [0u8, 1, 2, 3, 4, 5, 6, 7]).unwrap();
    app.editor.hex = Some(crate::hex::HexView::open(&bin).unwrap());
    assert!(app.editor.has_non_text_view(), "precondition");
    let chord = |c| key(KeyCode::Char(c), KeyModifiers::CONTROL | KeyModifiers::ALT);

    app.handle_key(chord('d')).unwrap();
    assert!(app.definition_request_id.is_none());
    assert_eq!(app.status, "Go to Definition needs a text file");
    app.handle_key(chord('r')).unwrap();
    assert!(app.prepare_rename_request.is_none());
    assert_eq!(app.status, "Rename Symbol needs a text file");

    let align_commands = [
        Command::AlignCursors,
        Command::AlignCursorsPadFront,
        Command::AlignCursorsUsingTabs,
        Command::AlignCursorsUsingAuto,
        Command::AlignLineLastCursors,
    ];
    for cmd in [
        Command::CopyLineDown,
        Command::CopyLineUp,
        Command::MoveLineDown,
        Command::MoveLineUp,
    ]
    .into_iter()
    .chain(align_commands)
    {
        app.run_command(cmd);
        assert_eq!(app.status, format!("{} needs a text file", cmd.title()));
        assert!(!app.editor.dirty, "{cmd:?} left the preview dirty");
    }

    let md = tmp.path().join("note.md");
    std::fs::write(&md, "a = 1\nlong = 2\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&md).unwrap();
    (app.editor.cursor_row, app.editor.cursor_col) = (0, 2);
    app.editor.carets = vec![crate::widgets::editor::EditorSelection::new(1, 5)];
    app.toggle_markdown_preview();
    assert!(app.editor.markdown_preview.is_some(), "precondition");
    let before = app.editor.lines.clone();
    for cmd in align_commands {
        app.run_command(cmd);
        assert_eq!(app.status, format!("{} needs a text file", cmd.title()));
        assert_eq!(app.editor.lines, before, "{cmd:?} mutated hidden Markdown");
        assert!(!app.editor.dirty, "{cmd:?} dirtied the Markdown preview");
    }
}

// ---- Completion & signature help ---------------------------------------------

/// A buffer holding `import lo` with the caret at its end, and a sender that
/// lands completion replies where a server's do, so a test can deliver one
/// at the moment a slow server would: after the keys typed since the ask.
fn completion_reply_app() -> (
    tempfile::TempDir,
    PathBuf,
    App,
    std::sync::mpsc::Sender<crate::lsp::manager::CompletionResult>,
) {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("notes.txt");
    std::fs::write(&path, "import lo").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&path).unwrap();
    app.focus_pane(Pane::Editor);
    app.editor.cursor_row = 0;
    app.editor.cursor_col = 9;
    let tx = app
        .lsp
        .manager
        .as_mut()
        .expect("a test-built App runs a manager")
        .completion_reply_sender_for_test();
    (tmp, path, app, tx)
}

/// One completion reply for `path`, offering each of `labels`.
fn completion_reply(
    request_id: u64,
    path: &Path,
    labels: &[&str],
) -> crate::lsp::manager::CompletionResult {
    crate::lsp::manager::CompletionResult {
        request_id,
        is_incomplete: false,
        path: path.to_path_buf(),
        items: labels
            .iter()
            .map(|label| crate::lsp::CompletionItem {
                label: (*label).to_string(),
                ..Default::default()
            })
            .collect(),
    }
}

/// #1529: a reply the server marked incomplete, offering `labels`.
fn incomplete_reply(
    request_id: u64,
    path: &Path,
    labels: &[&str],
) -> crate::lsp::manager::CompletionResult {
    crate::lsp::manager::CompletionResult {
        is_incomplete: true,
        ..completion_reply(request_id, path, labels)
    }
}

/// One event-loop tick's LSP steps: the edit's `didChange`, then the re-ask
/// an incomplete list left due (#1529).
fn sync_then_reask(app: &mut App) {
    app.sync_lsp();
    app.send_due_completion_reask();
}

/// #1566: an app with `files` written and opened in order (the last one
/// active), the caret at the end of the active file's last line, drawn once
/// so a popup has somewhere to open.
fn word_completion_app(files: &[(&str, &str)]) -> (tempfile::TempDir, App) {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    for (name, text) in files {
        let path = tmp.path().join(name);
        std::fs::write(&path, text).unwrap();
        app.editor.open_pinned(&path).unwrap();
    }
    app.focus_pane(Pane::Editor);
    let row = app.editor.lines.len() - 1;
    app.editor.cursor_row = row;
    app.editor.cursor_col = app.editor.lines[row].chars().count();
    draw(&mut app, 100, 30);
    (tmp, app)
}

/// #929: [`word_completion_app`] on a Python file holding `text`, whose
/// completion server lists `triggers`. No server runs.
fn typing_completion_app(text: &str, triggers: &str) -> (tempfile::TempDir, App) {
    let (tmp, app) = word_completion_app(&[("demo.py", text)]);
    let path = app.editor.path.clone().expect("demo.py is open");
    let lsp = app
        .lsp
        .manager
        .as_ref()
        .expect("a test-built App runs a manager");
    lsp.set_completion_triggers_for_test(&path, triggers);
    (tmp, app)
}

/// What a typed key left due to ask, if anything (#929).
fn due_ask(app: &App) -> Option<CompletionTrigger> {
    app.completion.ask_due.as_ref().map(|(trigger, _)| *trigger)
}

fn popup_labels(app: &App) -> Vec<String> {
    app.completion.popup.as_ref().map_or_else(Vec::new, |p| {
        p.visible_indices()
            .iter()
            .map(|&i| p.items[i].label.clone())
            .collect()
    })
}

/// #349, #928: accepting a completion shifts ranges for edits since the ask,
/// applies same-row and top-of-file auto-imports (with or without `text_edit`),
/// replaces `.` with `?.foo` or suffixes past the caret, marks provenance
/// Generated, and groups each accept into one undo step.
#[test]
fn completion_accept_applies_text_edits_auto_imports_and_undo() {
    use crate::widgets::editor::TextSpanEdit;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    // Requested at `abc|)`, then one Backspace: `ab|)`.
    app.editor.lines = vec![String::from("ab)")];
    (app.editor.cursor_row, app.editor.cursor_col) = (0, 2);
    app.completion.origin = Some((0, 3));
    let item = crate::lsp::CompletionItem {
        label: String::from("abcdef"),
        text_edit: Some(TextSpanEdit {
            start: (0, 0),
            end: (0, 3),
            new_text: String::from("abcdef"),
            utf16: true,
        }),
        ..Default::default()
    };
    assert!(app.accept_completion_edit(&item));
    assert_eq!(app.editor.lines, ["abcdef)"]);
    assert_eq!(app.editor.cursor_col, 6);

    // Same-row additional edit lands where meant, credited Generated, one undo step.
    app.editor.lines = vec![String::from("x = fo; y"), String::from("z")];
    app.editor.provenance = crate::provenance::Provenance::new();
    (app.editor.cursor_row, app.editor.cursor_col) = (0, 6);
    app.completion.origin = Some((0, 6));
    let before = app.editor.lines.clone();
    let item = crate::lsp::CompletionItem {
        label: String::from("foobar"),
        text_edit: Some(TextSpanEdit {
            start: (0, 4),
            end: (0, 6),
            new_text: String::from("foobar"),
            utf16: true,
        }),
        additional_edits: vec![TextSpanEdit {
            start: (0, 9),
            end: (0, 9),
            new_text: String::from("Z"),
            utf16: true,
        }],
        ..Default::default()
    };
    assert!(app.accept_completion_edit(&item));
    assert_eq!(app.editor.lines[0], "x = foobar; yZ");
    assert_eq!(app.editor.cursor_col, 10);
    assert_eq!(
        app.editor.provenance.seat(0),
        Some(&crate::provenance::Seat::Generated)
    );
    app.editor.undo();
    assert_eq!(app.editor.lines, before, "one accept is one undo step");

    // TypeScript `?.foo` replaces `.` before the typed `f` + top-of-file auto-import.
    app.completion.origin = None;
    app.editor.lines = vec![String::from("a.f")];
    (app.editor.cursor_row, app.editor.cursor_col) = (0, 3);
    let item = crate::lsp::CompletionItem {
        label: String::from("foo"),
        text_edit: Some(TextSpanEdit {
            start: (0, 1),
            end: (0, 2),
            new_text: String::from("?.foo"),
            utf16: true,
        }),
        additional_edits: vec![TextSpanEdit {
            start: (0, 0),
            end: (0, 0),
            new_text: String::from("import { x } from 'x';\n"),
            utf16: true,
        }],
        ..Default::default()
    };
    assert!(app.accept_completion_edit(&item));
    assert_eq!(app.editor.lines, ["import { x } from 'x';", "a?.foo"]);
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (1, 6));

    // A range extending past the caret replaces the suffix it covers.
    app.editor.lines = vec![String::from("fooBar")];
    (app.editor.cursor_row, app.editor.cursor_col) = (0, 3);
    let item = crate::lsp::CompletionItem {
        label: String::from("baz"),
        text_edit: Some(TextSpanEdit {
            start: (0, 0),
            end: (0, 6),
            new_text: String::from("baz"),
            utf16: true,
        }),
        ..Default::default()
    };
    assert!(app.accept_completion_edit(&item));
    assert_eq!(app.editor.lines, ["baz"]);

    // Bare `insert_text` without `text_edit` still applies its auto-import in one undo.
    app.editor.lines = vec![String::from("import os"), String::from("s = Sessi")];
    (app.editor.cursor_row, app.editor.cursor_col) = (1, 9);
    let item = crate::lsp::CompletionItem {
        label: String::from("Session"),
        insert_text: Some(String::from("Session")),
        additional_edits: vec![TextSpanEdit {
            start: (1, 0),
            end: (1, 0),
            new_text: String::from("from requests import Session\n"),
            utf16: true,
        }],
        ..Default::default()
    };
    assert!(app.accept_completion_edit(&item));
    let import = "from requests import Session";
    assert_eq!(app.editor.lines, ["import os", import, "s = Session"]);
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (2, 11));
    assert!(app.editor.undo());
    assert_eq!(app.editor.lines, ["import os", "s = Sessi"]);
}

/// Snippet completions expand with live tab stops both via `text_edit` plus
/// `additional_edits` and via user snippet popup items.
#[test]
fn completion_accept_expands_snippets_with_and_without_text_edit() {
    use crate::widgets::editor::TextSpanEdit;
    let tmp = tempfile::tempdir().unwrap();

    // Snippet with `text_edit` replacing `.` and an auto-import.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.lines = vec![String::from("a.f")];
    (app.editor.cursor_row, app.editor.cursor_col) = (0, 3);
    let item = crate::lsp::CompletionItem {
        label: String::from("foo"),
        is_snippet: true,
        text_edit: Some(TextSpanEdit {
            start: (0, 1),
            end: (0, 3),
            new_text: String::from("?.foo(${1:x})$0"),
            utf16: true,
        }),
        additional_edits: vec![TextSpanEdit {
            start: (0, 0),
            end: (0, 0),
            new_text: String::from("use x;\n"),
            utf16: true,
        }],
        ..Default::default()
    };
    assert!(app.accept_completion_edit(&item));
    assert_eq!(app.editor.lines, ["use x;", "a?.foo(x)"]);
    assert_eq!(app.editor.cursor_row, 1);
    assert!(app.editor.snippet_active(), "tab stops are live");

    // User snippet item accepted via Enter in the completion popup.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.insert_str("log");
    let item = super::snippet_completion_item(&crate::snippets::Snippet {
        prefix: "log".into(),
        body: "console.log($1)".into(),
        scope: vec![],
    });
    app.completion.popup = Some(crate::widgets::completion_popup::CompletionPopup::new(
        vec![item],
        "log".into(),
        (0, 0),
        std::path::PathBuf::new(),
        1,
    ));
    app.handle_completion_popup_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(app.editor.lines[app.editor.cursor_row], "console.log()");
    assert_eq!(
        app.editor.cursor_col, 12,
        "the typed prefix is replaced and the caret lands at $1"
    );
}

/// TypeScript on a possibly-undefined object: vtsls's member items replace
/// the `.` with `?.`, so their filter text starts at the dot. Typing a
/// letter filtered them on the bare word and hid every member (#1472).
#[test]
fn optional_members_survive_the_first_typed_letter() {
    use crate::lsp::manager::CompletionResult;
    use crate::widgets::editor::TextSpanEdit;
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("opt.ts");
    std::fs::write(&path, "user.n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&path).unwrap();
    app.focus_pane(Pane::Editor);
    app.editor.cursor_row = 0;
    app.editor.cursor_col = 6;
    app.completion.request_id = Some(1);
    app.completion.origin = Some((0, 6));
    draw(&mut app, 100, 30);
    let member = |name: &str| crate::lsp::CompletionItem {
        label: name.to_string(),
        filter_text: Some(format!(".?.{name}")),
        text_edit: Some(TextSpanEdit {
            start: (0, 4),
            end: (0, 6),
            new_text: format!("?.{name}"),
            utf16: true,
        }),
        ..Default::default()
    };
    assert!(app.apply_completion_result(CompletionResult {
        request_id: 1,
        is_incomplete: false,
        path: path.clone(),
        items: vec![member("email"), member("name")],
    }));
    let popup = app.completion.popup.as_ref().expect("the popup opens");
    assert_eq!(
        popup.selected_item().map(|i| i.label.as_str()),
        Some("name"),
        "status: {}",
        app.status
    );
    // Typing on narrows it the same way, and Backspace widens it again.
    app.handle_key(key(KeyCode::Char('a'), KeyModifiers::NONE))
        .unwrap();
    let popup = app
        .completion
        .popup
        .as_ref()
        .expect("still open after `na`");
    assert_eq!(popup.visible_indices().len(), 1);
    app.handle_key(key(KeyCode::Backspace, KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Backspace, KeyModifiers::NONE))
        .unwrap();
    let popup = app.completion.popup.as_ref().expect("still open after `.`");
    assert_eq!(popup.visible_indices().len(), 2);
    // Enter takes the server's edit: the `.` becomes `?.`.
    app.handle_key(key(KeyCode::Char('n'), KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.lines, ["user?.name"]);
}

/// #1531: a signature request triggered by typing precedes the next tick.
/// At request time ty needs to see the opening parenthesis or comma.
#[test]
fn signature_help_sends_the_triggering_edit_before_the_next_tick() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "example.py", "max");
    app.focus_pane(Pane::Editor);
    app.editor.cursor_col = 3;
    app.sync_lsp();
    let path = app.editor.path.clone().unwrap();
    for (ch, expected) in [('(', "max("), (',', "max(,")] {
        app.handle_key(key(KeyCode::Char(ch), KeyModifiers::NONE))
            .unwrap();
        assert!(app.signature_help_request_id.is_some());
        let current = app
            .lsp
            .manager
            .as_ref()
            .unwrap()
            .synced_text_for_test(&path)
            .unwrap();
        assert!(current.starts_with(expected), "{current}");
    }
}

/// #1531: overload keys don't move a line or the caret. When both
/// popups are open, completion keeps the unmodified arrows.
#[test]
fn signature_help_cycles_overloads_and_shares_arrows_with_completion() {
    use crate::lsp::manager::SignatureInfo;
    use crate::widgets::{
        completion_popup::CompletionPopup, signature_help_popup::SignatureHelpPopup,
    };
    let (_tmp, path, mut app, _tx) = completion_reply_app();
    let before = app.editor.lines.clone();
    let cursor = (app.editor.cursor_row, app.editor.cursor_col);
    let sigs = ["sum(a)", "sum(a,b)"].map(|label| SignatureInfo {
        label: label.into(),
        ..Default::default()
    });
    app.signature_help_popup = Some(SignatureHelpPopup::new(
        sigs.into(),
        0,
        (0, 0),
        path.clone(),
        1,
    ));
    let active = |app: &App| app.signature_help_popup.as_ref().unwrap().active_signature;
    app.handle_key(key(KeyCode::Down, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(active(&app), 1);
    app.completion.popup = Some(CompletionPopup::new(
        completion_reply(2, &path, &["load", "look"]).items,
        "lo".into(),
        (0, 0),
        path,
        2,
    ));
    app.handle_key(key(KeyCode::Down, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.completion.popup.as_ref().unwrap().selected, 1);
    assert_eq!(active(&app), 1);
    app.handle_key(key(KeyCode::Up, KeyModifiers::ALT)).unwrap();
    assert_eq!(active(&app), 0);
    assert_eq!(app.completion.popup.as_ref().unwrap().selected, 1);
    assert_eq!(app.editor.lines, before);
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), cursor);
}

/// #1528: the displayed and accepted row follow the server rank. A
/// deprecated first item in the raw reply must not win Enter or undo.
#[test]
fn completion_accept_uses_the_ranked_row() {
    let (_tmp, path, mut app, tx) = completion_reply_app();
    app.trigger_completion();
    let request = app.completion.request_id.unwrap();
    draw(&mut app, 100, 30);
    let mut reply = completion_reply(request, &path, &["load_old", "load_more", "load"]);
    reply.items[0].deprecated = true;
    reply.items[1].sort_text = Some("102".into());
    reply.items[2].sort_text = Some("101".into());
    tx.send(reply).unwrap();
    assert!(app.drain_lsp_completion());
    assert_eq!(popup_labels(&app), ["load", "load_more", "load_old"]);
    let original = app.editor.lines.clone();
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(app.editor.lines[0].ends_with("load"));
    app.editor.undo();
    assert_eq!(app.editor.lines, original);
}

/// #1529: an incomplete completion list keeps matching items while re-asking,
/// drops stale replies by id, keeps re-asking after being temporarily emptied,
/// and waits to coalesce keystrokes until `send_due_completion_reask`.
#[test]
fn incomplete_completion_list_reasks_coalesces_and_drops_stale_replies() {
    // Keeps matching items while re-asking and drops a stale reply by id.
    let (_tmp, path, mut app, tx) = completion_reply_app();
    app.trigger_completion();
    let first = app.completion.request_id.expect("the ask went out");
    draw(&mut app, 100, 30);
    tx.send(incomplete_reply(first, &path, &["load", "local"]))
        .unwrap();
    assert!(app.drain_lsp_completion());
    app.handle_key(key(KeyCode::Char('c'), KeyModifiers::NONE))
        .unwrap();
    let popup = app
        .completion
        .popup
        .as_ref()
        .expect("`local` still matches");
    assert_eq!(popup.visible_indices().len(), 1);
    sync_then_reask(&mut app);
    tx.send(incomplete_reply(first, &path, &["stale"])).unwrap();
    assert!(!app.drain_lsp_completion(), "stale id dropped");
    assert_ne!(app.completion.request_id.unwrap(), first);

    // Emptied incomplete list closes the popup but keeps the session and
    // re-asks on subsequent keystrokes until the new reply lands.
    let (_tmp, path, mut app, tx) = completion_reply_app();
    app.trigger_completion();
    let first = app.completion.request_id.unwrap();
    draw(&mut app, 100, 30);
    tx.send(incomplete_reply(first, &path, &["load", "local"]))
        .unwrap();
    app.drain_lsp_completion();
    app.handle_key(key(KeyCode::Char('x'), KeyModifiers::NONE))
        .unwrap();
    assert!(app.completion.popup.is_none(), "nothing matches `lox`");
    sync_then_reask(&mut app);
    let second = app.completion.request_id.expect("re-asked for `lox`");
    assert_ne!(second, first);
    app.handle_key(key(KeyCode::Char('o'), KeyModifiers::NONE))
        .unwrap();
    sync_then_reask(&mut app);
    let third = app.completion.request_id.expect("re-asked for `loxo`");
    assert_ne!(third, second, "a keystroke with no popup still re-asks");
    draw(&mut app, 100, 30);
    tx.send(incomplete_reply(third, &path, &["loxodrome"]))
        .unwrap();
    assert!(app.drain_lsp_completion());
    let popup = app.completion.popup.as_ref().expect("the new list opens");
    assert_eq!(popup.prefix, "loxo");
    assert_eq!(popup_labels(&app), ["loxodrome"]);

    // Multiple keystrokes before sync coalesce into one due re-ask.
    let (_tmp, path, mut app, tx) = completion_reply_app();
    app.trigger_completion();
    let first = app.completion.request_id.unwrap();
    draw(&mut app, 100, 30);
    tx.send(incomplete_reply(first, &path, &["load"])).unwrap();
    app.drain_lsp_completion();
    app.handle_key(key(KeyCode::Char('x'), KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Char('o'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(
        app.completion.request_id,
        Some(first),
        "no request goes out from the key handler"
    );
    app.send_due_completion_reask();
    let again = app.completion.request_id.unwrap();
    assert_ne!(again, first, "one re-ask covers both keystrokes");
    app.send_due_completion_reask();
    assert_eq!(
        app.completion.request_id,
        Some(again),
        "nothing more is due"
    );
}

/// #1529 negatives: a complete list only filters locally without re-asking, and
/// leaving the word with a space ends an incomplete session.
#[test]
fn complete_list_filters_only_and_leaving_word_ends_incomplete_session() {
    let (_tmp, path, mut app, tx) = completion_reply_app();
    app.trigger_completion();
    let first = app.completion.request_id.unwrap();
    draw(&mut app, 100, 30);
    tx.send(completion_reply(first, &path, &["load", "local"]))
        .unwrap();
    app.drain_lsp_completion();
    app.handle_key(key(KeyCode::Char('a'), KeyModifiers::NONE))
        .unwrap();
    sync_then_reask(&mut app);
    assert_eq!(app.completion.request_id, Some(first), "no re-ask");
    assert!(app.completion.popup.is_some());
    app.handle_key(key(KeyCode::Char('x'), KeyModifiers::NONE))
        .unwrap();
    assert!(app.completion.popup.is_none(), "nothing matches `loax`");
    assert_eq!(app.completion.request_id, None);

    let (_tmp, path, mut app, tx) = completion_reply_app();
    app.trigger_completion();
    let first = app.completion.request_id.unwrap();
    draw(&mut app, 100, 30);
    tx.send(incomplete_reply(first, &path, &["load"])).unwrap();
    app.drain_lsp_completion();
    app.handle_key(key(KeyCode::Char(' '), KeyModifiers::NONE))
        .unwrap();
    sync_then_reask(&mut app);
    assert!(app.completion.popup.is_none());
    assert_eq!(app.completion.request_id, None);
}

/// #929: quick suggestions open on the first letter of a code word after sync,
/// filter thereafter, respect Esc, stay out of comments/strings/numbers/mid-word,
/// and leave only trigger characters when disabled.
#[test]
fn quick_suggestions_trigger_on_code_words_only() {
    let (_tmp, mut app) = typing_completion_app("x = ", ".");
    let path = app.editor.path.clone().unwrap();
    type_keys(&mut app, "p");
    assert_eq!(due_ask(&app), Some(CompletionTrigger::Invoked));
    assert_eq!(app.completion.request_id, None, "asked after the sync");
    type_keys(&mut app, "ri");
    app.send_due_completion_ask();
    let id = app.completion.request_id.expect("one ask for the word");
    app.apply_completion_result(completion_reply(id, &path, &["print", "property"]));
    assert_eq!(popup_labels(&app), ["print"]);
    type_keys(&mut app, "n");
    assert_eq!(due_ask(&app), None, "a later letter only filters");
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    type_keys(&mut app, "t");
    assert_eq!(
        (due_ask(&app), app.completion.popup.is_none()),
        (None, true)
    );

    for (text, typed) in [("x = 1  # ", "p"), ("x = '", "p"), ("x = ", "1")] {
        let (_tmp, mut app) = typing_completion_app(text, ".");
        type_keys(&mut app, typed);
        assert_eq!(due_ask(&app), None, "{text}{typed}");
    }
    let (_tmp, mut app) = typing_completion_app("x = ab", ".");
    app.editor.cursor_col = 4;
    type_keys(&mut app, "p");
    assert_eq!(due_ask(&app), None, "the middle of a word");
    app.quick_suggestions = false;
    app.editor.cursor_col = 7;
    type_keys(&mut app, " os");
    assert_eq!(due_ask(&app), None);
    type_keys(&mut app, ".");
    assert_eq!(due_ask(&app), Some(CompletionTrigger::Character('.')));
}

/// #929: a character the server lists in `triggerCharacters` asks it, the
/// list open or not; one it does not list asks nothing (`.` was the only
/// trigger, whatever the server said). A key that takes the caret off the
/// typed character first drops the ask, and an ask that opened by itself
/// says nothing when nothing matches.
#[test]
fn the_server_s_trigger_characters_open_completion() {
    let (_tmp, mut app) = typing_completion_app("import os", ".");
    let path = app.editor.path.clone().unwrap();
    app.trigger_completion();
    let id = app.completion.request_id.unwrap();
    app.apply_completion_result(completion_reply(id, &path, &["os"]));
    type_keys(&mut app, ".");
    assert_eq!(due_ask(&app), Some(CompletionTrigger::Character('.')));
    app.send_due_completion_ask();
    let id = app.completion.request_id.expect("the trigger asked");
    type_keys(&mut app, "zz");
    app.apply_completion_result(completion_reply(id, &path, &["path"]));
    assert!(app.completion.popup.is_none());
    assert!(
        !app.status.contains("No completions match"),
        "{}",
        app.status
    );
    type_keys(&mut app, ".");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    app.send_due_completion_ask();
    assert_eq!(app.completion.request_id, None, "the caret left the line");

    let (_tmp, mut app) = typing_completion_app("x = os", "/");
    type_keys(&mut app, ".");
    assert_eq!(due_ask(&app), None);
    type_keys(&mut app, "/");
    assert_eq!(due_ask(&app), Some(CompletionTrigger::Character('/')));
}

/// #1566: word suggestions complete plain-text and Makefile symbols, respect
/// document-scope settings (including other split groups and `Off`), report
/// empty results, and stay closed on a typed `.`.
#[test]
fn word_suggestions_complete_in_unserved_files_and_honor_modes_and_splits() {
    use crate::word_suggest::WordSuggestions;

    // Ctrl+Space completes in plain text.
    let (_tmp, mut app) = word_completion_app(&[("notes.txt", "configuration loader\nconfigu")]);
    app.handle_key(key(KeyCode::Char(' '), KeyModifiers::CONTROL))
        .unwrap();
    assert_eq!(
        popup_labels(&app),
        ["configuration"],
        "not `configu` itself"
    );
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.lines, ["configuration loader", "configuration"]);

    // Makefile variable completes from its definition.
    let (_tmp, mut app) = word_completion_app(&[(
        "Makefile",
        "BUILD_DIRECTORY := out\n\nall:\n\tmkdir -p $(BUILD_DIRECTORY)\n\techo $(BUI",
    )]);
    app.trigger_completion();
    assert_eq!(popup_labels(&app), ["BUILD_DIRECTORY"]);
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.lines[4], "\techo $(BUILD_DIRECTORY");

    // WordSuggestions modes across open documents; `Off` does not say "No suggestions".
    let (_tmp, mut app) = word_completion_app(&[
        ("animals.txt", "elephant"),
        ("lift.py", "elevator = 1\n"),
        ("todo.txt", "elegant\nele"),
    ]);
    let mut offered = |mode| {
        app.word_suggestions = mode;
        app.completion.popup = None;
        app.status.clear();
        app.trigger_completion();
        popup_labels(&app)
    };
    assert_eq!(
        offered(WordSuggestions::MatchingDocuments),
        ["elegant", "elephant"],
        "matching language only"
    );
    assert_eq!(offered(WordSuggestions::CurrentDocument), ["elegant"]);
    assert_eq!(
        offered(WordSuggestions::AllDocuments),
        ["elegant", "elephant", "elevator"]
    );
    assert!(offered(WordSuggestions::Off).is_empty());
    assert_ne!(app.status, "No suggestions");

    // No matching word says so; typing `.` in plain text does not open word list.
    let (_tmp, mut app) = word_completion_app(&[("notes.txt", "alpha\nzz")]);
    app.trigger_completion();
    assert!(app.completion.popup.is_none());
    assert_eq!(app.status, "No suggestions");

    let (_tmp, mut app) = word_completion_app(&[("notes.txt", "configuration\nconfig")]);
    app.handle_key(key(KeyCode::Char('.'), KeyModifiers::NONE))
        .unwrap();
    assert!(app.completion.popup.is_none());
    assert_eq!(app.editor.lines[1], "config.");

    // Documents open only in another split group still contribute words.
    let (tmp, mut app) = word_completion_app(&[("animals.txt", "elephant")]);
    app.split_editor();
    let todo = tmp.path().join("todo.txt");
    std::fs::write(&todo, "elegant\nele").unwrap();
    app.editor.open_pinned(&todo).unwrap();
    let active = app.editor.active_index();
    app.editor.close_others(active);
    assert!(
        app.editor
            .editors
            .iter()
            .all(|e| e.path.as_deref() == Some(todo.as_path())),
        "animals.txt is open only in the other group"
    );
    (app.editor.cursor_row, app.editor.cursor_col) = (1, 3);
    app.focus_pane(Pane::Editor);
    draw(&mut app, 100, 30);
    app.trigger_completion();
    assert_eq!(popup_labels(&app), ["elegant", "elephant"]);
}

/// Word suggestions wait for a registered server (not mixing its items with
/// words, falling back on empty), and when shown early for an unserved file
/// preserve selection across an empty reply and yield to a non-empty late list.
#[test]
fn word_suggestions_defer_to_and_fallback_from_lsp_servers() {
    // Registered server: waits for reply; non-empty list is not mixed with words.
    let (_tmp, mut app) = word_completion_app(&[("notes.txt", "load_words\nlo")]);
    let path = app.editor.path.clone().unwrap();
    let lsp = app.lsp.manager.as_mut().unwrap();
    let tx = lsp.completion_reply_sender_for_test();
    lsp.set_document_servers_for_test(&path, &["srv"]);
    app.trigger_completion();
    assert!(
        app.completion.popup.is_none(),
        "a file a server has waits for the server's answer"
    );
    let id = app.completion.request_id.expect("the server was asked");
    tx.send(completion_reply(id, &path, &["load_from_server"]))
        .unwrap();
    assert!(app.drain_lsp_completion());
    assert_eq!(popup_labels(&app), ["load_from_server"]);

    // Registered server with empty reply falls back to buffer words.
    let (_tmp, mut app) = word_completion_app(&[("notes.txt", "load_words\nlo")]);
    let path = app.editor.path.clone().unwrap();
    let lsp = app.lsp.manager.as_mut().unwrap();
    let tx = lsp.completion_reply_sender_for_test();
    lsp.set_document_servers_for_test(&path, &["srv"]);
    app.trigger_completion();
    let id = app.completion.request_id.unwrap();
    tx.send(completion_reply(id, &path, &[])).unwrap();
    assert!(app.drain_lsp_completion());
    assert_eq!(popup_labels(&app), ["load_words"]);

    // No server attached yet: words open immediately; empty reply keeps selection,
    // non-empty late list replaces them.
    let (_tmp, mut app) = word_completion_app(&[("notes.txt", "load_a load_b\nlo")]);
    let path = app.editor.path.clone().unwrap();
    let tx = app
        .lsp
        .manager
        .as_mut()
        .unwrap()
        .completion_reply_sender_for_test();
    app.trigger_completion();
    assert_eq!(popup_labels(&app), ["load_a", "load_b"]);
    app.handle_key(key(KeyCode::Down, KeyModifiers::NONE))
        .unwrap();
    let id = app.completion.request_id.unwrap();
    tx.send(completion_reply(id, &path, &[])).unwrap();
    app.drain_lsp_completion();
    assert_eq!(app.completion.popup.as_ref().unwrap().selected, 1);
    tx.send(completion_reply(id, &path, &["load_server"]))
        .unwrap();
    assert!(app.drain_lsp_completion());
    assert_eq!(popup_labels(&app), ["load_server"]);
}

/// #916: chords bound to `trigger_suggest` and `trigger_parameter_hints` open
/// completion and arm signature help anchored at the caret.
#[test]
fn keymap_chords_trigger_suggest_and_parameter_hints() {
    let (_tmp, mut app) = word_completion_app(&[("notes.txt", "configuration loader\nconfigu")]);
    app.keymap =
        crate::keymap::Keymap::from_json(r#"[{"key": "alt+/", "command": "trigger_suggest"}]"#);
    app.handle_key(key(KeyCode::Char('/'), KeyModifiers::ALT))
        .unwrap();
    assert_eq!(popup_labels(&app), ["configuration"]);

    let (_tmp, mut app) = word_completion_app(&[("notes.txt", "call(")]);
    app.keymap = crate::keymap::Keymap::from_json(
        r#"[{"key": "alt+,", "command": "trigger_parameter_hints"}]"#,
    );
    assert!(app.signature_help_request_id.is_none());
    app.handle_key(key(KeyCode::Char(','), KeyModifiers::ALT))
        .unwrap();
    assert!(app.signature_help_request_id.is_some());
    assert_eq!(
        app.signature_help_anchor,
        Some((0, 5, app.editor.edit_seq)),
        "anchored at the caret, with nothing typed"
    );
}

/// #842: a completion reply opens only while the caret stays in the word it was
/// asked for (including unmoved, ASCII, and non-ASCII `_` chars), and is
/// dropped after Enter, Backspace left of origin, a space, or a buffer mismatch.
#[test]
fn late_completion_reply_opens_only_while_caret_stays_in_word() {
    // Unmoved caret opens normally.
    let (_tmp, path, mut app, tx) = completion_reply_app();
    app.trigger_completion();
    let id = app.completion.request_id.expect("the ask went out");
    draw(&mut app, 100, 30);
    tx.send(completion_reply(id, &path, &["load"])).unwrap();
    assert!(app.drain_lsp_completion());
    assert_eq!(
        app.completion.popup.as_ref().map(|p| p.prefix.as_str()),
        Some("lo")
    );

    // ASCII or non-ASCII + `_` word characters typed since still open the popup.
    for (typed, offer, expected_prefix) in [("a", "load", "loa"), ("ö_", "loö_value", "loö_")] {
        let (_tmp, path, mut app, tx) = completion_reply_app();
        app.trigger_completion();
        let id = app.completion.request_id.expect("the ask went out");
        for c in typed.chars() {
            app.handle_key(key(KeyCode::Char(c), KeyModifiers::NONE))
                .unwrap();
        }
        draw(&mut app, 100, 30);
        tx.send(completion_reply(id, &path, &[offer])).unwrap();
        assert!(app.drain_lsp_completion(), "typed {typed:?}");
        assert_eq!(
            app.completion.popup.as_ref().map(|p| p.prefix.as_str()),
            Some(expected_prefix),
            "typed {typed:?}"
        );
    }

    // Backspace left of origin, Space, and wrong buffer path all drop the reply.
    for (label, action) in [
        ("backspace left of origin", Some(KeyCode::Backspace)),
        ("space leaves word", Some(KeyCode::Char(' '))),
        ("reply for another buffer", None),
    ] {
        let (tmp, path, mut app, tx) = completion_reply_app();
        app.trigger_completion();
        let id = app.completion.request_id.expect("the ask went out");
        let reply_path = if let Some(code) = action {
            app.handle_key(key(code, KeyModifiers::NONE)).unwrap();
            path
        } else {
            tmp.path().join("other.txt")
        };
        draw(&mut app, 100, 30);
        tx.send(completion_reply(id, &reply_path, &["load"]))
            .unwrap();
        assert!(!app.drain_lsp_completion(), "{label}");
        assert!(app.completion.popup.is_none(), "{label}");
    }

    // Reply landing after Enter does not open on the new line, so the next Enter
    // breaks the line rather than accepting `load`.
    let (_tmp, path, mut app, tx) = completion_reply_app();
    app.trigger_completion();
    let id = app.completion.request_id.expect("the ask went out");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    draw(&mut app, 100, 30);
    tx.send(completion_reply(id, &path, &["load"])).unwrap();
    assert!(!app.drain_lsp_completion());
    assert!(app.completion.popup.is_none(), "no popup on the next line");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(
        app.editor.lines,
        ["import lo", "", ""],
        "the second Enter breaks the line"
    );
}

/// Guard (#842): a stale reply (an earlier request's id) is skipped without
/// cancelling the request still pending, so the fresh reply behind it opens.
/// Dropping a reply clears the pending id only when the caret left the word
/// it was asked for; a stale id must not reach that path first.
#[test]
fn a_stale_completion_reply_does_not_cancel_the_pending_one() {
    let (_tmp, path, mut app, tx) = completion_reply_app();
    app.trigger_completion();
    let stale = app.completion.request_id.expect("the first ask went out");
    app.trigger_completion();
    let fresh = app.completion.request_id.expect("the second ask went out");
    assert_ne!(stale, fresh);
    draw(&mut app, 100, 30);
    tx.send(completion_reply(stale, &path, &["lost"])).unwrap();
    tx.send(completion_reply(fresh, &path, &["load"])).unwrap();
    assert!(app.drain_lsp_completion());
    let popup = app
        .completion
        .popup
        .as_ref()
        .expect("the fresh reply opens");
    assert_eq!(popup.request_id, fresh);
    assert_eq!(
        popup
            .items
            .iter()
            .map(|i| i.label.as_str())
            .collect::<Vec<_>>(),
        ["load"]
    );
}

/// #928: lazy `completionItem/resolve` joins the accept's undo step when
/// undisturbed, takes its own step after further typing, is dropped if the
/// accept was undone, and shifts live snippet tab stops down with their text.
#[test]
fn accepted_completion_resolves_auto_import_and_shifts_live_snippets() {
    let import = "from shelf import load";
    let accept = |snippet: bool| {
        let (tmp, path, mut app, tx) = completion_reply_app();
        app.trigger_completion();
        let request_id = app.completion.request_id.unwrap();
        draw(&mut app, 100, 30);
        tx.send(completion_reply(request_id, &path, &["load"]))
            .unwrap();
        app.drain_lsp_completion();
        let popup = app.completion.popup.as_mut().expect("the list opens");
        let item = &mut popup.items[0];
        item.resolve = Some(std::sync::Arc::default());
        if snippet {
            item.is_snippet = true;
            item.text_edit = Some(crate::widgets::editor::TextSpanEdit {
                start: (0, 7),
                end: (0, 9),
                new_text: String::from("load(${1:a}, ${2:b})"),
                utf16: true,
            });
        }
        app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
            .unwrap();
        let pending = app.completion.resolve.as_ref().expect("a resolve went out");
        let mut reply = completion_reply(pending.request_id, &path, &["load"]);
        reply.items[0].additional_edits = vec![crate::widgets::editor::TextSpanEdit {
            start: (0, 0),
            end: (0, 0),
            new_text: format!("{import}\n"),
            utf16: true,
        }];
        (tmp, app, tx, reply)
    };

    // Immediate resolve merges into the accept's undo step.
    let (_tmp, mut app, tx, reply) = accept(false);
    assert_eq!(app.editor.lines, ["import load"]);
    tx.send(reply).unwrap();
    assert!(app.drain_lsp_completion());
    assert_eq!(app.editor.lines, [import, "import load"]);
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (1, 11));
    assert!(app.editor.undo());
    assert_eq!(app.editor.lines, ["import lo"]);

    // Typing before resolve keeps the import as its own undo step.
    let (_tmp, mut app, tx, reply) = accept(false);
    app.handle_key(key(KeyCode::Char(';'), KeyModifiers::NONE))
        .unwrap();
    tx.send(reply).unwrap();
    assert!(app.drain_lsp_completion());
    assert_eq!(app.editor.lines, [import, "import load;"]);
    assert!(app.editor.undo());
    assert_eq!(app.editor.lines, ["import load;"]);

    // Undoing the accept before resolve arrives drops the late import.
    let (_tmp, mut app, tx, reply) = accept(false);
    assert!(app.editor.undo());
    tx.send(reply).unwrap();
    assert!(!app.drain_lsp_completion());
    assert_eq!(app.editor.lines, ["import lo"]);

    // Resolved import above a live snippet moves its tab stops and undoes together.
    let (_tmp, mut app, tx, reply) = accept(true);
    assert_eq!(app.editor.lines, ["import load(a, b)"]);
    tx.send(reply).unwrap();
    assert!(app.drain_lsp_completion());
    assert_eq!(app.editor.lines, [import, "import load(a, b)"]);
    assert!(app.editor.snippet_next(), "the second stop is still live");
    assert_eq!(
        (app.editor.cursor_row, app.editor.selection_text().as_str()),
        (1, "b"),
        "Tab lands on `b` on the shifted line"
    );
    assert!(app.editor.undo());
    assert_eq!(app.editor.lines, ["import lo"], "one undo step for accept");
}

/// #934: in a vim change, an accepted completion and the import its server
/// resolves after it go in the change's undo step, as Vim takes back all an
/// Insert added with one `u`. A lazily resolved item opened steps of its
/// own, so the change took three: the item, the typing after it, the import.
/// An import that lands after the `Esc` still joins its change, but never a
/// newer one.
#[test]
fn a_completion_accepted_in_a_vim_change_undoes_with_it() {
    let import = "from shelf import load";
    let accept = || {
        let (tmp, path, mut app, tx) = completion_reply_app();
        app.vim.enabled = true;
        type_char(&mut app, 'A');
        app.trigger_completion();
        let request_id = app.completion.request_id.unwrap();
        draw(&mut app, 100, 30);
        tx.send(completion_reply(request_id, &path, &["load"]))
            .unwrap();
        app.drain_lsp_completion();
        let popup = app.completion.popup.as_mut().expect("the list opens");
        popup.items[0].resolve = Some(std::sync::Arc::default());
        app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
            .unwrap();
        type_char(&mut app, ';');
        let pending = app.completion.resolve.as_ref().expect("a resolve went out");
        let mut reply = completion_reply(pending.request_id, &path, &["load"]);
        reply.items[0].additional_edits = vec![crate::widgets::editor::TextSpanEdit {
            start: (0, 0),
            end: (0, 0),
            new_text: format!("{import}\n"),
            utf16: true,
        }];
        (tmp, app, tx, reply)
    };
    let esc = |app: &mut App| {
        app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
            .unwrap();
    };

    let (_tmp, mut app, tx, reply) = accept();
    tx.send(reply).unwrap();
    assert!(app.drain_lsp_completion());
    esc(&mut app);
    assert_eq!(app.editor.lines, [import, "import load;"]);
    type_char(&mut app, 'u');
    assert_eq!(
        app.editor.lines,
        ["import lo"],
        "one u takes the change back"
    );

    let (_tmp, mut app, tx, reply) = accept();
    esc(&mut app);
    tx.send(reply).unwrap();
    assert!(app.drain_lsp_completion());
    type_char(&mut app, 'u');
    assert_eq!(
        app.editor.lines,
        ["import lo"],
        "a late import joins its change"
    );

    let (_tmp, mut app, tx, reply) = accept();
    esc(&mut app);
    type_keys(&mut app, "Ax");
    tx.send(reply).unwrap();
    assert!(app.drain_lsp_completion());
    esc(&mut app);
    assert_eq!(app.editor.lines, [import, "import load;x"]);
    type_char(&mut app, 'u');
    assert_eq!(
        app.editor.lines,
        ["import load;x"],
        "an import after a newer change is a step of its own"
    );
}

/// Re-asked incomplete completions shift edit ranges from the shown reply's own
/// request position (`items_pos`) rather than the session origin, even after a
/// Backspace or a re-ask reply that could not install a popup.
#[test]
fn reasked_completion_accept_shifts_from_shown_items_request_point() {
    use crate::lsp::manager::CompletionResult;
    use crate::widgets::editor::TextSpanEdit;

    let setup = |text: &str, col: usize, req_id: u64| {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("main.c");
        std::fs::write(&path, text).unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.editor.open_pinned(&path).unwrap();
        app.focus_pane(Pane::Editor);
        draw(&mut app, 100, 30);
        (app.editor.cursor_row, app.editor.cursor_col) = (0, col);
        app.completion.origin = Some((0, 3));
        app.completion.ask_pos = Some((0, col));
        app.completion.request_id = Some(req_id);
        let item = crate::lsp::CompletionItem {
            label: String::from("PRESS"),
            text_edit: Some(TextSpanEdit {
                start: (0, 2),
                end: (0, col),
                new_text: String::from("PRESS"),
                utf16: true,
            }),
            ..Default::default()
        };
        assert!(app.apply_completion_result(CompletionResult {
            request_id: req_id,
            is_incomplete: true,
            path: path.clone(),
            items: vec![item],
        }));
        (tmp, path, app)
    };

    // Accepting a re-ask reply uses its ask_pos, not the earlier origin.
    let (_tmp, _path, mut app) = setup("f(PRE) {", 5, 7);
    app.handle_completion_popup_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(app.editor.lines[0], "f(PRESS) {", "the `)` stays");
    assert_eq!(app.editor.cursor_col, 7);

    // Accepting an older shown reply after a Backspace shifts from its own ask.
    let (_tmp, _path, mut app) = setup("f(PR) {", 4, 3);
    app.editor.lines[0] = String::from("f(P) {");
    app.editor.cursor_col = 3;
    app.handle_completion_popup_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(app.editor.lines[0], "f(PRESS) {");

    // A re-ask reply that installs no popup (caret scrolled out of view) must
    // not overwrite the still-shown items' request point.
    let (_tmp, path, mut app) = setup("f(PR) {", 4, 3);
    app.editor.lines[0] = String::from("f(P) {");
    app.editor.cursor_col = 3;
    app.completion.ask_pos = Some((0, 3));
    app.completion.request_id = Some(4);
    app.editor.scroll = 5;
    assert!(!app.apply_completion_result(CompletionResult {
        request_id: 4,
        is_incomplete: true,
        path,
        items: vec![crate::lsp::CompletionItem {
            label: String::from("PRINT"),
            ..Default::default()
        }],
    }));
    app.editor.scroll = 0;
    assert!(app.completion.popup.is_some(), "the older items stay open");
    app.handle_completion_popup_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(app.editor.lines[0], "f(PRESS) {", "the `)` stays");
}

// ---- Snippets reload status --------------------------------------------------

/// #1191: snippet reload status points to `OUTPUT · Snippets` when broken or
/// containing skipped-entry warnings, and stays clean when valid.
#[test]
fn snippets_reload_status_reports_broken_warnings_and_clean_reloads() {
    let broken = super::snippets_reload_status(true, &[]);
    assert!(broken.contains("not loaded"), "{broken}");
    assert!(broken.contains("OUTPUT · Snippets"), "{broken}");
    assert_eq!(
        super::snippets_reload_status(false, &[]),
        "Snippets reloaded"
    );

    let partial = crate::snippets::SnippetSet::from_json(
        r#"{ "Broken": { "prefix": 42, "body": "x" }, "Log": { "prefix": "log", "body": "y" } }"#,
    );
    let warn_status = super::snippets_reload_status(partial.is_broken(), partial.warnings());
    assert!(
        warn_status.contains("1 warning") && warn_status.contains("OUTPUT · Snippets"),
        "{warn_status:?}"
    );

    let clean =
        crate::snippets::SnippetSet::from_json(r#"{ "Log": { "prefix": "log", "body": "y" } }"#);
    assert_eq!(
        super::snippets_reload_status(clean.is_broken(), clean.warnings()),
        "Snippets reloaded"
    );
}

// ---- Code lenses -------------------------------------------------------------

/// The sticky band covers a lens on its rows, so a click there is the header's.
#[test]
fn a_code_lens_under_the_sticky_header_takes_no_clicks() {
    let tmp = tempfile::tempdir().unwrap();
    let text: String = (0..60).map(|i| format!("line {i}\n")).collect();
    let mut app = app_with_open_file(tmp.path(), "a.rs", &text);
    app.editor.scroll = 20;
    app.editor.cursor_row = 28;
    app.editor.code_lenses = vec![
        lens_at(20, "line 20", "Run", "vendor.run"),
        lens_at(22, "line 22", "Run", "vendor.run"),
    ];
    let lens_rows = |app: &mut App| -> Vec<u16> {
        let area = ratatui::layout::Rect::new(0, 0, 80, 15);
        let mut buf = ratatui::buffer::Buffer::empty(area);
        ratatui::widgets::Widget::render(
            &mut *app.editor as &mut crate::widgets::editor::Editor,
            area,
            &mut buf,
        );
        let top = app.editor.last_inner.y;
        let spans = app.editor.code_lens_spans.iter();
        spans.map(|(y, _, _)| y - top).collect()
    };
    assert_eq!(lens_rows(&mut app), [0, 2]);
    app.editor.sticky_lines = vec![0];
    assert_eq!(lens_rows(&mut app), [2], "the header covers the first row");
}

/// #1639: painted code lenses hit-test and dispatch (explaining unmappable
/// commands), hide once their line is edited, and save unsaved buffers before
/// running a rust-analyzer test lens.
#[test]
fn code_lenses_render_run_save_before_test_and_hide_on_edit() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "a.rs", "fn main() {}\n");
    app.editor.code_lenses = vec![lens_at(
        0,
        "fn main() {}",
        "Frobnicate",
        "vendor.frobnicate",
    )];
    let area = ratatui::layout::Rect::new(0, 0, 80, 10);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    ratatui::widgets::Widget::render(
        &mut *app.editor as &mut crate::widgets::editor::Editor,
        area,
        &mut buf,
    );
    let (y, xs, idx) = app
        .editor
        .code_lens_spans
        .first()
        .cloned()
        .expect("lens painted");
    assert_eq!(idx, 0);
    let painted: String = xs
        .clone()
        .map(|x| buf[(x, y)].symbol().to_string())
        .collect();
    assert_eq!(painted, "Frobnicate");
    assert_eq!(app.editor.code_lens_at(xs.start, y), Some(0));
    app.run_code_lens(0);
    assert!(
        app.status
            .contains("vendor.frobnicate is not a command croft runs"),
        "an unmappable lens says why: {}",
        app.status
    );
    assert_eq!(app.editor.lenses_on_line(0), [0]);
    app.editor.lines[0] = String::from("fn main() { edited }");
    assert!(
        app.editor.lenses_on_line(0).is_empty(),
        "stale lens hides once its line changes"
    );

    let (tmp, mut app, file) = app_with_unsaved_pinned_file("lib.rs");
    let mut lens = lens_at(0, "new", "Run Test", "rust-analyzer.runSingle");
    lens.arguments = vec![serde_json::json!({
        "label": "test tests::it_works",
        "kind": "cargo",
        "args": {
            "cwd": tmp.path().canonicalize().unwrap(),
            "cargoArgs": ["test", "--lib"],
            "executableArgs": ["tests::it_works", "--exact"]
        }
    })];
    app.editor.code_lenses = vec![lens];
    app.run_code_lens(0);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "new\nold\n");
    assert_eq!(app.status, "Running test tests::it_works");
}

// ---- Outline -----------------------------------------------------------------

/// The OUTLINE section as it draws.
fn outline_text(app: &mut App) -> String {
    app.outline.collapsed = false;
    let area = ratatui::layout::Rect::new(0, 0, 40, 6);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    let cx = app.view_cx(app.focus == Pane::Tree && app.sidebar_view == SidebarView::Explorer);
    app.outline.draw(&cx, area, &mut buf);
    (0..area.height)
        .map(|y| {
            (0..area.width)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
                + "\n"
        })
        .collect()
}

fn app_outline_symbol_named(name: &str) -> crate::lsp::manager::OutlineSymbol {
    let tmp = tempfile::tempdir().unwrap();
    let mut probe = app_with_open_file(tmp.path(), "one.py", "def one(x):\n    return x\n");
    probe.sync_outline();
    let mut symbol = probe.outline.symbols()[0].clone();
    symbol.name = name.to_string();
    symbol
}

/// An empty LSP outline keeps an existing tree-sitter outline, and an off-thread
/// syntax parse landing after a populated LSP outline does not overwrite it.
#[test]
fn lsp_outline_beats_late_syntax_parse_and_empty_lsp_keeps_tree_sitter() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "demo.rs", "fn only() {}\n");
    let active = app.editor.path.clone().unwrap();
    app.sync_outline();
    assert!(!app.outline.is_empty(), "tree-sitter painted the outline");
    assert!(
        !app.apply_outline_symbols(active, 0, Vec::new()),
        "an empty LSP reply is ignored when an outline already exists"
    );
    assert!(!app.outline.is_empty(), "tree-sitter outline survives");

    let mut app = app_with_open_file(tmp.path(), "big.py", &python_module(20_000));
    let path = app.editor.path.clone().unwrap();
    note_edit_for_outline(&mut app);
    app.sync_outline();
    assert!(app.outline_parse.is_some(), "the parse is running");
    let mut from_server = app_outline_symbol_named("FromServer");
    from_server.range_end_line = 40_000;
    assert!(app.apply_outline_symbols(path, app.editor.edit_seq, vec![from_server]));
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(60),
        "the off-thread outline parse",
        || {
            app.sync_outline();
            app.outline_parse.is_none()
        },
    );
    let names: Vec<_> = app
        .outline
        .symbols()
        .iter()
        .map(|s| s.name.as_str())
        .collect();
    assert_eq!(names, ["FromServer"]);
}

/// #2586: going back to a large file that no language server handles, after
/// a smaller one whose outline is read inline, parses its outline again
/// instead of leaving OUTLINE on "Loading" for good.
#[test]
fn going_back_to_a_large_file_reads_its_outline_again() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "big.py", &python_module(20_000));
    let big = app.editor.path.clone().unwrap();
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(60),
        "the large file's outline",
        || {
            app.sync_outline();
            !app.outline.symbols().is_empty()
        },
    );
    let small = tmp.path().join("small.py");
    std::fs::write(&small, "def small(x):\n    return x\n").unwrap();
    app.editor.open(&small).unwrap();
    app.sync_outline();
    assert_eq!(app.outline.symbols().len(), 1, "the small file's outline");
    app.editor.open(&big).unwrap();
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(60),
        "the large file's outline again",
        || {
            app.sync_outline();
            app.outline.symbols().len() > 1
        },
    );
}

/// #2587: a large file's outline parse whose thread crashed settles OUTLINE
/// on saying so, instead of "Loading" for one that is not coming.
#[test]
fn a_large_outline_parse_whose_thread_crashed_says_it_could_not_read() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "big.py", &python_module(20_000));
    app.sync_outline();
    let key = app
        .outline_parse
        .as_ref()
        .expect("the parse is running")
        .0
        .clone();
    app.outline_parse = Some((
        key,
        crate::jobs::Job::spawn(
            "outline-parse",
            crate::jobs::Start::Now,
            || -> Vec<crate::lsp::manager::OutlineSymbol> {
                panic!("the parse crashed (on purpose, in a test)")
            },
        )
        .unwrap(),
    ));
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(1),
        "the crashed parse to settle",
        || {
            app.sync_outline();
            app.outline_parse.is_none()
        },
    );
    let text = outline_text(&mut app);
    assert!(text.contains("Could not read the outline"), "got:\n{text}");
    assert!(!text.contains("Loading"), "got:\n{text}");
}

// ---- Diagnostics store & push/pull merging -----------------------------------

/// #694: stored diagnostics apply to the active editor on drain, multiple
/// servers merge without clobbering each other, and an all-clear from the last
/// server drops the path from the store.
#[test]
fn diagnostics_store_merges_servers_applies_on_drain_and_clears_on_all_clear() {
    use crate::lsp::manager::{DiagnosticSeverity, DiagnosticsUpdate};
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("a.ts");
    std::fs::write(&file, "const x = 1;\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&file).unwrap();

    let mut by_server = std::collections::HashMap::new();
    by_server.insert(
        String::from("vtsls"),
        vec![diag(6, 7, DiagnosticSeverity::Error)],
    );
    app.lsp.diagnostics.insert(file.clone(), by_server);
    assert!(
        app.drain_lsp_diagnostics(),
        "applying stored diagnostics marks a redraw"
    );
    assert_eq!(app.editor.diagnostics_path(), Some(file.as_path()));
    assert_eq!(
        app.editor.diagnostic_spans_for_test()[0],
        [(6, 7, DiagnosticSeverity::Error)]
    );

    let py = tmp.path().join("a.py");
    let mut by_server = std::collections::HashMap::new();
    by_server.insert(
        String::from("ty"),
        vec![diag(0, 1, DiagnosticSeverity::Error)],
    );
    by_server.insert(
        String::from("ruff"),
        vec![diag(2, 3, DiagnosticSeverity::Warning)],
    );
    app.lsp.diagnostics.insert(py.clone(), by_server);
    assert_eq!(
        app.merged_diagnostics(&py).len(),
        2,
        "both servers' diagnostics survive the merge"
    );

    // All-clear drops each server and removes the path once none remain.
    let mut store = std::collections::HashMap::new();
    let gone = PathBuf::from("/w/gone.rs");
    let update = |server: &str, diagnostics| DiagnosticsUpdate {
        path: gone.clone(),
        server: server.to_string(),
        diagnostics,
        pulled: false,
    };
    store_diagnostics_update(
        &mut store,
        update("ra", vec![diag(0, 1, DiagnosticSeverity::Error)]),
    );
    store_diagnostics_update(
        &mut store,
        update("clippy", vec![diag(2, 3, DiagnosticSeverity::Warning)]),
    );
    store_diagnostics_update(&mut store, update("ra", Vec::new()));
    assert_eq!(store[&gone].len(), 1, "clippy's findings stay");
    store_diagnostics_update(&mut store, update("clippy", Vec::new()));
    assert!(store.is_empty(), "{store:?}");
    store_diagnostics_update(&mut store, update("ra", Vec::new()));
    assert!(store.is_empty(), "all-clear on unknown path stays empty");
}

/// #1102: a server's pushed and pulled diagnostics stay independent (neither
/// empties the other), and each kind clears only its own findings until both
/// are empty and the path leaves the store.
#[test]
fn diagnostics_push_and_pull_stay_independent_and_clear_separately() {
    use crate::lsp::manager::{DiagnosticSeverity, DiagnosticsUpdate};
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let path = tmp.path().join("names.rs");
    let update = |pulled, diagnostics| DiagnosticsUpdate {
        path: path.clone(),
        server: "rust-analyzer".into(),
        diagnostics,
        pulled,
    };
    let mut moved = diag(4, 9, DiagnosticSeverity::Error);
    moved.message = "borrow of moved value: `names`".into();
    app.apply_diagnostics_updates(vec![update(false, vec![moved.clone()])]);
    app.apply_diagnostics_updates(vec![update(true, Vec::new())]);
    app.rebuild_problems();
    assert_eq!(app.problems.error_count(), 1, "{:?}", app.lsp.diagnostics);
    assert_eq!(app.merged_diagnostics(&path), std::slice::from_ref(&moved));
    assert_eq!(app.problems.groups()[0].items[0].source, "rust-analyzer");

    let mut unused = diag(0, 3, DiagnosticSeverity::Warning);
    unused.message = "unused variable: `total`".into();
    app.apply_diagnostics_updates(vec![
        update(false, vec![moved.clone()]),
        update(true, vec![unused.clone()]),
    ]);
    app.rebuild_problems();
    assert_eq!(app.problems.total_count(), 2);
    let merged = app.merged_diagnostics(&path);
    assert!(
        merged.contains(&moved) && merged.contains(&unused),
        "{merged:?}"
    );
    app.apply_diagnostics_updates(vec![update(false, vec![moved])]);
    assert_eq!(app.merged_diagnostics(&path).len(), 2);

    // Each stream clears only its own findings; empty on both removes the path.
    let mut store = std::collections::HashMap::new();
    let pushed = diag(0, 1, DiagnosticSeverity::Error);
    let pulled = diag(2, 3, DiagnosticSeverity::Warning);
    store_diagnostics_update(&mut store, update(false, vec![pushed.clone()]));
    store_diagnostics_update(&mut store, update(true, vec![pulled.clone()]));
    store_diagnostics_update(&mut store, update(true, Vec::new()));
    let left: Vec<_> = diagnostics_by_source(&store[&path]).collect();
    assert_eq!(left, [("rust-analyzer", &pushed)]);
    store_diagnostics_update(&mut store, update(true, vec![pulled.clone()]));
    store_diagnostics_update(&mut store, update(false, Vec::new()));
    let left: Vec<_> = diagnostics_by_source(&store[&path]).collect();
    assert_eq!(left, [("rust-analyzer", &pulled)]);
    store_diagnostics_update(&mut store, update(true, Vec::new()));
    assert!(store.is_empty(), "{store:?}");
}

/// #1030, #1102, #1523: a finding both pushed and pulled deduplicates to one
/// row (even with differing `data`), while a pulled copy carrying related
/// locations is kept over a pushed copy without them.
#[test]
fn diagnostics_push_and_pull_dedup_ignores_data_and_preserves_related_locations() {
    use crate::lsp::manager::{DiagnosticSeverity, DiagnosticsUpdate};
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let py = tmp.path().join("main.py");
    let undefined = diag(0, 4, DiagnosticSeverity::Error);
    app.apply_diagnostics_updates(
        [false, true]
            .into_iter()
            .map(|pulled| DiagnosticsUpdate {
                path: py.clone(),
                server: "pyright".into(),
                diagnostics: vec![undefined.clone()],
                pulled,
            })
            .collect(),
    );
    app.rebuild_problems();
    assert_eq!(app.problems.total_count(), 1);
    assert_eq!(app.problems.groups()[0].items[0].source, "pyright");
    assert_eq!(app.merged_diagnostics(&py), [undefined]);

    // Differing `data` still deduplicates to a single row.
    let mut store = std::collections::HashMap::new();
    let path = PathBuf::from("/w/names.rs");
    let copy_data = |data: u32| {
        crate::lsp::client::convert_diagnostic(
            "rust-analyzer",
            &lsp_types::Diagnostic {
                message: "unused variable".into(),
                data: Some(serde_json::json!(data)),
                ..Default::default()
            },
        )
    };
    let update = |path: &Path, pulled, diagnostics| DiagnosticsUpdate {
        path: path.to_path_buf(),
        server: "rust-analyzer".into(),
        diagnostics,
        pulled,
    };
    store_diagnostics_update(&mut store, update(&path, false, vec![copy_data(1)]));
    store_diagnostics_update(&mut store, update(&path, true, vec![copy_data(2)]));
    assert_eq!(diagnostics_by_source(&store[&path]).count(), 1);

    // Related locations prevent a pulled copy from being dropped for a bare push.
    let mut store = std::collections::HashMap::new();
    let main_rs = PathBuf::from("/w/main.rs");
    let copy_rel = |related: bool| {
        let here = lsp_types::DiagnosticRelatedInformation {
            location: lsp_types::Location {
                uri: lsp_types::Url::parse("file:///w/main.rs").unwrap(),
                range: Default::default(),
            },
            message: "immutable borrow occurs here".into(),
        };
        crate::lsp::client::convert_diagnostic(
            "rust-analyzer",
            &lsp_types::Diagnostic {
                message: "cannot borrow `v` as mutable".into(),
                related_information: related.then(|| vec![here]),
                ..Default::default()
            },
        )
    };
    store_diagnostics_update(&mut store, update(&main_rs, false, vec![copy_rel(false)]));
    store_diagnostics_update(&mut store, update(&main_rs, true, vec![copy_rel(true)]));
    let related = |store: &std::collections::HashMap<_, _>| {
        diagnostics_by_source(&store[&main_rs])
            .map(|(_, d)| d.related().len())
            .collect::<Vec<_>>()
    };
    assert!(related(&store).contains(&1), "{:?}", related(&store));
    store_diagnostics_update(&mut store, update(&main_rs, false, vec![copy_rel(true)]));
    assert_eq!(related(&store), [1], "the same locations are one row");
}

// ---- Inlay hints & semantic tokens -------------------------------------------

/// #1440, #1490: inlay hints target the document's real UTF-16 end (empty with
/// no file open), and a per-language settings reload disabling them clears that
/// language's cached hints while keeping the global setting on.
#[test]
fn inlay_hints_target_document_end_utf16_and_clear_on_language_disable() {
    let tmp = tempfile::tempdir().unwrap();
    let empty_app = App::new(tmp.path().to_path_buf()).unwrap();
    assert!(empty_app.inlay_hint_targets().is_empty());

    let app = app_with_open_file(
        tmp.path(),
        "main.rs",
        "fn main() {\n    let v = 40 + 2;\n}\n",
    );
    let targets = app.inlay_hint_targets();
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].1, lsp_types::Position::new(2, 1));
    assert_eq!(
        targets[0].1,
        crate::lsp::manager::document_end(&app.editor.lines.join("\n"))
    );

    // `s = "é😀"` is 9 UTF-16 units: `é` is one and `😀` is two.
    let app = app_with_open_file(tmp.path(), "main.py", "x = 1\ns = \"é😀\"");
    assert_eq!(
        app.inlay_hint_targets()[0].1,
        lsp_types::Position::new(1, 9)
    );

    let (tmp, mut app) = app_with_vscode_settings("{}");
    app.editor.open(&tmp.path().join("m.py")).unwrap();
    let py = app.editor.path.clone().unwrap();
    app.editor.apply_inlay_hints(
        py,
        vec![crate::lsp::manager::InlayHintItem {
            line: 0,
            character: 1,
            label: String::from(": int"),
        }],
    );
    assert!(!app.editor.inlay_spans_for_test(0).is_empty());

    let mut prefs = app.merged_settings_here().prefs;
    prefs
        .languages
        .entry(String::from("python"))
        .or_default()
        .disable_inlay_hints = Some(true);
    app.apply_merged_settings(&prefs);
    assert!(app.inlay_hints_enabled, "the global setting stays on");
    assert!(
        app.editor.inlay_spans_for_test(0).is_empty(),
        "the Python tab's hints go with its language's setting"
    );
}

#[test]
fn a_semantic_token_reply_older_than_the_applied_one_is_dropped() {
    // Ordering by request generation stops a late empty backoff reply from
    // blanking a newer overlay and being persisted to the disk cache.
    assert!(
        crate::app::semantic_reply_is_current(None, 7),
        "the first reply for a path always applies"
    );
    assert!(crate::app::semantic_reply_is_current(Some(7), 8));
    assert!(
        crate::app::semantic_reply_is_current(Some(7), 7),
        "the same request re-delivered is not stale"
    );
    assert!(
        !crate::app::semantic_reply_is_current(Some(8), 7),
        "a reply from an older request must never overwrite a newer one"
    );
}

// ---- Rename symbol, workspace edits & file move ------------------------------

/// #254: Rename Symbol defers opening the prompt while `prepareRename` is in
/// flight, and Esc on a rename prompt disarms any pending prepare request.
#[test]
fn start_rename_symbol_defers_prompt_and_esc_disarms_prepare_request() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("lib.rs");
    std::fs::write(&path, "fn main() {\n    let value = 1;\n}\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&path).unwrap();
    app.focus_pane(Pane::Editor);
    (app.editor.cursor_row, app.editor.cursor_col) = (1, 9);
    app.start_rename_symbol();
    assert!(app.prompt.is_none(), "the prompt waits on the verdict");
    assert_eq!(app.status, "Preparing rename…");
    assert!(
        app.prepare_rename_request.is_some(),
        "the request is armed while in flight"
    );

    app.prompt = Some(Prompt {
        label: String::from("Rename Symbol 'value'"),
        buffer: String::from("value"),
        caret: usize::MAX,
        anchor: None,
        kind: PromptKind::RenameSymbol {
            path,
            row: 1,
            col: 9,
        },
        target_dir: std::path::PathBuf::new(),
        error: None,
    });
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(app.prompt.is_none(), "Esc closes the prompt");
    assert!(
        app.prepare_rename_request.is_none(),
        "and disarms the in-flight prepare so a late verdict cannot reopen it"
    );
}

#[test]
fn a_prepare_rename_verdict_routes_to_the_prompt_status_or_fallback() {
    // Every shape the server can answer with (#254 item 6). The reply
    // channel's sender lives inside the LSP worker, so these drive the
    // verdict handler the drain loop delegates to.
    use crate::lsp::manager::PrepareRenameResult;
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("lib.rs");
    std::fs::write(&path, "fn main() {\n    let value = 1;\n}\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&path).unwrap();
    app.focus_pane(Pane::Editor);
    app.editor.cursor_row = 1;
    app.editor.cursor_col = 9; // inside `value`

    let verdict = |target, error, unsupported| PrepareRenameResult {
        request_id: 4,
        unsupported,
        error,
        target,
    };
    let arm = |app: &mut App| {
        app.prepare_rename_request = Some(CaretRequest {
            id: 4,
            at: CaretSpot {
                path: path.clone(),
                row: 1,
                col: 9,
                seq: app.editor.edit_seq,
            },
        });
        app.prompt = None;
        app.status = String::from("Preparing rename…");
    };

    // A placeholder wins over the range text.
    arm(&mut app);
    assert!(app.apply_prepare_rename_verdict(verdict(
        Some(((1, 8, 1, 13), Some(String::from("renamed")))),
        None,
        false
    )));
    assert_eq!(
        app.prompt.as_ref().expect("prompt opened").buffer,
        "renamed",
        "the server's placeholder pre-fills the prompt"
    );
    assert_eq!(
        app.status, "",
        "\"Preparing rename…\" goes once the prompt opens"
    );

    // #1123: the first paste replaces the placeholder in the popup. The
    // editor behind the prompt must be byte-for-byte untouched.
    let before = (app.editor.lines.clone(), app.editor.edit_seq);
    app.handle_paste("new_\nname");
    assert_eq!(app.prompt.as_ref().unwrap().buffer, "new_name");
    assert_eq!(app.editor.lines, before.0);
    assert_eq!(app.editor.edit_seq, before.1);
    assert!(!app.editor.dirty);

    // No placeholder: the validated range's own text.
    arm(&mut app);
    assert!(app.apply_prepare_rename_verdict(verdict(Some(((1, 8, 1, 13), None)), None, false)));
    assert_eq!(
        app.prompt.as_ref().expect("prompt opened").buffer,
        "value",
        "the range text pre-fills when no placeholder is offered"
    );

    for ch in "amount".chars() {
        app.handle_key(key(KeyCode::Char(ch), KeyModifiers::NONE))
            .unwrap();
    }
    assert_eq!(app.prompt.as_ref().unwrap().buffer, "amount");
    assert_eq!(app.editor.edit_seq, before.1);

    // The server refused the position.
    arm(&mut app);
    assert!(app.apply_prepare_rename_verdict(verdict(
        None,
        Some(String::from("cannot rename a keyword")),
        false
    )));
    assert_eq!(app.status, "Rename rejected: cannot rename a keyword");
    assert!(app.prompt.is_none(), "a refusal opens no prompt");

    // The server answered "nothing here".
    arm(&mut app);
    assert!(app.apply_prepare_rename_verdict(verdict(None, None, false)));
    assert_eq!(app.status, "Nothing renameable at the cursor");
    assert!(app.prompt.is_none());

    // No prepare support: the word-under-cursor fallback.
    arm(&mut app);
    assert!(app.apply_prepare_rename_verdict(verdict(None, None, true)));
    assert_eq!(
        app.prompt.as_ref().expect("fallback prompt opened").buffer,
        "value"
    );
    assert_eq!(app.status, "", "and when the fallback prompt opens");
    app.handle_key(key(KeyCode::Backspace, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.prompt.as_ref().unwrap().buffer, "");
    assert_eq!(app.editor.edit_seq, before.1);

    // A status something else set after F2 is not the verdict's to clear.
    arm(&mut app);
    app.status = String::from("Saved lib.rs");
    assert!(app.apply_prepare_rename_verdict(verdict(None, None, true)));
    assert_eq!(app.status, "Saved lib.rs");

    // The buffer moved under the in-flight request: say so rather than
    // leaving "Preparing rename…" wedged on screen forever.
    arm(&mut app);
    app.editor.edit_seq += 1;
    assert!(app.apply_prepare_rename_verdict(verdict(
        Some(((1, 8, 1, 13), Some(String::from("renamed")))),
        None,
        false
    )));
    assert_eq!(app.status, "Rename cancelled");
    assert!(app.prompt.is_none(), "a stale verdict opens no prompt");

    // A superseded reply must not disarm the newer in-flight request.
    arm(&mut app);
    let stale = PrepareRenameResult {
        request_id: 3,
        unsupported: false,
        error: None,
        target: None,
    };
    assert!(!app.apply_prepare_rename_verdict(stale));
    assert!(
        app.prepare_rename_request.is_some(),
        "the armed request survives an older reply"
    );
}

/// #1603: a workspace edit that grows lines above the caret shifts the caret so
/// immediate typing lands on its own text, while an edit to another file leaves
/// the active tab's caret untouched.
#[test]
fn workspace_edits_shift_caret_for_same_file_and_leave_other_tabs_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("main.go");
    std::fs::write(
        &file,
        "package main\n\nimport \"fmt\"\n\nfunc main() {\n\tname := strings.ToUpper(\"croft\")\n\tfmt.Println(name)\n}\n",
    )
    .unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&file).unwrap();
    app.focus = Pane::Editor;
    (app.editor.cursor_row, app.editor.cursor_col) = (5, 9);
    let edits = vec![(
        file,
        vec![crate::widgets::editor::TextSpanEdit {
            start: (2, 0),
            end: (2, 12),
            new_text: String::from("import (\n\t\"fmt\"\n\t\"strings\"\n)"),
            utf16: true,
        }],
    )];
    app.apply_rename_edits(&edits).unwrap();
    for c in ['m', 'y'] {
        app.handle_key(key(KeyCode::Char(c), KeyModifiers::NONE))
            .unwrap();
    }
    assert_eq!(app.editor.lines[5], ")", "the import block is intact");
    assert_eq!(
        app.editor.lines[8], "\tname := mystrings.ToUpper(\"croft\")",
        "{:#?}",
        app.editor.lines
    );
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (8, 11));

    // Negative: an edit to another file leaves this tab's caret alone.
    let a = tmp.path().join("a.go");
    let other = tmp.path().join("b.go");
    std::fs::write(&a, "package a\n\nvar x = 1\n").unwrap();
    std::fs::write(&other, "package a\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&a).unwrap();
    (app.editor.cursor_row, app.editor.cursor_col) = (2, 4);
    let edits = vec![(
        other.clone(),
        vec![crate::widgets::editor::TextSpanEdit {
            start: (0, 0),
            end: (0, 0),
            new_text: String::from("// one\n// two\n"),
            utf16: false,
        }],
    )];
    app.apply_rename_edits(&edits).unwrap();
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (2, 4));
    assert!(
        std::fs::read_to_string(&other)
            .unwrap()
            .starts_with("// one")
    );
}

#[test]
fn workspace_undo_follows_splits_local_typing_cancel_and_one_file_choice() {
    use crate::widgets::editor::TextSpanEdit;
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.txt");
    let b = tmp.path().join("b.txt");
    for file in [&a, &b] {
        std::fs::write(file, "old\r\n").unwrap();
    }
    let mut app = App::new(tmp.path().to_owned()).unwrap();
    app.editor.open_pinned(&a).unwrap();
    app.focus_pane(Pane::Editor);
    app.split_editor();
    let replace = |file: &Path| {
        (
            file.to_owned(),
            vec![TextSpanEdit {
                start: (0, 0),
                end: (0, 3),
                new_text: "new".into(),
                utf16: true,
            }],
        )
    };
    app.apply_rename_edits(&[replace(&a), replace(&b)]).unwrap();
    app.focus_editor_group(true);
    assert_eq!(app.editor.lines[0], "new");
    app.editor.insert_char('x');
    app.undo_active_editor();
    assert!(app.list_picker.is_none());
    assert_eq!(app.editor.lines[0], "new");
    app.undo_active_editor();
    assert!(app.list_picker.is_some());
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.lines[0], "new");
    assert_eq!(std::fs::read(&b).unwrap(), b"new\r\n");

    app.undo_active_editor();
    app.list_picker.as_mut().unwrap().select_next();
    app.confirm_list_picker();
    assert!(app.status.contains("1 other file"), "{}", app.status);
    assert_eq!(app.editor.lines[0], "old");
    assert_eq!(std::fs::read(&b).unwrap(), b"new\r\n");
    app.focus_editor_group(false);
    assert_eq!(app.editor.lines[0], "old");
    app.redo_active_editor();
    assert_eq!(app.editor.lines[0], "new");
}

#[test]
fn workspace_undo_checks_all_targets_and_never_writes_through_a_changed_buffer() {
    use crate::widgets::editor::TextSpanEdit;
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.txt");
    let b = tmp.path().join("b.txt");
    let c = tmp.path().join("c.txt");
    let targets = [&a, &b, &c].map(|path| {
        (
            path.clone(),
            vec![TextSpanEdit {
                start: (0, 0),
                end: (0, 3),
                new_text: "new".into(),
                utf16: true,
            }],
        )
    });
    std::fs::write(&a, "old\n").unwrap();
    std::fs::write(&b, "old\n").unwrap();
    let mut app = App::new(tmp.path().to_owned()).unwrap();
    app.editor.open_pinned(&a).unwrap();
    assert!(app.apply_rename_edits(&targets).is_err());
    assert_eq!(app.editor.lines[0], "old");
    assert_eq!(std::fs::read(&b).unwrap(), b"old\n");
    std::fs::write(&c, "old\n").unwrap();
    app.apply_rename_edits(&targets).unwrap();
    app.editor.open_pinned(&c).unwrap();
    app.editor.insert_char('!');
    app.run_command(crate::widgets::command_palette::Command::UndoLastRefactoring);
    app.confirm_list_picker();
    assert!(app.status.contains("c.txt"), "{}", app.status);
    assert_eq!(std::fs::read(&b).unwrap(), b"new\n");
    assert!(app.editor.lines[0].contains('!'));
    app.undo_active_editor();
    app.undo_last_refactoring();
    app.confirm_list_picker();
    assert_eq!(std::fs::read(&b).unwrap(), b"old\n");
    assert_eq!(std::fs::read(&c).unwrap(), b"old\n");
}

/// #990: Undo after a multi-file Rename Symbol prompts to revert all affected
/// files (open tabs AND closed files written on disk), supports Redo across
/// all files, works when triggered from a formerly-closed file opened later,
/// supports single-file undo, refuses to partially undo after a conflicting save,
/// and does not prompt on single-file renames.
#[test]
fn undo_after_multifile_rename_reverts_open_and_closed_files_and_supports_redo() {
    use crate::widgets::editor::TextSpanEdit;
    use crate::widgets::list_picker::ListPurpose;

    let tmp = tempfile::tempdir().unwrap();
    let cart = tmp.path().join("cart.py");
    let pricing = tmp.path().join("pricing.py");
    let init = tmp.path().join("__init__.py");
    let test_file = tmp.path().join("test_pricing.py");
    std::fs::write(&cart, "class LineItem:\n    pass\n").unwrap();
    std::fs::write(&pricing, "from cart import LineItem\n").unwrap();
    std::fs::write(&init, "from cart import LineItem\n").unwrap();
    std::fs::write(&test_file, "assert LineItem is not None\n").unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&cart).unwrap();
    app.focus_pane(Pane::Editor);

    let span = |row, s, e| TextSpanEdit {
        start: (row, s),
        end: (row, e),
        new_text: String::from("OrderLine"),
        utf16: false,
    };
    let edits = vec![
        (cart.clone(), vec![span(0, 6, 14)]),
        (pricing.clone(), vec![span(0, 17, 25)]),
        (init.clone(), vec![span(0, 17, 25)]),
        (test_file.clone(), vec![span(0, 7, 15)]),
    ];
    let (files, occ) = app.apply_rename_edits(&edits).unwrap();
    assert_eq!((files, occ), (4, 4));
    assert_eq!(app.editor.lines[0], "class OrderLine:");
    assert_eq!(
        std::fs::read_to_string(&pricing).unwrap(),
        "from cart import OrderLine\n"
    );
    assert_eq!(
        std::fs::read_to_string(&init).unwrap(),
        "from cart import OrderLine\n"
    );
    assert_eq!(
        std::fs::read_to_string(&test_file).unwrap(),
        "assert OrderLine is not None\n"
    );

    // Pressing Ctrl+Z in the open tab opens the workspace-undo prompt.
    app.undo_active_editor();
    {
        let picker = app
            .list_picker
            .as_ref()
            .expect("multi-file rename undo must ask to revert all files");
        assert!(matches!(picker.purpose, ListPurpose::WorkspaceUndo(_)));
        assert!(picker.title.contains("4 files"), "{}", picker.title);
        assert_eq!(picker.rows[0].id, "all");
        assert_eq!(picker.rows[1].id, "one");
    }
    // Accepting default row ("Undo in all 4 files") reverts open tab + all 3 closed files.
    app.confirm_list_picker();
    assert_eq!(app.editor.lines[0], "class LineItem:");
    assert_eq!(
        std::fs::read_to_string(&pricing).unwrap(),
        "from cart import LineItem\n"
    );
    assert_eq!(
        std::fs::read_to_string(&init).unwrap(),
        "from cart import LineItem\n"
    );
    assert_eq!(
        std::fs::read_to_string(&test_file).unwrap(),
        "assert LineItem is not None\n"
    );

    // Redo re-applies across all 4 files.
    app.redo_active_editor();
    assert!(matches!(
        app.list_picker.as_ref().map(|p| p.purpose),
        Some(ListPurpose::WorkspaceRedo(_))
    ));
    app.confirm_list_picker();
    assert_eq!(app.editor.lines[0], "class OrderLine:");
    assert_eq!(
        std::fs::read_to_string(&pricing).unwrap(),
        "from cart import OrderLine\n"
    );

    // Opening a formerly-closed file (`pricing.py`) and pressing Undo there
    // also offers workspace undo. A conflicting save blocks the entire operation.
    std::fs::write(&test_file, "# edited externally\nassert OrderLine\n").unwrap();
    app.editor.open_pinned(&pricing).unwrap();
    app.undo_active_editor();
    assert!(
        matches!(
            app.list_picker.as_ref().map(|p| p.purpose),
            Some(ListPurpose::WorkspaceUndo(_))
        ),
        "opening a closed file edited by rename must still offer workspace undo"
    );
    app.confirm_list_picker();
    assert!(app.status.contains("test_pricing.py"), "{}", app.status);
    assert_eq!(app.editor.lines[0], "from cart import OrderLine");
    assert_eq!(
        std::fs::read_to_string(&pricing).unwrap(),
        "from cart import OrderLine\n"
    );
    assert_eq!(
        std::fs::read_to_string(&init).unwrap(),
        "from cart import OrderLine\n"
    );
    assert_eq!(
        std::fs::read_to_string(&test_file).unwrap(),
        "# edited externally\nassert OrderLine\n"
    );
    std::fs::write(&test_file, "assert OrderLine is not None\n").unwrap();
    app.undo_active_editor();
    app.confirm_list_picker();
    assert_eq!(app.editor.lines[0], "from cart import LineItem");
    assert_eq!(
        std::fs::read_to_string(&pricing).unwrap(),
        "from cart import LineItem\n"
    );
    app.redo_active_editor();
    app.confirm_list_picker();
    assert_eq!(app.editor.lines[0], "from cart import OrderLine");
    assert_eq!(
        std::fs::read_to_string(&pricing).unwrap(),
        "from cart import OrderLine\n"
    );

    // Single-file rename never opens a confirmation picker on Undo.
    let solo = tmp.path().join("solo.py");
    std::fs::write(&solo, "x = old_name\n").unwrap();
    app.editor.open_pinned(&solo).unwrap();
    app.apply_rename_edits(&[(
        solo.clone(),
        vec![TextSpanEdit {
            start: (0, 4),
            end: (0, 12),
            new_text: String::from("new_name"),
            utf16: false,
        }],
    )])
    .unwrap();
    app.undo_active_editor();
    assert!(
        app.list_picker.is_none(),
        "single-file rename must undo directly without prompting"
    );
    assert_eq!(app.editor.lines[0], "x = old_name");
}

/// Code actions mixing open and closed files record every file in the workspace
/// undo batch; reloading a formerly closed disk-backed target during workspace
/// undo does not add a fresh native undo step; atomic CAS preserves concurrent
/// edits; touched write failures recover the failing file or name unrecovered
/// targets; and Vim Normal mode clears selections after deferred confirmation.
#[test]
fn workspace_undo_handles_code_action_disk_reloads_cas_touched_and_vim_cleanup() {
    use crate::lsp::manager::WorkspaceEditOp;
    use crate::widgets::editor::TextSpanEdit;
    use crate::widgets::list_picker::ListPurpose;

    // 1. Code action touching 1 open + 1 closed file records both files.
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let open_f = root.join("open.py");
    let closed_f = root.join("closed.py");
    std::fs::write(&open_f, "old_sym = 1\n").unwrap();
    std::fs::write(&closed_f, "val = old_sym\n").unwrap();
    let mut app = App::new(root.clone()).unwrap();
    app.editor.open_pinned(&open_f).unwrap();
    // Hold a selection when the refactoring runs so the native undo snapshot
    // stores a selection (reproducing Visual -> F2 -> Normal -> u).
    app.editor.select_all();
    app.code_action_baseline = app.edit_seqs_in_every_group();
    app.submit_server_edit(
        String::from("basedpyright"),
        Some(String::from("Extract")),
        Ok(vec![
            WorkspaceEditOp::TextEdits {
                path: open_f.clone(),
                version: None,
                edits: vec![TextSpanEdit {
                    start: (0, 0),
                    end: (0, 7),
                    new_text: String::from("new_sym"),
                    utf16: false,
                }],
            },
            WorkspaceEditOp::TextEdits {
                path: closed_f.clone(),
                version: None,
                edits: vec![TextSpanEdit {
                    start: (0, 6),
                    end: (0, 13),
                    new_text: String::from("new_sym"),
                    utf16: false,
                }],
            },
        ]),
        crate::app::language_servers::EditOrigin::Action {
            path: Some(open_f.clone()),
            command: None,
        },
    );
    assert_eq!(app.editor.lines[0], "new_sym = 1");
    assert_eq!(
        std::fs::read_to_string(&closed_f).unwrap(),
        "val = new_sym\n"
    );

    // 2. Open the formerly closed file before workspace undo, undo all 2 files,
    //    and confirm pressing Undo again in that tab does NOT restore `new_sym`.
    //    Steps it holds from before the undo, here an edit typed, taken back
    //    and saved, contain `new_sym` too and must not bring it back either.
    app.editor.open_pinned(&closed_f).unwrap();
    app.editor.insert_char('x');
    app.editor.backspace();
    app.editor.save_to_disk().unwrap();
    app.undo_last_refactoring();
    assert!(matches!(
        app.list_picker.as_ref().map(|p| p.purpose),
        Some(ListPurpose::WorkspaceUndo(_))
    ));
    assert_eq!(
        app.list_picker.as_ref().unwrap().rows[0].label,
        "Undo in all 2 files"
    );
    app.confirm_list_picker();
    assert_eq!(app.editor.lines[0], "val = old_sym");
    assert_eq!(
        std::fs::read_to_string(&closed_f).unwrap(),
        "val = old_sym\n"
    );
    let open_idx = app.editor.find_buffer_tab(&open_f).unwrap();
    assert_eq!(app.editor.editors[open_idx].lines[0], "old_sym = 1");

    // Pressing Undo again in the reloaded disk-backed tab must not resurrect `new_sym`.
    app.undo_active_editor();
    assert!(app.list_picker.is_none());
    assert_eq!(app.editor.lines[0], "val = old_sym");
    assert_eq!(app.status, "Nothing to undo");

    // Redo still triggers workspace redo across both files.
    app.redo_active_editor();
    assert!(matches!(
        app.list_picker.as_ref().map(|p| p.purpose),
        Some(ListPurpose::WorkspaceRedo(_))
    ));
    app.confirm_list_picker();
    assert_eq!(app.editor.lines[0], "val = new_sym");

    // 3. A save landing in closed.py after undo's last check is left on disk
    //    and undo is cancelled; once the refactored text is back, it can retry.
    let hist = tempfile::tempdir().unwrap();
    app.history_root = hist.path().to_path_buf();
    app.editor.close_active(); // close closed_f so undo writes it on disk
    app.undo_active_editor();
    let mut saved = false;
    crate::guarded_replace::test_hooks::with_before_swap(
        move |target| {
            if !std::mem::replace(&mut saved, true) {
                std::fs::write(target, "someone else's save\n")?;
            }
            Ok(())
        },
        || app.confirm_list_picker(),
    );
    assert!(app.status.starts_with("Undo cancelled,"), "{}", app.status);
    assert_eq!(
        std::fs::read_to_string(&closed_f).unwrap(),
        "someone else's save\n"
    );
    std::fs::write(&closed_f, "val = new_sym\n").unwrap();

    // 4. A failed swap changes nothing either.
    app.undo_active_editor();
    crate::guarded_replace::test_hooks::with_before_swap(
        |_| Err(std::io::Error::other("disk trouble")),
        || app.confirm_list_picker(),
    );
    assert!(app.status.starts_with("Undo cancelled,"), "{}", app.status);
    assert_eq!(
        std::fs::read_to_string(&closed_f).unwrap(),
        "val = new_sym\n"
    );

    // 5. Vim Normal mode clears snapshot-restored selection after deferred confirmation.
    app.editor.open_pinned(&open_f).unwrap();
    app.vim.enabled = true;
    app.editor.clear_selection();
    app.undo_active_editor();
    assert!(matches!(
        app.list_picker.as_ref().map(|p| p.purpose),
        Some(ListPurpose::WorkspaceUndo(_))
    ));
    app.confirm_list_picker();
    assert!(
        app.editor.selection.is_none(),
        "Vim Normal mode must clear selection after confirmed workspace undo"
    );
}

/// #990: the references that follow an Explorer move are not a refactoring to
/// undo on their own, and one reaching into a folder leaves with that folder.
#[test]
fn workspace_undo_leaves_explorer_moves_and_removed_folders_alone() {
    use crate::widgets::editor::TextSpanEdit;

    let (tmp, other) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let root = tmp.path().canonicalize().unwrap();
    let other = other.path().canonicalize().unwrap();
    let files = [root.join("a.py"), root.join("b.py"), other.join("c.py")];
    for file in &files {
        std::fs::write(file, "import util\n").unwrap();
    }
    std::fs::write(root.join("util.py"), "").unwrap();
    let mut app = App::new(root.clone()).unwrap();
    app.add_workspace_folder(other.clone());
    app.settle_workspace_load();
    let edit = |path: &Path, name: &str| {
        let edits = vec![TextSpanEdit {
            start: (0, 7),
            end: (0, 11),
            new_text: String::from(name),
            utf16: false,
        }];
        (path.to_path_buf(), edits)
    };
    let moved = PendingFileMove {
        request_id: 1,
        op: FileMove::Rename {
            parent: root.clone(),
            old: root.join("util.py"),
            new_name: String::from("tool.py"),
        },
        renames: vec![crate::lsp::manager::FileRenameOp {
            old: root.join("util.py"),
            new: root.join("tool.py"),
            is_dir: false,
        }],
        deadline: std::time::Instant::now(),
        baseline: Vec::new(),
        sources: Default::default(),
    };
    app.finish_file_move(
        moved,
        vec![edit(&files[0], "tool"), edit(&files[1], "tool")],
    );
    let read = |path: &Path| std::fs::read_to_string(path).unwrap();
    assert_eq!(read(&files[0]), "import tool\n", "{}", app.status);
    app.undo_last_refactoring();
    assert_eq!(app.status, "No workspace edit to undo");

    for (last, name) in [(1, "pipe"), (2, "wire")] {
        app.apply_rename_edits(&[edit(&files[0], name), edit(&files[last], name)])
            .unwrap();
    }
    assert_eq!(app.workspace_undo_stack.len(), 2);
    app.remove_workspace_folder(other);
    assert_eq!(app.workspace_undo_stack.len(), 1, "{}", app.status);
    app.undo_last_refactoring();
    app.confirm_list_picker();
    assert!(app.status.contains("a.py"), "{}", app.status);
    assert_eq!(
        read(&files[2]),
        "import wire
"
    );
}

/// #990: a file with another hard link can't be swapped safely, so neither a
/// rename nor its undo writes it, or leaves the other files half done. One
/// saved by another program while being put back keeps that save and is named.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn workspace_undo_refuses_a_hard_linked_file_and_puts_the_others_back() {
    use crate::widgets::editor::TextSpanEdit;

    let tmp = tempfile::tempdir().unwrap();
    let hist = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let (plain, linked, alias) = (root.join("a.py"), root.join("b.py"), root.join("alias"));
    std::fs::write(&plain, "old\n").unwrap();
    std::fs::write(&linked, "old\n").unwrap();
    std::fs::hard_link(&linked, &alias).unwrap();
    let read = |p: &Path| std::fs::read_to_string(p).unwrap();
    let mut app = App::new(root.clone()).unwrap();
    app.history_root = hist.path().to_path_buf();
    let edit = |path: &Path| {
        let edits = vec![TextSpanEdit {
            start: (0, 0),
            end: (0, 3),
            new_text: String::from("new"),
            utf16: false,
        }];
        (path.to_path_buf(), edits)
    };
    let edits = [edit(&plain), edit(&linked)];
    let refusal = app.apply_rename_edits(&edits).unwrap_err().to_string();
    assert!(refusal.contains("Open it in a tab"), "{refusal}");
    assert_eq!(
        [read(&plain), read(&linked), read(&alias)],
        ["old\n", "old\n", "old\n"]
    );

    std::fs::remove_file(&alias).unwrap();
    app.apply_rename_edits(&edits).unwrap();
    std::fs::hard_link(&linked, &alias).unwrap();
    app.undo_last_refactoring();
    app.confirm_list_picker();
    assert!(
        app.status.starts_with("Undo cancelled,") && app.status.contains("hard links"),
        "{}",
        app.status
    );
    assert_eq!(
        [read(&plain), read(&linked), read(&alias)],
        ["new\n", "new\n", "new\n"]
    );

    // The second swap of a.py is the one putting it back.
    app.undo_last_refactoring();
    let mut swaps = 0;
    crate::guarded_replace::test_hooks::with_before_swap(
        move |target| {
            swaps += 1;
            if swaps == 2 {
                std::fs::write(target, "theirs\n")?;
            }
            Ok(())
        },
        || app.confirm_list_picker(),
    );
    assert!(
        app.status.contains("Undo failed, could not restore a.py"),
        "{}",
        app.status
    );
    assert_eq!(read(&plain), "theirs\n");
    assert_eq!(read(&linked), "new\n");
}

/// Rename replies are refused when a target buffer was edited since the
/// baseline, still apply after a caret move, still rewrite untouched closed
/// files when another buffer changed, and apply when no baseline was recorded.
#[test]
fn rename_reply_guards_against_edits_since_baseline() {
    // Edited target buffer -> refused.
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, file) = app_with_calc_open(&tmp);
    app.rename_baseline = app.editor.edit_seqs();
    type_a_header_line(&mut app);
    app.land_rename(Some(rename_total_to_sum(&file)));
    assert_eq!(
        app.editor.lines.join("\n"),
        "# header\ntotal = 1\nprint(total)\ntotal += 2"
    );
    assert_eq!(
        app.status,
        "Rename cancelled: calc.srn changed while the server was working; press F2 again"
    );

    // Caret move without edit -> still applies.
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, file) = app_with_calc_open(&tmp);
    app.rename_baseline = app.editor.edit_seqs();
    app.handle_key(key(KeyCode::Down, KeyModifiers::NONE))
        .unwrap();
    app.land_rename(Some(rename_total_to_sum(&file)));
    assert_eq!(app.editor.lines.join("\n"), "sum = 1\nprint(sum)\nsum += 2");
    assert_eq!(app.status, "Renamed 3 occurrence(s) across 1 file(s)");

    // Open buffer edited, but rename targets a closed file -> rewrites closed file.
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _) = app_with_calc_open(&tmp);
    let closed = app.tree.root.join("other.srn");
    std::fs::write(&closed, "total = 1\nprint(total)\ntotal += 2\n").unwrap();
    app.rename_baseline = app.editor.edit_seqs();
    type_a_header_line(&mut app);
    app.land_rename(Some(rename_total_to_sum(&closed)));
    assert_eq!(
        std::fs::read_to_string(&closed).unwrap(),
        "sum = 1\nprint(sum)\nsum += 2\n"
    );
    assert_eq!(app.status, "Renamed 3 occurrence(s) across 1 file(s)");

    // No baseline recorded -> applies as before.
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, file) = app_with_calc_open(&tmp);
    app.land_rename(Some(rename_total_to_sum(&file)));
    assert_eq!(app.editor.lines[0], "sum = 1");
    assert!(app.rename_baseline.is_empty());
}

/// File rename targets validate without touching disk, failed moves leave
/// importer files untouched, and edits to files inside a moved folder land at
/// their new path.
#[test]
fn file_move_validation_and_lsp_import_edit_relocation() {
    let tmp = tempfile::tempdir().unwrap();
    let old = tmp.path().join("a.txt");
    std::fs::write(&old, "x").unwrap();
    std::fs::write(tmp.path().join("taken.txt"), "y").unwrap();
    let target = crate::widgets::file_tree::rename_target(tmp.path(), &old, "b.txt").unwrap();
    assert_eq!(target, tmp.path().join("b.txt"));
    assert!(old.exists(), "nothing moved yet");
    assert!(crate::widgets::file_tree::rename_target(tmp.path(), &old, "taken.txt").is_err());

    let root = tmp.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("pkg/sub")).unwrap();
    std::fs::write(root.join("main.rs"), "use pkg;\n").unwrap();
    let mut app = App::new(root.clone()).unwrap();
    let edit = |path: PathBuf| {
        vec![(
            path,
            vec![crate::widgets::editor::TextSpanEdit {
                start: (0, 4),
                end: (0, 7),
                new_text: String::from("pkg::sub::pkg"),
                utf16: false,
            }],
        )]
    };

    // Folder into its own child: refused, and main.rs must not change.
    let pending = PendingFileMove {
        sources: Default::default(),
        request_id: 1,
        op: FileMove::Paste {
            dest_dir: root.join("pkg/sub"),
            paths: vec![root.join("pkg")],
        },
        renames: vec![crate::lsp::manager::FileRenameOp {
            old: root.join("pkg"),
            new: root.join("pkg/sub/pkg"),
            is_dir: true,
        }],
        deadline: std::time::Instant::now(),
        baseline: Vec::new(),
    };
    app.finish_file_move(pending, edit(root.join("main.rs")));
    assert_eq!(
        std::fs::read_to_string(root.join("main.rs")).unwrap(),
        "use pkg;\n"
    );
    assert!(root.join("pkg/sub").is_dir());

    // Edit to a file inside the moved folder lands at its new location.
    std::fs::write(root.join("pkg/lib.rs"), "use pkg;\n").unwrap();
    std::fs::create_dir_all(root.join("dest")).unwrap();
    let pending = PendingFileMove {
        sources: Default::default(),
        request_id: 2,
        op: FileMove::Paste {
            dest_dir: root.join("dest"),
            paths: vec![root.join("pkg")],
        },
        renames: vec![crate::lsp::manager::FileRenameOp {
            old: root.join("pkg"),
            new: root.join("dest/pkg"),
            is_dir: true,
        }],
        deadline: std::time::Instant::now(),
        baseline: Vec::new(),
    };
    app.finish_file_move(pending, edit(root.join("pkg/lib.rs")));
    assert_eq!(
        std::fs::read_to_string(root.join("dest/pkg/lib.rs")).unwrap(),
        "use pkg::sub::pkg;\n"
    );
}

/// #1001: `workspace/applyEdit` applies file creations + text edits in order
/// across open tabs (in-memory undoable edit) and closed files (on disk),
/// powering TypeScript rename-import updates and "Move to a new file".
#[test]
fn workspace_apply_edit_updates_open_and_closed_files_and_creates_new_files() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let index_ts = root.join("src/index.ts");
    let test_ts = root.join("test/cart.test.ts");
    let moved_ts = root.join("src/helper.ts");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("test")).unwrap();
    std::fs::write(&index_ts, "import { total } from './cart.js';\n").unwrap();
    std::fs::write(&test_ts, "import { total } from '../src/cart.js';\n").unwrap();

    let mut app = App::new(root.clone()).unwrap();
    app.editor.open_pinned(&index_ts).unwrap();

    let edit = lsp_types::WorkspaceEdit {
        changes: None,
        document_changes: Some(lsp_types::DocumentChanges::Operations(vec![
            lsp_types::DocumentChangeOperation::Op(lsp_types::ResourceOp::Create(
                lsp_types::CreateFile {
                    uri: lsp_types::Url::from_file_path(&moved_ts).unwrap(),
                    options: None,
                    annotation_id: None,
                },
            )),
            lsp_types::DocumentChangeOperation::Edit(lsp_types::TextDocumentEdit {
                text_document: lsp_types::OptionalVersionedTextDocumentIdentifier {
                    uri: lsp_types::Url::from_file_path(&moved_ts).unwrap(),
                    version: None,
                },
                edits: vec![lsp_types::OneOf::Left(lsp_types::TextEdit {
                    range: lsp_types::Range::new(
                        lsp_types::Position::new(0, 0),
                        lsp_types::Position::new(0, 0),
                    ),
                    new_text: String::from("export const helper = () => 42;\n"),
                })],
            }),
            lsp_types::DocumentChangeOperation::Edit(lsp_types::TextDocumentEdit {
                text_document: lsp_types::OptionalVersionedTextDocumentIdentifier {
                    uri: lsp_types::Url::from_file_path(&index_ts).unwrap(),
                    version: None,
                },
                edits: vec![lsp_types::OneOf::Left(lsp_types::TextEdit {
                    range: lsp_types::Range::new(
                        lsp_types::Position::new(0, 25),
                        lsp_types::Position::new(0, 29),
                    ),
                    new_text: String::from("basket"),
                })],
            }),
            lsp_types::DocumentChangeOperation::Edit(lsp_types::TextDocumentEdit {
                text_document: lsp_types::OptionalVersionedTextDocumentIdentifier {
                    uri: lsp_types::Url::from_file_path(&test_ts).unwrap(),
                    version: None,
                },
                edits: vec![lsp_types::OneOf::Left(lsp_types::TextEdit {
                    range: lsp_types::Range::new(
                        lsp_types::Position::new(0, 30),
                        lsp_types::Position::new(0, 34),
                    ),
                    new_text: String::from("basket"),
                })],
            }),
        ])),
        change_annotations: None,
    };

    let (reply, mut applied) = tokio::sync::oneshot::channel();
    app.apply_server_update(server_update(
        "vtsls",
        crate::lsp::manager::ServerEvent::ApplyEdit {
            label: Some(String::from("Move to a new file")),
            edit,
            reply,
        },
    ));
    assert_eq!(applied.try_recv(), Ok(Ok(())), "edit should succeed");
    assert_eq!(
        std::fs::read_to_string(&moved_ts).unwrap(),
        "export const helper = () => 42;\n"
    );
    assert_eq!(app.editor.lines[0], "import { total } from './basket.js';");
    assert!(app.editor.dirty, "open tab edit stays undoable and dirty");
    assert_eq!(
        std::fs::read_to_string(&test_ts).unwrap(),
        "import { total } from '../src/basket.js';\n"
    );
    assert!(app.editor.undo(), "open tab edit is one undo step");
    assert_eq!(app.editor.lines[0], "import { total } from './cart.js';");
}

/// #1001: server-initiated `workspace/applyEdit` must refuse paths outside the
/// workspace without creating, deleting, or modifying any files.
#[test]
fn workspace_apply_edit_rejects_paths_outside_workspace() {
    let ws = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let ws_root = ws.path().canonicalize().unwrap();
    let out_root = outside.path().canonicalize().unwrap();
    let inside_file = ws_root.join("ok.ts");
    let escape_file = out_root.join("pwn.ts");
    std::fs::write(&inside_file, "const a = 1;\n").unwrap();

    let mut app = App::new(ws_root).unwrap();
    let edit = lsp_types::WorkspaceEdit {
        changes: None,
        document_changes: Some(lsp_types::DocumentChanges::Operations(vec![
            lsp_types::DocumentChangeOperation::Edit(lsp_types::TextDocumentEdit {
                text_document: lsp_types::OptionalVersionedTextDocumentIdentifier {
                    uri: lsp_types::Url::from_file_path(&inside_file).unwrap(),
                    version: None,
                },
                edits: vec![lsp_types::OneOf::Left(lsp_types::TextEdit {
                    range: lsp_types::Range::new(
                        lsp_types::Position::new(0, 6),
                        lsp_types::Position::new(0, 7),
                    ),
                    new_text: String::from("b"),
                })],
            }),
            lsp_types::DocumentChangeOperation::Op(lsp_types::ResourceOp::Create(
                lsp_types::CreateFile {
                    uri: lsp_types::Url::from_file_path(&escape_file).unwrap(),
                    options: None,
                    annotation_id: None,
                },
            )),
        ])),
        change_annotations: None,
    };
    let (reply, mut applied) = tokio::sync::oneshot::channel();
    app.apply_server_update(server_update(
        "vtsls",
        crate::lsp::manager::ServerEvent::ApplyEdit {
            label: None,
            edit,
            reply,
        },
    ));
    let res = applied.try_recv().expect("replied");
    assert!(res.is_err(), "outside-workspace edit must be refused");
    assert!(!escape_file.exists(), "outside file must not be created");
    assert_eq!(
        std::fs::read_to_string(&inside_file).unwrap(),
        "const a = 1;\n",
        "pre-flight rejection must leave earlier workspace files untouched"
    );
}

fn server_file_changes(
    app: &mut App,
    changes: serde_json::Value,
) -> tokio::sync::oneshot::Receiver<Result<(), String>> {
    let (reply, applied) = tokio::sync::oneshot::channel();
    app.apply_server_update(server_update(
        "vtsls",
        crate::lsp::manager::ServerEvent::ApplyEdit {
            label: None,
            edit: serde_json::from_value(serde_json::json!({"documentChanges": changes})).unwrap(),
            reply,
        },
    ));
    applied
}

/// vtsls inserts a replacement import at the same position as the
/// deletion and issues an ignorable create even for the open source.
#[test]
fn vtsls_move_preserves_the_open_source_and_creates_the_destination() {
    use serde_json::json;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let mut app = app_with_open_file(
        &root,
        "cart.ts",
        "export const total = 1;\n\nexport const n = total;\n",
    );
    let src = lsp_types::Url::from_file_path(root.join("cart.ts")).unwrap();
    let dst = lsp_types::Url::from_file_path(root.join("total.ts")).unwrap();
    let at = |line| json!({"line":line, "character":0});
    let insert = |value| json!({"range":{"start":at(0),"end":at(0)},"newText":value});
    let mut answer = server_file_changes(
        &mut app,
        json!([
            {"kind":"create","uri":src,"options":{"ignoreIfExists":true}},
            {"kind":"create","uri":dst,"options":{"ignoreIfExists":true}},
            {"textDocument":{"uri":src, "version":null},"edits":[
                insert("import { total } from './total';\n\n"),
                {"range":{"start":at(0),"end":at(2)}, "newText":""}
            ]},
            {"textDocument":{"uri":dst, "version":null},"edits":[insert("export const total = 1;\n")]}
        ]),
    );
    assert_eq!(answer.try_recv(), Ok(Ok(())));
    assert_eq!(app.editor.lines[0], "import { total } from './total';");
    assert_eq!(app.editor.lines[2], "export const n = total;");
    assert!(app.editor.dirty);
    assert_eq!(
        std::fs::read_to_string(root.join("total.ts")).unwrap(),
        "export const total = 1;\n"
    );
}

#[test]
fn workspace_file_operations_require_confirmation_and_recheck_before_writing() {
    use serde_json::json;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let mut app = App::new(root.clone()).unwrap();
    let a = root.join("old.ts");
    let b = root.join("new.ts");
    let c = root.join("unused.ts");
    let uri = |p: &Path| lsp_types::Url::from_file_path(p).unwrap();
    std::fs::write(&a, "first").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&a, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    std::fs::write(&c, "unused").unwrap();
    let changes = json!([
        {"kind": "rename", "oldUri": uri(&a), "newUri": uri(&b)},
        {"textDocument": {"uri": uri(&b), "version": null}, "edits": [{
            "range": {"start": {"line":0, "character": 0}, "end": {"line":0,"character":5}},
            "newText":"renamed"
        }]},
        {"kind": "delete", "uri": uri(&c)}
    ]);
    let mut cancelled = server_file_changes(&mut app, changes.clone());
    assert!(
        app.list_picker
            .as_ref()
            .unwrap()
            .title
            .contains("delete unused.ts")
    );
    app.handle_list_picker_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert!(matches!(
        cancelled.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Closed)
    ));
    assert!(a.is_file() && c.is_file() && !b.exists());

    let approve = |app: &mut App| {
        app.handle_list_picker_key(key(KeyCode::Down, KeyModifiers::NONE));
        app.handle_list_picker_key(key(KeyCode::Enter, KeyModifiers::NONE));
    };
    let mut stale = server_file_changes(&mut app, changes.clone());
    std::fs::write(&c, "late edit").unwrap();
    approve(&mut app);
    assert!(stale.try_recv().unwrap().is_err());
    assert_eq!(std::fs::read_to_string(&c).unwrap(), "late edit");
    assert!(a.is_file() && !b.exists());

    let mut accepted = server_file_changes(&mut app, changes);
    approve(&mut app);
    assert_eq!(accepted.try_recv(), Ok(Ok(())));
    assert_eq!(std::fs::read_to_string(&b).unwrap(), "renamed");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(b.metadata().unwrap().permissions().mode() & 0o777, 0o700);
    }
    assert!(!c.exists() && !a.exists());
}

#[test]
fn malformed_ranges_stale_versions_and_open_file_deletes_leave_the_whole_batch_untouched() {
    use serde_json::json;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let mut app = app_with_open_file(&root, "cart.ts", "let total = 1;");
    let file = lsp_types::Url::from_file_path(root.join("cart.ts")).unwrap();
    let create = root.join("unused.ts");
    let text = |version, end| {
        json!({
            "textDocument": {"uri": file, "version": version},
            "edits": [{"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":end}},
                "newText":"const"}]
        })
    };
    for invalid in [
        text(Some(394), 3),
        text(None, 999),
        json!({"kind":"delete", "uri": file}),
        json!({"kind":"create", "uri":"untitled:demo"}),
        json!({"kind":"delete","uri":lsp_types::Url::from_file_path(&root).unwrap(), "options":{"recursive":true}}),
    ] {
        let mut reply = server_file_changes(
            &mut app,
            json!([
                {"kind":"create","uri":lsp_types::Url::from_file_path(&create).unwrap()}, invalid
            ]),
        );
        assert!(reply.try_recv().unwrap().is_err());
        assert!(!create.exists() && !app.editor.dirty);
        assert_eq!(app.editor.lines[0], "let total = 1;");
    }
}

/// #1001: whole-file edits ending at `(ed.lines.len(), 0)` must validate on a
/// newline-terminated open buffer (matching `document_text()`), while a
/// non-zero column on that virtual row or a file without a final newline is
/// still rejected.
#[test]
fn workspace_apply_edit_accepts_final_newline_eof_row_and_rejects_stale_queued_changes() {
    use serde_json::json;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let mut app = app_with_open_file(&root, "cart.ts", "x = 1;\n");
    let path = root.join("cart.ts");
    let uri = lsp_types::Url::from_file_path(&path).unwrap();

    // Non-zero column on the empty trailing-newline row is still out of range.
    let mut bad_col = server_file_changes(
        &mut app,
        json!([{
            "textDocument": {"uri": uri, "version": null},
            "edits": [{
                "range": {"start": {"line": 0, "character": 0}, "end": {"line": 1, "character": 1}},
                "newText": "x = 2;\n"
            }]
        }]),
    );
    assert!(bad_col.try_recv().unwrap().is_err());
    assert_eq!(app.editor.document_text(), "x = 1;\n");

    // Replacing (0, 0)..(1, 0) covers the whole newline-terminated document.
    let mut whole_file = server_file_changes(
        &mut app,
        json!([{
            "textDocument": {"uri": uri, "version": null},
            "edits": [{
                "range": {"start": {"line": 0, "character": 0}, "end": {"line": 1, "character": 0}},
                "newText": "x = 2;\n"
            }]
        }]),
    );
    assert_eq!(whole_file.try_recv(), Ok(Ok(())));
    assert_eq!(app.editor.document_text(), "x = 2;\n");

    // Simulate `sync_lsp()` queuing `ChangeDoc` for the current `edit_seq`
    // while the LSP worker still reports the older wire version/sequence.
    let manager = crate::lsp::LspManager::new(root.clone()).unwrap();
    let current_seq = app.editor.edit_seq;
    let older_seq = current_seq.saturating_sub(1);
    app.lsp.last_seen.insert(path.clone(), current_seq);
    manager.seed_document_sync_for_test(path.clone(), Some(0), Some(older_seq), Some(current_seq));
    app.lsp.manager = Some(manager);

    // Both versioned (for the older wire version 0) and unversioned edits must
    // be refused while the newer edit_seq is still queued.
    for ver in [json!(0), json!(null)] {
        let mut stale = server_file_changes(
            &mut app,
            json!([{
                "textDocument": {"uri": uri, "version": ver},
                "edits": [{
                    "range": {"start": {"line": 0, "character": 4}, "end": {"line": 0, "character": 5}},
                    "newText": "9"
                }]
            }]),
        );
        assert!(
            stale.try_recv().unwrap().is_err(),
            "stale edit with version={ver} must be rejected while newer ChangeDoc is queued"
        );
        assert_eq!(app.editor.document_text(), "x = 2;\n");
    }

    // Once the worker catches up to `current_seq` at wire version 1, only
    // version 1 (not version 0) is accepted.
    app.lsp
        .manager
        .as_ref()
        .unwrap()
        .seed_document_sync_for_test(path.clone(), Some(1), Some(current_seq), Some(current_seq));
    let mut old_ver = server_file_changes(
        &mut app,
        json!([{
            "textDocument": {"uri": uri, "version": 0},
            "edits": [{
                "range": {"start": {"line": 0, "character": 4}, "end": {"line": 0, "character": 5}},
                "newText": "9"
            }]
        }]),
    );
    assert!(old_ver.try_recv().unwrap().is_err());

    let mut fresh = server_file_changes(
        &mut app,
        json!([{
            "textDocument": {"uri": uri, "version": 1},
            "edits": [{
                "range": {"start": {"line": 0, "character": 4}, "end": {"line": 0, "character": 5}},
                "newText": "3"
            }]
        }]),
    );
    assert_eq!(fresh.try_recv(), Ok(Ok(())));
    assert_eq!(app.editor.document_text(), "x = 3;\n");

    // Sequence-less replacement (e.g. sync_approval_check sending proposal
    // text via change_doc) invalidates editor correspondence so both
    // versioned and unversioned edits are refused until sequence-aware sync.
    let current_seq = app.editor.edit_seq;
    app.lsp.last_seen.insert(path.clone(), current_seq);
    app.lsp
        .manager
        .as_ref()
        .unwrap()
        .seed_document_sync_for_test(path.clone(), Some(2), Some(current_seq), Some(current_seq));
    app.lsp
        .manager
        .as_ref()
        .unwrap()
        .change_doc(path.clone(), String::from("let temp = 2;\n"));
    for ver in [json!(2), json!(null)] {
        let mut held = server_file_changes(
            &mut app,
            json!([{
                "textDocument": {"uri": uri, "version": ver},
                "edits": [{
                    "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 1}},
                    "newText": "y"
                }]
            }]),
        );
        assert!(
            held.try_recv().unwrap().is_err(),
            "edit with version={ver} must be refused while sequence-less change_doc holds the doc"
        );
        assert_eq!(app.editor.document_text(), "x = 3;\n");
    }
}

#[test]
fn rename_response_with_file_rename_applies_text_and_resource_operations() {
    use serde_json::json;
    let ws = tempfile::tempdir().unwrap();
    let root = ws.path().canonicalize().unwrap();
    let foo = root.join("foo.rs");
    let bar = root.join("bar.rs");
    std::fs::write(&foo, "pub fn hi() {}\n").unwrap();
    let mut app = app_with_open_file(&root, "lib.rs", "mod foo;\n");
    let lib = root.join("lib.rs");
    let baseline = app.edit_seqs_in_every_group();
    let edit: lsp_types::WorkspaceEdit = serde_json::from_value(json!({
        "documentChanges": [
            {
                "textDocument": {"uri": lsp_types::Url::from_file_path(&lib).unwrap(), "version": null},
                "edits": [{
                    "range": {"start": {"line": 0, "character": 4}, "end": {"line": 0, "character": 7}},
                    "newText": "bar"
                }]
            },
            {
                "kind": "rename",
                "oldUri": lsp_types::Url::from_file_path(&foo).unwrap(),
                "newUri": lsp_types::Url::from_file_path(&bar).unwrap()
            }
        ]
    }))
    .unwrap();
    let ops = crate::lsp::manager::parse_workspace_edit_ops(&edit);
    app.submit_server_edit(
        String::from("rust-analyzer"),
        Some(String::from("Rename")),
        ops,
        crate::app::language_servers::EditOrigin::Rename { baseline },
    );
    // Confirm the file rename in the picker.
    let picker = app.list_picker.as_mut().expect("file rename confirmation");
    picker.selected = 1;
    app.confirm_list_picker();
    assert!(!foo.exists(), "old module file should be moved");
    assert_eq!(std::fs::read_to_string(&bar).unwrap(), "pub fn hi() {}\n");
    assert_eq!(app.editor.document_text(), "mod bar;\n");
}

#[cfg(unix)]
#[test]
fn workspace_rename_overwrite_preserves_source_permissions_and_avoids_partial_writes() {
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;
    let ws = tempfile::tempdir().unwrap();
    let root = ws.path().canonicalize().unwrap();
    let secret = root.join("secret.txt");
    let public = root.join("public.txt");
    std::fs::write(&secret, "top-secret\n").unwrap();
    std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::write(&public, "old-public\n").unwrap();
    std::fs::set_permissions(&public, std::fs::Permissions::from_mode(0o644)).unwrap();

    let mut app = App::new(root.clone()).unwrap();
    let mut rx = server_file_changes(
        &mut app,
        json!([{
            "kind": "rename",
            "oldUri": lsp_types::Url::from_file_path(&secret).unwrap(),
            "newUri": lsp_types::Url::from_file_path(&public).unwrap(),
            "options": {"overwrite": true}
        }]),
    );
    let picker = app.list_picker.as_mut().expect("rename overwrite prompt");
    picker.selected = 1;
    app.confirm_list_picker();
    assert_eq!(rx.try_recv(), Ok(Ok(())));
    assert!(!secret.exists());
    assert_eq!(std::fs::read_to_string(&public).unwrap(), "top-secret\n");
    let mode = std::fs::metadata(&public).unwrap().permissions().mode() & 0o777;
    assert_eq!(
        mode, 0o600,
        "overwritten destination must keep 0600 source permissions, got {mode:o}"
    );
}

#[cfg(unix)]
#[test]
fn workspace_operations_refuse_symlinks_dangling_links_and_outside_hard_links() {
    use serde_json::json;
    use std::os::unix::fs::symlink;
    let ws = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let root = ws.path().canonicalize().unwrap();
    let outside = other.path().join("keep.ts");
    std::fs::write(&outside, "keep").unwrap();
    let mut app = App::new(root.clone()).unwrap();
    symlink(other.path(), root.join("escape")).unwrap();
    symlink(other.path().join("missing"), root.join("dangling")).unwrap();
    std::fs::hard_link(&outside, root.join("alias")).unwrap();
    for leaf in [
        "escape/keep.ts",
        "escape/new/sub.ts",
        "dangling",
        "alias",
        ".git/config",
    ] {
        let mut result = server_file_changes(
            &mut app,
            json!([{
                "kind": "create", "uri": lsp_types::Url::from_file_path(root.join(leaf)).unwrap(), "options":{"overwrite":true}
            }]),
        );
        assert!(result.try_recv().unwrap().is_err(), "{leaf}");
    }
    assert_eq!(std::fs::read_to_string(outside).unwrap(), "keep");
    assert!(!other.path().join("new").exists());
    assert!(!other.path().join("missing").exists());
}

// ---- Code actions & quick fix ------------------------------------------------

/// A server offering a deferred Organize Imports only when asked for it.
/// The unrelated preferred quick fix tests clients of servers that ignore
/// the filter. The format reply exposes the exact text sent after resolution.
const SOURCE_ACTIONS_STUB: &str = r#"
import pathlib
log = open(pathlib.Path(__file__).with_suffix(".log"), "a")
documents = {}
text = ""
uri = ""
def replacement(value):
    return {"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":len(text.splitlines()[0])}},"newText":value}
while (m := read_msg()) is not None:
    method = m.get("method")
    p = m.get("params") or {}
    result = None
    if method == "initialize":
        result = {"capabilities":{"codeActionProvider":{"resolveProvider":True},"documentFormattingProvider":True,"textDocumentSync":1}}
    elif method == "textDocument/didOpen":
        documents[p["textDocument"]["uri"]] = p["textDocument"]["text"]
    elif method == "textDocument/didChange":
        documents[p["textDocument"]["uri"]] = p["contentChanges"][-1]["text"]
    elif method == "textDocument/codeAction":
        uri = p["textDocument"]["uri"]
        text = documents[uri]
        only = p["context"].get("only")
        log.write(json.dumps(only) + "\n")
        result = [{"title":"Wrong kind","kind":"quickfix","isPreferred":True}]
        if only == ["source.organizeImports"]:
            result.append({"title":"Organize Imports","kind":only[0],"data":{"file":uri}})
        elif only == ["source.fixAll"]:
            result.append({"title":"Fix All","kind":"source.fixAll.eslint","edit":{"changes":{uri:[replacement("fixed")]}}})
        elif only == ["source.otherFiles"]:
            other = pathlib.Path(__file__).with_name("victim.py").as_uri()
            result.append({"title":"Edit two files","kind":only[0],"edit":{"changes":{uri:[replacement("bad")],other:[replacement("bad")]}}})
        elif only == ["source.multiFix"]:
            other = pathlib.Path(__file__).with_name("victim.py").as_uri()
            result.extend([
                {"title":"Command only","kind":"source.multiFix.cmd","command":{"title":"Run","command":"stub.noop"}},
                {"title":"Edit two files","kind":"source.multiFix.multi","edit":{"changes":{uri:[replacement("bad")],other:[replacement("bad")]}}},
                {"title":"Empty resolve","kind":"source.multiFix.empty","data":{"file":uri,"empty":True}},
                {"title":"First fix","kind":"source.multiFix.first","edit":{"changes":{uri:[replacement("first_" + text.splitlines()[0])]}}},
                {"title":"Second fix","kind":"source.multiFix.second","data":{"file":uri,"prefix":"second_"}},
            ])
        elif only == ["source"]:
            result.extend([{"title":"Remove Unused Imports","kind":"source.removeUnusedImports"},
                           {"title":"Sort Imports","kind":"source.sortImports"}])
    elif method == "codeAction/resolve":
        data = p["data"]
        if data.get("empty"):
            result = {**p}
        else:
            prefix = data.get("prefix", "sorted_")
            cur = documents[data["file"]]
            result = {**p,"edit":{"changes":{data["file"]:[replacement(prefix + cur.splitlines()[0])]}}}
    elif method == "textDocument/formatting":
        text = documents[p["textDocument"]["uri"]]
        result = [replacement("formatted_" + text.splitlines()[0])]
    elif method == "exit":
        break
    log.flush()
    if "id" in m:
        send({"jsonrpc":"2.0","id":m["id"],"result":result})
"#;

fn await_source_actions(app: &mut App) {
    crate::test_budget::await_spawned(std::time::Duration::from_secs(8), "code actions", || {
        app.drain_lsp_code_actions();
        app.drain_lsp_format();
        app.code_action_request_id.is_none() && app.save_after_format.is_none()
    });
}

#[test]
fn source_kinds_resolve_before_formatting_and_quick_fixes_do_not_filter() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let file = root.join("m.py");
    let mut app = app_with_open_file(&root, "m.py", "imports\n");
    if !app
        .lsp
        .manager
        .as_ref()
        .unwrap()
        .set_python_stub_for_test(&root, SOURCE_ACTIONS_STUB)
    {
        eprintln!("SKIPPED: python3 not on PATH");
        return;
    }
    app.editor.dirty = true;
    app.save();
    assert!(app.source_save.is_none(), "off by default");
    app.sync_lsp();
    app.start_code_action();
    await_source_actions(&mut app);
    assert_eq!(
        app.list_picker.as_ref().unwrap().rows[0].label,
        "Wrong kind (preferred)"
    );
    app.close_list_picker();

    let mods = KeyModifiers::SHIFT | KeyModifiers::ALT;
    app.handle_key(key(KeyCode::Char('S'), mods)).unwrap();
    await_source_actions(&mut app);
    let menu = app.list_picker.as_ref().expect("source action picker");
    assert_eq!(menu.title, "Source Action");
    assert_eq!(menu.rows.len(), 2);
    app.close_list_picker();
    app.handle_key(key(KeyCode::Char('O'), mods)).unwrap();
    await_source_actions(&mut app);
    assert_eq!(app.editor.lines[0], "sorted_imports", "{}", app.status);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "imports\n");

    app.code_actions_on_save = serde_json::from_value(serde_json::json!({
        "source.organizeImports":"explicit", "source.fixAll":true, "source.delete":false
    }))
    .unwrap();
    app.format_on_save = true;
    app.save();
    assert!(app.source_save.is_some());
    await_source_actions(&mut app);
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "formatted_sorted_fixed\n",
        "{}",
        app.status
    );
    let log = std::fs::read_to_string(root.join("stub.log")).unwrap();
    assert_eq!(
        log.lines().collect::<Vec<_>>(),
        [
            "null",
            r#"["source"]"#,
            r#"["source.organizeImports"]"#,
            r#"["source.fixAll"]"#,
            r#"["source.organizeImports"]"#
        ]
    );
}

#[test]
fn source_actions_keep_language_policy_and_drop_late_or_stale_replies() {
    use serde_json::json;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let file = root.join("m.py");
    let mut app = app_with_open_file(&root, "m.py", "imports\n");
    if !app
        .lsp
        .manager
        .as_ref()
        .unwrap()
        .set_python_stub_for_test(&root, SOURCE_ACTIONS_STUB)
    {
        return;
    }
    let (mapped, unmapped, _) = crate::vscode_settings::map_settings(json!({
        "editor.codeActionsOnSave":{"source.fixAll":"always", "source.organizeImports":true},
        "[python]":{"editor.codeActionsOnSave":{"source.fixAll":"never", "source.addMissingImports":"always"}}
    }).as_object().unwrap());
    assert!(unmapped.is_empty());
    let prefs: crate::prefs::Prefs = serde_json::from_value(json!(mapped)).unwrap();
    app.apply_merged_settings(&prefs);
    let kinds = |a: &App, auto| {
        a.save_action_kinds(&a.editor, auto)
            .into_iter()
            .collect::<Vec<_>>()
    };
    assert_eq!(
        kinds(&app, false),
        ["source.addMissingImports", "source.organizeImports"]
    );
    assert_eq!(kinds(&app, true), ["source.addMissingImports"]);
    app.editor.insert_char('a');
    app.save();
    assert!(app.source_save.is_some());
    app.editor.insert_char('b');
    await_source_actions(&mut app);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "abimports\n");
    app.editor.insert_char('c');
    app.save();
    let deadline = app.format_save_deadline.unwrap();
    assert!(app.drain_lsp_format_at(deadline));
    assert!(app.source_save.is_none() && app.code_action_request_id.is_none());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "abcimports\n");
    // Nor does an answer land after a switch away from its server (#1066).
    app.editor.insert_char('d');
    app.save();
    assert!(app.source_save.is_some());
    app.set_editor_language("plaintext");
    await_source_actions(&mut app);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "abcdimports\n");
}

#[test]
fn save_all_runs_explicit_actions_in_the_background_and_refuses_multi_file_changes() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let file = root.join("m.py");
    let active = root.join("other.py");
    let other = root.join("victim.py");
    std::fs::write(&active, "active\n").unwrap();
    std::fs::write(&other, "keepme\n").unwrap();
    let mut app = app_with_open_file(&root, "m.py", "prior\n");
    if !app
        .lsp
        .manager
        .as_ref()
        .unwrap()
        .set_python_stub_for_test(&root, SOURCE_ACTIONS_STUB)
    {
        return;
    }
    app.code_actions_on_save = serde_json::from_value(serde_json::json!({
        "source.fixAll":"explicit", "source.otherFiles":true,
    }))
    .unwrap();
    app.editor.insert_char('1');
    app.editor.open_pinned(&active).unwrap();
    app.editor.insert_char('2');
    app.save_all();
    assert_eq!(app.auto_format_save_queue.len(), 1);
    assert!(
        app.status.contains("running source actions"),
        "{}",
        app.status
    );
    await_source_actions(&mut app);
    for path in [&active, &file] {
        assert_eq!(
            std::fs::read_to_string(path).unwrap(),
            "fixed\n",
            "{}",
            app.status
        );
    }
    assert_eq!(app.editor.path.as_deref(), Some(active.as_path()));
    assert_eq!(std::fs::read_to_string(&other).unwrap(), "keepme\n");
    assert_eq!(app.unsaved_count(), 0);
}

#[test]
fn source_save_runs_every_matching_action_and_skips_unsupported_ones() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let file = root.join("m.py");
    let other = root.join("victim.py");
    std::fs::write(&other, "keepme\n").unwrap();
    let mut app = app_with_open_file(&root, "m.py", "start\n");
    if !app
        .lsp
        .manager
        .as_ref()
        .unwrap()
        .set_python_stub_for_test(&root, SOURCE_ACTIONS_STUB)
    {
        eprintln!("SKIPPED: python3 not on PATH");
        return;
    }
    app.code_actions_on_save = serde_json::from_value(serde_json::json!({
        "source.multiFix": true,
    }))
    .unwrap();
    app.editor.dirty = true;
    app.save();
    assert!(app.source_save.is_some());
    await_source_actions(&mut app);
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "second_first_start\n",
        "{}",
        app.status
    );
    assert_eq!(std::fs::read_to_string(&other).unwrap(), "keepme\n");
}

fn quick_fix_renaming_total(file: &Path) -> crate::lsp::manager::CodeActionItem {
    crate::lsp::manager::CodeActionItem {
        title: String::from("Rename to sum"),
        kind: None,
        server: String::from("slowrename"),
        edits: Ok(rename_total_to_sum(file)
            .into_iter()
            .map(
                |(path, edits)| crate::lsp::manager::WorkspaceEditOp::TextEdits {
                    path,
                    edits,
                    version: None,
                },
            )
            .collect()),
        command: None,
        needs_resolve: false,
        resolve_action: None,
        is_preferred: false,
    }
}

fn diag_on_line(line: u32, message: &str) -> crate::lsp::manager::Diagnostic {
    crate::lsp::manager::Diagnostic {
        start_line: line,
        start_char: 0,
        end_line: line,
        end_char: 1,
        severity: crate::lsp::manager::DiagnosticSeverity::Warning,
        message: String::from(message),
        tags: Default::default(),
        code: None,
        origin: None,
    }
}

const QUICK_FIX_BODY: &str = "def f():\n    a = 1\n    b = 2\n    c = 3\n    return a\n";

#[test]
fn quick_fix_inside_a_conflict_opens_the_merge_picker() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "a.rs", CONFLICTED_BODY);
    app.editor.cursor_row = 2; // inside the ours section
    app.start_code_action();
    let picker = app
        .list_picker
        .as_ref()
        .expect("Quick Fix inside a conflict must open the merge picker without an LSP round-trip");
    assert_eq!(
        picker.purpose,
        crate::widgets::list_picker::ListPurpose::MergeConflict
    );
    assert_eq!(
        picker.rows.len(),
        3,
        "Accept Current / Accept Incoming / Accept Both"
    );
}

/// #1252: code action requests send the normalized UTF-16 selection range (or
/// fall back to the caret point when unselected/empty) along with every
/// diagnostic overlapping the selected lines.
#[test]
fn code_action_request_sends_normalized_utf16_selection_and_matching_diagnostics() {
    use crate::widgets::editor::EditorSelection;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "f.py", QUICK_FIX_BODY);
    let path = app.editor.path.clone().unwrap();
    app.editor.apply_diagnostics(
        path,
        vec![
            diag_on_line(1, "a unused"),
            diag_on_line(2, "b unused"),
            diag_on_line(4, "outside"),
        ],
    );

    // Forward selection spans whole range.
    app.editor.selection = Some(EditorSelection {
        anchor: (1, 0),
        head: (3, 0),
    });
    (app.editor.cursor_row, app.editor.cursor_col) = (3, 0);
    let (start, end, _) = app.code_action_request();
    assert_eq!((start, end), ((1, 0), (3, 0)));

    // Backwards selection is normalized start-first and includes selected lines' diags.
    app.editor.selection = Some(EditorSelection {
        anchor: (2, 9),
        head: (1, 4),
    });
    (app.editor.cursor_row, app.editor.cursor_col) = (1, 4);
    let (start, end, diagnostics) = app.code_action_request();
    assert_eq!((start, end), ((1, 4), (2, 9)));
    let messages: Vec<&str> = diagnostics.iter().map(|d| d.message.as_str()).collect();
    assert_eq!(messages, ["a unused", "b unused"]);

    // No selection asks about caret point and only caret line's diagnostics.
    app.editor.selection = None;
    (app.editor.cursor_row, app.editor.cursor_col) = (2, 6);
    let (start, end, diagnostics) = app.code_action_request();
    assert_eq!((start, end), ((2, 6), (2, 6)));
    let messages: Vec<&str> = diagnostics.iter().map(|d| d.message.as_str()).collect();
    assert_eq!(messages, ["b unused"]);

    // Empty selection falls back to caret.
    app.editor.selection = Some(EditorSelection {
        anchor: (3, 4),
        head: (3, 4),
    });
    (app.editor.cursor_row, app.editor.cursor_col) = (3, 4);
    let (start, end, _) = app.code_action_request();
    assert_eq!((start, end), ((3, 4), (3, 4)));

    // Selection columns convert to UTF-16 units (`🙂🙂`: chars 5..7 -> UTF-16 5..9).
    let mut app = app_with_open_file(tmp.path(), "emoji.py", "s = \"🙂🙂\"\n");
    app.editor.selection = Some(EditorSelection {
        anchor: (0, 5),
        head: (0, 7),
    });
    (app.editor.cursor_row, app.editor.cursor_col) = (0, 7);
    let (start, end, _) = app.code_action_request();
    assert_eq!((start, end), ((0, 5), (0, 9)));
}

/// Applying a quick fix refuses stale baselines, applies edits to untouched
/// buffers, reports `"Ran ..."` for command-only actions, and reports edits
/// when both edits and a follow-up command are present.
#[test]
fn apply_code_action_guards_baseline_and_reports_edits_or_commands() {
    // Edited since baseline -> refused.
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, file) = app_with_calc_open(&tmp);
    app.code_action_baseline = app.editor.edit_seqs();
    type_a_header_line(&mut app);
    app.apply_code_action(quick_fix_renaming_total(&file));
    assert_eq!(
        app.editor.lines.join("\n"),
        "# header\ntotal = 1\nprint(total)\ntotal += 2"
    );
    assert_eq!(
        app.status,
        "Quick fix cancelled: calc.srn changed while the server was working; try it again"
    );

    // Untouched buffer -> applies edits.
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, file) = app_with_calc_open(&tmp);
    app.code_action_baseline = app.editor.edit_seqs();
    app.apply_code_action(quick_fix_renaming_total(&file));
    assert_eq!(app.editor.lines.join("\n"), "sum = 1\nprint(sum)\nsum += 2");
    assert_eq!(
        app.status,
        "Rename to sum: changed 3 edit(s) across 1 file(s)"
    );

    // Command-only quick fix reports "Ran ...".
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _file) = app_with_calc_open(&tmp);
    app.apply_code_action(crate::lsp::manager::CodeActionItem {
        title: String::from("Browse gopls feature documentation"),
        kind: None,
        server: String::from("gopls"),
        edits: Ok(Vec::new()),
        command: Some(crate::lsp::manager::CodeActionCommand {
            command: String::from("gopls.doc.features"),
            arguments: Vec::new(),
        }),
        needs_resolve: false,
        resolve_action: None,
        is_preferred: false,
    });
    assert_eq!(app.status, "Ran Browse gopls feature documentation");

    // Both edits and command -> reports the edits.
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, file) = app_with_calc_open(&tmp);
    app.code_action_baseline = app.editor.edit_seqs();
    let mut item = quick_fix_renaming_total(&file);
    item.command = Some(crate::lsp::manager::CodeActionCommand {
        command: String::from("srn.reindex"),
        arguments: Vec::new(),
    });
    app.apply_code_action(item);
    assert!(
        app.status.starts_with("Rename to sum: changed "),
        "{}",
        app.status
    );
}

// ---- Linked editing, selection ranges & color presentations ------------------

/// #254, #1299: linked editing mirrors keystrokes to the paired range, clears
/// when the caret leaves the set, and does not re-ask after a `null` reply at
/// an unmoved caret.
#[test]
fn linked_editing_mirrors_clears_on_exit_and_caches_null_replies() {
    let tmp = tempfile::tempdir().unwrap();
    let html = tmp.path().join("page.html");
    std::fs::write(&html, "<title>t</title>\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&html).unwrap();
    app.focus_pane(Pane::Editor);
    app.editor
        .set_linked_ranges(&[(0, 1, 0, 6), (0, 10, 0, 15)]);
    (app.editor.cursor_row, app.editor.cursor_col) = (0, 6);
    app.handle_key(key(KeyCode::Char('s'), KeyModifiers::NONE))
        .unwrap();
    assert!(app.tick_linked_editing(), "the keystroke mirrored");
    assert_eq!(app.editor.lines[0], "<titles>t</titles>");

    (app.editor.cursor_row, app.editor.cursor_col) = (0, 9);
    app.tick_linked_editing();
    assert!(!app.editor.has_linked_ranges());
    app.handle_key(key(KeyCode::Char('x'), KeyModifiers::NONE))
        .unwrap();
    assert!(!app.tick_linked_editing());
    assert_eq!(app.editor.lines[0], "<titles>tx</titles>");

    // A `null` answer is not re-asked across repeated wakes while unmoved.
    let mut app = linked_ts_app(tmp.path());
    app.tick_linked_editing();
    let sent: Vec<u64> = (0..100).filter_map(|_| linked_wake(&mut app)).collect();
    assert_eq!(
        sent.len(),
        1,
        "one request for an unmoved caret over 100 wakes, not {}",
        sent.len()
    );
}

#[test]
fn a_caret_move_between_selection_range_request_and_reply_drops_the_stale_chains() {
    // #272 review: a click moves the caret WITHOUT bumping edit_seq, so
    // the pending gate must also compare the cursor positions the
    // request was fired for — the old caret's chains must not apply at
    // the new spot.
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("lib.rs"),
        "fn main() {\n    let value = 1;\n}\n",
    )
    .unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&tmp.path().join("lib.rs")).unwrap();
    app.focus_pane(Pane::Editor);
    app.editor.cursor_row = 1;
    app.editor.cursor_col = 9;
    app.run_command(crate::widgets::command_palette::Command::ExpandSelection);
    assert!(app.selection_range_request.is_some(), "request in flight");
    // A caret move (no edit) before the reply lands.
    app.editor.clear_selection();
    app.editor.cursor_row = 0;
    app.editor.cursor_col = 0;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.selection_range_request.is_some() && std::time::Instant::now() < deadline {
        app.drain_lsp_selection_ranges();
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        app.selection_range_request.is_none(),
        "the stale reply cleared the pending slot"
    );
    assert!(
        app.editor.selection.is_none(),
        "the old caret's chains were dropped, not applied at the new caret"
    );
}

/// #277: Change Color Presentation requires a color under the caret, defers the
/// picker onto the LSP reply, and refuses stale picks after a buffer edit.
#[test]
fn color_presentation_requests_defers_and_refuses_stale_picks() {
    use crate::lsp::manager::ColorItem;
    use crate::widgets::command_palette::Command;
    use crate::widgets::editor::TextSpanEdit;
    use crate::widgets::list_picker::{ListPicker, ListPurpose, ListRow};

    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("style.css");
    std::fs::write(&path, "a { color: #ff0000; }\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&path).unwrap();
    app.focus_pane(Pane::Editor);

    // No color at cursor -> refused up front.
    (app.editor.cursor_row, app.editor.cursor_col) = (0, 2);
    app.run_command(Command::ChangeColorPresentation);
    assert_eq!(app.status, "No color value at the cursor");

    // Color present -> requests presentations and drains empty reply.
    app.editor.apply_document_colors(
        path.clone(),
        vec![ColorItem {
            line: 0,
            character: 11,
            end_line: 0,
            end_character: 18,
            red: 255,
            green: 0,
            blue: 0,
            raw: (1.0, 0.0, 0.0, 1.0),
        }],
    );
    (app.editor.cursor_row, app.editor.cursor_col) = (0, 12);
    app.run_command(Command::ChangeColorPresentation);
    assert_eq!(app.status, "Fetching color presentations…");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.color_presentations_request.is_some() && std::time::Instant::now() < deadline {
        app.drain_lsp_color_presentations();
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(app.status, "No color presentations offered here");

    // Buffer edit while picker is open refuses the stale pick.
    app.pending_color_presentations = vec![(
        String::from("rgb(255, 0, 0)"),
        vec![TextSpanEdit {
            start: (0, 11),
            end: (0, 18),
            new_text: String::from("rgb(255, 0, 0)"),
            utf16: false,
        }],
    )];
    app.pending_color_context = Some((path, app.editor.edit_seq));
    app.open_list_picker(
        ListPicker::new(
            ListPurpose::ColorPresentation,
            "Change Color Presentation",
            vec![ListRow {
                id: String::from("0"),
                label: String::from("rgb(255, 0, 0)"),
            }],
        ),
        "empty",
    );
    app.editor.insert_char('x');
    let before = app.editor.lines[0].clone();
    app.confirm_list_picker();
    assert_eq!(app.editor.lines[0], before, "no stale edit applied");
    assert_eq!(
        app.status,
        "The buffer changed — re-run Change Color Presentation"
    );
    assert!(app.pending_color_presentations.is_empty());
}

// ---- Formatting: format on save, document, selection & on-type ---------------

/// The issue's `week.notes`, with `bread` added after `milk`: the buffer a
/// format request is sent for.
fn app_with_week_notes(tmp: &tempfile::TempDir) -> (App, PathBuf) {
    let mut app = app_with_open_file(
        tmp.path(),
        "week.notes",
        "# shopping list\nmilk\neggs\n# todo\ncall bob\npay rent\n",
    );
    let file = app.editor.path.clone().unwrap();
    insert_at_line_end(&mut app, 1, "\nbread");
    (app, file)
}

/// Puts the caret at the end of `row` and inserts `text` straight into the
/// editor's buffer, `\n` as a new line. No keystroke goes through
/// `App::handle_key`, as it does with [`type_keys`].
fn insert_at_line_end(app: &mut App, row: usize, text: &str) {
    app.editor.cursor_row = row;
    app.editor.cursor_col = app.editor.lines[row].chars().count();
    for c in text.chars() {
        if c == '\n' {
            app.editor.insert_newline();
        } else {
            app.editor.insert_char(c);
        }
    }
}

/// What the request path records when it sends `textDocument/formatting`.
fn send_format_request(app: &mut App, file: &Path, on_save: bool) {
    app.format_request_id = Some(41);
    app.format_request_seq = app.format_target_seq(file);
    if on_save {
        app.save_after_format = Some(file.to_path_buf());
    }
}

/// The formatter's answer for the text it was sent: upper-case the two
/// `# ` headings, on lines 0 and 4.
fn uppercase_headings() -> Vec<crate::widgets::editor::TextSpanEdit> {
    [(0, "# shopping list"), (4, "# todo")]
        .into_iter()
        .map(|(row, line)| crate::widgets::editor::TextSpanEdit {
            start: (row, 0),
            end: (row, line.len()),
            new_text: line.to_uppercase(),
            utf16: false,
        })
        .collect()
}

const SHOP_PY: &str = "def total(prices):\n    return sum(prices)\n";

/// A format-on-save in flight for `m.py`, with `x` typed and not yet on
/// disk: the state Ctrl+S leaves while it waits on the formatter.
fn app_waiting_on_format_on_save(tmp: &Path) -> (App, PathBuf) {
    let mut app = app_with_open_file(tmp, "m.py", "x = 1\n");
    let file = app.editor.path.clone().unwrap();
    app.editor.insert_char('y');
    app.arm_deferred_save();
    app.format_request_id = Some(41);
    app.format_request_seq = app.format_target_seq(&file);
    (app, file)
}

/// vtsls 0.3.0's on-type reply after typing `if(a>1){return  0;` right
/// after the `{` of `export function f(a: number) {` (#1633), captured with
/// a minimal LSP client. Pairs of edits share a position.
fn vtsls_on_type_reply() -> Vec<crate::widgets::editor::TextSpanEdit> {
    let edit = |col: usize, end: usize, text: &str| crate::widgets::editor::TextSpanEdit {
        start: (0, col),
        end: (0, end),
        new_text: text.to_string(),
        utf16: true,
    };
    vec![
        edit(30, 30, "\n"),
        edit(30, 30, "  "),
        edit(32, 32, " "),
        edit(34, 34, " "),
        edit(35, 35, " "),
        edit(37, 37, " "),
        edit(38, 38, "\n"),
        edit(38, 38, "    "),
        edit(44, 46, " "),
    ]
}

/// #1440: ToggleFormatOnSave flips and reports the preference, eligibility
/// requires preference + formatter + code file, and `[language]` settings
/// blocks override the global format-on-save setting in either direction.
#[test]
fn format_on_save_toggle_eligibility_and_language_overrides() {
    let tmp = tempfile::tempdir().unwrap();
    let py = tmp.path().join("m.py");
    std::fs::write(&py, "x=1\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.format_on_save = false;
    app.run_command(crate::widgets::command_palette::Command::ToggleFormatOnSave);
    assert!(app.format_on_save);
    assert!(app.status.contains("on") || app.status.contains("On"));
    app.run_command(crate::widgets::command_palette::Command::ToggleFormatOnSave);
    assert!(!app.format_on_save);

    app.editor.open(&py).unwrap();
    assert!(!app.format_on_save_eligible(true), "pref off");
    app.format_on_save = true;
    assert!(!app.format_on_save_eligible(false), "no formatter");
    assert!(app.format_on_save_eligible(true), "pref + formatter + code");

    let (tmp, mut app) = app_with_vscode_settings(r#"{ "[c]": { "editor.formatOnSave": true } }"#);
    assert!(!app.format_on_save, "global stays off");
    app.editor.open(&tmp.path().join("m.c")).unwrap();
    assert!(app.format_on_save_eligible(true), ".c formats");
    app.editor.open(&tmp.path().join("m.py")).unwrap();
    assert!(!app.format_on_save_eligible(true), ".py keeps global off");

    let (tmp, mut app) = app_with_vscode_settings(
        r#"{ "editor.formatOnSave": true, "[markdown]": { "editor.formatOnSave": false } }"#,
    );
    app.editor.open(&tmp.path().join("README.md")).unwrap();
    assert!(!app.format_on_save_eligible(true), "Markdown excluded");
    app.editor.open(&tmp.path().join("m.py")).unwrap();
    assert!(app.format_on_save_eligible(true), "other languages format");
}

/// #1499: a project `defaultFormatter` croft does not run saves unformatted and
/// notifies once, while no formatter or a formatter croft runs still formats.
#[test]
fn format_on_save_respects_project_default_formatter() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join(".vscode")).unwrap();
    std::fs::write(
        tmp.path().join(".vscode/settings.json"),
        r#"{ "editor.formatOnSave": true, "editor.defaultFormatter": "biomejs.biome" }"#,
    )
    .unwrap();
    let mut app = app_with_open_file(tmp.path(), "api.ts", "type A =\n  string;\n");
    app.apply_merged_settings(&crate::config_layers::load_merged(Some(tmp.path())).prefs);
    assert!(app.format_on_save);
    assert_eq!(app.default_formatter.as_deref(), Some("biomejs.biome"));
    let file = app.editor.path.clone().unwrap();
    app.editor.insert_char('x');
    app.format_and_save(true);
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "xtype A =\n  string;\n"
    );
    assert!(!app.editor.dirty);
    assert!(app.save_after_format.is_none());
    assert!(app.format_request_id.is_none());
    assert_eq!(
        app.status,
        "Saved api.ts without formatting: this project formats with biomejs.biome, which croft does not run"
    );

    app.editor.insert_char('y');
    app.format_and_save(true);
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "xytype A =\n  string;\n"
    );
    assert!(
        !app.status.contains("biomejs.biome"),
        "said once: {}",
        app.status
    );

    for (global, per_language) in [
        (None, &[][..]),
        (Some("vscode.typescript-language-features"), &[][..]),
        (None, &[("python", "charliermarsh.ruff")][..]),
        (
            Some("biomejs.biome"),
            &[("typescript", "vscode.typescript-language-features")][..],
        ),
    ] {
        let mut app = app_with_open_file(tmp.path(), "api.ts", "type A = string;\n");
        app.format_on_save = true;
        app.default_formatter = global.map(String::from);
        app.language_formatters = per_language
            .iter()
            .map(|(l, f)| (l.to_string(), f.to_string()))
            .collect();
        app.editor.insert_char('x');
        app.format_and_save(true);
        assert_eq!(
            app.save_after_format, app.editor.path,
            "{global:?} {per_language:?}: save waits on formatter"
        );
    }
}

/// Deferred format-on-save writes the requested file even after a tab switch,
/// consumes its latch so repeated calls are no-ops, and flushes an earlier
/// pending save when a second file is armed.
#[test]
fn deferred_format_save_writes_requested_file_flushes_on_rearm_and_clears_latch() {
    // Switching tabs before reply still writes the requested file, then clears latch.
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.py");
    let b = tmp.path().join("b.py");
    std::fs::write(&a, "a=1\n").unwrap();
    std::fs::write(&b, "b=1\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&a).unwrap();
    app.editor.insert_char('X');
    app.save_after_format = Some(a.clone());
    app.editor.open_pinned(&b).unwrap();
    app.editor.insert_char('Y');
    assert_eq!(app.editor.path.as_deref(), Some(b.as_path()));

    app.complete_pending_save();
    assert!(app.save_after_format.is_none(), "latch consumed");
    assert!(std::fs::read_to_string(&a).unwrap().starts_with('X'));
    assert_eq!(
        std::fs::read_to_string(&b).unwrap(),
        "b=1\n",
        "active tab must not be written"
    );
    app.editor.insert_char('Z');
    app.complete_pending_save();
    assert_eq!(
        std::fs::read_to_string(&b).unwrap(),
        "b=1\n",
        "no write when latch is clear"
    );

    // Arming a second file while a format is in flight writes the first file first.
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.py");
    let b = tmp.path().join("b.py");
    std::fs::write(&a, "a=1\n").unwrap();
    std::fs::write(&b, "b=1\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&a).unwrap();
    app.editor.insert_char('X');
    app.arm_deferred_save();
    app.editor.open_pinned(&b).unwrap();
    app.editor.insert_char('Y');
    app.arm_deferred_save();
    assert!(
        std::fs::read_to_string(&a).unwrap().starts_with('X'),
        "a.py survives the second Cmd+S"
    );
    assert_eq!(app.save_after_format.as_deref(), Some(b.as_path()));
    app.complete_pending_save();
    assert!(std::fs::read_to_string(&b).unwrap().starts_with('Y'));
}

/// #369: a deferred format-on-save write clears dirty state on both a symbol
/// tab and its file sibling, whether the symbol tab stays active or another
/// file was focused before the reply landed.
#[test]
fn deferred_format_on_save_cleans_symbol_tab_siblings_from_same_or_other_file() {
    // Active symbol tab.
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, file) = app_with_symbol_tab_on_b(&tmp);
    app.sync_symbol_views();
    (app.editor.cursor_row, app.editor.cursor_col) = (4, 5);
    app.handle_key(key(KeyCode::Char('7'), KeyModifiers::NONE))
        .unwrap();
    app.sync_symbol_views();
    app.save_after_format = Some(file.clone());
    app.complete_pending_save();
    assert!(std::fs::read_to_string(&file).unwrap().contains("27"));
    assert!(!app.editor.editors[1].dirty, "the symbol tab is saved");
    assert!(!app.editor.editors[0].dirty, "so is the file's tab");
    assert!(!app.reload_open_file_after_external_change());

    // Switched to another file before the deferred write lands.
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, file) = app_with_symbol_tab_on_b(&tmp);
    app.sync_symbol_views();
    (app.editor.cursor_row, app.editor.cursor_col) = (4, 5);
    app.handle_key(key(KeyCode::Char('7'), KeyModifiers::NONE))
        .unwrap();
    app.sync_symbol_views();
    let other = tmp.path().join("other.rs");
    std::fs::write(&other, "fn c() {}").unwrap();
    app.editor.open_pinned(&other).unwrap();
    assert_eq!(app.editor.path.as_deref(), Some(other.as_path()));
    app.save_after_format = Some(file.clone());
    app.complete_pending_save();
    assert!(std::fs::read_to_string(&file).unwrap().contains("27"));
    let tabs: Vec<_> = app
        .editor
        .editors
        .iter()
        .filter(|e| e.path.as_deref() == Some(file.as_path()))
        .collect();
    assert_eq!(tabs.len(), 2, "fixture: the file and its symbol tab");
    assert!(tabs.iter().all(|e| !e.dirty), "both tabs are saved");
}

/// #911, #1127: late format replies never overwrite edits made since the
/// request (saving unformatted on save, dropping on Format Document), while
/// untouched buffers still apply edits (including whole-file single-newline
/// rewrites and caret-only moves).
#[test]
fn late_format_reply_checks_edit_seq_and_preserves_final_newline() {
    // Format-on-save edited since request -> saves unformatted, preserves edits.
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, file) = app_with_week_notes(&tmp);
    send_format_request(&mut app, &file, true);
    insert_at_line_end(&mut app, 2, "\nbutter");
    app.land_format(Some(uppercase_headings()), false, Some(file.clone()), None);
    let typed = "# shopping list\nmilk\nbread\nbutter\neggs\n# todo\ncall bob\npay rent";
    assert_eq!(app.editor.lines.join("\n"), typed);
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        format!("{typed}\n")
    );
    assert!(app.save_after_format.is_none());
    assert_eq!(
        app.status,
        "Saved week.notes without formatting: it changed while the formatter was running"
    );

    // Format Document edited since request -> dropped.
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, file) = app_with_week_notes(&tmp);
    send_format_request(&mut app, &file, false);
    insert_at_line_end(&mut app, 2, "\nbutter");
    let before = app.editor.lines.clone();
    app.land_format(Some(uppercase_headings()), false, Some(file), None);
    assert_eq!(app.editor.lines, before);
    assert_eq!(
        app.status,
        "Format skipped: week.notes changed while the formatter was running; format again"
    );

    // Format Document untouched (caret move only) -> applied.
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, file) = app_with_week_notes(&tmp);
    send_format_request(&mut app, &file, false);
    (app.editor.cursor_row, app.editor.cursor_col) = (5, 2);
    app.land_format(Some(uppercase_headings()), false, Some(file), None);
    assert_eq!(
        app.editor.lines.join("\n"),
        "# SHOPPING LIST\nmilk\nbread\neggs\n# TODO\ncall bob\npay rent"
    );
    assert_eq!(app.status, "Formatted document");

    // Format-on-save untouched -> saves formatted text.
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, file) = app_with_week_notes(&tmp);
    send_format_request(&mut app, &file, true);
    app.land_format(Some(uppercase_headings()), false, Some(file.clone()), None);
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "# SHOPPING LIST\nmilk\nbread\neggs\n# TODO\ncall bob\npay rent\n"
    );
    assert!(app.save_after_format.is_none());

    // Whole-file edit to `(2, 0)` writes one final newline and clears dirty.
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(
        tmp.path(),
        "shop.py",
        "def total(prices):\n  return sum(prices)\n",
    );
    let file = app.editor.path.clone().unwrap();
    send_format_request(&mut app, &file, true);
    let whole_file = crate::widgets::editor::TextSpanEdit {
        start: (0, 0),
        end: (2, 0),
        new_text: SHOP_PY.to_string(),
        utf16: false,
    };
    app.land_format(Some(vec![whole_file]), false, Some(file.clone()), None);
    assert_eq!(
        app.editor.lines,
        ["def total(prices):", "    return sum(prices)"]
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), SHOP_PY);
    assert!(!app.editor.dirty);
}

/// #1491: a silent format-on-save writes unformatted after `FORMAT_ON_SAVE_TIMEOUT`
/// (unless the tab closed) or immediately on a second Ctrl+S, while a timely
/// reply formats before saving and plain Format Document is never timed out.
#[test]
fn format_on_save_timeout_repeat_save_and_reply_boundaries() {
    // Bounded wait writes unformatted once elapsed.
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, file) = app_waiting_on_format_on_save(tmp.path());
    let start = std::time::Instant::now();
    assert!(!app.drain_lsp_format_at(start));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "x = 1\n");
    assert!(app.save_after_format.is_some());
    let after = start + FORMAT_ON_SAVE_TIMEOUT + std::time::Duration::from_millis(50);
    assert!(app.drain_lsp_format_at(after), "redraw for the save");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "yx = 1\n");
    assert!(!app.editor.dirty);
    assert!(app.save_after_format.is_none());
    assert!(app.format_request_id.is_none());
    assert_eq!(
        app.status,
        "Saved m.py without formatting: the formatter did not answer in 2 s"
    );

    // Closed tab does not claim a save on timeout.
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, file) = app_waiting_on_format_on_save(tmp.path());
    app.editor.close_tab(0);
    assert!(app.drain_lsp_format_at(std::time::Instant::now() + FORMAT_ON_SAVE_TIMEOUT * 2));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "x = 1\n");
    assert!(app.save_after_format.is_none());
    assert_eq!(app.status, "Save skipped: the tab was closed");

    // Second Ctrl+S while silent writes immediately.
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, file) = app_waiting_on_format_on_save(tmp.path());
    app.save();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "yx = 1\n");
    assert!(!app.editor.dirty);
    assert!(app.save_after_format.is_none());
    assert!(app.format_request_id.is_none());
    assert_eq!(
        app.status,
        "Saved m.py without formatting: saved again before the formatter answered"
    );

    // Timely reply formats and saves; later timeout drain is a no-op.
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, file) = app_waiting_on_format_on_save(tmp.path());
    let formatted = vec![crate::widgets::editor::TextSpanEdit {
        start: (0, 0),
        end: (0, 6),
        new_text: String::from("yx = 2"),
        utf16: false,
    }];
    app.format_request_id = None;
    app.land_format(Some(formatted), false, Some(file.clone()), None);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "yx = 2\n");
    let saved = app.status.clone();
    assert!(!app.drain_lsp_format_at(std::time::Instant::now() + FORMAT_ON_SAVE_TIMEOUT * 2));
    assert_eq!(app.status, saved);

    // Plain Format Document without a pending save is never cut short.
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "m.py", "x = 1\n");
    app.format_request_id = Some(41);
    assert!(!app.drain_lsp_format_at(std::time::Instant::now() + FORMAT_ON_SAVE_TIMEOUT * 2));
    assert_eq!(app.format_request_id, Some(41));
}

#[test]
fn format_selection_needs_a_selection_and_reports_unsupported_via_the_reply() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("lib.rs"), "fn main( ) {\n}\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&tmp.path().join("lib.rs")).unwrap();
    app.focus_pane(Pane::Editor);
    // No selection: refused up front with guidance.
    app.run_command(crate::widgets::command_palette::Command::FormatSelection);
    assert_eq!(app.status, "Select something to format");
    // With a selection: the worker's always-answer contract reports unsupported
    // through the same drain as whole-document formatting.
    app.editor.selection = Some(crate::widgets::editor::EditorSelection {
        anchor: (0, 0),
        head: (1, 1),
    });
    app.run_command(crate::widgets::command_palette::Command::FormatSelection);
    assert_eq!(app.status, "Formatting selection");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.format_request_id.is_some() && std::time::Instant::now() < deadline {
        app.drain_lsp_format();
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(app.status, "No range formatter available for this file");
}

#[test]
fn on_type_formatting_stays_inert_when_disabled_or_unadvertised() {
    // #254 item 4: gated behind editor.format_on_type (default OFF,
    // matching VS Code), and even when on, nothing fires unless a
    // server advertised the trigger set for the language.
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("lib.rs"), "fn main() {\n}\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&tmp.path().join("lib.rs")).unwrap();
    app.focus_pane(Pane::Editor);
    assert!(!app.format_on_type, "off by default");
    app.editor.cursor_row = 1;
    app.editor.cursor_col = 0;
    app.handle_key(key(KeyCode::Char(';'), KeyModifiers::NONE))
        .unwrap();
    app.tick_on_type_formatting();
    assert!(app.on_type_request.is_none(), "disabled: nothing fires");
    assert!(
        app.editor.last_typed.is_none(),
        "the tick consumes the record even while disabled, so enabling \
         the setting later cannot replay a stale trigger"
    );
    app.toggle_format_on_type();
    assert!(app.format_on_type);
    assert_eq!(app.status, "Format on Type: on");
    app.handle_key(key(KeyCode::Char(';'), KeyModifiers::NONE))
        .unwrap();
    app.tick_on_type_formatting();
    assert!(
        app.on_type_request.is_none(),
        "no advertised trigger set: the request is never sent"
    );
    assert!(
        app.editor.last_typed.is_none(),
        "each keystroke is examined exactly once"
    );
}

#[test]
fn an_on_type_reply_applies_only_while_its_buffer_and_tab_are_unmoved() {
    // The four dispositions of a reply, driven through the pure helper the
    // drain loop delegates to.
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.rs");
    let b = tmp.path().join("b.rs");
    std::fs::write(&a, "fn a() {\n}\n").unwrap();
    std::fs::write(&b, "fn b() {\n}\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&a).unwrap();
    app.focus_pane(Pane::Editor);
    let reply = |id: u64, path: &std::path::Path| crate::lsp::manager::FormatResult {
        request_id: id,
        path: path.to_path_buf(),
        edits: Some(Vec::new()),
        unsupported: false,
        server: None,
    };

    assert_eq!(
        app.on_type_reply_disposition(&reply(1, &a)),
        OnTypeReply::NotOurs
    );

    app.on_type_request = Some(FileRequest {
        id: 7,
        path: a.clone(),
        seq: app.editor.edit_seq,
    });
    assert_eq!(
        app.on_type_reply_disposition(&reply(7, &a)),
        OnTypeReply::Apply
    );

    assert_eq!(
        app.on_type_reply_disposition(&reply(6, &a)),
        OnTypeReply::NotOurs,
        "an older reply is ignored without consuming the armed request"
    );
    assert!(app.on_type_request.is_some());

    app.on_type_request = Some(FileRequest {
        id: 7,
        path: a.clone(),
        seq: app.editor.edit_seq.wrapping_sub(1),
    });
    assert_eq!(
        app.on_type_reply_disposition(&reply(7, &a)),
        OnTypeReply::Stale,
        "edits computed against text that has since changed are dropped"
    );

    app.on_type_request = Some(FileRequest {
        id: 7,
        path: a.clone(),
        seq: app.editor.edit_seq,
    });
    assert_eq!(
        app.on_type_reply_disposition(&reply(7, &b)),
        OnTypeReply::Stale,
        "a reply for another path never applies to this tab"
    );

    app.editor.open_pinned(&b).unwrap();
    app.on_type_request = Some(FileRequest {
        id: 7,
        path: a.clone(),
        seq: app.editor.edit_seq,
    });
    assert_eq!(
        app.on_type_reply_disposition(&reply(7, &a)),
        OnTypeReply::Stale,
        "the tab that typed must still be the active one"
    );
}

/// #1633: format-on-type keeps the caret after typed text across broken lines
/// and preceding same-line edits, while edits after the caret leave it put.
#[test]
fn format_on_type_adjusts_caret_for_edits_before_it_only() {
    let tmp = tempfile::tempdir().unwrap();
    let ts = tmp.path().join("fmt2.ts");
    std::fs::write(
        &ts,
        "export function f(a: number) {if(a>1){return  0;\n  return a;\n}\n",
    )
    .unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&ts).unwrap();
    app.focus_pane(Pane::Editor);
    (app.editor.cursor_row, app.editor.cursor_col) = (0, 48);
    assert!(app.apply_on_type_edits(&ts, &vtsls_on_type_reply()));
    assert_eq!(
        app.editor.lines[..4],
        [
            "export function f(a: number) {",
            "  if (a > 1) {",
            "    return 0;",
            "  return a;"
        ]
        .map(String::from)
    );
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (2, 13));

    let a_ts = tmp.path().join("a.ts");
    std::fs::write(&a_ts, "let a=1;\nlet  b = 2;\n").unwrap();
    app.editor.open_pinned(&a_ts).unwrap();
    let edit =
        |row: usize, col: usize, end: usize, text: &str| crate::widgets::editor::TextSpanEdit {
            start: (row, col),
            end: (row, end),
            new_text: text.to_string(),
            utf16: true,
        };
    (app.editor.cursor_row, app.editor.cursor_col) = (0, 3);
    assert!(app.apply_on_type_edits(&a_ts, &[edit(1, 3, 5, " ")]));
    assert_eq!(app.editor.lines[1], "let b = 2;");
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (0, 3));
    app.editor.cursor_col = 8;
    assert!(app.apply_on_type_edits(&a_ts, &[edit(0, 5, 5, " "), edit(0, 6, 6, " ")]));
    assert_eq!(app.editor.lines[0], "let a = 1;");
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (0, 10));
}

// ---- Prettier & shell format/lint tools (#1255, #1511) -----------------------

/// A Prettier project whose `node_modules/.bin/prettier` is a shell stand-in:
/// it records its arguments and turns double quotes single and drops a
/// trailing `;`, the way `{ semi: false, singleQuote: true }` would.
#[cfg(unix)]
fn prettier_project(config: bool, stub_body: &str) -> tempfile::TempDir {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    if config {
        std::fs::write(
            root.join(".prettierrc"),
            "{ \"semi\": false, \"singleQuote\": true }\n",
        )
        .unwrap();
    }
    let bin = root.join("node_modules/.bin/prettier");
    std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
    std::fs::write(&bin, format!("#!/bin/sh\n{stub_body}\n")).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        root.join("app.ts"),
        "import { a } from \"./a\";\nexport const b = \"b\";\n",
    )
    .unwrap();
    tmp
}

#[cfg(unix)]
const PRETTIER_STUB: &str =
    "printf '%s\\n' \"$@\" > \"$(dirname \"$0\")/../../args.txt\"\nsed \"s/\\\"/'/g; s/;\\$//\"";

#[cfg(unix)]
fn wait_for_prettier(app: &mut App) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        if app.drain_prettier_format() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// A directory holding executable stand-ins named `tools`, as a PATH.
#[cfg(unix)]
fn tool_dir(tmp: &Path, tools: &[&str]) -> std::ffi::OsString {
    use std::os::unix::fs::PermissionsExt;
    let dir = tmp.join(format!("bin-{}", tools.join("-")));
    std::fs::create_dir_all(&dir).unwrap();
    for tool in tools {
        let p = dir.join(tool);
        std::fs::write(&p, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    dir.into_os_string()
}

/// An App with `name` open, holding a badly indented script.
#[cfg(unix)]
fn app_with_script(tmp: &tempfile::TempDir, name: &str) -> (App, PathBuf) {
    let file = tmp.path().join(name);
    std::fs::write(&file, "greet()   {\necho \"hello $1\"\n    }\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&file).unwrap();
    app.focus_pane(Pane::Editor);
    (app, file)
}

/// Register (or, with no names, unregister) bash-language-server for
/// shell scripts, as the `lsp-bash` extension being enabled or disabled
/// would.
#[cfg(unix)]
fn register_bash_servers(app: &mut App, names: &[&'static str]) {
    app.lsp
        .manager
        .as_mut()
        .expect("a test App has an LSP manager")
        .set_registered_servers_for_test(crate::lsp::Language::BASH, names);
}

/// #1113, #1255: Prettier formats documents in one undo step with
/// `--stdin-filepath`, still lands when a HEAD diff of the file is open too,
/// and does not run when the project has no Prettier config.
#[cfg(unix)]
#[test]
fn prettier_formats_document_handles_open_diff_and_skips_without_config() {
    let tmp = prettier_project(true, PRETTIER_STUB);
    let file = tmp.path().join("app.ts");
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&file).unwrap();
    app.start_format_document();
    wait_for_prettier(&mut app);
    assert_eq!(
        app.editor.lines,
        ["import { a } from './a'", "export const b = 'b'"],
        "status {:?}",
        app.status
    );
    assert_eq!(app.status, "Formatted document with Prettier");
    let args = std::fs::read_to_string(tmp.path().join("args.txt")).unwrap();
    assert_eq!(args, format!("--stdin-filepath\n{}\n", file.display()));
    assert!(app.editor.undo(), "the format is one undo step");
    assert_eq!(app.editor.lines[0], "import { a } from \"./a\";");

    // Works even when an earlier HEAD diff tab of the same file is open.
    let tmp = prettier_project(true, PRETTIER_STUB);
    let file = tmp.path().join("app.ts");
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor
        .open_head_diff_with_text(PathBuf::from("app.ts (HEAD)"), "", &file, true)
        .unwrap();
    app.editor.open_pinned(&file).unwrap();
    app.start_format_document();
    wait_for_prettier(&mut app);
    assert_eq!(app.status, "Formatted document with Prettier");
    assert_eq!(app.editor.lines[0], "import { a } from './a'");

    // Without `.prettierrc`, Prettier never spawns and LSP keeps formatting.
    let tmp = prettier_project(false, PRETTIER_STUB);
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&tmp.path().join("app.ts")).unwrap();
    app.start_format_document();
    assert!(app.prettier_job.is_none());
    assert!(!tmp.path().join("args.txt").exists(), "Prettier never ran");
    assert_ne!(app.status, "Formatting document with Prettier");
}

/// #1255: format-on-save in a Prettier project writes Prettier's output to
/// disk, including a trailing newline added by Prettier.
#[cfg(unix)]
#[test]
fn prettier_format_on_save_writes_output_and_preserves_added_final_newline() {
    let tmp = prettier_project(true, PRETTIER_STUB);
    let file = tmp.path().join("app.ts");
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&file).unwrap();
    app.format_on_save = true;
    (app.editor.cursor_row, app.editor.cursor_col) = (1, 0);
    for c in ['/', '/', ' '] {
        app.editor.insert_char(c);
    }
    app.save();
    wait_for_prettier(&mut app);
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "import { a } from './a'\n// export const b = 'b'\n",
        "status {:?}",
        app.status
    );

    // Prettier always ends a file with a newline; `awk 1` mirrors that here.
    let stub = format!("{PRETTIER_STUB} | awk 1");
    let tmp = prettier_project(true, &stub);
    let file = tmp.path().join("app.ts");
    std::fs::write(&file, "export const b = \"b\";").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&file).unwrap();
    app.format_on_save = true;
    app.editor.insert_char(' ');
    app.editor.undo();
    app.editor.insert_char('/');
    app.editor.insert_char('/');
    app.save();
    wait_for_prettier(&mut app);
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "//export const b = 'b'\n",
        "status {:?}",
        app.status
    );
}

/// #1255: a failing Prettier still saves the file unformatted with stderr's
/// error, and an edit typed while Prettier runs drops the stale formatted text.
#[cfg(unix)]
#[test]
fn prettier_failure_still_saves_and_concurrent_edit_drops_stale_result() {
    let tmp = prettier_project(
        true,
        "cat > /dev/null\necho '[error] app.ts: SyntaxError: Unexpected token (1:5)' >&2\nexit 2",
    );
    let file = tmp.path().join("app.ts");
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&file).unwrap();
    app.format_on_save = true;
    (app.editor.cursor_row, app.editor.cursor_col) = (0, 0);
    app.editor.insert_char('X');
    app.save();
    wait_for_prettier(&mut app);
    assert_eq!(
        app.status,
        "Prettier failed: app.ts: SyntaxError: Unexpected token (1:5); saved without formatting"
    );
    assert!(
        std::fs::read_to_string(&file)
            .unwrap()
            .starts_with("Ximport"),
        "the save still happens, unformatted"
    );

    let tmp = prettier_project(true, PRETTIER_STUB);
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&tmp.path().join("app.ts")).unwrap();
    app.start_format_document();
    (app.editor.cursor_row, app.editor.cursor_col) = (1, 0);
    app.editor.insert_char('Z');
    wait_for_prettier(&mut app);
    assert_eq!(app.editor.lines[1], "Zexport const b = \"b\";");
    assert_eq!(
        app.status,
        "Prettier result dropped: the file changed while it ran"
    );
}

/// #1511: an empty format reply blames missing `shfmt` only when
/// `bash-language-server` formats a shell script without `shfmt` on PATH.
#[cfg(unix)]
#[test]
fn bash_format_empty_reply_blames_missing_shfmt_only_when_applicable() {
    for (label, name, tools, server, expected) in [
        (
            "shell script without shfmt",
            "run.sh",
            &["shellcheck"][..],
            BASH_SERVER,
            SHFMT_MISSING,
        ),
        (
            "shell script with shfmt",
            "run.sh",
            &["shfmt"][..],
            BASH_SERVER,
            "Document already formatted",
        ),
        (
            "non-shell file",
            "notes.py",
            &[][..],
            BASH_SERVER,
            "Document already formatted",
        ),
        (
            "another shell formatter",
            "run.sh",
            &[][..],
            "my-shell-fmt",
            "Document already formatted",
        ),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, file) = app_with_script(&tmp, name);
        app.tool_search_path = Some(tool_dir(tmp.path(), tools));
        send_format_request(&mut app, &file, false);
        app.land_format(Some(Vec::new()), false, Some(file), Some(server));
        assert_eq!(app.status, expected, "{label}");
        if expected == SHFMT_MISSING {
            assert!(app.status.contains("shfmt"), "{}", app.status);
        }
    }
}

/// #1511: missing `shellcheck` notifies once for a served shell script (and
/// stays quiet when installed, on non-shell files, or with `lsp-bash` off), and
/// `tool_on_path` accepts only executable regular files.
#[cfg(unix)]
#[test]
fn bash_lint_notice_and_tool_on_path_check() {
    // Missing shellcheck notifies once across multiple shell files.
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _) = app_with_script(&tmp, "run.sh");
    register_bash_servers(&mut app, &[BASH_SERVER]);
    app.tool_search_path = Some(tool_dir(tmp.path(), &["shfmt"]));
    app.sync_lsp();
    assert_eq!(app.status, SHELLCHECK_MISSING);
    app.status = String::from("Saved run.sh");
    let other = tmp.path().join("deploy.sh");
    std::fs::write(&other, "echo hi\n").unwrap();
    app.editor.open_pinned(&other).unwrap();
    app.sync_lsp();
    assert_eq!(app.status, "Saved run.sh", "the notice is shown once");

    // Negatives: shellcheck installed, non-shell file, or lsp-bash unregistered.
    for (label, name, tools, unregister) in [
        ("shellcheck installed", "run.sh", &["shellcheck"][..], false),
        ("non-shell file", "notes.py", &[][..], false),
        ("lsp-bash disabled", "run.sh", &[][..], true),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, _) = app_with_script(&tmp, name);
        if unregister {
            register_bash_servers(&mut app, &[]);
        }
        app.tool_search_path = Some(tool_dir(tmp.path(), tools));
        app.status.clear();
        app.sync_lsp();
        assert_eq!(app.status, "", "{label}");
    }

    // Only an executable regular file counts as installed on PATH.
    let tmp = tempfile::tempdir().unwrap();
    let path = tool_dir(tmp.path(), &["shfmt"]);
    assert!(tool_on_path("shfmt", Some(&path)));
    assert!(!tool_on_path("shellcheck", Some(&path)));
    let plain = tmp.path().join("plain");
    std::fs::create_dir_all(plain.join("shellcheck")).unwrap();
    std::fs::write(plain.join("shfmt"), "not executable").unwrap();
    assert!(!tool_on_path("shfmt", Some(plain.as_os_str())));
    assert!(!tool_on_path("shellcheck", Some(plain.as_os_str())));
    assert!(!tool_on_path("shfmt", None));
}

// ---- rust-analyzer commands (#1626) ------------------------------------------

/// The `Rust:` palette rows for the active file, with "Rust:" typed.
fn rust_palette_rows(app: &mut App) -> Vec<String> {
    app.open_command_palette();
    let palette = app.command_palette.as_mut().expect("the palette opens");
    palette.set_query("Rust:");
    let mut rows: Vec<String> = palette
        .results
        .iter()
        .map(|i| i.title().to_string())
        .filter(|t| t.starts_with("Rust: "))
        .collect();
    app.command_palette = None;
    // Which rows, not the palette's ranking of equally good matches.
    rows.sort();
    rows
}

/// A Rust file rust-analyzer is open on, and an answer to `request` under
/// the id the app now waits on.
fn app_awaiting_rust_analyzer(
    tmp: &std::path::Path,
    request: crate::lsp::rust_analyzer::RaRequest,
) -> (App, u64) {
    let mut app = app_with_open_file(
        tmp,
        "main.rs",
        "macro_rules! sq { ($e:expr) => { $e * $e }; }\nfn main() { let _ = sq!(2 + 1); }\n",
    );
    let path = app.editor.path.clone().unwrap();
    app.lsp
        .manager
        .as_ref()
        .unwrap()
        .set_document_clients_for_test(&path, &["rust-analyzer"]);
    app.editor.cursor_row = 1;
    app.editor.cursor_col = 21;
    app.request_rust_analyzer(request);
    let (id, sent) = app.rust_analyzer_request.expect("the request is awaited");
    assert_eq!(sent, request);
    (app, id)
}

/// #1626: `Rust:` palette commands appear only when rust-analyzer serves the
/// file (surviving diagnostic-pull retirement), and running one without
/// rust-analyzer reports that and sends nothing.
#[test]
fn rust_analyzer_palette_visibility_and_missing_server_guard() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "main.rs", "fn main() {}\n");
    let path = app.editor.path.clone().unwrap();

    // Before rust-analyzer opens the file: hidden and direct command refuses.
    assert!(rust_palette_rows(&mut app).is_empty());
    app.run_command(crate::widgets::command_palette::Command::RustExpandMacro);
    assert!(app.rust_analyzer_request.is_none());
    assert_eq!(app.status, "rust-analyzer is not running for this file");

    // Served by rust-analyzer: all 5 commands appear.
    let lsp = app.lsp.manager.as_ref().unwrap();
    lsp.set_document_clients_for_test(&path, &["rust-analyzer"]);
    assert_eq!(
        rust_palette_rows(&mut app),
        [
            "Rust: Expand Macro Recursively at Caret",
            "Rust: Locate Parent Module",
            "Rust: Open Cargo.toml",
            "Rust: Rebuild Proc Macros and Build Scripts",
            "Rust: Reload Workspace",
        ]
    );

    // Still offered and runnable after diagnostic pulls retire.
    app.lsp
        .manager
        .as_ref()
        .unwrap()
        .set_document_servers_for_test(&path, &[]);
    assert_eq!(rust_palette_rows(&mut app).len(), 5);
    app.request_rust_analyzer(crate::lsp::rust_analyzer::RaRequest::ParentModule);
    assert!(app.rust_analyzer_request.is_some(), "{}", app.status);

    // Another server on a Python file hides them.
    let mut py = app_with_open_file(tmp.path(), "m.py", "x = 1\n");
    let py_path = py.editor.path.clone().unwrap();
    py.lsp
        .manager
        .as_ref()
        .unwrap()
        .set_document_clients_for_test(&py_path, &["basedpyright"]);
    assert!(rust_palette_rows(&mut py).is_empty());
}

/// #1626: rust-analyzer replies open macro expansions in a Rust tab, jump to
/// parent module and Cargo.toml locations, and drop stale, empty, or error
/// answers without opening anything.
#[test]
fn rust_analyzer_replies_open_macro_jump_locations_and_drop_stale_or_failed() {
    use crate::lsp::manager::RustAnalyzerResult;
    use crate::lsp::rust_analyzer::RaRequest;

    // ExpandMacro opens a virtual Rust tab.
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, id) = app_awaiting_rust_analyzer(tmp.path(), RaRequest::ExpandMacro);
    assert!(app.apply_rust_analyzer_result(RustAnalyzerResult {
        request_id: id,
        request: RaRequest::ExpandMacro,
        outcome: Ok(serde_json::json!({ "name": "sq", "expansion": "(2 + 1) * (2 + 1)" })),
    }));
    assert!(
        app.editor
            .path
            .as_ref()
            .is_some_and(|p| p.ends_with("Expansion of sq!")),
        "{:?}",
        app.editor.path
    );
    assert_eq!(app.editor.lines[0], "(2 + 1) * (2 + 1)");
    assert_eq!(app.editor.language_label(), "Rust");
    assert!(app.rust_analyzer_request.is_none());

    // ParentModule and OpenCargoToml jump to their returned locations.
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    std::fs::write(root.join("Cargo.toml"), "[package]\nname = \"rmod\"\n").unwrap();
    std::fs::write(root.join("lib.rs"), "\n\nmod main;\n").unwrap();
    let (mut app, id) = app_awaiting_rust_analyzer(&root, RaRequest::ParentModule);
    let at = |path: &Path, line: u32, col: u32| {
        serde_json::json!({
            "uri": url::Url::from_file_path(path).unwrap().as_str(),
            "range": { "start": { "line": line, "character": col }, "end": { "line": line, "character": col + 4 } },
        })
    };
    app.apply_rust_analyzer_result(RustAnalyzerResult {
        request_id: id,
        request: RaRequest::ParentModule,
        outcome: Ok(serde_json::json!([at(&root.join("lib.rs"), 2, 4)])),
    });
    assert!(
        app.editor
            .path
            .as_ref()
            .is_some_and(|p| p.ends_with("lib.rs"))
    );
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (2, 4));

    app.editor.open_pinned(&root.join("main.rs")).unwrap();
    app.request_rust_analyzer(RaRequest::OpenCargoToml);
    let (id, _) = app.rust_analyzer_request.unwrap();
    app.apply_rust_analyzer_result(RustAnalyzerResult {
        request_id: id,
        request: RaRequest::OpenCargoToml,
        outcome: Ok(at(&root.join("Cargo.toml"), 0, 0)),
    });
    assert!(
        app.editor
            .path
            .as_ref()
            .is_some_and(|p| p.ends_with("Cargo.toml"))
    );

    // Stale id, null expansion, and error outcomes open nothing.
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, id) = app_awaiting_rust_analyzer(tmp.path(), RaRequest::ExpandMacro);
    let file = app.editor.path.clone();
    let answer = |request_id, outcome| RustAnalyzerResult {
        request_id,
        request: RaRequest::ExpandMacro,
        outcome,
    };
    assert!(!app.apply_rust_analyzer_result(answer(
        id + 100,
        Ok(serde_json::json!({ "name": "sq", "expansion": "x" }))
    )));
    assert_eq!(app.editor.path, file);
    assert!(app.apply_rust_analyzer_result(answer(id, Ok(serde_json::Value::Null))));
    assert_eq!(app.status, "No macro call at the caret");
    assert_eq!(app.editor.path, file);
    app.request_rust_analyzer(RaRequest::ExpandMacro);
    let (id, _) = app.rust_analyzer_request.unwrap();
    app.apply_rust_analyzer_result(answer(id, Err(String::from("content modified"))));
    assert!(app.status.contains("content modified"), "{}", app.status);
    assert_eq!(app.editor.path, file);
}

// ---- Workspace rebind, build pause, restarts, sync & take_reply --------------

/// #737, #2062, #2880: after a workspace switch the language servers' state is
/// a fresh one with a manager at the new root (forgetting old semantic
/// generations and dropping shown/queued server questions), apart from what
/// `LspState::rebind` keeps. The pattern names every field, so a field added
/// later has to say here whether a switch starts it over.
#[test]
fn a_workspace_switch_leaves_the_language_servers_fresh_for_the_new_root() {
    use tokio::sync::oneshot::error::TryRecvError;
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let mut app = App::new(a.path().to_path_buf()).unwrap();
    let file = a.path().join("a.rs");
    app.lsp.last_seen.insert(file.clone(), 3);
    app.sync_lsp();
    // The old root's settings are replaced by the new configuration.
    app.lsp.settings = std::sync::Arc::new(std::collections::BTreeMap::from([(
        "old".into(),
        serde_json::json!({}),
    )]));
    assert!(app.lsp.synced.is_some());
    app.lsp.last_seen.insert(file.clone(), 3);
    app.lsp.semantic_generation_seen.insert(file.clone(), 500);
    app.lsp.diagnostics.insert(file.clone(), Default::default());
    app.lsp
        .progress
        .insert(String::from("rust-analyzer"), String::from("Indexing 1/2"));
    let mut shown = go_mod_question(&mut app);
    let mut queued = go_mod_question(&mut app);
    app.drain_lsp_progress();
    assert!(
        app.list_picker
            .as_ref()
            .is_some_and(|p| p.purpose == crate::widgets::list_picker::ListPurpose::ServerQuestion),
        "the first question is asked"
    );

    app.change_workspace_root(b.path().to_path_buf());
    app.settle_workspace_load();

    assert!(
        app.list_picker
            .as_ref()
            .is_none_or(|p| p.purpose != crate::widgets::list_picker::ListPurpose::ServerQuestion),
        "the old server's question is no longer asked"
    );
    let crate::app::language_servers::LspState {
        manager,
        settings,
        last_seen,
        last_seen_tab,
        routes,
        retired_routes,
        synced,
        semantic_generation_seen,
        diagnostics,
        progress,
        questions,
        question,
        paused_for_build,
    } = &app.lsp;
    assert!(!settings.contains_key("old"));
    assert_eq!(
        manager.as_ref().map(|m| m.workspace_root().to_path_buf()),
        Some(b.path().to_path_buf()),
        "a manager runs at the new root"
    );
    assert!(last_seen.is_empty());
    assert!(last_seen_tab.is_empty());
    assert!(routes.is_empty());
    assert!(retired_routes.is_empty());
    assert!(synced.is_none(), "the new servers have been sent nothing");
    assert!(semantic_generation_seen.is_empty());
    assert!(
        semantic_reply_is_current(semantic_generation_seen.get(&file).copied(), 0),
        "the new server's first semantic reply is accepted"
    );
    assert!(diagnostics.is_empty());
    assert!(progress.is_empty());
    assert!(questions.is_empty());
    assert!(question.is_none());
    assert!(!paused_for_build);
    for answer in [&mut shown, &mut queued] {
        assert!(
            matches!(answer.try_recv(), Err(TryRecvError::Closed)),
            "each old question is answered with no action"
        );
    }
}

/// #694, #2062: re-rooting while a build has the language servers stopped must
/// not start them beside the compile and keeps `paused_for_build`; the build's
/// end starts them at the new root instead.
#[test]
fn a_reroot_during_a_source_build_leaves_the_servers_stopped() {
    let tmp = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    assert!(app.apply_source_build_state(true));
    assert!(app.lsp.manager.is_none());

    app.change_workspace_root(other.path().to_path_buf());
    app.settle_workspace_load();
    assert!(
        app.lsp.manager.is_none(),
        "a re-root started the servers while the build still runs"
    );
    assert!(
        app.lsp.paused_for_build,
        "the pause stays armed until the build ends"
    );

    assert!(app.apply_source_build_state(false));
    let lsp = app
        .lsp
        .manager
        .as_ref()
        .expect("the build's end restarts the servers");
    assert_eq!(
        lsp.workspace_root(),
        app.workspace_root(),
        "the restarted servers must serve the NEW root"
    );
}

/// #694: pausing for a source build stops the servers and completes any
/// in-flight format-on-save; resuming restarts them, forgets old semantic
/// generations, drops diagnostics of closed tabs while keeping open ones, and
/// stays a no-op when no manager was running.
#[test]
fn source_build_pause_flushes_saves_and_resume_resets_stale_state() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "open.rs", "fn main() {}");
    let open = app.editor.path.clone().unwrap();
    let closed = tmp.path().join("closed.rs");
    app.handle_key(key(KeyCode::Char('x'), KeyModifiers::NONE))
        .unwrap();
    app.format_request_id = Some(7);
    app.save_after_format = Some(open.clone());
    app.lsp.semantic_generation_seen.insert(open.clone(), 500);
    app.lsp.diagnostics.insert(open.clone(), Default::default());
    app.lsp
        .diagnostics
        .insert(closed.clone(), Default::default());
    assert!(app.lsp.manager.is_some());

    assert!(app.apply_source_build_state(true));
    assert!(app.lsp.manager.is_none());
    assert!(app.format_request_id.is_none());
    assert!(app.save_after_format.is_none());
    assert!(
        std::fs::read_to_string(&open).unwrap().starts_with('x'),
        "pending format-on-save flushed to disk"
    );
    assert!(
        !app.apply_source_build_state(true),
        "idempotent while paused"
    );

    assert!(app.apply_source_build_state(false));
    assert!(app.lsp.manager.is_some());
    assert!(
        !app.apply_source_build_state(false),
        "idempotent once resumed"
    );
    assert!(
        semantic_reply_is_current(app.lsp.semantic_generation_seen.get(&open).copied(), 0),
        "restarted server's first semantic reply is accepted"
    );
    assert!(!app.lsp.diagnostics.contains_key(&closed));
    assert!(app.lsp.diagnostics.contains_key(&open));

    // Nothing running is nothing to pause or restart.
    app.lsp.manager = None;
    assert!(!app.apply_source_build_state(true));
    assert!(!app.apply_source_build_state(false));
    assert!(app.lsp.manager.is_none());
}

/// #737: the poll's positive path. A marker naming a live build pauses the
/// servers of a remote-launched croft; the marker going resumes them.
#[test]
fn a_live_build_marker_pauses_the_servers_and_its_removal_resumes_them() {
    let _guard = relay_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let home = tempfile::tempdir().unwrap();
    with_relay_home(home.path(), || {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.update_watch = Some(crate::update_watch::UpdateWatch::start(
            tmp.path().to_path_buf(),
            String::new(),
        ));
        let cache = croft_cache_dir();
        std::fs::create_dir_all(&cache).unwrap();
        let marker = cache.join(format!(
            "{}{}",
            crate::update_watch::BUILD_MARKER_PREFIX,
            std::process::id()
        ));
        // This test process stands in for the compile: alive, and ours.
        std::fs::write(&marker, std::process::id().to_string()).unwrap();
        if let Some(boot) = crate::update_watch::boot_id() {
            let sidecar = format!(
                "{}{}",
                marker.display(),
                crate::update_watch::BOOT_SIDECAR_SUFFIX
            );
            std::fs::write(sidecar, boot).unwrap();
        }
        assert!(app.poll_source_build_marker());
        assert!(app.lsp.manager.is_none() && app.lsp.paused_for_build);

        std::fs::remove_file(&marker).unwrap();
        app.build_marker_checked = None; // past the once-a-second gate
        assert!(app.poll_source_build_marker());
        assert!(app.lsp.manager.is_some() && !app.lsp.paused_for_build);
    });
}

/// #1621: Restart All starts a fresh manager and clears stale state; Restart
/// for This File names served files and reports unserved/missing files; and
/// restarts refuse while paused for an update build.
#[test]
fn restart_language_servers_resets_all_targets_file_and_guards_unavailable() {
    use crate::lsp::manager::DiagnosticSeverity;
    use crate::widgets::command_palette::Command;

    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.run_command(Command::RestartLanguageServersForFile);
    assert_eq!(
        app.status,
        "Restart for This File needs a file open in the editor"
    );

    let rs = tmp.path().join("main.rs");
    std::fs::write(&rs, "fn main() {}\n").unwrap();
    app.editor.open(&rs).unwrap();
    app.run_command(Command::RestartLanguageServersForFile);
    assert_eq!(app.status, "Restarting the language servers for main.rs");

    let txt = tmp.path().join("notes.txt");
    std::fs::write(&txt, "hello\n").unwrap();
    app.editor.open(&txt).unwrap();
    app.run_command(Command::RestartLanguageServersForFile);
    assert_eq!(app.status, "No language server serves notes.txt");

    let py = tmp.path().join("a.py");
    std::fs::write(&py, "x = 1\n").unwrap();
    app.editor.open(&py).unwrap();
    let mut by_server = std::collections::HashMap::new();
    by_server.insert(
        String::from("ty"),
        vec![diag(0, 1, DiagnosticSeverity::Error)],
    );
    app.lsp.diagnostics.insert(py.clone(), by_server);
    app.rebuild_problems();
    app.lsp.last_seen.insert(py, 7);
    app.run_command(Command::RestartLanguageServers);
    assert!(app.lsp.manager.is_some());
    assert!(app.lsp.last_seen.is_empty());
    assert!(app.lsp.diagnostics.is_empty());
    assert_eq!(app.status, "Restarted all language servers");
    let logged = crate::output::snapshot("Language Servers").unwrap_or_default();
    assert!(
        logged
            .iter()
            .any(|l| l.text == "Restarted all language servers")
    );

    // Paused for update build -> refuses restart and leaves state untouched.
    app.lsp.last_seen.insert(tmp.path().join("kept.py"), 3);
    app.lsp.manager = None;
    app.lsp.paused_for_build = true;
    app.run_command(Command::RestartLanguageServers);
    assert!(app.lsp.manager.is_none());
    assert_eq!(app.lsp.last_seen.len(), 1);
    assert!(app.status.contains("builds its update"), "{}", app.status);
}

/// #911, #2062: `sync_lsp` forwards each buffer's final newline on open and
/// edits, skips work when nothing changed, and re-runs when edits, dropped or
/// stray `last_seen` entries, or newly opened tabs invalidate the snapshot.
#[test]
fn sync_lsp_sends_final_newline_and_skips_when_nothing_moved() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "shop.py", SHOP_PY);
    let file = app.editor.path.clone().unwrap();
    let synced = |app: &App| {
        app.lsp
            .manager
            .as_ref()
            .unwrap()
            .synced_text_for_test(&file)
    };
    assert!(app.lsp_sync_has_work(), "nothing has been sent yet");
    app.sync_lsp();
    assert_eq!(synced(&app).as_deref(), Some(SHOP_PY));
    assert!(!app.lsp_sync_has_work(), "everything was just sent");

    insert_at_line_end(&mut app, 1, "  # all");
    assert!(app.lsp_sync_has_work(), "an edit is news");
    app.sync_lsp();
    assert_eq!(
        synced(&app).as_deref(),
        Some("def total(prices):\n    return sum(prices)  # all\n")
    );
    assert!(!app.lsp_sync_has_work());

    app.lsp.last_seen.remove(&file);
    assert!(app.lsp_sync_has_work(), "a dropped entry is news");
    app.sync_lsp();
    assert!(app.lsp.last_seen.contains_key(&file));
    assert!(!app.lsp_sync_has_work());

    let gone = tmp.path().join("gone.py");
    app.lsp.last_seen.insert(gone.clone(), 1);
    assert!(app.lsp_sync_has_work(), "a stray entry is news");
    app.sync_lsp();
    assert!(!app.lsp.last_seen.contains_key(&gone));
    assert!(!app.lsp_sync_has_work());

    let notes = tmp.path().join("notes.txt");
    std::fs::write(&notes, "milk\n").unwrap();
    app.editor.open_pinned(&notes).unwrap();
    assert!(app.lsp_sync_has_work(), "a tab opened is news");
    app.sync_lsp();
    assert!(app.problems_open_set.contains(&notes));
    assert!(!app.lsp_sync_has_work());
}

/// #2062: `take_reply` keeps exactly what the five drains it replaced kept,
/// for every sequence of up to four replies to three request ids, with no
/// request, the first or the second still waited on. Each reply carries its
/// place in the sequence, so keeping the wrong match shows.
#[test]
fn take_reply_keeps_what_the_old_drain_loops_kept() {
    use crate::app::language_servers::take_reply;
    // Declaration and type definition, verbatim but for names.
    fn old_jump_loop(pending: &mut Option<u64>, replies: &[(u64, usize)]) -> Option<usize> {
        let mut queue = replies.iter().copied();
        let mut drain = move || queue.next();
        let mut reply = None;
        while let Some(result) = drain() {
            if Some(result.0) == *pending {
                reply = Some(result.1);
            }
        }
        let place = reply?;
        *pending = None;
        Some(place)
    }
    // Rename, formatting and code actions, verbatim but for names.
    fn old_arrived_loop(pending: &mut Option<u64>, replies: &[(u64, usize)]) -> Option<usize> {
        let mut arrived = false;
        let mut place = usize::MAX;
        let mut queue = replies.iter().copied();
        let mut drain = move || queue.next();
        while let Some(result) = drain() {
            if Some(result.0) != *pending {
                continue;
            }
            arrived = true;
            place = result.1;
        }
        if !arrived {
            return None;
        }
        *pending = None;
        Some(place)
    }
    let mut sequences: Vec<Vec<u64>> = vec![Vec::new()];
    let mut shorter = sequences.clone();
    for _ in 0..4 {
        shorter = shorter
            .iter()
            .flat_map(|s| {
                (1..=3).map(move |id| {
                    let mut longer = s.clone();
                    longer.push(id);
                    longer
                })
            })
            .collect();
        sequences.extend(shorter.iter().cloned());
    }
    assert_eq!(sequences.len(), 1 + 3 + 9 + 27 + 81);
    for waiting in [None, Some(1), Some(2)] {
        for ids in &sequences {
            let replies: Vec<(u64, usize)> = ids.iter().copied().zip(0..).collect();
            let mut queue = replies.iter().copied();
            let mut pending = waiting;
            let got = take_reply(&mut pending, || queue.next(), |r| r.0).map(|r| r.1);
            assert!(queue.next().is_none(), "every reply is drained: {ids:?}");
            for old in [old_jump_loop, old_arrived_loop] {
                let mut old_pending = waiting;
                let kept = old(&mut old_pending, &replies);
                assert_eq!(got, kept, "{ids:?} waiting on {waiting:?}");
                assert_eq!(pending, old_pending, "{ids:?} waiting on {waiting:?}");
            }
        }
    }
}

// ---- Server messages, progress, questions & showDocument (#1599) -------------

fn server_update(
    server: &str,
    event: crate::lsp::manager::ServerEvent,
) -> crate::lsp::manager::ServerUpdate {
    crate::lsp::manager::ServerUpdate {
        server: String::from(server),
        event,
    }
}

type ServerAnswer = tokio::sync::oneshot::Receiver<Option<lsp_types::MessageActionItem>>;

/// gopls asking whether to update go.mod, with two actions.
fn go_mod_question(app: &mut App) -> ServerAnswer {
    let (reply, answer) = tokio::sync::oneshot::channel();
    let actions = ["Update", "Ignore"]
        .map(|t| lsp_types::MessageActionItem {
            title: String::from(t),
            properties: Default::default(),
        })
        .to_vec();
    app.apply_server_update(server_update(
        "gopls",
        crate::lsp::manager::ServerEvent::Question {
            text: String::from("go.mod needs updating"),
            actions,
            reply,
        },
    ));
    answer
}

/// #1599: server error messages surface their first non-blank line on the
/// status bar, and work-done progress updates set and idempotently clear status.
#[test]
fn server_messages_and_progress_update_status() {
    use crate::lsp::manager::ServerEvent;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.status = String::from("Ready");
    assert!(app.apply_server_update(server_update(
        "rust-analyzer",
        ServerEvent::Message {
            level: lsp_types::MessageType::ERROR,
            text: String::from(
                "\n  Failed to load workspaces.\ncargo metadata exited with code 101",
            ),
        },
    )));
    assert_eq!(app.status, "rust-analyzer: Failed to load workspaces.");

    app.apply_server_update(server_update(
        "rust-analyzer",
        ServerEvent::Progress(Some(String::from("Indexing 3/9"))),
    ));
    assert_eq!(
        app.lsp_progress_status().as_deref(),
        Some("rust-analyzer: Indexing 3/9")
    );
    assert!(app.apply_server_update(server_update("rust-analyzer", ServerEvent::Progress(None))));
    assert_eq!(app.lsp_progress_status(), None);
    assert!(
        !app.apply_server_update(server_update("rust-analyzer", ServerEvent::Progress(None))),
        "a second End changes nothing"
    );
}

/// #1599: `window/showMessageRequest` degrades to a status message when given
/// no actions, queues behind an already-open user picker, returns the picked
/// action on Enter, and closes with no action on Esc.
#[test]
fn server_questions_pick_cancel_queue_and_degrade_without_actions() {
    use crate::widgets::list_picker::{ListPicker, ListPurpose, ListRow};
    use tokio::sync::oneshot::error::TryRecvError;

    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    // No actions -> status message only, reply closed.
    let (reply, mut empty_answer) = tokio::sync::oneshot::channel();
    app.apply_server_update(server_update(
        "gopls",
        crate::lsp::manager::ServerEvent::Question {
            text: String::from("Gopls is busy"),
            actions: Vec::new(),
            reply,
        },
    ));
    app.drain_lsp_progress();
    assert!(app.list_picker.is_none(), "no empty picker");
    assert_eq!(app.status, "gopls: Gopls is busy");
    assert!(matches!(empty_answer.try_recv(), Err(TryRecvError::Closed)));

    // Queued behind a user picker; dismissing the user picker leaves it pending.
    app.open_list_picker(
        ListPicker::new(
            ListPurpose::StashApply,
            "Apply Stash",
            vec![ListRow {
                id: String::from("0"),
                label: String::from("stash@{0}"),
            }],
        ),
        "",
    );
    let mut first = go_mod_question(&mut app);
    let mut second = go_mod_question(&mut app);
    app.drain_lsp_progress();
    assert_eq!(
        app.list_picker.as_ref().map(|p| p.title.as_str()),
        Some("Apply Stash")
    );
    app.handle_list_picker_key(key(KeyCode::Esc, KeyModifiers::NONE));
    assert!(matches!(first.try_recv(), Err(TryRecvError::Empty)));

    // First question opens; picking the second action replies with it.
    assert!(app.drain_lsp_progress(), "the picker opens");
    let picker = app.list_picker.as_ref().expect("the question is asked");
    assert_eq!(picker.purpose, ListPurpose::ServerQuestion);
    assert_eq!(picker.title, "gopls: go.mod needs updating");
    let labels: Vec<&str> = picker.rows.iter().map(|r| r.label.as_str()).collect();
    assert_eq!(labels, ["Update", "Ignore"]);
    app.handle_list_picker_key(key(KeyCode::Down, KeyModifiers::NONE));
    app.handle_list_picker_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.list_picker.is_none());
    let picked = first.try_recv().expect("answered").expect("an action");
    assert_eq!(picked.title, "Ignore");
    assert_eq!(app.status, "gopls: Ignore");

    // Next queued question opens; Esc answers with no action.
    assert!(app.drain_lsp_progress());
    assert!(app.list_picker.is_some());
    app.handle_list_picker_key(key(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.list_picker.is_none());
    assert!(matches!(second.try_recv(), Err(TryRecvError::Closed)));
}

/// #1599: `window/showDocument` returns false for unreadable files, routes
/// HTTP(S) links to the browser without opening a tab, honors `take_focus`,
/// and selects any requested range.
#[test]
fn show_document_handles_files_ranges_focus_links_and_missing_paths() {
    use crate::lsp::manager::ServerEvent;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let file = root.join("main.go");
    std::fs::write(
        &file,
        "package main\n\nfunc main() {\n\tprintln(\"hi\")\n}\n",
    )
    .unwrap();
    let mut app = App::new(root.clone()).unwrap();

    let show = |app: &mut App, uri, external, take_focus, selection| {
        let (reply, mut shown) = tokio::sync::oneshot::channel();
        app.apply_server_update(server_update(
            "gopls",
            ServerEvent::ShowDocument {
                uri,
                external,
                take_focus,
                selection,
                reply,
            },
        ));
        shown.try_recv()
    };

    // Missing file answers false and opens nothing.
    assert_eq!(
        show(
            &mut app,
            lsp_types::Url::from_file_path(root.join("missing.go")).unwrap(),
            false,
            true,
            None,
        ),
        Ok(false)
    );
    assert!(app.editor.path.is_none());

    // Web links go to the browser regardless of `external`, never opening a tab.
    for external in [true, false] {
        assert_eq!(
            show(
                &mut app,
                lsp_types::Url::parse("https://go.dev/gopls/features").unwrap(),
                external,
                true,
                None,
            ),
            Ok(true)
        );
        assert_eq!(app.status, "Open https://go.dev/gopls/features");
        assert!(app.editor.path.is_none());
    }

    // `take_focus: false` opens the file while leaving focus in the tree.
    app.focus_pane(Pane::Tree);
    let file_uri = lsp_types::Url::from_file_path(&file).unwrap();
    assert_eq!(
        show(&mut app, file_uri.clone(), false, false, None),
        Ok(true)
    );
    assert_eq!(app.editor.path.as_deref(), Some(file.as_path()));
    assert!(app.focus == Pane::Tree, "takeFocus: false keeps focus");

    // `take_focus: true` with a range moves focus and selects the range.
    let range = lsp_types::Range {
        start: lsp_types::Position::new(2, 5),
        end: lsp_types::Position::new(2, 9),
    };
    assert_eq!(show(&mut app, file_uri, false, true, Some(range)), Ok(true));
    assert!(app.focus == Pane::Editor, "takeFocus: true moves focus");
    let sel = app
        .editor
        .selection
        .as_ref()
        .expect("the range is selected");
    assert_eq!((sel.anchor, sel.head), ((2, 5), (2, 9)), "`main`");
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (2, 9));
}

/// #978: snippet completions returned by `vscode-{json,css,html}-language-server`
/// (placeholders, choices, escaped `$`) expand cleanly through `accept_completion_edit`
/// and undo in a single step.
#[test]
fn accepting_json_css_and_html_snippet_completions_expands_placeholders_in_one_undo_step() {
    use crate::widgets::editor::TextSpanEdit;

    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    // JSON property snippet replacing auto-paired `""`.
    app.editor.lines = vec![String::from("  \"\"")];
    (app.editor.cursor_row, app.editor.cursor_col) = (0, 3);
    app.completion.origin = Some((0, 3));
    let json_item = crate::lsp::CompletionItem {
        label: String::from("\"port\""),
        is_snippet: true,
        text_edit: Some(TextSpanEdit {
            start: (0, 2),
            end: (0, 4),
            new_text: String::from("\"port\": ${1:8080}$0"),
            utf16: true,
        }),
        ..Default::default()
    };
    assert!(app.accept_completion_edit(&json_item));
    assert_eq!(app.editor.lines, ["  \"port\": 8080"]);
    assert_eq!(app.editor.selection_text(), "8080");
    assert!(app.editor.undo());
    assert_eq!(app.editor.lines, ["  \"\""]);

    // CSS property with snippet choice placeholder `${1|block,inline|}`.
    app.editor.lines = vec![String::from("  di")];
    (app.editor.cursor_row, app.editor.cursor_col) = (0, 4);
    app.completion.origin = Some((0, 4));
    let css_item = crate::lsp::CompletionItem {
        label: String::from("display"),
        is_snippet: true,
        text_edit: Some(TextSpanEdit {
            start: (0, 2),
            end: (0, 4),
            new_text: String::from("display: ${1|block,inline|};$0"),
            utf16: true,
        }),
        ..Default::default()
    };
    assert!(app.accept_completion_edit(&css_item));
    assert_eq!(app.editor.lines, ["  display: block;"]);
    assert_eq!(app.editor.selection_text(), "block");
    assert!(app.editor.undo());
    assert_eq!(app.editor.lines, ["  di"]);

    // HTML attribute snippet `class="$1"`.
    app.editor.lines = vec![String::from("<div cl>")];
    (app.editor.cursor_row, app.editor.cursor_col) = (0, 7);
    app.completion.origin = Some((0, 7));
    let html_item = crate::lsp::CompletionItem {
        label: String::from("class"),
        is_snippet: true,
        text_edit: Some(TextSpanEdit {
            start: (0, 5),
            end: (0, 7),
            new_text: String::from("class=\"$1\""),
            utf16: true,
        }),
        ..Default::default()
    };
    assert!(app.accept_completion_edit(&html_item));
    assert_eq!(app.editor.lines, ["<div class=\"\">"]);
    assert_eq!(app.editor.cursor_col, 12);
    assert!(app.editor.undo());
    assert_eq!(app.editor.lines, ["<div cl>"]);
}

/// #1089: with both Auto Save on Focus Change and Format on Save enabled,
/// moving focus to the terminal, switching tabs, or losing window focus
/// formats every due dirty buffer before writing it.
#[cfg(unix)]
#[test]
fn auto_save_on_focus_change_formats_when_format_on_save_is_on() {
    let tmp = prettier_project(true, PRETTIER_STUB);
    let file = tmp.path().join("app.ts");
    let other = tmp.path().join("other.ts");
    std::fs::write(&other, "export const c = \"c\";\n").unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.auto_save_on_focus_change = true;
    app.format_on_save = true;
    app.editor.open_pinned(&file).unwrap();
    app.focus_pane(Pane::Editor);
    // Prime the initial focus signature (launch never writes on its own).
    assert!(!app.tick_auto_save());

    // 1. Edit app.ts, then move focus to the terminal pane.
    app.editor.cursor_row = 1;
    app.editor.cursor_col = 0;
    for ch in "// ".chars() {
        app.editor.insert_char(ch);
    }
    assert!(app.editor.dirty);
    app.focus_pane(Pane::Terminal);
    assert!(app.tick_auto_save());
    assert_eq!(app.save_after_format.as_deref(), Some(file.as_path()));
    wait_for_prettier(&mut app);
    assert!(!app.editor.dirty);
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "import { a } from './a'\n// export const b = 'b'\n",
        "focus change to terminal must format before saving; status {:?}",
        app.status
    );

    // 2. Edit app.ts again (reintroducing quotes + semicolons), then switch
    // to other.ts: the background tab formats and saves while other.ts stays
    // untouched.
    app.focus_pane(Pane::Editor);
    app.tick_auto_save();
    app.editor.lines[1] = String::from("export const b = \"b2\";");
    app.editor.mark_dirty();
    app.editor.open_pinned(&other).unwrap();
    assert!(app.tick_auto_save());
    wait_for_prettier(&mut app);
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "import { a } from './a'\nexport const b = 'b2'\n",
        "switching tabs must format the blurred tab before saving"
    );
    assert_eq!(
        std::fs::read_to_string(&other).unwrap(),
        "export const c = \"c\";\n",
        "the active clean tab must not be rewritten"
    );

    // 3. Edit BOTH app.ts and other.ts, then lose window focus: both files
    // format and save sequentially via the queue.
    app.editor.lines[0] = String::from("export const c = \"c2\";");
    app.editor.mark_dirty();
    app.editor.open_pinned(&file).unwrap();
    app.editor.lines[1] = String::from("export const b = \"b3\";");
    app.editor.mark_dirty();
    assert!(app.on_window_focus_lost());
    wait_for_prettier(&mut app);
    wait_for_prettier(&mut app);
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "import { a } from './a'\nexport const b = 'b3'\n",
        "window focus loss formats the active file"
    );
    assert_eq!(
        std::fs::read_to_string(&other).unwrap(),
        "export const c = 'c2'\n",
        "window focus loss formats queued background files too"
    );
}

/// #1089: `afterDelay` auto-save must keep skipping Format on Save (matching
/// VS Code), and a failing formatter during focus-change auto-save must still
/// save the buffer unformatted so edits are never lost.
#[cfg(unix)]
#[test]
fn after_delay_skips_format_and_failing_focus_formatter_still_saves() {
    let tmp = prettier_project(true, PRETTIER_STUB);
    let file = tmp.path().join("app.ts");
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.auto_save = true;
    app.auto_save_on_focus_change = false;
    app.format_on_save = true;
    app.editor.open_pinned(&file).unwrap();
    app.focus_pane(Pane::Editor);
    app.tick_auto_save();

    app.editor.cursor_row = 1;
    app.editor.cursor_col = 0;
    for ch in "// ".chars() {
        app.editor.insert_char(ch);
    }
    app.editor.last_edit_at =
        std::time::Instant::now().checked_sub(std::time::Duration::from_secs(5));
    assert!(app.tick_auto_save());
    assert!(
        app.prettier_job.is_none(),
        "afterDelay must not spawn Prettier"
    );
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "import { a } from \"./a\";\n// export const b = \"b\";\n",
        "afterDelay writes unformatted"
    );

    // Failing formatter on focus-change auto-save still writes the buffer.
    let tmp_fail = prettier_project(true, "echo 'boom' >&2; exit 1");
    let fail_file = tmp_fail.path().join("app.ts");
    let mut app_fail = App::new(tmp_fail.path().to_path_buf()).unwrap();
    app_fail.auto_save_on_focus_change = true;
    app_fail.format_on_save = true;
    app_fail.editor.open_pinned(&fail_file).unwrap();
    app_fail.focus_pane(Pane::Editor);
    app_fail.tick_auto_save();

    app_fail.editor.cursor_row = 1;
    app_fail.editor.cursor_col = 0;
    for ch in "// ".chars() {
        app_fail.editor.insert_char(ch);
    }
    app_fail.focus_pane(Pane::Terminal);
    assert!(app_fail.tick_auto_save());
    wait_for_prettier(&mut app_fail);
    assert!(!app_fail.editor.dirty);
    assert_eq!(
        std::fs::read_to_string(&fail_file).unwrap(),
        "import { a } from \"./a\";\n// export const b = \"b\";\n",
        "failing formatter must still save unformatted"
    );
}

/// #1089: focus-change auto-save formats the inactive split even when
/// the focused copy sharing its file is skipped (#1020).
#[cfg(unix)]
#[test]
fn focus_change_auto_save_formats_dirty_inactive_split_beside_focused_split() {
    let tmp = prettier_project(true, PRETTIER_STUB);
    let file = tmp.path().join("app.ts");

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.auto_save_on_focus_change = true;
    app.format_on_save = true;
    app.editor.open_pinned(&file).unwrap();
    app.focus_pane(Pane::Editor);
    // Prime focus before editing.
    assert!(!app.tick_auto_save());

    // Split after editing. Both tabs show the unsaved text.
    app.editor.lines[1] = String::from("export const b = \"dirty\";");
    app.editor.mark_dirty();
    let dirty_buf_id = app.editor.tab_id;
    app.split_editor();
    assert!(app.editor.dirty, "split inherits unsaved edits");
    assert_ne!(
        app.editor.tab_id, dirty_buf_id,
        "split must create a distinct buffer_id"
    );
    assert!(
        app.editor_layout
            .inactive_groups()
            .flat_map(|g| g.editors.iter())
            .any(|e| e.tab_id == dirty_buf_id && e.dirty),
        "inactive split still holds the dirty buffer"
    );

    // Run the focus-change sweep while the new split is focused. The
    // previous tab must format once on behalf of both views.
    assert!(app.sweep_auto_save(false));
    assert_eq!(app.save_after_format.as_deref(), Some(file.as_path()));
    assert_eq!(app.save_after_format_buffer, Some(dirty_buf_id));
    wait_for_prettier(&mut app);

    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "import { a } from './a'\nexport const b = 'dirty'\n",
        "dirty inactive split must be formatted and saved; status {:?}",
        app.status
    );
    assert!(
        app.editor_layout
            .inactive_groups()
            .flat_map(|g| g.editors.iter())
            .find(|e| e.tab_id == dirty_buf_id)
            .is_some_and(|e| !e.dirty),
        "dirty inactive split must be marked clean after save"
    );
}

/// Start the first view's format-on-save with another split focused,
/// so the server must hold the request's text until its reply (#1089).
fn split_format_on_save_in_flight(tmp: &tempfile::TempDir, file: &std::path::Path) -> (App, u64) {
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let lsp = crate::lsp::LspManager::new(tmp.path().to_path_buf()).unwrap();
    lsp.set_formatting_support_for_test(crate::lsp::Language::RUST, true);
    app.lsp.manager = Some(lsp);
    app.auto_save_on_focus_change = true;
    app.format_on_save = true;
    app.editor.open_pinned(file).unwrap();
    app.focus_pane(Pane::Editor);
    assert!(!app.tick_auto_save());

    // The newly focused copy shares this edit.
    app.editor.lines[0] = String::from("fn main() { let dirty = 2; }");
    app.editor.mark_dirty();
    let dirty_buf_id = app.editor.tab_id;
    app.split_editor();
    assert!(app.editor.dirty);
    // Leaving the first pane triggers LSP format-on-save for its tab.
    assert!(app.sweep_auto_save(false));
    assert_eq!(app.format_request_buffer, Some(dirty_buf_id));
    (app, dirty_buf_id)
}

/// #1089: an inactive view's request holds the path until formatting
/// completes. The server then sees the text just saved in both splits.
#[test]
fn lsp_format_for_dirty_inactive_split_holds_sync_lsp_until_reply_lands() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("demo.rs");
    std::fs::write(&file, "fn main() { let clean = 1; }\n").unwrap();

    let (mut app, _) = split_format_on_save_in_flight(&tmp, &file);
    assert_eq!(
        app.format_request_held_path.as_deref(),
        Some(file.as_path()),
        "in-flight non-primary split format must hold the path back from sync_lsp"
    );
    assert_eq!(
        app.lsp
            .manager
            .as_ref()
            .unwrap()
            .synced_text_for_test(&file)
            .as_deref(),
        Some("fn main() { let dirty = 2; }\n")
    );

    // Calling `sync_lsp()` while formatting is still in flight must NOT
    // overwrite the server with the focused split's text.
    app.sync_lsp();
    assert_eq!(
        app.lsp
            .manager
            .as_ref()
            .unwrap()
            .synced_text_for_test(&file)
            .as_deref(),
        Some("fn main() { let dirty = 2; }\n"),
        "sync_lsp must not clobber the server's text with the other split mid-format"
    );

    // Once formatting lands, the hold releases and the next `sync_lsp()`
    // resyncs the primary split cleanly.
    app.land_format(Some(Vec::new()), false, Some(file.clone()), None);
    assert!(app.format_request_held_path.is_none());
    app.sync_lsp();
    assert_eq!(
        app.lsp
            .manager
            .as_ref()
            .unwrap()
            .synced_text_for_test(&file)
            .as_deref(),
        Some("fn main() { let dirty = 2; }\n")
    );
}

/// The text the language server was last sent for `path`.
fn server_text(app: &App, path: &std::path::Path) -> Option<String> {
    app.lsp.manager.as_ref()?.synced_text_for_test(path)
}

/// #1089 (review): restarting the language servers abandons a split's
/// format-on-save and saves it as typed; the hold it put on the file ends
/// with it, so the new servers are sent the file.
#[test]
fn restarting_language_servers_mid_split_format_releases_its_hold() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("demo.rs");
    std::fs::write(&file, "fn main() { let clean = 1; }\n").unwrap();
    let (mut app, _) = split_format_on_save_in_flight(&tmp, &file);
    assert!(app.format_request_held_path.is_some());

    app.restart_language_servers();
    assert!(app.format_request_held_path.is_none(), "{}", app.status);
    assert!(app.save_after_format.is_none());
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "fn main() { let dirty = 2; }\n",
        "the abandoned format-on-save still saved"
    );
    app.sync_lsp();
    assert_eq!(
        server_text(&app, &file).as_deref(),
        Some("fn main() { let dirty = 2; }\n"),
        "the restarted servers get the file's primary copy"
    );
}

/// #1089 (review): neither Format Document nor Format Selection on the
/// focused copy replaces a split's format-on-save still in flight: the
/// server holds that split's text, and its save would lose its formatting.
#[test]
fn explicit_formatting_waits_for_another_splits_format_on_save() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("demo.rs");
    std::fs::write(&file, "fn main() { let clean = 1; }\n").unwrap();
    let (mut app, dirty_buf_id) = split_format_on_save_in_flight(&tmp, &file);
    let request = app.format_request_id;

    app.focus_pane(Pane::Editor);
    app.start_format_document();
    assert!(app.status.contains("format on save"), "{}", app.status);
    app.editor.selection = Some(crate::widgets::editor::EditorSelection {
        anchor: (0, 0),
        head: (0, 4),
    });
    app.format_selection();
    assert!(app.status.contains("format on save"), "{}", app.status);

    assert_eq!(app.format_request_id, request);
    assert_eq!(app.format_request_buffer, Some(dirty_buf_id));
    assert_eq!(
        app.format_request_held_path.as_deref(),
        Some(file.as_path())
    );
    assert_eq!(
        server_text(&app, &file).as_deref(),
        Some("fn main() { let dirty = 2; }\n")
    );
}

#[test]
fn a_selection_in_the_saving_tab_cannot_replace_a_pending_document_format() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("demo.rs");
    std::fs::write(&file, "fn main() {}\n").unwrap();
    let (mut app, _) = split_format_on_save_in_flight(&tmp, &file);
    app.focus_pane(Pane::Editor);
    let id = app.editor.tab_id;
    app.save_after_format_buffer = Some(id);
    app.format_request_buffer = Some(id);
    let pending = app.format_request_id;
    assert!(pending.is_some());
    assert!(app.pending_format_save_matches(&file, Some(id)));
    app.editor.selection = Some(crate::widgets::editor::EditorSelection {
        anchor: (0, 0),
        head: (0, 2),
    });
    app.format_selection();
    assert_eq!(app.format_request_id, pending);
    assert!(!app.format_request_selection);
    assert!(app.status.contains("format on save"));
}

/// #1089 (review): the server is sent the formatted tab's own text right
/// before the request. `sync_lsp` tells two splits apart by edit count
/// alone, so it can leave another split's text there; an answer computed
/// from that would be applied to this tab.
#[test]
fn formatting_sends_the_target_tabs_own_text_first() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("demo.rs");
    std::fs::write(&file, "fn main() { let clean = 1; }\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.lsp.manager = Some(crate::lsp::LspManager::new(tmp.path().to_path_buf()).unwrap());
    app.editor.open_pinned(&file).unwrap();
    app.focus_pane(Pane::Editor);
    app.sync_lsp();
    // Another split's text on the server, at the focused tab's edit count.
    let fooled = |app: &mut App| {
        app.lsp
            .manager
            .as_ref()
            .unwrap()
            .change_doc(file.clone(), String::from("fn main() { let other = 3; }\n"));
        app.lsp.last_seen.insert(file.clone(), app.editor.edit_seq);
        app.sync_lsp();
        assert_eq!(
            server_text(app, &file).as_deref(),
            Some("fn main() { let other = 3; }\n")
        );
    };

    fooled(&mut app);
    app.start_format_document();
    assert_eq!(
        server_text(&app, &file).as_deref(),
        Some("fn main() { let clean = 1; }\n")
    );
    assert!(app.format_request_id.is_some());
    assert!(
        app.format_request_held_path.is_none(),
        "the focused copy is primary"
    );

    fooled(&mut app);
    app.editor.selection = Some(crate::widgets::editor::EditorSelection {
        anchor: (0, 0),
        head: (0, 4),
    });
    app.format_selection();
    assert_eq!(
        server_text(&app, &file).as_deref(),
        Some("fn main() { let clean = 1; }\n")
    );
    assert!(app.format_request_selection);
}

/// #1089 (review): while an approval check has a proposal's text on the
/// server, nothing formats the file there: Format Document waits, and a
/// format-on-save writes the buffer as typed, leaving the proposal alone.
#[test]
fn formatting_leaves_an_approval_checks_text_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("demo.rs");
    std::fs::write(&file, "fn main() { let clean = 1; }\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let lsp = crate::lsp::LspManager::new(tmp.path().to_path_buf()).unwrap();
    lsp.set_formatting_support_for_test(crate::lsp::Language::RUST, true);
    app.lsp.manager = Some(lsp);
    app.format_on_save = true;
    app.editor.open_pinned(&file).unwrap();
    app.focus_pane(Pane::Editor);
    app.sync_lsp();
    let now = std::time::Instant::now();
    app.approval_check = Some(crate::agent_approval::ProposalCheck {
        arrived: now,
        started: now,
        path: file.clone(),
        opened: false,
        by_server: Default::default(),
    });
    let proposal = "fn main() { let proposed = 4; }\n";
    app.lsp
        .manager
        .as_ref()
        .unwrap()
        .change_doc(file.clone(), proposal.to_string());

    app.start_format_document();
    assert!(app.status.contains("approval check"), "{}", app.status);
    assert!(app.format_request_id.is_none());
    assert_eq!(server_text(&app, &file).as_deref(), Some(proposal));

    app.editor.lines[0] = String::from("fn main() { let typed = 5; }");
    app.editor.mark_dirty();
    app.save();
    assert!(app.format_request_id.is_none());
    assert!(app.save_after_format.is_none(), "{}", app.status);
    assert!(!app.editor.dirty, "{}", app.status);
    assert!(app.status.contains("without formatting"), "{}", app.status);
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "fn main() { let typed = 5; }\n"
    );
    assert_eq!(server_text(&app, &file).as_deref(), Some(proposal));
}

/// #1089 (review): while one split waits on its format-on-save, an automatic
/// write leaves the file's other splits alone: the deferred write would meet
/// the disk they changed and report a conflict croft caused itself.
#[test]
fn auto_save_spares_other_splits_of_a_file_awaiting_format_on_save() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("demo.rs");
    std::fs::write(&file, "fn main() { let clean = 1; }\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.auto_save = true;
    app.auto_save_on_focus_change = false;
    app.editor.open_pinned(&file).unwrap();
    app.focus_pane(Pane::Editor);
    let waiting = app.editor.tab_id;
    app.split_editor();
    assert_ne!(app.editor.tab_id, waiting);
    // The split it is waiting on stands for a Cmd+S whose formatter has
    // not answered yet.
    app.arm_deferred_save_for(file.clone(), Some(waiting), false);

    app.editor.lines[0] = String::from("fn main() { let other = 2; }");
    app.editor.mark_dirty();
    app.editor.last_edit_at =
        std::time::Instant::now().checked_sub(std::time::Duration::from_secs(5));
    app.tick_auto_save();
    assert!(app.editor.dirty, "{}", app.status);
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "fn main() { let clean = 1; }\n"
    );

    // Once nothing waits on the file, the split is written as usual.
    app.save_after_format = None;
    app.save_after_format_buffer = None;
    app.tick_auto_save();
    assert!(!app.editor.dirty, "{}", app.status);
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "fn main() { let other = 2; }\n"
    );
}

/// #1089: timing out a slow Prettier job during queued focus-change auto-save
/// must drop that job so it cannot prematurely complete the next queued file,
/// and a mismatched Prettier completion never completes another file's save.
#[cfg(unix)]
#[test]
fn timed_out_prettier_job_cannot_complete_later_queued_focus_save() {
    // Slow for app.ts, instant for other.ts.
    let script = r#"
case "$2" in
  *app.ts) sleep 0.4 ;;
esac
sed -e "s/\"/'/g" -e 's/;$//'
"#;
    let tmp = prettier_project(true, script);
    let a = tmp.path().join("app.ts");
    let b = tmp.path().join("other.ts");
    std::fs::write(&b, "export const c = \"c\";\n").unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.auto_save_on_focus_change = true;
    app.format_on_save = true;
    app.editor.open_pinned(&a).unwrap();
    app.editor.lines[1] = String::from("export const b = \"slow\";");
    app.editor.mark_dirty();
    app.editor.open_pinned(&b).unwrap();
    app.editor.lines[0] = String::from("export const c = \"queued\";");
    app.editor.mark_dirty();
    // Put a.ts active so sweep collects a.ts first (first in tab list) and
    // queues b.ts behind it on window focus loss.
    app.editor.select(0);
    app.focus_pane(Pane::Editor);
    app.tick_auto_save();

    assert!(app.on_window_focus_lost());
    assert_eq!(app.save_after_format.as_deref(), Some(a.as_path()));
    assert_eq!(
        app.prettier_job.as_ref().map(|j| j.path.as_path()),
        Some(a.as_path())
    );

    // Force a.ts's format-on-save to time out before its slow Prettier exits.
    let overdue =
        std::time::Instant::now() + FORMAT_ON_SAVE_TIMEOUT + std::time::Duration::from_millis(50);
    assert!(app.drain_lsp_format_at(overdue));
    assert_eq!(
        std::fs::read_to_string(&a).unwrap(),
        "import { a } from \"./a\";\nexport const b = \"slow\";\n",
        "timed-out a.ts writes unformatted"
    );
    assert_eq!(
        app.save_after_format.as_deref(),
        Some(b.as_path()),
        "timeout must advance the queue to b.ts"
    );
    assert_eq!(
        app.prettier_job.as_ref().map(|j| j.path.as_path()),
        Some(b.as_path()),
        "stale Prettier job for a.ts must be replaced by b.ts"
    );

    // Now b.ts formats and saves cleanly.
    wait_for_prettier(&mut app);
    assert_eq!(
        std::fs::read_to_string(&b).unwrap(),
        "export const c = 'queued'\n",
        "queued b.ts must format and save cleanly"
    );
    assert!(app.save_after_format.is_none());

    // Direct guard: a Prettier job finishing for a.ts while b.ts is armed must
    // never complete b.ts's deferred save.
    app.editor.open_pinned(&b).unwrap();
    app.editor.lines[0] = String::from("export const c = \"guard\";");
    app.editor.mark_dirty();
    app.arm_deferred_save();
    let bin = crate::prettier::for_file(&a).unwrap();
    app.prettier_job = Some(crate::prettier::Job::spawn(
        bin,
        a.clone(),
        String::from("import { a } from \"./a\";\n"),
    ));
    app.prettier_job_buffer = None;
    wait_for_prettier(&mut app);
    assert_eq!(
        app.save_after_format.as_deref(),
        Some(b.as_path()),
        "unrelated Prettier completion must not consume b.ts's pending save"
    );
    assert_eq!(
        std::fs::read_to_string(&b).unwrap(),
        "export const c = 'queued'\n",
        "b.ts must remain unwritten until its own formatter answers"
    );
}

#[test]
fn the_outline_and_save_formatter_follow_language_mode_without_an_edit() {
    let root = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(
        root.path(),
        "run",
        "#!/usr/bin/env python3\ndef deploy():\n    pass\n",
    );
    let path = app.editor.path.clone().unwrap();
    app.language_formatters
        .insert("python".into(), "example.format".into());
    for choice in ["auto", "plaintext", "python"] {
        app.set_editor_language(choice);
        app.sync_lsp();
        app.sync_outline();
        let python = choice != "plaintext";
        assert_eq!(
            app.outline.symbols().iter().any(|s| s.name == "deploy"),
            python,
            "outline for {choice}"
        );
        assert_eq!(
            app.foreign_formatter_for_path(&path, false).is_some(),
            python
        );
    }
}

/// #1066: typing over the `#!` line of an open script moves its grammar with
/// its server, and a mode picked by hand stays.
#[test]
fn editing_the_shebang_switches_grammar_and_server_together() {
    use crate::highlight::LangKind;
    use crate::lsp::Language;

    let root = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(root.path(), "run", "#!/bin/bash\necho hi\n");
    let path = app.editor.path.clone().unwrap();
    app.sync_lsp();
    assert_eq!(app.editor.language(), Some(LangKind::Bash));
    let sent = |app: &App| {
        let lsp = app.lsp.manager.as_ref().unwrap();
        lsp.synced_language_for_test(&path)
    };
    let retype = |app: &mut App, from: usize, text: &str| {
        app.editor.cursor_row = 0;
        app.editor.cursor_col = app.editor.lines[0].chars().count();
        while app.editor.lines[0].chars().count() > from {
            app.editor.backspace();
        }
        for c in text.chars() {
            app.editor.insert_char(c);
        }
        app.sync_lsp();
    };
    retype(&mut app, 2, "/usr/bin/python3");
    assert_eq!(app.editor.lines[0], "#!/usr/bin/python3");
    assert_eq!(app.editor.language(), Some(LangKind::Python));
    assert_eq!(sent(&app), Some(Some(Language::PYTHON)));
    assert!(!app.editor.language_picked_by_hand());

    // With no interpreter left, neither a grammar nor a server is.
    retype(&mut app, 0, "echo");
    assert_eq!(app.editor.language(), None);
    assert_eq!(sent(&app), None);
    assert!(!app.lsp.last_seen.contains_key(&path));

    app.set_editor_language("shellscript");
    retype(&mut app, 0, "#!/usr/bin/python3");
    assert_eq!(app.editor.language(), Some(LangKind::Bash));
    assert_eq!(sent(&app), Some(Some(Language::BASH)));
}

/// #1066: every reply is matched to a buffer by the `edit_seq` it was asked
/// at, so a mode switch moves it on: colours, linked tags and on-type edits
/// the old server already sent must not land in the Plain Text buffer.
#[test]
fn a_mode_switch_turns_away_replies_already_on_their_way() {
    let root = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(root.path(), "page.html", "<div></div>\n");
    let path = app.editor.path.clone().unwrap();
    app.sync_lsp();
    let asked_at = app.editor.edit_seq;
    let reply = crate::lsp::manager::FormatResult {
        request_id: 7,
        path: path.clone(),
        edits: None,
        unsupported: false,
        server: None,
    };
    app.on_type_request = Some(FileRequest {
        id: 7,
        path: path.clone(),
        seq: asked_at,
    });
    app.linked_request = Some(FileRequest {
        id: 8,
        path: path.clone(),
        seq: asked_at,
    });
    assert!(matches!(
        app.on_type_reply_disposition(&reply),
        OnTypeReply::Apply
    ));

    app.set_editor_language("plaintext");
    assert_ne!(app.editor.edit_seq, asked_at);
    assert!(!app.editor.dirty, "a mode is not an edit");
    assert!(!app.editor.has_linked_ranges());
    assert!(app.linked_request.is_none());
    assert!(matches!(
        app.on_type_reply_disposition(&reply),
        OnTypeReply::NotOurs
    ));
}

/// #1066: a file is open on one server at a time, so its mode is the same in
/// every split; Plain Text in one no longer reopens it from the other.
#[test]
fn a_mode_applies_to_every_split_of_the_file() {
    let root = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(root.path(), "main.py", "x = 1\n");
    let path = app.editor.path.clone().unwrap();
    app.split_editor();
    app.sync_lsp();
    app.set_editor_language("plaintext");
    app.sync_lsp();
    assert!(
        app.editor_layout
            .all_groups(&app.editor)
            .all(|g| g.language().is_none())
    );
    let lsp = app.lsp.manager.as_ref().unwrap();
    assert_eq!(lsp.synced_language_for_test(&path), None);
}

/// #1066: a file opened again in another group takes the mode picked for it,
/// so its text is not sent under the language its name suggests.
#[test]
fn a_file_opened_again_in_another_group_keeps_its_picked_mode() {
    let root = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(root.path(), "main.py", "x = 1\n");
    let path = app.editor.path.clone().unwrap();
    let other = root.path().join("other.py");
    std::fs::write(&other, "y = 2\n").unwrap();
    app.sync_lsp();
    app.set_editor_language("plaintext");
    app.sync_lsp();
    app.split_editor();
    app.editor.open_pinned(&other).unwrap();
    app.sync_lsp();
    let idx = app.editor.find_buffer_tab(&path).unwrap();
    app.editor.close_tab(idx);
    app.editor.open_pinned(&path).unwrap();
    assert!(!app.editor.language_picked_by_hand());
    app.sync_lsp();
    assert!(app.editor.language().is_none());
    let lsp = app.lsp.manager.as_ref().unwrap();
    assert_eq!(lsp.synced_language_for_test(&path), None);
}

/// #1066: a formatter's answer asked for before a mode switch changes nothing
/// after it: the save it held writes the text as typed, and a Plain Text save
/// asks no server for source actions.
#[test]
fn a_mode_switch_during_a_save_writes_the_text_as_typed() {
    let root = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(root.path(), "main.py", "x=1\n");
    let path = app.editor.path.clone().unwrap();
    app.format_on_save = true;
    app.editor.insert_char('a');
    app.arm_deferred_save();
    assert!(app.start_format_document_for(path.clone(), Some(app.editor.tab_id)));
    app.set_editor_language("plaintext");
    app.land_format(
        Some(vec![crate::text_edit::TextSpanEdit {
            start: (0, 0),
            end: (0, 1),
            new_text: String::from("late"),
            utf16: true,
        }]),
        false,
        Some(path.clone()),
        None,
    );
    assert!(app.save_after_format.is_none());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "ax=1\n");

    // Saved as Plain Text, no action is asked for in the first place.
    app.code_actions_on_save =
        serde_json::from_value(serde_json::json!({"source.fixAll": "always"})).unwrap();
    app.editor.insert_char('b');
    app.save();
    assert!(app.source_save.is_none());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "abx=1\n");
    let lsp = app.lsp.manager.as_ref().unwrap();
    assert_eq!(lsp.synced_language_for_test(&path), None);
}

/// #1066: Prettier goes by a file's name, so it leaves a tab alone whose picked
/// mode says otherwise: it never starts for one, a run a switch overtook
/// changes nothing, and the save that held for it writes the text as typed.
#[cfg(unix)]
#[test]
fn prettier_leaves_a_plain_text_tab_alone() {
    let tmp = prettier_project(true, PRETTIER_STUB);
    let file = tmp.path().join("app.ts");
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&file).unwrap();
    let typed = app.editor.lines.clone();
    app.start_format_document();
    assert!(app.prettier_job.is_some());
    app.set_editor_language("plaintext");
    wait_for_prettier(&mut app);
    assert_eq!(app.editor.lines, typed, "status {:?}", app.status);

    std::fs::remove_file(tmp.path().join("args.txt")).unwrap();
    app.start_format_document();
    assert!(app.prettier_job.is_none());
    app.format_on_save = true;
    app.editor.insert_char('x');
    app.save();
    assert!(app.save_after_format.is_none() && app.prettier_job.is_none());
    let saved = std::fs::read_to_string(&file).unwrap();
    assert!(saved.starts_with("ximport { a } from \"./a\";"), "{saved}");
    assert!(!tmp.path().join("args.txt").exists(), "Prettier never ran");

    // Picking the language the name gives anyway changes nothing for it.
    app.set_editor_language("typescript");
    app.start_format_document();
    assert!(app.prettier_job.is_some());
}

/// #1066: a report an old server had already sent when its file moved to
/// another mode is not shown, nor taken for one about a proposal; the servers
/// of the mode it is in now, and of files no tab holds, still report.
#[test]
fn a_report_from_the_server_a_file_has_left_is_dropped() {
    let root = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(root.path(), "main.py", "x = 1\n");
    let path = app.editor.path.clone().unwrap();
    app.lsp
        .manager
        .as_mut()
        .unwrap()
        .set_registered_servers_for_test(crate::lsp::Language::PYTHON, &["ty"]);
    app.sync_lsp();
    let report = |app: &mut App| {
        app.lsp.diagnostics.clear();
        app.apply_diagnostics_updates(vec![crate::lsp::manager::DiagnosticsUpdate {
            path: path.clone(),
            server: String::from("ty"),
            diagnostics: vec![diag_on_line(0, "late")],
            pulled: false,
        }]);
        app.lsp.diagnostics.contains_key(&path)
    };
    assert!(report(&mut app));
    app.set_editor_language("plaintext");
    assert!(!report(&mut app));

    app.approval_check = Some(crate::agent_approval::ProposalCheck {
        arrived: std::time::Instant::now(),
        started: std::time::Instant::now(),
        path: path.clone(),
        opened: false,
        by_server: std::collections::HashMap::new(),
    });
    report(&mut app);
    assert!(app.approval_check.take().unwrap().by_server.is_empty());

    app.set_editor_language("auto");
    assert!(report(&mut app));
    app.set_editor_language("plaintext");
    let idx = app.editor.find_buffer_tab(&path).unwrap();
    app.editor.close_tab(idx);
    assert!(report(&mut app), "a file no tab holds is the project's");
}

/// #1066: formatting never opens a Plain Text buffer on the server its name
/// suggests, and a mode waits while an approval check has the file.
#[test]
fn plain_text_is_not_sent_for_formatting_and_a_check_holds_the_mode() {
    let root = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(root.path(), "main.py", "x = 1\n");
    let path = app.editor.path.clone().unwrap();
    app.set_editor_language("plaintext");
    let id = app.editor.tab_id;
    assert!(!app.start_format_document_for(path.clone(), Some(id)));
    assert!(app.format_request_id.is_none());
    app.editor.select_all();
    app.format_selection();
    assert!(app.format_request_id.is_none());
    assert_eq!(app.status, "No formatter available for this file");
    let lsp = app.lsp.manager.as_ref().unwrap();
    assert_eq!(lsp.synced_language_for_test(&path), None);

    app.set_editor_language("python");
    app.approval_check = Some(crate::agent_approval::ProposalCheck {
        arrived: std::time::Instant::now(),
        started: std::time::Instant::now(),
        path,
        opened: false,
        by_server: std::collections::HashMap::new(),
    });
    app.set_editor_language("plaintext");
    assert_eq!(
        app.editor.language(),
        Some(crate::highlight::LangKind::Python)
    );
    assert!(app.status.contains("approval check"), "{}", app.status);
}

/// #1066: extensionless shebang scripts and shell dotfiles highlight and sync
/// to the matching language server automatically; picking a language via the
/// filterable Change Language Mode picker re-routes the LSP layer as well.
#[test]
fn shebang_dotfiles_manual_override_and_filterable_language_picker() {
    use crate::highlight::LangKind;
    use crate::lsp::Language;
    use crate::widgets::command_palette::Command;
    use crate::widgets::list_picker::ListPurpose;

    let tmp = tempfile::tempdir().unwrap();
    let py_script = tmp.path().join("run");
    let sh_script = tmp.path().join("deploy");
    let bashrc = tmp.path().join(".bashrc");
    let plain_script = tmp.path().join("no_shebang");
    std::fs::write(&py_script, "#!/usr/bin/env python3\nimport sys\n").unwrap();
    std::fs::write(&sh_script, "#!/bin/bash\nset -euo pipefail\necho \"$1\"\n").unwrap();
    std::fs::write(&bashrc, "export PATH=$HOME/bin:$PATH\n").unwrap();
    std::fs::write(&plain_script, "echo hello\n").unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    // 1. Shebang Python script -> Python highlighting + Python LSP open.
    assert!(app.open_file_at_launch(&py_script));
    assert_eq!(app.editor.language(), Some(LangKind::Python));
    assert_eq!(app.editor_language(), Some(Language::PYTHON));
    app.sync_lsp();
    assert_eq!(
        app.lsp
            .manager
            .as_ref()
            .unwrap()
            .synced_language_for_test(&py_script),
        Some(Some(Language::PYTHON))
    );

    // 2. Shebang Bash script -> Shell Script highlighting + Bash LSP open.
    assert!(app.open_file_at_launch(&sh_script));
    assert_eq!(app.editor.language(), Some(LangKind::Bash));
    assert_eq!(app.editor_language(), Some(Language::BASH));
    app.sync_lsp();
    assert_eq!(
        app.lsp
            .manager
            .as_ref()
            .unwrap()
            .synced_language_for_test(&sh_script),
        Some(Some(Language::BASH))
    );

    // 3. Shell dotfile `.bashrc` -> Shell Script highlighting + Bash LSP open.
    assert!(app.open_file_at_launch(&bashrc));
    assert_eq!(app.editor.language(), Some(LangKind::Bash));
    assert_eq!(app.editor_language(), Some(Language::BASH));
    app.sync_lsp();
    assert_eq!(
        app.lsp
            .manager
            .as_ref()
            .unwrap()
            .synced_language_for_test(&bashrc),
        Some(Some(Language::BASH))
    );

    // 4. Extensionless plain script without shebang -> Plain Text, no LSP;
    //    then Change Language Mode palette command opens a filterable picker,
    //    filtering by "shell" and confirming switches BOTH highlighting AND LSP.
    assert!(app.open_file_at_launch(&plain_script));
    assert_eq!(app.editor.language(), None);
    assert_eq!(app.editor_language(), None);
    app.sync_lsp();
    assert_eq!(
        app.lsp
            .manager
            .as_ref()
            .unwrap()
            .synced_language_for_test(&plain_script),
        None
    );

    app.run_command(Command::ChangeLanguageMode);
    let picker = app
        .list_picker
        .as_mut()
        .expect("Change Language Mode opens a filterable list picker");
    assert_eq!(picker.purpose, ListPurpose::LanguageMode);
    for ch in "shell".chars() {
        picker.push_char(ch);
    }
    assert_eq!(picker.visible_count(), 1);
    assert!(
        picker
            .selected_row()
            .unwrap()
            .label
            .contains("Shell Script")
    );
    app.confirm_list_picker();
    assert_eq!(app.editor.language(), Some(LangKind::Bash));
    assert_eq!(app.editor_language(), Some(Language::BASH));
    assert_eq!(
        app.lsp
            .manager
            .as_ref()
            .unwrap()
            .synced_language_for_test(&plain_script),
        Some(Some(Language::BASH)),
        "picking Shell Script must open the document on bash-language-server"
    );

    assert!(
        app.editor.clean_cache_text().is_none(),
        "keep override tokens out of the disk cache"
    );
    app.set_editor_language("python");
    assert_eq!(
        app.lsp
            .manager
            .as_ref()
            .unwrap()
            .synced_language_for_test(&plain_script),
        Some(Some(Language::PYTHON))
    );
    assert!(!app.lsp_sync_has_work());

    // 5. Switching back to Plain Text closes it on the language server.
    app.set_editor_language("plaintext");
    assert_eq!(app.editor.language(), None);
    assert_eq!(app.editor_language(), None);
    assert_eq!(
        app.lsp
            .manager
            .as_ref()
            .unwrap()
            .synced_language_for_test(&plain_script),
        None,
        "picking Plain Text must close the document on its language server"
    );

    // A forced Plain Text choice outlives a content restore. Auto Detect
    // reads the modified opening line, without saving or reopening the tab.
    app.editor
        .restore_unsaved_text("#!/usr/bin/env python3\nprint('recovered')\n");
    app.sync_lsp();
    assert_eq!(app.editor_language(), None);
    app.open_language_mode_picker();
    let picker = app.list_picker.as_mut().unwrap();
    for ch in "auto".chars() {
        picker.push_char(ch);
    }
    assert_eq!(picker.selected_row().unwrap().id, "auto");
    app.confirm_list_picker();
    assert_eq!(app.editor.language(), Some(LangKind::Python));
    assert_eq!(app.editor_language(), Some(Language::PYTHON));
    assert!(!app.editor.language_picked_by_hand());
    assert_eq!(
        app.lsp
            .manager
            .as_ref()
            .unwrap()
            .synced_language_for_test(&plain_script),
        Some(Some(Language::PYTHON))
    );
    app.editor.restore_unsaved_text("#!/bin/bash\necho hello\n");
    app.sync_lsp();
    assert_eq!(app.editor.language(), Some(LangKind::Bash));
    assert_eq!(
        app.lsp
            .manager
            .as_ref()
            .unwrap()
            .synced_language_for_test(&plain_script),
        Some(Some(Language::BASH))
    );
    assert!(!app.lsp_sync_has_work());
}

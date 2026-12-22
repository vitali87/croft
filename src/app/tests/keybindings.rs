//! Keybindings: the keymap, default bindings, chords, recorded shortcuts and
//! macros.

use super::*;

// ---- Mouse gesture bindings & dispatch -------------------------------------

/// Bound mouse gestures dispatch by clicked region (`file_tree` vs `editor`),
/// dismiss hover and tab tooltips on fire, and match wheel gestures strictly by
/// modifier set.
#[test]
fn bound_mouse_gesture_dispatches_by_region_wheel_and_dismisses_popups() {
    let (mut app, _tmp) = tree_app_with_keymap(
        r#"[{"key": "ctrl+click", "command": "quick_open", "when": "file_tree"},
            {"key": "ctrl+click", "command": "toggle_side_bar", "when": "editor"},
            {"key": "wheel_up", "command": "quick_open", "when": "editor"}]"#,
    );
    assert!(app.file_finder.is_none(), "nothing open yet");

    // Clicking in the file tree runs the `file_tree` row, leaves the editor row
    // untouched, and dismisses stale hover and tab tooltips.
    app.hover.popup = Some(crate::widgets::hover_popup::HoverPopup::new(
        String::from("stale hover"),
        (1, 1),
    ));
    app.tab_tooltip = Some(crate::widgets::hover_popup::HoverPopup::new(
        String::from("stale tab tooltip"),
        (1, 1),
    ));
    let tree_was = app.show_tree;
    let mut in_tree = mouse(
        MouseEventKind::Down(MouseButton::Left),
        app.tree.last_area.x + 2,
        app.tree.last_area.y + 1,
    );
    in_tree.modifiers = KeyModifiers::CONTROL;
    app.handle_mouse(in_tree);
    assert!(
        app.file_finder.is_some(),
        "a click in the tree runs the file_tree row"
    );
    assert_eq!(
        app.show_tree, tree_was,
        "and must not run the editor row bound to the same spelling"
    );
    assert!(
        app.hover.popup.is_none(),
        "a fired binding must dismiss the hover it painted over"
    );
    assert!(app.tab_tooltip.is_none(), "and the tab tooltip with it");

    // Wheel bindings require an exact modifier match: ctrl+wheel_up does not
    // match a bare `wheel_up` row, while bare wheel_up fires.
    app.file_finder = None;
    let (ecol, erow) = (app.editor.last_inner.x + 4, app.editor.last_inner.y + 1);
    let mut mod_wheel = mouse(MouseEventKind::ScrollUp, ecol, erow);
    mod_wheel.modifiers = KeyModifiers::CONTROL;
    app.handle_mouse(mod_wheel);
    assert!(
        app.file_finder.is_none(),
        "ctrl+wheel_up must not match a bare `wheel_up` row"
    );
    app.handle_mouse(mouse(MouseEventKind::ScrollUp, ecol, erow));
    assert!(
        app.file_finder.is_some(),
        "a bare wheel_up binding must fire through the dispatch"
    );

    // Clicking in the editor runs the `editor` row rather than `file_tree`.
    app.file_finder = None;
    let mut in_editor = mouse(MouseEventKind::Down(MouseButton::Left), ecol, erow);
    in_editor.modifiers = KeyModifiers::CONTROL;
    app.handle_mouse(in_editor);
    assert_ne!(
        app.show_tree, tree_was,
        "ctrl+click in the editor runs the editor row"
    );
    assert!(
        app.file_finder.is_none(),
        "and must not run the file_tree row"
    );
}

/// Click and double-click bindings keep click trackers isolated: a plain
/// `click` binding still feeds the plain `double_click` beside it, a bound
/// `ctrl+click` never arms plain word-select double-click, and the first click
/// of a bound `ctrl+double_click` is swallowed instead of firing built-in Go to
/// Definition.
#[test]
fn mouse_click_and_double_click_bindings_preserve_tracker_isolation() {
    // 1. A firing `click` binding in `file_tree` still records into the plain
    // tracker so `double_click` beside it fires on the second click.
    let (mut app, _tmp) = tree_app_with_keymap(
        r#"[{"key": "click", "command": "save_file", "when": "file_tree"},
            {"key": "double_click", "command": "quick_open", "when": "file_tree"}]"#,
    );
    let (tcol, trow) = (app.tree.last_area.x + 2, app.tree.last_area.y + 1);
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), tcol, trow));
    assert!(
        app.file_finder.is_none(),
        "the first click is a single and must run the `click` row"
    );
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), tcol, trow));
    assert!(
        app.file_finder.is_some(),
        "the second must still read as a double"
    );

    // 2. A bound `ctrl+click` in the editor must not arm the plain double-click
    // tracker, so a following ordinary click does not select a word.
    app.file_finder = None;
    app.keymap = crate::keymap::Keymap::from_json(
        r#"[{"key": "ctrl+click", "command": "save_file", "when": "editor"}]"#,
    );
    let (ecol, erow) = (app.editor.last_inner.x + 12, app.editor.last_inner.y);
    let mut ctrl = mouse(MouseEventKind::Down(MouseButton::Left), ecol, erow);
    ctrl.modifiers = KeyModifiers::CONTROL;
    app.handle_mouse(ctrl);
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), ecol, erow));
    let selected_a_word = app.editor.selection.is_some_and(|s| s.anchor != s.head);
    assert!(
        !selected_a_word,
        "a plain click after a bound ctrl+click must not select a word, got {:?}",
        app.editor.selection
    );

    // 3. The first click of a bound `ctrl+double_click` must be swallowed
    // instead of falling through to built-in Ctrl+click Go to Definition.
    app.keymap = crate::keymap::Keymap::from_json(
        r#"[{"key": "ctrl+double_click", "command": "save_file", "when": "editor"}]"#,
    );
    app.modified_click.clear();
    app.editor_click.clear();
    app.editor.cursor_row = 0;
    app.editor.cursor_col = 0;
    app.editor.selection = None;
    let mut prefix = mouse(MouseEventKind::Down(MouseButton::Left), ecol, erow);
    prefix.modifiers = KeyModifiers::CONTROL;
    app.handle_mouse(prefix);
    assert_eq!(
        (app.editor.cursor_row, app.editor.cursor_col),
        (0, 0),
        "the first click of a bound ctrl+double_click must not reach built-in Go to Definition"
    );
}

#[test]
fn a_modified_click_binding_does_not_arm_the_plain_double_click_in_the_terminal() {
    // With only `ctrl+double_click` bound, the pair's first click hits the
    // swallow branch (`is_double_click_prefix`); it must not arm the terminal's
    // plain double-click tracker, so the next ordinary click anchors one cell
    // rather than selecting the whole word.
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
    // Prefix with an earlier line so #397 row displacement is always exercised.
    app.terminals[0].feed_bytes_for_test(b"a prompt got here first\r\nhello_world_token\r\n");
    term.draw(|f| app.render(f)).unwrap();
    let (col, row) = cell_carrying(&app.terminals[0], "hello_world_token")
        .expect("the pane must show THIS test's token, or there is no word to mis-select");

    let mut ctrl = mouse(MouseEventKind::Down(MouseButton::Left), col, row);
    ctrl.modifiers = KeyModifiers::CONTROL;
    app.handle_mouse(ctrl);
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), col, row));

    let selected = app.terminal().selection_text();
    assert!(
        !selected.contains("hello_world_token"),
        "a plain click after a bound ctrl+click must not select a WORD in the \
         terminal — expected one anchored cell, got {selected:?}"
    );
    assert!(
        selected.chars().count() <= 1,
        "a plain click anchors at most one cell; got {selected:?}"
    );
}

/// Over a mouse-tracking terminal child (`?1000h` + `?1006h`), a bound
/// `ctrl+click` on an inner grid cell defers to the child and forwards the SGR
/// report, whereas clicking the pane border (`cell_at.is_none()`) still fires
/// the binding because the child can never receive border clicks.
#[test]
fn bound_click_defers_to_tracking_terminal_grid_but_fires_on_border() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.keymap = crate::keymap::Keymap::from_json(
        r#"[{"key": "ctrl+click", "command": "toggle_word_wrap", "when": "terminal"}]"#,
    );
    let backend = ratatui::backend::TestBackend::new(120, 40);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    term.draw(|f| app.render(f)).unwrap();

    let area = app.terminals[0].last_area;
    assert!(
        area.width > 4 && area.height > 2,
        "terminal must be laid out"
    );
    app.terminals[0].feed_bytes_for_test(b"\x1b[?1000h\x1b[?1006h");
    assert!(
        app.terminals[0].mouse_reporting(),
        "precondition: child must be tracking"
    );

    // 1. Inner grid cell: binding declines and the press reaches the child.
    let (gcol, grow) = (area.x + 2, area.y + 1);
    let (lr, lc) = app.terminals[0]
        .cell_at(gcol, grow)
        .expect("click must land on a real grid cell");
    let before = app.editor.wrap_enabled();
    let mut grid_click = mouse(MouseEventKind::Down(MouseButton::Left), gcol, grow);
    grid_click.modifiers = KeyModifiers::CONTROL;
    app.handle_mouse(grid_click);
    assert_eq!(
        app.editor.wrap_enabled(),
        before,
        "a bound ctrl+click over a tracking child must NOT run"
    );
    let expected = format!("\x1b[<16;{};{}M", lc + 1, lr + 1);
    assert_eq!(
        String::from_utf8_lossy(&app.terminals[0].written_bytes_for_test()),
        expected,
        "the press reaches the child as an SGR report carrying the Ctrl bit"
    );

    // 2. Border cell: inside `last_area` but outside `last_inner`, so the
    // binding fires instead of being lost by both parties.
    app.focus_pane(Pane::Terminal);
    let (bcol, brow) = (area.x + 2, area.y);
    assert!(
        app.terminals[0].cell_at(bcol, brow).is_none(),
        "precondition: border cell must be outside inner grid"
    );
    assert_eq!(
        app.terminal_at_pos(bcol, brow),
        Some(0),
        "precondition: border cell must be inside terminal last_area"
    );
    let mut border_click = mouse(MouseEventKind::Down(MouseButton::Left), bcol, brow);
    border_click.modifiers = KeyModifiers::CONTROL;
    app.handle_mouse(border_click);
    assert_ne!(
        app.editor.wrap_enabled(),
        before,
        "a binding on the terminal border must fire"
    );
}

#[test]
fn every_mouse_binding_the_docs_show_actually_loads() {
    // Round 7 found `paste` and `page_up` in this example, neither of which is
    // a real command id: `Keymap::from_json` skipped both rows with a warning,
    // so a user copying the documented snippet got a keymap that silently did
    // less than it said. A doc example that does not load is worse than none,
    // and the only way that stays true is to load the real file here rather
    // than a copy that can drift from it.
    let doc = include_str!("../../../docs/KEYBINDINGS.md");
    let block = doc
        .split("## Mouse bindings in `keybindings.json`")
        .nth(1)
        .expect("the mouse bindings section is still in KEYBINDINGS.md")
        .split("```jsonc")
        .nth(1)
        .and_then(|rest| rest.split("```").next())
        .expect("the section still carries a jsonc example block");
    assert!(
        block.contains("\"command\""),
        "the extracted block must be the binding example, not an empty match"
    );

    let (_km, warnings) = crate::keymap::Keymap::resolve(block);
    assert!(
        warnings.is_empty(),
        "the documented example must load cleanly, but got: {warnings:?}"
    );
}

/// Clicking an inactive split terminal pane with a bound gesture resolves the
/// command against the clicked pane (not the previously active one), activates
/// that pane, and moves keyboard focus from the editor to `Pane::Terminal`.
#[test]
fn bound_gesture_focuses_and_activates_the_clicked_terminal_pane() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.focus_pane(Pane::Terminal);
    app.keymap = crate::keymap::Keymap::from_json(
        r#"[{"key": "ctrl+click", "command": "mouse_open_link_at_click", "when": "terminal"}]"#,
    );
    app.split_terminal().unwrap();
    let backend = ratatui::backend::TestBackend::new(120, 40);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    assert_eq!(app.terminals.len(), 2, "two panes are visible");

    // Non-web OSC 8 links in pane 0 only (with a decoy link ahead of the target
    // to pin exact-URI search), while pane 1 is active and the editor has focus.
    app.terminals[0].feed_bytes_for_test(b"a prompt got here first\r\n");
    app.terminals[0]
        .feed_bytes_for_test(b"\x1b]8;;mailto:decoy@example.com\x1b\\decoy\x1b]8;;\x1b\\\r\n");
    app.terminals[0]
        .feed_bytes_for_test(b"\x1b]8;;mailto:zero@example.com\x1b\\zero-link\x1b]8;;\x1b\\\r\n");
    app.active_terminal = 1;
    app.focus_pane(Pane::Editor);
    term.draw(|f| app.render(f)).unwrap();

    let (col, row) = cell_with_link(&app.terminals[0], "mailto:zero@example.com")
        .expect("pane 0 must carry the OSC 8 link");
    let mut ev = mouse(MouseEventKind::Down(MouseButton::Left), col, row);
    ev.modifiers = KeyModifiers::CONTROL;
    app.handle_mouse(ev);

    assert_eq!(
        app.status, "Refused to open non-web link: mailto:zero@example.com",
        "the bound command must resolve against the clicked pane, not the active one"
    );
    assert_eq!(
        app.active_terminal, 0,
        "clicking a pane through a binding makes it active"
    );
    assert!(
        matches!(app.focus, Pane::Terminal),
        "clicking a pane with a bound gesture must focus it"
    );
}

/// Unreachable mouse gestures (`cmd+click`, `triple_click`) are refused with
/// clear warnings instead of creating dead bindings, and
/// `keybindings_reload_status` surfaces warning counts only when non-empty.
#[test]
fn refused_mouse_gestures_warn_without_binding_and_report_reload_status() {
    let (km, warnings) = crate::keymap::Keymap::resolve(
        r#"[{"key": "cmd+click", "command": "save_file"},
            {"key": "triple_click", "command": "save_file"}]"#,
    );
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    assert!(
        !km.has_mouse_bindings(),
        "neither is bound, so the per-event dispatch stays off"
    );
    assert!(
        warnings.iter().any(|w| w.contains("second click")),
        "triple_click says the real reason, not 'not a gesture': {warnings:?}"
    );

    let (_refused, one_warn) = crate::keymap::Keymap::resolve(
        r#"[{"key": "cmd+click", "command": "save_file", "when": "editor"}]"#,
    );
    assert_eq!(one_warn.len(), 1, "the Cmd row is refused with a reason");
    let status = super::keybindings_reload_status(&one_warn);
    assert!(
        status.contains("1 warning") && status.contains("OUTPUT"),
        "the count must reach the status bar and point at the channel, got {status:?}"
    );
    assert!(
        !super::keybindings_reload_status(&[]).contains("warning"),
        "a clean reload says nothing about warnings"
    );
}

/// Both `MouseGoToDefinitionAtClick` (keeping #254 link precedence over LSP
/// definition) and `MouseOpenLinkAtClick` follow server-resolved editor
/// document links when invoked on an editor cell.
#[test]
fn bound_editor_click_commands_follow_document_links() {
    use crate::lsp::manager::DocumentLinkItem;
    use crate::widgets::command_palette::Command;

    let tmp = tempfile::tempdir().unwrap();
    let a_rs = tmp.path().join("a.rs");
    let b_rs = tmp.path().join("b.rs");
    std::fs::write(&a_rs, "// link here\n").unwrap();
    std::fs::write(&b_rs, "fn target() {}\n").unwrap();
    let target = lsp_types::Url::from_file_path(&b_rs).unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let backend = ratatui::backend::TestBackend::new(120, 40);
    let mut term = ratatui::Terminal::new(backend).unwrap();

    for cmd in [
        Command::MouseGoToDefinitionAtClick,
        Command::MouseOpenLinkAtClick,
    ] {
        app.editor.open_pinned(&a_rs).unwrap();
        app.focus_pane(Pane::Editor);
        term.draw(|f| app.render(f)).unwrap();

        app.editor.apply_document_links(
            a_rs.clone(),
            vec![DocumentLinkItem {
                line: 0,
                character: 3,
                end_line: 0,
                end_character: 12,
                target: target.to_string(),
            }],
        );
        let area = app.editor.last_inner;
        assert!(area.width > 6 && area.height > 1, "editor must be laid out");
        let text_x = area.x + app.editor.last_gutter_width + 1;
        let (col, row) = (text_x + 5, area.y);
        let (bl, bc) = app
            .editor
            .buffer_pos_at(col, row)
            .expect("click must resolve to a buffer position");
        assert_eq!(
            app.editor.document_link_at(bl, bc),
            Some(target.as_str()),
            "clicked cell must sit inside the document link range"
        );

        app.last_mouse_pos = Some((col, row));
        app.run_command(cmd);
        assert_eq!(
            app.editor.path.as_deref().and_then(|p| p.file_name()),
            Some(std::ffi::OsStr::new("b.rs")),
            "{cmd:?} must follow the editor document link (status: {:?})",
            app.status
        );
    }
}

// ---- Menu accelerator shortcuts --------------------------------------------

/// Menu actions across Explorer, editor tabs, editor symbols, and terminal
/// menus advertise their expected accelerators, while one-way
/// `ToggleCollapseTerminal` advertises none beside its alternating label.
#[test]
fn menu_actions_advertise_expected_shortcuts() {
    let p = std::path::PathBuf::from("/x");
    for (action, expected) in [
        (MenuAction::Create(CreateKind::File), Some("⌘F")),
        (MenuAction::Create(CreateKind::Folder), Some("⌘⇧N")),
        (MenuAction::Cut(vec![p.clone()]), Some("⌘X")),
        (MenuAction::Copy(vec![p.clone()]), Some("⌘C")),
        (MenuAction::Paste(p.clone()), Some("⌘V")),
        (MenuAction::Rename(p.clone()), Some("⌘R")),
        (MenuAction::MakeRoot(p.clone()), Some("⌘/")),
        (
            MenuAction::Delete {
                paths: vec![p.clone()],
            },
            Some("⌫"),
        ),
        (MenuAction::OpenThemePicker, Some("⌘K ⌘T")),
        (MenuAction::CloseTabsToRight(0), Some("⌘K →")),
        (MenuAction::SelectForCompare(p.clone()), Some("⌘K S")),
        (
            MenuAction::CompareWithSelected {
                anchor: p.clone(),
                other: p.clone(),
            },
            Some("⌘K C"),
        ),
        (
            MenuAction::EditBreakpointConditionAt { line: 0 },
            Some("⇧F9"),
        ),
        (MenuAction::CloseSavedTabs, Some("⌘K U")),
        (MenuAction::CopyTabPath(p.clone()), Some("⌥⌘C")),
        (MenuAction::RevealInExplorer(p), Some("⌘K E")),
        (MenuAction::GoToDefinitionAt { row: 0, col: 0 }, Some("F12")),
        (
            MenuAction::GoToReferencesAt { row: 0, col: 0 },
            Some("⇧F12"),
        ),
        (
            MenuAction::GoToDeclarationAt { row: 0, col: 0 },
            Some("⌃⇧F12"),
        ),
        (
            MenuAction::GoToTypeDefinitionAt { row: 0, col: 0 },
            Some("⌃F12"),
        ),
        (
            MenuAction::GoToImplementationAt { row: 0, col: 0 },
            Some("⌘F12"),
        ),
        (MenuAction::RenameSymbolAt { row: 0, col: 0 }, Some("F2")),
        (
            MenuAction::ChangeAllOccurrencesAt { row: 0, col: 0 },
            Some("⌘F2"),
        ),
        (MenuAction::ToggleCollapseTerminal(0), None),
        (MenuAction::ToggleMaximizeTerminal(0), Some("⌘K M")),
    ] {
        assert_eq!(shortcut_for(&action), expected, "{action:?}");
    }
}

/// #885: off macOS no menu row with a shortcut names a Mac key, macOS keeps
/// its glyphs, and Linux spells each chord as the form Linux actually accepts
/// (`Ctrl` for `Cmd`, `Super` where `Ctrl` is taken, and `Ctrl+Shift` in the
/// terminal).
#[test]
fn off_macos_menu_shortcuts_use_linux_chords_without_mac_glyphs() {
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("a.rs");
    std::fs::write(&f, "fn main() {}\n").unwrap();
    let app = App::new(tmp.path().to_path_buf()).unwrap();
    let all = menu_row_actions(&app, &f);
    let mut hinted = 0;
    for action in &all {
        let Some(glyphs) = shortcut_for(action) else {
            continue;
        };
        hinted += 1;
        let linux = platform_shortcut_for(action, false).unwrap();
        for mac in ["Cmd", "Opt", "⌘", "⌥", "⇧", "⌃", "⌫"] {
            assert!(!linux.contains(mac), "{action:?} reads {linux:?}");
        }
        assert_eq!(platform_shortcut_for(action, true).as_deref(), Some(glyphs));
    }
    assert!(hinted >= 30, "only {hinted} rows carry a shortcut");

    let p = std::path::PathBuf::from("/x");
    for (action, linux) in [
        (MenuAction::ToggleSideBar, "Ctrl+B"),
        (MenuAction::ToggleSecondarySideBar, "Ctrl+Alt+B"),
        (MenuAction::ToggleMinimap, "Ctrl+Alt+M"),
        (MenuAction::ToggleZenMode, "Ctrl+K Z"),
        (MenuAction::Create(CreateKind::Folder), "Ctrl+Shift+N"),
        (MenuAction::Cut(vec![p.clone()]), "Ctrl+X"),
        (
            MenuAction::CopyTabRelativePath(p.clone()),
            "Ctrl+Alt+Shift+C",
        ),
        (MenuAction::OpenToSide(p.clone()), "Ctrl+Enter"),
        (MenuAction::FindInFolder(p.clone()), "Alt+Shift+F"),
        (MenuAction::KeepTabOpen(0), "Ctrl+K Shift+P"),
        (MenuAction::Delete { paths: vec![p] }, "Delete"),
        (MenuAction::SplitEditor, "Super+\\"),
        (MenuAction::SplitEditorUp, "Ctrl+K \\"),
        (MenuAction::FocusGroupLeft, "Super+Alt+\u{2190}"),
        (MenuAction::EditorCopy, "Ctrl+C"),
        (MenuAction::TerminalCopySelection, "Ctrl+Shift+C"),
        (MenuAction::TerminalPaste, "Ctrl+Shift+V"),
        (MenuAction::SplitTerminal, "Ctrl+Shift+T"),
        (MenuAction::KillTerminal(0), "Ctrl+Shift+W"),
        (MenuAction::CloseTab(0), "Ctrl+W"),
    ] {
        assert_eq!(
            platform_shortcut_for(&action, false).as_deref(),
            Some(linux),
            "{action:?}"
        );
    }
}

// ---- Key predicate tables & dispatch ---------------------------------------

/// F12-family LSP navigation predicates (`Definition`, `Peek`, `References`,
/// `Declaration`, `Type Definition`, `Implementations`) partition their
/// modifier combinations cleanly, and Rename Symbol matches bare F2 only.
#[test]
fn f12_and_f2_lsp_symbol_key_predicates_are_mutually_disjoint() {
    type Pred = fn(KeyEvent) -> bool;
    let family: [(&str, Pred, KeyModifiers); 6] = [
        ("definition", is_go_to_definition_key, KeyModifiers::NONE),
        ("peek", is_peek_definition_key, KeyModifiers::ALT),
        ("references", is_go_to_references_key, KeyModifiers::SHIFT),
        (
            "declaration",
            is_go_to_declaration_key,
            KeyModifiers::SHIFT | KeyModifiers::CONTROL,
        ),
        (
            "type_definition",
            is_go_to_type_definition_key,
            KeyModifiers::CONTROL,
        ),
        (
            "implementation",
            is_go_to_implementation_key,
            KeyModifiers::SUPER,
        ),
    ];

    for (owner, _, mods) in family {
        let ev = key(KeyCode::F(12), mods);
        for (name, pred, _) in family {
            assert_eq!(
                pred(ev),
                name == owner,
                "F12+{mods:?}: expected only {owner}, mismatch on {name}"
            );
        }
    }

    // Extra modifier/wrong-key rejections in the F12 and F2 families.
    assert!(
        !is_go_to_references_key(key(
            KeyCode::F(12),
            KeyModifiers::SHIFT | KeyModifiers::SUPER
        )),
        "Cmd+Shift+F12 is not References"
    );
    assert!(
        !is_peek_definition_key(key(KeyCode::F(12), KeyModifiers::ALT | KeyModifiers::SHIFT)),
        "peek requires ALT alone in the F12 family"
    );
    for (name, pred, mods) in family {
        for wrong in [KeyCode::F(11), KeyCode::F(2)] {
            assert!(!pred(key(wrong, mods)), "{name} must reject {wrong:?}");
        }
    }

    assert!(is_rename_symbol_key(key(KeyCode::F(2), KeyModifiers::NONE)));
    for (code, mods) in [
        (KeyCode::F(2), KeyModifiers::SUPER),
        (KeyCode::F(2), KeyModifiers::CONTROL),
        (KeyCode::F(3), KeyModifiers::NONE),
    ] {
        assert!(
            !is_rename_symbol_key(key(code, mods)),
            "rename symbol must reject {mods:?}+{code:?}"
        );
    }
}

/// Explorer, navigation, and command-modifier key predicates (`Delete`,
/// `Reveal in Finder` vs `Rename`, `Copy Path` vs `Copy Relative Path`,
/// `Zoxide Jump` #1294, `Split Editor`, `Focus Group`, and `cmd_active`).
#[test]
fn explorer_and_navigation_key_predicates() {
    type Pred = fn(KeyEvent) -> bool;
    const NONE: KeyModifiers = KeyModifiers::NONE;
    const SUPER: KeyModifiers = KeyModifiers::SUPER;
    const CTRL: KeyModifiers = KeyModifiers::CONTROL;
    const ALT: KeyModifiers = KeyModifiers::ALT;
    const SHIFT: KeyModifiers = KeyModifiers::SHIFT;
    let ch = |c, m| key(KeyCode::Char(c), m);

    let cases: &[(&str, Pred, KeyEvent, bool)] = &[
        (
            "delete node",
            is_delete_node_key,
            key(KeyCode::Delete, NONE),
            true,
        ),
        (
            "reveal Cmd+Opt+R",
            is_reveal_in_finder_key,
            ch('r', SUPER | ALT),
            true,
        ),
        (
            "reveal Ctrl+Opt+R",
            is_reveal_in_finder_key,
            ch('r', CTRL | ALT),
            true,
        ),
        (
            "plain Cmd+R is not reveal",
            is_reveal_in_finder_key,
            ch('r', SUPER),
            false,
        ),
        (
            "Cmd+Opt+R is not rename",
            is_tree_rename_key,
            ch('r', SUPER | ALT),
            false,
        ),
        (
            "copy path Cmd+Opt+C",
            is_copy_path_key,
            ch('c', SUPER | ALT),
            true,
        ),
        (
            "copy path Ctrl+Opt+C",
            is_copy_path_key,
            ch('c', CTRL | ALT),
            true,
        ),
        (
            "plain Cmd+C is not copy path",
            is_copy_path_key,
            ch('c', SUPER),
            false,
        ),
        (
            "Cmd+Opt+Shift+C is not copy path",
            is_copy_path_key,
            ch('c', SUPER | ALT | SHIFT),
            false,
        ),
        (
            "Cmd+Opt+Shift+C is copy relative path",
            is_copy_relative_path_key,
            ch('c', SUPER | ALT | SHIFT),
            true,
        ),
        (
            "Cmd+Opt+C is not copy relative path",
            is_copy_relative_path_key,
            ch('c', SUPER | ALT),
            false,
        ),
        (
            "zoxide Cmd+z",
            is_tree_zoxide_jump_key,
            ch('z', SUPER),
            true,
        ),
        (
            "zoxide Cmd+Z case-insensitive",
            is_tree_zoxide_jump_key,
            ch('Z', SUPER),
            true,
        ),
        (
            "zoxide Ctrl+z",
            is_tree_zoxide_jump_key,
            ch('z', CTRL),
            true,
        ),
        (
            "zoxide rejects Cmd+Shift+z redo",
            is_tree_zoxide_jump_key,
            ch('z', SUPER | SHIFT),
            false,
        ),
        (
            "zoxide rejects Ctrl+Shift+z redo",
            is_tree_zoxide_jump_key,
            ch('z', CTRL | SHIFT),
            false,
        ),
        (
            "zoxide rejects Alt+z",
            is_tree_zoxide_jump_key,
            ch('z', ALT),
            false,
        ),
        (
            "zoxide rejects Ctrl+Alt+z",
            is_tree_zoxide_jump_key,
            ch('z', CTRL | ALT),
            false,
        ),
        (
            "zoxide rejects bare z",
            is_tree_zoxide_jump_key,
            ch('z', NONE),
            false,
        ),
        (
            "zoxide rejects Cmd+j",
            is_tree_zoxide_jump_key,
            ch('j', SUPER),
            false,
        ),
        (
            "editor split Cmd+\\",
            is_editor_split_key,
            ch('\\', SUPER),
            true,
        ),
        (
            "editor split rejects bare \\",
            is_editor_split_key,
            ch('\\', NONE),
            false,
        ),
        (
            "editor split rejects Cmd+Shift+\\",
            is_editor_split_key,
            ch('\\', SUPER | SHIFT),
            false,
        ),
        (
            "focus group left Cmd+Opt+Left",
            is_focus_group_left_key,
            key(KeyCode::Left, SUPER | ALT),
            true,
        ),
        (
            "focus group right Cmd+Opt+Right",
            is_focus_group_right_key,
            key(KeyCode::Right, SUPER | ALT),
            true,
        ),
        (
            "plain Opt+Left is word motion",
            is_focus_group_left_key,
            key(KeyCode::Left, ALT),
            false,
        ),
        (
            "plain Opt+Right is word motion",
            is_focus_group_right_key,
            key(KeyCode::Right, ALT),
            false,
        ),
        (
            "delete line excludes Opt",
            is_delete_line_key,
            ch('k', SUPER | ALT | SHIFT),
            false,
        ),
        (
            "quick fix excludes Opt",
            is_quick_fix_key,
            ch('.', SUPER | ALT),
            false,
        ),
    ];
    for &(label, pred, ev, expected) in cases {
        assert_eq!(pred(ev), expected, "{label}");
    }

    for mods in [NONE, ALT, SHIFT] {
        assert!(!cmd_active(mods, true), "cmd_active must reject {mods:?}");
    }
}

/// Editor command, Emmet, and bookmark key predicates match their exact
/// modifier chords and remain disjoint from adjacent shortcuts.
#[test]
fn editor_command_and_bookmark_key_predicates() {
    type Pred = fn(KeyEvent) -> bool;
    const NONE: KeyModifiers = KeyModifiers::NONE;
    const SUPER: KeyModifiers = KeyModifiers::SUPER;
    const CTRL: KeyModifiers = KeyModifiers::CONTROL;
    const ALT: KeyModifiers = KeyModifiers::ALT;
    const SHIFT: KeyModifiers = KeyModifiers::SHIFT;
    let ch = |c, m| key(KeyCode::Char(c), m);

    let cases: &[(&str, Pred, KeyEvent, bool)] = &[
        // Format Document
        (
            "format Cmd+Opt+Shift+F",
            is_format_document_key,
            ch('F', SUPER | ALT | SHIFT),
            true,
        ),
        (
            "format Ctrl+Opt+Shift+f",
            is_format_document_key,
            ch('f', CTRL | ALT | SHIFT),
            true,
        ),
        (
            "format rejects Cmd+Shift+F",
            is_format_document_key,
            ch('F', SUPER | SHIFT),
            false,
        ),
        (
            "format rejects wrong letter",
            is_format_document_key,
            ch('g', SUPER | ALT | SHIFT),
            false,
        ),
        // Command Palette & Go to Symbol
        (
            "palette Cmd+Shift+P",
            is_command_palette_key,
            ch('p', SUPER | SHIFT),
            true,
        ),
        (
            "palette Ctrl+Shift+P",
            is_command_palette_key,
            ch('p', CTRL | SHIFT),
            true,
        ),
        (
            "palette rejects Cmd+P",
            is_command_palette_key,
            ch('p', SUPER),
            false,
        ),
        (
            "palette rejects Cmd+Shift+Alt+P",
            is_command_palette_key,
            ch('p', SUPER | SHIFT | ALT),
            false,
        ),
        (
            "symbol Cmd+Shift+O",
            is_go_to_symbol_key,
            ch('o', SUPER | SHIFT),
            true,
        ),
        (
            "symbol Ctrl+Shift+O",
            is_go_to_symbol_key,
            ch('o', CTRL | SHIFT),
            true,
        ),
        (
            "symbol rejects Cmd+O",
            is_go_to_symbol_key,
            ch('o', SUPER),
            false,
        ),
        // Line / Block Comment
        (
            "line comment Cmd+/",
            is_toggle_line_comment_key,
            ch('/', SUPER),
            true,
        ),
        (
            "line comment Ctrl+/",
            is_toggle_line_comment_key,
            ch('/', CTRL),
            true,
        ),
        (
            "line comment rejects bare /",
            is_toggle_line_comment_key,
            ch('/', NONE),
            false,
        ),
        (
            "line comment rejects Cmd+Shift+/",
            is_toggle_line_comment_key,
            ch('/', SUPER | SHIFT),
            false,
        ),
        (
            "block comment Shift+Alt+a",
            is_toggle_block_comment_key,
            ch('a', SHIFT | ALT),
            true,
        ),
        (
            "block comment Shift+Alt+A",
            is_toggle_block_comment_key,
            ch('A', SHIFT | ALT),
            true,
        ),
        (
            "block comment rejects Alt+a",
            is_toggle_block_comment_key,
            ch('a', ALT),
            false,
        ),
        (
            "block comment rejects Cmd+Shift+Alt+a",
            is_toggle_block_comment_key,
            ch('a', SHIFT | ALT | SUPER),
            false,
        ),
        // Alt-letter editor commands
        ("wrap Alt+z", is_toggle_wrap_key, ch('z', ALT), true),
        (
            "wrap rejects Alt+Shift+z",
            is_toggle_wrap_key,
            ch('z', ALT | SHIFT),
            false,
        ),
        (
            "wrap rejects bare z",
            is_toggle_wrap_key,
            ch('z', NONE),
            false,
        ),
        (
            "run selected Alt+x",
            is_run_selected_text_key,
            ch('x', ALT),
            true,
        ),
        (
            "run selected rejects Alt+Shift+x",
            is_run_selected_text_key,
            ch('x', ALT | SHIFT),
            false,
        ),
        (
            "run selected rejects Ctrl+Alt+x",
            is_run_selected_text_key,
            ch('x', CTRL | ALT),
            false,
        ),
        (
            "run selected rejects bare x",
            is_run_selected_text_key,
            ch('x', NONE),
            false,
        ),
        (
            "switch header/source Alt+o",
            is_switch_header_source_key,
            ch('o', ALT),
            true,
        ),
        (
            "switch header/source rejects Alt+Shift+o",
            is_switch_header_source_key,
            ch('o', ALT | SHIFT),
            false,
        ),
        (
            "switch header/source rejects bare o",
            is_switch_header_source_key,
            ch('o', NONE),
            false,
        ),
        // Bookmarks
        (
            "toggle bookmark Cmd+Opt+Shift+K",
            is_toggle_bookmark_key,
            ch('k', SUPER | ALT | SHIFT),
            true,
        ),
        (
            "toggle bookmark rejects Cmd+Shift+K",
            is_toggle_bookmark_key,
            ch('k', SUPER | SHIFT),
            false,
        ),
        (
            "next bookmark Cmd+Opt+.",
            is_next_bookmark_key,
            ch('.', SUPER | ALT),
            true,
        ),
        (
            "next bookmark rejects Cmd+.",
            is_next_bookmark_key,
            ch('.', SUPER),
            false,
        ),
        (
            "prev bookmark Ctrl+Opt+,",
            is_prev_bookmark_key,
            ch(',', CTRL | ALT),
            true,
        ),
        (
            "prev bookmark rejects Alt+,",
            is_prev_bookmark_key,
            ch(',', ALT),
            false,
        ),
        (
            "clear bookmarks Cmd+Opt+Shift+b",
            is_clear_bookmarks_key,
            ch('b', SUPER | ALT | SHIFT),
            true,
        ),
        (
            "clear bookmarks Ctrl+Opt+Shift+B",
            is_clear_bookmarks_key,
            ch('B', CTRL | ALT | SHIFT),
            true,
        ),
        (
            "clear bookmarks rejects Cmd+Opt+b",
            is_clear_bookmarks_key,
            ch('b', SUPER | ALT),
            false,
        ),
        (
            "clear bookmarks rejects bare b",
            is_clear_bookmarks_key,
            ch('b', NONE),
            false,
        ),
        // Emmet
        (
            "emmet Cmd+Opt+Shift+e",
            is_emmet_expand_key,
            ch('e', SUPER | ALT | SHIFT),
            true,
        ),
        (
            "emmet Ctrl+Opt+Shift+e",
            is_emmet_expand_key,
            ch('e', CTRL | ALT | SHIFT),
            true,
        ),
        (
            "emmet rejects Cmd+Opt+e",
            is_emmet_expand_key,
            ch('e', SUPER | ALT),
            false,
        ),
        (
            "emmet rejects Cmd+Shift+e",
            is_emmet_expand_key,
            ch('e', SUPER | SHIFT),
            false,
        ),
        (
            "emmet rejects bare e",
            is_emmet_expand_key,
            ch('e', NONE),
            false,
        ),
        (
            "emmet rejects wrong letter",
            is_emmet_expand_key,
            ch('w', SUPER | ALT | SHIFT),
            false,
        ),
    ];
    for &(label, pred, ev, expected) in cases {
        assert_eq!(pred(ev), expected, "{label}");
    }
}

/// Pressing the toggle-bookmark chord marks the cursor line and names it in
/// the status bar, and pressing the clear-bookmarks chord wipes all bookmarks
/// in the file with a count.
#[test]
fn bookmark_toggle_and_clear_chords_update_editor_bookmarks() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "notes.rs", "a\nb\nc\nd\n");
    app.editor.cursor_row = 2;
    app.handle_editor_key(key(
        KeyCode::Char('k'),
        KeyModifiers::SUPER | KeyModifiers::ALT | KeyModifiers::SHIFT,
    ));
    assert_eq!(app.editor.bookmarked_lines(), [3]);
    assert!(
        app.status.contains("line 3"),
        "the status must name the line; was {:?}",
        app.status
    );

    app.editor.cursor_row = 0;
    app.editor.toggle_bookmark();
    app.handle_editor_key(key(
        KeyCode::Char('b'),
        KeyModifiers::SUPER | KeyModifiers::ALT | KeyModifiers::SHIFT,
    ));
    assert!(app.editor.bookmarked_lines().is_empty());
    assert_eq!(app.status, "Cleared 2 bookmarks");
}

/// #2647: three Cmd/Ctrl+Shift checks did not rule out Opt, so they took
/// the Opt+Shift chord of another command, ahead of it. Pressed end to end,
/// each Opt+Shift chord now reaches its own command, with Cmd (a Mac) and
/// with Ctrl (elsewhere), and the Shift chords keep theirs.
#[test]
fn opt_shift_chords_reach_their_own_commands_not_the_shift_chords() {
    for (name, cmd) in [
        ("Cmd", KeyModifiers::SUPER),
        ("Ctrl", KeyModifiers::CONTROL),
    ] {
        let opt_shift = cmd | KeyModifiers::ALT | KeyModifiers::SHIFT;
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("main.rs");
        std::fs::write(&file, "fn main() {\n    let x = 1;\n}\n").unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.lsp.manager = None;
        app.editor.open_pinned(&file).unwrap();
        app.focus_pane(Pane::Editor);
        let side = app.sidebar_view;
        let terminals = app.terminals.len();

        // Format Document, not the Search view.
        app.handle_key(key(KeyCode::Char('F'), opt_shift)).unwrap();
        assert_eq!(app.sidebar_view, side, "{name}+Opt+Shift+F opened Search");
        assert!(app.focus == Pane::Editor, "{name}+Opt+Shift+F moved focus");
        assert_eq!(app.status, "No language server for this file");

        // Convert Indentation to Tabs, not a terminal split.
        app.handle_key(key(KeyCode::Char('T'), opt_shift)).unwrap();
        assert_eq!(app.terminals.len(), terminals, "{name}+Opt+Shift+T split");
        assert_eq!(app.editor.lines[1], "\tlet x = 1;");
        assert_eq!(app.status, "Converted indentation to tabs");

        // Debug: Switch Session with none running leaves the caret alone.
        (app.editor.cursor_row, app.editor.cursor_col) = (0, 0);
        app.handle_key(key(KeyCode::Char('G'), opt_shift)).unwrap();
        let caret = (app.editor.cursor_row, app.editor.cursor_col);
        assert_eq!(caret, (0, 0), "{name}+Opt+Shift+G moved the caret");

        // The Shift chords without Opt keep their own commands.
        let shift = cmd | KeyModifiers::SHIFT;
        assert!(is_search_jump_key(key(KeyCode::Char('F'), shift)));
        assert!(is_vim_goto_bottom(key(KeyCode::Char('G'), shift)));
    }
    let ctrl_shift_t = key(
        KeyCode::Char('T'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    );
    assert!(is_terminal_split_key(ctrl_shift_t), "the older split chord");
}

// ---- Cmd+K / Ctrl+K two-key chords -----------------------------------------

/// How `Cmd` (`SUPER`) + `K` reads in croft's shortcut names here.
fn super_k_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "Cmd+K"
    } else {
        "Super+K"
    }
}

/// Cmd+K then the leader's second key.
fn cmd_k_then(app: &mut App, second: KeyEvent) {
    app.handle_key(key(KeyCode::Char('k'), KeyModifiers::SUPER))
        .unwrap();
    assert!(app.cmd_k_leader.is_some(), "Cmd+K arms the chord leader");
    app.handle_key(second).unwrap();
}

/// An armed `Cmd+K` leader shows VS Code's waiting message in the status bar,
/// ignores bare modifier key-down events (kitty protocol), completes chords
/// normally, and exits chord mode on window focus loss restoring the prior
/// status text.
#[test]
fn cmd_k_leader_wait_display_modifier_passthrough_and_focus_loss() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.status = String::from("Saved notes.txt");
    let waiting = format!(
        "({}) was pressed. Waiting for second key of chord...",
        super_k_label()
    );
    let draw = |app: &mut App| {
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(160, 20)).unwrap();
        term.draw(|f| app.render(f)).unwrap();
        screen_text(&term)
    };
    assert!(!draw(&mut app).contains(&waiting), "nothing waits yet");

    app.handle_key(key(KeyCode::Char('k'), KeyModifiers::SUPER))
        .unwrap();
    let screen = draw(&mut app);
    assert!(
        screen.contains(&waiting),
        "the bar says it waits:\n{screen}"
    );
    assert!(!screen.contains("Saved notes.txt"), "the wait has the slot");

    // A bare modifier going down on its way to the second key leaves the leader
    // armed with no miss note.
    app.handle_key(key(
        KeyCode::Modifier(crossterm::event::ModifierKeyCode::LeftShift),
        KeyModifiers::SHIFT,
    ))
    .unwrap();
    assert!(
        app.cmd_k_leader.is_some(),
        "still waiting for the second key after bare modifier"
    );
    assert!(
        !app.status.contains("is not a command"),
        "no note for a modifier"
    );

    app.handle_key(key(KeyCode::Char('b'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.sidebar_view, SidebarView::Testing, "Cmd+K B ran");
    let screen = draw(&mut app);
    assert!(!screen.contains(&waiting), "the wait is over:\n{screen}");

    // Window focus loss ends the wait, restores the underlying status message,
    // and leaves a subsequent key as non-chord input.
    app.sidebar_view = SidebarView::Explorer;
    app.status = String::from("Saved notes.txt");
    app.handle_key(key(KeyCode::Char('k'), KeyModifiers::SUPER))
        .unwrap();
    assert!(draw(&mut app).contains(&waiting));
    assert!(app.on_window_focus_lost(), "the status line changes");
    assert!(app.cmd_k_leader.is_none());
    let screen = draw(&mut app);
    assert!(!screen.contains(&waiting), "the wait is over:\n{screen}");
    assert!(
        screen.contains("Saved notes.txt"),
        "the message is back:\n{screen}"
    );
    app.handle_key(key(KeyCode::Char('b'), KeyModifiers::NONE))
        .unwrap();
    assert_ne!(
        app.sidebar_view,
        SidebarView::Testing,
        "B after focus loss is no chord"
    );
}

/// An armed `Cmd+K` leader waits five seconds (VS Code's window), and an
/// unmatched second key (including `Esc` or `!`) only cancels chord mode
/// without performing its normal action while showing VS Code's note for ten
/// seconds unless replaced by a newer status message.
#[test]
fn cmd_k_leader_timeout_and_unmatched_key_note_expiry() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "notes.txt", "keep this");
    let back = |app: &mut App, secs: u64| {
        let leader = app.cmd_k_leader.as_mut().expect("the leader is armed");
        leader.at = std::time::Instant::now()
            .checked_sub(std::time::Duration::from_secs(secs))
            .unwrap();
    };

    // 4s in: still armed and completes Cmd+K B.
    app.handle_key(key(KeyCode::Char('k'), KeyModifiers::SUPER))
        .unwrap();
    back(&mut app, 4);
    assert!(
        !app.expire_cmd_k(std::time::Instant::now()),
        "still waiting at 4s"
    );
    app.handle_key(key(KeyCode::Char('b'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.sidebar_view, SidebarView::Testing, "4s in, Cmd+K B ran");

    // 6s in: leader and status line have expired; late B does not fire.
    app.sidebar_view = SidebarView::Explorer;
    app.handle_key(key(KeyCode::Char('k'), KeyModifiers::SUPER))
        .unwrap();
    back(&mut app, 6);
    assert!(
        app.expire_cmd_k(std::time::Instant::now()),
        "the wait ended after 5s"
    );
    assert!(app.cmd_k_leader.is_none());
    assert_eq!(app.cmd_k_waiting_line(), None);
    app.handle_key(key(KeyCode::Char('b'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(
        app.sidebar_view,
        SidebarView::Explorer,
        "a late B is no chord"
    );

    // Control: bare Esc clears selection; Cmd+K then Esc only cancels the
    // chord and displays VS Code's miss note for 10 seconds.
    app.focus_pane(Pane::Editor);
    let select = |app: &mut App| {
        app.editor.select_all();
        assert!(app.editor.selection.is_some());
    };
    select(&mut app);
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(app.editor.selection.is_none(), "Esc clears the selection");

    select(&mut app);
    app.handle_key(key(KeyCode::Char('k'), KeyModifiers::SUPER))
        .unwrap();
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(app.cmd_k_leader.is_none(), "the wait is over");
    assert!(
        app.editor.selection.is_some(),
        "Esc only cancelled the chord"
    );
    let note = format!(
        "The key combination ({}, Esc) is not a command.",
        super_k_label()
    );
    assert_eq!(app.status, note);

    let later = |secs| std::time::Instant::now() + std::time::Duration::from_secs(secs);
    assert!(!app.expire_cmd_k(later(9)), "the note shows ten seconds");
    assert_eq!(app.status, note);
    assert!(app.expire_cmd_k(later(11)));
    assert_eq!(app.status, "", "then it goes");

    // Unmatched `!` reports the exact combination, and a newer status outlives
    // the 10-second expiry.
    app.handle_key(key(KeyCode::Char('k'), KeyModifiers::SUPER))
        .unwrap();
    app.handle_key(key(KeyCode::Char('!'), KeyModifiers::NONE))
        .unwrap();
    assert!(app.cmd_k_leader.is_none());
    assert_eq!(
        app.status,
        format!(
            "The key combination ({}, !) is not a command.",
            super_k_label()
        )
    );
    app.status = String::from("Saved notes.txt");
    assert!(app.expire_cmd_k(later(11)));
    assert_eq!(app.status, "Saved notes.txt");
}

/// A character after a stray `Cmd+K` where typing is secret (the shell, a
/// masked prompt) may be the first one of a password: the "is not a
/// command" note does not name it, though it still ends the wait.
#[test]
fn a_secret_character_after_a_stray_cmd_k_is_not_named_in_the_note() {
    use crate::widgets::input_prompt::{InputPrompt, InputPurpose};
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let hidden = format!(
        "The key combination ({}, \u{2022}) is not a command.",
        super_k_label()
    );

    app.focus = Pane::Terminal;
    app.handle_key(key(KeyCode::Char('k'), KeyModifiers::SUPER))
        .unwrap();
    app.handle_key(key(KeyCode::Char('#'), KeyModifiers::NONE))
        .unwrap();
    assert!(app.cmd_k_leader.is_none(), "the wait is over");
    assert_eq!(app.status, hidden, "the shell's character is not named");

    // A masked prompt that opens while the wait runs gets the same care.
    app.status.clear();
    app.focus = Pane::Editor;
    app.handle_key(key(KeyCode::Char('k'), KeyModifiers::SUPER))
        .unwrap();
    app.input_prompt = Some(InputPrompt::new(InputPurpose::NewWorktreeLane, "Token", "").masked());
    app.handle_key(key(KeyCode::Char('%'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.status, hidden, "nor a masked prompt's");
    assert_eq!(
        app.input_prompt.as_ref().unwrap().value,
        "",
        "and the prompt did not take it"
    );

    // Where typing shows, the key is named, as VS Code names it.
    app.input_prompt = None;
    app.status.clear();
    app.handle_key(key(KeyCode::Char('k'), KeyModifiers::SUPER))
        .unwrap();
    app.handle_key(key(KeyCode::Char('!'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(
        app.status,
        format!(
            "The key combination ({}, !) is not a command.",
            super_k_label()
        )
    );
}

/// The chord's two status lines go through the UI catalog, so a language
/// that translates them shows them translated (#849).
#[test]
fn the_cmd_k_status_lines_are_translated() {
    let catalog = r#"{
        "({}) was pressed. Waiting for second key of chord...": "({}) gedrückt. Warte auf die zweite Taste...",
        "The key combination ({}) is not a command.": "Die Tastenkombination ({}) ist kein Befehl."
    }"#;
    crate::i18n::with_test_catalog(catalog, || {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        let draw = |app: &mut App| {
            let mut term =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(160, 20)).unwrap();
            term.draw(|f| app.render(f)).unwrap();
            screen_text(&term)
        };
        app.handle_key(key(KeyCode::Char('k'), KeyModifiers::SUPER))
            .unwrap();
        let screen = draw(&mut app);
        assert!(
            screen.contains(&format!(
                "({}) gedrückt. Warte auf die zweite Taste...",
                super_k_label()
            )),
            "{screen}"
        );
        app.handle_key(key(KeyCode::Char('!'), KeyModifiers::NONE))
            .unwrap();
        let screen = draw(&mut app);
        assert!(
            screen.contains(&format!(
                "Die Tastenkombination ({}, !) ist kein Befehl.",
                super_k_label()
            )),
            "{screen}"
        );
    });
}

/// The confirm popup disarms a pending Cmd+K chord: its next key answers the
/// popup, it does not finish the chord (Cmd+K I is the broadcast toggle).
#[test]
fn a_multiline_paste_confirm_disarms_a_pending_cmd_k_chord() {
    let (mut app, _tmp) = plain_paste_app();
    app.cmd_k_leader = Some(CmdKLeader {
        key: crate::keymap::Chord::parse("cmd+k").unwrap(),
        at: std::time::Instant::now(),
        label: String::from("Cmd+K"),
    });
    app.handle_paste(TWO_LINES);
    assert!(app.pending_terminal_paste.is_some());
    assert!(app.cmd_k_leader.is_none(), "the chord is disarmed");
    app.handle_key(key(KeyCode::Char('i'), KeyModifiers::NONE))
        .unwrap();
    assert!(!app.pending_broadcast_enable, "no broadcast prompt");
    assert!(!app.broadcast_input);
}

/// #843: on desktop Linux `Ctrl+K` `B` opens Testing, `Ctrl+K` `Ctrl+S` opens
/// Keyboard Shortcuts, an unmatched second key cancels without typing or
/// killing, while a focused shell and vim-mode editor keep `Ctrl+K`, and the
/// palette still kills to the end of the line.
#[cfg(not(target_os = "macos"))]
#[test]
fn ctrl_k_chords_reach_croft_off_macos_but_not_from_the_shell_or_vim() {
    use crate::widgets::command_palette::Command;
    use crate::widgets::list_picker::ListPurpose;
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("notes.txt");
    std::fs::write(&path, "keep this line").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&path).unwrap();
    let ctrl = |c| key(KeyCode::Char(c), KeyModifiers::CONTROL);
    let at_col_5 = |app: &mut App| {
        app.focus_pane(Pane::Editor);
        app.editor.lines = vec![String::from("keep this line")];
        app.editor.cursor_row = 0;
        app.editor.cursor_col = 5;
    };

    at_col_5(&mut app);
    app.handle_key(ctrl('k')).unwrap();
    assert!(app.cmd_k_leader.is_some(), "Ctrl+K arms the leader");
    assert_eq!(
        app.cmd_k_waiting_line().as_deref(),
        Some("(Ctrl+K) was pressed. Waiting for second key of chord...")
    );
    app.handle_key(key(KeyCode::Char('b'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.sidebar_view, SidebarView::Testing, "Ctrl+K B: Testing");
    assert_eq!(
        app.editor.lines,
        ["keep this line"],
        "nothing killed or typed"
    );

    // An unmatched second key after Ctrl+K types nothing and kills nothing.
    at_col_5(&mut app);
    app.handle_key(ctrl('k')).unwrap();
    app.handle_key(key(KeyCode::Char('!'), KeyModifiers::NONE))
        .unwrap();
    assert!(app.cmd_k_leader.is_none());
    assert_eq!(app.editor.lines, ["keep this line"]);
    assert_eq!(
        app.status,
        "The key combination (Ctrl+K, !) is not a command."
    );

    // Ctrl held on the second key counts as Cmd: VS Code's Linux Ctrl+K
    // Ctrl+S opens the Keyboard Shortcuts editor.
    at_col_5(&mut app);
    app.handle_key(ctrl('k')).unwrap();
    app.handle_key(ctrl('s')).unwrap();
    assert!(
        app.list_picker
            .as_ref()
            .is_some_and(|p| p.purpose == ListPurpose::KeyboardShortcuts)
    );
    app.list_picker = None;

    // The palette still kills to the end of the line.
    at_col_5(&mut app);
    app.run_command(Command::KillToEndOfLine);
    assert_eq!(app.editor.lines, ["keep "]);

    // Vim mode keeps Ctrl+K as the editor's kill-line.
    at_col_5(&mut app);
    app.vim.enabled = true;
    app.handle_key(ctrl('k')).unwrap();
    assert!(app.cmd_k_leader.is_none(), "vim mode: Ctrl+K does not lead");
    assert_eq!(app.editor.lines, ["keep "], "vim mode: Ctrl+K kills");
    app.vim.enabled = false;

    // A focused shell gets Ctrl+K for itself.
    app.bottom_panel_tab = BottomPanelTab::Terminal;
    app.focus_pane(Pane::Terminal);
    app.handle_key(ctrl('k')).unwrap();
    assert!(
        app.cmd_k_leader.is_none(),
        "the shell's Ctrl+K is not captured"
    );
}

/// `Cmd+K` split chords: `Cmd+K Cmd+\` splits up, `Cmd+K Shift+Cmd+\` splits
/// in group, and `Cmd+K Opt+<arrow>` splits toward that side (#871).
#[test]
fn cmd_k_split_chords_split_editor_in_expected_directions() {
    // Cmd+K Cmd+\ -> Split Up (vertical, new group above).
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "a.txt", "hi");
    cmd_k_then(&mut app, key(KeyCode::Char('\\'), KeyModifiers::SUPER));
    assert_eq!(
        app.editor_layout.root_split_dir(),
        Some(editor_layout::SplitDir::Vertical),
        "Cmd+K Cmd+\\ splits the editor vertically"
    );
    assert_eq!(
        app.editor_layout.active_dfs_index(),
        0,
        "Cmd+K Cmd+\\ = Split Up (new group above)"
    );

    // Cmd+K Shift+Cmd+\ -> Split in Group.
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "a.txt", "hi");
    cmd_k_then(
        &mut app,
        key(
            KeyCode::Char('\\'),
            KeyModifiers::SUPER | KeyModifiers::SHIFT,
        ),
    );
    assert_eq!(
        app.editor_layout.leaf_count(),
        2,
        "Cmd+K Shift+Cmd+\\ opens a second view beside the file"
    );

    // Cmd+K Opt+arrow splits toward that arrow (#871).
    for (arrow, dir, first) in [
        (KeyCode::Up, editor_layout::SplitDir::Vertical, true),
        (KeyCode::Down, editor_layout::SplitDir::Vertical, false),
        (KeyCode::Left, editor_layout::SplitDir::Horizontal, true),
        (KeyCode::Right, editor_layout::SplitDir::Horizontal, false),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = app_with_open_file(tmp.path(), "a.txt", "hi");
        cmd_k_then(&mut app, key(arrow, KeyModifiers::ALT));
        assert_eq!(app.editor_layout.root_split_dir(), Some(dir), "{arrow:?}");
        assert_eq!(
            app.editor_layout.active_dfs_index(),
            if first { 0 } else { 1 },
            "Cmd+K Opt+{arrow:?}: the new group is on that side"
        );
    }
}

/// Secondary `Cmd+K` chords route to Copy/Move into New Window (`O`/`Shift+O`),
/// incoming/outgoing call hierarchy (`H`/`Shift+H`), and Toggle Minimap Side
/// (`Shift+M`, #871) without colliding with `Cmd+K M` terminal maximize.
#[test]
fn cmd_k_secondary_chords_route_to_hierarchy_window_and_minimap() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    // Unsaved buffer: Cmd+K O / Shift+O route to new-window actions and refuse
    // inertly without spawning a window.
    assert!(app.handle_cmd_k_chord(key(KeyCode::Char('o'), KeyModifiers::NONE)));
    assert!(
        app.status.contains("save the file first"),
        "Cmd+K O routes to Copy into New Window: {}",
        app.status
    );
    app.status.clear();
    assert!(app.handle_cmd_k_chord(key(KeyCode::Char('o'), KeyModifiers::SHIFT)));
    assert!(
        app.status.contains("save the file first"),
        "Cmd+K Shift+O routes to Move into New Window: {}",
        app.status
    );

    // Open file: Cmd+K H / Shift+H arm distinct call hierarchy request ids.
    let f = tmp.path().join("a.py");
    std::fs::write(&f, "def target():\n    pass\n").unwrap();
    app.editor.open_pinned(&f).unwrap();
    assert!(app.handle_cmd_k_chord(key(KeyCode::Char('h'), KeyModifiers::NONE)));
    let first = app
        .call_hierarchy_request_id
        .expect("incoming request armed");
    assert!(app.handle_cmd_k_chord(key(KeyCode::Char('H'), KeyModifiers::SHIFT)));
    let second = app
        .call_hierarchy_request_id
        .expect("outgoing request armed");
    assert!(second > first, "each chord fires a fresh request");

    // Cmd+K Shift+M toggles minimap side without toggling terminal maximize.
    let start = app.minimap.side;
    let shift_m = key(KeyCode::Char('M'), KeyModifiers::SHIFT);
    cmd_k_then(&mut app, shift_m);
    assert!(app.minimap.side != start, "the first press moves it");
    assert!(!app.terminal_maximized, "not Cmd+K M's terminal maximize");
    cmd_k_then(&mut app, shift_m);
    assert!(app.minimap.side == start, "the second press moves it back");
}

/// #369: every way in opens the same symbol tab.
///
/// `Cmd+K Shift+V` takes the symbol at the caret, and an OUTLINE row's right-click
/// menu opens the row's symbol even when the caret sits elsewhere.
#[test]
fn the_chord_and_the_outline_menu_open_a_symbol_tab() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("two.rs");
    std::fs::write(&file, "fn a() {\n    1\n}\nfn b() {\n    2\n}").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&file).unwrap();
    app.editor.cursor_row = 1;
    // Plain Cmd+K V is Live Run's.
    assert!(app.handle_cmd_k_chord(key(KeyCode::Char('v'), KeyModifiers::NONE)));
    assert!(
        app.editor.symbol_view.is_none(),
        "Cmd+K V is not the symbol tab"
    );
    // Shift arrives lowercase with SHIFT under CSI-u.
    let mut csi_u = App::new(tmp.path().to_path_buf()).unwrap();
    csi_u.editor.open_pinned(&file).unwrap();
    csi_u.editor.cursor_row = 1;
    assert!(csi_u.handle_cmd_k_chord(key(KeyCode::Char('v'), KeyModifiers::SHIFT)));
    assert!(csi_u.editor.symbol_view.is_some(), "Shift+v opens it too");
    assert!(app.handle_cmd_k_chord(key(KeyCode::Char('V'), KeyModifiers::SHIFT)));
    let view = app
        .editor
        .symbol_view
        .as_ref()
        .expect("Cmd+K Shift+V opened a symbol tab");
    assert_eq!((view.name.as_str(), view.first, view.last), ("a", 0, 2));

    app.editor.select(0);
    app.dispatch_menu_action(
        MenuAction::OpenSymbolTab {
            path: file.clone(),
            name: "b".into(),
            first: 3,
            last: 5,
        },
        tmp.path().to_path_buf(),
    );
    let view = app
        .editor
        .symbol_view
        .as_ref()
        .expect("the menu opened a symbol tab");
    assert_eq!((view.name.as_str(), view.first, view.last), ("b", 3, 5));
    assert_eq!(app.editor.editors.len(), 3);
}

#[test]
fn editor_chord_cancels_on_unrelated_key() {
    let mut app = editor_app_with_lines(&["alpha"]);
    app.editor.cursor_col = 5;
    app.handle_key(key(KeyCode::Char('d'), KeyModifiers::SUPER))
        .unwrap();
    app.handle_key(key(KeyCode::Char('x'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.lines, ["alphax"]);
}

// ---- Platform & F1 documentation invariants --------------------------------

/// #843: LINUX.md promises that off macOS a `Cmd` chord "works as the same
/// chord with `Ctrl`", except the chords its table lists. This walks every
/// `is_*_key` predicate over every `Cmd` chord it takes and checks the `Ctrl`
/// spelling: taken too, unless the table lists the chord, in which case it
/// must really not be `Ctrl` (the negative half). The table is read from
/// LINUX.md itself, so a new Super-only chord fails here until it gets a
/// `Ctrl` form or a row, and a row fails once its chord gains a `Ctrl` form.
#[cfg(not(target_os = "macos"))]
#[test]
fn every_cmd_chord_is_ctrl_off_macos_unless_linux_md_lists_it() {
    use std::collections::BTreeSet;
    type Pred = fn(KeyEvent) -> bool;
    let predicates = key_predicates();

    // Every predicate the key router defines is walked (the scan F1's own
    // coverage test uses), so a new one cannot slip past unexamined. A
    // predicate is a free function in any app source file, with or without
    // a visibility.
    let app_src = app_source();
    let defined: BTreeSet<&str> = app_src
        .lines()
        .filter_map(|line| {
            let rest = ["fn ", "pub fn ", "pub(crate) fn ", "pub(super) fn "]
                .iter()
                .find_map(|head| line.strip_prefix(head))?;
            let name = &rest[..rest.find('(')?];
            (name.starts_with("is_") && name.ends_with("_key")).then_some(name)
        })
        .collect();
    let walked: BTreeSet<&str> = predicates
        .iter()
        .map(|(n, _)| n.split('@').next().unwrap())
        .collect();
    assert_eq!(defined, walked, "walk every is_*_key predicate");

    // How a LINUX.md row's chord lacks a `Ctrl` form.
    #[derive(Clone, Copy)]
    enum NoCtrl {
        /// The predicate refuses the `Ctrl` spelling.
        Refused,
        /// The predicate would take it, but this one takes it first there.
        TakenBy(&'static str, Pred),
        /// croft takes `Ctrl`, but a legacy terminal sends the bare key.
        LegacySendsBareKey,
    }
    struct Row {
        /// The row's first cell in LINUX.md's table.
        doc: &'static str,
        pred: &'static str,
        /// The chord's key, and its modifiers besides `Cmd` (every
        /// combination the predicate takes when empty).
        code: &'static [KeyCode],
        mods: &'static [KeyModifiers],
        how: NoCtrl,
    }
    let any: &[KeyModifiers] = &[];
    let rows = [
        Row {
            doc: "`Cmd`+`\\` split editor",
            pred: "is_editor_split_key",
            code: &[KeyCode::Char('\\')],
            mods: any,
            how: NoCtrl::Refused,
        },
        Row {
            doc: "`Cmd`+`Shift`+`\\` / `Cmd`+`Opt`+`\\` go to / select to bracket",
            pred: "is_goto_bracket_key",
            code: &[KeyCode::Char('\\')],
            mods: any,
            how: NoCtrl::Refused,
        },
        Row {
            doc: "`Cmd`+`Shift`+`\\` / `Cmd`+`Opt`+`\\` go to / select to bracket",
            pred: "is_select_to_bracket_key",
            code: &[KeyCode::Char('\\')],
            mods: any,
            how: NoCtrl::Refused,
        },
        Row {
            doc: "`Cmd`+`Opt`+`←` / `→` focus the left / right editor group",
            pred: "is_focus_group_left_key",
            code: &[KeyCode::Left],
            mods: any,
            how: NoCtrl::Refused,
        },
        Row {
            doc: "`Cmd`+`Opt`+`←` / `→` focus the left / right editor group",
            pred: "is_focus_group_right_key",
            code: &[KeyCode::Right],
            mods: any,
            how: NoCtrl::Refused,
        },
        Row {
            doc: "`Cmd`+`]` / `Cmd`+`[` next / previous terminal",
            pred: "is_terminal_cycle_key",
            code: &[KeyCode::Char(']'), KeyCode::Char('}')],
            mods: any,
            how: NoCtrl::Refused,
        },
        Row {
            doc: "`Cmd`+`]` / `Cmd`+`[` next / previous terminal",
            pred: "is_terminal_cycle_back_key",
            code: &[KeyCode::Char('['), KeyCode::Char('{')],
            mods: any,
            how: NoCtrl::Refused,
        },
        Row {
            doc: "`Cmd`+`T` split terminal",
            pred: "is_terminal_split_key",
            code: &[KeyCode::Char('t')],
            mods: any,
            how: NoCtrl::Refused,
        },
        Row {
            doc: "`Cmd+K` chords typed in the terminal pane",
            pred: "is_cmd_k_leader_key@shell",
            code: &[KeyCode::Char('k')],
            mods: any,
            how: NoCtrl::Refused,
        },
        Row {
            doc: "`Cmd`+`E` toggle vim mode",
            pred: "is_vim_toggle_key",
            code: &[KeyCode::Char('e')],
            mods: any,
            how: NoCtrl::Refused,
        },
        Row {
            doc: "`Cmd`+`A` select all, in the editor",
            pred: "is_editor_select_all_key",
            code: &[KeyCode::Char('a')],
            mods: &[KeyModifiers::NONE, KeyModifiers::SHIFT],
            how: NoCtrl::TakenBy("is_editor_line_home_key", is_editor_line_home_key),
        },
        Row {
            doc: "`Cmd`+`Shift`+`T` focus the terminal",
            pred: "is_terminal_focus_key",
            code: &[KeyCode::Char('t')],
            mods: any,
            how: NoCtrl::Refused,
        },
        Row {
            doc: "`Cmd`+`C` / `Cmd`+`W` copy the selection / close the active terminal, in the terminal pane",
            pred: "is_terminal_copy_key",
            code: &[KeyCode::Char('c')],
            mods: &[KeyModifiers::NONE, KeyModifiers::ALT],
            how: NoCtrl::Refused,
        },
        Row {
            doc: "`Cmd`+`C` / `Cmd`+`W` copy the selection / close the active terminal, in the terminal pane",
            pred: "is_terminal_close_key",
            code: &[KeyCode::Char('w')],
            mods: &[KeyModifiers::NONE, KeyModifiers::ALT],
            how: NoCtrl::Refused,
        },
        Row {
            doc: "`Cmd`+`F12` go to implementations",
            pred: "is_go_to_implementation_key",
            code: &[KeyCode::F(12)],
            mods: any,
            how: NoCtrl::Refused,
        },
        Row {
            doc: "`Cmd`+`Enter` run the Markdown code block under the caret",
            pred: "is_run_fence_key",
            code: &[KeyCode::Enter],
            mods: any,
            how: NoCtrl::LegacySendsBareKey,
        },
    ];

    // Every key a chord is spelled with, and every modifier set besides Cmd.
    let mut codes: Vec<KeyCode> = ('a'..='z')
        .chain('A'..='Z')
        .chain('0'..='9')
        .chain("`-=[]\\;',./~!@#$%^&*()_+{}|:\"<>?".chars())
        .map(KeyCode::Char)
        .collect();
    codes.extend([
        KeyCode::Enter,
        KeyCode::Tab,
        KeyCode::BackTab,
        KeyCode::Backspace,
        KeyCode::Delete,
        KeyCode::Esc,
        KeyCode::Left,
        KeyCode::Right,
        KeyCode::Up,
        KeyCode::Down,
        KeyCode::Home,
        KeyCode::End,
        KeyCode::PageUp,
        KeyCode::PageDown,
        KeyCode::Insert,
    ]);
    codes.extend((1..=12).map(KeyCode::F));
    let extras = [
        KeyModifiers::NONE,
        KeyModifiers::SHIFT,
        KeyModifiers::ALT,
        KeyModifiers::SHIFT | KeyModifiers::ALT,
    ];
    let same_key = |a: KeyCode, b: KeyCode| match (a, b) {
        (KeyCode::Char(a), KeyCode::Char(b)) => a.eq_ignore_ascii_case(&b),
        _ => a == b,
    };
    let row_for = |pred: &str, code: KeyCode, extra: KeyModifiers| {
        rows.iter().find(|r| {
            r.pred == pred
                && r.code.iter().any(|c| same_key(*c, code))
                && (r.mods.is_empty() || r.mods.contains(&extra))
        })
    };
    let spell = |k: KeyEvent| format!("{:?}+{:?}", k.modifiers, k.code);

    let mut broken = Vec::new();
    let mut listed_seen = BTreeSet::new();
    for (name, pred) in &predicates {
        for &code in &codes {
            for extra in extras {
                let cmd = key(code, KeyModifiers::SUPER | extra);
                if !pred(cmd) {
                    continue;
                }
                let ctrl = key(code, KeyModifiers::CONTROL | extra);
                let Some(row) = row_for(name, code, extra) else {
                    if !pred(ctrl) {
                        broken.push(format!(
                            "{name}: takes {} but not {} (give it a Ctrl form, or a LINUX.md row)",
                            spell(cmd),
                            spell(ctrl)
                        ));
                    }
                    continue;
                };
                listed_seen.insert((row.doc, row.pred));
                // The negative half: a listed chord really has no Ctrl form.
                let holds = match row.how {
                    NoCtrl::Refused => !pred(ctrl),
                    NoCtrl::TakenBy(_, first) => first(ctrl),
                    NoCtrl::LegacySendsBareKey => pred(ctrl) && !pred(key(code, extra)),
                };
                if !holds {
                    broken.push(format!(
                        "{name}: LINUX.md lists {:?} without a Ctrl form, but {} {}",
                        row.doc,
                        spell(ctrl),
                        match row.how {
                            NoCtrl::Refused => String::from("matches"),
                            NoCtrl::TakenBy(owner, _) => format!("is not taken first by {owner}"),
                            NoCtrl::LegacySendsBareKey =>
                                String::from("is refused, or the bare key matches too"),
                        }
                    ));
                }
            }
        }
    }
    assert!(broken.is_empty(), "{broken:#?}");
    for row in &rows {
        assert!(
            listed_seen.contains(&(row.doc, row.pred)),
            "{} does not take the Cmd chord of {:?}",
            row.pred,
            row.doc
        );
    }

    // LINUX.md's table has exactly these rows, and each palette command its
    // right-hand column names exists.
    let doc = include_str!("../../../docs/LINUX.md");
    let table = doc
        .split("| Chord | Why not `Ctrl` | Without `Super` |")
        .nth(1)
        .expect("LINUX.md still has the no-Ctrl table");
    let cells: Vec<Vec<&str>> = table
        .lines()
        .skip(2)
        .take_while(|l| l.starts_with('|'))
        .map(|l| l.trim_matches('|').split(" | ").map(str::trim).collect())
        .collect();
    let documented: BTreeSet<&str> = cells.iter().map(|c| c[0]).collect();
    let expected: BTreeSet<&str> = rows.iter().map(|r| r.doc).collect();
    assert_eq!(documented, expected, "LINUX.md's no-Ctrl table");
    let titles: BTreeSet<&str> = crate::widgets::command_palette::ALL_COMMANDS
        .iter()
        .map(|c| c.title())
        .collect();
    for route in cells.iter().map(|c| c[2]) {
        for quoted in route.split('"').skip(1).step_by(2) {
            assert!(
                titles.contains(quoted),
                "LINUX.md names the palette command {quoted:?}, which does not exist"
            );
        }
    }
}

/// The set of `is_*_key` predicates in the app key router IS the list of
/// shortcuts croft handles. Every one MUST be named in a ShortcutEntry's
/// `handler` so it shows up in F1. This fails the build the moment a
/// predicate is added without an entry (or an entry names a predicate that
/// no longer exists), making "every shortcut appears in F1" a hard invariant
/// rather than a hand-maintained hope.
#[test]
fn every_app_keybinding_predicate_is_documented_in_f1() {
    use std::collections::BTreeSet;
    let app_src = app_source();

    // Every `fn is_*_key` defined in the app key router.
    let mut handled: BTreeSet<&str> = BTreeSet::new();
    for (i, _) in app_src.match_indices("fn is_") {
        let after_fn = &app_src[i + 3..];
        let Some(paren) = after_fn.find('(') else {
            continue;
        };
        let name = &after_fn[..paren];
        if name.ends_with("_key") && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            handled.insert(name);
        }
    }
    assert!(
        !handled.is_empty(),
        "scanned the app's source but found no is_*_key predicates; the scan is broken"
    );

    // Every predicate named by an F1 entry's `handler`.
    let mut documented: BTreeSet<&str> = BTreeSet::new();
    for group in crate::widgets::shortcuts::SHORTCUT_GROUPS {
        for entry in group.entries {
            for token in entry.handler.split_whitespace() {
                documented.insert(token);
            }
        }
    }

    let missing: Vec<&&str> = handled.difference(&documented).collect();
    let stale: Vec<&&str> = documented.difference(&handled).collect();
    assert!(
        missing.is_empty() && stale.is_empty(),
        "F1 shortcuts overlay is out of sync with the app's key handlers.\n  \
         UNDOCUMENTED (add a ShortcutEntry whose `handler` names each): {missing:?}\n  \
         STALE (handler names a predicate that no longer exists): {stale:?}"
    );
}

/// #843: the Keyboard Shortcuts view (`Ctrl`+`K` `Ctrl`+`S`) spells each
/// chord for Linux: `Cmd` is `Ctrl` there, as LINUX.md says, and a chord
/// without a `Ctrl` form reads `Super` rather than a `Ctrl` that does
/// something else (`Ctrl`+`E` is end of line). Hints without `Cmd` are left
/// as written.
#[cfg(not(target_os = "macos"))]
#[test]
fn the_keyboard_shortcuts_view_spells_chords_for_linux() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.open_keyboard_shortcuts();
    let picker = app.list_picker.as_ref().expect("the view opened");
    let shown = |id: &str| {
        let row = picker
            .rows
            .iter()
            .find(|r| r.id == format!("kb:{id}"))
            .unwrap_or_else(|| panic!("no row for {id}"));
        row.label.rsplit("  \u{00b7}  ").next().unwrap().to_string()
    };
    assert_eq!(shown("toggle_line_comment"), "Ctrl+/");
    assert_eq!(shown("join_lines"), "Ctrl+Alt+Shift+J");
    assert_eq!(shown("toggle_vim_mode"), "Super+E");
    assert_eq!(shown("toggle_terminal"), "Ctrl+J");
    assert_eq!(shown("move_line_up"), "Alt+\u{2191}");
    assert_eq!(shown("copy_line_down"), "Shift+Alt+\u{2193}");
}

// ---- User `keybindings.json` overrides & `when` contexts -------------------

/// #1562, #2340: terminal-targeted `keybindings.json` chords (`terminal_clear`,
/// `run_selected_text`) work when the Terminal tab is focused, skip non-terminal
/// tabs such as Output, while non-terminal bindings stay inert in the terminal
/// so the shell keeps its raw keys.
#[test]
fn user_keymap_terminal_routing_respects_command_scope_and_panel_tab() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.keymap = crate::keymap::Keymap::from_json(
        r#"[
          { "key": "ctrl+alt+k", "command": "terminal_clear" },
          { "key": "ctrl+alt+b", "command": "toggle_side_bar" },
          { "key": "ctrl+alt+g", "command": "run_selected_text" }
        ]"#,
    );
    let ctrl_alt = |c| key(KeyCode::Char(c), KeyModifiers::CONTROL | KeyModifiers::ALT);

    // Non-terminal bottom panel tab: terminal_clear must not fire there.
    app.set_bottom_panel_tab(BottomPanelTab::Output);
    app.status.clear();
    app.handle_key(ctrl_alt('k')).unwrap();
    assert_ne!(app.status, "Cleared terminal");

    // Focused Terminal tab: non-terminal bindings go to the shell, while
    // terminal_clear and run_selected_text skip the shell and run.
    app.set_bottom_panel_tab(BottomPanelTab::Terminal);
    await_terminal_probe(&mut app, "bound-1562");
    app.focus_pane(Pane::Terminal);

    let side_bar = app.show_tree;
    app.handle_key(ctrl_alt('b')).unwrap();
    assert_eq!(
        app.show_tree, side_bar,
        "non-terminal chord must be inert while the terminal is focused"
    );

    app.handle_key(ctrl_alt('k')).unwrap();
    assert_eq!(app.status, "Cleared terminal");
    assert!(!app.terminal().visible_text().contains("bound-1562"));

    app.editor.lines = vec![String::from("echo hi")];
    app.focus = Pane::Terminal;
    app.bottom_panel_tab = BottomPanelTab::Terminal;
    app.handle_key(ctrl_alt('g')).unwrap();
    assert!(
        app.status.starts_with("Ran 1 line"),
        "run_selected_text chord must run the selection, not reach the shell; status was {:?}",
        app.status
    );
    assert!(app.show_terminal, "running it reveals the terminal");
}

/// Ctrl+Alt+J, the chord the #1436 key tests press.
fn ctrl_alt_j() -> KeyEvent {
    key(
        KeyCode::Char('j'),
        KeyModifiers::CONTROL | KeyModifiers::ALT,
    )
}

/// #1436: user keymap chords honour `when` contexts (`editor`, `file_tree`,
/// unscoped fallback, and scoped overriding unscoped on a shared key) while
/// overriding built-in handlers.
#[test]
fn user_keymap_when_context_scopes_editor_file_tree_and_unscoped_chords() {
    let (mut app, _tmp) = tree_app_with_keymap(
        r#"[{"key": "ctrl+alt+j", "command": "quick_open"},
            {"key": "ctrl+alt+g", "command": "show_search"}]"#,
    );
    let initial_lines = app.editor.lines.clone();

    // Unscoped chords fire from both Editor and Tree and dispatch commands.
    for (pane, name) in [(Pane::Editor, "editor"), (Pane::Tree, "tree")] {
        app.file_finder = None;
        app.focus_pane(pane);
        app.handle_key(ctrl_alt_j()).unwrap();
        assert!(app.file_finder.is_some(), "unscoped chord in {name}");
    }
    app.file_finder = None;
    assert_ne!(app.sidebar_view, SidebarView::Search);
    app.handle_key(key(
        KeyCode::Char('g'),
        KeyModifiers::CONTROL | KeyModifiers::ALT,
    ))
    .unwrap();
    assert_eq!(
        app.sidebar_view,
        SidebarView::Search,
        "bound chord runs Show Search"
    );

    // `when: "editor"` alone is inert in Tree and runs in Editor.
    app.keymap = crate::keymap::Keymap::from_json(
        r#"[{"key": "ctrl+alt+j", "command": "join_lines", "when": "editor"}]"#,
    );
    app.focus_pane(Pane::Tree);
    app.handle_key(ctrl_alt_j()).unwrap();
    assert_eq!(
        app.editor.lines, initial_lines,
        "editor-only row must not edit the file while Tree has focus"
    );
    app.focus_pane(Pane::Editor);
    app.editor.cursor_row = 0;
    app.handle_key(ctrl_alt_j()).unwrap();
    assert_eq!(
        app.editor.lines[0], "let name = value; fn main() {}",
        "editor-only row runs when Editor has focus"
    );

    // Scoped + unscoped sharing a key: scoped wins in its pane, unscoped
    // answers elsewhere.
    app.editor.lines = initial_lines.clone();
    app.keymap = crate::keymap::Keymap::from_json(
        r#"[{"key": "ctrl+alt+j", "command": "quick_open"},
            {"key": "ctrl+alt+j", "command": "join_lines", "when": "editor"}]"#,
    );
    app.focus_pane(Pane::Tree);
    app.handle_key(ctrl_alt_j()).unwrap();
    assert!(app.file_finder.is_some(), "Tree runs the unscoped row");
    assert_eq!(app.editor.lines, initial_lines, "and not the editor's");

    app.file_finder = None;
    app.focus_pane(Pane::Editor);
    app.editor.cursor_row = 0;
    app.handle_key(ctrl_alt_j()).unwrap();
    assert!(app.file_finder.is_none(), "Editor runs its own row instead");
    assert_eq!(app.editor.lines[0], "let name = value; fn main() {}");

    // `when: "file_tree"` fires only over Explorer, not Search or Editor.
    app.keymap = crate::keymap::Keymap::from_json(
        r#"[{"key": "ctrl+alt+j", "command": "quick_open", "when": "file_tree"}]"#,
    );
    app.focus_pane(Pane::Tree);
    app.sidebar_view = SidebarView::Search;
    app.handle_key(ctrl_alt_j()).unwrap();
    assert!(app.file_finder.is_none(), "Search is not the file tree");

    app.focus_pane(Pane::Tree);
    app.sidebar_view = SidebarView::Explorer;
    app.handle_key(ctrl_alt_j()).unwrap();
    assert!(app.file_finder.is_some(), "Explorer is the file tree");

    app.file_finder = None;
    app.focus_pane(Pane::Editor);
    app.handle_key(ctrl_alt_j()).unwrap();
    assert!(app.file_finder.is_none(), "Editor is not the file tree");
}

/// #916: Copy Line Up/Down have command ids, so a `keybindings.json` chord
/// (what `import-vscode` writes for VS Code's `copyLinesUpAction` /
/// `copyLinesDownAction`) runs them, and Shift+Alt+Up/Down still copy.
#[test]
fn copy_line_up_and_down_run_from_a_user_chord_and_their_default_one() {
    let (mut app, _tmp) = tree_app_with_keymap(
        r#"[{"key": "ctrl+alt+d", "command": "copy_line_down"},
            {"key": "ctrl+alt+u", "command": "copy_line_up"}]"#,
    );
    app.focus_pane(Pane::Editor);
    app.editor.cursor_row = 0;
    app.handle_key(key(
        KeyCode::Char('d'),
        KeyModifiers::CONTROL | KeyModifiers::ALT,
    ))
    .unwrap();
    assert_eq!(
        app.editor.lines[..3],
        ["let name = value;", "let name = value;", "fn main() {}"]
    );
    assert_eq!(app.editor.cursor_row, 1, "the caret follows the copy down");

    app.editor.cursor_row = 2;
    app.handle_key(key(
        KeyCode::Char('u'),
        KeyModifiers::CONTROL | KeyModifiers::ALT,
    ))
    .unwrap();
    assert_eq!(app.editor.lines[2..4], ["fn main() {}", "fn main() {}"]);
    assert_eq!(
        app.editor.cursor_row, 2,
        "the caret stays on the upper copy"
    );

    app.handle_key(key(KeyCode::Down, KeyModifiers::SHIFT | KeyModifiers::ALT))
        .unwrap();
    assert_eq!(
        app.editor
            .lines
            .iter()
            .filter(|l| *l == "fn main() {}")
            .count(),
        3
    );
}

#[test]
fn a_rebound_chord_runs_go_to_definition_and_rename_symbol() {
    // #1212: keybindings.json rows naming the caret-driven LSP actions were
    // rejected as unknown ids, so the only way in was the F-key.
    let (mut app, _tmp) = lsp_nav_app(
        r#"[
            { "key": "ctrl+alt+d", "command": "go_to_definition" },
            { "key": "ctrl+alt+r", "command": "rename_symbol" },
            { "key": "ctrl+alt+u", "command": "go_to_references" },
            { "key": "ctrl+alt+t", "command": "go_to_type_definition" },
            { "key": "ctrl+alt+i", "command": "go_to_implementations" },
            { "key": "ctrl+alt+l", "command": "go_to_declaration" }
        ]"#,
    );
    let chord = |c| key(KeyCode::Char(c), KeyModifiers::CONTROL | KeyModifiers::ALT);

    app.handle_key(chord('d')).unwrap();
    assert!(
        app.definition_request_id.is_some(),
        "the bound chord sends the definition request at the caret"
    );
    app.handle_key(chord('u')).unwrap();
    assert!(app.references_request_id.is_some(), "references");
    app.handle_key(chord('t')).unwrap();
    assert!(app.type_definition_request_id.is_some(), "type definition");
    app.handle_key(chord('i')).unwrap();
    assert!(app.implementation_request_id.is_some(), "implementations");
    app.handle_key(chord('l')).unwrap();
    assert!(app.declaration_request_id.is_some(), "declaration");
    app.handle_key(chord('r')).unwrap();
    assert!(
        app.prepare_rename_request.is_some(),
        "the bound chord starts a rename at the caret"
    );
    assert_eq!(app.status, "Preparing rename…");
}

/// #852 (comment 3): the tab commands bind from keybindings.json like any
/// palette command, which gives Close Others (no chord of its own) and Pin
/// a key on Linux without Super.
#[test]
fn keybindings_json_chords_run_pin_editor_and_close_other_editors() {
    let (mut app, _tmp) = tabs_app_852(&["a.rs", "b.rs", "c.rs"]);
    app.keymap = crate::keymap::Keymap::from_json(
        r#"[
            { "key": "ctrl+alt+p", "command": "pin_editor" },
            { "key": "ctrl+alt+o", "command": "close_other_editors" }
        ]"#,
    );
    app.handle_key(key(
        KeyCode::Char('p'),
        KeyModifiers::CONTROL | KeyModifiers::ALT,
    ))
    .unwrap();
    assert!(app.editor.pinned, "ctrl+alt+p pins the active c.rs");
    assert_eq!(tab_names_852(&app.editor), ["c.rs", "a.rs", "b.rs"]);
    app.editor.select(2);
    app.handle_key(key(
        KeyCode::Char('o'),
        KeyModifiers::CONTROL | KeyModifiers::ALT,
    ))
    .unwrap();
    assert_eq!(
        tab_names_852(&app.editor),
        ["c.rs", "b.rs"],
        "ctrl+alt+o closes the others, the pinned tab surviving as in the tab menu"
    );
}

// ---- F1 Shortcuts Modal & Filter -------------------------------------------

/// Pressing F1 opens the shortcuts modal, arms a one-shot popup image clear,
/// swallows editor keys, scrolls with PageDown/Home, and Esc closes it while
/// arming another image clear and re-dirtying cached overlays.
#[test]
fn f1_shortcuts_modal_lifecycle_scroll_key_capture_and_overlay_clearing() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.focus_pane(Pane::Editor);
    app.editor.lines = vec![String::from("hello")];
    app.editor.cursor_col = 5;

    app.handle_key(key(KeyCode::F(1), KeyModifiers::NONE))
        .unwrap();
    assert!(
        app.shortcuts_modal.is_some(),
        "F1 must open the shortcuts panel"
    );
    assert!(
        app.consume_popup_image_clear(),
        "F1 must arm a one-shot image clear for iTerm2's cached OSC 1337 cells"
    );
    assert!(
        !app.consume_popup_image_clear(),
        "the image clear flag must be one-shot"
    );

    // Typed letters do not leak into the editor buffer while the modal is open.
    app.handle_key(key(KeyCode::Char('x'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.lines, ["hello"]);

    // PageDown and Home scroll the modal.
    let modal = app.shortcuts_modal.as_mut().unwrap();
    modal.last_inner_height = 5;
    modal.last_content_height = 50;
    app.handle_key(key(KeyCode::PageDown, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.shortcuts_modal.as_ref().unwrap().scroll, 10);
    app.handle_key(key(KeyCode::Home, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.shortcuts_modal.as_ref().unwrap().scroll, 0);

    // Esc dismisses the modal, arms an image clear, and re-dirties overlays.
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(
        app.shortcuts_modal.is_none(),
        "Esc must dismiss the shortcuts panel"
    );
    assert!(
        app.consume_popup_image_clear(),
        "Esc must also arm terminal.clear() to wipe modal text cells"
    );
    assert!(app.overlays.activity.dirty());
    assert!(app.overlays.welcome.is_dirty());
    assert!(app.overlays.hero.is_dirty());
}

/// `/` enters filter edit mode in the shortcuts modal: Super chords are
/// ignored, `q` types instead of closing, Backspace and paste edit the query
/// (stripping newlines), Enter leaves edit mode so pastes are ignored, first
/// Esc clears the filter, and second Esc closes the modal.
#[test]
fn shortcuts_view_filter_typing_paste_and_escape_flow() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::new(dir.path().to_path_buf()).unwrap();
    app.open_shortcuts_modal();
    let press_key = |app: &mut App, c: KeyCode| {
        app.handle_key(KeyEvent::new(c, KeyModifiers::NONE))
            .unwrap()
    };

    press_key(&mut app, KeyCode::Char('/'));
    assert!(app.shortcuts_modal.as_ref().unwrap().editing);

    app.handle_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::SUPER))
        .unwrap();
    assert_eq!(
        app.shortcuts_modal.as_ref().unwrap().filter,
        "",
        "Super chords must not type characters into the filter"
    );

    for c in "quit".chars() {
        press_key(&mut app, KeyCode::Char(c));
    }
    assert_eq!(
        app.shortcuts_modal.as_ref().unwrap().filter,
        "quit",
        "q is typed, not a close key"
    );
    press_key(&mut app, KeyCode::Backspace);
    assert_eq!(app.shortcuts_modal.as_ref().unwrap().filter, "qui");

    app.handle_paste("term\n");
    assert_eq!(
        app.shortcuts_modal.as_ref().unwrap().filter,
        "quiterm",
        "pasting while editing appends to the filter without newlines"
    );

    press_key(&mut app, KeyCode::Enter);
    assert!(!app.shortcuts_modal.as_ref().unwrap().editing);
    app.handle_paste("extra");
    assert_eq!(
        app.shortcuts_modal.as_ref().unwrap().filter,
        "quiterm",
        "pasting after leaving filter edit mode is ignored"
    );

    press_key(&mut app, KeyCode::Esc);
    let m = app.shortcuts_modal.as_ref().expect("first Esc only clears");
    assert!(m.filter.is_empty());
    press_key(&mut app, KeyCode::Esc);
    assert!(app.shortcuts_modal.is_none());
}

// ---- Macros ----------------------------------------------------------------

/// Vim macro recording aborts on a non-register key after `q`, persists
/// registers to `macros.json`, shares its store with the palette's
/// `MacroReplayLast`, never records replayed keys back into the register, and
/// discards empty recordings rather than clobbering existing ones.
#[test]
fn macro_vim_recording_replay_palette_interop_and_persistence() {
    let (mut app, tmp) = vim_app("one\ntwo\nthree\n");
    let path = tmp.path().join("macros.json");
    app.macros_path = path.clone();
    app.editor.cursor_row = 0;
    app.editor.cursor_col = 0;

    // A non-register key after `q` aborts the gesture; the following letter is
    // an ordinary motion rather than a register name.
    type_char(&mut app, 'q');
    app.handle_key(key(KeyCode::Down, KeyModifiers::NONE))
        .unwrap();
    assert!(
        app.macro_recording.is_none(),
        "arrow key aborts pending register gesture"
    );
    type_char(&mut app, 'j');
    assert!(
        app.macro_recording.is_none(),
        "and does not retroactively start recording"
    );

    // Record register `a`, verify disk persistence, palette replay, and
    // non-reentrant replay via `@a`.
    app.editor.cursor_row = 0;
    app.editor.cursor_col = 0;
    type_keys(&mut app, "qa");
    type_keys(&mut app, "IX");
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    type_char(&mut app, 'j');
    type_char(&mut app, 'q');

    let good = app.macro_registers.get("a").cloned().unwrap();
    let recorded_len = good.len();
    assert_eq!(
        crate::macros::load(&path).get("a"),
        Some(&good),
        "the register was persisted, not just held in memory"
    );

    app.run_command(crate::widgets::command_palette::Command::MacroReplayLast);
    assert_eq!(
        app.editor.lines[1], "Xtwo",
        "the palette replays what vim recorded"
    );

    type_keys(&mut app, "@a");
    assert_eq!(app.editor.lines[2], "Xthree");
    assert_eq!(
        app.macro_registers.get("a").unwrap().len(),
        recorded_len,
        "replaying must not append to the register it is replaying"
    );

    // Start and immediately stop: empty recording does not clobber `a`.
    type_keys(&mut app, "qa");
    type_char(&mut app, 'q');
    assert_eq!(
        app.macro_registers.get("a"),
        Some(&good),
        "an empty recording must not replace a useful register"
    );
}

/// Macro replay enforces step and paste-character budgets (#1464) without
/// partial execution, blocks opening the count prompt during replay, and
/// prevents replayed keys (`q`) from starting a new recording.
#[test]
fn macro_reentrancy_and_replay_budget_guards() {
    use crate::widgets::command_palette::Command;
    let (mut app, tmp) = vim_app("one\ntwo\n");
    app.macros_path = tmp.path().join("macros.json");
    let before = app.editor.lines[0].clone();

    // Key-count budget refusal leaves the buffer untouched.
    let mut big_keys = crate::macros::Macro::default();
    for _ in 0..10 {
        big_keys.push_key(key(KeyCode::Char('x'), KeyModifiers::NONE));
    }
    app.macro_registers.insert("z".into(), big_keys);
    type_keys(&mut app, "99999@z");
    assert!(
        app.status.contains("refused"),
        "a key replay past the budget is refused visibly, got {:?}",
        app.status
    );
    assert_eq!(app.editor.lines[0], before, "nothing ran");

    // Paste-character budget refusal (#1464) leaves the buffer untouched.
    let mut big_paste = crate::macros::Macro::default();
    big_paste.push_paste(&"x".repeat(10_000));
    app.macro_registers.insert("p".into(), big_paste);
    app.status.clear();
    type_keys(&mut app, "100@p");
    assert!(
        app.status.contains("refused"),
        "a paste replay past the budget is refused visibly, got {:?}",
        app.status
    );
    assert_eq!(app.editor.lines[0], before, "nothing ran");

    // `MacroReplayTimes` cannot open its prompt mid-replay, only when idle.
    let mut one = crate::macros::Macro::default();
    one.push_key(key(KeyCode::Char('x'), KeyModifiers::NONE));
    app.macro_last = Some(one);
    app.macro_replaying = true;
    app.run_command(Command::MacroReplayTimes);
    assert!(
        app.input_prompt.is_none(),
        "the count prompt must not open while a macro is replaying"
    );
    app.macro_replaying = false;
    app.run_command(Command::MacroReplayTimes);
    assert!(
        app.input_prompt.is_some(),
        "but it opens normally when nothing is replaying"
    );
    app.input_prompt = None;

    // A replayed `q` gesture must never leave the editor recording.
    let mut hostile = crate::macros::Macro::default();
    hostile.push_key(key(KeyCode::Char('q'), KeyModifiers::NONE));
    hostile.push_key(key(KeyCode::Char('c'), KeyModifiers::NONE));
    app.macro_registers.insert("b".into(), hostile);
    type_keys(&mut app, "@b");
    assert!(
        app.macro_recording.is_none(),
        "replaying a recording gesture must not leave the editor recording"
    );
}

/// Forward compatibility of `macros.json`: an unknown step kind from a newer
/// croft does not brick loading other registers, survives unrelated register
/// saves with all its fields intact, and reports cleanly when replayed.
#[test]
fn macro_store_preserves_and_handles_unknown_future_step_kinds() {
    let (mut app, tmp) = vim_app("one\n");
    let path = tmp.path().join("macros.json");
    app.macros_path = path.clone();
    std::fs::write(
        &path,
        r#"{"a":{"steps":[{"kind":"Text","text":"hi"}]},
            "b":{"steps":[{"kind":"Mouse","button":"left","x":3}]}}"#,
    )
    .unwrap();

    let loaded = crate::macros::load(&path);
    assert!(
        loaded.contains_key("a"),
        "the readable register survives: {loaded:?}"
    );
    assert_eq!(loaded.get("a").map(|m| m.len()), Some(2));
    assert_eq!(
        loaded.get("b").map(|m| m.key_events().len()),
        Some(0),
        "an unknown step kind replays as nothing"
    );

    let mut mine = crate::macros::Macro::default();
    mine.push_key(key(KeyCode::Char('z'), KeyModifiers::NONE));
    crate::macros::save_register(&path, "c", mine).unwrap();
    let raw = std::fs::read_to_string(&path).unwrap();
    assert!(
        raw.contains("\"button\"") && raw.contains("\"left\"") && raw.contains("\"x\""),
        "every field of the future step survives an unrelated save: {raw}"
    );

    app.macro_registers = loaded;
    type_keys(&mut app, "@b");
    assert!(
        app.status.contains("no steps this version can replay"),
        "an all-unknown macro says so, got {:?}",
        app.status
    );
    assert_eq!(app.editor.lines[0], "one", "and nothing ran");
}

/// Record the issue's macro on line one of `lines`: End, `: `, a terminal
/// paste of `paste`, ` ok`, Down. Then replay it once on the next line.
fn record_and_replay_a_macro_with_a_paste(lines: &[&str], paste: &str) -> App {
    use crate::widgets::command_palette::Command;
    let mut app = editor_app_with_lines(lines);
    app.run_command(Command::MacroStartStopRecording);
    app.handle_key(key(KeyCode::End, KeyModifiers::NONE))
        .unwrap();
    type_keys(&mut app, ": ");
    app.handle_paste(paste);
    type_keys(&mut app, " ok");
    app.handle_key(key(KeyCode::Down, KeyModifiers::NONE))
        .unwrap();
    app.run_command(Command::MacroStartStopRecording);
    app.run_command(Command::MacroReplayLast);
    app
}

/// #1464: terminal pastes made during macro recording are stored as single
/// `Step::Paste` steps between typed runs, replay both single-line and
/// multi-line text verbatim (without re-triggering auto-indent), and replayed
/// or idle pastes are never re-recorded.
#[test]
fn macro_records_and_replays_single_and_multiline_pastes_as_single_steps() {
    use crate::macros::Step;
    use crate::widgets::command_palette::Command;

    // Single-line paste replays at the new caret, and a later idle paste does
    // not append to the recorded macro or start recording.
    let mut app = record_and_replay_a_macro_with_a_paste(&["alpha", "beta", "gamma"], "PASTED");
    assert_eq!(app.editor.lines[0], "alpha: PASTED ok");
    assert_eq!(app.editor.lines[1], "beta: PASTED ok");
    assert_eq!(app.editor.lines[2], "gamma");
    let len = app.macro_last.as_ref().unwrap().steps.len();
    app.handle_paste("Z");
    assert_eq!(app.macro_last.as_ref().unwrap().steps.len(), len);
    assert!(app.macro_recording.is_none());

    // Multi-line paste preserves its indentation verbatim on replay.
    let paste = "{\n  x: 1,\n}";
    let multi = record_and_replay_a_macro_with_a_paste(&["  a", "  b", "  c"], paste);
    let first: Vec<&str> = multi.editor.lines[0..3]
        .iter()
        .map(String::as_str)
        .collect();
    assert_eq!(first, ["  a: {", "  x: 1,", "} ok"]);
    let replayed: Vec<&str> = multi.editor.lines[3..6]
        .iter()
        .map(String::as_str)
        .collect();
    assert_eq!(replayed, ["  b: {", "  x: 1,", "} ok"]);

    // Recorded step sequence keeps the paste as a single `Step::Paste`.
    let mut steps_app = editor_app_with_lines(&["alpha"]);
    steps_app.run_command(Command::MacroStartStopRecording);
    type_keys(&mut steps_app, "ab");
    steps_app.handle_paste("P\nQ");
    type_keys(&mut steps_app, "c");
    steps_app.run_command(Command::MacroStartStopRecording);
    let steps = steps_app
        .macro_last
        .as_ref()
        .expect("recorded")
        .steps
        .clone();
    assert_eq!(
        steps,
        [
            Step::Text { text: "ab".into() },
            Step::Paste {
                text: "P\nQ".into()
            },
            Step::Text { text: "c".into() },
        ]
    );
}

/// #1464 negative: pastes directed to another pane (skipped and logged by
/// length only, never text) or into the editor find bar while recording are
/// never added to the macro.
#[test]
fn macro_recording_skips_pastes_outside_editor_and_in_find_bar() {
    use crate::widgets::command_palette::Command;

    // Paste into Tree while recording is skipped and logged by size only.
    let mut app = editor_app_with_lines(&["alpha"]);
    app.run_command(Command::MacroStartStopRecording);
    type_keys(&mut app, "x");
    app.focus_pane(Pane::Tree);
    app.handle_paste("SKIPPED-PASTE-1464");
    app.focus_pane(Pane::Editor);
    app.run_command(Command::MacroStartStopRecording);
    assert_eq!(
        app.macro_last.as_ref().expect("recorded").steps,
        [crate::macros::Step::Text { text: "x".into() }]
    );
    let logged = crate::output::snapshot("Macros").unwrap_or_default();
    assert!(
        logged
            .iter()
            .any(|l| l.text.contains("skipped a paste of 18 chars")),
        "{logged:?}"
    );
    assert!(
        !logged.iter().any(|l| l.text.contains("SKIPPED-PASTE-1464")),
        "the pasted text itself stays out of the log"
    );

    // Paste into the editor find bar never reaches the document or macro.
    let mut find_app = editor_app_with_lines(&["a", "b"]);
    find_app.run_command(Command::MacroStartStopRecording);
    find_app.open_editor_find();
    assert!(find_app.focus == Pane::Editor);
    find_app.handle_paste("QUERY");
    find_app.editor_find = None;
    find_app
        .handle_key(key(KeyCode::Down, KeyModifiers::NONE))
        .unwrap();
    find_app.run_command(Command::MacroStartStopRecording);
    find_app.run_command(Command::MacroReplayLast);
    assert!(
        find_app.editor.lines.iter().all(|l| !l.contains("QUERY")),
        "{:?}",
        find_app.editor.lines
    );
}

/// #262: a config file croft did not write itself (one that arrived by
/// config sync) is applied within the watch interval, not on next launch;
/// a macro croft records itself is not reloaded behind its back.
#[test]
fn a_macros_file_written_outside_croft_is_reloaded_live() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let store = tmp.path().join("macros.json");
    app.macros_path = store.clone();
    app.config_watch = crate::config_sync::ConfigWatch::new(vec![store.clone()]);
    app.macro_registers.clear();
    let mut mac = crate::macros::Macro::default();
    mac.push_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
    crate::macros::save_register(&store, "q", mac).unwrap();
    let t0 = std::time::Instant::now();
    assert!(!app.tick_config_watch_at(t0), "not before the interval");
    assert!(app.tick_config_watch_at(t0 + crate::config_sync::ConfigWatch::INTERVAL * 2));
    assert!(
        app.macro_registers.contains_key("q"),
        "{:?}",
        app.macro_registers.keys()
    );
    assert!(app.status.starts_with("Macros reloaded"), "{}", app.status);
    // Nothing more changed: the next check reloads nothing.
    assert!(!app.tick_config_watch_at(t0 + crate::config_sync::ConfigWatch::INTERVAL * 4));
}

// ---- Keyboard Shortcuts editor (#612, #1482, #2874, #852) ------------------

/// #612, #2874: recording a shortcut rejects plain typing, cancels on Escape,
/// stale prompt timeout, or click away, waits for Enter before writing, and
/// suppresses a redundant config-watch reload of the file croft just wrote.
#[test]
fn recording_a_shortcut_waits_for_enter_skips_self_reload_and_cancels_cleanly() {
    use crate::widgets::command_palette::Command;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.keybindings_file = tmp.path().join("keybindings.json");
    app.config_watch = crate::config_sync::ConfigWatch::new(vec![app.keybindings_file.clone()]);
    let t0 = std::time::Instant::now();
    app.open_keyboard_shortcuts();
    let cmd = Command::ToggleLiveRun;

    // Plain typing is refused.
    app.shortcut_capture = Some(ShortcutCapture::Recording {
        cmd,
        since: std::time::Instant::now(),
    });
    app.handle_key(key(KeyCode::Char('j'), KeyModifiers::NONE))
        .unwrap();
    assert!(
        app.status.contains("needs a function key"),
        "{}",
        app.status
    );
    assert!(!app.keybindings_file.exists());

    // Escape leaves the shortcut unchanged.
    app.shortcut_capture = Some(ShortcutCapture::Recording {
        cmd,
        since: std::time::Instant::now(),
    });
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.status, "Shortcut unchanged");
    assert!(!app.keybindings_file.exists());

    // Stale prompt (>60s) ignores a late chord, and a click cancels recording.
    app.shortcut_capture = Some(ShortcutCapture::Recording {
        cmd,
        since: std::time::Instant::now() - std::time::Duration::from_secs(60),
    });
    app.handle_key(key(KeyCode::Char('s'), KeyModifiers::CONTROL))
        .unwrap();
    assert!(
        !app.keybindings_file.exists(),
        "a late chord is not recorded"
    );
    app.shortcut_capture = Some(ShortcutCapture::Recording {
        cmd,
        since: std::time::Instant::now(),
    });
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 1,
        row: 1,
        modifiers: KeyModifiers::NONE,
    });
    assert!(
        !matches!(
            app.shortcut_capture,
            Some(ShortcutCapture::Recording { .. })
        ),
        "a click cancels the prompt"
    );

    // A valid chord writes keybindings.json, takes effect immediately, and does
    // not get reloaded by ConfigWatch behind its back (#2874).
    app.shortcut_capture = Some(ShortcutCapture::Recording {
        cmd,
        since: std::time::Instant::now(),
    });
    app.handle_key(key(
        KeyCode::Char('j'),
        KeyModifiers::CONTROL | KeyModifiers::ALT,
    ))
    .unwrap();
    assert!(
        !app.keybindings_file.exists(),
        "a free chord also waits for Enter"
    );
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    let recorded = app.status.clone();
    assert!(recorded.starts_with("ctrl+alt+j now runs"), "{recorded}");
    let written = std::fs::read_to_string(&app.keybindings_file).unwrap();
    assert!(written.contains("\"toggle_live_run\""), "{written}");
    assert_eq!(app.keymap.chord_for(cmd).as_deref(), Some("ctrl+alt+j"));
    assert!(
        !app.tick_config_watch_at(t0 + crate::config_sync::ConfigWatch::INTERVAL * 2),
        "croft wrote keybindings.json itself"
    );
    assert_eq!(app.status, recorded);
}

/// The platform's command modifier: Cmd on macOS, Ctrl elsewhere.
fn mod_key_1482() -> KeyModifiers {
    if cfg!(target_os = "macos") {
        KeyModifiers::SUPER
    } else {
        KeyModifiers::CONTROL
    }
}

/// An app recording `cmd`'s shortcut into a keybindings.json in `tmp`.
fn recording_1482(tmp: &std::path::Path, cmd: crate::widgets::command_palette::Command) -> App {
    let mut app = App::new(tmp.to_path_buf()).unwrap();
    app.keybindings_file = tmp.join("keybindings.json");
    app.shortcut_capture = Some(ShortcutCapture::Recording {
        cmd,
        since: std::time::Instant::now(),
    });
    app
}

/// #1482: recording a chord owned by another built-in or user binding asks
/// before reassigning, cancels on Esc/other key/click away, keeps the question
/// open across key auto-repeats. Free shortcuts also wait for Enter (#938).
#[test]
fn recording_a_taken_chord_asks_before_stealing_and_handles_cancel_repeat_and_click() {
    use crate::widgets::command_palette::Command;
    let slash = key(KeyCode::Char('/'), mod_key_1482());
    let ctrl_alt_j = key(
        KeyCode::Char('j'),
        KeyModifiers::CONTROL | KeyModifiers::ALT,
    );

    // Built-in chord owned by Toggle Line Comment asks first; Esc and other
    // non-Enter keys cancel without writing.
    let tmp = tempfile::tempdir().unwrap();
    let mut app = recording_1482(tmp.path(), Command::TransformUpper);
    app.handle_key(slash).unwrap();
    assert!(
        app.status
            .contains("\u{201c}Toggle Line Comment\u{201d}'s shortcut")
            && app
                .status
                .contains("Enter to give it to \u{201c}Transform to Uppercase\u{201d}"),
        "{}",
        app.status
    );
    assert!(!app.keybindings_file.exists(), "nothing is written yet");
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.status, "Shortcut unchanged");
    assert!(!app.keybindings_file.exists());
    assert_eq!(app.keymap.command_for(slash), None);

    let mut app = recording_1482(tmp.path(), Command::TransformUpper);
    app.handle_key(slash).unwrap();
    app.handle_key(key(KeyCode::Char('x'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.status, "Shortcut unchanged");
    assert!(!app.keybindings_file.exists());

    // Key auto-repeat of the recorded chord keeps Confirming open until Enter.
    let mut app = recording_1482(tmp.path(), Command::TransformUpper);
    app.handle_key(slash).unwrap();
    let mut repeat = slash;
    repeat.kind = KeyEventKind::Repeat;
    app.handle_key(repeat).unwrap();
    app.handle_key(repeat).unwrap();
    assert!(
        matches!(
            app.shortcut_capture,
            Some(ShortcutCapture::Confirming { .. })
        ),
        "{}",
        app.status
    );
    assert!(!app.keybindings_file.exists());
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.keymap.command_for(slash), Some(Command::TransformUpper));

    // A free chord and the built-in chord already belonging to this
    // command still wait for Enter, without a conflict warning.
    let tmp_free = tempfile::tempdir().unwrap();
    let mut app = recording_1482(tmp_free.path(), Command::TransformUpper);
    app.handle_key(ctrl_alt_j).unwrap();
    assert!(
        matches!(&app.shortcut_capture, Some(ShortcutCapture::Confirming { owners, .. }) if owners.is_empty())
    );
    assert!(!app.keybindings_file.exists());
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(
        app.status,
        "ctrl+alt+j now runs \u{201c}Transform to Uppercase\u{201d}"
    );
    let mut app = recording_1482(tmp_free.path(), Command::ToggleLineComment);
    app.handle_key(slash).unwrap();
    assert!(
        matches!(&app.shortcut_capture, Some(ShortcutCapture::Confirming { owners, .. }) if owners.is_empty())
    );
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(
        app.keymap.command_for(slash),
        Some(Command::ToggleLineComment)
    );

    // User's own bound chord also asks when reassigned, and clicking away
    // cancels without modifying keybindings.json.
    let tmp_user = tempfile::tempdir().unwrap();
    let mut app = recording_1482(tmp_user.path(), Command::ToggleLiveRun);
    app.handle_key(ctrl_alt_j).unwrap();
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    let before = std::fs::read_to_string(&app.keybindings_file).unwrap();
    app.shortcut_capture = Some(ShortcutCapture::Recording {
        cmd: Command::TransformUpper,
        since: std::time::Instant::now(),
    });
    app.handle_key(ctrl_alt_j).unwrap();
    assert!(
        app.status
            .contains("\u{201c}Python: Toggle Live Run\u{201d}'s shortcut"),
        "{}",
        app.status
    );
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 1,
        row: 1,
        modifiers: KeyModifiers::NONE,
    });
    assert!(!matches!(
        app.shortcut_capture,
        Some(ShortcutCapture::Confirming { .. })
    ));
    assert_eq!(app.status, "Shortcut unchanged");
    assert_eq!(
        std::fs::read_to_string(&app.keybindings_file).unwrap(),
        before
    );
    assert_eq!(
        app.keymap.command_for(ctrl_alt_j),
        Some(Command::ToggleLiveRun)
    );
}

/// The modal and its screen reader text survive a status change. An
/// external keymap edit during confirmation needs a fresh confirmation.
#[test]
fn shortcut_recorder_shows_save_conflict_and_rechecks_edits() {
    use crate::command_registry::Command;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = recording_1482(tmp.path(), Command::TransformUpper);
    let save = key(KeyCode::Char('s'), mod_key_1482());
    let accept = key(KeyCode::Enter, KeyModifiers::NONE);
    assert!(draw_screen(&mut app, 88, 24).contains("Transform to Uppercase"));
    app.handle_key(save).unwrap();
    app.status = String::from("Background update");
    let modal = draw_screen(&mut app, 88, 24);
    for needle in [
        "Reassign Keyboard Shortcut",
        "Transform to Uppercase",
        "File: Save",
        "Enter reassigns",
    ] {
        assert!(modal.contains(needle), "{needle}: {modal}");
    }
    assert!(app.modal_a11y().unwrap().1.contains("File: Save"));
    assert!(!app.keybindings_file.exists());
    let changed = r#"[{"key":"mod+s","command":"toggle_word_wrap"}]"#;
    std::fs::write(&app.keybindings_file, changed).unwrap();
    app.handle_key(accept).unwrap();
    assert_eq!(
        std::fs::read_to_string(&app.keybindings_file).unwrap(),
        changed
    );
    assert!(
        app.shortcut_capture_text()
            .unwrap()
            .0
            .contains(Command::ToggleWordWrap.title())
    );
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.keymap.command_for(save), Some(Command::ToggleWordWrap));
    assert!(app.shortcut_capture.is_none());
}

/// A K prefix alone never writes a row, its repeated key is ignored and
/// the new command coexists with the built-in shortcut for this picker.
#[test]
fn keyboard_shortcuts_record_execute_and_reset_a_two_key_sequence() {
    use crate::command_registry::Command;
    let tmp = tempfile::tempdir().unwrap();
    let cmd = Command::OpenSettingsEditor;
    let mut app = recording_1482(tmp.path(), cmd);
    let leader = key(KeyCode::Char('k'), mod_key_1482());
    let second = key(KeyCode::Char('x'), mod_key_1482());
    let enter = key(KeyCode::Enter, KeyModifiers::NONE);
    app.handle_key(leader).unwrap();
    let mut repeat = leader;
    repeat.kind = crossterm::event::KeyEventKind::Repeat;
    app.handle_key(repeat).unwrap();
    assert!(draw_screen(&mut app, 75, 18).contains("Press the second key"));
    assert!(!app.keybindings_file.exists());
    app.handle_key(second).unwrap();
    assert!(!app.keybindings_file.exists());
    app.handle_key(enter).unwrap();
    let m = crate::keymap::mod_key_name().to_lowercase();
    let expected = format!("{m}+k {m}+x");
    assert_eq!(
        app.keymap.chord_for(cmd).as_deref(),
        Some(expected.as_str())
    );
    assert_eq!(app.keymap.command_for(leader), None);
    app.handle_key(leader).unwrap();
    app.handle_key(second).unwrap();
    assert!(app.settings_editor.take().is_some());
    app.handle_key(leader).unwrap();
    app.handle_key(key(KeyCode::Char('s'), mod_key_1482()))
        .unwrap();
    let picker = app
        .list_picker
        .as_mut()
        .expect("the shortcut editor stays reachable");
    for c in cmd.title().chars() {
        picker.push_char(c);
    }
    assert!(picker.selected_row().unwrap().label.contains("(yours)"));
    let filter = picker.query.clone();
    app.handle_key(key(KeyCode::Delete, KeyModifiers::NONE))
        .unwrap();
    let picker = app.list_picker.as_ref().unwrap();
    assert_eq!(picker.query, filter);
    assert_eq!(app.keymap.chord_for(cmd), None);
    assert!(
        !std::fs::read_to_string(&app.keybindings_file)
            .unwrap()
            .contains(&expected)
    );
}

/// #1482: confirming a taken chord moves the shortcut and updates Command
/// Palette and Keyboard Shortcuts hints, and a shared built-in chord (`F7`)
/// names every other owner.
#[test]
fn confirming_a_taken_or_shared_chord_moves_it_and_updates_hints() {
    use crate::widgets::command_palette::{Command, PaletteItem};
    let tmp = tempfile::tempdir().unwrap();
    let mut app = recording_1482(tmp.path(), Command::TransformUpper);
    let slash = key(KeyCode::Char('/'), mod_key_1482());
    app.handle_key(slash).unwrap();
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(
        app.status
            .ends_with("(it ran \u{201c}Toggle Line Comment\u{201d})"),
        "{}",
        app.status
    );
    assert_eq!(app.keymap.command_for(slash), Some(Command::TransformUpper));
    let written = std::fs::read_to_string(&app.keybindings_file).unwrap();
    assert!(written.contains("\"transform_upper\""), "{written}");

    app.open_command_palette();
    let palette = app.command_palette.as_ref().unwrap();
    assert_eq!(
        palette.hint_for(&PaletteItem::Builtin(Command::ToggleLineComment)),
        ""
    );
    let modifier = if cfg!(target_os = "macos") {
        "Cmd"
    } else {
        "Ctrl"
    };
    assert_eq!(
        palette.hint_for(&PaletteItem::Builtin(Command::TransformUpper)),
        format!("{modifier}+/")
    );
    assert_eq!(
        palette.hint_for(&PaletteItem::Builtin(Command::ToggleBlockComment)),
        "Shift+Alt+A",
        "untouched shortcuts keep their hint"
    );
    app.command_palette = None;

    app.open_keyboard_shortcuts();
    let rows = &app.list_picker.as_ref().unwrap().rows;
    let row = |id: &str| {
        rows.iter()
            .find(|r| r.id == format!("kb:{id}"))
            .unwrap()
            .label
            .clone()
    };
    assert!(
        row("toggle_line_comment").ends_with("\u{2014}"),
        "{}",
        row("toggle_line_comment")
    );
    assert!(
        row("transform_upper").ends_with("(yours)"),
        "{}",
        row("transform_upper")
    );

    // Shared built-in chord (F7) names every owner, and a command that is one
    // of them is asked only about the other owner.
    let f7 = key(KeyCode::F(7), KeyModifiers::NONE);
    let tmp_shared = tempfile::tempdir().unwrap();
    let mut app = recording_1482(tmp_shared.path(), Command::TransformUpper);
    app.handle_key(f7).unwrap();
    assert!(
        app.status.contains(
            "\u{201c}Merge Conflict: Next Conflict\u{201d} and \u{201c}Go to Next Change\u{201d}'s shortcut"
        ),
        "{}",
        app.status
    );
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(
        app.status.ends_with(
            "(it ran \u{201c}Merge Conflict: Next Conflict\u{201d} and \u{201c}Go to Next Change\u{201d})"
        ),
        "{}",
        app.status
    );
    let tmp_other = tempfile::tempdir().unwrap();
    let mut app = recording_1482(tmp_other.path(), Command::GoToNextChange);
    app.handle_key(f7).unwrap();
    assert!(
        app.status
            .contains(" is \u{201c}Merge Conflict: Next Conflict\u{201d}'s shortcut"),
        "{}",
        app.status
    );
}

/// #852 (comment 3): the Keyboard Shortcuts editor lists each tab command
/// with the chord croft has for it, like every other palette command.
#[test]
fn the_keyboard_shortcuts_editor_lists_the_editor_tab_commands() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.open_keyboard_shortcuts();
    let picker = app.list_picker.as_ref().expect("the editor opens");
    for (id, title, chord) in [
        (
            "close_other_editors",
            "View: Close Other Editors in Group",
            "Cmd+K Shift+X",
        ),
        (
            "close_editors_to_the_right",
            "View: Close Editors to the Right in Group",
            "Cmd+K →",
        ),
        (
            "close_saved_editors",
            "View: Close Saved Editors in Group",
            "Cmd+K U",
        ),
        ("close_all_editors", "View: Close All Editors", "Cmd+K W"),
        ("pin_editor", "View: Pin Editor", "Cmd+K P"),
        ("unpin_editor", "View: Unpin Editor", "Cmd+K P"),
        ("keep_editor", "View: Keep Editor", "Cmd+K Shift+P"),
    ] {
        let row = picker
            .rows
            .iter()
            .find(|r| r.id == format!("kb:{id}"))
            .unwrap_or_else(|| panic!("no Keyboard Shortcuts row for {id}"));
        // Off macOS the row shows the Ctrl+K leader croft takes there (#843).
        let chord = if cfg!(target_os = "macos") {
            chord.to_string()
        } else {
            chord.replace("Cmd+K", "Ctrl+K")
        };
        assert_eq!(row.label, format!("{title}  \u{00b7}  {chord}"));
    }
}

// ---- Security invariants ---------------------------------------------------

/// #360, byte level: the terminal session store is written to disk and
/// replayed next launch, so a key that was on screen must not be in it.
#[test]
fn the_session_store_holds_the_mask_not_the_key() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.terminal_session_path = tmp.path().join("terminal-sessions.json");
    let term = crate::widgets::terminal::PtyTerminal::new_with_transcript(
        tmp.path(),
        &[String::from("key AKIAIOSFODNN7EXAMPLE end")],
    )
    .unwrap();
    // The transcript is painted into the grid during the spawn, before
    // the child can write, so the save sees it at once.
    app.insert_terminal(term);
    app.save_terminal_session();
    let store = std::fs::read_to_string(&app.terminal_session_path).unwrap();
    assert!(
        !store.contains("AKIAIOSFODNN7EXAMPLE"),
        "the key leaked to disk: {store}"
    );
    assert!(
        store.contains("key \u{2022}"),
        "the mask was stored in its place: {store}"
    );
}

/// The `file` key in a snapshot request comes straight off the wire: a
/// traversing or absolute key must never resolve outside the workspace, or
/// any guest (the MCP collab agent included) could make the owner read,
/// broadcast, and even edit arbitrary files it can reach.
#[test]
fn a_traversing_wire_file_key_is_declined() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("workspace");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(tmp.path().join("secret.txt"), "SECRET").unwrap();
    std::fs::write(root.join("inner.txt"), "inner").unwrap();
    let mut app = App::new(root.clone()).unwrap();
    assert_eq!(
        app.owner_buffer_text(&root, "../secret.txt"),
        None,
        "a traversing wire key must not escape the workspace root"
    );
    assert_eq!(
        app.owner_buffer_text(&root, "sub/../../secret.txt"),
        None,
        "a mid-path traversal must not escape the workspace root"
    );
    assert_eq!(
        app.owner_buffer_text(&root, "/etc/hosts"),
        None,
        "an absolute wire key must not leave the workspace root"
    );
    assert_eq!(
        app.owner_buffer_text(&root, "inner.txt").as_deref(),
        Some("inner"),
        "a plain relative key still resolves"
    );
}

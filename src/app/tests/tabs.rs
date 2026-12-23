//! Editor tabs and groups: the tab strip, preview and pinned tabs, splits and
//! open editors.

use super::*;

/// Name of the active tab in `app` via `tab_names`.
fn active_tab_name(app: &App) -> String {
    tab_names(app)[app.editor.active_index()].clone()
}

/// #1427: `when: "tab_strip"` bindings fire only on the tab strip (not in
/// the editor body), default and bound tab-strip clicks target the clicked
/// background tab rather than the active tab, and off-strip commands still
/// target the active tab while middle-click in the body closes nothing.
#[test]
fn tab_strip_mouse_bindings_scope_and_target_clicked_tab() {
    // `when: "tab_strip"` fires on the strip, never in the editor body.
    {
        let (mut app, _tmp) = tree_app_with_keymap(
            r#"[{"key": "ctrl+click", "command": "quick_open", "when": "tab_strip"}]"#,
        );
        let strip_y = app.editor.tab_strip_y_for_test();
        let tab = app
            .editor
            .tab_at(app.editor.last_inner.x + 1, strip_y)
            .map(|_| (app.editor.last_inner.x + 1, strip_y))
            .expect("a rendered tab cell to aim at");
        let mut on_strip = mouse(MouseEventKind::Down(MouseButton::Left), tab.0, tab.1);
        on_strip.modifiers = KeyModifiers::CONTROL;
        app.handle_mouse(on_strip);
        assert!(app.file_finder.is_some(), "strip binding fires on strip");

        app.file_finder = None;
        let body_row = app.editor.last_inner.y + 1;
        assert_ne!(body_row, strip_y, "strip and body do not overlap");
        let mut in_body = mouse(
            MouseEventKind::Down(MouseButton::Left),
            app.editor.last_inner.x + 4,
            body_row,
        );
        in_body.modifiers = KeyModifiers::CONTROL;
        app.handle_mouse(in_body);
        assert!(
            app.file_finder.is_none(),
            "tab_strip binding must not fire in editor body"
        );
    }

    // Default middle-click on a background tab closes that tab, keeping active.
    {
        let (mut app, _tmp) = three_tab_app("[]");
        assert_eq!(active_tab_name(&app), "c.txt");
        let a = tab_cell(&app, 0);
        press(&mut app, MouseButton::Middle, a);
        assert_eq!(tab_names(&app), ["b.txt", "c.txt"]);
        assert_eq!(active_tab_name(&app), "c.txt");
    }

    // Bound `close_editor` on middle_click closes the clicked background tab.
    {
        let (mut app, _tmp) = three_tab_app(
            r#"[{"key": "middle_click", "command": "close_editor", "when": "tab_strip"}]"#,
        );
        let a = tab_cell(&app, 0);
        press(&mut app, MouseButton::Middle, a);
        assert_eq!(tab_names(&app), ["b.txt", "c.txt"]);
        assert_eq!(active_tab_name(&app), "c.txt");
    }

    // Bound `close_other_editors` on ctrl+click keeps the clicked tab.
    {
        let (mut app, _tmp) = three_tab_app(
            r#"[{"key": "ctrl+click", "command": "close_other_editors", "when": "tab_strip"}]"#,
        );
        let (x, y) = tab_cell(&app, 1);
        let mut ev = mouse(MouseEventKind::Down(MouseButton::Left), x, y);
        ev.modifiers = KeyModifiers::CONTROL;
        app.handle_mouse(ev);
        assert_eq!(tab_names(&app), ["b.txt"], "clicked tab is kept");
    }

    // Off the strip: middle-click in body does nothing; editor binding &
    // keyboard close the active tab.
    {
        let (mut app, _tmp) = three_tab_app(
            r#"[{"key": "ctrl+click", "command": "close_editor", "when": "editor"}]"#,
        );
        let body = (app.editor.last_inner.x + 6, app.editor.last_inner.y);
        press(&mut app, MouseButton::Middle, body);
        assert_eq!(tab_names(&app).len(), 3, "middle-click in text is inert");
        let mut ev = mouse(MouseEventKind::Down(MouseButton::Left), body.0, body.1);
        ev.modifiers = KeyModifiers::CONTROL;
        app.handle_mouse(ev);
        assert_eq!(tab_names(&app), ["a.py", "b.txt"], "active c.txt closed");
        app.run_command(crate::widgets::command_palette::Command::CloseEditor);
        assert_eq!(tab_names(&app), ["a.py"], "keyboard closes active tab");
    }
}

/// #1427, #2747: nested tab closes inside another command (`rebase_abort`)
/// keep acting on the active tab and clear `tab_click_target`, whereas
/// `move_editor_to_new_window` / `copy_editor_to_new_window` bound to the
/// tab strip act on the clicked background tab.
#[test]
fn tab_strip_bindings_nested_commands_and_new_window_target() {
    use crossterm::event::MouseButton;

    // #1427: `rebase_abort` closes its own plan tab, not the clicked tab.
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    for (name, text) in [
        ("a.py", "a\n"),
        ("b.txt", "b\n"),
        ("git-rebase-todo", "pick a b\n"),
    ] {
        let f = tmp.path().join(name);
        std::fs::write(&f, text).unwrap();
        app.editor.open_pinned(&f).unwrap();
    }
    app.keymap = crate::keymap::Keymap::from_json(
        r#"[{"key": "middle_click", "command": "rebase_abort", "when": "tab_strip"}]"#,
    );
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    term.draw(|frame| app.render(frame)).unwrap();
    let a = tab_cell(&app, 0);
    press(&mut app, MouseButton::Middle, a);
    assert_eq!(tab_names(&app), ["a.py", "b.txt"], "the plan tab closed");
    assert_eq!(app.tab_click_target, None);

    // #2747: Move/Copy into New Window on tab_strip take the clicked untitled
    // background tab ("save the file first"), not the active remote file.
    for command in ["move_editor_to_new_window", "copy_editor_to_new_window"] {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.new_untitled_file();
        let f = tmp.path().join("a.py");
        std::fs::write(&f, "a\n").unwrap();
        app.editor.open_pinned(&f).unwrap();
        app.session.is_remote = true;
        app.keymap = crate::keymap::Keymap::from_json(&format!(
            r#"[{{"key": "middle_click", "command": "{command}", "when": "tab_strip"}}]"#
        ));
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        term.draw(|frame| app.render(frame)).unwrap();
        let untitled = (0..app.editor.tab_count())
            .find(|&i| app.editor.tab_path(i).is_none())
            .unwrap();
        assert_ne!(untitled, app.editor.active_index(), "a background tab");
        let cell = tab_cell(&app, untitled);
        press(&mut app, MouseButton::Middle, cell);
        assert!(
            app.status.contains("save the file first"),
            "{command} took the clicked tab: {}",
            app.status
        );
    }
}

/// `build_tab_context_menu_items` includes/suppresses Close actions by tab
/// position and count, path actions (Copy Path, Copy Relative Path, Reveal
/// in Finder when enabled, Reveal in Explorer View, Copy/Move into New
/// Window carrying the clicked index), Keep Open for preview tabs, and
/// Pin/Unpin by pinned state.
#[test]
fn build_tab_context_menu_items_close_path_and_state_entries() {
    let p = std::path::Path::new("/tmp/demo.rs");

    // Middle of 3 tabs (no path): every close action appears in order.
    let mid = build_tab_context_menu_items(1, 3, false, None, false, false, false);
    assert_eq!(
        menu_labels(&mid),
        [
            "Close",
            "Close Others",
            "Close to the Right",
            "Close Saved",
            "Close All",
            "Pin",
            "Split Right",
            "Split & Move",
            "Move into New Window",
        ]
    );
    assert!(matches!(
        menu_action_of(&mid, "Close"),
        Some(MenuAction::CloseTab(1))
    ));
    assert!(matches!(
        menu_action_of(&mid, "Close Others"),
        Some(MenuAction::CloseOtherTabs(1))
    ));
    assert!(matches!(
        menu_action_of(&mid, "Close to the Right"),
        Some(MenuAction::CloseTabsToRight(1))
    ));
    assert!(matches!(
        menu_action_of(&mid, "Close Saved"),
        Some(MenuAction::CloseSavedTabs)
    ));
    assert!(matches!(
        menu_action_of(&mid, "Close All"),
        Some(MenuAction::CloseAllTabs)
    ));

    // Last tab suppresses Close to the Right; single tab suppresses all three
    // multi-tab close actions.
    let last = build_tab_context_menu_items(2, 3, false, None, false, false, false);
    assert_eq!(
        menu_labels(&last),
        [
            "Close",
            "Close Others",
            "Close Saved",
            "Close All",
            "Pin",
            "Split Right",
            "Split & Move",
            "Move into New Window",
        ]
    );
    let single = build_tab_context_menu_items(0, 1, false, None, false, false, false);
    assert_eq!(
        menu_labels(&single),
        [
            "Close",
            "Close All",
            "Pin",
            "Split Right",
            "Split & Move",
            "Move into New Window",
        ]
    );

    // Path-bearing tab: local (Finder enabled) vs remote (Finder withheld) vs blank.
    let local = build_tab_context_menu_items(0, 1, false, Some(p), true, false, false);
    assert_eq!(
        menu_labels(&local),
        [
            "Close",
            "Close All",
            "Copy Path",
            "Copy Relative Path",
            "Reveal in Finder",
            "Reveal in Explorer View",
            "Pin",
            "Split Right",
            "Split & Move",
            "Move into New Window",
            "Copy into New Window",
        ]
    );
    assert!(matches!(
        menu_action_of(&local, "Reveal in Finder"),
        Some(MenuAction::RevealInFinder(rp)) if rp == p
    ));

    let remote = build_tab_context_menu_items(0, 1, false, Some(p), false, false, false);
    assert_eq!(
        menu_labels(&remote),
        [
            "Close",
            "Close All",
            "Copy Path",
            "Copy Relative Path",
            "Reveal in Explorer View",
            "Pin",
            "Split Right",
            "Split & Move",
            "Move into New Window",
            "Copy into New Window",
        ]
    );
    assert!(matches!(
        menu_action_of(&remote, "Copy Path"),
        Some(MenuAction::CopyTabPath(cp)) if cp == p
    ));
    assert!(matches!(
        menu_action_of(&remote, "Copy Relative Path"),
        Some(MenuAction::CopyTabRelativePath(cp)) if cp == p
    ));
    assert!(matches!(
        menu_action_of(&remote, "Reveal in Explorer View"),
        Some(MenuAction::RevealInExplorer(rp)) if rp == p
    ));

    let blank_local = build_tab_context_menu_items(0, 1, false, None, true, false, false);
    let blank_labels = menu_labels(&blank_local);
    for absent in [
        "Reveal in Finder",
        "Reveal in Explorer View",
        "Copy Path",
        "Copy Relative Path",
        "Copy into New Window",
    ] {
        assert!(!blank_labels.contains(&absent), "{absent} on blank buffer");
    }
    assert!(blank_labels.contains(&"Move into New Window"));

    // Window actions carry the clicked tab index.
    let win = build_tab_context_menu_items(2, 3, false, Some(p), false, false, false);
    assert!(matches!(
        menu_action_of(&win, "Move into New Window"),
        Some(MenuAction::MoveIntoNewWindow(2))
    ));
    assert!(matches!(
        menu_action_of(&win, "Copy into New Window"),
        Some(MenuAction::CopyIntoNewWindow(2))
    ));

    // Preview vs permanent (Keep Open) and unpinned vs pinned (Pin / Unpin).
    let preview = build_tab_context_menu_items(0, 1, false, Some(p), false, true, false);
    assert!(matches!(
        menu_action_of(&preview, "Keep Open"),
        Some(MenuAction::KeepTabOpen(0))
    ));
    assert!(matches!(
        menu_action_of(&preview, "Pin"),
        Some(MenuAction::ToggleTabPin(0))
    ));
    let plabels = menu_labels(&preview);
    assert!(!plabels.contains(&"Unpin"));
    let keep = plabels.iter().position(|&s| s == "Keep Open");
    let pin_pos = plabels.iter().position(|&s| s == "Pin");
    let split = plabels.iter().position(|&s| s == "Split Right");
    assert!(keep < pin_pos && pin_pos < split);

    let permanent = build_tab_context_menu_items(0, 1, false, Some(p), false, false, false);
    assert!(!menu_labels(&permanent).contains(&"Keep Open"));

    let pinned = build_tab_context_menu_items(0, 1, false, Some(p), false, false, true);
    assert!(matches!(
        menu_action_of(&pinned, "Unpin"),
        Some(MenuAction::ToggleTabPin(0))
    ));
    assert!(!menu_labels(&pinned).contains(&"Pin"));
}

/// Open the editor tab menu into `app.context_menu` with the cursor on the
/// "Split & Move" submenu parent.
fn open_tab_menu_on_split_and_move(app: &mut App) {
    let items = build_tab_context_menu_items(0, 1, false, None, false, false, false);
    let sub_idx = items
        .iter()
        .position(|e| menu_label(e) == "Split & Move")
        .unwrap();
    app.context_menu = Some(ContextMenu {
        crumb: None,
        scroll: Default::default(),
        submenu_scroll: Default::default(),
        look: MenuLook::Panel,
        keyed: true,
        origin: (0, 0),
        items,
        selected: sub_idx,
        open_submenu: None,
        submenu_selected: 0,
        target_dir: std::path::PathBuf::from("/"),
    });
}

/// The tab menu groups Split/Move actions into the "Split & Move" submenu;
/// Right opens it, Down skips separators, Left / first Esc back out to the
/// parent, second Esc dismisses, Enter dispatches and closes, and wheel over
/// the parent panel closes the submenu and steps the parent.
#[test]
fn tab_menu_split_and_move_submenu_structure_and_navigation() {
    use crossterm::event::MouseEventKind;

    let items = build_tab_context_menu_items(0, 1, false, None, false, false, false);
    assert!(items.iter().any(|e| matches!(
        e,
        MenuEntry::Item { label, action: MenuAction::SplitEditor } if label == "Split Right"
    )));
    let sub = items
        .iter()
        .find_map(|e| match e {
            MenuEntry::Submenu { label, items } if label == "Split & Move" => Some(items),
            _ => None,
        })
        .expect("a Split & Move submenu");
    let labels: Vec<&str> = sub
        .iter()
        .map(|e| match e {
            MenuEntry::Item { label, .. }
            | MenuEntry::Submenu { label, .. }
            | MenuEntry::Header(label) => label.as_str(),
            MenuEntry::Separator => "---",
        })
        .collect();
    assert_eq!(
        labels,
        [
            "Split Up",
            "Split Down",
            "Split Left",
            "Split Right",
            "---",
            "Move Above",
            "Move Below",
            "Move Left",
            "Move Right",
            "---",
            "Split in Group",
        ]
    );
    assert!(matches!(
        &sub[5],
        MenuEntry::Item {
            action: MenuAction::MoveEditorUp,
            ..
        }
    ));
    assert!(matches!(
        &sub[6],
        MenuEntry::Item {
            action: MenuAction::MoveEditorDown,
            ..
        }
    ));

    // Keyboard navigation: Right opens, Down skips divider, Left/Esc back out,
    // wheel over parent closes submenu and steps parent, Enter confirms child.
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    draw(&mut app, 120, 40);
    open_tab_menu_on_split_and_move(&mut app);
    let parent_row = app.context_menu.as_ref().unwrap().selected;

    app.handle_menu_key(key(KeyCode::Right, KeyModifiers::NONE));
    {
        let m = app.context_menu.as_ref().unwrap();
        assert!(m.open_submenu.is_some());
        assert_eq!(menu_label(m.cursor_entry().unwrap()), "Split Up");
    }
    for _ in 0..3 {
        app.handle_menu_key(key(KeyCode::Down, KeyModifiers::NONE));
    }
    assert_eq!(
        menu_label(app.context_menu.as_ref().unwrap().cursor_entry().unwrap()),
        "Split Right"
    );
    app.handle_menu_key(key(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(
        menu_label(app.context_menu.as_ref().unwrap().cursor_entry().unwrap()),
        "Move Above",
        "Down steps over the divider"
    );

    // Wheel over the parent panel closes submenu and steps parent highlight up.
    let menu = app.menu_rect().expect("parent panel laid out");
    let sub_rect = app.submenu_rect().expect("submenu laid out");
    let (col, row) = (menu.y + 1..menu.y + menu.height - 1)
        .flat_map(|y| (menu.x + 1..menu.x + menu.width - 1).map(move |x| (x, y)))
        .find(|&(x, y)| !rect_contains(sub_rect, x, y))
        .expect("parent cell uncovered by submenu");
    app.handle_mouse(mouse(MouseEventKind::ScrollUp, col, row));
    let m = app.context_menu.as_ref().unwrap();
    assert!(m.open_submenu.is_none(), "wheel on parent closes submenu");
    assert!(m.selected < parent_row, "parent highlight stepped up");

    // Left backs out without dismissing; Esc backs out first, then dismisses.
    open_tab_menu_on_split_and_move(&mut app);
    app.handle_menu_key(key(KeyCode::Right, KeyModifiers::NONE));
    app.handle_menu_key(key(KeyCode::Left, KeyModifiers::NONE));
    assert!(app.context_menu.as_ref().unwrap().open_submenu.is_none());
    assert!(app.context_menu.is_some());
    app.handle_menu_key(key(KeyCode::Right, KeyModifiers::NONE));
    app.handle_menu_key(key(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.context_menu.as_ref().unwrap().open_submenu.is_none());
    assert!(app.context_menu.is_some(), "first Esc closes submenu only");
    app.handle_menu_key(key(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.context_menu.is_none(), "second Esc dismisses menu");

    // Enter on a child dispatches and closes the menu.
    open_tab_menu_on_split_and_move(&mut app);
    app.handle_menu_key(key(KeyCode::Right, KeyModifiers::NONE));
    app.handle_menu_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.context_menu.is_none());
}

/// #209: Cmd+K Shift+W reopens closed tabs LIFO with saved cursor rows,
/// skips files deleted since close, and Close Others records every dropped
/// tab for reopen.
#[test]
fn reopen_closed_tabs_lifo_cursor_skip_deleted_and_close_others() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.rs");
    let b = tmp.path().join("b.rs");
    let c = tmp.path().join("c.rs");
    std::fs::write(&a, "fn a() {}\nfn a2() {}\n").unwrap();
    std::fs::write(&b, "fn b() {}\nfn b2() {}\nfn b3() {}\n").unwrap();
    std::fs::write(&c, "fn c() {}\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&a).unwrap();
    app.editor.open_pinned(&b).unwrap();
    app.focus_pane(Pane::Editor);
    app.editor.cursor_row = 2;

    // Close b.rs then a.rs; reopen walks LIFO and restores b.rs's cursor row.
    app.handle_key(key(KeyCode::Char('w'), KeyModifiers::SUPER))
        .unwrap();
    assert_eq!(app.editor.path.as_deref(), Some(a.as_path()));
    app.handle_key(key(KeyCode::Char('w'), KeyModifiers::SUPER))
        .unwrap();
    app.handle_key(key(KeyCode::Char('k'), KeyModifiers::SUPER))
        .unwrap();
    app.handle_key(key(KeyCode::Char('W'), KeyModifiers::SHIFT))
        .unwrap();
    assert_eq!(app.editor.path.as_deref(), Some(a.as_path()));
    app.handle_key(key(KeyCode::Char('k'), KeyModifiers::SUPER))
        .unwrap();
    app.handle_key(key(KeyCode::Char('W'), KeyModifiers::SHIFT))
        .unwrap();
    assert_eq!(app.editor.path.as_deref(), Some(b.as_path()));
    assert_eq!(app.editor.cursor_row, 2, "cursor row restored");

    // Close Others records dropped unpinned tabs LIFO.
    app.editor.close_all();
    app.closed_tabs.clear();
    app.editor.open_pinned(&a).unwrap();
    app.editor.open_pinned(&b).unwrap();
    app.editor.open_pinned(&c).unwrap();
    let keep = app.editor.active_index();
    app.dispatch_menu_action(MenuAction::CloseOtherTabs(keep), tmp.path().to_path_buf());
    assert_eq!(app.editor.tab_count(), 1, "only c.rs survives");
    app.reopen_closed_tab();
    assert_eq!(app.editor.path.as_deref(), Some(b.as_path()));
    app.reopen_closed_tab();
    assert_eq!(app.editor.path.as_deref(), Some(a.as_path()));

    // Deleted top entry on reopen stack is skipped to the next reopenable file.
    app.closed_tabs.clear();
    app.editor.open_pinned(&b).unwrap();
    app.handle_key(key(KeyCode::Char('w'), KeyModifiers::SUPER))
        .unwrap();
    app.editor.open_pinned(&a).unwrap();
    app.handle_key(key(KeyCode::Char('w'), KeyModifiers::SUPER))
        .unwrap();
    std::fs::remove_file(&a).unwrap();
    app.handle_key(key(KeyCode::Char('k'), KeyModifiers::SUPER))
        .unwrap();
    app.handle_key(key(KeyCode::Char('W'), KeyModifiers::SHIFT))
        .unwrap();
    assert_eq!(
        app.editor.path.as_deref(),
        Some(b.as_path()),
        "vanished top entry skipped to b.rs"
    );
}

/// #941, #2072: Close All closes every split group (leaving pinned tabs
/// open and deduplicating reopen records across groups), Close Saved keeps
/// pinned tabs and records closed ones, and Cmd+K Shift+X closes other tabs
/// while updating the tab-menu hint (yielding to custom bindings).
#[test]
fn close_all_and_close_saved_across_splits_and_pinned_tabs() {
    let tmp = tempfile::tempdir().unwrap();
    let [a, b, c] = ["a.rs", "b.rs", "c.rs"].map(|f| tmp.path().join(f));
    for f in [&a, &b, &c] {
        std::fs::write(f, "x\n").unwrap();
    }
    let root = tmp.path().to_path_buf();

    // Unpinned across two split groups: Close All collapses to a single blank pane.
    let mut app = App::new(root.clone()).unwrap();
    app.editor.open_pinned(&a).unwrap();
    app.split_editor();
    app.editor.open_pinned(&b).unwrap();
    assert!(app.editor_layout.is_split());
    let total: usize = app
        .editor_layout
        .all_groups(&app.editor)
        .map(|g| g.editors.len())
        .sum();
    assert!(total >= 2);
    app.dispatch_menu_action(MenuAction::CloseAllTabs, root.clone());
    assert!(!app.editor_layout.is_split());
    assert_eq!(app.editor.tab_count(), 1);
    assert_eq!(app.editor.path, None);
    assert_eq!(app.status, format!("Closed {total} tabs"));

    // #941: Close All & Close Saved keep pinned tabs and deduplicate reopen stack.
    let mut app = App::new(root.clone()).unwrap();
    app.editor.open_pinned(&a).unwrap();
    app.split_editor();
    app.editor.open_pinned(&b).unwrap();
    app.editor.open_pinned(&c).unwrap();
    app.dispatch_menu_action(MenuAction::ToggleTabPin(2), root.clone());
    let reopen =
        |app: &App| -> Vec<PathBuf> { app.closed_tabs.iter().map(|t| t.path.clone()).collect() };
    app.dispatch_menu_action(MenuAction::CloseAllTabs, root.clone());
    assert!(!app.editor_layout.is_split());
    assert_eq!(app.editor.tab_count(), 1);
    assert_eq!(app.editor.path.as_deref(), Some(c.as_path()));
    assert!(app.editor.pinned);
    assert_eq!(app.status, "Closed 3 tabs");
    assert_eq!(reopen(&app), [a, b.clone()]);
    app.reopen_closed_tab();
    assert_eq!(app.editor.path.as_deref(), Some(b.as_path()));

    app.closed_tabs.clear();
    app.dispatch_menu_action(MenuAction::CloseSavedTabs, root);
    assert_eq!(app.editor.tab_count(), 1);
    assert_eq!(app.editor.path.as_deref(), Some(c.as_path()));
    assert_eq!(reopen(&app), [b]);

    // #2072: Cmd+K Shift+X closes other tabs (plain Cmd+K X does not), and
    // the tab menu hint reflects ⌘K ⇧X unless overridden by a keymap binding.
    let (mut app, _tmp) = tabs_app_852(&["a.rs", "b.rs", "c.rs"]);
    app.editor.select(1);
    app.handle_key(key(KeyCode::Char('k'), KeyModifiers::SUPER))
        .unwrap();
    app.handle_key(key(KeyCode::Char('x'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(tab_names_852(&app.editor), ["a.rs", "b.rs", "c.rs"]);
    app.handle_key(key(KeyCode::Char('k'), KeyModifiers::SUPER))
        .unwrap();
    app.handle_key(key(KeyCode::Char('X'), KeyModifiers::SHIFT))
        .unwrap();
    assert_eq!(tab_names_852(&app.editor), ["b.rs"]);

    let menu = |app: &App| menu_hint(&MenuAction::CloseOtherTabs(0), &app.keymap).unwrap();
    assert_eq!(
        platform_shortcut_for(&MenuAction::CloseOtherTabs(0), true).as_deref(),
        Some("⌘K ⇧X")
    );
    assert!(menu(&app).contains('X'), "{}", menu(&app));
    app.keymap = crate::keymap::Keymap::from_json(
        r#"[{ "key": "ctrl+alt+o", "command": "close_other_editors" }]"#,
    );
    assert!(
        menu(&app).to_lowercase().contains('o') && !menu(&app).contains('X'),
        "{}",
        menu(&app)
    );
}

/// #862, #941: clean tabs and mirrored split copies close without asking;
/// Close on a dirty tab prompts; Close Others, Close to the Right, and Close
/// All (including across splits) keep dirty tabs open and report accurate
/// statuses without writing them or pushing them onto the reopen stack.
#[test]
fn unsaved_tab_close_prompts_and_batch_close_protection() {
    // Clean tab closes immediately with no prompt.
    {
        let tmp = tempfile::tempdir().unwrap();
        let mut clean = app_with_open_file(tmp.path(), "a.txt", "alpha\n");
        clean
            .handle_key(key(KeyCode::Char('w'), KeyModifiers::SUPER))
            .unwrap();
        assert_eq!(clean.pending_unsaved, None);
        assert_eq!(clean.editor.path, None);
        assert_eq!(clean.status, "Closed tab");
    }

    // Tab menu Close prompts; Close Others and Close All keep dirty tab open.
    {
        let tmp = tempfile::tempdir().unwrap();
        let (mut app, a) = app_with_unsaved_file(tmp.path());
        let b = tmp.path().join("b.txt");
        std::fs::write(&b, "bravo\n").unwrap();
        app.editor.open_pinned(&b).unwrap();
        let root = tmp.path().to_path_buf();

        app.dispatch_menu_action(MenuAction::CloseTab(0), root.clone());
        assert!(app.pending_unsaved.is_some());
        app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
            .unwrap();

        app.dispatch_menu_action(MenuAction::CloseOtherTabs(1), root.clone());
        assert_eq!(app.editor.tab_count(), 2);
        assert_eq!(app.status, "Kept 1 tab with unsaved changes open");
        assert!(app.closed_tabs.is_empty());

        app.dispatch_menu_action(MenuAction::CloseAllTabs, root);
        assert_eq!(app.editor.tab_count(), 1);
        assert_eq!(app.editor.path.as_deref(), Some(a.as_path()));
        assert!(app.editor.dirty);
        assert_eq!(app.status, "Closed 1 tab; kept 1 with unsaved changes open");
    }

    // #941: Close to the Right keeps dirty tab unwritten and counts it.
    {
        let tmp = tempfile::tempdir().unwrap();
        let mut right_app = app_with_open_file(tmp.path(), "a.txt", "alpha\n");
        let [b2, c2] = ["b.txt", "c.txt"].map(|f| tmp.path().join(f));
        for f in [&b2, &c2] {
            std::fs::write(f, "x\n").unwrap();
        }
        right_app.editor.open_pinned(&b2).unwrap();
        type_keys(&mut right_app, "y");
        right_app.editor.open_pinned(&c2).unwrap();
        right_app.dispatch_menu_action(MenuAction::CloseTabsToRight(0), tmp.path().to_path_buf());
        let open: Vec<_> = right_app
            .editor
            .editors
            .iter()
            .map(|e| e.path.clone())
            .collect();
        assert_eq!(open, [Some(tmp.path().join("a.txt")), Some(b2.clone())]);
        assert!(right_app.editor.editors[1].dirty);
        assert_eq!(std::fs::read_to_string(&b2).unwrap(), "x\n");
        let reopen: Vec<_> = right_app
            .closed_tabs
            .iter()
            .map(|t| t.path.clone())
            .collect();
        assert_eq!(reopen, [c2]);
        assert_eq!(
            right_app.status,
            "Closed 1 tab to the right; kept 1 with unsaved changes open"
        );
    }

    // Close All across a split folds the emptied group and promotes the dirty group.
    {
        let tmp = tempfile::tempdir().unwrap();
        let (mut split_app, sa) = app_with_unsaved_file(tmp.path());
        split_app.split_editor();
        assert!(split_app.editor_layout.is_split());
        split_app.dispatch_menu_action(MenuAction::CloseAllTabs, tmp.path().to_path_buf());
        assert!(!split_app.editor_layout.is_split());
        assert_eq!(split_app.editor.path.as_deref(), Some(sa.as_path()));
        assert!(split_app.editor.dirty);
    }

    // Mirrored dirty buffer in another split closes without asking.
    {
        let tmp = tempfile::tempdir().unwrap();
        let (mut mirror_app, _) = app_with_unsaved_file(tmp.path());
        let edited = mirror_app.editor.lines.clone();
        mirror_app.split_editor();
        mirror_app.editor.lines = edited.clone();
        mirror_app.editor.dirty = true;
        mirror_app
            .handle_key(key(KeyCode::Char('w'), KeyModifiers::SUPER))
            .unwrap();
        assert_eq!(mirror_app.pending_unsaved, None);
        assert!(!mirror_app.editor_layout.is_split());
        assert_eq!(mirror_app.editor.lines, edited);
        assert!(mirror_app.editor.dirty);
    }
}

/// #862 negative: `s` at a close prompt saves only the prompted tab (leaving
/// other dirty tabs untouched), and if tabs move before `d` arrives, nothing
/// is closed or discarded.
#[test]
fn unsaved_close_prompt_save_and_moved_tab_guard() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, a) = app_with_unsaved_file(tmp.path());
    let b = tmp.path().join("b.txt");
    std::fs::write(&b, "bravo\n").unwrap();
    app.editor.open_pinned(&b).unwrap();
    type_keys(&mut app, "y");
    app.editor.select(0);
    app.handle_key(key(KeyCode::Char('w'), KeyModifiers::SUPER))
        .unwrap();
    app.handle_key(key(KeyCode::Char('s'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "xalpha\n");
    assert_eq!(
        std::fs::read_to_string(&b).unwrap(),
        "bravo\n",
        "the other dirty tab is unwritten"
    );
    assert_eq!(app.editor.tab_count(), 1);
    assert_eq!(app.editor.path.as_deref(), Some(b.as_path()));
    assert!(app.editor.dirty);

    // Moved tab guard: reordering while prompt is pending rejects `d`.
    let tmp2 = tempfile::tempdir().unwrap();
    let (mut app2, a2) = app_with_unsaved_file(tmp2.path());
    let b2 = tmp2.path().join("b.txt");
    std::fs::write(&b2, "bravo\n").unwrap();
    app2.editor.open_pinned(&b2).unwrap();
    app2.editor.select(0);
    app2.handle_key(key(KeyCode::Char('w'), KeyModifiers::SUPER))
        .unwrap();
    assert!(matches!(
        app2.pending_unsaved,
        Some(UnsavedExit::CloseTab { idx: 0, .. })
    ));
    app2.editor.editors.swap(0, 1);
    app2.handle_key(key(KeyCode::Char('d'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app2.editor.tab_count(), 2, "nothing closed");
    assert!(app2.status.contains("moved"), "{}", app2.status);
    let a_tab = app2
        .editor
        .editors
        .iter()
        .find(|e| e.path.as_deref() == Some(a2.as_path()))
        .unwrap();
    assert!(a_tab.dirty && a_tab.lines[0] == "xalpha", "edits kept");
}

/// #862 review (security): discarding a dirty tab via `d` removes its text
/// from the hot-exit backup immediately (before any tick) while keeping
/// other dirty tabs backed up.
#[test]
fn discarding_unsaved_tab_updates_hot_exit_backup_selectively() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let (app, a) = app_with_unsaved_file(tmp.path());
    let mut app = with_hot_exit(app, cache.path());
    let b = tmp.path().join("b.txt");
    std::fs::write(&b, "bravo\n").unwrap();
    app.editor.open_pinned(&b).unwrap();
    type_keys(&mut app, "z");
    settle_hot_exit(&mut app);
    assert_eq!(hot_exit_texts_of(cache.path(), tmp.path(), &a).len(), 1);
    assert_eq!(hot_exit_texts_of(cache.path(), tmp.path(), &b).len(), 1);
    assert_eq!(app.editor.path.as_deref(), Some(b.as_path()));

    // Discard b.txt: b.txt leaves disk backup at once; a.txt stays backed up.
    app.handle_key(key(KeyCode::Char('w'), KeyModifiers::SUPER))
        .unwrap();
    app.handle_key(key(KeyCode::Char('d'), KeyModifiers::NONE))
        .unwrap();
    assert!(app.status.contains("without saving"), "{}", app.status);
    assert!(hot_exit_texts_of(cache.path(), tmp.path(), &b).is_empty());
    assert_eq!(hot_exit_texts_of(cache.path(), tmp.path(), &a).len(), 1);

    // Discard the remaining a.txt: its backup leaves disk at once too.
    app.handle_key(key(KeyCode::Char('w'), KeyModifiers::SUPER))
        .unwrap();
    app.handle_key(key(KeyCode::Char('d'), KeyModifiers::NONE))
        .unwrap();
    assert!(app.status.contains("without saving"), "{}", app.status);
    assert!(hot_exit_texts_of(cache.path(), tmp.path(), &a).is_empty());
}

/// #852: Cmd+K Shift+P promotes a preview tab (and matches `shortcut_for`),
/// typing `"keep open"` in the palette runs `View: Keep Editor`, and Cmd+K P
/// pins then unpins the active tab.
#[test]
fn cmd_k_pin_and_keep_open_chords_and_palette_alias() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let f = tmp.path().join("a.rs");
    std::fs::write(&f, "x").unwrap();
    app.editor.open_preview(&f).unwrap();
    let idx = app.editor.active_index();
    assert!(app.editor.is_preview(idx));
    app.handle_key(key(KeyCode::Char('k'), KeyModifiers::SUPER))
        .unwrap();
    app.handle_key(key(KeyCode::Char('P'), KeyModifiers::SHIFT))
        .unwrap();
    assert!(!app.editor.is_preview(app.editor.active_index()));
    assert_eq!(app.status, "Kept tab open");
    assert_eq!(shortcut_for(&MenuAction::KeepTabOpen(0)), Some("⌘K ⇧P"));

    // Cmd+K P pins then unpins.
    app.handle_key(key(KeyCode::Char('k'), KeyModifiers::SUPER))
        .unwrap();
    app.handle_key(key(KeyCode::Char('p'), KeyModifiers::NONE))
        .unwrap();
    assert!(app.editor.is_pinned(app.editor.active_index()));
    app.handle_key(key(KeyCode::Char('k'), KeyModifiers::SUPER))
        .unwrap();
    app.handle_key(key(KeyCode::Char('p'), KeyModifiers::NONE))
        .unwrap();
    assert!(!app.editor.is_pinned(app.editor.active_index()));

    // Palette alias "keep open" runs View: Keep Editor on a preview tab.
    let (mut pal_app, pal_tmp) = tabs_app_852(&["a.rs"]);
    let p = pal_tmp.path().join("p.rs");
    std::fs::write(&p, "x\n").unwrap();
    pal_app.editor.open_preview(&p).unwrap();
    let ran = run_palette_top_match(&mut pal_app, "keep open");
    assert_eq!(ran.as_deref(), Some("View: Keep Editor"));
    assert!(!pal_app.editor.preview);
}

/// #852 (comment 3) guard: each close / pin / keep row of the tab menu
/// names the palette command that does its job on the active tab, and the
/// command leaves every group's tabs, the status line and the reopen stack
/// exactly as a click on the row does, whether the tab is plain, pinned or
/// a preview, beside an unsaved tab and another split group.
#[test]
fn every_tab_menu_close_pin_and_keep_row_has_a_palette_command_that_does_the_same() {
    use crate::widgets::command_palette::Command;
    fn command_id(label: &str, action: &MenuAction) -> Option<&'static str> {
        match action {
            MenuAction::CloseOtherTabs(_) => Some("close_other_editors"),
            MenuAction::CloseTabsToRight(_) => Some("close_editors_to_the_right"),
            MenuAction::CloseSavedTabs => Some("close_saved_editors"),
            MenuAction::CloseAllTabs => Some("close_all_editors"),
            MenuAction::KeepTabOpen(_) => Some("keep_editor"),
            MenuAction::ToggleTabPin(_) if label == "Pin" => Some("pin_editor"),
            MenuAction::ToggleTabPin(_) => Some("unpin_editor"),
            _ => None,
        }
    }
    let mut covered: Vec<&str> = Vec::new();
    for active in ["c.rs", "b.rs", "p.rs"] {
        let (app, _tmp) = split_tabs_app_852(active);
        let idx = app.editor.active_index();
        let path = app.editor.tab_path(idx);
        let items = build_tab_context_menu_items(
            idx,
            app.editor.tab_count(),
            app.editor_layout.is_split(),
            path.as_deref(),
            false,
            app.editor.is_preview(idx),
            app.editor.is_pinned(idx),
        );
        for (label, action) in items.into_iter().filter_map(|e| match e {
            MenuEntry::Item { label, action } => Some((label, action)),
            _ => None,
        }) {
            let Some(id) = command_id(&label, &action) else {
                continue;
            };
            let cmd = Command::from_id(id).unwrap_or_else(|| {
                panic!("the tab menu's {label:?} (on {active}) has no palette command {id:?}")
            });
            let (mut by_click, tmp_click) = split_tabs_app_852(active);
            let (mut by_palette, _tmp_palette) = split_tabs_app_852(active);
            by_click.dispatch_menu_action(action.clone(), tmp_click.path().to_path_buf());
            by_palette.run_command(cmd);
            assert_eq!(
                tabs_snapshot_852(&by_palette),
                tabs_snapshot_852(&by_click),
                "{cmd:?} on {active} must do what the tab menu's {label:?} does"
            );
            covered.push(id);
        }
    }
    for id in [
        "close_other_editors",
        "close_editors_to_the_right",
        "close_saved_editors",
        "close_all_editors",
        "pin_editor",
        "unpin_editor",
        "keep_editor",
    ] {
        assert!(
            covered.contains(&id),
            "{id} was never compared: {covered:?}"
        );
    }
}

/// #852 (comment 3) negative: tab commands with no editor open refuse cleanly
/// without pinning the welcome placeholder, and Pin / Unpin / Keep Editor
/// are idempotent (never toggling the opposite state).
#[test]
fn tab_pin_unpin_keep_and_close_edge_guards() {
    // Blank welcome screen: nothing pinned, accurate status messages.
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.keymap =
        crate::keymap::Keymap::from_json(r#"[{ "key": "ctrl+alt+u", "command": "unpin_editor" }]"#);
    assert!(app.editor.is_blank_initial());
    for (title, status) in [
        ("View: Pin Editor", "No editor is open"),
        ("View: Keep Editor", "No editor is open"),
        (
            "View: Close Other Editors in Group",
            "No other tabs to close",
        ),
        (
            "View: Close Editors to the Right in Group",
            "No tabs to the right to close",
        ),
    ] {
        let ran = run_palette_top_match(&mut app, title);
        assert_eq!(ran.as_deref(), Some(title));
        assert_eq!(app.status, status, "{title}");
        assert!(app.editor.is_blank_initial(), "{title}");
        assert!(!app.editor.pinned, "{title}");
    }
    app.handle_key(key(
        KeyCode::Char('u'),
        KeyModifiers::CONTROL | KeyModifiers::ALT,
    ))
    .unwrap();
    assert_eq!(app.status, "No editor is open");
    app.handle_key(key(KeyCode::Char('k'), KeyModifiers::SUPER))
        .unwrap();
    app.handle_key(key(KeyCode::Char('p'), KeyModifiers::NONE))
        .unwrap();
    assert!(!app.editor.pinned);
    assert_eq!(app.status, "No editor is open");

    // Pin / Unpin / Keep Editor never toggle the opposite state.
    let (mut app, _tmp) = tabs_app_852(&["a.rs", "b.rs", "c.rs"]);
    app.keymap = crate::keymap::Keymap::from_json(
        r#"[
            { "key": "ctrl+alt+p", "command": "pin_editor" },
            { "key": "ctrl+alt+u", "command": "unpin_editor" },
            { "key": "ctrl+alt+k", "command": "keep_editor" }
        ]"#,
    );
    let chord = |app: &mut App, c: char| {
        app.handle_key(key(
            KeyCode::Char(c),
            KeyModifiers::CONTROL | KeyModifiers::ALT,
        ))
        .unwrap();
    };
    chord(&mut app, 'u');
    assert!(!app.editor.pinned);
    assert_eq!(tab_names_852(&app.editor), ["a.rs", "b.rs", "c.rs"]);
    assert_eq!(app.status, "Tab is not pinned");
    chord(&mut app, 'p');
    assert!(app.editor.pinned);
    chord(&mut app, 'p');
    assert!(app.editor.pinned, "second Pin does not unpin");
    assert_eq!(tab_names_852(&app.editor), ["c.rs", "a.rs", "b.rs"]);
    assert_eq!(app.status, "Tab is already pinned");
    chord(&mut app, 'k');
    assert!(!app.editor.preview && app.editor.pinned);
    assert_eq!(app.status, "Tab is already kept open");
}

/// Editor split creation across all four directions + `split_in_group`,
/// 3-leaf grid geometry and overlay slot-0 resolution to the active group,
/// blank-buffer refusal, and Super-only `Cmd+\` guard off Termux.
#[test]
fn split_editor_directions_grid_geometry_and_guards() {
    use editor_layout::SplitDir;

    // Off Termux, Cmd+\ splits while Ctrl+\ stays SIGQUIT.
    assert!(is_editor_split_key(key(
        KeyCode::Char('\\'),
        KeyModifiers::SUPER
    )));
    assert!(!is_editor_split_key(key(
        KeyCode::Char('\\'),
        KeyModifiers::CONTROL
    )));

    // Blank unsaved buffer refuses to split.
    let tmp = tempfile::tempdir().unwrap();
    {
        let mut blank = App::new(tmp.path().to_path_buf()).unwrap();
        blank.focus_pane(Pane::Editor);
        blank.split_editor();
        assert!(!blank.editor_layout.is_split());
    }

    // Default split_editor duplicates file & cursor into focused right group.
    let path = tmp.path().join("a.txt");
    {
        let mut app = app_with_open_file(tmp.path(), "a.txt", "hello\nworld\nthere");
        app.editor.cursor_row = 2;
        app.split_editor();
        assert!(app.editor_layout.is_split());
        assert_eq!(app.editor_layout.active_dfs_index(), 1);
        assert_eq!(app.editor.path.as_deref(), Some(path.as_path()));
        assert_eq!(app.editor.cursor_row, 2);
        assert_eq!(app.editor.tab_count(), 1);
        let groups: Vec<_> = app.editor_layout.inactive_groups().collect();
        assert_eq!(groups[0].path.as_deref(), Some(path.as_path()));
    }

    // Directional splits (Down, Up, Left) + stacked seam + split_in_group.
    for (label, dir, after, want_dfs) in [
        ("Split Down", SplitDir::Vertical, true, 1),
        ("Split Up", SplitDir::Vertical, false, 0),
        ("Split Left", SplitDir::Horizontal, false, 0),
    ] {
        let mut d_app = app_with_open_file(tmp.path(), "a.txt", "hello\nworld");
        d_app.split_editor_dir(dir, after);
        assert_eq!(d_app.editor_layout.root_split_dir(), Some(dir), "{label}");
        assert_eq!(d_app.editor_layout.active_dfs_index(), want_dfs, "{label}");
        if dir == SplitDir::Vertical && after {
            let area = Rect::new(0, 0, 80, 24);
            let rects = d_app.editor_layout.leaf_rects(area, 10);
            assert_eq!(rects.len(), 2);
            assert_eq!(rects[0].x, rects[1].x);
            assert!(rects[0].y < rects[1].y);
            assert_eq!(rects[0].height + rects[1].height, area.height);
        }
    }

    {
        let mut ig_app = app_with_open_file(tmp.path(), "a.txt", "A");
        ig_app.split_in_group();
        assert_eq!(ig_app.editor_layout.leaf_count(), 2);
        assert_eq!(ig_app.editor.path.as_deref(), Some(path.as_path()));
        assert_eq!(
            ig_app
                .editor_layout
                .inactive_groups()
                .next()
                .unwrap()
                .path
                .as_deref(),
            Some(path.as_path())
        );
    }

    // Split Right then Split Down builds a 3-group grid whose overlay slot 0
    // resolves to the active group (and slot 1 is dark).
    {
        let mut grid = app_with_open_file(tmp.path(), "a.txt", "hello");
        grid.split_editor_dir(SplitDir::Horizontal, true);
        grid.split_editor_dir(SplitDir::Vertical, true);
        assert_eq!(grid.editor_layout.leaf_count(), 3);
        assert_eq!(grid.editor_layout.active_dfs_index(), 2);
        let rects = grid.editor_layout.leaf_rects(Rect::new(0, 0, 100, 40), 10);
        assert_eq!(
            rects,
            [
                Rect::new(0, 0, 50, 40),
                Rect::new(50, 0, 50, 20),
                Rect::new(50, 20, 50, 20),
            ]
        );
        let b = tmp.path().join("b.txt");
        std::fs::write(&b, "B").unwrap();
        grid.editor.open_pinned(&b).unwrap();
        assert_eq!(
            grid.group_on_side(0).and_then(|g| g.path.as_deref()),
            Some(b.as_path()),
            "slot 0 resolves to the active group in a 3+ grid"
        );
        assert!(grid.group_on_side(1).is_none());
    }
}

/// #1020: Split Editor shares one live buffer across panes — unsaved edits
/// appear in the new split immediately, edits in either pane mirror to the
/// other, saving one clears the dirty flag and disk stamp on both (no
/// self-inflicted disk conflict), and closing one split preserves the edits in
/// the surviving pane.
#[test]
fn split_editor_shares_unsaved_edits_syncs_typing_and_avoids_save_conflict() {
    let tmp = tempfile::tempdir().unwrap();
    let app_py = tmp.path().join("app.py");
    std::fs::write(
        &app_py,
        "def total(items):\n    s = 0\n    for i in items:\n        s += i\n    return s\n",
    )
    .unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.auto_save = false;
    app.auto_save_on_focus_change = false;
    app.format_on_save = false;
    app.editor.open_pinned(&app_py).unwrap();
    app.focus_pane(Pane::Editor);

    // 1. Append an unsaved draft on line 2 before splitting.
    app.editor.cursor_row = 1;
    app.editor.cursor_col = app.editor.lines[1].chars().count();
    type_keys(&mut app, "  # unsaved draft");
    assert!(app.editor.dirty);

    // 2. Split Editor: right pane must immediately show the unsaved draft.
    app.split_editor();
    assert!(app.editor.dirty, "split pane inherits dirty state");
    assert_eq!(app.editor.lines[1], "    s = 0  # unsaved draft");

    // 3. Edit line 5 in the right pane: left pane must immediately mirror it.
    app.editor.cursor_row = 4;
    app.editor.cursor_col = app.editor.lines[4].chars().count();
    type_keys(&mut app, "  # edited on the right");
    let left_lines = app
        .editor_layout
        .inactive_groups()
        .next()
        .unwrap()
        .lines
        .clone();
    assert_eq!(left_lines[1], "    s = 0  # unsaved draft");
    assert_eq!(left_lines[4], "    return s  # edited on the right");

    // 4. Save in the right pane: writes both edits and marks both panes clean.
    app.save();
    let on_disk = std::fs::read_to_string(&app_py).unwrap();
    assert!(on_disk.contains("# unsaved draft"));
    assert!(on_disk.contains("# edited on the right"));
    assert!(!app.editor.dirty);
    assert!(
        !app.editor_layout.inactive_groups().next().unwrap().dirty,
        "saving one split marks the sibling clean too"
    );

    // 5. Switch to the left pane and save (and edit + save): no disk conflict!
    app.focus_editor_group(true);
    app.save();
    assert!(
        !app.status.contains("changed on disk"),
        "left pane must not conflict with right pane's save: {}",
        app.status
    );
    app.editor.cursor_row = 0;
    app.editor.cursor_col = 0;
    type_keys(&mut app, "# header");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    app.save();
    assert!(
        !app.status.contains("changed on disk"),
        "follow-up save on left pane must succeed cleanly: {}",
        app.status
    );
    assert!(
        std::fs::read_to_string(&app_py)
            .unwrap()
            .starts_with("# header\n")
    );
}

/// Undo in either view continues the previous view's history. Cursor and
/// scroll position stay local during typing in a different view.
#[test]
fn split_undo_redo_crosses_groups_without_moving_the_other_caret() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "demo.txt", "first\nmiddle\nlast\n");
    app.auto_save = false;
    app.auto_save_on_focus_change = false;
    app.focus_pane(Pane::Editor);
    type_keys(&mut app, "A");
    app.editor.scroll = 1;
    app.split_editor();
    app.editor.cursor_row = 2;
    app.editor.cursor_col = 4;
    type_keys(&mut app, "B");
    let other = app.editor_layout.inactive_groups().next().unwrap();
    assert_eq!((other.cursor_row, other.cursor_col), (0, 1));
    assert_eq!(other.scroll, 1);
    assert_eq!(other.lines, ["Afirst", "middle", "lastB"]);
    app.focus_editor_group(true);
    let undo = key(KeyCode::Char('z'), KeyModifiers::SUPER);
    let redo = key(
        KeyCode::Char('z'),
        KeyModifiers::SUPER | KeyModifiers::SHIFT,
    );
    app.handle_key(undo).unwrap();
    assert_eq!(app.editor.lines, ["Afirst", "middle", "last"]);
    app.focus_editor_group(false);
    app.handle_key(undo).unwrap();
    assert_eq!(app.editor.lines, ["first", "middle", "last"]);
    assert_eq!(app.unsaved_count(), 0);
    app.focus_editor_group(true);
    app.handle_key(redo).unwrap();
    assert_eq!(app.editor.lines, ["Afirst", "middle", "last"]);
    app.focus_editor_group(false);
    app.handle_key(redo).unwrap();
    assert_eq!(app.editor.lines, ["Afirst", "middle", "lastB"]);
    assert_eq!(app.unsaved_count(), 1);
    assert!(!app.sync_symbol_views(), "idle sync does no work");
    // A further split must first pick up an edit between ticks.
    app.editor.insert_char('C');
    app.split_editor();
    assert_eq!(app.editor_layout.leaf_count(), 3);
    assert!(
        app.editor_layout
            .inactive_groups()
            .all(|g| g.lines == app.editor.lines)
    );
}

/// A split carries the unsaved file's original stamp even if a different
/// process already changed the copy on disk. A new file gets the same guard.
#[test]
fn split_inherits_disk_conflict_guard_and_pending_new_file() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("demo.txt");
    for new in [false, true] {
        if new {
            std::fs::remove_file(&file).unwrap();
        } else {
            std::fs::write(&file, "original").unwrap();
        }
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.editor.open_new_pinned(&file).unwrap();
        app.focus_pane(Pane::Editor);
        type_keys(&mut app, "edit");
        std::fs::write(&file, "another program wrote here").unwrap();
        app.split_editor();
        assert!(app.editor.dirty);
        assert!(app.editor.disk_changed_externally());
        app.save();
        assert!(app.force_save_armed, "{}", app.status);
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "another program wrote here"
        );
        assert!(app.editor_layout.inactive_groups().next().unwrap().dirty);
    }
}

/// An EOL edit changes the bytes to save without moving the edit counter.
#[test]
fn split_shares_bom_line_endings_and_save_point() {
    use crate::widgets::editor::LineEnding;
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("demo.txt");
    std::fs::write(&file, "\u{feff}one\ntwo").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&file).unwrap();
    app.split_editor();
    app.dispatch_menu_action(
        MenuAction::SetLineEnding(LineEnding::Crlf),
        tmp.path().to_path_buf(),
    );
    app.focus_editor_group(true);
    assert!(app.editor.dirty);
    assert_eq!(app.editor.eol, LineEnding::Crlf);
    app.save_all();
    assert_eq!(
        std::fs::read(&file).unwrap(),
        "\u{feff}one\r\ntwo".as_bytes()
    );
    assert_eq!(app.unsaved_count(), 0);
    assert!(
        !app.editor_layout
            .inactive_groups()
            .next()
            .unwrap()
            .disk_changed_externally()
    );
}

/// Splitting a CRLF file or pinning a line ending from the status bar keeps
/// `detected_eol` and `eol_override` in sync across split panes, so a save or
/// `.editorconfig` refresh in a sibling pane never silently reverts the EOL.
#[test]
fn split_preserves_detected_eol_and_manual_override_across_editorconfig_refresh() {
    use crate::widgets::editor::LineEnding;
    let tmp = tempfile::tempdir().unwrap();

    // 1. Splitting an existing CRLF file and saving from the new split pane
    // must keep CRLF on disk instead of reverting to Editor::default()'s LF.
    let crlf_file = tmp.path().join("crlf.txt");
    std::fs::write(&crlf_file, "alpha\r\nbeta").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&crlf_file).unwrap();
    app.focus_pane(Pane::Editor);
    app.split_editor();
    type_keys(&mut app, "!");
    app.save();
    assert_eq!(std::fs::read(&crlf_file).unwrap(), b"!alpha\r\nbeta");

    // 2. Pinning LF from the status bar on an already-LF file in one split
    // propagates `eol_override` to the sibling so a subsequent `.editorconfig`
    // setting `end_of_line = crlf` does not flip the sibling pane.
    let lf_file = tmp.path().join("lf.txt");
    std::fs::write(&lf_file, "one\ntwo").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&lf_file).unwrap();
    app.split_editor();
    app.dispatch_menu_action(
        MenuAction::SetLineEnding(LineEnding::Lf),
        tmp.path().to_path_buf(),
    );
    app.focus_editor_group(true);
    std::fs::write(
        tmp.path().join(".editorconfig"),
        "[*]\nend_of_line = crlf\n",
    )
    .unwrap();
    app.refresh_open_tabs_editorconfig();
    assert_eq!(app.editor.eol, LineEnding::Lf);
    type_keys(&mut app, "x");
    app.save();
    assert_eq!(std::fs::read(&lf_file).unwrap(), b"xone\ntwo");
}

/// #1020: editing in a split pane and closing that pane with Cmd+W keeps the
/// edits alive in the surviving pane instead of dropping them, and only prompts
/// when closing the last surviving view.
#[test]
fn closing_an_edited_split_pane_preserves_edits_in_the_surviving_pane() {
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("notes.txt");
    std::fs::write(&f, "hello\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.auto_save = false;
    app.auto_save_on_focus_change = false;
    app.editor.open_pinned(&f).unwrap();
    app.focus_pane(Pane::Editor);
    app.split_editor();

    // Edit in the focused (right) split, then close it with Cmd+W.
    type_keys(&mut app, "draft ");
    app.handle_key(key(KeyCode::Char('w'), KeyModifiers::SUPER))
        .unwrap();
    assert!(
        app.pending_unsaved.is_none(),
        "closing one of two mirrored views does not prompt because the other view holds the edits"
    );
    assert!(
        !app.editor_layout.is_split(),
        "split collapsed to surviving left pane"
    );
    assert!(app.editor.dirty, "surviving pane stays dirty");
    assert_eq!(app.editor.lines[0], "draft hello");

    // Closing the LAST view of the dirty file now prompts.
    app.handle_key(key(KeyCode::Char('w'), KeyModifiers::SUPER))
        .unwrap();
    assert!(
        app.pending_unsaved.is_some(),
        "closing the last view with unsaved edits prompts"
    );
}

/// #1020: opening an already-dirty file in another split group via `open_at`
/// shares the live unsaved buffer instead of replacing it with disk text.
#[test]
fn opening_a_dirty_file_in_another_group_shares_the_unsaved_buffer() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.txt");
    let b = tmp.path().join("b.txt");
    std::fs::write(&a, "original\n").unwrap();
    std::fs::write(&b, "other\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.auto_save = false;
    app.auto_save_on_focus_change = false;
    app.editor.open_pinned(&a).unwrap();
    app.focus_pane(Pane::Editor);
    app.split_editor();
    app.editor.open_preview(&b).unwrap();
    assert!(app.editor.find_buffer_tab(&a).is_none());

    // Edit a.txt in the left group while right group holds b.txt.
    app.focus_editor_group(true);
    type_keys(&mut app, "LIVE ");
    assert_eq!(app.editor.lines[0], "LIVE original");

    // Focus right group and open a.txt there: must show "LIVE original", not
    // overwrite left with stale disk "original".
    app.focus_editor_group(false);
    app.open_at(&a, 0, 0).unwrap();
    assert_eq!(app.editor.lines[0], "LIVE original");
    assert!(app.editor.dirty);
    let left = app.editor_layout.inactive_groups().next().unwrap();
    assert_eq!(left.lines[0], "LIVE original");
    assert!(left.dirty);
}

/// #1020 review fixes: undoing back to a clean snapshot restores provenance in
/// sibling splits, `reopen_with_encoding` invalidates sibling undo history so
/// old decodings cannot be undone back in, and moving a dirty merge editor over
/// a plain-text sibling with identical lines stays a `Clash` instead of dropping
/// merge state.
#[test]
fn split_sync_handles_clean_provenance_reopen_encoding_and_merge_clash() {
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("sample.txt");
    // Latin-1 bytes: "café"
    std::fs::write(&f, b"caf\xe9\n").unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.auto_save = false;
    app.auto_save_on_focus_change = false;
    app.format_on_save = false;
    app.editor.open_pinned(&f).unwrap();
    app.focus_pane(Pane::Editor);
    app.split_editor();

    // 1. Edit in right pane (attributing line 0 to Navigator), sync to sibling,
    // then undo back to clean: sibling must also drop the undone attribution.
    app.editor.cursor_row = 0;
    app.editor.cursor_col = 0;
    app.editor
        .insert_str_as("X", crate::provenance::Seat::Navigator);
    app.sync_symbol_views();
    assert!(app.editor.dirty);
    let sibling_seat_dirty = app
        .editor_layout
        .inactive_groups()
        .next()
        .unwrap()
        .provenance
        .seat(0)
        .cloned();
    assert_eq!(sibling_seat_dirty, Some(crate::provenance::Seat::Navigator));
    app.editor.undo();
    app.sync_symbol_views();
    assert!(!app.editor.dirty);
    let sibling_after_undo = app.editor_layout.inactive_groups().next().unwrap();
    assert!(!sibling_after_undo.dirty);
    assert_eq!(
        sibling_after_undo.provenance.seat(0),
        None,
        "sibling provenance must mirror clean undo state"
    );

    // 2. Reopen with WINDOWS_1252 in right pane after an edit/undo cycle so
    // both panes have history; sibling's stacks must clear on sync.
    type_keys(&mut app, "Y");
    app.editor.undo();
    app.sync_symbol_views();
    app.editor
        .reopen_with_encoding(encoding_rs::WINDOWS_1252)
        .unwrap();
    app.sync_symbol_views();
    assert_eq!(app.editor.lines[0], "caf\u{00e9}");
    app.focus_editor_group(true);
    assert_eq!(app.editor.lines[0], "caf\u{00e9}");
    assert!(
        !app.editor.undo(),
        "sibling undo must not resurrect pre-reopen decoding"
    );
    app.sync_symbol_views();
    assert_eq!(app.editor.lines[0], "caf\u{00e9}");

    // 3. A dirty merge editor with the same text as a plain-text sibling must
    // still report Clash (never Twin), preserving merge-specific state.
    let conflict = tmp.path().join("conflict.txt");
    std::fs::write(&conflict, "").unwrap();
    let mut plain_group = crate::widgets::editor::EditorTabs::default();
    plain_group.open_pinned(&conflict).unwrap();
    plain_group.editors[0].dirty = true;

    let mut merge_ed = crate::widgets::editor::Editor::new();
    merge_ed.open(&conflict).unwrap();
    merge_ed.dirty = true;
    let (mut merge_view, _) = crate::merge_editor::MergeView::new(
        vec![String::from("a")],
        vec![],
        vec![String::from("a")],
        false,
    );
    merge_view.deleted = Some(crate::merge_editor::CheckSide::Current);
    merge_ed.merge = Some(merge_view);
    assert!(merge_ed.same_document(&plain_group.editors[0]));
    assert!(matches!(
        plain_group.landing_for(&merge_ed),
        crate::widgets::editor::MoveLanding::Clash(0)
    ));
}

/// #843, #1635: focusing left/right without a split is a no-op; opening a
/// preview in a split replaces the duplicate in place; group focus swaps
/// symmetrically without recording a Go Back location; closing the last tab
/// collapses the split.
#[test]
fn split_focus_preview_replacement_collapse_and_nav_history() {
    use crate::widgets::command_palette::Command;

    // #843: without a split, focus-group commands change nothing.
    let tmp = tempfile::tempdir().unwrap();
    let mut solo = app_with_open_file(tmp.path(), "a.txt", "only");
    solo.focus_pane(Pane::Tree);
    for cmd in [
        Command::FocusLeftEditorGroup,
        Command::FocusRightEditorGroup,
    ] {
        solo.run_command(cmd);
        assert!(solo.focus == Pane::Tree, "{cmd:?}");
        assert!(!solo.editor_layout.is_split());
    }

    // Preview replacement, symmetric focus swap, no nav history (#1635), collapse.
    let (_nav_tmp, mut app, a, b) = nav_switch_fixture();
    app.split_editor();
    assert_eq!(app.editor_layout.active_dfs_index(), 1);
    assert_eq!(app.editor.tab_count(), 1);

    // Opening b.txt as preview replaces the duplicate in place.
    app.editor.open_preview(&b).unwrap();
    assert_eq!(app.editor.tab_count(), 1);
    assert_eq!(app.editor.path.as_deref(), Some(b.as_path()));
    let left = app.editor_layout.inactive_groups().next().unwrap();
    assert_eq!(left.tab_count(), 1);
    assert_eq!(left.path.as_deref(), Some(a.as_path()));

    // Cmd+Alt+Left moves focus to left group without recording a Go Back entry.
    let changes = app.nav.changes();
    app.handle_key(key(KeyCode::Left, KeyModifiers::SUPER | KeyModifiers::ALT))
        .unwrap();
    assert_eq!(app.editor_layout.active_dfs_index(), 0);
    assert_eq!(app.editor.path.as_deref(), Some(a.as_path()));
    assert!(
        app.editor.focused && !app.editor_layout.inactive_groups().next().unwrap().focused,
        "only focused group lights up"
    );
    assert_eq!(app.nav.changes(), changes, "no nav history recorded");

    // Focus back right symmetrically, then Cmd+W collapses the split.
    app.focus_editor_group(false);
    assert_eq!(app.editor_layout.active_dfs_index(), 1);
    assert_eq!(app.editor.path.as_deref(), Some(b.as_path()));
    app.handle_key(key(KeyCode::Char('w'), KeyModifiers::SUPER))
        .unwrap();
    assert!(!app.editor_layout.is_split());
    assert_eq!(app.editor_layout.active_dfs_index(), 0);
    assert!(app.editor_seams.is_empty());
}

/// Moving an active editor across groups creates a new group when there is
/// no neighbor, relocates into an existing neighbor and collapses an emptied
/// source group, and works identically via `MoveEditorToNextGroup` /
/// `MoveEditorToPreviousGroup`.
#[test]
fn move_active_editor_between_groups_creates_and_collapses() {
    use crate::widgets::command_palette::Command;

    // Move right with no neighbor creates a new group; move left collapses it.
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "a.txt", "A");
    let a = tmp.path().join("a.txt");
    let b = tmp.path().join("b.txt");
    std::fs::write(&b, "B").unwrap();
    app.editor.open_pinned(&b).unwrap();
    app.move_active_editor(editor_layout::Dir::Right);
    assert_eq!(app.editor_layout.leaf_count(), 2);
    assert_eq!(app.editor.path.as_deref(), Some(b.as_path()));
    let groups: Vec<_> = app.editor_layout.inactive_groups().collect();
    assert!(
        groups[0]
            .iter_tabs()
            .all(|e| e.path.as_deref() != Some(b.as_path())),
        "source group no longer holds b.txt"
    );

    app.move_active_editor(editor_layout::Dir::Left);
    assert_eq!(app.editor_layout.leaf_count(), 1, "emptied right collapses");
    let paths: Vec<_> = app
        .editor
        .iter_tabs()
        .filter_map(|e| e.path.clone())
        .collect();
    assert!(paths.contains(&a) && paths.contains(&b), "{paths:?}");

    // Palette MoveEditorToNextGroup / MoveEditorToPreviousGroup round-trip.
    let (mut app2, tmp2) = three_tab_app_1565();
    let c = tmp2.path().join("c.py");
    app2.run_command(Command::MoveEditorToNextGroup);
    assert_eq!(app2.editor_layout.leaf_count(), 2);
    assert_eq!(app2.editor_layout.active_dfs_index(), 1);
    assert_eq!(app2.editor.path.as_deref(), Some(c.as_path()));
    assert_eq!(
        tab_names_852(app2.editor_layout.inactive_groups().next().unwrap()),
        ["a.py", "b.py"]
    );
    app2.run_command(Command::MoveEditorToPreviousGroup);
    assert_eq!(app2.editor_layout.leaf_count(), 1);
    assert_eq!(tab_names_852(&app2.editor), ["a.py", "b.py", "c.py"]);
    assert_eq!(active_name_1565(&app2), "c.py");
}

/// The wheel over a background group that has not painted since the split
/// still finds it: the geometric fallback splits the whole editor area, not
/// the focused group's own share of it, which put every other group's rect
/// inside that share and missed the pointer.
#[test]
fn the_wheel_finds_a_background_group_from_the_whole_editor_area() {
    let tmp = tempfile::tempdir().unwrap();
    let body: String = (1..=200).map(|n| format!("line {n}\n")).collect();
    let mut app = app_with_open_file(tmp.path(), "a.txt", &body);
    app.split_editor();
    assert!(app.editor_layout.is_split());
    let whole = Rect {
        x: 0,
        y: 0,
        width: 100,
        height: 30,
    };
    let rects = app.editor_layout.leaf_rects(whole, EDITOR_SPLIT_MIN);
    let active = app.editor_layout.active_dfs_index();
    let other = rects
        .iter()
        .enumerate()
        .find(|&(i, _)| i != active)
        .map(|(_, r)| *r)
        .unwrap();
    app.editor_layout_area = whole;
    app.editor.last_full_area = rects[active];
    {
        let mut groups = app.editor_layout.inactive_groups_mut().collect::<Vec<_>>();
        groups[0].last_full_area = Rect::default();
        groups[0].active_editor_mut().last_inner = Rect {
            height: 20,
            ..other
        };
    }
    let (col, row) = (other.x + other.width / 2, other.y + other.height / 2);
    assert!(app.scroll_inactive_group_at(col, row, 3));
    assert_eq!(
        app.editor_layout.inactive_groups().next().unwrap().scroll,
        3
    );
}

/// A wheel burst over a PDF in a background split steps one page, as it does
/// in the focused group (#2824, #2892).
#[test]
fn a_wheel_burst_over_a_background_split_pdf_steps_one_page() {
    require_pdf_backend();
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("doc.pdf");
    write_three_page_pdf(&path);
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&path).unwrap();
    app.split_editor();
    assert!(app.editor_layout.is_split());
    let area = Rect {
        x: 0,
        y: 0,
        width: 50,
        height: 30,
    };
    app.editor_layout
        .inactive_groups_mut()
        .next()
        .unwrap()
        .last_full_area = area;
    let page = |app: &mut App| {
        settle_pdf(app);
        app.editor_layout
            .inactive_groups()
            .next()
            .unwrap()
            .image
            .as_ref()
            .and_then(|i| i.pdf.as_ref())
            .expect("the background group shows the PDF")
            .current_page
    };
    assert_eq!(page(&mut app), 1);
    assert!(app.scroll_inactive_group_at(10, 10, 3));
    assert_eq!(page(&mut app), 2, "one tick steps one page");
    assert!(app.scroll_inactive_group_at(10, 10, -3));
    assert_eq!(page(&mut app), 1, "a reversal turns back a page");
    assert!(app.scroll_inactive_group_at(10, 10, 3));
    assert!(app.scroll_inactive_group_at(10, 10, 3));
    assert_eq!(page(&mut app), 2, "same-direction burst steps one page");
}

/// `a.rs`, `b.rs`, `c.rs` open, split right so both groups show `c.rs`, and
/// the keys back on the left group with all three tabs (#2745).
fn twin_groups(root: &std::path::Path) -> App {
    let names = ["a.rs", "b.rs", "c.rs"];
    for name in names {
        std::fs::write(root.join(name), "fn main() {}\n").unwrap();
    }
    let mut app = App::new(root.to_path_buf()).unwrap();
    app.auto_save = false;
    app.auto_save_on_focus_change = false;
    for name in names {
        app.editor.open_pinned(&root.join(name)).unwrap();
    }
    app.focus_pane(Pane::Editor);
    app.split_editor();
    app.focus_editor_group(true);
    app
}

/// The focused group's tabs, then the other group's.
fn two_groups(app: &App) -> (Vec<String>, Vec<String>) {
    let other = app
        .editor_layout
        .inactive_groups()
        .next()
        .map(|g| g.tab_display_labels())
        .unwrap_or_default();
    (app.editor.tab_display_labels(), other)
}

/// #2745: moving a tab into a group that already holds the same file lands
/// on that tab without duplicating it, prefers dirty text or dirty line
/// endings over a clean copy in either direction, and refuses when both
/// copies hold different unsaved edits.
#[test]
fn moving_duplicate_tab_into_group_merges_or_refuses_dirty_state() {
    use crate::widgets::command_palette::Command;
    use crate::widgets::editor::LineEnding;

    // Clean -> clean (both menu Move Right and palette MoveEditorToNextGroup).
    for by_menu in [true, false] {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = twin_groups(tmp.path());
        if by_menu {
            app.dispatch_menu_action(MenuAction::MoveEditorRight, tmp.path().to_path_buf());
        } else {
            app.run_command(Command::MoveEditorToNextGroup);
        }
        assert_eq!(
            two_groups(&app),
            (
                vec!["c.rs".to_string()],
                vec!["a.rs".to_string(), "b.rs".to_string()]
            ),
            "by_menu={by_menu}"
        );
        assert_eq!(
            app.editor.path.as_deref(),
            Some(tmp.path().join("c.rs").as_path())
        );
    }

    // Dirty text -> clean: moved copy's edits take over.
    {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = twin_groups(tmp.path());
        type_keys(&mut app, "z");
        app.dispatch_menu_action(MenuAction::MoveEditorRight, tmp.path().to_path_buf());
        assert_eq!(two_groups(&app).0, ["● c.rs"]);
        assert!(app.editor.dirty);
        assert_eq!(app.editor.lines[0], "zfn main() {}");
    }

    // Clean -> dirty text: target's edits stay.
    {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = twin_groups(tmp.path());
        app.focus_editor_group(false);
        type_keys(&mut app, "y");
        app.focus_editor_group(true);
        app.dispatch_menu_action(MenuAction::MoveEditorRight, tmp.path().to_path_buf());
        assert_eq!(two_groups(&app).0, ["● c.rs"]);
        assert!(app.editor.dirty);
        assert_eq!(app.editor.lines[0], "yfn main() {}");
    }

    // Dirty line ending -> clean: line ending change is preserved.
    {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = twin_groups(tmp.path());
        app.dispatch_menu_action(
            MenuAction::SetLineEnding(LineEnding::Crlf),
            tmp.path().to_path_buf(),
        );
        assert!(app.editor.dirty);
        app.dispatch_menu_action(MenuAction::MoveEditorRight, tmp.path().to_path_buf());
        assert_eq!(two_groups(&app).0, ["● c.rs"]);
        assert!(app.editor.eol == LineEnding::Crlf);
    }

    // Different unsaved edits in both copies: refused, nothing moves.
    {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = twin_groups(tmp.path());
        // Ordinary typing is shared (#1020). Model edits which really
        // arrived independently, before a tick could reconcile the views.
        app.editor.insert_char('z');
        app.editor_layout
            .inactive_groups_mut()
            .next()
            .unwrap()
            .insert_char('y');
        app.sync_symbol_views();
        let before = two_groups(&app);
        app.dispatch_menu_action(MenuAction::MoveEditorRight, tmp.path().to_path_buf());
        assert_eq!(two_groups(&app), before, "nothing moved");
        assert_eq!(app.editor.lines[0], "zfn main() {}");
        assert!(
            app.status
                .contains("c.rs has other unsaved changes in that group"),
            "{}",
            app.status
        );
    }
}

/// Active tab filename using `tab_names_852`.
fn active_name_1565(app: &App) -> String {
    tab_names_852(&app.editor)[app.editor.active_index()].clone()
}

/// The column of the tab at `idx` on the rendered tab strip.
fn tab_col_1565(app: &App, idx: usize) -> (u16, u16) {
    let y = app.editor.tab_strip_y_for_test();
    let x = (0..200)
        .find(|&x| app.editor.tab_at(x, y) == Some(idx))
        .expect("tab on the strip");
    (x + 1, y)
}

/// #1565: tab reordering via Ctrl+Shift+PageUp/PageDown, boundary no-ops,
/// `move_tab` active/pinned invariants, and tab-strip mouse drag (while
/// clicks and off-strip drags leave tab order untouched).
#[test]
fn tab_reorder_by_keyboard_api_and_mouse_drag() {
    use crate::widgets::command_palette::Command;

    // Ctrl+Shift+PageUp/PageDown move active tab without selecting text,
    // and first/last boundary commands are no-ops.
    {
        let (mut app, _tmp) = three_tab_app_1565();
        let up = key(KeyCode::PageUp, KeyModifiers::CONTROL | KeyModifiers::SHIFT);
        let down = key(
            KeyCode::PageDown,
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        );
        app.handle_key(up).unwrap();
        assert_eq!(tab_names_852(&app.editor), ["a.py", "c.py", "b.py"]);
        assert_eq!(active_name_1565(&app), "c.py");
        app.handle_key(up).unwrap();
        assert_eq!(tab_names_852(&app.editor), ["c.py", "a.py", "b.py"]);
        assert!(app.editor.selection.is_none());
        app.handle_key(down).unwrap();
        assert_eq!(tab_names_852(&app.editor), ["a.py", "c.py", "b.py"]);

        app.editor.select(0);
        app.run_command(Command::MoveEditorLeftInGroup);
        assert_eq!(tab_names_852(&app.editor), ["a.py", "c.py", "b.py"]);
        assert_eq!(app.status, "Move: the editor is already the first tab");
        app.editor.select(2);
        app.run_command(Command::MoveEditorRightInGroup);
        assert_eq!(tab_names_852(&app.editor), ["a.py", "c.py", "b.py"]);
        assert_eq!(app.status, "Move: the editor is already the last tab");
    }

    // `move_tab` preserves active tab, rejects out-of-range, respects pins.
    {
        let (mut app, _tmp) = three_tab_app_1565();
        let tabs = &mut app.editor;
        assert_eq!(tabs.move_tab(2, 0), Some(0));
        assert_eq!(tab_names_852(tabs), ["c.py", "a.py", "b.py"]);
        assert_eq!(tabs.active_index(), 0);
        tabs.select(1); // a.py
        assert_eq!(tabs.move_tab(2, 0), Some(0));
        assert_eq!(tab_names_852(tabs), ["b.py", "c.py", "a.py"]);
        assert_eq!(tabs.active_index(), 2);
        assert_eq!(tabs.move_tab(7, 0), None);
        assert!(tabs.toggle_pin(2));
        assert_eq!(tab_names_852(tabs), ["a.py", "b.py", "c.py"]);
        assert_eq!(tabs.move_tab(2, 0), Some(1), "unpinned stops after pins");
        assert_eq!(tab_names_852(tabs), ["a.py", "c.py", "b.py"]);
        assert_eq!(tabs.move_tab(0, 2), Some(0), "pinned stays among pins");
        assert_eq!(tab_names_852(tabs), ["a.py", "c.py", "b.py"]);
    }

    // Mouse click selects without reordering; off-strip/post-release drags
    // are inert; dragging tab 2 onto tab 0 reorders the bar.
    {
        let (mut app, _tmp) = three_tab_app_1565();
        draw(&mut app, 120, 30);
        let (bx, y) = tab_col_1565(&app, 1);
        app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), bx, y));
        app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), bx, y));
        assert_eq!(tab_names_852(&app.editor), ["a.py", "b.py", "c.py"]);
        assert_eq!(active_name_1565(&app), "b.py");
        app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), bx, y));
        app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), bx, y + 6));
        app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), bx, y + 6));
        assert_eq!(tab_names_852(&app.editor), ["a.py", "b.py", "c.py"]);
        let (cx, _) = tab_col_1565(&app, 2);
        app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), cx, y));
        assert_eq!(tab_names_852(&app.editor), ["a.py", "b.py", "c.py"]);

        let (ax, _) = tab_col_1565(&app, 0);
        app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), cx, y));
        app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), ax, y));
        app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), ax, y));
        assert_eq!(tab_names_852(&app.editor), ["c.py", "a.py", "b.py"]);
        assert_eq!(active_name_1565(&app), "c.py");
    }
}

/// #1568: closing/reopening a tab preserves its undo/redo history (marking
/// the buffer dirty when undone past save), external disk edits invalidate
/// that history, reusing a tab retains the prior file's history, and the
/// closed-history cache caps oldest-first at 30 entries.
#[test]
fn closed_tab_undo_history_restores_invalidates_reuses_and_caps() {
    use crate::widgets::command_palette::Command;

    // Close + reopen restores undo & redo.
    let (_tmp, _a, mut app) = app_with_a_saved_edit();
    app.run_command(Command::CloseEditor);
    assert!(app.editor.path.is_none());
    app.run_command(Command::ReopenClosedEditor);
    assert_eq!(app.editor.lines[0], "value = 100");
    app.handle_key(ctrl('z')).unwrap();
    assert_eq!(app.status, "Undo");
    assert_eq!(app.editor.lines[0], "value = 1");
    assert!(app.editor.dirty);
    app.handle_key(key(
        KeyCode::Char('z'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ))
    .unwrap();
    assert_eq!(app.editor.lines[0], "value = 100");

    // External change after close invalidates saved undo history.
    let (_tmp2, a2, mut app2) = app_with_a_saved_edit();
    app2.run_command(Command::CloseEditor);
    std::fs::write(&a2, "value = 2\n").unwrap();
    app2.run_command(Command::ReopenClosedEditor);
    assert_eq!(app2.editor.lines[0], "value = 2");
    app2.handle_key(ctrl('z')).unwrap();
    assert_eq!(app2.status, "Nothing to undo");
    assert_eq!(app2.editor.lines[0], "value = 2");

    // Moving one tab off a file and back keeps that file's history.
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.py");
    let b = tmp.path().join("b.py");
    std::fs::write(&a, "value = 1\n").unwrap();
    std::fs::write(&b, "other\n").unwrap();
    let mut e = crate::widgets::editor::Editor::new();
    e.open(&a).unwrap();
    e.end_line();
    e.insert_str("00");
    e.save_to_disk().unwrap();
    e.open(&b).unwrap();
    assert!(!e.undo());
    e.open(&a).unwrap();
    assert!(e.undo());
    assert_eq!(e.lines[0], "value = 1");

    // Cache cap drops the oldest of 31 closed files while keeping the rest.
    let files: Vec<_> = (0..31)
        .map(|i| {
            let f = tmp.path().join(format!("f{i}.txt"));
            std::fs::write(&f, "x\n").unwrap();
            f
        })
        .collect();
    for f in &files {
        let mut ed = crate::widgets::editor::Editor::new();
        ed.open(f).unwrap();
        ed.insert_str("y");
        ed.save_to_disk().unwrap();
    }
    let undoes = |f: &std::path::Path| {
        let mut ed = crate::widgets::editor::Editor::new();
        ed.open(f).unwrap();
        ed.undo()
    };
    assert!(!undoes(&files[0]), "the oldest of 31 is dropped");
    assert!(undoes(&files[1]));
    assert!(undoes(&files[30]));
}

/// #852: plain `Ctrl+S` saves only the active tab while `Ctrl+Alt+S` writes
/// every dirty tab (including inactive ones) to disk.
#[test]
fn ctrl_s_saves_active_tab_while_ctrl_alt_s_saves_all_dirty_tabs() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.txt");
    let b = tmp.path().join("b.txt");
    std::fs::write(&a, "aaa").unwrap();
    std::fs::write(&b, "bbb").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.auto_save = false;
    app.auto_save_on_focus_change = false;
    app.format_on_save = false;
    app.editor.open_pinned(&a).unwrap();
    app.focus_pane(Pane::Editor);
    app.handle_key(key(KeyCode::Char('X'), KeyModifiers::NONE))
        .unwrap();
    app.editor.open_pinned(&b).unwrap();
    app.handle_key(key(KeyCode::Char('Y'), KeyModifiers::NONE))
        .unwrap();

    // Plain Ctrl+S writes only active b.txt.
    app.handle_key(key(KeyCode::Char('s'), KeyModifiers::CONTROL))
        .unwrap();
    assert!(std::fs::read_to_string(&b).unwrap().contains('Y'));
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "aaa");
    assert_eq!(app.unsaved_count(), 1);

    // Ctrl+Alt+S writes both active and inactive dirty tabs.
    app.handle_key(key(KeyCode::Char('Z'), KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(
        KeyCode::Char('s'),
        KeyModifiers::CONTROL | KeyModifiers::ALT,
    ))
    .unwrap();
    assert!(std::fs::read_to_string(&a).unwrap().contains('X'));
    assert!(std::fs::read_to_string(&b).unwrap().contains('Z'));
    assert!(app.editor.editors.iter().all(|e| !e.dirty));
}

/// #852 negative: a collapsed OPEN EDITORS hides its Save All action, as
/// VS Code hides a collapsed view's actions, and a click on the header
/// title still just toggles the section and saves nothing.
#[test]
fn open_editors_save_all_hides_while_collapsed_and_the_title_click_still_toggles() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.txt");
    std::fs::write(&a, "aaa").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.auto_save = false;
    app.auto_save_on_focus_change = false;
    app.format_on_save = false;
    app.editor.open_pinned(&a).unwrap();
    app.focus_pane(Pane::Editor);
    app.handle_key(key(KeyCode::Char('X'), KeyModifiers::NONE))
        .unwrap();
    app.explorer_views = Default::default();
    app.explorer_views.toggle(ExplorerView::OpenEditors);
    app.open_editors.collapsed = true;
    app.sidebar_view = SidebarView::Explorer;
    app.show_tree = true;
    let buf = draw_buffer(&mut app, 120, 40);
    let hdr = app.open_editors.last_area;
    assert!(hdr.height > 0, "OPEN EDITORS is on screen");
    assert!(
        !(hdr.x..hdr.x + hdr.width).any(|x| buf[(x, hdr.y)].symbol() == "\u{eb49}"),
        "a collapsed section paints no Save All"
    );
    assert_eq!(app.open_editors.save_all_btn, Rect::default());
    left_click(&mut app, hdr.x + hdr.width - 2, hdr.y);
    assert!(!app.open_editors.collapsed, "the header click expands it");
    let _ = draw_buffer(&mut app, 120, 40);
    left_click(&mut app, hdr.x + 3, hdr.y);
    assert!(app.open_editors.collapsed, "the title click collapses it");
    assert_eq!(
        std::fs::read_to_string(&a).unwrap(),
        "aaa",
        "no header click saved anything"
    );
    assert!(app.editor.dirty);
}

/// #915: a file held unsaved only in the other split group stays open on
/// the language server with its unsaved text, so a rename computed from that
/// text lands on the buffer's own lines, beside the unsaved edit, as one
/// undo step there, and the disk keeps the saved file.
#[test]
fn a_rename_keeps_the_unsaved_edits_of_a_file_open_in_the_other_split_group() {
    const SAVED: &str = "import json\n\n\ndef load_items(path):\n    return json.load(path)\n";
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let store = root.join("store.py");
    std::fs::write(&store, SAVED).unwrap();
    let mut app = app_with_open_file(
        &root,
        "app.py",
        "from store import load_items\n\nload_items(\"a\")\n",
    );
    let main_py = app.editor.path.clone().unwrap();
    app.split_editor_dir(editor_layout::SplitDir::Horizontal, true);
    app.editor.open(&store).unwrap();
    type_keys(&mut app, "import os");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    let unsaved = format!("import os\n{SAVED}");
    assert_eq!(app.editor.document_text(), unsaved);
    app.sync_lsp();
    app.focus_editor_group(true);
    app.sync_lsp();

    assert_eq!(app.editor.path.as_deref(), Some(main_py.as_path()));
    let seq = app.editor_layout.inactive_groups().next().unwrap().edit_seq;
    assert_eq!(app.lsp.last_seen.get(&store), Some(&seq));
    let held = app
        .lsp
        .manager
        .as_ref()
        .unwrap()
        .synced_text_for_test(&store);
    assert_eq!(held.as_deref(), Some(unsaved.as_str()));

    let span = |row, col| crate::widgets::editor::TextSpanEdit {
        start: (row, col),
        end: (row, col + 10),
        new_text: String::from("read_items"),
        utf16: false,
    };
    app.rename_baseline = app.edit_seqs_in_every_group();
    app.land_rename(Some(vec![
        (main_py.clone(), vec![span(0, 18), span(2, 0)]),
        (store.clone(), vec![span(4, 4)]),
    ]));

    assert_eq!(app.status, "Renamed 3 occurrence(s) across 2 file(s)");
    assert_eq!(app.editor.lines[0], "from store import read_items");
    let other = app.editor_layout.inactive_groups().next().unwrap();
    assert_eq!(
        other.document_text(),
        unsaved.replace("load_items", "read_items")
    );
    assert!(other.dirty);
    assert_eq!(std::fs::read_to_string(&store).unwrap(), SAVED);

    app.focus_editor_group(false);
    app.handle_key(key(KeyCode::Char('z'), KeyModifiers::CONTROL))
        .unwrap();
    let picker = app
        .list_picker
        .as_ref()
        .expect("offer both files before undoing");
    assert_eq!(picker.selected_row().unwrap().label, "Undo in all 2 files");
    assert_eq!(
        app.editor.document_text(),
        unsaved.replace("load_items", "read_items")
    );
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.document_text(), unsaved);
    assert!(app.editor.dirty);
    assert_eq!(std::fs::read_to_string(&store).unwrap(), SAVED);
    app.focus_editor_group(true);
    assert_eq!(app.editor.lines[0], "from store import load_items");
    assert_eq!(app.editor.lines[2], "load_items(\"a\")");
}

/// Rename edits the file's real buffer tab (never its HEAD diff tab), both
/// within one group and when the file tab lives in another split group, and
/// `stale_edit_target` tracks edits across groups.
#[test]
fn rename_targets_file_tab_over_diff_in_same_or_other_split_group() {
    // Same group: HEAD diff opened first, then file tab.
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let main = tmp.path().join("main.ts");
    std::fs::write(&main, "greet(1);\ngreet(2);\n").unwrap();
    app.editor
        .open_head_diff_with_text(PathBuf::from("main.ts (HEAD)"), "greet(1);\n", &main, true)
        .unwrap();
    app.editor.open_pinned(&main).unwrap();
    let file_tab = app.editor.active_index();
    let (_, occurrences) = app.apply_rename_edits(&greet_to_welcome(&main)).unwrap();
    assert_eq!(occurrences, 2);
    let tab = &app.editor.editors[file_tab];
    assert!(tab.diff.is_none());
    assert_eq!(tab.lines[..2], ["welcome(1);", "welcome(2);"]);
    assert!(tab.dirty);
    assert_eq!(
        std::fs::read_to_string(&main).unwrap(),
        "greet(1);\ngreet(2);\n"
    );

    // Across splits: focused group shows only HEAD diff, inactive holds dirty file.
    let tmp2 = tempfile::tempdir().unwrap();
    let mut app2 = App::new(tmp2.path().to_path_buf()).unwrap();
    let main2 = tmp2.path().join("main.ts");
    std::fs::write(&main2, "greet(1);\ngreet(2);\n// todo\n").unwrap();
    app2.editor.open_pinned(&main2).unwrap();
    app2.editor.cursor_row = 2;
    app2.editor.cursor_col = 0;
    app2.editor.insert_str("x");
    app2.split_editor_dir(editor_layout::SplitDir::Horizontal, true);
    app2.editor
        .open_head_diff_with_text(PathBuf::from("main.ts (HEAD)"), "greet(1);\n", &main2, true)
        .unwrap();
    // The new split shares the dirty file. Leave the diff as this
    // group's only view, with the real buffer in the other group.
    let shared = app2.editor.find_buffer_tab(&main2).unwrap();
    app2.request_close_tab(shared);
    assert!(app2.pending_unsaved.is_none());
    assert_eq!(app2.editor.find_buffer_tab(&main2), None);
    let edits = greet_to_welcome(&main2);
    let baseline = app2.edit_seqs_in_every_group();
    assert_eq!(app2.stale_edit_target(&baseline, &edits), None);
    let (files, occurrences) = app2.apply_rename_edits(&edits).unwrap();
    assert_eq!((files, occurrences), (1, 2));
    assert_eq!(
        std::fs::read_to_string(&main2).unwrap(),
        "greet(1);\ngreet(2);\n// todo\n"
    );
    let other = app2.editor_layout.inactive_groups().next().unwrap();
    let tab = &other.editors[other.find_buffer_tab(&main2).unwrap()];
    assert_eq!(tab.lines[..3], ["welcome(1);", "welcome(2);", "x// todo"]);
    assert!(tab.dirty);
    assert!(app2.stale_edit_target(&baseline, &edits).is_some());
}

/// #369: a file and its symbol tab speak with one `edit_seq` to LSP without
/// resending every tick, saving the file tab leaves no reload conflict on
/// the symbol tab, and orphaned symbol tabs of one file capture as a single
/// session tab.
#[test]
fn symbol_tab_lsp_sync_save_sync_and_session_dedup() {
    // Only the active tab speaks for the file to LSP.
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("two.rs");
    std::fs::write(&file, "fn a() {\n    1\n}\nfn b() {\n    2\n}").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&file).unwrap();
    app.editor.cursor_row = 1;
    app.editor.cursor_col = 5;
    for _ in 0..3 {
        app.editor.insert_char('1');
    }
    app.editor.cursor_row = 4;
    app.run_command(crate::widgets::command_palette::Command::OpenAsSymbolTab);
    app.sync_symbol_views();
    assert!(app.editor.symbol_view.is_some());
    let path = app.editor.path.clone().unwrap();
    assert_ne!(app.editor.editors[0].edit_seq, app.editor.edit_seq);
    let mut seen = Vec::new();
    for _ in 0..3 {
        app.sync_lsp();
        seen.push(app.lsp.last_seen.get(&path).copied());
    }
    let active = Some(app.editor.edit_seq);
    assert_eq!(seen, [active, active, active], "no tick resends");

    // Saving file tab syncs symbol tab (no external-change conflict), and
    // two orphaned symbol tabs capture as one session tab.
    let tmp2 = tempfile::tempdir().unwrap();
    let (mut app2, file2) = app_with_symbol_tab_on_b(&tmp2);
    app2.sync_symbol_views();
    app2.editor.cursor_row = 4;
    app2.editor.cursor_col = 5;
    app2.handle_key(key(KeyCode::Char('7'), KeyModifiers::NONE))
        .unwrap();
    assert!(app2.editor.editors[1].dirty);
    app2.editor.editors[0].save_to_disk().unwrap();
    app2.sync_symbol_views();
    assert!(!app2.reload_open_file_after_external_change());
    assert!(app2.input_prompt.is_none());
    assert_eq!(app2.editor.editors[1].lines[4], "    27");

    app2.editor.close_tab(0);
    app2.open_symbol_tab_for("a".into(), 0, 2);
    assert_eq!(app2.editor.editors.len(), 2);
    let state = app2.capture_session_state();
    assert_eq!(state.tabs.len(), 1);
    assert_eq!(state.tabs[0].path.as_ref(), Some(&file2));
}

/// #619, #1605: a split markdown preview follows the source pane's scroll,
/// and `Cmd+K V` side preview live-renders typing without dirtying its own
/// buffer and stays a preview across save + reload.
#[test]
fn markdown_split_preview_syncs_scroll_typing_and_save() {
    // #619: split preview follows source pane scroll.
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("doc.md");
    let mut body = String::from("# Top\n\n");
    for i in 0..30 {
        body.push_str(&format!("para {i}\n\n"));
    }
    std::fs::write(&f, &body).unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&f).unwrap();
    app.focus_pane(Pane::Editor);
    assert!(app.editor.toggle_markdown_preview());
    app.split_editor();
    assert!(app.editor.markdown_preview.is_none());
    app.editor.scroll = 20;
    assert!(app.sync_markdown_scroll());
    let preview_pane = app
        .editor_layout
        .inactive_groups()
        .find_map(|g| g.editors.get(g.active_index()))
        .and_then(|t| t.markdown_preview.as_ref())
        .expect("other pane shows preview");
    assert_eq!(preview_pane.scroll_to_source, Some(20));
    assert!(!app.sync_markdown_scroll(), "still viewport costs nothing");

    // #1605: Cmd+K V side preview follows typing and survives save + reload.
    fn side(app: &App) -> (String, bool) {
        let groups = app.editor_layout.inactive_groups().collect::<Vec<_>>();
        let tab = &groups[0].editors[groups[0].active_index()];
        let md = tab
            .markdown_preview
            .as_ref()
            .expect("the side pane previews");
        let text = md.lines.iter().flat_map(|l| l.spans.iter());
        (text.map(|s| s.content.as_ref()).collect(), tab.dirty)
    }
    let f2 = tmp.path().join("README.md");
    std::fs::write(&f2, "# Title\n\nFirst paragraph.\n").unwrap();
    let mut app2 = App::new(tmp.path().to_path_buf()).unwrap();
    app2.format_on_save = false;
    app2.editor.open_pinned(&f2).unwrap();
    app2.focus_pane(Pane::Editor);
    assert!(app2.handle_cmd_k_chord(key(KeyCode::Char('v'), KeyModifiers::NONE)));
    assert_eq!(app2.editor_layout.leaf_count(), 2, "{}", app2.status);
    assert!(app2.editor.markdown_preview.is_none());
    app2.editor.cursor_row = 2;
    app2.editor.cursor_col = app2.editor.lines[2].len();
    type_keys(&mut app2, " Typed");
    assert!(app2.sync_markdown_side_previews());
    let (text, dirty) = side(&app2);
    assert!(text.contains("First paragraph. Typed"), "{text}");
    assert!(!dirty);
    assert!(!app2.sync_markdown_side_previews());
    app2.handle_key(ctrl('s')).unwrap();
    assert!(app2.reload_open_file_after_external_change());
    app2.sync_markdown_side_previews();
    assert!(side(&app2).0.contains("First paragraph. Typed"));
}

/// Go to Line pre-fills `line:visual_col`, parses `line:col` (tabs, clamp,
/// col 0, bare line preserving column, invalid error), drops any old
/// selection, focuses the editor from Terminal, and pushes a Go Back stop.
#[test]
fn go_to_line_handles_columns_selection_focus_and_nav_back() {
    let tmp = tempfile::tempdir().unwrap();
    let long = "x".repeat(300);
    let body =
        format!("short\n{long}\n\tabc\nline 4\nline 5\nline 6\nline 7\nline 8\nline 9\nline 10\n");
    let mut app = app_with_open_file(tmp.path(), "a.txt", &body);
    let go = |app: &mut App, v: &str| {
        app.open_go_to_line_prompt();
        app.input_prompt.as_mut().unwrap().value = v.to_string();
        app.submit_input_prompt();
    };

    // Visual column pre-fill & parsing (tabs, long line, clamping, col 0, bare, invalid).
    app.editor.cursor_row = 2;
    app.editor.cursor_col = 2;
    app.open_go_to_line_prompt();
    assert_eq!(app.input_prompt.as_ref().unwrap().value, "3:6");
    app.submit_input_prompt();
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (2, 2));
    go(&mut app, "2:250");
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (1, 249));
    assert_eq!(app.editor.cursor_visual_col(), 250);
    assert_eq!(app.status, "Line 2, column 250");
    go(&mut app, "1:99");
    assert_eq!(app.editor.cursor_col, 5);
    go(&mut app, "2:0");
    assert_eq!(app.editor.cursor_col, 0);
    go(&mut app, "3:6");
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (2, 2));
    assert_eq!(app.editor.cursor_visual_col(), 6);
    app.editor.cursor_col = 3;
    go(&mut app, "1");
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (0, 3));
    go(&mut app, "2:x");
    assert!(app.status.starts_with("Not a line number"));

    // Drops prior selection so typing lands on the jumped line.
    app.editor.cursor_row = 0;
    app.editor.cursor_col = 4;
    app.editor.selection = Some(crate::widgets::editor::EditorSelection {
        anchor: (0, 0),
        head: (0, 4),
    });
    go(&mut app, "8");
    assert_eq!(app.editor.cursor_row, 7);
    assert!(app.editor.selection.is_none());
    app.handle_editor_key(key(KeyCode::Char('x'), KeyModifiers::NONE));
    assert_eq!(app.editor.lines[0], "short");
    assert!(app.editor.lines[7].contains('x'));

    // From Terminal pane: focuses Editor and records a Go Back stop.
    app.editor.cursor_row = 1;
    app.focus = Pane::Terminal;
    go(&mut app, "8");
    assert!(matches!(app.focus, Pane::Editor));
    assert_eq!(app.editor.cursor_row, 7);
    app.run_command(crate::widgets::command_palette::Command::NavigateBack);
    assert_eq!(app.editor.cursor_row, 1);
}

/// Toggle Bookmark in the gutter menu marks the clicked line and leaves the
/// caret, the selection and the view alone, as the gutter's own toggle
/// does: moving the caret there kept the selection for the next key.
#[test]
fn the_gutter_menus_toggle_bookmark_leaves_the_caret_and_selection_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let body: String = (1..=10).map(|n| format!("line {n}\n")).collect();
    let mut app = app_with_open_file(tmp.path(), "a.txt", &body);
    let path = app.editor.path.clone().unwrap();
    app.editor.cursor_row = 0;
    app.editor.cursor_col = 4;
    app.editor.selection = Some(crate::widgets::editor::EditorSelection {
        anchor: (0, 0),
        head: (0, 4),
    });
    app.dispatch_menu_action(
        MenuAction::ToggleBookmarkAt { line: 8 },
        tmp.path().to_path_buf(),
    );
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (0, 4));
    assert!(app.editor.selection.is_some(), "the selection stays");
    assert!(
        app.editor
            .bookmarks
            .get(&path)
            .is_some_and(|s| s.contains(&8)),
        "line 8 is bookmarked"
    );
}

/// A boundary dir gets no FSEvents watch on macOS, so per-file stat polling
/// must also notice in-place external writes on background tabs, not only
/// the active tab.
#[test]
fn the_poll_notices_a_background_tab_whose_file_changed_in_place() {
    let tmp = tempfile::tempdir().unwrap();
    let bg = tmp.path().join("bg.txt");
    let front = tmp.path().join("front.txt");
    std::fs::write(&bg, "old\n").unwrap();
    std::fs::write(&front, "front\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&bg).unwrap();
    app.editor.open_pinned(&front).unwrap();
    app.sync_open_file_poll_mtime();
    app.fs_watch.disable();
    app.fs_watch.force_poll_due();
    let _ = app.drain_fs_events();

    std::fs::write(&bg, "new content\n").unwrap();
    app.fs_watch.force_poll_due();
    let _ = app.drain_fs_events();

    let reloaded = app
        .editor
        .editors
        .iter()
        .find(|e| e.path.as_deref() == Some(bg.as_path()))
        .expect("the background tab is still open")
        .lines
        .clone();
    assert_eq!(
        reloaded,
        ["new content"],
        "a background tab must pick up an in-place external write"
    );
}

/// #1438: with every repository tab saved, Commit asks nothing.
#[test]
fn a_saved_tab_does_not_hold_the_commit() {
    let (tmp, mut app) = scm_ready_to_commit();
    app.editor
        .open_pinned(&tmp.path().join("seed.txt"))
        .unwrap();
    app.source_control.message = "bump seed".to_string();
    app.source_control.message_cursor = app.source_control.message.chars().count();
    app.handle_source_control_key(key(KeyCode::Enter, KeyModifiers::NONE));
    wait_for_git_net(&mut app);
    assert!(app.pending_unsaved_scm.is_none());
    assert_eq!(last_commit_message(tmp.path()), "bump seed\n\n");
}

/// Capturing and reapplying session state reopens all tabs, restores the
/// active tab, and restores its saved cursor row and column.
#[test]
fn session_state_round_trip_reopens_tabs_at_saved_cursor_and_active() {
    let tmp = tempfile::tempdir().unwrap();
    let file_a = tmp.path().join("a.txt");
    let file_b = tmp.path().join("b.txt");
    std::fs::write(&file_a, "line0\nline1\nline2\n").unwrap();
    std::fs::write(&file_b, "only\n").unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&file_a).unwrap();
    app.editor.open_pinned(&file_b).unwrap();
    let idx_a = app
        .editor
        .editors
        .iter()
        .position(|e| e.path.as_deref() == Some(file_a.as_path()))
        .unwrap();
    app.editor.editors[idx_a].cursor_row = 2;
    app.editor.editors[idx_a].cursor_col = 3;
    app.editor.select(idx_a);

    let state = app.capture_session_state();
    assert_eq!(state.tabs.len(), 2);
    assert_eq!(
        state.tabs[state.active_tab].path.as_deref(),
        Some(file_a.as_path())
    );

    let mut restored = App::new(tmp.path().to_path_buf()).unwrap();
    restored.apply_session_state(&state);
    let restored_paths: Vec<_> = restored
        .editor
        .editors
        .iter()
        .filter_map(|e| e.path.clone())
        .collect();
    assert!(restored_paths.contains(&file_a));
    assert!(restored_paths.contains(&file_b));
    let active = &restored.editor.editors[restored.editor.active_index()];
    assert_eq!(active.path.as_deref(), Some(file_a.as_path()));
    assert_eq!(active.cursor_row, 2);
    assert_eq!(active.cursor_col, 3);
}

/// Clicking the bottom panel's OUTPUT tab hit rect switches `bottom_panel_tab`
/// to `BottomPanelTab::Output`.
#[test]
fn clicking_the_output_tab_switches_the_panel_view() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 50)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let r = app.panel_hits.output_tab;
    assert!(r.width > 0, "the OUTPUT tab must have a hit rect");
    left_click(&mut app, r.x, r.y);
    assert_eq!(app.bottom_panel_tab, BottomPanelTab::Output);
}

/// #167: two same-named files from different folders paint disambiguated
/// tab titles (`main.rs — alpha`, `main.rs — beta`) in the rendered strip.
#[test]
fn tab_strip_renders_disambiguated_titles_for_colliding_names() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("alpha");
    let b = tmp.path().join("beta");
    std::fs::create_dir(&a).unwrap();
    std::fs::create_dir(&b).unwrap();
    std::fs::write(a.join("main.rs"), "a\n").unwrap();
    std::fs::write(b.join("main.rs"), "b\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_preview(&a.join("main.rs")).unwrap();
    app.editor.insert_char('x');
    app.editor.open_preview(&b.join("main.rs")).unwrap();
    assert_eq!(app.editor.iter_tabs().count(), 2, "two tabs");

    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 30)).unwrap();
    term.draw(|frame| app.render(frame)).unwrap();
    let buf = term.backend().buffer().clone();
    let strip_y = app.editor.tab_strip_y_for_test();
    let row: String = (0..buf.area.width)
        .map(|x| buf[(x, strip_y)].symbol().to_string())
        .collect();
    assert!(
        row.contains("main.rs — alpha") && row.contains("main.rs — beta"),
        "the strip paints the disambiguated titles: {row}"
    );
}

/// A stale tab from an earlier dump can live in ANY editor group, not only
/// the focused one, and every copy must go before the file is rewritten,
/// pruning any inactive group emptied by the close.
#[test]
fn a_second_dump_closes_the_stale_tab_in_every_editor_group() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.scrollback_dir = tmp.path().join("dumps");
    app.terminals[0] = crate::widgets::terminal::PtyTerminal::new_running(
        "/bin/sh",
        &[
            String::from("-c"),
            String::from("s=QQ; printf \"\\033[32m${s}GRP\\033[0m\\n\"; read line; sleep 30"),
        ],
        tmp.path(),
    )
    .unwrap();
    app.focus_pane(Pane::Terminal);
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(500),
        "the coloured row",
        || {
            app.terminals[0]
                .grid_lines()
                .0
                .iter()
                .any(|l| l.contains("QQGRP"))
        },
    );
    app.open_scrollback_in_editor();
    let path = app.editor.path.clone().expect("the first dump has a path");
    app.split_editor();
    app.focus_pane(Pane::Terminal);
    app.open_scrollback_in_editor();
    let stale_elsewhere = app
        .editor_layout
        .inactive_groups()
        .any(|g| g.find_tab_with_path(&path).is_some());
    assert!(!stale_elsewhere);
    assert!(app.editor.find_tab_with_path(&path).is_some());
    assert!(
        app.editor_layout
            .inactive_groups()
            .all(|g| !g.is_blank_initial()),
        "an inactive group emptied by the close is pruned, not left blank"
    );
}

/// Switching tabs or losing focus to another split group before the
/// on-type-formatting tick runs disarms `last_typed` on background tabs and
/// inactive split groups.
#[test]
fn a_tab_switch_disarms_the_background_tabs_on_type_trigger() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("a.rs"), "fn a() {\n}\n").unwrap();
    std::fs::write(tmp.path().join("b.rs"), "fn b() {\n}\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&tmp.path().join("a.rs")).unwrap();
    app.focus_pane(Pane::Editor);
    app.editor.cursor_row = 1;
    app.editor.cursor_col = 0;
    app.handle_key(key(KeyCode::Char(';'), KeyModifiers::NONE))
        .unwrap();
    assert!(app.editor.last_typed.is_some());
    app.editor.open_pinned(&tmp.path().join("b.rs")).unwrap();
    app.tick_on_type_formatting();
    app.editor.open_pinned(&tmp.path().join("a.rs")).unwrap();
    assert!(
        app.editor.last_typed.is_none(),
        "the sweep disarms background tabs"
    );

    app.handle_key(key(KeyCode::Char(';'), KeyModifiers::NONE))
        .unwrap();
    assert!(app.editor.last_typed.is_some());
    app.split_editor_dir(editor_layout::SplitDir::Horizontal, true);
    assert_eq!(app.editor_layout.leaf_count(), 2);
    app.tick_on_type_formatting();
    let armed = app
        .editor_layout
        .inactive_groups_mut()
        .any(|g| g.editors.iter().any(|e| e.last_typed.is_some()));
    assert!(
        !armed,
        "the sweep reaches editors in inactive split groups too"
    );
}

/// A move re-points the file's tab in the OTHER split too, not only in the
/// focused group.
#[test]
fn moving_a_file_repoints_its_tab_in_every_split() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("dest")).unwrap();
    std::fs::write(root.join("a.txt"), "a").unwrap();
    std::fs::write(root.join("c.txt"), "c").unwrap();
    let mut app = App::new(root.clone()).unwrap();
    app.editor.open_pinned(&root.join("a.txt")).unwrap();
    app.focus_pane(Pane::Editor);
    app.split_editor();
    app.editor.open_pinned(&root.join("c.txt")).unwrap();
    app.editor.close_tab(0);
    assert!(app.apply_paste_or_drop(
        &root.join("dest"),
        &[root.join("a.txt")],
        ExplorerClipMode::Cut
    ));
    let groups = app.editor_layout.inactive_groups_mut().collect::<Vec<_>>();
    let paths: Vec<_> = groups[0]
        .editors
        .iter()
        .filter_map(|e| e.path.clone())
        .collect();
    assert!(paths.contains(&root.join("dest/a.txt")), "{paths:?}");
}

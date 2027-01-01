//! The command palette, quick open, the file finder and pickers.

use super::*;
use crate::widgets::picker_query::QueryField;

/// Go to Implementations / References share an async-reply shape with call
/// hierarchy: a late reply must not replace an open context menu, and
/// presents normally once the slot is free.
#[test]
fn a_late_location_picker_reply_does_not_clobber_an_open_menu() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let items = vec![(
        String::from("a.rs:1"),
        MenuAction::GoToLocation {
            path: tmp.path().join("a.rs"),
            line: 0,
            col: 0,
        },
    )];
    app.context_menu = Some(ContextMenu::flat((1, 1), items, tmp.path().to_path_buf()));
    let menu_before = app.context_menu.as_ref().map(|m| m.items.len());
    app.open_location_picker(vec![(tmp.path().join("a.rs"), 0, 0)], "references");
    assert_eq!(
        app.context_menu.as_ref().map(|m| m.items.len()),
        menu_before,
        "an open menu survives a late reply"
    );
    assert_eq!(app.status, "Locations ready, but another menu is open");

    app.context_menu = None;
    app.open_location_picker(vec![(tmp.path().join("a.rs"), 0, 0)], "references");
    assert!(
        app.context_menu.is_some(),
        "a free slot presents the picker"
    );
    assert_eq!(app.status, "1 references");
}

/// #31: navigate-back works via Ctrl+-, its legacy Ctrl+_ (0x1F) spelling,
/// and the Go Back palette command.
#[test]
fn ctrl_minus_and_the_palette_both_navigate_back() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.rs");
    let b = tmp.path().join("b.rs");
    std::fs::write(&a, "fn main() {}\nlet x = helper();\n").unwrap();
    std::fs::write(&b, "fn helper() {}\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&a).unwrap();
    app.editor.cursor_row = 1;
    app.focus_pane(Pane::Editor);

    for (label, chord) in [
        (
            "Ctrl+-",
            Some(key(KeyCode::Char('-'), KeyModifiers::CONTROL)),
        ),
        (
            "legacy Ctrl+_",
            Some(key(KeyCode::Char('_'), KeyModifiers::CONTROL)),
        ),
        ("palette Go Back", None),
    ] {
        app.go_to_definition(b.clone(), 0, 3);
        assert_eq!(app.editor.path.as_deref(), Some(b.as_path()), "{label}");
        match chord {
            Some(ev) => app.handle_key(ev).unwrap(),
            None => app.run_command(crate::widgets::command_palette::Command::NavigateBack),
        }
        assert_eq!(
            app.editor.path.as_deref(),
            Some(a.as_path()),
            "{label} goes back"
        );
    }
}

/// #843, #1294, #852, #679: palette commands that serve as keyboard routes
/// off macOS dispatch from any pane (Go to Implementations, Select All,
/// Focus Left/Right Editor Group, Focus Next/Previous Terminal with wrap,
/// zoxide jump from every pane, Markdown Run Code Block confirm/cancel,
/// Go to Workspace Symbol, and Session Detach when unattached).
#[test]
fn palette_dispatches_cross_pane_and_fallback_commands() {
    use crate::widgets::command_palette::{ALL_COMMANDS, Command};

    // Select All (#843/#852): single palette command, focuses editor from Tree.
    assert_eq!(Command::from_id("select_all"), Some(Command::SelectAll));
    assert_eq!(Command::SelectAll.title(), "Select All");
    assert_eq!(Command::SelectAll.keybinding_hint(), "Cmd+A");
    assert_eq!(
        ALL_COMMANDS
            .iter()
            .filter(|c| c.title() == "Select All")
            .count(),
        1
    );
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "lib.rs", "trait Shape {}\nfn area() {}");
    app.editor.cursor_col = 7;
    assert!(app.implementation_request_id.is_none());
    assert!(run_palette_row_titled(&mut app, "Go to Implementations"));
    assert!(
        app.implementation_request_id.is_some(),
        "Go to Implementations dispatches to language servers"
    );

    app.focus_pane(Pane::Tree);
    assert!(run_palette_row_titled(&mut app, "Select All"));
    assert!(app.focus == Pane::Editor);
    assert_eq!(app.editor.selection_text(), "trait Shape {}\nfn area() {}");

    // Focus Left / Right Editor Group from Tree (#843).
    app.split_editor();
    assert_eq!(app.editor_layout.active_dfs_index(), 1);
    app.focus_pane(Pane::Tree);
    assert!(run_palette_row_titled(
        &mut app,
        "View: Focus Left Editor Group"
    ));
    assert_eq!(app.editor_layout.active_dfs_index(), 0);
    assert!(app.focus == Pane::Editor);
    assert!(run_palette_row_titled(
        &mut app,
        "View: Focus Right Editor Group"
    ));
    assert_eq!(app.editor_layout.active_dfs_index(), 1);

    // Focus Next / Previous Terminal from Editor, wrapping like Cmd+[ (#843).
    app.split_terminal().unwrap();
    app.split_terminal().unwrap();
    app.active_terminal = 0;
    app.focus_pane(Pane::Editor);
    assert!(run_palette_row_titled(
        &mut app,
        "Terminal: Focus Next Terminal"
    ));
    assert_eq!(app.active_terminal, 1);
    assert!(app.focus == Pane::Terminal);
    assert!(run_palette_row_titled(
        &mut app,
        "Terminal: Focus Previous Terminal"
    ));
    assert_eq!(app.active_terminal, 0);
    assert!(run_palette_row_titled(
        &mut app,
        "Terminal: Focus Previous Terminal"
    ));
    assert_eq!(app.active_terminal, 2, "wraps to the last terminal");

    // Go to Workspace Symbol and Session Detach outside a session (#679).
    app.run_command(Command::GoToWorkspaceSymbol);
    assert!(app.workspace_symbols.is_some());
    app.workspace_symbols = None;
    app.session_channel = None;
    app.run_command(Command::SessionDetach);
    assert_eq!(
        app.status,
        "Not attached to a persistent session: nothing to detach from"
    );

    // Explorer: Jump to Directory (zoxide) works from any pane (#843, #1294).
    let zoxide_cmd = ALL_COMMANDS
        .iter()
        .copied()
        .find(|c| c.title().to_lowercase().contains("zoxide"))
        .expect("a palette command for the zoxide jump");
    assert_eq!(zoxide_cmd.title(), "Explorer: Jump to Directory (zoxide)");
    for (label, pane) in [
        ("editor", Pane::Editor),
        ("terminal", Pane::Terminal),
        ("tree", Pane::Tree),
    ] {
        app.zoxide_jump = None;
        app.focus_pane(pane);
        assert!(
            run_palette_row_titled(&mut app, zoxide_cmd.title()),
            "zoxide jump from {label}"
        );
        assert!(app.zoxide_jump.is_some(), "{}", app.status);
    }

    // Markdown: Run Code Block at Cursor confirms first; N cancels (#843).
    let md_tmp = tempfile::tempdir().unwrap();
    let mut md_app = markdown_fence_app(md_tmp.path());
    let panes = md_app.terminals.len();
    assert!(run_palette_row_titled(
        &mut md_app,
        "Markdown: Run Code Block at Cursor"
    ));
    let pending = md_app
        .pending_run_block
        .as_ref()
        .expect("it confirms first");
    assert_eq!(pending.pane_name, "R.md:1");
    md_app
        .handle_key(key(KeyCode::Char('n'), KeyModifiers::NONE))
        .unwrap();
    assert!(md_app.pending_run_block.is_none());
    assert_eq!(md_app.terminals.len(), panes, "N runs nothing");
}

/// #1580, #852, #1571, #1352, #1558: palette file-creation, line-insert,
/// change-navigation (with VS Code keybinding import), occurrence no-op
/// guards, and ClearBookmarks preview guard.
#[test]
fn palette_editing_and_file_creation_commands() {
    use crate::widgets::command_palette::Command;

    // #852 & #1580: New File fallback to Explorer target dir, then New Untitled
    // Text File turning the blank startup tab into Untitled-1.
    {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        assert!(app.editor.path.is_none());
        app.focus_pane(Pane::Editor);
        let explorer_dir = app.explorer_create_target_dir();
        app.run_command(Command::NewFile);
        match app.prompt.as_ref() {
            Some(Prompt {
                kind: PromptKind::Create(CreateKind::File),
                target_dir,
                ..
            }) => assert_eq!(target_dir, &explorer_dir),
            _ => panic!("File: New File… must open the New File prompt"),
        }
        app.prompt = None;

        assert_eq!(
            Command::from_id("new_untitled_file"),
            Some(Command::NewUntitledFile)
        );
        assert!(app.editor.is_blank_initial());
        assert!(run_palette_row_titled(
            &mut app,
            "File: New Untitled Text File"
        ));
        assert_eq!(app.editor.tab_count(), 1);
        assert_eq!(app.editor.tab_display_label(0), "Untitled-1");
        assert!(!app.editor.is_blank_initial(), "welcome screen gives way");
        assert!(app.focus == Pane::Editor);
    }

    // #1571: Insert Line Below / Above.
    {
        assert_eq!(
            Command::from_id("insert_line_below"),
            Some(Command::InsertLineBelow)
        );
        assert_eq!(
            Command::from_id("insert_line_above"),
            Some(Command::InsertLineAbove)
        );
        let tmp = tempfile::tempdir().unwrap();
        let mut edit_app = app_with_open_file(tmp.path(), "i.py", "a = 1\nb = 2\n");
        edit_app.editor.cursor_col = 2;
        assert!(run_palette_row_titled(&mut edit_app, "Insert Line Below"));
        assert_eq!(edit_app.editor.lines, ["a = 1", "", "b = 2"]);
        edit_app.editor.cursor_row = 2;
        assert!(run_palette_row_titled(&mut edit_app, "Insert Line Above"));
        assert_eq!(edit_app.editor.lines, ["a = 1", "", "", "b = 2"]);
        assert_eq!(edit_app.editor.cursor_row, 2);
    }

    // #1352: Go to Next/Previous Change + VS Code keybinding import.
    {
        let (mut change_app, _change_tmp) = app_with_change_bars();
        change_app.editor.cursor_row = 0;
        change_app.run_command(Command::from_id("next_change").expect("next_change id"));
        assert_eq!(change_app.editor.cursor_row, 4);
        change_app.run_command(Command::from_id("previous_change").expect("previous_change id"));
        assert_eq!(
            change_app.editor.cursor_row, 8,
            "wraps back to the last change"
        );
        let mut report = crate::import_vscode::Report::default();
        crate::import_vscode::convert_keybindings(
            &serde_json::json!([
                { "key": "alt+f5", "command": "workbench.action.editor.nextChange" }
            ]),
            &mut report,
        );
        assert!(
            report
                .keybindings
                .iter()
                .any(|(_, c, _)| c == "next_change"),
            "{:?}",
            report.keybindings
        );
    }

    // #1558: Occurrence commands with nothing to match leave buffer untouched.
    {
        assert_eq!(
            Command::from_id("select_all_occurrences"),
            Some(Command::SelectAllOccurrences)
        );
        assert_eq!(
            Command::from_id("add_cursors_to_line_ends"),
            Some(Command::AddCursorsToLineEnds)
        );
        let occ_tmp = tempfile::tempdir().unwrap();
        let mut occ_app = occurrences_app(occ_tmp.path());
        occ_app.editor.cursor_col = 4; // on `=`, no word under caret
        cmd_shift_l(&mut occ_app);
        assert!(!occ_app.editor.has_multi_cursor());
        occ_app
            .handle_key(key(
                KeyCode::Char('I'),
                KeyModifiers::SHIFT | KeyModifiers::ALT,
            ))
            .unwrap();
        assert!(!occ_app.editor.has_multi_cursor());
        select(&mut occ_app, (0, 4), (1, 3));
        cmd_shift_l(&mut occ_app);
        assert!(!occ_app.editor.has_multi_cursor());
        assert_eq!(
            occ_app.editor.selection.unwrap().normalised(),
            ((0, 4), (1, 3))
        );
        assert_eq!(occ_app.editor.lines[0], "foo = 1");
    }

    // ClearBookmarks leaves a markdown preview alone and clears back in source.
    {
        let tmp = tempfile::tempdir().unwrap();
        let mut md_app = app_with_open_file(tmp.path(), "notes.md", "# a\n\nb\n");
        md_app.editor.cursor_row = 2;
        md_app.editor.toggle_bookmark();
        assert!(md_app.editor.toggle_markdown_preview());
        md_app.run_command(Command::ClearBookmarks);
        assert_eq!(
            md_app.editor.bookmarked_lines(),
            [3],
            "the preview hides them"
        );
        assert!(md_app.editor.toggle_markdown_preview());
        md_app.run_command(Command::ClearBookmarks);
        assert!(md_app.editor.bookmarked_lines().is_empty());
    }
}

/// #3283: Cmd+A selects the query in the palette, Quick Open and both symbol
/// pickers, so typing replaces it, and Ctrl+U or Cmd+Backspace clears it.
#[test]
fn every_quick_input_selects_and_clears_its_query() {
    type Show = fn(&mut App, PathBuf);
    type Query = fn(&App) -> String;
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("a.rs"), "fn a() {}\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&tmp.path().join("a.rs")).unwrap();
    let root = tmp.path().to_path_buf();
    let open: [(Show, Query); 4] = [
        (
            |app, _| app.open_command_palette(),
            |app| app.command_palette.as_ref().unwrap().query.clone(),
        ),
        (
            |app, _| app.open_file_finder(),
            |app| app.file_finder.as_ref().unwrap().query.clone(),
        ),
        (
            |app, _| app.open_go_to_symbol(),
            |app| app.go_to_symbol.as_ref().unwrap().query.clone(),
        ),
        (
            |app, root| {
                app.workspace_symbols =
                    Some(crate::widgets::workspace_symbols::WorkspaceSymbolPicker::new(root, ""));
            },
            |app| app.workspace_symbols.as_ref().unwrap().query.clone(),
        ),
    ];
    let press = |app: &mut App, code, m| app.handle_key(KeyEvent::new(code, m)).unwrap();
    for (show, query) in open {
        show(&mut app, root.clone());
        for c in "old".chars() {
            press(&mut app, KeyCode::Char(c), KeyModifiers::NONE);
        }
        press(&mut app, KeyCode::Char('a'), KeyModifiers::SUPER);
        press(&mut app, KeyCode::Char('n'), KeyModifiers::NONE);
        assert_eq!(query(&app), "n", "typing replaces the selected query");
        press(&mut app, KeyCode::Char('u'), KeyModifiers::CONTROL);
        assert_eq!(query(&app), "");
        press(&mut app, KeyCode::Char('x'), KeyModifiers::NONE);
        press(&mut app, KeyCode::Backspace, KeyModifiers::SUPER);
        assert_eq!(query(&app), "");
        press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
        press(&mut app, KeyCode::Home, KeyModifiers::NONE);
        press(&mut app, KeyCode::End, KeyModifiers::SHIFT);
        app.handle_paste("pasted");
        assert_eq!(query(&app), "pasted", "a paste replaces it too");
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    }
}

/// #1562, #1610, #1565: the palette exposes every terminal action, the Git
/// share commands (also present in the editor right-click menu), and the
/// four Move Editor commands (executing Move Editor Left).
#[test]
fn palette_lists_terminal_share_and_move_editor_commands() {
    use crate::widgets::command_palette::{ALL_COMMANDS, Command};

    // #1562: every terminal action is searchable in the palette.
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    for title in [
        "Terminal: Clear",
        "Terminal: Rename",
        "Terminal: Kill the Active Terminal Instance",
        "Terminal: Split Terminal",
        "Terminal: Create New Terminal (With Profile)",
        "Terminal: Quick Select",
        "Terminal: Enter Copy Mode",
        "Terminal: Show Command History",
        "Terminal: Open Scrollback in Editor",
    ] {
        app.handle_key(key(
            KeyCode::Char('p'),
            KeyModifiers::SUPER | KeyModifiers::SHIFT,
        ))
        .unwrap();
        type_keys(&mut app, title);
        let palette = app.command_palette.as_ref().expect("the palette opened");
        assert!(
            palette.results.iter().any(|i| i.title() == title),
            "{title} is in the palette"
        );
        app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
            .unwrap();
    }

    // #1610: share commands in palette + editor right-click menu.
    for cmd in [
        Command::GitCopyPermalink,
        Command::GitCopyHeadLink,
        Command::GitOpenOnRemote,
    ] {
        assert!(ALL_COMMANDS.contains(&cmd), "{cmd:?}");
        assert!(cmd.keyword().contains("github"), "{cmd:?}");
        assert_eq!(Command::from_id(cmd.id()), Some(cmd));
    }
    let (mut gh_app, _gh_tmp, _) = app_on_a_pushed_github_file();
    draw(&mut gh_app, 100, 30);
    let x = gh_app.editor.last_inner.x + gh_app.editor.last_gutter_width + 2;
    let y = gh_app.editor.last_inner.y + 1;
    gh_app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Right), x, y));
    let labels = menu_labels(&gh_app.context_menu.as_ref().unwrap().items);
    assert!(labels.contains(&"Copy Permalink"), "{labels:?}");
    assert!(labels.contains(&"Open on Remote"), "{labels:?}");

    // #1565: Move Editor commands in palette + Move Editor Left dispatch.
    let (mut mv_app, _mv_tmp) = three_tab_app_1565();
    let rows = palette_rows_852(&mut mv_app, "move editor");
    for title in [
        "View: Move Editor Left",
        "View: Move Editor Right",
        "View: Move Editor into Next Group",
        "View: Move Editor into Previous Group",
    ] {
        assert!(
            rows.iter().any(|r| r == title),
            "{title} missing from {rows:?}"
        );
    }
    assert_eq!(
        run_palette_top_match(&mut mv_app, "View: Move Editor Left").as_deref(),
        Some("View: Move Editor Left")
    );
    assert_eq!(tab_names_852(&mv_app.editor), ["a.py", "c.py", "b.py"]);
}

/// The four navigator palette commands exist, hint their chords, and their
/// hostless paths hint instead of panicking; Toggle records activation for
/// the tick loop to seat.
#[test]
fn palette_carries_the_navigator_commands() {
    use crate::widgets::command_palette::{ALL_COMMANDS, Command};
    for cmd in [
        Command::AskNavigator,
        Command::YieldToNavigator,
        Command::ToggleNavigator,
        Command::ClearNavigatorNotes,
    ] {
        assert!(ALL_COMMANDS.contains(&cmd), "{cmd:?} missing from palette");
    }
    assert_eq!(Command::AskNavigator.keybinding_hint(), "Cmd+K Q");
    assert_eq!(Command::YieldToNavigator.keybinding_hint(), "Cmd+K Y");

    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("f.txt");
    std::fs::write(&file, "a\nb").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.pair.record_path = tmp.path().join("x.pair.json");
    app.open_file_at_launch(&file);

    app.run_command(Command::AskNavigator);
    assert!(app.status.to_lowercase().contains("not active"));
    app.run_command(Command::YieldToNavigator);
    assert!(app.status.to_lowercase().contains("not active"));

    app.pair
        .navigator_notes
        .insert("f.txt".into(), vec![(1, 0, "n".into())]);
    app.editor.comment_focus = Some(crate::widgets::editor::CommentFocus {
        id: 1,
        reply: String::new(),
        cursor: 0,
    });
    app.run_command(Command::ClearNavigatorNotes);
    assert!(app.pair.navigator_notes.is_empty());
    assert!(app.editor.comment_focus.is_none());

    app.run_command(Command::ToggleNavigator);
    let record =
        crate::session::read_pair_record(&app.pair.record_path).expect("toggle writes the record");
    assert!(record.enabled);
    app.run_command(Command::ToggleNavigator);
    let record = crate::session::read_pair_record(&app.pair.record_path).unwrap();
    assert!(!record.enabled);
}

/// Quick Open and Command Palette keyboard lifecycle: Cmd+P / Ctrl+P open
/// (plain `p` does not), one-shot image clear arming, Esc dismissal,
/// Cmd+Shift+P open/close, typing, Backspace, fuzzy filtering, Down arrow,
/// Enter open, and VS Code exclude settings (#1345).
#[test]
fn quick_open_keyboard_lifecycle_filtering_and_excludes() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("alpha.rs"), "fn main() {}").unwrap();
    std::fs::create_dir(tmp.path().join("sub")).unwrap();
    std::fs::write(tmp.path().join("sub/beta.rs"), "").unwrap();
    std::fs::write(tmp.path().join("gamma.rs"), "").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    // Unmodified 'p' must not open the finder.
    app.handle_key(key(KeyCode::Char('p'), KeyModifiers::NONE))
        .unwrap();
    assert!(app.file_finder.is_none(), "plain 'p' must not open finder");

    // Cmd+P opens the finder and arms a one-shot OSC 1337 image clear.
    app.handle_key(key(KeyCode::Char('p'), KeyModifiers::SUPER))
        .unwrap();
    assert!(app.file_finder.is_some(), "Cmd+P opens Quick Open");
    assert!(
        app.consume_popup_image_clear(),
        "opening arms one image clear"
    );
    assert!(
        !app.consume_popup_image_clear(),
        "the image clear flag is one-shot"
    );

    // Down arrow moves selection; Esc dismisses.
    let before = app.file_finder.as_ref().unwrap().selected_index();
    app.handle_key(key(KeyCode::Down, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(
        app.file_finder.as_ref().unwrap().selected_index(),
        before + 1,
        "Down moves selection one row"
    );
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(app.file_finder.is_none(), "Esc dismisses finder");

    // Ctrl+P also opens Quick Open on systems without Super.
    app.handle_key(key(KeyCode::Char('p'), KeyModifiers::CONTROL))
        .unwrap();
    assert!(app.file_finder.is_some(), "Ctrl+P opens Quick Open");

    // Typing, Backspace, and fuzzy filtering.
    type_keys(&mut app, "bx");
    app.handle_key(key(KeyCode::Backspace, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.file_finder.as_ref().unwrap().query, "b");
    app.handle_key(key(KeyCode::Char('e'), KeyModifiers::NONE))
        .unwrap();
    let names: Vec<String> = app
        .file_finder
        .as_ref()
        .unwrap()
        .visible_results()
        .iter()
        .map(|r| r.entry.rel.clone())
        .collect();
    assert!(names.iter().any(|n| n == "sub/beta.rs"), "{names:?}");
    assert!(!names.iter().any(|n| n == "alpha.rs"), "{names:?}");

    // Enter opens the selected file and closes the modal.
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(app.file_finder.is_none(), "Enter closes finder");
    assert_eq!(
        app.editor
            .path
            .as_deref()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str()),
        Some("beta.rs")
    );

    // Cmd+Shift+P opens the Command Palette and Esc closes it.
    assert!(app.command_palette.is_none());
    app.handle_key(key(
        KeyCode::Char('p'),
        KeyModifiers::SUPER | KeyModifiers::SHIFT,
    ))
    .unwrap();
    assert!(app.command_palette.is_some(), "Cmd+Shift+P opens palette");
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(app.command_palette.is_none());

    // #1345: Quick Open skips excluded files.
    let (mut excl_app, _excl_tmp) = app_with_vscode_excludes();
    excl_app.open_file_finder();
    let rels: Vec<String> = excl_app
        .file_finder
        .as_ref()
        .unwrap()
        .entries
        .iter()
        .map(|e| e.rel.clone())
        .collect();
    assert!(rels.contains(&String::from("src/orders.py")), "{rels:?}");
    assert!(
        !rels
            .iter()
            .any(|r| r.starts_with("generated/") || r.starts_with("tests/")),
        "{rels:?}"
    );
}

/// While the file finder is open, typed letters and bracketed paste land in
/// its query rather than the editor behind it, control characters are
/// stripped from pastes, and Cmd+V reads the system clipboard.
#[test]
fn quick_open_paste_and_key_isolation() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("alpha.rs"), "").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.clipboard_reader = || Some(String::from("beta"));
    app.focus_pane(Pane::Editor);
    app.editor.lines = vec![String::from("hello")];
    app.editor.cursor_col = 5;

    app.handle_key(key(KeyCode::Char('p'), KeyModifiers::SUPER))
        .unwrap();
    app.handle_key(key(KeyCode::Char('x'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(
        app.editor.lines,
        ["hello"],
        "typed char stays out of editor"
    );
    assert_eq!(app.file_finder.as_ref().unwrap().query, "x");

    app.handle_key(key(KeyCode::Backspace, KeyModifiers::NONE))
        .unwrap();
    app.handle_paste("al\nph\ta");
    assert_eq!(
        app.file_finder.as_ref().unwrap().query,
        "alpha",
        "bracketed paste strips control chars and lands in query"
    );
    assert_eq!(app.editor.lines, ["hello"], "paste stays out of editor");

    app.handle_key(key(KeyCode::Char('v'), KeyModifiers::SUPER))
        .unwrap();
    assert_eq!(
        app.file_finder.as_ref().unwrap().query,
        "alphabeta",
        "Cmd+V appends clipboard_reader output"
    );
}

/// #205: mouse clicks on Quick Open and Command Palette rows confirm the
/// clicked entry, while clicks on the prompt line or empty rows below the
/// last result are inert.
#[test]
fn quick_input_mouse_clicks_confirm_rows_and_ignore_chrome() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("alpha.rs"), "").unwrap();
    std::fs::write(tmp.path().join("beta.rs"), "").unwrap();
    std::fs::write(tmp.path().join("gamma.rs"), "").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();

    app.handle_key(key(KeyCode::Char('p'), KeyModifiers::SUPER))
        .unwrap();
    term.draw(|frame| app.render(frame)).unwrap();
    let finder = app.file_finder.as_ref().unwrap();
    assert!(finder.results.len() >= 3, "seeded files are indexed");
    let col = finder.last_rect.x + 4;
    let prompt_row = finder.last_rect.y + 1;
    let empty_row = finder.last_rect.y + 3 + finder.results.len() as u16;
    assert!(
        empty_row < finder.last_rect.y + finder.last_rect.height - 1,
        "empty row lands inside popup"
    );
    let row_1 = finder.last_rect.y + 3 + 1;
    let expected = finder.results[1].entry.path.clone();

    // Prompt line and empty list row are inert.
    for (label, row) in [("prompt line", prompt_row), ("empty row", empty_row)] {
        app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), col, row));
        assert!(app.file_finder.is_some(), "{label} must not dismiss finder");
        assert_eq!(app.editor.path, None, "{label} must not open a file");
    }

    // Clicking result row 1 opens that entry (not keyboard-selected row 0).
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), col, row_1));
    assert!(app.file_finder.is_none(), "row click dismisses finder");
    assert_eq!(app.editor.path.as_deref(), Some(expected.as_path()));

    // Command palette rows are clickable too.
    app.handle_key(key(
        KeyCode::Char('p'),
        KeyModifiers::SUPER | KeyModifiers::SHIFT,
    ))
    .unwrap();
    type_keys(&mut app, "keyboard shortcuts reference");
    term.draw(|frame| app.render(frame)).unwrap();
    let palette = app.command_palette.as_ref().unwrap();
    assert!(!palette.results.is_empty());
    let (pcol, prow) = (palette.last_rect.x + 4, palette.last_rect.y + 3);
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), pcol, prow));
    assert!(app.command_palette.is_none(), "row click dismisses palette");
    assert!(app.shortcuts_modal.is_some(), "clicked palette command ran");
}

/// #1306: Quick Open prefixes (`#`, `>`, `@`, `:line`) hand over to the
/// corresponding picker or jump, pasted prefixed queries carry their tail
/// across, and typing in workspace symbols with no LSP reports unsupported.
#[test]
fn quick_open_prefixes_route_to_pickers_and_go_to_line() {
    let tmp = tempfile::tempdir().unwrap();
    let body: String = (1..=50)
        .map(|i| format!("def f_{i}():\n    pass\n"))
        .collect();
    let mut app = app_with_open_file(tmp.path(), "a.py", &body);

    // Typed `#` -> workspace symbols.
    quick_open_typing(&mut app, "#");
    assert!(app.file_finder.is_none());
    assert_eq!(app.workspace_symbols.as_ref().unwrap().query, "");
    app.workspace_symbols = None;

    // Typed `>` -> command palette.
    quick_open_typing(&mut app, ">");
    assert!(app.file_finder.is_none());
    assert_eq!(app.command_palette.as_ref().unwrap().query, "");
    app.command_palette = None;

    // Typed `@` -> go to symbol in editor.
    quick_open_typing(&mut app, "@");
    assert!(app.file_finder.is_none());
    assert_eq!(app.go_to_symbol.as_ref().unwrap().query, "");
    app.go_to_symbol = None;

    // Typed `:12` + Enter -> jumps to line 12.
    quick_open_typing(&mut app, ":12");
    assert!(app.file_finder.is_none());
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.cursor_row, 11, "{}", app.status);

    // Pasted prefixed queries carry their tail into the target picker.
    quick_open_typing(&mut app, "");
    app.handle_paste(">toggle word wrap");
    assert_eq!(
        app.command_palette.as_ref().unwrap().query,
        "toggle word wrap"
    );
    app.command_palette = None;

    quick_open_typing(&mut app, "");
    app.handle_paste("#main");
    assert_eq!(app.workspace_symbols.as_ref().unwrap().query, "main");
    app.workspace_symbols = None;

    // Typing in workspace symbols with no language server reports unsupported.
    app.lsp.manager = None;
    app.open_workspace_symbols("");
    app.handle_key(key(KeyCode::Char('m'), KeyModifiers::NONE))
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(250));
    app.workspace_symbols_dispatch_due();
    assert!(
        app.workspace_symbols.as_ref().unwrap().unsupported,
        "without a language server the picker reports unsupported instead of spinning"
    );
}

/// #472: `alpha:236-239` in Cmd+P finds `alpha.rs`, lands on line 236 with
/// 236-239 selected and cursor at head, respects user-extended selections,
/// clamps saturated/out-of-range lines, clears secondary carets, handles
/// `:line:col` / `:line:0`, and honours hints on mouse clicks too.
#[test]
fn quick_open_with_a_line_range_lands_on_the_line_and_selects_the_range() {
    let tmp = tempfile::tempdir().unwrap();
    let body: String = (1..=300).map(|i| format!("line {i}\n")).collect();
    std::fs::write(tmp.path().join("alpha.rs"), &body).unwrap();
    std::fs::write(tmp.path().join("beta.rs"), "fn b() {}\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let type_and_enter = |app: &mut App, text: &str| {
        app.handle_key(key(KeyCode::Char('p'), KeyModifiers::SUPER))
            .unwrap();
        type_keys(app, text);
        app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
            .unwrap();
    };

    type_and_enter(&mut app, "alpha:236-239");
    assert!(app.file_finder.is_none(), "Enter closes the modal");
    assert_eq!(
        app.editor
            .path
            .as_deref()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str()),
        Some("alpha.rs"),
        "the file part of the query is what gets opened"
    );
    let sel = app
        .editor
        .selection
        .expect("the range is selected so it reads as highlighted");
    let ((r0, c0), (r1, _)) = sel.normalised();
    assert_eq!(
        (r0, c0),
        (235, 0),
        "the selection starts at the top of line 236"
    );
    assert_eq!(r1, 238, "and reaches line 239");
    assert_eq!(
        (app.editor.cursor_row, app.editor.cursor_col),
        sel.head,
        "the cursor is at the head of the range"
    );
    assert_eq!(
        app.editor.cursor_row, 235,
        "and the head is the landing line"
    );
    assert!(
        app.status.ends_with("alpha.rs:236-239"),
        "the status names the range: {:?}",
        app.status
    );
    app.handle_key(key(KeyCode::Up, KeyModifiers::SHIFT))
        .unwrap();
    let ((r0, _), (r1, _)) = app.editor.selection.expect("still selected").normalised();
    assert_eq!(
        (r0, r1),
        (234, 238),
        "Shift+Up extends the range from the landing line"
    );
    let page = app.editor.page_size().max(1);
    assert!(
        app.editor.scroll <= 235 && 235 < app.editor.scroll + page,
        "the landing line is on screen: scroll={} page={page}",
        app.editor.scroll
    );

    // Extended by hand, the range survives an unhinted re-pick; a freshly
    // installed one is cleared by the next unhinted pick.
    let extended = app.editor.selection;
    type_and_enter(&mut app, "alpha");
    assert_eq!(
        app.editor.selection, extended,
        "a range the user extended survives an unhinted re-pick"
    );
    type_and_enter(&mut app, "alpha:236-239");
    type_and_enter(&mut app, "alpha");
    assert!(
        app.editor.selection.is_none(),
        "an unhinted pick clears the range a hinted pick left"
    );

    // Saturated / clamped lines and ranges.
    type_and_enter(&mut app, "alpha:99999999999999999999");
    assert_eq!(
        app.editor.cursor_row, 299,
        "a saturated line lands on the last line"
    );
    assert!(
        app.status.ends_with("alpha.rs:300"),
        "the status names the landed line, not the typed one: {:?}",
        app.status
    );
    type_and_enter(&mut app, "alpha:280-99999999999999999999");
    assert!(
        app.status.ends_with("alpha.rs:280-300"),
        "both ends of the range are clamped to the file: {:?}",
        app.status
    );

    // Hand-made selection survives an unhinted re-pick.
    let mine = crate::widgets::editor::EditorSelection {
        anchor: (10, 0),
        head: (11, 3),
    };
    app.editor.selection = Some(mine);
    type_and_enter(&mut app, "alpha");
    assert_eq!(
        app.editor.selection,
        Some(mine),
        "an unhinted re-pick keeps a selection the user made"
    );

    // Stale secondary carets collapse on a pick.
    app.editor.cursor_row = 5;
    app.editor.add_cursor_below();
    assert!(
        app.editor.has_multi_cursor(),
        "fixture: a second caret exists"
    );
    type_and_enter(&mut app, "alpha:236-239");
    assert!(
        !app.editor.has_multi_cursor(),
        "a pick collapses the carets along with the selection"
    );

    // Zero column, single line, past-EOF line, tall range, and `:line:col`.
    type_and_enter(&mut app, "alpha:236:0");
    assert_eq!(
        (app.editor.cursor_row, app.editor.cursor_col),
        (235, 0),
        "`:236:0` lands on line 236 at the start"
    );
    type_and_enter(&mut app, "alpha:12");
    assert_eq!(app.editor.cursor_row, 11);
    assert!(app.editor.selection.is_none());
    assert!(app.status.ends_with("alpha.rs:12"), "{:?}", app.status);
    type_and_enter(&mut app, "alpha:5000");
    assert_eq!(app.editor.cursor_row, 299);

    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    type_and_enter(&mut app, "alpha:100-200");
    term.draw(|f| app.render(f)).unwrap();
    let page = app.editor.page_size().max(1);
    assert!(
        app.editor.scroll <= 99 && 99 < app.editor.scroll + page,
        "line 100 is on screen after paint: scroll={} page={page}",
        app.editor.scroll
    );
    let ((r0, _), (r1, _)) = app
        .editor
        .selection
        .expect("the tall range is selected")
        .normalised();
    assert_eq!((r0, r1), (99, 199));

    type_and_enter(&mut app, "alpha:236:7");
    assert_eq!(
        (app.editor.cursor_row, app.editor.cursor_col),
        (235, 6),
        "`:line:col` lands on the column too"
    );

    // Clicking a result row honours the hint as Enter does.
    app.handle_key(key(KeyCode::Char('p'), KeyModifiers::SUPER))
        .unwrap();
    type_keys(&mut app, "alpha:40");
    term.draw(|frame| app.render(frame)).unwrap();
    let finder = app.file_finder.as_ref().unwrap();
    assert_eq!(finder.results.len(), 1);
    let (col, row) = (finder.last_rect.x + 4, finder.last_rect.y + 3);
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), col, row));
    assert!(app.file_finder.is_none());
    assert_eq!(app.editor.cursor_row, 39);
}

/// #2127 review: Quick Open's `:line` filter counts the buffer a pick would
/// open, as it is now. A buffer that grows while Quick Open is up is
/// recounted on the next tick, and in a split the active group's copy is
/// what counts.
#[test]
fn quick_open_line_hint_counts_the_buffer_a_pick_opens_as_it_is_now() {
    let tmp = tempfile::tempdir().unwrap();
    let numbered = |n: usize| -> Vec<String> { (1..=n).map(|i| format!("line {i}")).collect() };
    for (rel, n) in [("web/a.ts", 50), ("api/a.ts", 400)] {
        let path = tmp.path().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, numbered(n).join("\n") + "\n").unwrap();
    }
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor
        .open_preview(&tmp.path().join("web/a.ts"))
        .unwrap();
    let listed = |app: &mut App| -> Vec<String> {
        let finder = app.file_finder.as_mut().expect("Quick Open is open");
        finder.finish_line_check();
        let mut rels: Vec<String> = finder
            .visible_results()
            .iter()
            .map(|r| r.entry.rel.clone())
            .collect();
        rels.sort_unstable();
        rels
    };
    let quick_open = |app: &mut App| {
        app.handle_key(key(KeyCode::Char('p'), KeyModifiers::SUPER))
            .unwrap();
        type_keys(app, "a.ts:318");
    };

    quick_open(&mut app);
    assert_eq!(listed(&mut app), ["api/a.ts"], "the open web/a.ts is short");
    app.editor.replace_all_lines(numbered(400));
    assert!(
        app.sync_file_finder_open_lines(),
        "the grown buffer is recounted"
    );
    assert_eq!(listed(&mut app), ["api/a.ts", "web/a.ts"]);
    assert!(!app.sync_file_finder_open_lines(), "nothing changed since");

    app.close_file_finder();
    app.split_editor();
    assert_eq!(
        app.editor.lines.len(),
        400,
        "the new split inherits unsaved lines"
    );
    quick_open(&mut app);
    assert_eq!(listed(&mut app), ["api/a.ts", "web/a.ts"]);
    // An edit in the active group can arrive before the next sync.
    app.editor.replace_all_lines(numbered(50));
    assert!(app.sync_file_finder_open_lines());
    assert_eq!(
        listed(&mut app),
        ["api/a.ts"],
        "a pick uses the focused view's current length"
    );
}

/// Live Cmd+P index rebuilds drop deleted files off disk and re-rank an open
/// finder in place when a new nested file appears.
#[test]
fn cmd_p_index_updates_on_delete_and_reranks_open_finder_on_create() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir(tmp.path().join(".git")).unwrap();
    std::fs::write(tmp.path().join("alpha.rs"), b"").unwrap();
    let doomed = tmp.path().join("doomed.rs");
    std::fs::write(&doomed, b"").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    let mut waited = 0u32;
    loop {
        app.poll_file_finder_index();
        if let Some(idx) = app.file_finder_index.as_ref()
            && idx.iter().any(|e| e.rel == "doomed.rs")
        {
            break;
        }
        assert!(
            waited < 5000,
            "initial index must contain doomed.rs within 5s"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
        waited += 20;
    }
    for _ in 0..20 {
        let _ = app.drain_fs_events();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    // Deleting a file drops it from the background index.
    std::fs::remove_file(&doomed).unwrap();
    let mut gone = false;
    for _ in 0..400 {
        let _ = app.drain_fs_events();
        app.poll_file_finder_index();
        if let Some(idx) = app.file_finder_index.as_ref()
            && !idx.iter().any(|e| e.rel == "doomed.rs")
        {
            gone = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(gone, "deleted file must drop out of the Cmd+P index");

    // Creating a file while Quick Open is open re-ranks the open finder in place.
    app.open_file_finder();
    for c in "resolver.ts".chars() {
        app.file_finder.as_mut().unwrap().push_char(c);
    }
    assert!(
        app.file_finder
            .as_ref()
            .unwrap()
            .visible_results()
            .is_empty(),
        "resolver.ts is not on disk yet"
    );
    let new_dir = tmp
        .path()
        .join("packages/ant-ts-lib-noggin/src/entities/files");
    std::fs::create_dir_all(&new_dir).unwrap();
    std::fs::write(new_dir.join("resolver.ts"), b"").unwrap();
    let mut surfaced = false;
    for _ in 0..400 {
        let _ = app.drain_fs_events();
        app.poll_file_finder_index();
        let finder = app.file_finder.as_ref().unwrap();
        if finder
            .visible_results()
            .iter()
            .any(|r| r.entry.rel == "packages/ant-ts-lib-noggin/src/entities/files/resolver.ts")
        {
            surfaced = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        surfaced,
        "an open Cmd+P finder must re-rank against the rebuilt index in place"
    );
}

/// Croft Loch hands quick inputs (Command Palette and list pickers) the
/// caret while hiding the editor's; boxed themes keep their painted caret
/// rules; and screen reader mode paints a REVERSED query block while parking
/// the terminal caret on `announce_pos`.
#[test]
fn quick_input_caret_ownership_and_screen_reader_fallback() {
    use crate::widgets::command_palette::Command;

    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.txt");
    std::fs::write(&a, "alpha\nbeta\n").unwrap();
    for (theme, loch) in [
        (crate::theme::Theme::from_id("loch"), true),
        (crate::theme::Theme::BLACK, false),
    ] {
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.apply_theme(theme);
        app.editor.open_in_new_tab(&a).unwrap();
        app.focus_pane(Pane::Editor);
        app.screen_reader = true;
        app.open_command_palette();
        type_keys(&mut app, "tog");
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
        term.draw(|f| app.render(f)).unwrap();
        let rect = app.command_palette.as_ref().unwrap().last_rect;
        if loch {
            let (cx, cy) = app
                .quick_input_caret()
                .expect("Loch hands the query a caret");
            assert_eq!((cx, cy), (rect.x + 7, rect.y + 1), "after `tog`");
            assert!(app.cursor_should_be_visible());
            let buf = term.backend().buffer();
            assert!(
                buf[(cx, cy)].modifier.contains(Modifier::REVERSED),
                "screen reader paints a REVERSED block in the query"
            );
            let parked = term.get_cursor_position().unwrap();
            assert_eq!(
                Some((parked.x, parked.y)),
                app.announce_pos,
                "terminal caret stays parked on the announcement"
            );
        } else {
            assert_eq!(app.quick_input_caret(), None, "a painted caret block");
            assert!(!app.quick_input_owns_caret(), "boxed caret rules as before");
        }
    }

    // List picker hides the editor caret, shows its own query caret on Loch,
    // and restores the editor caret on dismiss.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_in_new_tab(&a).unwrap();
    app.focus_pane(Pane::Editor);
    app.editor.toggle_bookmark();
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    app.screen_reader = true;
    assert!(app.cursor_should_be_visible(), "editor caret visible");
    let editor_caret = app.editor.cursor_screen_pos();
    app.run_command(Command::ViewBookmarks);
    assert!(app.list_picker.is_some());
    assert!(
        !app.cursor_should_be_visible(),
        "caret hidden before list picker lays out its input"
    );
    term.draw(|f| app.render(f)).unwrap();
    let picker = app.list_picker.as_ref().unwrap();
    let caret = app
        .quick_input_caret()
        .expect("Loch hands list picker query its caret");
    assert_eq!(Some(caret), picker.last_caret);
    assert_eq!(caret.1, picker.last_rect.y + 1, "on the picker's input row");
    assert_ne!(Some(caret), editor_caret, "not the editor's");
    assert!(app.cursor_should_be_visible());
    app.dismiss_list_picker();
    assert!(app.cursor_should_be_visible(), "editor caret returns");
}

/// #207 & Croft Loch: Quick Open paints the active theme's light/dark popup
/// fill with readable contrast, and Croft Loch dims behind quick inputs
/// except when an inline image protocol (Kitty) is active.
#[test]
fn quick_open_theme_and_scrim_rendering() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("alpha.rs"), "fn main() {}\n").unwrap();
    std::fs::write(tmp.path().join("beta.rs"), "").unwrap();

    // #207: dark vs light popup fill and text contrast.
    for (theme, want_bg, dark_text) in [
        (
            crate::theme::Theme::DARK_BLUE,
            ratatui::style::Color::Rgb(0x16, 0x18, 0x1f),
            false,
        ),
        (
            crate::theme::Theme::from_id("light"),
            ratatui::style::Color::Rgb(0xf8, 0xf8, 0xf8),
            true,
        ),
    ] {
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.apply_theme(theme);
        app.handle_key(key(KeyCode::Char('p'), KeyModifiers::SUPER))
            .unwrap();
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
        term.draw(|frame| app.render(frame)).unwrap();
        let finder = app.file_finder.as_ref().unwrap();
        let cell = &term.backend().buffer()[(finder.last_rect.x + 4, finder.last_rect.y + 4)];
        assert_eq!(cell.bg, want_bg, "{}: popup fill", theme.id());
        if dark_text {
            let ratatui::style::Color::Rgb(r, g, b) = cell.fg else {
                panic!("light finder text must be Rgb, got {:?}", cell.fg)
            };
            let luma = 0.299 * f32::from(r) + 0.587 * f32::from(g) + 0.114 * f32::from(b);
            assert!(
                luma < 128.0,
                "light finder text must be dark: {:?}",
                cell.fg
            );
        }
    }

    // Croft Loch scrim dims the status bar behind Quick Open, withheld on Kitty.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.open_file_finder();
    let render_buf = |app: &mut App| {
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
        term.draw(|f| app.render(f)).unwrap();
        term.backend().buffer().clone()
    };
    let dimmed = render_buf(&mut app);
    app.inline_protocol = crate::iterm2_inline::InlineImageProtocol::Kitty;
    let lit = render_buf(&mut app);
    let card = app.file_finder.as_ref().unwrap().last_rect;
    let luma = |c: ratatui::style::Color| match c {
        ratatui::style::Color::Rgb(r, g, b) => u32::from(r) + u32::from(g) + u32::from(b),
        _ => 0,
    };
    let status = 39;
    assert!(status > card.bottom(), "status bar is off the card");
    assert!(
        (0..120).any(|x| luma(dimmed[(x, status)].fg) < luma(lit[(x, status)].fg)),
        "the scrim sinks the status bar"
    );
    for x in 0..120 {
        if matches!(lit[(x, status)].fg, ratatui::style::Color::Rgb(..)) {
            assert!(
                luma(dimmed[(x, status)].fg) <= luma(lit[(x, status)].fg),
                "nothing behind the card gets brighter ({x})"
            );
        }
    }
}

/// The Find bar's caret waits while a pop-up covers it, and the pictures'
/// caret rule agrees with the frame's.
#[test]
fn no_find_bar_caret_blinks_through_a_popup() {
    use crate::app::popups::Popup;
    for p in Popup::ALL {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = app_with_open_file(tmp.path(), "a.txt", "one\ntwo\n");
        app.focus_pane(Pane::Editor);
        app.open_editor_find();
        app.editor_find.as_mut().unwrap().query_selected = false;
        app.cursor_blink.poke();
        draw(&mut app, 120, 40);
        let find_caret = app.find_bar_caret().expect("the bar has the caret");
        assert!(app.cursor_should_be_visible(), "no pop-up is open yet");
        let _hook = super::popups::open(&mut app, p);
        app.cursor_blink.poke();
        draw(&mut app, 120, 40);
        let shown = app.last_frame_cursor.map(|at| (at.x, at.y));
        assert_ne!(shown, Some(find_caret), "{p:?}");
        assert_eq!(app.cursor_should_be_visible(), shown.is_some(), "{p:?}");
    }
}

/// #2669: no pane caret blinks through any pop-up on boxed or Loch themes,
/// `cursor_should_be_visible` agrees with the frame, and the ConnectDialog
/// password prompt keeps its own caret in its field.
#[test]
fn no_pane_caret_blinks_through_a_popup() {
    use crate::app::popups::Popup;
    let draw_caret = |app: &mut App| {
        let backend = super::CaretBackend {
            inner: ratatui::backend::TestBackend::new(120, 40),
            caret_shown: false,
        };
        let mut term = ratatui::Terminal::new(backend).unwrap();
        app.cursor_blink.poke();
        term.draw(|f| app.render(f)).unwrap();
        let shown = term.backend().caret_shown;
        let at = ratatui::backend::Backend::get_cursor_position(term.backend_mut()).unwrap();
        (shown, (at.x, at.y))
    };
    let mut wrong = Vec::new();
    for theme in [
        crate::theme::Theme::BLACK,
        crate::theme::Theme::from_id("loch"),
    ] {
        for p in Popup::ALL {
            let tmp = tempfile::tempdir().unwrap();
            let file = tmp.path().join("a.txt");
            std::fs::write(&file, "one\ntwo\n").unwrap();
            let mut app = App::new(tmp.path().to_path_buf()).unwrap();
            app.apply_theme(theme);
            app.editor.open_in_new_tab(&file).unwrap();
            app.focus_pane(Pane::Editor);
            let (shown, editor_caret) = draw_caret(&mut app);
            assert!(shown, "the editor's caret shows with no pop-up open");
            let _hook = super::popups::open(&mut app, p);
            let (shown, at) = draw_caret(&mut app);
            if shown && at == editor_caret {
                wrong.push(format!("{p:?} on {}", theme.id()));
            }
            assert_eq!(
                app.cursor_should_be_visible(),
                shown,
                "{p:?} on {}: the pictures' caret rule must agree with the frame's",
                theme.id()
            );
        }
    }
    assert!(
        wrong.is_empty(),
        "the editor's caret blinked through these pop-ups: {}",
        wrong.join(", ")
    );

    // #2669 review: ConnectDialog places its own caret in its password field.
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("a.txt");
    std::fs::write(&file, "one\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_in_new_tab(&file).unwrap();
    app.focus_pane(Pane::Editor);
    let mut dialog = crate::widgets::connect_dialog::ConnectDialog::new(String::from("devbox"));
    dialog.set_prompt(
        crate::remote_connect::PromptKind::Password,
        String::from("devbox's password:"),
    );
    app.connect_dialog = Some(dialog);
    let (shown, at) = draw_caret(&mut app);
    let field = app
        .connect_dialog
        .as_ref()
        .and_then(|d| d.cursor_screen_pos())
        .expect("the dialog places its caret in its field");
    assert!(shown, "the frame shows the dialog's caret");
    assert_eq!(at, field, "at the field, not at the editor's caret");
    assert!(
        app.cursor_should_be_visible(),
        "the pictures put the dialog's caret back after drawing"
    );
}

/// Terminal profile picker anchors under the maximized or active pane's own
/// caret button rather than a hidden placeholder at index 0.
#[test]
fn the_profile_picker_anchors_under_the_pane_that_owns_the_caret() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.split_terminal().unwrap();
    app.split_terminal().unwrap();
    app.terminal_pane_maximized = true;
    assert_eq!(
        app.active_terminal, 2,
        "the newest pane is the maximized one"
    );
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(180, 40)).unwrap();
    term.draw(|f| app.render(f)).unwrap();

    let caret = app.panel_hits.profile_buttons[2];
    assert!(caret.width > 0, "the maximized pane paints a profile caret");
    assert_eq!(
        app.panel_hits.profile_buttons[0],
        ratatui::layout::Rect::default(),
        "hidden pane holds a placeholder"
    );
    assert_eq!(
        app.terminal_caret_origin(2),
        (caret.x, caret.y + 1),
        "dropdown anchors under the visible caret"
    );

    app.terminal_pane_maximized = false;
    term.draw(|f| app.render(f)).unwrap();
    let rightmost = app.panel_hits.profile_buttons[2];
    assert!(rightmost.x > app.panel_hits.profile_buttons[0].x);
    assert_eq!(
        app.terminal_caret_origin(2),
        (rightmost.x, rightmost.y + 1),
        "each side-by-side pane anchors under its own caret"
    );
}

/// Zoxide jump anchors over the Explorer sidebar column (not centered), and
/// both jump and add-folder branches canonicalize symlinked rows identically.
#[test]
fn zoxide_jump_anchors_over_explorer_and_canonicalizes_both_modes() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.handle_explorer_shortcut(key(KeyCode::Char('z'), KeyModifiers::SUPER));
    assert!(app.zoxide_jump.is_some(), "precondition: popup is open");

    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let popup = app.zoxide_jump.as_ref().unwrap().last_rect;
    assert_eq!(
        popup.x, app.tree.last_area.x,
        "jump popup left-anchors to Explorer column"
    );
    assert!(
        popup.y <= app.tree.last_area.y,
        "jump popup drops from top of Explorer"
    );

    // Jump and add-folder branches both canonicalize a symlinked zoxide row.
    let real = tmp.path().canonicalize().unwrap().join("real");
    std::fs::create_dir(&real).unwrap();
    let link = tmp.path().canonicalize().unwrap().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();

    let mut jump = crate::widgets::zoxide_jump::ZoxideJump::new();
    jump.set_results(Some(vec![link.clone()]));
    app.zoxide_jump = Some(jump);
    app.zoxide_add_folder = false;
    app.apply_zoxide_jump_selection();
    // The row's folder is checked off the input thread first (#949).
    super::explorer::settle_path_check(&mut app);
    let jumped = app.roots.primary().to_path_buf();

    let mut app2 = App::new(tmp.path().to_path_buf()).unwrap();
    let mut jump2 = crate::widgets::zoxide_jump::ZoxideJump::new();
    jump2.set_results(Some(vec![link.clone()]));
    app2.zoxide_jump = Some(jump2);
    app2.zoxide_add_folder = true;
    app2.apply_zoxide_jump_selection();
    super::explorer::settle_path_check(&mut app2);
    let added = app2
        .roots
        .iter()
        .find(|r| r.ends_with("real") || r.ends_with("link"))
        .expect("the folder was added")
        .to_path_buf();

    assert_eq!(jumped, added, "both branches store the same spelling");
    assert_eq!(jumped, link.canonicalize().unwrap());
}

/// Authenticated OSC 133 shell commands record text, exit status, and
/// duration in durable command history, and Ctrl+Shift+H searches and types
/// the selected entry into the shell.
#[test]
fn finished_commands_land_in_durable_history_and_the_popup_types_them() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.command_history =
        crate::command_history::CommandHistory::load(&tmp.path().join("hist.jsonl"));
    let tok = "0123456789abcdef0123456789abcdef";
    let script = format!(
        "printf '\\033]133;A;croft={tok}\\007$ \\033]133;B;croft={tok}\\007kubectl get pods\\n\\033]133;C;croft={tok}\\007'; sleep 1; printf 'out\\n\\033]133;D;0;croft={tok}\\007'; read x; echo typed-$x; sleep 30"
    );
    // Retry bounded times if reader deschedules across the full sleep (#65/#154).
    let mut entry = None;
    for attempt in 0..3 {
        app.command_history.entries.clear();
        app.terminals[0] =
            crate::widgets::terminal::PtyTerminal::new_running_with_osc_token_for_test(
                "/bin/sh",
                &[String::from("-c"), script.clone()],
                tmp.path(),
                tok,
            )
            .unwrap();
        crate::test_budget::await_spawned(
            crate::test_budget::tests::SHELL_PAINT_BASE,
            "the finished command to reach the history store",
            || {
                app.drain_terminal_bells();
                !app.command_history.is_empty()
            },
        );
        let e = app.command_history.entries[0].clone();
        assert_eq!(
            e.cmd, "kubectl get pods",
            "the typed text travels with the completion"
        );
        assert_eq!(e.exit, Some(0));
        if e.dur_ms >= 500 {
            entry = Some(e);
            break;
        }
        assert!(
            attempt < 2,
            "duration must cover the C→D gap on some attempt; every run measured under 500ms (last: {})",
            e.dur_ms
        );
    }
    let _ = entry.expect("an attempt produced a full-gap measurement");

    app.focus_pane(Pane::Terminal);
    app.handle_terminal_key(key(
        KeyCode::Char('h'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ));
    assert!(
        app.command_history_popup.is_some(),
        "Ctrl+Shift+H must open the history popup"
    );
    type_keys(&mut app, "pods");
    let picked = app
        .command_history_popup
        .as_ref()
        .and_then(|p| p.selected_entry())
        .map(|e| e.cmd.clone());
    assert_eq!(picked.as_deref(), Some("kubectl get pods"));
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(
        app.command_history_popup.is_none(),
        "Enter closes the popup"
    );
    app.terminals[0].write_input(b"\n");
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "the typed command to reach the shell",
        || {
            app.terminals[0]
                .grid_lines()
                .0
                .iter()
                .any(|l| l.contains("typed-kubectl get pods"))
        },
    );
}

/// #250, #310: `open_debug_config_picker` discovers compounds, lists them in
/// their own id space, routes valid multi-member compounds through the launch
/// path, and reports missing compound members as a config error.
#[test]
fn the_picker_lists_compounds_and_selecting_one_reports_why_it_cannot_launch() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join(".vscode")).unwrap();
    std::fs::write(
        tmp.path().join(".vscode/launch.json"),
        r#"{ "configurations": [
            { "name": "Server", "type": "python", "request": "launch", "program": "s.py" },
            { "name": "Client", "type": "python", "request": "launch", "program": "c.py" }
        ],
        "compounds": [
            { "name": "Full Stack", "configurations": ["Server", "Client"] },
            { "name": "Broken", "configurations": ["Server", "Missing"] }
        ]}"#,
    )
    .unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    app.open_debug_config_picker();
    let picker = app.list_picker.as_ref().expect("picker open");
    assert_eq!(
        picker.rows.len(),
        6,
        "zero-config entry + two configurations + two compounds + Add Configuration"
    );
    let compound_row = picker
        .rows
        .iter()
        .find(|r| r.label.starts_with("Full Stack"))
        .expect("the compound is listed");
    assert!(
        compound_row.label.contains("Server"),
        "{}",
        compound_row.label
    );
    assert!(
        compound_row.id.starts_with("compound:"),
        "{}",
        compound_row.id
    );

    let idx = picker
        .rows
        .iter()
        .position(|r| r.label.starts_with("Full Stack"))
        .unwrap();
    app.list_picker.as_mut().unwrap().selected = idx;
    app.confirm_list_picker();
    assert!(
        app.status.contains("started no sessions") || app.status.starts_with("Debugging compound"),
        "compound went down the launch path: {}",
        app.status
    );
    assert!(!app.status.contains("#310"), "{}", app.status);

    app.open_debug_config_picker();
    let bad = app
        .list_picker
        .as_ref()
        .unwrap()
        .rows
        .iter()
        .position(|r| r.label.starts_with("Broken"))
        .expect("second compound is listed");
    app.list_picker.as_mut().unwrap().selected = bad;
    app.confirm_list_picker();
    assert!(
        app.status.contains("Missing"),
        "error names missing member: {}",
        app.status
    );
}

/// #618: Switch Profile opens the Profiles picker with Default first, a New
/// Profile entry, and no workspace-clear entry in a fresh workspace.
#[test]
fn the_profiles_picker_offers_the_default_and_a_new_profile() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.run_command(crate::widgets::command_palette::Command::SwitchProfile);
    let picker = app.list_picker.as_ref().expect("picker open");
    assert!(matches!(
        picker.purpose,
        crate::widgets::list_picker::ListPurpose::Profiles
    ));
    let ids: Vec<&str> = picker.rows.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids.first(), Some(&"profile:"), "Default comes first");
    assert!(ids.contains(&"new"));
    assert!(
        !ids.contains(&"workspace-clear"),
        "no workspace choice to clear in a fresh workspace"
    );
}

/// #863 negative: a palette the user opens themselves mid-tour is theirs:
/// Esc closes it and the tour goes on.
#[test]
fn esc_in_a_palette_the_user_opened_keeps_the_tour() {
    let _guard = relay_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let home = tempfile::tempdir().unwrap();
    with_relay_home(home.path(), || {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        let _settings = own_settings(&mut app);
        app.start_demo();
        app.settle_workspace_load();
        assert!(
            app.command_palette.is_none(),
            "fixture: step 1 opens no modal"
        );
        app.open_command_palette();
        app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
            .unwrap();
        assert!(app.command_palette.is_none());
        assert!(app.tour.is_some(), "the tour goes on");
        app.finish_tour();
        app.settle_workspace_load();
    });
}

/// The user's menu commands head the palette while the query is empty, in
/// menu order, and are not pinned once a query narrows the list.
#[test]
fn the_palette_lists_the_user_menu_commands_first_until_a_query_is_typed() {
    use crate::widgets::command_palette::{Command, PaletteItem};
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.open_command_palette();
    let palette = app.command_palette.as_mut().unwrap();
    palette.set_pinned(vec![Command::UnfoldAll, Command::FoldAll]);
    let first: Vec<_> = palette.results.iter().take(2).cloned().collect();
    assert_eq!(
        first,
        [
            PaletteItem::Builtin(Command::UnfoldAll),
            PaletteItem::Builtin(Command::FoldAll),
        ]
    );
    assert!(palette.is_pinned(&first[0]));
    palette.set_query("fold");
    assert!(
        !palette.is_pinned(&first[0]),
        "a query ranks by match, not pin"
    );
}

/// The palette macro recorder and Vim's `q` share a single recording state
/// so starting with one and stopping with the other never desynchronizes.
#[test]
fn the_palette_and_vim_recorders_are_one_recording_not_two() {
    let (mut app, tmp) = vim_app("one\ntwo\n");
    app.macros_path = tmp.path().join("macros.json");

    type_keys(&mut app, "qa");
    assert!(app.macro_recording.is_some());
    app.run_command(crate::widgets::command_palette::Command::MacroStartStopRecording);
    assert!(app.macro_recording.is_none(), "the palette stopped it");

    type_keys(&mut app, "qb");
    assert_eq!(
        app.macro_recording.as_ref().map(|r| r.register),
        Some(Some('b')),
        "vim sees the real state and opens register b"
    );

    app.run_command(crate::widgets::command_palette::Command::MacroStartStopRecording);
    app.run_command(crate::widgets::command_palette::Command::MacroStartStopRecording);
    assert!(app.macro_recording.is_some(), "palette started one");
    type_char(&mut app, 'q');
    assert!(
        app.macro_recording.is_none(),
        "a bare q stops what the palette started"
    );
}

/// #952: macros started/stopped via the palette replay editor-scoped palette
/// commands whole while excluding the stopping session, focus-leaving
/// commands, and palette sessions dismissed by a mouse click.
#[test]
fn palette_macro_recording_filters_palette_sessions_and_focus_changes() {
    let palette = key(
        KeyCode::Char('p'),
        KeyModifiers::SUPER | KeyModifiers::SHIFT,
    );
    let none = |code| key(code, KeyModifiers::NONE);
    let run_palette_query = |app: &mut App, query: &str| {
        app.handle_key(palette).unwrap();
        type_keys(app, query);
        app.handle_key(none(KeyCode::Enter)).unwrap();
    };

    // Start/stop from palette with an in-editor Transform to Uppercase command.
    let tmp = tempfile::tempdir().unwrap();
    {
        let mut app = app_with_open_file(tmp.path(), "names.txt", "alice\nbob\ncarol\ndave\neve\n");
        app.macros_path = tmp.path().join("macros.json");
        run_palette_query(&mut app, "Macro: Start/Stop Recording");
        assert!(app.macro_recording.is_some());
        app.handle_key(none(KeyCode::Home)).unwrap();
        type_keys(&mut app, "- ");
        run_palette_query(&mut app, "Transform to Uppercase");
        app.handle_key(none(KeyCode::Down)).unwrap();
        run_palette_query(&mut app, "Macro: Start/Stop Recording");
        assert!(app.macro_recording.is_none());
        assert_eq!(app.editor.lines[0], "- ALICE");
        app.replay_last_macro(4);
        assert!(app.command_palette.is_none());
        assert_eq!(
            app.editor.lines[..5],
            ["- ALICE", "- BOB", "- CAROL", "- DAVE", "- EVE"]
        );
    }

    // A palette command that leaves the editor is excluded from the macro.
    {
        let mut app = app_with_open_file(tmp.path(), "focus.txt", "alice\nbob\n");
        app.macros_path = tmp.path().join("macros2.json");
        run_palette_query(&mut app, "Macro: Start/Stop Recording");
        type_keys(&mut app, "x");
        run_palette_query(&mut app, "Terminal: Focus Terminal");
        assert!(app.focus != Pane::Editor, "the command left the editor");
        app.focus_pane(Pane::Editor);
        type_keys(&mut app, "y");
        run_palette_query(&mut app, "Macro: Start/Stop Recording");
        app.replay_last_macro(1);
        assert!(app.focus == Pane::Editor, "replay stays in the editor");
        assert!(
            app.editor.lines[0].starts_with("xyxy"),
            "{:?}",
            app.editor.lines
        );
    }

    // A palette closed by a click drops held palette keys without recording.
    {
        let mut app = app_with_open_file(tmp.path(), "click.txt", "alice\n");
        app.run_command(crate::widgets::command_palette::Command::MacroStartStopRecording);
        app.handle_key(palette).unwrap();
        type_keys(&mut app, "delete line");
        let held = |app: &App| app.macro_recording.as_ref().unwrap().palette_keys.len();
        assert!(held(&app) > 0, "an open palette session is held");
        app.command_palette = None;
        app.handle_mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::Moved,
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(held(&app), 0);
        assert!(app.macro_recording.as_ref().unwrap().recorded.is_empty());
    }
}

/// A repo at `root` whose `a.rs` is unmerged: both branches add a
/// function at the same spot, and git's default conflict style writes the
/// functions' shared `}` once, below the markers.
fn both_added_conflict(root: &std::path::Path) {
    let base = "fn a() {\n    x();\n}\n\nfn tail() {\n    z();\n}\n";
    let add = |f: &str| {
        base.replace(
            "fn tail",
            &format!("fn {f}() {{\n    {f}();\n}}\n\nfn tail"),
        )
    };
    git_init(root);
    git_ok(root, &["config", "user.name", "t"]);
    git_ok(root, &["config", "user.email", "t@t"]);
    git_ok(root, &["config", "merge.conflictStyle", "merge"]);
    std::fs::write(root.join("a.rs"), base).unwrap();
    git_ok(root, &["add", "-A"]);
    git_ok(root, &["commit", "-qm", "base"]);
    git_ok(root, &["checkout", "-qb", "feature"]);
    std::fs::write(root.join("a.rs"), add("from_branch")).unwrap();
    git_ok(root, &["commit", "-qam", "branch"]);
    git_ok(root, &["checkout", "-q", "main"]);
    std::fs::write(root.join("a.rs"), add("from_main")).unwrap();
    git_ok(root, &["commit", "-qam", "main"]);
    assert!(
        !git_succeeds(root, &["merge", "-q", "feature"]),
        "the merge must conflict"
    );
}

/// The conflict's footer row in `app`'s editor, with the shared `}` git
/// wrote below it.
fn shared_brace_footer(app: &App) -> usize {
    let footer = app
        .editor
        .lines
        .iter()
        .position(|l| l.starts_with(">>>>>>>"))
        .unwrap();
    assert_eq!(
        app.editor.lines[footer + 1],
        "}",
        "git wrote the shared `}}` below the markers"
    );
    footer
}

/// Both branches' functions, each whole and closed.
const BOTH_ADDED_RESOLVED: &str = "fn a() {\n    x();\n}\n\nfn from_main() {\n    from_main();\n}\n\n\
     fn from_branch() {\n    from_branch();\n}\n\nfn tail() {\n    z();\n}";

/// #107: Merge: Accept Incoming / Accept Both resolve conflicts at the caret
/// with the Complete Merge pointer, keep both functions closed when git
/// shares a trailing `}` (as one undo step), and read git stages from the
/// file's own repo even when Source Control points at another workspace root.
#[test]
fn palette_merge_accept_incoming_and_both_resolve_conflicts() {
    use crate::widgets::command_palette::Command;

    // Simple conflict: Accept Incoming and Accept Both.
    let tmp = tempfile::tempdir().unwrap();
    let mut inc = app_with_open_file(tmp.path(), "a.rs", CONFLICTED_BODY);
    inc.editor.cursor_row = 1;
    inc.run_command(Command::MergeAcceptIncoming);
    assert_eq!(inc.editor.lines, ["fn main() {", "    theirs();", "}"]);
    assert_eq!(
        inc.status,
        "Accepted incoming change — all conflicts resolved; \"Merge: Complete Merge\" stages the file"
    );

    let mut both = app_with_open_file(tmp.path(), "b.rs", CONFLICTED_BODY);
    both.editor.cursor_row = 3;
    both.run_command(Command::MergeAcceptBoth);
    assert_eq!(
        both.editor.lines,
        ["fn main() {", "    ours();", "    theirs();", "}"]
    );

    // Git conflict with shared trailing `}`: resolves cleanly in one undo step.
    let git_tmp = tempfile::tempdir().unwrap();
    let repo = git_tmp.path().join("repo");
    let other = git_tmp.path().join("other");
    std::fs::create_dir(&repo).unwrap();
    std::fs::create_dir(&other).unwrap();
    git_init(&other);
    both_added_conflict(&repo);

    let mut app = App::new(repo.clone()).unwrap();
    app.editor.open_pinned(&repo.join("a.rs")).unwrap();
    app.focus_pane(Pane::Editor);
    app.editor.cursor_row = shared_brace_footer(&app) - 1;
    app.run_command(Command::MergeAcceptBoth);
    assert_eq!(app.editor.lines.join("\n"), BOTH_ADDED_RESOLVED);
    assert_eq!(
        app.status,
        "Accepted both changes — all conflicts resolved; \"Merge: Complete Merge\" stages the file"
    );
    assert!(app.editor.undo(), "resolution is one undo step");
    assert!(app.editor.lines.iter().any(|l| l.starts_with("<<<<<<<")));

    // Multi-root workspace: stages are still read from the file's own repo.
    app.add_workspace_folder(other.clone());
    app.settle_workspace_load();
    app.active_scm_root = other;
    app.editor.cursor_row = shared_brace_footer(&app) - 1;
    app.run_command(Command::MergeAcceptBoth);
    assert_eq!(app.editor.lines.join("\n"), BOTH_ADDED_RESOLVED);
}

/// The palette's rows for `query`, then Esc.
fn palette_rows_852(app: &mut App, query: &str) -> Vec<String> {
    open_palette_852(app);
    type_keys(app, query);
    let rows = app
        .command_palette
        .as_ref()
        .map(|p| p.results.iter().map(|i| i.title().to_string()).collect())
        .unwrap_or_default();
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    rows
}

/// #852 (comment 2): the palette query "layout" finds all Customize Layout
/// commands, toggles flip visibility/position without opening the Customize
/// Layout popup (and round-trip cleanly), and Panel Alignment / Quick Input
/// Position pickers apply selections by keyboard.
#[test]
fn palette_layout_commands_discover_toggle_pick_and_keep_popup_closed() {
    use crate::widgets::command_palette::Command;

    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let titles = palette_rows_852(&mut app, "layout");
    for want in [
        "View: Customize Layout…",
        "View: Toggle Activity Bar Visibility",
        "View: Toggle Status Bar Visibility",
        "View: Toggle Primary Side Bar Position",
        "View: Set Panel Alignment…",
        "View: Set Quick Input Position…",
    ] {
        assert!(
            titles.iter().any(|t| t == want),
            "\"layout\" must find {want:?}; got {titles:?}"
        );
    }

    // Toggles via keyboard Enter flip state and never pop up Customize Layout.
    app.activity_bar_visible = true;
    app.status_bar_visible = true;
    app.side_bar_position = SideBarPosition::Left;
    for query in [
        "toggle status bar visibility",
        "toggle activity bar visibility",
        "toggle primary side bar position",
    ] {
        open_palette_852(&mut app);
        type_keys(&mut app, query);
        app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
            .unwrap();
        assert!(
            app.context_menu.is_none(),
            "{query} must not open Customize Layout popup"
        );
    }
    assert!(!app.status_bar_visible);
    assert!(!app.activity_bar_visible);
    assert_eq!(app.side_bar_position, SideBarPosition::Right);

    // Direct run_command round-trips every toggle back to initial state.
    for cmd in [
        Command::ToggleActivityBar,
        Command::ToggleStatusBar,
        Command::ToggleSideBarPosition,
    ] {
        app.run_command(cmd);
        assert!(app.context_menu.is_none(), "{cmd:?} keeps popup closed");
    }
    assert!(app.activity_bar_visible);
    assert!(app.status_bar_visible);
    assert_eq!(app.side_bar_position, SideBarPosition::Left);

    // Alignment and Quick Input Position pickers driven by keyboard.
    app.panel_alignment = PanelAlignment::Center;
    app.quick_input_position = QuickInputPosition::Top;
    open_palette_852(&mut app);
    type_keys(&mut app, "set panel alignment");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(app.list_picker.is_some());
    type_keys(&mut app, "justify");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.panel_alignment, PanelAlignment::Justify);

    open_palette_852(&mut app);
    type_keys(&mut app, "set quick input position");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(app.list_picker.is_some());
    type_keys(&mut app, "center");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.quick_input_position, QuickInputPosition::Center);
}

/// #852 (comment 3): palette Close Other Editors (respecting pinned tabs and
/// pushing onto the reopen stack), Close Editors to the Right (including the
/// rightmost-tab no-op), Close Saved Editors (keeping dirty tabs unwritten),
/// and Close All Editors.
#[test]
fn palette_close_editor_commands_handle_others_right_saved_and_all() {
    // Close Other Editors: plain active tab.
    {
        let (mut app, _tmp) = tabs_app_852(&["a.rs", "b.rs", "c.rs", "d.rs"]);
        app.editor.select(1);
        let ran = run_palette_top_match(&mut app, "View: Close Other Editors in Group");
        assert_eq!(tab_names_852(&app.editor), ["b.rs"], "ran {ran:?}");
        assert_eq!(app.status, "Closed 3 other tabs");
    }

    // Close Other Editors: preserves pinned tabs and records closed ones.
    {
        let (mut app, tmp) = tabs_app_852(&["a.rs", "b.rs", "c.rs", "d.rs"]);
        app.dispatch_menu_action(MenuAction::ToggleTabPin(0), tmp.path().to_path_buf());
        app.editor.select(2);
        run_palette_top_match(&mut app, "View: Close Other Editors in Group");
        assert_eq!(tab_names_852(&app.editor), ["a.rs", "c.rs"]);
        assert!(app.editor.editors[0].pinned, "pinned a.rs survives");
        assert_eq!(app.editor.active_index(), 1, "c.rs stays active");
        let reopen: Vec<String> = app
            .closed_tabs
            .iter()
            .map(|t| t.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(reopen, ["b.rs", "d.rs"]);
        assert_eq!(app.status, "Closed 2 other tabs");
    }

    // Close Editors to the Right: middle tab vs last tab no-op.
    {
        let (mut app, _tmp) = tabs_app_852(&["a.rs", "b.rs", "c.rs", "d.rs"]);
        app.editor.select(1);
        let ran = run_palette_top_match(&mut app, "View: Close Editors to the Right in Group");
        assert_eq!(tab_names_852(&app.editor), ["a.rs", "b.rs"], "ran {ran:?}");
        assert_eq!(app.editor.active_index(), 1);
        assert_eq!(app.status, "Closed 2 tabs to the right");
        app.closed_tabs.clear();
        run_palette_top_match(&mut app, "View: Close Editors to the Right in Group");
        assert_eq!(tab_names_852(&app.editor), ["a.rs", "b.rs"]);
        assert!(app.closed_tabs.is_empty());
        assert_eq!(app.status, "No tabs to the right to close");
    }

    // Close Saved Editors keeps dirty tab unwritten.
    {
        let (mut app, tmp) = tabs_app_852(&["a.rs", "b.rs", "c.rs"]);
        app.editor.select(1);
        type_into_active_tab_852(&mut app);
        let ran = run_palette_top_match(&mut app, "View: Close Saved Editors in Group");
        assert_eq!(tab_names_852(&app.editor), ["b.rs"], "ran {ran:?}");
        assert!(app.editor.dirty);
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("b.rs")).unwrap(),
            "x\n"
        );
        assert_eq!(app.status, "Closed 2 saved tabs");
    }

    // Close All Editors closes every tab.
    {
        let (mut app, _tmp) = tabs_app_852(&["a.rs", "b.rs", "c.rs"]);
        let ran = run_palette_top_match(&mut app, "View: Close All Editors");
        assert!(app.editor.is_blank_initial(), "ran {ran:?}");
        assert_eq!(app.status, "Closed 3 tabs");
    }
}

/// #852 (comment 3): the palette dynamically offers Pin Editor vs Unpin
/// Editor by active tab state, pins leftmost and unpins in place, and Keep
/// Editor promotes a preview tab.
#[test]
fn palette_pin_unpin_and_keep_editor_commands() {
    let (mut app, tmp) = tabs_app_852(&["a.rs", "b.rs", "c.rs"]);

    // Unpinned active tab offers Pin Editor (not Unpin Editor).
    let rows = palette_rows_852(&mut app, "pin editor");
    assert!(rows.iter().any(|t| t == "View: Pin Editor"), "{rows:?}");
    assert!(!rows.iter().any(|t| t == "View: Unpin Editor"), "{rows:?}");

    let ran = run_palette_top_match(&mut app, "View: Pin Editor");
    assert!(app.editor.pinned, "ran {ran:?}");
    assert_eq!(tab_names_852(&app.editor), ["c.rs", "a.rs", "b.rs"]);
    assert_eq!(app.status, "Pinned tab");

    // Pinned active tab offers Unpin Editor (not Pin Editor).
    let rows = palette_rows_852(&mut app, "pin editor");
    assert!(rows.iter().any(|t| t == "View: Unpin Editor"), "{rows:?}");
    assert!(!rows.iter().any(|t| t == "View: Pin Editor"), "{rows:?}");

    let ran = run_palette_top_match(&mut app, "View: Unpin Editor");
    assert!(!app.editor.pinned, "ran {ran:?}");
    assert_eq!(
        app.editor.path.as_deref().and_then(Path::file_name),
        Some(std::ffi::OsStr::new("c.rs"))
    );
    assert_eq!(app.status, "Unpinned tab");

    // Menu ToggleTabPin also flips the offered palette row.
    let idx = app.editor.active_index();
    app.dispatch_menu_action(MenuAction::ToggleTabPin(idx), tmp.path().to_path_buf());
    assert!(app.editor.pinned);
    let rows = palette_rows_852(&mut app, "pin editor");
    assert!(rows.iter().any(|t| t == "View: Unpin Editor"), "{rows:?}");

    // View: Keep Editor keeps a preview tab open.
    let p = tmp.path().join("p.rs");
    std::fs::write(&p, "x\n").unwrap();
    app.editor.open_preview(&p).unwrap();
    assert!(app.editor.preview);
    let ran = run_palette_top_match(&mut app, "View: Keep Editor");
    assert!(!app.editor.preview, "ran {ran:?}");
    assert_eq!(app.status, "Kept tab open");
}

/// #852 (comment 3) negative: the group-scoped tab commands act on the
/// focused split only. The other split's tabs, including its copy of a file
/// the command closes here, stay exactly as they were.
#[test]
fn palette_tab_commands_leave_the_other_split_alone() {
    for (title, active) in [
        ("View: Close Other Editors in Group", "c.rs"),
        ("View: Close Editors to the Right in Group", "c.rs"),
        ("View: Close Saved Editors in Group", "c.rs"),
        ("View: Pin Editor", "c.rs"),
        ("View: Unpin Editor", "b.rs"),
        ("View: Keep Editor", "p.rs"),
    ] {
        let (mut app, _tmp) = split_tabs_app_852(active);
        let before = tabs_snapshot_852(&app);
        let ran = run_palette_top_match(&mut app, title);
        assert_eq!(ran.as_deref(), Some(title));
        let after = tabs_snapshot_852(&app);
        assert!(after.2, "{title}: still split");
        assert_ne!(after.0[0], before.0[0], "{title} changed the focused group");
        assert_eq!(
            after.0[1..],
            before.0[1..],
            "{title} must leave the other split alone"
        );
    }
}

/// View Bookmarks handles empty state, lists every open tab's marks,
/// navigates with Home/End, filters as you type, and jumps cleanly while
/// dropping any destination selection or secondary carets.
#[test]
fn bookmark_picker_lists_filters_navigates_and_jumps_cleanly() {
    use crate::widgets::command_palette::Command;
    use crate::widgets::list_picker::ListPurpose;

    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.txt");
    let b = tmp.path().join("b.txt");
    std::fs::write(&a, "alpha\nbeta\ngamma\n").unwrap();
    std::fs::write(&b, "one\ntwo\nthree\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    // Empty state: no picker, status says so.
    app.run_command(Command::ViewBookmarks);
    assert!(app.list_picker.is_none());
    assert!(app.status.contains("No bookmarks"), "was {:?}", app.status);

    // Mark line 2 in a.txt (with a selection + extra caret left on a.txt) and line 3 in b.txt.
    app.editor.open(&a).unwrap();
    app.editor.cursor_row = 1;
    app.toggle_bookmark();
    app.editor.cursor_row = 0;
    app.editor.add_cursor_below();
    app.editor.select_all();
    assert!(app.editor.selection.is_some());
    assert!(!app.editor.carets.is_empty());

    app.editor.open_in_new_tab(&b).unwrap();
    app.editor.cursor_row = 2;
    app.toggle_bookmark();

    app.run_command(Command::ViewBookmarks);
    let picker = app.list_picker.as_ref().expect("picker opens");
    assert_eq!(picker.purpose, ListPurpose::Bookmark);
    let labels: Vec<&str> = picker.rows.iter().map(|r| r.label.as_str()).collect();
    assert_eq!(labels, ["a.txt:2  beta", "b.txt:3  three"]);

    // End / Home navigation.
    app.handle_key(key(KeyCode::End, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.list_picker.as_ref().unwrap().selected, 1);
    app.handle_key(key(KeyCode::Home, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.list_picker.as_ref().unwrap().selected, 0);

    // Typing narrows the list.
    type_keys(&mut app, "b.txt");
    let picker = app.list_picker.as_ref().expect("picker stays open");
    assert_eq!(picker.visible_count(), 1);
    assert_eq!(
        picker.selected_row().map(|r| r.label.as_str()),
        Some("b.txt:3  three")
    );
    app.dismiss_list_picker();

    // Jumping to a.txt drops both its old selection and its extra carets.
    app.run_command(Command::ViewBookmarks);
    app.list_picker.as_mut().unwrap().selected = 0;
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.path.as_deref(), Some(a.as_path()));
    assert_eq!(app.editor.cursor_row, 1);
    assert!(app.editor.selection.is_none(), "selection dropped on jump");
    assert!(app.editor.carets.is_empty(), "extra carets dropped on jump");
}

/// View All Bookmarks (and Cmd+K Shift+B in either case) lists evicted
/// preview marks and closed-tab marks, decodes UTF-16 BOM files like the
/// editor does, and skips files past the 50 MiB size cap.
#[test]
fn bookmark_picker_view_all_includes_closed_evicted_and_utf16_files() {
    use crate::widgets::command_palette::Command;

    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.txt");
    let b = tmp.path().join("b.txt");
    std::fs::write(&a, "alpha\nbeta\n").unwrap();
    std::fs::write(&b, "one\ntwo\n").unwrap();

    // Evicted preview tab: hidden from ViewBookmarks, listed by ViewAllBookmarks.
    {
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.editor.open_preview(&a).unwrap();
        app.editor.cursor_row = 1;
        app.editor.toggle_bookmark();
        app.editor.open_preview(&b).unwrap();
        assert!(
            !app.editor
                .editors
                .iter()
                .any(|e| e.path.as_deref() == Some(a.as_path())),
            "preview moved on to b.txt"
        );
        app.run_command(Command::ViewBookmarks);
        assert!(app.list_picker.is_none());
        assert!(app.status.contains("No bookmarks"), "was {:?}", app.status);
        app.run_command(Command::ViewAllBookmarks);
        assert!(app.list_picker.is_some());
        assert_eq!(app.pending_bookmarks.len(), 1);
        assert_eq!(app.pending_bookmarks[0].path, a);
        assert_eq!(app.pending_bookmarks[0].line, 2);
        let target = app.pending_bookmarks[0].clone();
        app.list_picker = None;
        app.jump_to_bookmark(target);
        assert_eq!(app.editor.path.as_deref(), Some(a.as_path()));
        assert_eq!(app.editor.cursor_row, 1);
    }

    // Closed tab retains marks in ViewAllBookmarks while ViewBookmarks stays empty.
    {
        let mut closed_app = App::new(tmp.path().to_path_buf()).unwrap();
        closed_app.editor.open(&a).unwrap();
        closed_app.editor.cursor_row = 0;
        closed_app.editor.toggle_bookmark();
        let tab = closed_app.editor.active_index();
        assert!(closed_app.editor.close_tab(tab));
        closed_app.run_command(Command::ViewBookmarks);
        assert!(closed_app.list_picker.is_none());
        closed_app.run_command(Command::ViewAllBookmarks);
        assert_eq!(closed_app.pending_bookmarks.len(), 1);
        assert_eq!(closed_app.pending_bookmarks[0].path, a);
        assert_eq!(closed_app.pending_bookmarks[0].line, 1);
    }

    // Cmd+K Shift+B opens View All Bookmarks for both 'B' and 'b'.
    for c in ['B', 'b'] {
        let mut chord_app = App::new(tmp.path().to_path_buf()).unwrap();
        chord_app
            .closed_bookmarks
            .insert(a.clone(), [1].into_iter().collect());
        chord_app
            .handle_key(key(KeyCode::Char('k'), KeyModifiers::SUPER))
            .unwrap();
        chord_app
            .handle_key(key(KeyCode::Char(c), KeyModifiers::SHIFT))
            .unwrap();
        assert!(chord_app.list_picker.is_some(), "{c:?} opens all bookmarks");
    }

    // Closed files read like the editor: UTF-16 BOM decoded, >50 MiB skipped.
    {
        let u16_path = tmp.path().join("u16.txt");
        let big = tmp.path().join("big.log");
        let mut utf16 = vec![0xFF, 0xFE];
        for u in "alpha\nb\u{e9}ta\n".encode_utf16() {
            utf16.extend(u.to_le_bytes());
        }
        std::fs::write(&u16_path, utf16).unwrap();
        std::fs::File::create(&big)
            .unwrap()
            .set_len(50 * 1024 * 1024 + 1)
            .unwrap();
        let mut enc_app = App::new(tmp.path().to_path_buf()).unwrap();
        enc_app
            .closed_bookmarks
            .insert(u16_path, [2].into_iter().collect());
        enc_app
            .closed_bookmarks
            .insert(big, [1].into_iter().collect());
        enc_app.run_command(Command::ViewAllBookmarks);
        let picker = enc_app.list_picker.as_ref().expect("u16.txt is listed");
        let labels: Vec<&str> = picker.rows.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(labels, ["u16.txt:2  b\u{e9}ta"]);
    }
}

/// View Bookmarks lists marks across split groups (switching focus to the
/// owning group on Enter), deduplicates a mark shared by two groups, and
/// lands inside a symbol tab when that tab owns the mark.
#[test]
fn bookmark_picker_handles_split_groups_dedup_and_symbol_tabs() {
    use crate::widgets::command_palette::Command;

    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.txt");
    let b = tmp.path().join("b.txt");
    std::fs::write(&a, "alpha\nbeta\ngamma\n").unwrap();
    std::fs::write(&b, "one\ntwo\nthree\n").unwrap();

    // Split groups: lists both groups' marks and switches group on Enter.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&a).unwrap();
    app.editor.cursor_row = 1;
    app.editor.toggle_bookmark();
    app.split_editor();
    // Same line bookmarked in both groups deduplicates to a single row.
    app.editor.cursor_row = 1;
    app.editor.toggle_bookmark();
    assert!(app.editor.is_bookmarked(1));
    app.run_command(Command::ViewBookmarks);
    let dedup_labels: Vec<&str> = app
        .list_picker
        .as_ref()
        .unwrap()
        .rows
        .iter()
        .map(|r| r.label.as_str())
        .collect();
    assert_eq!(dedup_labels, ["a.txt:2  beta"], "shared mark listed once");
    app.dismiss_list_picker();

    app.editor.open_preview(&b).unwrap();
    app.editor.cursor_row = 2;
    app.editor.toggle_bookmark();
    let focused = app.editor_layout.active_dfs_index();
    app.run_command(Command::ViewBookmarks);
    let labels: Vec<&str> = app
        .list_picker
        .as_ref()
        .unwrap()
        .rows
        .iter()
        .map(|r| r.label.as_str())
        .collect();
    assert_eq!(labels, ["a.txt:2  beta", "b.txt:3  three"]);
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_ne!(app.editor_layout.active_dfs_index(), focused);
    assert_eq!(app.editor.path.as_deref(), Some(a.as_path()));
    assert_eq!(app.editor.cursor_row, 1);
    assert!(app.editor.is_bookmarked(1));
    assert_eq!(app.status, "Bookmark at line 2");

    // Symbol tab holding a mark jumps into the symbol tab, not the file tab.
    let py = tmp.path().join("a.py");
    std::fs::write(&py, "def f():\n    return 1\n\ndef g():\n    return 2\n").unwrap();
    let mut sym_app = App::new(tmp.path().to_path_buf()).unwrap();
    sym_app.editor.open(&py).unwrap();
    sym_app.open_symbol_tab_for("g".into(), 3, 4);
    assert!(sym_app.editor.symbol_view.is_some());
    let symbol_tab = sym_app.editor.active_index();
    sym_app.editor.cursor_row = 4;
    sym_app.editor.toggle_bookmark();
    let file_tab = sym_app
        .editor
        .editors
        .iter()
        .position(|e| e.symbol_view.is_none() && e.path.as_deref() == Some(py.as_path()))
        .expect("the file's own tab");
    sym_app.editor.select(file_tab);
    assert!(!sym_app.editor.is_bookmarked(4));

    sym_app.run_command(Command::ViewBookmarks);
    let sym_labels: Vec<&str> = sym_app
        .list_picker
        .as_ref()
        .unwrap()
        .rows
        .iter()
        .map(|r| r.label.as_str())
        .collect();
    assert_eq!(sym_labels, ["a.py:5  return 2"]);
    sym_app
        .handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(sym_app.editor.active_index(), symbol_tab);
    assert_eq!(sym_app.editor.cursor_row, 4);
    assert!(sym_app.editor.is_bookmarked(4));
}

/// A stale closed bookmark pointing at a FIFO with no writer must be skipped
/// without blocking the UI thread, while regular files still list normally.
#[cfg(unix)]
#[test]
fn bookmark_picker_skips_a_fifo_without_blocking() {
    use crate::widgets::command_palette::Command;
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.txt");
    std::fs::write(&a, "alpha\n").unwrap();
    let fifo = tmp.path().join("pipe.txt");
    let c_fifo = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: `c_fifo` is a valid NUL-terminated path in a private tempdir.
    assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);
    let (tx, rx) = std::sync::mpsc::channel();
    let root = tmp.path().to_path_buf();
    let a_clone = a.clone();
    let fifo_clone = fifo.clone();
    std::thread::spawn(move || {
        let mut app = App::new(root).unwrap();
        app.closed_bookmarks
            .insert(a_clone, [1].into_iter().collect());
        app.closed_bookmarks
            .insert(fifo_clone, [1].into_iter().collect());
        app.run_command(Command::ViewAllBookmarks);
        let labels: Vec<String> = app
            .list_picker
            .as_ref()
            .map(|p| p.rows.iter().map(|r| r.label.clone()).collect())
            .unwrap_or_default();
        let _ = tx.send(labels);
    });
    let labels = rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("ViewAllBookmarks must not block on a FIFO without a writer");
    assert_eq!(labels, ["a.txt:1  alpha"]);
}

/// Enter opens the row's own path: a file name that is not UTF-8 used to
/// turn into replacement characters on the way and fail to open.
#[cfg(target_os = "linux")]
#[test]
fn the_bookmark_picker_opens_a_file_whose_name_is_not_utf8() {
    use crate::widgets::command_palette::Command;
    use std::os::unix::ffi::OsStrExt;
    let tmp = tempfile::tempdir().unwrap();
    let odd = tmp.path().join(std::ffi::OsStr::from_bytes(b"caf\xe9.txt"));
    let other = tmp.path().join("other.txt");
    std::fs::write(&odd, "one\ntwo\n").unwrap();
    std::fs::write(&other, "x\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&odd).unwrap();
    app.editor.cursor_row = 1;
    app.editor.toggle_bookmark();
    app.editor.open_in_new_tab(&other).unwrap();
    app.run_command(Command::ViewBookmarks);
    assert!(app.list_picker.is_some(), "the picker opens");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.status, "Bookmark at line 2");
    assert_eq!(app.editor.path.as_deref(), Some(odd.as_path()));
    assert_eq!(app.editor.cursor_row, 1);
}

/// #2062 (card 8): every palette command as the palette knows it, saved in
/// `golden/commands.txt`. Each row is one command in palette order: its
/// place there, its variant, id, title and extra search words, its hint as
/// macOS and Linux show it, and the groups it is in. The Customize Layout
/// rows follow in the popup's order. The command-table refactor must leave
/// the file byte-identical; rewrite it with `CROFT_BLESS=1` only after a
/// change meant to move a command. Like the screen goldens and the key
/// ledger, it runs on Linux, where the goldens module is built; it spells
/// both platforms' hints itself, so the macOS spelling is checked there too.
#[cfg(target_os = "linux")]
#[test]
fn every_command_matches_the_saved_registry() {
    use crate::command_registry::{ALL_COMMANDS, LAYOUT_COMMANDS, hint_for_platform};
    use std::fmt::Write as _;
    let mut text = String::from(
        "# Every palette command: src/app/tests/palette.rs. Rewrite with CROFT_BLESS=1 after a change meant to move one.\n\
         # palette place | variant | id | title | keyword | macOS hint | Linux hint | groups\n",
    );
    for (place, cmd) in ALL_COMMANDS.iter().enumerate() {
        let hint = cmd.keybinding_hint();
        let groups: Vec<&str> = [
            (LAYOUT_COMMANDS.contains(cmd), "layout"),
            (cmd.skips_the_shell(), "skips-the-shell"),
            (cmd.is_codeql(), "codeql"),
        ]
        .into_iter()
        .filter_map(|(member, group)| member.then_some(group))
        .collect();
        let row = format!(
            "{place} | {cmd:?} | {} | {} | {} | {} | {} | {}",
            cmd.id(),
            cmd.title(),
            cmd.keyword(),
            hint_for_platform(hint, true),
            hint_for_platform(hint, false),
            groups.join(" "),
        );
        writeln!(text, "{}", row.trim_end()).unwrap();
    }
    text.push_str("# Customize Layout, in the popup's order\n");
    for cmd in LAYOUT_COMMANDS {
        writeln!(text, "layout | {cmd:?}").unwrap();
    }
    super::golden::check_text("commands", &text);
}

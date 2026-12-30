//! Unsaved work: hot exit, backups, untitled buffers, quit prompts and
//! session restore.

use super::*;

/// #862, #1290: quitting with nothing unsaved — including a clean file, an
/// emptied untitled buffer, and a focused PROBLEMS panel — exits immediately,
/// and `unsaved_count` tracks dirty buffers accurately.
#[test]
fn ctrl_q_quits_immediately_when_nothing_unsaved() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    assert_eq!(app.unsaved_count(), 0, "a fresh blank buffer is clean");
    app.focus_pane(Pane::Editor);
    type_keys(&mut app, "x");
    assert_eq!(
        app.unsaved_count(),
        1,
        "an edited buffer counts as one unsaved file"
    );
    app.handle_key(key(KeyCode::Backspace, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.lines, [""], "setup: emptied untitled buffer");
    press_ctrl_q(&mut app);
    assert!(app.quit, "emptied untitled buffer does not hold up a quit");
    assert_eq!(app.pending_unsaved, None);

    let mut clean = app_with_open_file(tmp.path(), "a.txt", "alpha\n");
    clean.focus_pane(Pane::Editor);
    clean
        .handle_key(key(KeyCode::Char('q'), KeyModifiers::CONTROL))
        .unwrap();
    assert!(
        clean.quit,
        "with the editor focused and clean, Ctrl+Q quits"
    );
    assert_eq!(clean.pending_unsaved, None, "nothing to ask about");

    let mut problems = focused_terminal_app(tmp.path());
    problems.bottom_panel_tab = BottomPanelTab::Problems;
    problems
        .handle_key(key(KeyCode::Char('q'), KeyModifiers::CONTROL))
        .unwrap();
    assert!(problems.quit, "Ctrl+Q quits when the panel shows PROBLEMS");
}

/// #862: Ctrl+Q with unsaved work opens the quit prompt naming the file(s),
/// captures input until answered, cancels on Esc or N (ignoring Ctrl+D),
/// discards on D without writing disk, and saves every split on S before quitting.
#[test]
fn quit_prompt_guards_unsaved_tabs_cancel_discard_and_save_all() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, a) = app_with_unsaved_file(tmp.path());
    press_ctrl_q(&mut app);
    assert!(!app.quit, "an unsaved buffer must not be dropped by Ctrl+Q");
    assert_eq!(app.pending_unsaved, Some(UnsavedExit::Quit));
    let screen = draw_screen(&mut app, 160, 40);
    assert!(screen.contains("UNSAVED CHANGES"), "{screen}");
    assert!(screen.contains("1 file has unsaved changes"), "{screen}");
    assert!(
        screen.contains("a.txt"),
        "the prompt names the file:\n{screen}"
    );
    // The prompt owns the keyboard: typing, another Ctrl+Q, and Ctrl+D do nothing.
    let before = app.editor.lines.clone();
    type_keys(&mut app, "zz");
    press_ctrl_q(&mut app);
    app.handle_key(key(KeyCode::Char('d'), KeyModifiers::CONTROL))
        .unwrap();
    assert_eq!(app.editor.lines, before);
    assert!(!app.quit, "Ctrl+D is not the D answer");

    // Esc and N both cancel while preserving edits and leaving disk untouched.
    for cancel in [
        key(KeyCode::Esc, KeyModifiers::NONE),
        key(KeyCode::Char('n'), KeyModifiers::NONE),
    ] {
        if app.pending_unsaved.is_none() {
            press_ctrl_q(&mut app);
        }
        app.handle_key(cancel).unwrap();
        assert!(!app.quit);
        assert_eq!(app.pending_unsaved, None, "the prompt closed");
        assert!(app.editor.dirty, "the edits are still there");
        assert_eq!(app.editor.lines[0], "xalpha");
    }
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "alpha\n");

    // D quits without writing anything.
    press_ctrl_q(&mut app);
    app.handle_key(key(KeyCode::Char('d'), KeyModifiers::NONE))
        .unwrap();
    assert!(app.quit);
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "alpha\n");

    // S saves every unsaved buffer across splits and then quits.
    let tmp2 = tempfile::tempdir().unwrap();
    let (mut split_app, sa) = app_with_unsaved_file(tmp2.path());
    let sb = tmp2.path().join("b.txt");
    std::fs::write(&sb, "bravo\n").unwrap();
    split_app.split_editor();
    split_app.editor.open_pinned(&sb).unwrap();
    type_keys(&mut split_app, "y");
    assert!(split_app.editor_layout.is_split(), "setup: two groups");
    press_ctrl_q(&mut split_app);
    assert!(!split_app.quit);
    let screen = draw_screen(&mut split_app, 160, 40);
    assert!(screen.contains("2 files have unsaved changes"), "{screen}");
    split_app
        .handle_key(key(KeyCode::Char('s'), KeyModifiers::NONE))
        .unwrap();
    assert!(
        split_app.quit,
        "saved everything, so it quits: {}",
        split_app.status
    );
    assert_eq!(std::fs::read_to_string(&sa).unwrap(), "xalpha\n");
    assert_eq!(std::fs::read_to_string(&sb).unwrap(), "ybravo\n");
}

/// #862, #1427: closing an unsaved tab via Cmd+W or middle-click asks first,
/// swallows clicks on other tabs behind the modal, and keeps edits on Esc.
#[test]
fn closing_unsaved_tab_prompts_on_cmd_w_middle_click_and_blocks_clicks_behind() {
    use crossterm::event::MouseButton;
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _) = app_with_unsaved_file(tmp.path());
    let b = tmp.path().join("b.txt");
    std::fs::write(&b, "bravo\n").unwrap();
    app.editor.open_pinned(&b).unwrap();
    app.editor.select(0);
    draw_screen(&mut app, 160, 40);
    let row = app.editor.tab_strip_y_for_test();
    let col = app.editor.close_screen_x(1).expect("b.txt's close button");

    app.handle_key(key(KeyCode::Char('w'), KeyModifiers::SUPER))
        .unwrap();
    assert_eq!(app.editor.tab_count(), 2, "nothing closed yet");
    assert!(matches!(
        app.pending_unsaved,
        Some(UnsavedExit::CloseTab { idx: 0, .. })
    ));
    assert_ne!(app.status, "Closed tab");
    let screen = draw_screen(&mut app, 160, 40);
    assert!(screen.contains("This tab has unsaved changes"), "{screen}");

    left_click(&mut app, col, row);
    assert_eq!(app.editor.tab_count(), 2, "click behind modal went nowhere");
    assert!(app.pending_unsaved.is_some(), "the prompt is still asking");

    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.tab_count(), 2);
    assert_eq!(app.editor.lines[0], "xalpha", "the edits are kept");
    draw_screen(&mut app, 160, 40);
    left_click(&mut app, col, row);
    assert_eq!(app.editor.tab_count(), 1, "with no prompt it closes b.txt");

    let (mut tabs_app, _tmp2) = three_tab_app("[]");
    tabs_app.editor.editors[0].lines[0] = String::from("edited");
    tabs_app.editor.editors[0].dirty = true;
    let a = tab_cell(&tabs_app, 0);
    press(&mut tabs_app, MouseButton::Middle, a);
    assert!(
        tabs_app.pending_unsaved.is_some(),
        "middle-click opens the unsaved prompt"
    );
    assert_eq!(tab_names(&tabs_app), ["a.py", "b.txt", "c.txt"]);
}

/// Croft Loch: the prompt is a card tinted amber: its title is bold amber
/// text after a warning glyph on the raised tone, not an inverted chip, and
/// its key prompts take the tones (S, the safe default, in the accent).
#[test]
fn croft_loch_draws_the_unsaved_prompt_as_a_tinted_card() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _) = app_with_unsaved_file(tmp.path());
    app.theme = crate::theme::Theme::from_id("loch");
    let t = crate::theme::tones(app.theme).unwrap();
    press_ctrl_q(&mut app);
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let buf = term.backend().buffer();
    let find = |needle: &str| {
        let chars: Vec<String> = needle.chars().map(String::from).collect();
        let n = chars.len() as u16;
        (0..buf.area.height).find_map(|y| {
            (0..buf.area.width.saturating_sub(n))
                .find(|&x| (0..n).all(|i| buf[(x + i, y)].symbol() == chars[usize::from(i)]))
                .map(|x| (x, y))
        })
    };
    let (x, y) = find("UNSAVED CHANGES").expect("the title is drawn");
    let amber = Color::Rgb(0xe7, 0xa7, 0x3c);
    assert_eq!(buf[(x, y)].fg, amber);
    assert_eq!(buf[(x, y)].bg, t.raised(), "no chip");
    assert!(buf[(x, y)].modifier.contains(Modifier::BOLD));
    assert_eq!(
        buf[(x - 2, y)].symbol(),
        "\u{ea6c}",
        "after the warning glyph"
    );
    let (sx, sy) = find("[S]").expect("the save key");
    assert_eq!(buf[(sx + 1, sy)].fg, t.accent());
}

/// Draw one frame of `app` and return the terminal and where the real
/// cursor was left, which is what a screen reader follows.
fn draw_and_cursor(
    app: &mut App,
) -> (
    ratatui::Terminal<ratatui::backend::TestBackend>,
    ratatui::layout::Position,
) {
    let mut term = draw_terminal(app, 100, 30);
    let pos = term.get_cursor_position().unwrap();
    (term, pos)
}

/// #1584: with no dialog the editor is announced and screen-reader-off stays
/// quiet; with screen reader on, close-tab and quit prompts announce their
/// files and keys once with the cursor on the announcement line.
#[test]
fn unsaved_and_quit_prompts_are_announced_and_mode_off_stays_quiet() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _) = app_with_unsaved_file(tmp.path());

    // No dialog: editor snapshot; screen reader off announces nothing on prompt.
    let snap = app.a11y_snapshot();
    assert_eq!(snap.focus, "Editor a.txt");
    assert_eq!(snap.line.map(|(n, _)| n), Some(1));
    app.handle_key(key(KeyCode::Char('w'), KeyModifiers::SUPER))
        .unwrap();
    assert!(app.pending_unsaved.is_some());
    draw_and_cursor(&mut app);
    assert!(app.announcer.line.is_empty(), "mode off announces nothing");
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(app.pending_unsaved.is_none());
    assert_eq!(app.a11y_snapshot().focus, "Editor a.txt");

    // Screen reader on: close-tab prompt announces once with cursor on the line.
    app.screen_reader = true;
    draw_and_cursor(&mut app);
    app.handle_key(key(KeyCode::Char('w'), KeyModifiers::SUPER))
        .unwrap();
    assert!(app.pending_unsaved.is_some(), "setup: the prompt opened");
    let (_term, cursor) = draw_and_cursor(&mut app);
    let said = app.announcer.line.clone();
    for part in [
        "Unsaved changes",
        "This tab has unsaved changes: a.txt",
        "S, Save and close",
        "D, Don't save",
        "Escape, cancel",
    ] {
        assert!(said.contains(part), "{part:?} missing from {said:?}");
    }
    let (x, y) = app.announce_pos.expect("the status bar shows the line");
    assert_eq!((cursor.x, cursor.y), (x, y), "the cursor sits on the line");
    let snap = app.a11y_snapshot();
    assert!(!app.announcer.update(snap, None), "said once per change");

    // Quit prompt names the file and its own verbs.
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    press_ctrl_q(&mut app);
    let snap = app.a11y_snapshot();
    assert_eq!(snap.focus, "Unsaved changes");
    let item = snap.item.unwrap_or_default();
    for part in [
        "1 file has unsaved changes: a.txt",
        "S, Save all and quit",
        "D, Discard and quit",
    ] {
        assert!(item.contains(part), "{part:?} missing from {item:?}");
    }
}

/// #1584, #2670: Source Control discard, Replace All, stash-drop, and
/// terminal-paste confirmations announce their actions and keys, trimming
/// overlong paths or replacement strings in the middle so keys stay intact.
#[test]
fn confirmations_and_long_prompts_announce_actions_and_keep_keys() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.screen_reader = true;

    app.pending_discard = Some(PendingDiscard {
        root: std::path::PathBuf::new(),
        rel_path: String::from("src/seed.txt"),
        untracked: false,
        staged: false,
    });
    let snap = app.a11y_snapshot();
    assert_eq!(snap.focus, "Discard changes?");
    assert_eq!(
        snap.item.as_deref(),
        Some(
            "This will overwrite your local changes from HEAD. src/seed.txt. \
             Y, yes, discard. N or Escape, no"
        )
    );

    // Overlong path is cut in the middle while keeping the keys.
    app.pending_discard = Some(PendingDiscard {
        root: std::path::PathBuf::new(),
        rel_path: format!("src/{}/seed.txt", "deeply/nested".repeat(30)),
        untracked: false,
        staged: false,
    });
    draw_and_cursor(&mut app);
    let said = app.announcer.line.clone();
    assert!(said.starts_with("Discard changes?"), "{said}");
    assert!(
        said.contains("… Y, yes, discard. N or Escape, no"),
        "the keys survive: {said}"
    );
    assert!(said.contains('…'), "the path is what was cut: {said}");
    app.pending_discard = None;

    app.request_discard_all_source_control();
    let snap = app.a11y_snapshot();
    assert_eq!(snap.focus, "Discard all changes?");
    assert!(
        snap.item
            .as_deref()
            .unwrap_or_default()
            .ends_with("Y, yes, discard all. N or Escape, no"),
        "{:?}",
        snap.item
    );
    app.pending_discard_all = false;

    app.search.replace = String::from("total");
    app.pending_replace_all = Some((3, 2, 1));
    let snap = app.a11y_snapshot();
    assert_eq!(snap.focus, "Replace all?");
    let item = snap.item.unwrap_or_default();
    assert!(
        item.starts_with(
            "Replace 3 occurrence(s) across 2 file(s) with \"total\"? \
             Files are rewritten on disk. \
             1 open file(s) with unsaved changes"
        ),
        "{item}"
    );
    assert!(
        item.ends_with("… Enter or Y, replace. Escape, cancel"),
        "{item}"
    );
    assert!(item.chars().count() <= crate::a11y::MAX_LINE, "{item}");

    app.search.replace = "x".repeat(400);
    app.pending_replace_all = Some((3, 2, 0));
    let item = app.a11y_snapshot().item.unwrap_or_default();
    assert!(item.chars().count() <= crate::a11y::MAX_LINE, "{item}");
    assert!(
        item.ends_with("Enter or Y, replace. Escape, cancel"),
        "{item}"
    );
    app.pending_replace_all = None;

    app.pending_stash_drop = Some(PendingStashDrop {
        root: tmp.path().to_path_buf(),
        oid: String::from("0123abcd"),
        label: String::from("stash@{0}: WIP on main"),
    });
    let snap = app.a11y_snapshot();
    assert_eq!(snap.focus, "Drop stash?");
    assert_eq!(
        snap.item.as_deref(),
        Some(
            "stash@{0}: WIP on main. This permanently deletes the stash. \
             Y, yes, drop it. N or Escape, no"
        )
    );
    app.pending_stash_drop = None;

    app.pending_terminal_paste = Some(b"echo a\necho b\n".to_vec());
    let snap = app.a11y_snapshot();
    assert_eq!(snap.focus, "Paste 2 lines into the terminal?");
    assert_eq!(
        snap.item.as_deref(),
        Some(
            "Each line break is an Enter here, so the lines run as they land. \
             echo a; echo b. \
             Y or Enter, paste. L, paste as one line. N or Escape, cancel"
        )
    );
}

/// #1584, #2670: the Settings editor announces layer & row; one-line and
/// multi-step input prompts announce instructions without echoing typed text;
/// the connect dialog announces prompts & errors without leaking passwords.
#[test]
fn settings_input_prompts_and_connect_dialog_are_announced() {
    use crate::widgets::input_prompt::{InputPrompt, InputPurpose};
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.screen_reader = true;

    app.open_settings_editor();
    let ed = app.settings_editor.as_mut().unwrap();
    ed.set_query(String::from("auto save"));
    let key_name = ed.selected_row().unwrap().key.replace('_', " ");
    let snap = app.a11y_snapshot();
    assert_eq!(snap.focus, "Settings, writing to user");
    let item = snap.item.unwrap_or_default();
    assert!(item.starts_with(&format!("{key_name}, ")), "{item}");
    assert!(
        [", default", ", user"].iter().any(|l| item.ends_with(l)),
        "{item}"
    );
    app.settings_editor.as_mut().unwrap().target = crate::config_layers::LayerKind::Workspace;
    assert_eq!(app.a11y_snapshot().focus, "Settings, writing to workspace");

    // Opening a choice picker over the settings editor speaks the picker and
    // updates as the user moves through choices.
    app.settings_editor
        .as_mut()
        .unwrap()
        .set_query(String::from("locale"));
    app.handle_settings_editor_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.list_picker.is_some() && app.settings_editor.is_some());
    let first_choice = app.a11y_snapshot();
    assert_eq!(first_choice.focus, "Language");
    app.handle_key(key(KeyCode::Down, KeyModifiers::NONE))
        .unwrap();
    let second_choice = app.a11y_snapshot();
    assert_eq!(second_choice.focus, "Language");
    assert_ne!(first_choice.item, second_choice.item);
    app.list_picker = None;
    app.settings_editor = None;

    // One-line prompt does not re-read typed input.
    app.input_prompt = Some(InputPrompt::new(
        InputPurpose::PullRequestNumber,
        "Review Pull Request",
        "number or URL",
    ));
    let before = app.a11y_snapshot();
    assert_eq!(before.focus, "Review Pull Request");
    assert_eq!(
        before.item.as_deref(),
        Some("number or URL. Enter to confirm, Escape to cancel")
    );
    app.input_prompt.as_mut().unwrap().value = String::from("12");
    assert_eq!(app.a11y_snapshot(), before, "typing is not re-read");
    app.input_prompt = None;

    // Multi-step prompt under the same title announces the next step's instruction.
    app.open_input_prompt(InputPrompt::new(
        InputPurpose::AddRemoteName,
        "Add Remote",
        "Remote name (e.g. origin)",
    ));
    draw_and_cursor(&mut app);
    let first = app.announcer.line.clone();
    assert!(first.contains("Remote name (e.g. origin)"), "{first}");
    app.input_prompt.as_mut().unwrap().value = String::from("upstream");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    let p = app.input_prompt.as_ref().expect("the URL step opened");
    assert_eq!(p.title, "Add Remote");
    assert_eq!(
        app.a11y_snapshot().item.as_deref(),
        Some("Remote URL. Enter to confirm, Escape to cancel")
    );
    draw_and_cursor(&mut app);
    let second = app.announcer.line.clone();
    assert_ne!(second, first);
    assert!(second.contains("Remote URL"), "{second}");
    assert!(!second.contains("upstream"), "the typed value is not read");
    app.input_prompt = None;

    // Connect dialog reads its question and error, never the typed password.
    let mut dialog = crate::widgets::connect_dialog::ConnectDialog::new(String::from("devbox"));
    dialog.set_prompt(
        crate::remote_connect::PromptKind::Password,
        String::from("dev@devbox's password:"),
    );
    for c in "hunter2".chars() {
        dialog.push_input_char(c);
    }
    app.connect_dialog = Some(dialog);
    let snap = app.a11y_snapshot();
    assert_eq!(snap.focus, "Connect to devbox");
    let item = snap.item.unwrap_or_default();
    assert!(item.contains("dev@devbox's password:"), "{item}");
    assert!(
        item.ends_with("Type the answer. Enter, send. Escape, cancel"),
        "{item}"
    );
    assert!(
        !item.contains("hunter2"),
        "the password is never read: {item}"
    );

    let mut failed = crate::widgets::connect_dialog::ConnectDialog::new(String::from("devbox"));
    failed.set_failed(String::from("Permission denied (publickey)"));
    app.connect_dialog = Some(failed);
    let item = app.a11y_snapshot().item.unwrap_or_default();
    assert!(item.contains("Permission denied (publickey)"), "{item}");
}

/// #1584, #2670: pickers announce distinguishing row details (F1 scroll,
/// workspace symbol container/location, `:42`, Delete Branch), edit approvals
/// announce their current step, and stacked confirms dispatch top-first.
#[test]
fn pickers_approval_and_stacked_confirms_are_announced() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    app.shortcuts_modal = Some(crate::widgets::shortcuts::ShortcutsModal::default());
    let first = app.a11y_snapshot().item.unwrap_or_default();
    assert!(first.contains(": "), "a shortcut is read: {first}");
    let modal = app.shortcuts_modal.as_mut().unwrap();
    modal.last_content_height = 400;
    modal.last_inner_height = 10;
    modal.scroll_down(10);
    assert_ne!(
        first,
        app.a11y_snapshot().item.unwrap_or_default(),
        "scrolling reads the next shortcut"
    );
    app.shortcuts_modal = None;

    let mut ws = crate::widgets::workspace_symbols::WorkspaceSymbolPicker::new(
        tmp.path().to_path_buf(),
        "new",
    );
    ws.set_results(vec![crate::lsp::manager::WorkspaceSymbolItem {
        name: String::from("new"),
        kind: crate::lsp::manager::OutlineKind::Function,
        path: tmp.path().join("src/b.rs"),
        line: 41,
        character: 4,
        container: Some(String::from("Parser")),
    }]);
    app.workspace_symbols = Some(ws);
    assert_eq!(
        app.a11y_snapshot().item.as_deref(),
        Some("new, in Parser, src/b.rs:42")
    );
    app.workspace_symbols = None;

    let mut sym =
        crate::widgets::symbol_picker::SymbolPicker::new(PathBuf::from("a.rs"), Vec::new());
    sym.query = String::from(":42");
    app.go_to_symbol = Some(sym);
    assert_eq!(app.a11y_snapshot().item.as_deref(), Some("Go to line 42"));
    app.go_to_symbol = None;

    app.branch_picker = Some(crate::widgets::branch_picker::BranchPicker::new(vec![
        crate::git::BranchInfo {
            display: String::from("feature"),
            checkout_name: String::from("feature"),
            is_current: false,
            is_remote: false,
            track: None,
        },
    ]));
    app.branch_purpose = crate::app::BranchPurpose::Delete;
    let snap = app.a11y_snapshot();
    assert_eq!(snap.focus, "Delete Branch", "named for what Enter does");
    assert_eq!(snap.item.as_deref(), Some("feature"));
    app.branch_picker = None;

    // Incoming agent edit proposal and its deny-with-reason state.
    let file = tmp.path().join("a.rs");
    std::fs::write(&file, "let x = 1;\n").unwrap();
    let _hook = queue_edit_proposal(&mut app, tmp.path(), &file, "1", "2");
    assert!(app.approval_ui.is_some(), "setup: the popup opened");
    let snap = app.a11y_snapshot();
    assert_eq!(snap.focus, "claude-code wants to edit a.rs");
    assert_eq!(snap.line, None, "not the editor under the popup");
    let item = snap.item.unwrap_or_default();
    for part in ["Enter, approve", "Escape, deny", "R, deny with a reason"] {
        assert!(item.contains(part), "{part:?} missing from {item:?}");
    }
    app.approval_ui.as_mut().unwrap().reason = Some(String::from("no"));
    assert_eq!(
        app.a11y_snapshot().item.as_deref(),
        Some("Type the reason. Enter, send. Escape, back")
    );

    // Run-block confirm stacked over broadcast confirm takes keys first.
    let tmp2 = tempfile::tempdir().unwrap();
    let mut md = markdown_fence_app(tmp2.path());
    assert!(run_palette_row_titled(
        &mut md,
        "Markdown: Run Code Block at Cursor"
    ));
    assert!(md.pending_run_block.is_some(), "setup: the block confirms");
    md.pending_broadcast_enable = true;
    assert_eq!(md.a11y_snapshot().focus, "Run this block?");
    md.handle_key(key(KeyCode::Char('n'), KeyModifiers::NONE))
        .unwrap();
    assert!(md.pending_run_block.is_none(), "N answered the block");
    assert!(md.pending_broadcast_enable, "the broadcast question stays");
    assert_eq!(md.a11y_snapshot().focus, "Broadcast input to all panes?");
    md.handle_key(key(KeyCode::Char('n'), KeyModifiers::NONE))
        .unwrap();
    assert!(!md.pending_broadcast_enable);
    assert!(!md.broadcast_input);
}

/// #2670: screen reader mode read the pane behind eight pop-ups (the
/// connect dialog, F1, the branch picker, command history, Jump to
/// Directory, the process list and both symbol pickers) and had nothing to
/// say for the stash-drop and terminal-paste questions. Every pop-up is read
/// in place of what it covers.
#[test]
fn every_popup_is_read_instead_of_the_pane_behind_it() {
    use crate::app::popups::Popup;
    let mut behind_read = Vec::new();
    for p in Popup::ALL {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("notes.txt");
        std::fs::write(&file, "one\n").unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.editor.open(&file).unwrap();
        app.focus_pane(Pane::Editor);
        let behind = app.a11y_snapshot();
        let _hook = super::popups::open(&mut app, p);
        let snap = app.a11y_snapshot();
        if snap.focus == behind.focus && snap.item == behind.item {
            behind_read.push(format!("{p:?} ({:?})", snap.focus));
        }
    }
    assert!(
        behind_read.is_empty(),
        "screen reader mode read the pane behind these pop-ups: {}",
        behind_read.join(", ")
    );
}

/// #2673 review (CodeRabbit): with the terminal focused, screen reader mode
/// left the real cursor on the shell's cursor under the branch picker,
/// command history, Jump to Directory, the process list and both symbol
/// pickers, so a reader that follows the cursor read the shell and never
/// the pop-up. Under every pop-up the cursor now sits on the announcement,
/// or on a caret the pop-up places in a field of its own.
#[cfg(unix)]
#[test]
fn the_screen_reader_cursor_leaves_the_shell_for_every_popup() {
    use crate::app::popups::Popup;
    let mut stayed = Vec::new();
    for p in Popup::ALL {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.terminals[0] = crate::widgets::terminal::PtyTerminal::new_running(
            "/bin/sh",
            &[String::from("-c"), String::from("sleep 30")],
            tmp.path(),
        )
        .unwrap();
        app.active_terminal = 0;
        app.show_terminal = true;
        app.focus_pane(Pane::Terminal);
        app.screen_reader = true;
        let (_term, before) = draw_and_cursor(&mut app);
        let shell = app.terminals[0]
            .screen_cursor()
            .expect("the shell's cursor shows");
        assert_eq!(
            (before.x, before.y),
            shell,
            "setup: the cursor is the shell's"
        );
        let _hook = super::popups::open(&mut app, p);
        let (_term, at) = draw_and_cursor(&mut app);
        let announced = app.announce_pos;
        assert!(announced.is_some(), "{p:?}: the status bar shows its line");
        let own_caret = app.cursor_should_be_visible();
        if (at.x, at.y) == shell || (!own_caret && Some((at.x, at.y)) != announced) {
            stayed.push(format!("{p:?}"));
        }
    }
    assert!(
        stayed.is_empty(),
        "the cursor was not on the announcement under: {}",
        stayed.join(", ")
    );
}

/// What the one hot-exit backup of `root` holds.
fn the_hot_exit_backup(cache: &std::path::Path, root: &std::path::Path) -> crate::hot_exit::Backup {
    let files = hot_exit_files(cache, root);
    assert_eq!(files.len(), 1, "one backup: {files:?}");
    crate::hot_exit::Backup::load(&files[0]).unwrap()
}

/// #862, #1593: clean buffers create no backup or directory; unsaved edits
/// wait until settled, write owner-only (0o600) with no `sheet_cells` for
/// text tabs, do not rewrite on ticks or caret moves, rewrite on new edits,
/// and remove the backup once saved.
#[test]
fn hot_exit_backup_write_settle_dedup_clean_and_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.txt");
    let app = app_with_open_file(tmp.path(), "a.txt", "alpha\n");
    let mut app = with_hot_exit(app, cache.path());

    settle_hot_exit(&mut app);
    assert!(hot_exit_files(cache.path(), tmp.path()).is_empty());
    assert!(
        !crate::paths::workspace_dir(cache.path(), tmp.path()).exists(),
        "clean buffer creates not even the directory"
    );

    type_keys(&mut app, "x");
    app.tick_hot_exit(std::time::Instant::now());
    assert!(
        hot_exit_files(cache.path(), tmp.path()).is_empty(),
        "not while the edit is fresh"
    );
    settle_hot_exit(&mut app);

    let backup = the_hot_exit_backup(cache.path(), tmp.path());
    assert_eq!(backup.buffers.len(), 1);
    let tab = &backup.buffers[0].tab;
    assert_eq!(tab.path.as_deref(), Some(a.as_path()));
    assert!(tab.dirty);
    assert_eq!(
        tab.unsaved_text.as_deref().unwrap().lines().next(),
        Some("xalpha")
    );
    assert_eq!((tab.cursor_row, tab.cursor_col), (0, 1));
    assert!(tab.sheet_cells.is_empty());

    let file = hot_exit_files(cache.path(), tmp.path()).remove(0);
    let raw = std::fs::read_to_string(&file).unwrap();
    assert!(!raw.contains("sheet_cells"), "{raw}");
    let mode = std::fs::metadata(&file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600, "it holds unsaved text: owner-only");
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "alpha\n");
    assert!(!app.quit);

    // Unchanged buffer is not rewritten on ticks or caret movement; next edit is.
    std::fs::write(&file, "sentinel").unwrap();
    settle_hot_exit(&mut app);
    app.handle_key(key(KeyCode::Right, KeyModifiers::NONE))
        .unwrap();
    settle_hot_exit(&mut app);
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "sentinel",
        "not rewritten while unchanged"
    );
    type_keys(&mut app, "y");
    settle_hot_exit(&mut app);
    let rewritten = crate::hot_exit::Backup::load(&file).unwrap();
    assert!(
        rewritten.buffers[0]
            .tab
            .unsaved_text
            .as_deref()
            .unwrap()
            .contains("xaylpha")
    );

    // Saving removes the backup.
    app.handle_key(key(KeyCode::Char('s'), KeyModifiers::CONTROL))
        .unwrap();
    settle_hot_exit(&mut app);
    assert!(hot_exit_files(cache.path(), tmp.path()).is_empty(), "saved");
}

/// A closed window gives no time for an edit to settle: what was typed the
/// moment before is kept all the same, and a clean buffer leaves nothing.
#[test]
fn closing_the_terminal_keeps_the_last_edit() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let app = app_with_open_file(tmp.path(), "a.txt", "alpha\n");
    let mut app = with_hot_exit(app, cache.path());
    app.keep_unsaved_for_next_launch();
    assert!(hot_exit_files(cache.path(), tmp.path()).is_empty());

    type_keys(&mut app, "x");
    app.keep_unsaved_for_next_launch();
    let backup = the_hot_exit_backup(cache.path(), tmp.path());
    let text = backup.buffers[0].tab.unsaved_text.as_deref().unwrap();
    assert!(text.starts_with("xalpha"), "{text}");
}

/// Edits the quit prompt was told to drop stay dropped when the terminal
/// closes in the same moment.
#[test]
fn closing_the_terminal_after_a_discard_keeps_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let app = app_with_open_file(tmp.path(), "a.txt", "alpha\n");
    let mut app = with_hot_exit(app, cache.path());
    type_keys(&mut app, "x");
    app.keep_unsaved_for_next_launch();
    the_hot_exit_backup(cache.path(), tmp.path());

    app.guard_unsaved(UnsavedExit::Quit);
    app.answer_unsaved(false);
    assert!(app.quit);
    app.keep_unsaved_for_next_launch();
    assert!(hot_exit_files(cache.path(), tmp.path()).is_empty());
}

/// #862: a dropped croft's backup is isolated from other workspaces, restores
/// unsaved text/cursor and immediately owns a backup in the workspace's next
/// launch, and moves along when the workspace root changes.
#[test]
fn hot_exit_restores_unsaved_tab_and_isolates_workspaces_and_root_change() {
    let tmp = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let (app, a) = app_with_unsaved_file(tmp.path());
    let mut app = with_hot_exit(app, cache.path());
    settle_hot_exit(&mut app);
    drop(app);

    // Another workspace does not consume or touch tmp's backup.
    let mut elsewhere = with_hot_exit(App::new(other.path().to_path_buf()).unwrap(), cache.path());
    elsewhere.restore_hot_exit();
    assert!(
        elsewhere.editor.editors.iter().all(|e| !e.dirty),
        "nothing restored into the other workspace"
    );
    assert_eq!(hot_exit_files(cache.path(), tmp.path()).len(), 1, "kept");

    // Launching tmp restores the tab and re-owns the backup immediately.
    let mut next = with_hot_exit(App::new(tmp.path().to_path_buf()).unwrap(), cache.path());
    next.restore_hot_exit();
    let ed = tab_for(&next, &a);
    assert!(ed.dirty, "restored as unsaved");
    assert_eq!(ed.lines[0], "xalpha");
    assert_eq!((ed.cursor_row, ed.cursor_col), (0, 1));
    assert_eq!(
        std::fs::read_to_string(&a).unwrap(),
        "alpha\n",
        "nothing is written to the file"
    );
    assert!(
        next.status.contains("restored 1 unsaved tab"),
        "{}",
        next.status
    );
    let kept = the_hot_exit_backup(cache.path(), tmp.path());
    assert_eq!(kept.buffers[0].tab.path.as_deref(), Some(a.as_path()));

    // Re-rooting the workspace moves this croft's backup to the new root.
    next.change_workspace_root(other.path().to_path_buf());
    next.settle_workspace_load();
    settle_hot_exit(&mut next);
    assert!(
        hot_exit_files(cache.path(), tmp.path()).is_empty(),
        "nothing left under the old root"
    );
    assert_eq!(hot_exit_files(cache.path(), other.path()).len(), 1);
}

/// #1578: hot-exit backups lived under `~/.cache/croft`, which cache
/// cleaners delete, taking the only copy of unsaved edits with them. They
/// now live in the state directory; a backup an earlier croft left in the
/// cache moves there on launch and is restored from it, and so do sticky
/// notes.
#[test]
fn a_backup_left_in_the_cache_is_restored_from_the_state_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let (app, a) = app_with_unsaved_file(tmp.path());
    let mut app = with_hot_exit(app, &cache.path().join("hot-exit"));
    settle_hot_exit(&mut app);
    drop(app);
    let notes = cache.path().join("notes").join("0123456789abcdef.json");
    std::fs::create_dir_all(notes.parent().unwrap()).unwrap();
    std::fs::write(&notes, "[]").unwrap();

    let data = user_data_dir(cache.path(), state.path());
    assert_eq!(data, state.path());
    assert!(
        !cache.path().join("hot-exit").exists(),
        "nothing is left in the cache"
    );
    assert!(
        state
            .path()
            .join("notes")
            .join("0123456789abcdef.json")
            .is_file()
    );

    let mut next = with_hot_exit(
        App::new(tmp.path().to_path_buf()).unwrap(),
        &data.join("hot-exit"),
    );
    next.restore_hot_exit();
    let ed = tab_for(&next, &a);
    assert!(ed.dirty);
    assert_eq!(ed.lines[0], "xalpha");
}

/// #862: cancelling a quit prompt or arming an update relaunch keeps the
/// backup; every clean/decided quit (clean save+quit, S, D, `:qa!`) removes it.
#[test]
fn hot_exit_backup_cleanup_on_quit_vs_cancel_and_relaunch() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let (app, _) = app_with_unsaved_file(tmp.path());
    let mut app = with_hot_exit(app, cache.path());
    settle_hot_exit(&mut app);
    press_ctrl_q(&mut app);
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(hot_exit_files(cache.path(), tmp.path()).len(), 1, "Esc");
    app.update_status = UpdateStatus::Ready;
    app.handle_key(key(
        KeyCode::F(9),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ))
    .unwrap();
    assert!(app.pending_reexec && app.quit, "setup: the relaunch armed");
    assert_eq!(
        hot_exit_files(cache.path(), tmp.path()).len(),
        1,
        "relaunch keeps backup"
    );

    type Quit = fn(&mut App);
    let quits: [(&str, Quit); 4] = [
        ("clean quit", |app| {
            app.handle_key(key(KeyCode::Char('s'), KeyModifiers::CONTROL))
                .unwrap();
            press_ctrl_q(app);
        }),
        ("S", |app| {
            press_ctrl_q(app);
            app.handle_key(key(KeyCode::Char('s'), KeyModifiers::NONE))
                .unwrap();
        }),
        ("D", |app| {
            press_ctrl_q(app);
            app.handle_key(key(KeyCode::Char('d'), KeyModifiers::NONE))
                .unwrap();
        }),
        (":qa!", |app| app.vim_run_ex("qa!")),
    ];
    for (name, quit) in quits {
        let tmp = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let (app, _) = app_with_unsaved_file(tmp.path());
        let mut app = with_hot_exit(app, cache.path());
        settle_hot_exit(&mut app);
        assert_eq!(hot_exit_files(cache.path(), tmp.path()).len(), 1, "setup");
        quit(&mut app);
        assert!(app.quit, "{name}: {}", app.status);
        assert!(
            hot_exit_files(cache.path(), tmp.path()).is_empty(),
            "{name} removes the backup"
        );
    }
}

/// #1588: hot exit never backs up a merge editor's Result as unsaved text,
/// but a plain edit after `ReopenAsText` is backed up normally.
#[test]
fn hot_exit_skips_merge_result_but_backs_up_reopened_text() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let (app, file) = app_with_merge_editor_open(tmp.path());
    let disk = std::fs::read_to_string(&file).unwrap();
    let mut app = with_hot_exit(app, cache.path());
    settle_hot_exit(&mut app);
    assert!(
        !app.capture_hot_exit()
            .buffers
            .iter()
            .any(|b| b.tab.path.as_deref() == Some(file.as_path())),
        "no unsaved buffer for the merged file"
    );
    drop(app);

    let mut next = with_hot_exit(App::new(tmp.path().to_path_buf()).unwrap(), cache.path());
    next.restore_hot_exit();
    assert!(
        next.editor
            .editors
            .iter()
            .all(|e| e.path.as_deref() != Some(file.as_path()) || !e.dirty),
        "the file does not come back dirty"
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), disk);

    let tmp2 = tempfile::tempdir().unwrap();
    let (mut plain, pfile) = app_with_merge_editor_open(tmp2.path());
    plain.run_command(crate::widgets::command_palette::Command::ReopenAsText);
    assert!(plain.editor.merge.is_none(), "setup: a plain text tab");
    plain.editor.cursor_row = 0;
    plain.editor.cursor_col = 0;
    plain.editor.insert_char('x');
    let backup = plain.capture_hot_exit();
    let kept = backup
        .buffers
        .iter()
        .find(|b| b.tab.path.as_deref() == Some(pfile.as_path()))
        .expect("the unsaved edit is backed up");
    assert!(
        kept.tab
            .unsaved_text
            .as_deref()
            .unwrap()
            .starts_with("xtop")
    );
}

/// #862: hot exit restores files modified or deleted on disk alongside
/// untitled buffers, keeps the original disk stamp so a first save refuses
/// to clobber external changes (or a recreated file), and allows a second
/// save to recreate a deleted file.
#[test]
fn hot_exit_restores_changed_deleted_and_untitled_with_disk_stamp_guards() {
    // 1. File modified on disk since backup: restored dirty, first save refuses.
    {
        let tmp = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let (app, a) = app_with_unsaved_file(tmp.path());
        let mut app = with_hot_exit(app, cache.path());
        settle_hot_exit(&mut app);
        drop(app);
        std::fs::write(&a, "changed elsewhere after the backup\n").unwrap();

        let mut next = with_hot_exit(App::new(tmp.path().to_path_buf()).unwrap(), cache.path());
        next.restore_hot_exit();
        next.focus_pane(Pane::Editor);
        assert_eq!(next.editor.path.as_deref(), Some(a.as_path()));
        assert!(next.editor.dirty);
        assert_eq!(next.editor.lines[0], "xalpha");
        assert!(
            next.status.contains("a.txt changed on disk"),
            "{}",
            next.status
        );
        next.handle_key(key(KeyCode::Char('s'), KeyModifiers::CONTROL))
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(&a).unwrap(),
            "changed elsewhere after the backup\n",
            "the first save does not clobber the other change"
        );
    }

    // 2. Deleted file + untitled buffer: both return; recreating file triggers stamp guard.
    {
        let tmp = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let (app, a) = app_with_unsaved_file(tmp.path());
        let mut app = with_hot_exit(app, cache.path());
        let untitled = app.editor.open_unreadable_tab(None);
        untitled.lines = vec![String::from("scratch note")];
        untitled.dirty = true;
        settle_hot_exit(&mut app);
        assert_eq!(
            the_hot_exit_backup(cache.path(), tmp.path()).buffers.len(),
            2
        );
        drop(app);
        std::fs::remove_file(&a).unwrap();

        let mut next = with_hot_exit(App::new(tmp.path().to_path_buf()).unwrap(), cache.path());
        next.restore_hot_exit();
        assert!(next.status.contains("no longer on disk"), "{}", next.status);
        let deleted_idx = next
            .editor
            .editors
            .iter()
            .position(|e| e.path.as_deref() == Some(a.as_path()))
            .expect("the deleted file's tab is back");
        assert!(
            next.editor.editors[deleted_idx].dirty
                && next.editor.editors[deleted_idx].lines[0] == "xalpha"
        );
        assert!(!a.exists(), "not recreated until saved");
        let scratch = next
            .editor
            .editors
            .iter()
            .find(|e| e.path.is_none() && e.dirty)
            .expect("the untitled buffer is back");
        assert_eq!(scratch.lines, ["scratch note"]);

        std::fs::write(&a, "made elsewhere\n").unwrap();
        next.editor.select(deleted_idx);
        next.focus_pane(Pane::Editor);
        next.handle_key(key(KeyCode::Char('s'), KeyModifiers::SUPER))
            .unwrap();
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "made elsewhere\n");
        assert!(next.status.contains("changed on disk"), "{}", next.status);
        assert!(next.editor.dirty, "the restored text is still there");
    }

    // 3. Deleted file's restored tab can still be recreated when saved twice.
    {
        let tmp = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let (app, a) = app_with_unsaved_file(tmp.path());
        let mut app = with_hot_exit(app, cache.path());
        settle_hot_exit(&mut app);
        drop(app);
        std::fs::remove_file(&a).unwrap();

        let mut next = with_hot_exit(App::new(tmp.path().to_path_buf()).unwrap(), cache.path());
        next.restore_hot_exit();
        next.focus_pane(Pane::Editor);
        for _ in 0..2 {
            next.handle_key(key(KeyCode::Char('s'), KeyModifiers::SUPER))
                .unwrap();
        }
        assert_eq!(
            std::fs::read_to_string(&a).unwrap().lines().next(),
            Some("xalpha")
        );
        assert!(!next.editor.dirty);
    }
}

/// This test's hot-exit backup of `root`, renamed as a croft that is gone
/// left it (a pid that does not exist, in the pid-only name): a backup at a
/// path other than the restoring croft's own.
fn as_a_dead_crofts_backup(cache: &std::path::Path, root: &std::path::Path) -> PathBuf {
    let mine = hot_exit_files(cache, root).remove(0);
    let dead = mine.with_file_name("999999999.json");
    std::fs::rename(&mine, &dead).unwrap();
    dead
}

/// Put a non-empty directory where `app`'s own hot-exit backup goes, so
/// writing it fails even for root (a rename cannot replace a directory
/// that holds something). Returns the path, to clear the way again.
fn block_hot_exit_path(app: &App) -> PathBuf {
    let own = app.hot_exit_path().unwrap();
    std::fs::create_dir_all(own.join("blocked")).unwrap();
    own
}

/// #862: failed backup writes retry on a later tick without a new edit; a
/// failed post-restore rewrite keeps the consumed backup until own backup
/// lands; normal restore replaces old and keeps own (even on same-name
/// collision); an empty backup is removed immediately.
#[test]
fn hot_exit_retries_failed_writes_and_keeps_old_backup_until_rewrite_lands() {
    // 1. Failed write retries on a later tick with no new edit.
    {
        let tmp = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let (app, _) = app_with_unsaved_file(tmp.path());
        let mut app = with_hot_exit(app, cache.path());
        let own = block_hot_exit_path(&app);
        settle_hot_exit(&mut app);
        assert!(!own.is_file(), "setup: the write failed");
        std::fs::remove_dir_all(&own).unwrap();
        settle_hot_exit(&mut app);
        assert!(own.is_file(), "retried with no new edit");
        assert_eq!(
            crate::hot_exit::Backup::load(&own).unwrap().buffers.len(),
            1
        );
    }

    // 2. Failed rewrite after restore keeps the old backup until own lands.
    {
        let tmp = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let (app, _) = app_with_unsaved_file(tmp.path());
        let mut app = with_hot_exit(app, cache.path());
        settle_hot_exit(&mut app);
        drop(app);
        let old = as_a_dead_crofts_backup(cache.path(), tmp.path());

        let mut next = with_hot_exit(App::new(tmp.path().to_path_buf()).unwrap(), cache.path());
        let own = block_hot_exit_path(&next);
        next.restore_hot_exit();
        assert!(
            next.editor.dirty && next.editor.lines[0] == "xalpha",
            "setup: restored"
        );
        assert!(
            old.exists(),
            "the old backup stays while it is the only copy on disk"
        );
        assert!(next.status.contains("Could not back up"), "{}", next.status);
        std::fs::remove_dir_all(&own).unwrap();
        settle_hot_exit(&mut next);
        assert!(own.is_file(), "a later tick writes it");
        assert!(!old.exists(), "and only then the old backup goes");
        drop(next);

        // Consuming a backup at this croft's own name rewrites and keeps it.
        let mut again = with_hot_exit(App::new(tmp.path().to_path_buf()).unwrap(), cache.path());
        again.restore_hot_exit();
        assert!(again.editor.dirty, "setup: restored again");
        assert!(own.is_file(), "its own backup is kept");
        let backup = crate::hot_exit::Backup::load(&own).unwrap();
        assert!(
            backup.buffers[0]
                .tab
                .unsaved_text
                .as_deref()
                .unwrap()
                .starts_with("xalpha")
        );
    }

    // 3. Normal restore removes dead backup and writes own; empty backup goes at once.
    {
        let tmp = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let dir = crate::paths::workspace_dir(cache.path(), tmp.path());
        let empty = dir.join("999999999.json");
        crate::hot_exit::Backup {
            workspace_root: tmp.path().to_path_buf(),
            buffers: Vec::new(),
        }
        .save(&empty)
        .unwrap();
        let mut app = with_hot_exit(App::new(tmp.path().to_path_buf()).unwrap(), cache.path());
        app.restore_hot_exit();
        assert!(!empty.exists(), "empty backup removed at once");
        assert!(hot_exit_files(cache.path(), tmp.path()).is_empty());
    }
}

/// #862: a consumed backup or own backup that cannot be removed is reported
/// with its path, retried at quit, and recorded in `exit_notes`.
#[test]
fn hot_exit_reports_unremovable_backups_at_settle_and_quit() {
    // 1. Consumed backup becomes unremovable: reported on settle and retried at quit.
    {
        let tmp = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let (app, _) = app_with_unsaved_file(tmp.path());
        let mut app = with_hot_exit(app, cache.path());
        settle_hot_exit(&mut app);
        drop(app);
        let old = as_a_dead_crofts_backup(cache.path(), tmp.path());
        let mut next = with_hot_exit(App::new(tmp.path().to_path_buf()).unwrap(), cache.path());
        let own = block_hot_exit_path(&next);
        next.restore_hot_exit();
        assert!(old.exists(), "setup: kept while its own write fails");
        std::fs::remove_file(&old).unwrap();
        std::fs::create_dir_all(old.join("blocked")).unwrap();
        std::fs::remove_dir_all(&own).unwrap();
        settle_hot_exit(&mut next);
        assert!(own.is_file(), "setup: its own backup landed");
        let old_name = old.display().to_string();
        assert!(
            next.status.contains("Could not remove") && next.status.contains(&old_name),
            "{}",
            next.status
        );
        press_ctrl_q(&mut next);
        next.handle_key(key(KeyCode::Char('d'), KeyModifiers::NONE))
            .unwrap();
        assert!(next.quit);
        assert!(
            next.exit_notes.iter().any(|n| n.contains(&old_name)),
            "{:?}",
            next.exit_notes
        );
    }

    // 2. Own backup unremovable at discard quit: quit proceeds and reports path.
    {
        let tmp = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let (app, _) = app_with_unsaved_file(tmp.path());
        let mut app = with_hot_exit(app, cache.path());
        let own = block_hot_exit_path(&app);
        press_ctrl_q(&mut app);
        app.handle_key(key(KeyCode::Char('d'), KeyModifiers::NONE))
            .unwrap();
        assert!(app.quit, "the quit still goes ahead");
        assert!(
            app.status.contains("Could not remove")
                && app.status.contains(&own.display().to_string()),
            "{}",
            app.status
        );
        assert_eq!(
            app.exit_notes,
            [app.status.clone()],
            "said again on stderr once croft has gone"
        );
    }
}

/// #862: a truncated/corrupt backup does not panic, is reported and kept
/// while fresh, and is removed once older than a week.
#[test]
fn hot_exit_handles_corrupt_backups_fresh_vs_expired() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let dir = crate::paths::workspace_dir(cache.path(), tmp.path());
    std::fs::create_dir_all(&dir).unwrap();
    let corrupt = dir.join("999999999.json");
    std::fs::write(&corrupt, "{\"workspace_root\": \"/tm").unwrap();

    let mut fresh = with_hot_exit(App::new(tmp.path().to_path_buf()).unwrap(), cache.path());
    fresh.restore_hot_exit();
    assert!(fresh.editor.editors.iter().all(|e| !e.dirty));
    assert!(corrupt.exists(), "fresh corrupt backup is kept");
    assert!(fresh.status.contains("could not read"), "{}", fresh.status);

    let eight_days = std::time::Duration::from_secs(8 * 24 * 60 * 60);
    std::fs::File::options()
        .write(true)
        .open(&corrupt)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - eight_days)
        .unwrap();
    let mut aged = with_hot_exit(App::new(tmp.path().to_path_buf()).unwrap(), cache.path());
    aged.restore_hot_exit();
    assert!(!corrupt.exists(), "expired corrupt backup is removed");
    assert!(aged.editor.editors.iter().all(|e| !e.dirty));
    assert!(aged.status.contains("removed"), "{}", aged.status);
}

/// #862: backups owned by a live process (legacy `pid.json` or matching
/// `pid-start.json`) are left untouched; a backup whose live pid has a
/// mismatched start time (recycled pid) is restored and consumed.
#[test]
fn hot_exit_respects_live_pids_and_reclaims_recycled_pids() {
    // macOS can hide the start time of pid 1 from an unprivileged user.
    // Hold a child at an open pipe so its pid and start time are ours to read.
    let mut owner = std::process::Command::new("cat")
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let pid = owner.id();
    let started = crate::hot_exit::start_time_of(pid).expect("live child");
    for live_name in [format!("{pid}.json"), format!("{pid}-{started}.json")] {
        let tmp = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let (app, _) = app_with_unsaved_file(tmp.path());
        let mut app = with_hot_exit(app, cache.path());
        settle_hot_exit(&mut app);
        drop(app);
        let mine = hot_exit_files(cache.path(), tmp.path()).remove(0);
        let live = mine.with_file_name(&live_name);
        std::fs::rename(&mine, &live).unwrap();

        let mut next = with_hot_exit(App::new(tmp.path().to_path_buf()).unwrap(), cache.path());
        next.restore_hot_exit();
        assert!(
            next.editor.editors.iter().all(|e| !e.dirty),
            "{live_name}: not taken over"
        );
        assert!(live.exists(), "{live_name}: not removed");
    }

    // An earlier start time with the same live pid denotes a recycled pid.
    let tmp = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let (app, a) = app_with_unsaved_file(tmp.path());
    let mut app = with_hot_exit(app, cache.path());
    settle_hot_exit(&mut app);
    drop(app);
    let mine = hot_exit_files(cache.path(), tmp.path()).remove(0);
    let recycled = mine.with_file_name(format!("{pid}-1.json"));
    std::fs::rename(&mine, &recycled).unwrap();

    let mut next = with_hot_exit(App::new(tmp.path().to_path_buf()).unwrap(), cache.path());
    next.restore_hot_exit();
    let ed = tab_for(&next, &a);
    assert!(ed.dirty && ed.lines[0] == "xalpha");
    assert!(!recycled.exists(), "consumed");
    // Waiting closes the pipe and lets cat exit.
    owner.wait().unwrap();
}

/// Two dead crofts' backups under the same out-of-range pid as
/// `as_a_dead_crofts_backup`, each holding `a.txt` with the text `texts` gives it,
/// the second written later, and `extra` buffers added to the first.
fn two_dead_backups_of_a(
    tmp: &std::path::Path,
    cache: &std::path::Path,
    texts: [&str; 2],
    extra: Vec<crate::hot_exit::Buffer>,
) {
    let (app, _) = app_with_unsaved_file(tmp);
    let mut app = with_hot_exit(app, cache);
    settle_hot_exit(&mut app);
    drop(app);
    let mine = hot_exit_files(cache, tmp).remove(0);
    let mut backup = crate::hot_exit::Backup::load(&mine).unwrap();
    std::fs::remove_file(&mine).unwrap();
    for (i, text) in texts.iter().enumerate() {
        backup.buffers.truncate(1);
        backup.buffers[0].tab.unsaved_text = Some((*text).to_string());
        if i == 0 {
            backup.buffers.extend(extra.iter().cloned());
        }
        let file = mine.with_file_name(format!("999999999-{}.json", i + 1));
        backup.save(&file).unwrap();
        let written =
            std::time::SystemTime::now() - std::time::Duration::from_secs(60 - 30 * i as u64);
        std::fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(written)
            .unwrap();
    }
}

/// #862: when two dead crofts hold unsaved copies of `a.txt` and the older
/// also holds `b.txt`, restore takes the newer `a.txt` and `b.txt`, trims the
/// older backup to only the second `a.txt` copy, and restores that copy on a
/// later launch once the first copy is discarded (without duplicating `b.txt`).
#[test]
fn hot_exit_holds_second_copy_of_duplicate_file_and_restores_other_buffers() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.txt");
    let b = tmp.path().join("b.txt");
    std::fs::write(&b, "bravo\n").unwrap();
    let b_buffer = crate::hot_exit::Buffer {
        tab: crate::session_state::OpenTabState {
            path: Some(b.clone()),
            dirty: true,
            cursor_row: 0,
            cursor_col: 0,
            scroll: 0,
            scroll_col: 0,
            unsaved_text: Some(String::from("zbravo\n")),
            sheet_cells: Vec::new(),
            sheet_formulas: Vec::new(),
            workbook_coordinates: false,
            table_viewer: None,
        },
        disk_stamp: None,
    };
    two_dead_backups_of_a(
        tmp.path(),
        cache.path(),
        ["first\n", "second\n"],
        vec![b_buffer],
    );

    let mut next = with_hot_exit(App::new(tmp.path().to_path_buf()).unwrap(), cache.path());
    next.restore_hot_exit();
    assert!(
        next.status.contains("restored 2 unsaved tabs"),
        "{}",
        next.status
    );
    assert!(
        next.status.contains("a.txt has a second unsaved copy"),
        "{}",
        next.status
    );
    assert_eq!(
        tab_for(&next, &a).lines[0],
        "second",
        "the newer copy fills a.txt"
    );
    let bed = tab_for(&next, &b);
    assert!(bed.dirty && bed.lines[0] == "zbravo");
    assert_eq!(
        hot_exit_texts_of(cache.path(), tmp.path(), &b),
        ["zbravo\n"],
        "b.txt is in this croft's backup alone"
    );
    assert_eq!(
        hot_exit_texts_of(cache.path(), tmp.path(), &a),
        ["first\n", "second\n"],
        "both copies of a.txt are on disk"
    );

    // Once this croft's copy is cleared, the next launch brings back only the held copy.
    next.clear_hot_exit();
    drop(next);
    let mut third = with_hot_exit(App::new(tmp.path().to_path_buf()).unwrap(), cache.path());
    third.restore_hot_exit();
    assert!(
        third.status.contains("restored 1 unsaved tab"),
        "{}",
        third.status
    );
    let other = tab_for(&third, &a);
    assert!(other.dirty);
    assert_eq!(
        other.lines[0], "first",
        "the copy the first launch held back"
    );
    assert!(
        third
            .editor
            .editors
            .iter()
            .all(|e| e.path.as_deref() != Some(b.as_path())),
        "b.txt was trimmed out of the older backup"
    );
}

/// #862 review (CodeRabbit): a dead croft's backup can sit at this croft's
/// own backup path, where the process start time cannot be read (the name
/// is then `<pid>.json`) and the pid was recycled. Restoring from it, then
/// writing this croft's own backup, then cutting it down to a held copy
/// all hit one file: the cut wrote over the backup of what was restored.
/// It is moved aside before anything is restored from it.
#[test]
fn a_backup_at_this_crofts_own_path_is_moved_aside_before_restoring() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.txt");
    let b = tmp.path().join("b.txt");
    std::fs::write(&b, "bravo\n").unwrap();
    let b_buffer = crate::hot_exit::Buffer {
        tab: crate::session_state::OpenTabState {
            path: Some(b.clone()),
            dirty: true,
            cursor_row: 0,
            cursor_col: 0,
            scroll: 0,
            scroll_col: 0,
            unsaved_text: Some(String::from("zbravo\n")),
            sheet_cells: Vec::new(),
            sheet_formulas: Vec::new(),
            workbook_coordinates: false,
            table_viewer: None,
        },
        disk_stamp: None,
    };
    two_dead_backups_of_a(
        tmp.path(),
        cache.path(),
        ["first\n", "second\n"],
        vec![b_buffer],
    );
    let older = hot_exit_files(cache.path(), tmp.path())
        .into_iter()
        .find(|f| f.ends_with("999999999-1.json"))
        .unwrap();
    let own = crate::hot_exit::own_path(cache.path(), tmp.path());
    std::fs::rename(&older, &own).unwrap();

    let mut next = with_hot_exit(App::new(tmp.path().to_path_buf()).unwrap(), cache.path());
    next.restore_hot_exit();
    assert!(
        next.status.contains("restored 2 unsaved tabs"),
        "{}",
        next.status
    );
    assert_eq!(
        hot_exit_texts_of(cache.path(), tmp.path(), &b),
        ["zbravo\n"],
        "b.txt's restored text is backed up"
    );
    assert_eq!(
        hot_exit_texts_of(cache.path(), tmp.path(), &a),
        ["first\n", "second\n"],
        "and so are both copies of a.txt"
    );
}

/// A CSV of widgets open in the grid, with hot exit backing up to `cache`.
fn csv_grid_app(root: &std::path::Path, cache: &std::path::Path) -> (App, PathBuf) {
    let p = root.join("d.csv");
    std::fs::write(&p, "name,qty\nwidget,3\ngadget,5\n").unwrap();
    let mut app = with_hot_exit(App::new(root.to_path_buf()).unwrap(), cache);
    app.editor.open(&p).unwrap();
    assert!(app.editor.sheet.is_some(), "the CSV opens in the grid");
    (app, p)
}

/// Type `value` into the grid's selected cell and commit it with Enter.
fn type_into_cell(app: &mut App, value: &str) {
    type_into_sheet(app, value);
    app.handle_sheet_key(key(KeyCode::Enter, KeyModifiers::NONE));
}

/// The tab holding `path` after a relaunch, by path.
fn tab_for<'a>(app: &'a App, path: &std::path::Path) -> &'a Editor {
    app.editor
        .editors
        .iter()
        .find(|e| e.path.as_deref() == Some(path))
        .expect("the file's tab is back")
}

/// All the backed-up sheet cells across the hot-exit backups of `root`.
fn backed_up_sheet_cells(
    cache: &std::path::Path,
    root: &std::path::Path,
) -> Vec<crate::sheet::SheetCellEdit> {
    hot_exit_files(cache, root)
        .iter()
        .filter_map(|f| crate::hot_exit::Backup::load(f).ok())
        .flat_map(|b| b.buffers)
        .flat_map(|b| b.tab.sheet_cells)
        .collect()
}

/// #1593: a clean CSV grid leaves no backup; in-progress cell typing and
/// subsequent committed cell edits are backed up and rewritten, restored
/// dirty without touching disk, and saving writes the CSV and clears backup.
#[test]
fn hot_exit_csv_grid_backup_rewrite_in_progress_and_clean_save() {
    // 1. Mid-typing uncommitted cell survives a kill.
    {
        let tmp = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let (mut app, p) = csv_grid_app(tmp.path(), cache.path());
        app.handle_sheet_key(key(KeyCode::Right, KeyModifiers::NONE));
        for c in "99".chars() {
            app.handle_sheet_key(key(KeyCode::Char(c), KeyModifiers::NONE));
        }
        assert!(app.editor.sheet.as_ref().unwrap().editing.is_some());
        settle_hot_exit(&mut app);
        drop(app);

        let mut next = with_hot_exit(App::new(tmp.path().to_path_buf()).unwrap(), cache.path());
        next.restore_hot_exit();
        let ed = tab_for(&next, &p);
        let view = ed.sheet.as_ref().expect("reopened in the grid");
        assert_eq!(view.sheets[0].cell(0, 1), "99");
        assert!(ed.dirty);
    }

    // 2. Clean grid -> edit -> second edit rewrites -> restore -> save removes backup.
    {
        let tmp = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let (mut app, p) = csv_grid_app(tmp.path(), cache.path());
        settle_hot_exit(&mut app);
        assert!(hot_exit_files(cache.path(), tmp.path()).is_empty(), "clean");

        app.handle_sheet_key(key(KeyCode::Right, KeyModifiers::NONE));
        type_into_cell(&mut app, "99");
        assert!(app.editor.dirty);
        settle_hot_exit(&mut app);
        assert_eq!(hot_exit_files(cache.path(), tmp.path()).len(), 1);
        type_into_cell(&mut app, "7");
        settle_hot_exit(&mut app);
        drop(app);

        let mut next = with_hot_exit(App::new(tmp.path().to_path_buf()).unwrap(), cache.path());
        next.restore_hot_exit();
        let ed = tab_for(&next, &p);
        let view = ed.sheet.as_ref().expect("reopened in the grid");
        assert_eq!(
            (view.sheets[0].cell(0, 1), view.sheets[0].cell(1, 1)),
            ("99", "7")
        );
        assert!(ed.dirty && view.dirty, "restored as unsaved");
        assert!(
            next.status.contains("restored 1 unsaved tab"),
            "{}",
            next.status
        );
        assert_eq!(
            std::fs::read_to_string(&p).unwrap(),
            "name,qty\nwidget,3\ngadget,5\n",
            "nothing is written to the file"
        );

        let idx = next
            .editor
            .editors
            .iter()
            .position(|e| e.path.as_deref() == Some(p.as_path()))
            .unwrap();
        next.editor.select(idx);
        next.handle_key(key(KeyCode::Char('s'), KeyModifiers::SUPER))
            .unwrap();
        assert!(!next.editor.dirty, "{}", next.status);
        assert_eq!(
            std::fs::read_to_string(&p).unwrap(),
            "name,qty\nwidget,99\ngadget,7\n",
            "{}",
            next.status
        );
        settle_hot_exit(&mut next);
        assert!(
            hot_exit_files(cache.path(), tmp.path()).is_empty(),
            "saving removes the backup"
        );
    }
}

/// #1593: an inactive split's dirty grid beats a clean text tab of the same
/// file during session capture, and an update relaunch keeps TSV grid edits.
#[test]
fn relaunch_preserves_tsv_grid_and_split_dirty_grid_wins_over_clean_tab() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let (mut app, p) = csv_grid_app(tmp.path(), cache.path());
    app.handle_sheet_key(key(KeyCode::Right, KeyModifiers::NONE));
    type_into_cell(&mut app, "99");
    app.split_editor();
    app.editor.force_text = true;
    app.editor.open(&p).unwrap();
    assert!(app.editor.sheet.is_none() && !app.editor.dirty, "setup");
    let state = app.capture_session_state();
    let tabs: Vec<_> = state
        .tabs
        .iter()
        .filter(|t| t.path.as_deref() == Some(p.as_path()))
        .collect();
    assert_eq!(tabs.len(), 1, "{:?}", state.tabs);
    assert!(tabs[0].dirty);
    assert!(
        tabs[0]
            .unsaved_text
            .as_deref()
            .unwrap()
            .contains("widget,99"),
        "{:?}",
        tabs[0]
    );

    let tmp2 = tempfile::tempdir().unwrap();
    let tsv = tmp2.path().join("t.tsv");
    std::fs::write(&tsv, "name\tqty\nwidget\t3\n").unwrap();
    let mut tsv_app = App::new(tmp2.path().to_path_buf()).unwrap();
    tsv_app.editor.open(&tsv).unwrap();
    tsv_app.handle_sheet_key(key(KeyCode::Right, KeyModifiers::NONE));
    type_into_cell(&mut tsv_app, "12");
    let state = tsv_app.capture_session_state();

    let mut next = App::new(tmp2.path().to_path_buf()).unwrap();
    next.apply_session_state(&state);
    let ed = tab_for(&next, &tsv);
    let view = ed.sheet.as_ref().expect("reopened in the grid");
    assert_eq!(view.sheets[0].cell(0, 1), "12");
    assert!(ed.dirty);
}

/// #1593: xlsx grid hot exit keeps the workbook's disk stamp even for a
/// pending cell edit, restores edits through the workbook's own save, and
/// holds unrestored relaunch cells in a hot-exit backup until the workbook
/// returns.
#[test]
fn hot_exit_xlsx_grid_backup_pending_stamp_restore_and_save() {
    // 1. Pending cell edit keeps disk_stamp; committed edit restores and saves.
    {
        let (tmp, p, app) = prices_xlsx_app();
        let cache = tempfile::tempdir().unwrap();
        let mut app = with_hot_exit(app, cache.path());
        app.handle_sheet_key(key(KeyCode::Right, KeyModifiers::NONE));
        app.handle_sheet_key(key(KeyCode::Char('5'), KeyModifiers::NONE));
        assert!(!app.editor.dirty, "setup: only the pending cell");
        let pending_backup = app.capture_hot_exit();
        assert_eq!(pending_backup.buffers.len(), 1);
        assert!(pending_backup.buffers[0].disk_stamp.is_some());

        app.handle_sheet_key(key(KeyCode::Enter, KeyModifiers::NONE));
        settle_hot_exit(&mut app);
        drop(app);

        let mut next = with_hot_exit(App::new(tmp.path().to_path_buf()).unwrap(), cache.path());
        next.restore_hot_exit();
        let ed = tab_for(&next, &p);
        let view = ed.sheet.as_ref().expect("reopened in the grid");
        assert_eq!(view.sheets[0].cell(0, 1), "5");
        assert!(ed.dirty && view.dirty);
        assert_eq!(view.cell_edits, [(0, 0, 1)], "queued for the save");
        assert_eq!(xlsx_value(&p, 2, 2), "4", "the workbook is untouched");
        let idx = next
            .editor
            .editors
            .iter()
            .position(|e| e.path.as_deref() == Some(p.as_path()))
            .unwrap();
        next.editor.select(idx);
        next.handle_key(key(KeyCode::Char('s'), KeyModifiers::SUPER))
            .unwrap();
        assert_eq!(xlsx_value(&p, 2, 2), "5", "{}", next.status);
    }

    // 2. Update relaunch keeps unrestored xlsx cells in hot exit until workbook returns.
    {
        let (tmp, p, mut app) = prices_xlsx_app();
        app.handle_sheet_key(key(KeyCode::Right, KeyModifiers::NONE));
        type_into_cell(&mut app, "5");
        let state = app.capture_session_state();
        drop(app);
        let bytes = std::fs::read(&p).unwrap();
        std::fs::remove_file(&p).unwrap();

        let cache = tempfile::tempdir().unwrap();
        let mut next = with_hot_exit(App::new(tmp.path().to_path_buf()).unwrap(), cache.path());
        let left = next.apply_session_state(&state);
        assert_eq!(left.len(), 1);
        assert!(next.hold_unrestored_tabs(left));
        assert_eq!(
            backed_up_sheet_cells(cache.path(), tmp.path()),
            [(String::from("Sheet1"), 0, 1, String::from("5"))]
        );
        drop(next);
        std::fs::write(&p, bytes).unwrap();
        let mut later = with_hot_exit(App::new(tmp.path().to_path_buf()).unwrap(), cache.path());
        later.restore_hot_exit();
        let ed = tab_for(&later, &p);
        assert_eq!(ed.sheet.as_ref().unwrap().sheets[0].cell(0, 1), "5");
        assert!(ed.dirty, "{}", later.status);
    }
}

/// #1593: backed-up xlsx cells stay backed up when the workbook is missing,
/// opens outside the grid, lacks the cell's row, or lacks its worksheet name.
#[test]
fn hot_exit_retains_unplaceable_xlsx_cells_across_missing_shrunk_renamed_and_corrupt_workbooks() {
    let make_xlsx_backup = || {
        let (tmp, p, app) = prices_xlsx_app();
        let cache = tempfile::tempdir().unwrap();
        let mut app = with_hot_exit(app, cache.path());
        app.handle_sheet_key(key(KeyCode::Right, KeyModifiers::NONE));
        type_into_cell(&mut app, "5");
        settle_hot_exit(&mut app);
        drop(app);
        (tmp, p, cache)
    };

    // 1. Workbook deleted: cells stay backed up after restore + settle.
    {
        let (tmp, p, cache) = make_xlsx_backup();
        std::fs::remove_file(&p).unwrap();
        let mut next = with_hot_exit(App::new(tmp.path().to_path_buf()).unwrap(), cache.path());
        next.restore_hot_exit();
        settle_hot_exit(&mut next);
        assert_eq!(
            backed_up_sheet_cells(cache.path(), tmp.path()),
            [(String::from("Sheet1"), 0, 1, String::from("5"))]
        );
    }

    // 2. Workbook replaced with plain text (opens outside grid): cells stay backed up.
    {
        let (tmp, p, cache) = make_xlsx_backup();
        std::fs::write(&p, "not a workbook\n").unwrap();
        let mut next = with_hot_exit(App::new(tmp.path().to_path_buf()).unwrap(), cache.path());
        next.restore_hot_exit();
        assert!(
            tab_for(&next, &p).sheet.is_none(),
            "setup: opened outside the grid"
        );
        assert!(!next.status.contains("restored 1"), "{}", next.status);
        settle_hot_exit(&mut next);
        assert_eq!(
            backed_up_sheet_cells(cache.path(), tmp.path()),
            [(String::from("Sheet1"), 0, 1, String::from("5"))]
        );
    }

    // 3. Out-of-bounds row and unknown worksheet name stay backed up while fitting cell restores.
    {
        let (tmp, p, cache) = make_xlsx_backup();
        let file = hot_exit_files(cache.path(), tmp.path()).remove(0);
        let mut backup = crate::hot_exit::Backup::load(&file).unwrap();
        assert_eq!(
            backup.buffers[0].tab.sheet_cells,
            [(String::from("Sheet1"), 0, 1, String::from("5"))]
        );
        backup.buffers[0]
            .tab
            .sheet_cells
            .push((String::from("Sheet1"), 99, 1, String::from("7")));
        backup.buffers[0]
            .tab
            .sheet_cells
            .push((String::from("Archive"), 1, 1, String::from("7")));
        backup.save(&file).unwrap();

        let mut next = with_hot_exit(App::new(tmp.path().to_path_buf()).unwrap(), cache.path());
        next.restore_hot_exit();
        let view = tab_for(&next, &p).sheet.as_ref().unwrap();
        assert_eq!(view.sheets[0].cell(0, 1), "5");
        assert_eq!(
            view.sheets[0].cell(1, 1),
            "9",
            "Archive cell not put on Sheet1"
        );
        assert_eq!(view.cell_edits, [(0, 0, 1)], "only the cell that fit");
        let cells = backed_up_sheet_cells(cache.path(), tmp.path());
        assert!(
            cells.contains(&(String::from("Sheet1"), 99, 1, String::from("7"))),
            "the out-of-bounds cell stays backed up: {cells:?}"
        );
        assert!(
            cells.contains(&(String::from("Archive"), 1, 1, String::from("7"))),
            "the missing-sheet cell stays backed up: {cells:?}"
        );
    }
}

/// Undoing a confirmed xlsx formula overwrite and then recovering via hot exit
/// or update relaunch must preserve the restored `<f>` formula definition
/// rather than saving it back as a literal string.
#[test]
fn hot_exit_preserves_restored_xlsx_formula_after_undo_of_confirmed_overwrite() {
    let dir = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let path = crate::sheet::tests::formatted_report_with_grid(
        dir.path(),
        "formula_hot_exit.xlsx",
        false,
        "",
        Some(
            r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>
        <row r="1"><c r="A1" t="inlineStr"><is><t>Val</t></is></c><c r="B1" t="inlineStr"><is><t>Calc</t></is></c></row>
        <row r="2"><c r="A2"><v>5</v></c><c r="B2"><f>A2*2</f><v>10</v></c></row>
        </sheetData></worksheet>"#,
        ),
    );
    let mut app = with_hot_exit(App::new(dir.path().to_path_buf()).unwrap(), cache.path());
    app.editor.open(&path).unwrap();

    // Overwrite formula B2 (body row 0, col 1) and confirm save.
    app.handle_sheet_key(key(KeyCode::Right, KeyModifiers::NONE));
    type_into_cell(&mut app, "99");
    app.save();
    assert!(app.editor.dirty && app.status.contains("formula"));
    app.save();
    assert!(!app.editor.dirty, "{}", app.status);

    // Undo back to the formula without saving yet, then settle hot exit and
    // capture session state for an update relaunch.
    app.handle_sheet_key(key(KeyCode::Char('z'), KeyModifiers::CONTROL));
    assert!(app.editor.dirty);
    let relaunch_state = app.capture_session_state();
    settle_hot_exit(&mut app);
    drop(app);

    // 1. Recover via hot exit and save: B2 must be written back as a real formula.
    let mut hot = with_hot_exit(App::new(dir.path().to_path_buf()).unwrap(), cache.path());
    hot.restore_hot_exit();
    assert!(tab_for(&hot, &path).dirty);
    hot.save();
    assert!(!hot.editor.dirty, "{}", hot.status);
    let wb = crate::sheet::test_xlsx::read(&path).unwrap();
    let ws = wb.sheet_by_name("Report").unwrap();
    let b2 = ws.cell((2u32, 2u32)).unwrap();
    assert!(b2.is_formula(), "hot-exit recovery must restore <f>");
    assert_eq!(b2.formula(), "A2*2");

    // 2. Also verify update-relaunch session state preserves the formula when
    // the file on disk still holds the literal overwrite.
    let mut overwrite_app = App::new(dir.path().to_path_buf()).unwrap();
    overwrite_app.editor.open(&path).unwrap();
    overwrite_app.handle_sheet_key(key(KeyCode::Right, KeyModifiers::NONE));
    type_into_cell(&mut overwrite_app, "99");
    overwrite_app.save();
    overwrite_app.save();
    drop(overwrite_app);

    let mut relaunch = App::new(dir.path().to_path_buf()).unwrap();
    assert!(relaunch.apply_session_state(&relaunch_state).is_empty());
    assert!(tab_for(&relaunch, &path).dirty);
    relaunch.save();
    assert!(!relaunch.editor.dirty, "{}", relaunch.status);
    let wb2 = crate::sheet::test_xlsx::read(&path).unwrap();
    let ws2 = wb2.sheet_by_name("Report").unwrap();
    let b2_relaunch = ws2.cell((2u32, 2u32)).unwrap();
    assert!(
        b2_relaunch.is_formula(),
        "update-relaunch recovery must restore <f>"
    );
    assert_eq!(b2_relaunch.formula(), "A2*2");
}

/// A comment longer than the line on disk it replaces (#862): a restore
/// that kept the disk file's syntax spans would colour only the first few
/// characters of it, or none.
const RESTORED_COMMENT: &str = "# a comment that is longer than the disk line";

/// The syntax spans `text` gets as line 0 of a `.py` file opened from disk,
/// the reference a restored buffer holding the same text must match.
fn spans_of_python_line_opened_from_disk(text: &str) -> Vec<(usize, usize, ratatui::style::Style)> {
    let tmp = tempfile::tempdir().unwrap();
    let app = app_with_open_file(tmp.path(), "ref.py", &format!("{text}\n"));
    app.editor.line_spans_for_test(0)
}

/// #862: hot-exit and relaunch restores re-highlight restored text as itself
/// and bump `edit_seq`, while leaving untitled text plain and clean tabs untouched.
#[test]
fn restored_text_is_highlighted_for_hot_exit_and_relaunch_while_untitled_and_clean_tabs_stay_intact()
 {
    let want = spans_of_python_line_opened_from_disk(RESTORED_COMMENT);
    assert!(
        want.iter()
            .any(|&(s, e, _)| s == 0 && e == RESTORED_COMMENT.len()),
        "setup: the comment is one span over the whole line: {want:?}"
    );

    // Hot exit: Python file + untitled restored beside an open clean tab.
    let tmp = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.py");
    let mut app = with_hot_exit(
        app_with_open_file(tmp.path(), "a.py", "x = 1\n"),
        cache.path(),
    );
    app.editor.lines = vec![String::from(RESTORED_COMMENT), String::new()];
    app.editor.dirty = true;
    let scratch = app.editor.open_unreadable_tab(None);
    scratch.lines = vec![String::from(RESTORED_COMMENT)];
    scratch.dirty = true;
    settle_hot_exit(&mut app);
    drop(app);

    let clean = tmp.path().join("clean.py");
    std::fs::write(&clean, "def f():\n    return 1\n").unwrap();
    let mut next = with_hot_exit(App::new(tmp.path().to_path_buf()).unwrap(), cache.path());
    next.editor.open_pinned(&clean).unwrap();
    let clean_before = (
        next.editor.line_spans_for_test(0),
        next.editor.lines.clone(),
        next.editor.edit_seq,
    );
    assert!(
        !clean_before.0.is_empty(),
        "setup: the clean tab is highlighted"
    );
    next.restore_hot_exit();

    let restored_a = tab_for(&next, &a);
    assert_eq!(restored_a.lines[0], RESTORED_COMMENT, "setup: restored");
    assert_eq!(
        restored_a.line_spans_for_test(0),
        want,
        "the whole restored comment carries the comment style"
    );
    let mut opened = crate::widgets::editor::Editor::new();
    opened.open(&a).unwrap();
    assert_ne!(
        restored_a.edit_seq, opened.edit_seq,
        "the edit counter moved past the disk text's"
    );

    let untitled = next
        .editor
        .editors
        .iter()
        .find(|e| e.path.is_none() && e.dirty)
        .expect("the untitled buffer is back");
    assert_eq!(untitled.lines, [RESTORED_COMMENT]);
    assert!(
        untitled.line_spans_for_test(0).is_empty(),
        "no language, no spans: {:?}",
        untitled.line_spans_for_test(0)
    );

    let kept = tab_for(&next, &clean);
    assert!(!kept.dirty);
    assert_eq!(
        (
            kept.line_spans_for_test(0),
            kept.lines.clone(),
            kept.edit_seq
        ),
        clean_before,
        "the clean tab is untouched"
    );

    // Relaunch restores through the same highlight path.
    let tmp2 = tempfile::tempdir().unwrap();
    let a2 = tmp2.path().join("a.py");
    let mut app2 = app_with_open_file(tmp2.path(), "a.py", "x = 1\n");
    app2.editor.lines = vec![String::from(RESTORED_COMMENT), String::new()];
    app2.editor.dirty = true;
    let state = app2.capture_session_state();
    let mut next2 = App::new(tmp2.path().to_path_buf()).unwrap();
    next2.apply_session_state(&state);
    let ed = tab_for(&next2, &a2);
    assert_eq!(ed.lines[0], RESTORED_COMMENT);
    assert_eq!(ed.line_spans_for_test(0), want);
}

/// #2068: session state skips blank untitled tabs, preserves unsaved text from
/// active and inactive splits as well as untitled and deleted files, stamps
/// `last_edit_at` for auto-save, leaves disk untouched, and draws restored
/// editor focus on the editor rather than Explorer.
#[test]
fn session_state_roundtrips_unsaved_buffers_splits_untitled_deleted_autosave_and_focus() {
    let tmp = tempfile::tempdir().unwrap();
    let blank = App::new(tmp.path().to_path_buf()).unwrap();
    assert!(
        blank.capture_session_state().tabs.is_empty(),
        "a blank untitled buffer is not carried"
    );

    // Untitled tab + deleted file reuse the blank initial tab on restore.
    let gone = tmp.path().join("gone.txt");
    std::fs::write(&gone, "saved\n").unwrap();
    let mut uapp = App::new(tmp.path().to_path_buf()).unwrap();
    uapp.editor.lines = vec![String::from("scratch notes")];
    uapp.editor.dirty = true;
    uapp.editor.open_pinned(&gone).unwrap();
    uapp.editor.lines = vec![String::from("edited gone")];
    uapp.editor.dirty = true;
    let ustate = uapp.capture_session_state();
    assert_eq!(ustate.tabs.len(), 2);
    std::fs::remove_file(&gone).unwrap();

    let mut urestored = App::new(tmp.path().to_path_buf()).unwrap();
    urestored.apply_session_state(&ustate);
    assert_eq!(
        urestored.editor.editors.len(),
        2,
        "the blank initial tab is reused"
    );
    let untitled = urestored
        .editor
        .editors
        .iter()
        .find(|e| e.path.is_none())
        .unwrap();
    assert!(untitled.dirty && untitled.lines == ["scratch notes"]);
    let gone_ed = tab_for(&urestored, &gone);
    assert!(gone_ed.dirty && gone_ed.lines == ["edited gone"]);

    // Active dirty tab + inactive split dirty tab + auto-save stamp + editor focus.
    let dirty = tmp.path().join("dirty.txt");
    let split_a = tmp.path().join("a.txt");
    let split_c = tmp.path().join("c.txt");
    std::fs::write(&dirty, "saved\n").unwrap();
    std::fs::write(&split_a, "a\n").unwrap();
    std::fs::write(&split_c, "c\n").unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&split_a).unwrap();
    app.editor.lines = vec![String::from("edited a")];
    app.editor.dirty = true;
    app.focus_pane(Pane::Editor);
    app.split_editor();
    app.editor.open_pinned(&split_c).unwrap();
    app.editor.close_tab(0);
    app.editor.open_pinned(&dirty).unwrap();
    let idx = app.editor.active_index();
    app.editor.editors[idx].lines = vec![String::from("edited unsaved")];
    app.editor.editors[idx].dirty = true;

    let state = app.capture_session_state();
    let dirty_tab = state
        .tabs
        .iter()
        .find(|t| t.path.as_ref() == Some(&dirty))
        .unwrap();
    assert!(dirty_tab.dirty);
    assert_eq!(dirty_tab.unsaved_text.as_deref(), Some("edited unsaved"));
    let split_tab = state
        .tabs
        .iter()
        .find(|t| t.path.as_ref() == Some(&split_a))
        .expect("the left split's dirty tab is carried");
    assert_eq!(split_tab.unsaved_text.as_deref(), Some("edited a"));

    let mut restored = App::new(tmp.path().to_path_buf()).unwrap();
    assert!(
        side_view_has_keys(&restored, SidebarView::Explorer),
        "a new window starts in the Explorer"
    );
    restored.apply_session_state(&state);
    let ed = tab_for(&restored, &dirty);
    assert!(ed.dirty);
    assert_eq!(ed.lines, ["edited unsaved"]);
    assert!(
        ed.last_edit_at.is_some(),
        "a restored dirty tab must be eligible for auto save"
    );
    assert_eq!(std::fs::read_to_string(&dirty).unwrap(), "saved\n");
    assert!(restored.focus == Pane::Editor, "keys go to the editor");
    assert!(restored.editor.focused, "the editor draws focused");
    assert!(
        !side_view_has_keys(&restored, SidebarView::Explorer),
        "the Explorer does not"
    );
}

/// Session state saves and restores bookmarks across every open tab, and
/// `restore_bookmarks_everywhere` reaches tabs in inactive splits.
#[test]
fn session_state_restores_bookmarks_across_tabs_and_splits() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.txt");
    let b = tmp.path().join("b.txt");
    std::fs::write(&a, "one\ntwo\nthree\n").unwrap();
    std::fs::write(&b, "one\ntwo\nthree\n").unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&a).unwrap();
    app.editor.toggle_bookmark();
    app.editor.cursor_row = 2;
    app.editor.toggle_bookmark();
    app.editor.open_in_new_tab(&b).unwrap();
    app.editor.cursor_row = 2;
    app.editor.toggle_bookmark();
    let state = app.capture_session_state();
    assert_eq!(state.bookmarks.len(), 2, "both files' marks are saved");

    let mut next = App::new(tmp.path().to_path_buf()).unwrap();
    next.apply_session_state(&state);
    let marks = |app: &App, p: &std::path::Path| {
        tab_for(app, p)
            .bookmarks
            .get(p)
            .map(|s| s.iter().copied().collect::<Vec<_>>())
    };
    assert_eq!(marks(&next, &a), Some(vec![1, 3]));
    assert_eq!(marks(&next, &b), Some(vec![3]));

    // Bookmarks also reach tabs in inactive split groups.
    let mut split = App::new(tmp.path().to_path_buf()).unwrap();
    split.editor.open(&a).unwrap();
    split.split_editor();
    split.editor.open_preview(&b).unwrap();
    let mut map = std::collections::HashMap::new();
    map.insert(a.clone(), std::collections::BTreeSet::from([2]));
    split.restore_bookmarks_everywhere(&map);
    let inactive_tab = split
        .editor_layout
        .inactive_groups()
        .next()
        .unwrap()
        .editors
        .iter()
        .find(|e| e.path.as_deref() == Some(a.as_path()))
        .expect("a.txt in the first split");
    assert_eq!(inactive_tab.bookmarked_lines(), [2]);
}

/// Wait for the saved session read by `read_saved_session` to land.
fn poll_saved_session_until_done(app: &mut App) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        if app.poll_saved_session() {
            return true;
        }
        if app.saved_session.is_none() || std::time::Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

fn expand_for_session(app: &mut App, path: &Path) {
    app.tree.selected = app
        .tree
        .nodes
        .iter()
        .position(|row| row.path == path)
        .unwrap();
    app.tree.expand_selected();
}

fn settle_session_folders(app: &mut App) {
    crate::test_budget::await_spawned(std::time::Duration::from_secs(5), "saved folders", || {
        app.poll_saved_session();
        app.saved_folders.is_none()
    });
}

#[test]
fn saved_folders_follow_restored_roots_and_split_compact_rows_without_any_tabs() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("project");
    let lib = tmp.path().join("lib");
    let unused = tmp.path().join("unused");
    let sessions = tmp.path().join("sessions");
    let src = ws.join("src");
    let package = lib.join("pkg");
    let leaf = src.join("first/second/answer.txt");
    let gone = ws.join("gone");
    for path in [leaf.parent().unwrap(), &package, &unused, &gone] {
        std::fs::create_dir_all(path).unwrap();
    }
    std::fs::write(&leaf, "42").unwrap();
    std::fs::write(package.join("header.h"), "").unwrap();
    std::fs::write(unused.join("hidden"), "").unwrap();
    let mut initial = App::new(ws.clone()).unwrap();
    initial.session_dir = Some(sessions.clone());
    initial.workspace_folders_path = tmp.path().join("folders.json");
    for root in [&lib, &unused] {
        initial.add_workspace_folder(root.clone());
        initial.settle_workspace_load();
    }
    for path in [&src, &package, &gone] {
        expand_for_session(&mut initial, path);
    }
    initial.tree.selected = initial
        .tree
        .nodes
        .iter()
        .position(|n| n.path == unused)
        .unwrap();
    initial.tree.collapse_selected();
    initial.save_session_for_next_launch().unwrap();
    std::fs::write(src.join("top.txt"), "new sibling splits the compact row").unwrap();
    std::fs::remove_dir(&gone).unwrap();

    let mut next = App::new(ws).unwrap();
    next.session_dir = Some(sessions);
    next.workspace_folders_path = initial.workspace_folders_path.clone();
    next.restore_workspace_folders();
    next.read_saved_session(true);
    assert!(poll_saved_session_until_done(&mut next));
    assert!(
        !next.poll_saved_session(),
        "waiting for extra workspace sections"
    );
    assert!(next.saved_folders.is_some());
    next.settle_workspace_load();
    settle_session_folders(&mut next);
    let paths: Vec<_> = next.tree.nodes.iter().map(|n| n.path.clone()).collect();
    assert!(
        paths.contains(&leaf) && paths.contains(&src.join("top.txt")),
        "{paths:?}"
    );
    assert!(paths.contains(&package.join("header.h")));
    assert!(!paths.contains(&unused.join("hidden")));
    assert!(!paths.contains(&gone));
    assert!(next.editor.is_blank_initial());
}

/// Saved folders not open yet are still the layout: quitting, relaunching or
/// stopping before they open does not lose them.
#[test]
fn saved_folders_outlive_an_app_that_ends_before_opening_them() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("project");
    let dir = ws.join("src");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("child"), "").unwrap();
    let new_app = |sessions: &str| {
        let mut app = App::new(ws.clone()).unwrap();
        app.session_dir = Some(tmp.path().join(sessions));
        app
    };
    let mut initial = new_app("quit");
    expand_for_session(&mut initial, &dir);
    let open = initial.capture_session_state();
    assert!(open.explorer.expanded.contains(&dir));

    let mut waiting = new_app("quit");
    waiting.apply_session_state(&open);
    assert_eq!(waiting.capture_session_state().explorer, open.explorer);
    assert!(!waiting.poll_saved_session(), "started the folder job");
    assert_eq!(waiting.capture_session_state().explorer, open.explorer);
    waiting.save_session_for_next_launch().unwrap();

    let mut relaunched = new_app("relaunch");
    relaunched.apply_session_state(&open);
    relaunched.save_pending_folders().unwrap();
    for sessions in ["quit", "relaunch"] {
        let mut next = new_app(sessions);
        next.read_saved_session(true);
        assert!(poll_saved_session_until_done(&mut next));
        settle_session_folders(&mut next);
        let child = dir.join("child");
        assert!(next.tree.nodes.iter().any(|n| n.path == child));
    }

    // Nor does a worker that dies.
    let Some(save_restore::SavedFolders::Reading { job, .. }) = &waiting.saved_folders else {
        panic!("the folder job is under way");
    };
    job.wait(); // Its answer is gone, as from one that died.
    waiting.poll_saved_session();
    assert_eq!(waiting.capture_session_state().explorer, open.explorer);

    // What the user did in the Explorer meanwhile is the newer layout.
    waiting.tree.selected = 1;
    assert!(waiting.capture_session_state().explorer.is_empty());
}

#[test]
fn saved_folders_preserve_the_active_file_and_yield_to_navigation_or_an_opt_out() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("project");
    let dir = ws.join("src");
    std::fs::create_dir_all(&dir).unwrap();
    let a = ws.join("a");
    let b = ws.join("b");
    let c = ws.join("c");
    let child = dir.join("child");
    for path in [&a, &b, &c, &child] {
        std::fs::write(path, "first\nsecond\nthird\n").unwrap();
    }
    let sessions = tmp.path().join("sessions");
    let new_app = || {
        let mut app = App::new(ws.clone()).unwrap();
        app.session_dir = Some(sessions.clone());
        app
    };
    let mut initial = new_app();
    expand_for_session(&mut initial, &dir);
    for path in [&a, &b, &c] {
        initial.editor.open_pinned(path).unwrap();
    }
    initial.editor.select(1);
    initial.editor.cursor_row = 1;
    initial.editor.cursor_col = 2;
    initial.editor.scroll = 1;
    initial.toggle_bookmark();
    initial.save_session_for_next_launch().unwrap();
    std::fs::remove_file(&a).unwrap();

    let mut next = new_app();
    next.read_saved_session(true);
    assert!(poll_saved_session_until_done(&mut next));
    assert_eq!(next.editor.path.as_deref(), Some(b.as_path()));
    assert_eq!(next.editor.tab_count(), 2);
    assert_eq!(
        (
            next.editor.cursor_row,
            next.editor.cursor_col,
            next.editor.scroll
        ),
        (1, 2, 1)
    );
    assert!(!next.poll_saved_session(), "started the folder job");
    next.tree.selected = 1;
    settle_session_folders(&mut next);
    assert_eq!(next.tree.selected, 1);
    assert!(!next.tree.nodes.iter().any(|row| row.path == child));

    let mut welcome = new_app();
    welcome.restore_editors = false;
    welcome.read_saved_session(true);
    assert!(poll_saved_session_until_done(&mut welcome));
    assert!(welcome.editor.is_blank_initial());
    assert!(welcome.saved_folders.is_none());
    assert_eq!(
        welcome.all_bookmarks()[&b]
            .iter()
            .copied()
            .collect::<Vec<_>>(),
        [2]
    );

    let mut switched = new_app();
    switched.read_saved_session(true);
    switched.change_workspace_root(dir.clone());
    switched.settle_workspace_load();
    assert!(!switched.poll_saved_session());
    assert!(switched.editor.is_blank_initial());
    assert_eq!(switched.workspace_root(), dir);
}

/// A clean exit saves tabs and bookmarks without unsaved text and keeps the
/// session file across launches; another workspace ignores it (even if copied
/// under its own path); an already-open tab receives only bookmarks.
#[test]
fn saved_session_reopens_workspace_tabs_respects_isolation_and_open_tabs() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    let elsewhere = tmp.path().join("elsewhere");
    std::fs::create_dir(&ws).unwrap();
    std::fs::create_dir(&elsewhere).unwrap();
    let a = ws.join("a.txt");
    let b = ws.join("b.txt");
    std::fs::write(&a, "one\ntwo\nthree\n").unwrap();
    std::fs::write(&b, "one\ntwo\nthree\n").unwrap();
    let sessions = tmp.path().join("sessions");

    let mut app = App::new(ws.clone()).unwrap();
    app.session_dir = Some(sessions.clone());
    app.editor.open_pinned(&a).unwrap();
    app.editor.cursor_row = 2;
    app.toggle_bookmark();
    app.editor.insert_char('x');
    app.editor.open_in_new_tab(&b).unwrap();
    app.save_session_for_next_launch().unwrap();

    let saved = crate::session_state::saved_path(&sessions, &ws);
    let state = crate::session_state::SessionState::load(&saved).unwrap();
    assert!(
        state
            .tabs
            .iter()
            .all(|t| !t.dirty && t.unsaved_text.is_none()),
        "unsaved text is hot exit's to keep"
    );

    // Same workspace reopens its tabs and keeps the session file.
    let mut next = App::new(ws.clone()).unwrap();
    next.session_dir = Some(sessions.clone());
    next.read_saved_session(true);
    assert!(poll_saved_session_until_done(&mut next));
    assert_eq!(next.editor.tab_count(), 2);
    assert!(!tab_for(&next, &a).dirty);
    assert_eq!(tab_for(&next, &a).bookmarked_lines(), [3]);
    assert!(saved.exists(), "kept until the next clean exit");

    // Another workspace ignores it, even if copied to that workspace's path.
    let mut other = App::new(elsewhere.clone()).unwrap();
    other.session_dir = Some(sessions.clone());
    other.read_saved_session(true);
    assert!(!poll_saved_session_until_done(&mut other));
    assert!(other.editor.is_blank_initial(), "nothing of ws's opens");
    let mine = crate::session_state::saved_path(&sessions, &elsewhere);
    std::fs::copy(&saved, &mine).unwrap();
    other.read_saved_session(true);
    assert!(!poll_saved_session_until_done(&mut other));
    assert!(other.editor.is_blank_initial());

    // When a file is already open, saved tabs do not cover it; only bookmarks apply.
    for tabs in [false, true] {
        let mut open = App::new(ws.clone()).unwrap();
        open.session_dir = Some(sessions.clone());
        open.editor.open_pinned(&a).unwrap();
        open.read_saved_session(tabs);
        assert!(poll_saved_session_until_done(&mut open));
        assert_eq!(open.editor.tab_count(), 1, "b.txt stays closed");
        assert_eq!(open.editor.bookmarked_lines(), [3], "a's mark is back");
    }
}

/// Clean exits map moved bookmarks back to disk lines for both UTF-8 and
/// UTF-16LE files; on launch, saved marks relocate across disk edits, hot-exit
/// unsaved lines, and both combined.
#[test]
fn saved_session_relocates_bookmarks_across_disk_edits_utf16_and_hot_exit() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.txt");
    let u16_path = tmp.path().join("u16.txt");
    std::fs::write(&a, "one\ntwo\nthree\n").unwrap();
    let mut u16_bytes = vec![0xFF, 0xFE];
    for unit in "one\ntwo\nthree\n".encode_utf16() {
        u16_bytes.extend(unit.to_le_bytes());
    }
    std::fs::write(&u16_path, u16_bytes).unwrap();
    let sessions = tmp.path().join("sessions");

    // 1. Clean exit maps moved marks back to their disk line (UTF-8 and UTF-16).
    {
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.session_dir = Some(sessions.clone());
        app.editor.open_pinned(&a).unwrap();
        app.editor.cursor_row = 2;
        app.toggle_bookmark();
        app.editor.cursor_row = 0;
        app.editor.cursor_col = 0;
        app.editor.insert_str("zero\n");
        assert_eq!(app.editor.bookmarked_lines(), [4], "moved with edit");

        app.editor.open_in_new_tab(&u16_path).unwrap();
        assert_eq!(app.editor.lines[2], "three", "read as UTF-16");
        app.editor.cursor_row = 2;
        app.toggle_bookmark();
        app.editor.cursor_row = 0;
        app.editor.cursor_col = 0;
        app.editor.insert_str("zero\n");

        app.save_session_for_next_launch().unwrap();
        let saved = crate::session_state::saved_path(&sessions, tmp.path());
        let state = crate::session_state::SessionState::load(&saved).unwrap();
        assert_eq!(
            state.bookmarks[&a].iter().copied().collect::<Vec<_>>(),
            [3],
            "UTF-8 mark maps back to disk line 3"
        );
        assert_eq!(
            state.bookmarks[&u16_path]
                .iter()
                .copied()
                .collect::<Vec<_>>(),
            [3],
            "UTF-16 mark maps back to disk line 3"
        );
    }

    // 2. Saved mark relocates onto hot-exit unsaved lines, disk edits, and both.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.session_dir = Some(sessions.clone());
    app.editor.open_pinned(&a).unwrap();
    app.editor.cursor_row = 2;
    app.toggle_bookmark();
    app.save_session_for_next_launch().unwrap();

    // Hot-exit unsaved line above mark (disk unchanged).
    let mut unsaved_only = App::new(tmp.path().to_path_buf()).unwrap();
    unsaved_only.session_dir = Some(sessions.clone());
    unsaved_only.editor.open_pinned(&a).unwrap();
    unsaved_only.editor.insert_str("zero\n");
    unsaved_only.read_saved_session(false);
    assert!(poll_saved_session_until_done(&mut unsaved_only));
    assert_eq!(
        unsaved_only.editor.bookmarked_lines(),
        [4],
        "still on \"three\""
    );

    // Disk file changed since session save.
    std::fs::write(&a, "zero\none\ntwo\nthree\n").unwrap();
    let mut disk_changed = App::new(tmp.path().to_path_buf()).unwrap();
    disk_changed.session_dir = Some(sessions.clone());
    disk_changed.read_saved_session(true);
    assert!(poll_saved_session_until_done(&mut disk_changed));
    assert_eq!(disk_changed.editor.path.as_deref(), Some(a.as_path()));
    assert_eq!(
        disk_changed.editor.bookmarked_lines(),
        [4],
        "found \"three\" on disk"
    );

    // Disk file changed PLUS hot-exit unsaved line on top.
    let mut both = App::new(tmp.path().to_path_buf()).unwrap();
    both.session_dir = Some(sessions);
    both.editor.open_pinned(&a).unwrap();
    both.editor.insert_str("new\n");
    both.read_saved_session(false);
    assert!(poll_saved_session_until_done(&mut both));
    assert_eq!(
        both.editor.bookmarked_lines(),
        [5],
        "found on disk then followed unsaved edit"
    );
}

/// A file whose name is not UTF-8 cannot be written as JSON: its tab and
/// its marks are left out, and the rest of the session is still saved.
#[cfg(unix)]
#[test]
fn a_file_whose_name_is_not_utf8_does_not_stop_the_session_save() {
    use std::os::unix::ffi::OsStrExt;
    let tmp = tempfile::tempdir().unwrap();
    let odd = tmp.path().join(std::ffi::OsStr::from_bytes(b"caf\xe9.txt"));
    if std::fs::write(&odd, "one\ntwo\n").is_err() {
        return; // a filesystem that takes UTF-8 names only
    }
    let a = tmp.path().join("a.txt");
    std::fs::write(&a, "one\ntwo\n").unwrap();
    let sessions = tmp.path().join("sessions");
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.session_dir = Some(sessions.clone());
    app.editor.open_pinned(&odd).unwrap();
    app.toggle_bookmark();
    app.editor.open_in_new_tab(&a).unwrap();
    app.toggle_bookmark();
    app.save_session_for_next_launch().unwrap();
    let saved = crate::session_state::saved_path(&sessions, tmp.path());
    let state = crate::session_state::SessionState::load(&saved).unwrap();
    assert!(state.bookmarks.contains_key(&a));
    assert!(!state.bookmarks.contains_key(&odd));
    assert!(
        state
            .tabs
            .iter()
            .all(|t| t.path.as_deref() != Some(odd.as_path()))
    );
}

/// #1580: Ctrl/Cmd+N opens numbered untitled tabs without touching disk,
/// typing marks them unsaved so quitting asks by name, saving opens Save As
/// and frees the number, and numbers remain unique across split groups.
#[test]
fn untitled_tabs_number_across_splits_prompt_on_quit_and_save_as() {
    use crate::widgets::command_palette::Command;
    for mods in new_untitled_chords() {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = app_with_open_file(tmp.path(), "b.txt", "keep\n");
        app.handle_key(key(KeyCode::Char('n'), mods)).unwrap();
        assert_eq!(app.editor.tab_count(), 2, "{mods:?}");
        assert_eq!(app.editor.path, None);
        assert!(app.focus == Pane::Editor);
        let first = app.editor.active_index();
        assert_eq!(app.editor.tab_display_label(first), "Untitled-1");
        type_keys(&mut app, "trace");
        assert_eq!(app.editor.lines[0], "trace");
        app.handle_key(key(KeyCode::Char('n'), mods)).unwrap();
        assert_eq!(app.editor.tab_count(), 3);
        assert_eq!(
            app.editor.tab_display_label(app.editor.active_index()),
            "Untitled-2"
        );
        assert_eq!(
            app.editor.tab_display_label(first),
            "● Untitled-1",
            "typed into"
        );
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("b.txt")).unwrap(),
            "keep\n"
        );
        assert_eq!(
            std::fs::read_dir(tmp.path()).unwrap().count(),
            1,
            "no file is created on disk"
        );
    }

    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "b.txt", "keep\n");
    app.handle_key(key(KeyCode::Char('n'), KeyModifiers::SUPER))
        .unwrap();
    type_keys(&mut app, "x = 1");

    // Quitting asks and names the untitled tab.
    press_ctrl_q(&mut app);
    assert!(!app.quit);
    assert_eq!(app.pending_unsaved, Some(UnsavedExit::Quit));
    let screen = draw_screen(&mut app, 160, 40);
    assert!(screen.contains("Untitled-1"), "{screen}");
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();

    // Saving prompts Save As, writes file, adopts language, and frees Untitled-1.
    app.save();
    let prompt = app.prompt.as_mut().expect("Save asks where");
    assert!(matches!(prompt.kind, PromptKind::SaveAs));
    assert_eq!(prompt.buffer, "");
    prompt.buffer = String::from("scratch.py");
    app.commit_prompt();
    let saved = tmp.path().join("scratch.py");
    assert_eq!(app.editor.path.as_deref(), Some(saved.as_path()));
    assert!(
        std::fs::read_to_string(&saved)
            .unwrap()
            .starts_with("x = 1")
    );
    assert!(!app.editor.dirty);
    assert!(app.editor.language().is_some(), "a .py file is Python");
    let idx = app.editor.active_index();
    assert_eq!(app.editor.tab_display_label(idx), "scratch.py");

    // Untitled-1 is free again, and a second untitled in a split is Untitled-2.
    app.run_command(Command::NewUntitledFile);
    assert_eq!(
        app.editor.tab_display_label(app.editor.active_index()),
        "Untitled-1"
    );
    app.editor.select(0);
    app.split_editor_dir(editor_layout::SplitDir::Horizontal, true);
    assert!(app.editor_layout.is_split());
    app.run_command(Command::NewUntitledFile);
    assert_eq!(
        app.editor.tab_display_label(app.editor.active_index()),
        "Untitled-2"
    );
}

/// Typing `reload` on a disk conflict discards unsaved edits in the buffer
/// while keeping them recoverable in Local History.
#[test]
fn reloading_over_unsaved_edits_keeps_them_in_local_history() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, f) = app_with_a_disk_conflict(tmp.path());
    type_keys(&mut app, "reload");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(
        app.editor.lines.join("\n"),
        "RATE = 0.2  # from the other branch"
    );
    assert!(!app.editor.dirty);
    let held: Vec<String> = crate::history::entries_in(&app.history_root, &f)
        .iter()
        .map(|s| std::fs::read_to_string(&s.file).unwrap())
        .collect();
    assert!(
        held.iter().any(|h| h.contains("def tax(amount):")),
        "the discarded buffer is in Local History: {held:?}"
    );
}

/// #1568 negative: edits discarded at close ("Don't Save") are not on disk,
/// so their history does not apply to the file that reopens.
#[test]
fn discarded_edits_leave_no_history_behind() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.py");
    std::fs::write(&a, "value = 1\n").unwrap();
    let mut tabs = crate::widgets::editor::EditorTabs::new();
    tabs.open_pinned(&a).unwrap();
    tabs.end_line();
    tabs.insert_str("00");
    assert!(tabs.dirty);
    tabs.close_tab(tabs.active_index());
    tabs.open_pinned(&a).unwrap();
    assert_eq!(tabs.lines[0], "value = 1");
    assert!(!tabs.undo(), "nothing to undo in the file as it is on disk");
}

#[test]
fn idle_sleep_respects_secret_reveal_and_hot_exit_deadlines() {
    use std::time::{Duration, Instant};
    let tmp = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let app = app_with_open_file(tmp.path(), "a.txt", "alpha\n");
    let mut app = with_hot_exit(app, cache.path());
    app.auto_save = false;
    type_keys(&mut app, "x");
    app.editor.last_edit_at =
        Some(Instant::now() - App::HOT_EXIT_DELAY + Duration::from_millis(30));
    assert!(app.next_idle_wait(0) <= Duration::from_millis(30));
    app.marks_save_due = Some(Instant::now() + Duration::from_millis(10));
    assert!(app.next_idle_wait(0) <= Duration::from_millis(10));
    app.redaction_reveal_until = Some(Instant::now() + Duration::from_millis(5));
    assert!(app.next_idle_wait(0) <= Duration::from_millis(5));
    app.redaction_reveal_until = Some(Instant::now());
    assert_eq!(app.next_idle_wait(1), Duration::ZERO);
}

/// #1049: let a pending checkpoint complete without sleeping for its debounce.
fn flush_marks(app: &mut App) {
    assert!(app.marks_save_due.is_some());
    app.marks_save_due = Some(std::time::Instant::now());
    app.settle_bookmarks();
    app.flush_due_marks_save();
    assert!(app.marks_save_due.is_none());
    app.marks_writer.take().unwrap().wait().unwrap().unwrap();
}

#[test]
fn saved_marks_preserve_clean_tabs_and_order_watch_removals_before_quit() {
    let root = tempfile::tempdir().unwrap();
    let store = tempfile::tempdir().unwrap();
    let file = root.path().join("main.py");
    let second = root.path().join("other.py");
    std::fs::write(&file, "x = 1\nprint(x)\n").unwrap();
    std::fs::write(&second, "other\n").unwrap();
    let mut app = App::new(root.path().to_owned()).unwrap();
    app.session_dir = Some(store.path().to_owned());
    app.editor.open_pinned(&file).unwrap();
    app.save_session_for_next_launch().unwrap();
    app.editor.insert_str("unsaved line\n");
    app.commit_breakpoint_condition(file.clone(), 3, "x == 1");
    app.editor.open_in_new_tab(&second).unwrap();
    app.add_watch_expression(String::from("one"));
    app.add_watch_expression(String::from("two"));
    flush_marks(&mut app);
    let saved = app.saved_session_path().unwrap();
    let read = || crate::session_state::SessionState::load(&saved).unwrap();
    let state = read();
    assert_eq!(state.watch_expressions, ["one", "two"]);
    assert_eq!(state.tabs.len(), 1);
    assert_eq!(state.tabs[0].path.as_ref(), Some(&file));
    assert_eq!(state.breakpoints[&file][0].line, 2);
    assert_eq!(
        state.breakpoints[&file][0].line_text.as_deref(),
        Some("print(x)")
    );
    assert!(
        !std::fs::read_to_string(&saved)
            .unwrap()
            .contains("unsaved line")
    );

    app.remove_watch_expression(0);
    flush_marks(&mut app);
    assert_eq!(read().watch_expressions, ["two"]);
    app.run_command(crate::widgets::command_palette::Command::DebugClearWatch);
    flush_marks(&mut app);
    assert!(read().watch_expressions.is_empty());

    app.add_watch_expression(String::from("before"));
    app.marks_save_due = Some(std::time::Instant::now());
    app.flush_due_marks_save();
    assert!(app.marks_writer.is_some());
    app.add_watch_expression(String::from("after"));
    app.save_session_for_next_launch().unwrap();
    assert_eq!(read().watch_expressions, ["before", "after"]);
    assert!(app.marks_writer.is_none());
}

#[test]
fn saved_marks_bind_closed_files_before_f5_and_drop_unmatched_expressions() {
    let root = tempfile::tempdir().unwrap();
    let store = tempfile::tempdir().unwrap();
    let script = root.path().join("a.py");
    let other = root.path().join("b.py");
    std::fs::write(&script, "x = 1\nprint(x)\nreturn_value = x\n").unwrap();
    std::fs::write(&other, "run()\n").unwrap();
    let make_app = || {
        let mut app = App::new(root.path().to_owned()).unwrap();
        app.session_dir = Some(store.path().to_owned());
        app
    };
    let mut app = make_app();
    app.editor.open_pinned(&script).unwrap();
    app.commit_breakpoint_condition(script.clone(), 2, "x > 0");
    app.commit_hit_condition(script.clone(), 2, "2");
    app.commit_logpoint(script.clone(), 3, "return {x}");
    app.toggle_bookmark_at(2);
    app.editor.close_tab(0);
    app.settle_bookmarks();
    app.editor.open_pinned(&other).unwrap();
    app.debug_toggle_breakpoint();
    app.debug.temp_breakpoint = Some((other.clone(), 1));
    assert!(app.collect_editor_breakpoints().contains_key(&other));
    assert!(!app.capture_session_state().breakpoints.contains_key(&other));
    app.save_session_for_next_launch().unwrap();

    std::fs::write(&script, "# comment\nx = 1\nprint(x)\nother_call()\n").unwrap();
    let mut restored = make_app();
    restored.editor.open_pinned(&other).unwrap();
    restored.read_saved_session(false);
    assert!(poll_saved_session_until_done(&mut restored));
    let specs = restored.collect_editor_breakpoints();
    assert_eq!(specs.len(), 1);
    assert_eq!(specs[&script].len(), 1);
    let bp = &specs[&script][0];
    assert_eq!(bp.line, 3);
    assert_eq!(bp.condition.as_deref(), Some("x > 0"));
    assert_eq!(bp.hit_condition.as_deref(), Some("2"));
    assert!(bp.log_message.is_none());
    assert_eq!(restored.run_debug.breakpoints.len(), 1);
    assert_eq!(
        restored.all_bookmarks()[&script],
        std::collections::BTreeSet::from([3])
    );
    restored.editor.open_in_new_tab(&script).unwrap();
    restored.settle_bookmarks();
    assert!(restored.editor.breakpoints[&script].contains(&3));
    restored.editor.close_tab(1);
    restored.settle_bookmarks();
    restored.remove_breakpoint_at(&script, 3);
    flush_marks(&mut restored);
    assert!(restored.collect_editor_breakpoints().is_empty());
    let saved =
        crate::session_state::SessionState::load(&restored.saved_session_path().unwrap()).unwrap();
    assert!(saved.breakpoints.is_empty());
}

#[test]
fn saved_marks_do_not_evaluate_another_workspaces_watch_after_a_root_switch() {
    let parent = tempfile::tempdir().unwrap();
    let old = parent.path().join("old");
    let next = parent.path().join("next");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::create_dir_all(&next).unwrap();
    let saved = parent.path().join("sessions");
    let mut next_app = App::new(next.clone()).unwrap();
    next_app.session_dir = Some(saved.clone());
    next_app.add_watch_expression("next_only".into());
    next_app.save_session_for_next_launch().unwrap();
    let file = old.join("a.py");
    std::fs::write(&file, "print(1)\n").unwrap();
    let mut app = App::new(old.clone()).unwrap();
    app.session_dir = Some(saved.clone());
    app.editor.open_pinned(&file).unwrap();
    app.add_watch_expression("old_only".into());
    app.debug_toggle_breakpoint();
    app.toggle_bookmark();
    app.commit_function_breakpoint(String::from("work"));
    app.change_workspace_root(next.clone());
    app.settle_workspace_load();
    assert!(poll_saved_session_until_done(&mut app));
    assert_eq!(app.watch_exprs, ["next_only"]);
    assert!(app.all_breakpoints().is_empty());
    assert!(app.all_bookmarks().is_empty());
    assert!(app.function_breakpoints.is_empty());
    app.save_session_for_next_launch().unwrap();
    let original =
        crate::session_state::SessionState::load(&crate::session_state::saved_path(&saved, &old))
            .unwrap();
    assert_eq!(original.watch_expressions, ["old_only"]);
    assert_eq!(original.function_breakpoints, ["work"]);
    assert!(original.breakpoints.contains_key(&file));
    assert!(original.bookmarks.contains_key(&file));
}

/// #1049 review: a debugger paused in the workspace being left hears nothing
/// of the next workspace's marks, and a breakpoint whose line was edited and
/// saved after the last checkpoint is there again on the way back.
#[test]
fn a_root_switch_keeps_marks_with_their_own_debugger_and_edited_lines() {
    let parent = tempfile::tempdir().unwrap();
    let base = parent.path().canonicalize().unwrap();
    let [old, next] = ["old", "next"].map(|name| base.join(name));
    for dir in [&old, &next] {
        std::fs::create_dir(dir).unwrap();
    }
    let saved = base.join("sessions");
    let mut next_app = App::new(next.clone()).unwrap();
    next_app.session_dir = Some(saved.clone());
    next_app.add_watch_expression("next_only".into());
    next_app.commit_function_breakpoint(String::from("next_function"));
    next_app.save_session_for_next_launch().unwrap();

    let file = old.join("a.py");
    std::fs::write(&file, "print(1)\n").unwrap();
    let mut app = App::new(old.clone()).unwrap();
    app.session_dir = Some(saved);
    app.editor.open_pinned(&file).unwrap();
    app.debug_toggle_breakpoint();
    flush_marks(&mut app);
    let log = base.join("requests.log");
    let mut session = super::debug::recording_member(&log);
    session.stopped_thread = Some(1);
    session.phase = crate::dap::session::SessionPhase::Stopped;
    session.capabilities = serde_json::json!({"supportsFunctionBreakpoints": true});
    app.adopt_debug_session("old", session, crate::app::debugger::LaunchSlot::Replace);
    app.add_watch_expression("old_only".into());
    flush_marks(&mut app);
    app.editor.insert_str("edited ");
    app.write_current_to_disk();
    assert!(app.marks_save_due.is_some(), "a saved line is an anchor");

    app.change_workspace_root(next);
    app.settle_workspace_load();
    assert!(poll_saved_session_until_done(&mut app));
    assert_eq!(app.watch_exprs, ["next_only"]);
    assert_eq!(app.function_breakpoints, ["next_function"]);
    app.add_watch_expression("next_too".into());
    // Nor does its late reply answer the same expression here.
    let (_, named) = app.debug.sessions.iter_named_mut_indexed().next().unwrap();
    named
        .backlog
        .push(crate::dap::session::DapEvent::Evaluated {
            context: String::from("watch"),
            expression: String::from("next_only"),
            result: String::from("old value"),
            success: true,
            variables_ref: 7,
        });
    app.poll_dap();
    assert!(app.watch_vals.is_empty() && app.watch_refs.is_empty());

    app.change_workspace_root(old);
    app.settle_workspace_load();
    assert!(poll_saved_session_until_done(&mut app));
    assert_eq!(app.all_breakpoints()[&file][0].line, 1);
    app.add_watch_expression("the_last".into());
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(5),
        "the adapter's log",
        || std::fs::read_to_string(&log).is_ok_and(|sent| sent.contains("the_last")),
    );
    let sent = std::fs::read_to_string(&log).unwrap();
    assert!(sent.contains("old_only"));
    assert!(!sent.contains("next_"), "{sent}");
}

/// #1049 review: what happens before the saved marks are read, or in another
/// croft on the same workspace, adds to them and takes none away.
#[test]
fn saved_marks_survive_an_early_quit_a_quick_return_and_a_second_croft() {
    let parent = tempfile::tempdir().unwrap();
    let base = parent.path().canonicalize().unwrap();
    let [root, away] = ["root", "away"].map(|name| base.join(name));
    for dir in [&root, &away] {
        std::fs::create_dir(dir).unwrap();
    }
    let file = root.join("a.py");
    std::fs::write(&file, "one\ntwo\nthree\nfour\n").unwrap();
    let store = base.join("sessions");
    let make_app = || {
        let mut app = App::new(root.clone()).unwrap();
        app.session_dir = Some(store.clone());
        app
    };
    let read = || {
        crate::session_state::SessionState::load(&crate::session_state::saved_path(&store, &root))
            .unwrap()
    };
    let lines = |state: &crate::session_state::SessionState| {
        let mut lines: Vec<_> = state.breakpoints[&file].iter().map(|b| b.line).collect();
        lines.sort();
        lines
    };
    let mut first = make_app();
    first.editor.open_pinned(&file).unwrap();
    first.commit_breakpoint_condition(file.clone(), 1, "x > 0");
    first.commit_function_breakpoint("work".into());
    first.add_watch_expression("saved".into());
    first.save_session_for_next_launch().unwrap();

    // Quit with the read still pending: tabs, marks and all are kept.
    let mut hasty = make_app();
    hasty.read_saved_session(true);
    hasty.restore_editors = true;
    hasty.saved_session.as_mut().unwrap().1 = true;
    hasty.add_watch_expression("early".into());
    hasty.save_session_for_next_launch().unwrap();
    assert_eq!(read().watch_expressions, ["saved", "early"]);
    assert_eq!(read().function_breakpoints, ["work"]);
    assert_eq!(read().tabs.len(), 1);
    assert_eq!(lines(&read()), [1]);

    // Cleared before they showed, they are gone, here and in the file.
    let mut clearing = make_app();
    clearing.read_saved_session(false);
    clearing.run_command(crate::widgets::command_palette::Command::DebugClearWatch);
    clearing.debug_clear_function_breakpoints();
    assert!(poll_saved_session_until_done(&mut clearing));
    assert!(clearing.watch_exprs.is_empty() && clearing.function_breakpoints.is_empty());
    flush_marks(&mut clearing);
    assert!(read().watch_expressions.is_empty());
    assert!(read().function_breakpoints.is_empty());
    clearing.add_watch_expression("saved".into());
    flush_marks(&mut clearing);

    // Two crofts at once: each writes its own changes only.
    let mut second = make_app();
    second.read_saved_session(false);
    assert!(poll_saved_session_until_done(&mut second));
    clearing.add_watch_expression("theirs".into());
    clearing.editor.open_pinned(&file).unwrap();
    clearing.commit_breakpoint_condition(file.clone(), 3, "y > 0");
    flush_marks(&mut clearing);
    second.remove_watch_expression(0);
    second.editor.open_pinned(&file).unwrap();
    second.settle_bookmarks();
    second.commit_breakpoint_condition(file.clone(), 4, "z > 0");
    flush_marks(&mut second);
    assert_eq!(read().watch_expressions, ["theirs"]);
    assert_eq!(lines(&read()), [1, 3, 4]);

    // Left and come back to at once: the write on its way, held up until
    // both switches are over, is waited for.
    second.add_watch_expression("last".into());
    let turn = crate::session_state::hold_for_update(&second.saved_session_path().unwrap());
    second.change_workspace_root(away);
    second.settle_workspace_load();
    second.change_workspace_root(root.clone());
    second.settle_workspace_load();
    assert!(!second.poll_saved_session());
    drop(turn);
    assert!(poll_saved_session_until_done(&mut second));
    assert_eq!(second.watch_exprs, ["theirs", "last"]);
}

/// #1049 review: a relaunch's marks sit on the text its tab carries, also when
/// another split holds them, and the handoff goes only once they are saved.
#[test]
fn a_handoff_keeps_marks_on_their_text_and_goes_once_they_are_saved() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let file = root.join("a.py");
    std::fs::write(&file, "one\ntwo\nthree\n").unwrap();
    let store = tmp.path().join("sessions");
    let make_app = || {
        let mut app = App::new(root.clone()).unwrap();
        app.session_dir = Some(store.clone());
        app
    };
    let mut app = make_app();
    app.editor.open_pinned(&file).unwrap();
    app.commit_breakpoint_condition(file.clone(), 2, "x > 0");
    app.toggle_bookmark_at(3);
    app.split_editor();
    let split = app
        .editor_layout
        .inactive_groups_mut()
        .next()
        .expect("a second group");
    split.insert_str("unsaved\n");
    assert!(!app.editor.dirty);
    let state = app.capture_handoff();
    assert!(state.marks_saved && app.marks_save_due.is_none());
    assert_eq!(state.breakpoints[&file][0].line, 3, "on the split's text");
    assert_eq!(
        state.bookmarks[&file],
        std::collections::BTreeSet::from([4])
    );
    let read = || {
        crate::session_state::SessionState::load(&crate::session_state::saved_path(&store, &root))
            .unwrap()
    };
    assert_eq!(read().breakpoints[&file][0].line, 2, "on the file's");

    // One an older croft wrote, or that could not be saved, is saved first.
    let handoff = tmp.path().join("handoff.json");
    let mut newer = state.clone();
    newer.watch_expressions = vec!["newer".into()];
    std::fs::write(&handoff, "{}").unwrap();
    let mut updated = make_app();
    let _ = updated.apply_session_state(&newer);
    newer.marks_saved = false;
    updated.adopt_handoff_marks(handoff.clone(), &newer, false);
    updated
        .marks_writer
        .take()
        .unwrap()
        .wait()
        .unwrap()
        .unwrap();
    assert!(!handoff.exists());
    assert_eq!(read().watch_expressions, ["newer"]);
    assert_eq!(read().breakpoints[&file][0].line, 2);

    // Relaunched before the saved marks were read: the next one reads them.
    let mut early = make_app();
    early.read_saved_session(false);
    let state = early.capture_handoff();
    assert!(state.marks_saved && state.marks_unread && state.watch_expressions.is_empty());
    std::fs::write(&handoff, "{}").unwrap();
    let mut updated = make_app();
    let _ = updated.apply_session_state(&state);
    updated.adopt_handoff_marks(handoff.clone(), &state, false);
    assert!(poll_saved_session_until_done(&mut updated));
    assert!(!handoff.exists());
    assert_eq!(updated.watch_exprs, ["newer"]);

    // The same while the session file can't be written: the handoff has the
    // new marks alone, and the next croft adds them to the unread ones.
    let turn = crate::session_state::hold_for_update(&early.saved_session_path().unwrap());
    let mut early = make_app();
    early.read_saved_session(false);
    early.add_watch_expression("early".into());
    let state = early.capture_handoff();
    assert!(!state.marks_saved && state.marks_unread);
    assert_eq!(read().watch_expressions, ["newer"], "not past the lock");
    drop(turn);
    std::fs::write(&handoff, "{}").unwrap();
    let mut updated = make_app();
    let _ = updated.apply_session_state(&state);
    updated.adopt_handoff_marks(handoff.clone(), &state, false);
    assert!(poll_saved_session_until_done(&mut updated));
    assert!(!handoff.exists());
    assert_eq!(read().watch_expressions, ["newer", "early"]);
    assert_eq!(updated.watch_exprs, ["early", "newer"]);
    assert_eq!(read().breakpoints[&file][0].line, 2);

    // A file that can't be read for a while keeps its saved marks.
    let aside = tmp.path().join("aside.py");
    std::fs::rename(&file, &aside).unwrap();
    updated.add_watch_expression("third".into());
    flush_marks(&mut updated);
    std::fs::rename(&aside, &file).unwrap();
    assert_eq!(read().watch_expressions.len(), 3);
    assert_eq!(read().breakpoints[&file][0].line, 2);
}

/// #1049 review: a launch waits for the saved breakpoints, a stop takes it
/// back, and a kept breakpoint finds its line in a file changed meanwhile.
#[test]
fn a_launch_waits_for_the_saved_marks_and_kept_ones_follow_their_text() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let file = root.join("a.py");
    std::fs::write(&file, "one\ntwo\n").unwrap();
    let store = tmp.path().join("sessions");
    let mut app = App::new(root.clone()).unwrap();
    app.session_dir = Some(store.clone());
    app.editor.open_pinned(&file).unwrap();
    app.commit_breakpoint_condition(file.clone(), 2, "x > 0");
    app.save_session_for_next_launch().unwrap();

    let mut app = App::new(root).unwrap();
    app.session_dir = Some(store);
    let seen = std::rc::Rc::new(std::cell::Cell::new(0));
    let launch = |app: &mut App| {
        let seen = seen.clone();
        app.launch_with_unsaved_saved(move |app| {
            seen.set(seen.get() + 1 + app.collect_editor_breakpoints().len());
        });
    };
    app.read_saved_session(false);
    launch(&mut app);
    assert_eq!(seen.get(), 0);
    assert!(app.status.contains("saved breakpoints"), "{}", app.status);
    app.debug_stop_by_user();
    launch(&mut app);
    assert!(poll_saved_session_until_done(&mut app));
    assert_eq!(seen.get(), 2, "once, with the breakpoint");
    launch(&mut app);
    assert_eq!(seen.get(), 4, "at once from here on");

    std::fs::write(&file, "zero\none\ntwo\n").unwrap();
    app.editor.open_pinned(&file).unwrap();
    app.settle_bookmarks();
    assert_eq!(app.all_breakpoints()[&file][0].line, 3);
    app.editor.close_tab(0);
    app.settle_bookmarks();
    std::fs::write(&file, "zero\none\nother\n").unwrap();
    app.editor.open_pinned(&file).unwrap();
    app.settle_bookmarks();
    assert!(app.all_breakpoints().is_empty(), "its line is gone");
}

/// #1049 review: marks set while the saved ones load join them, a launch
/// asked for meanwhile runs the file it was asked for in, and a tab closed
/// while its file is away leaves the saved marks as they were.
#[test]
fn early_marks_join_the_saved_ones_and_a_launch_keeps_its_file() {
    use std::collections::BTreeSet;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let file = root.join("a.py");
    let other = root.join("b.py");
    std::fs::write(&file, "one\ntwo\nthree\nfour\n").unwrap();
    std::fs::write(&other, "other\n").unwrap();
    let store = tmp.path().join("sessions");
    let make_app = || {
        let mut app = App::new(root.clone()).unwrap();
        app.session_dir = Some(store.clone());
        app.editor.open_pinned(&file).unwrap();
        app
    };
    let mut app = make_app();
    app.commit_breakpoint_condition(file.clone(), 1, "x > 0");
    app.commit_breakpoint_condition(file.clone(), 2, "old");
    app.toggle_bookmark_at(1);
    app.save_session_for_next_launch().unwrap();

    let mut app = make_app();
    app.read_saved_session(true);
    app.commit_breakpoint_condition(file.clone(), 2, "new");
    app.commit_breakpoint_condition(file.clone(), 4, "y > 0");
    app.toggle_bookmark_at(3);
    let seen = std::rc::Rc::new(std::cell::RefCell::new(None));
    let front = seen.clone();
    app.launch_with_unsaved_saved(move |app| *front.borrow_mut() = app.editor.path.clone());
    app.editor.open_in_new_tab(&other).unwrap();
    assert!(poll_saved_session_until_done(&mut app));
    let conditions: Vec<_> = app.all_breakpoints()[&file]
        .iter()
        .map(|bp| (bp.line, bp.condition.clone().unwrap()))
        .collect();
    let expected = [(1, "x > 0"), (2, "new"), (4, "y > 0")];
    assert_eq!(conditions, expected.map(|(line, c)| (line, c.to_string())));
    assert_eq!(app.all_bookmarks()[&file], BTreeSet::from([1, 3]));
    assert_eq!(seen.borrow().as_ref(), Some(&file));
    assert_eq!(app.editor.path.as_ref(), Some(&other), "back in front");
    flush_marks(&mut app);
    let read = || {
        crate::session_state::SessionState::load(&crate::session_state::saved_path(&store, &root))
            .unwrap()
    };
    let saved = read();
    assert_eq!(saved.breakpoints[&file].len(), 3);

    let tab = app.editor.find_tab_with_path(&file).unwrap();
    app.editor.select(tab);
    app.editor.insert_str("edited ");
    let aside = tmp.path().join("aside.py");
    std::fs::rename(&file, &aside).unwrap();
    app.editor.close_tab(tab);
    app.settle_bookmarks();
    app.add_watch_expression("later".into());
    flush_marks(&mut app);
    std::fs::rename(&aside, &file).unwrap();
    app.add_watch_expression("later still".into());
    flush_marks(&mut app);
    assert_eq!(read().breakpoints, saved.breakpoints);
    assert_eq!(read().bookmarks, saved.bookmarks);
    assert_eq!(read().bookmark_text, saved.bookmark_text);
}

/// #1049 review: the failure breakpoint is left out of the saved ones where
/// it is now, and one of the user's that takes its old line is not.
#[test]
fn a_failure_breakpoint_is_told_from_the_users_after_an_edit() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "a.py", "one\ntwo\nthree\n");
    let file = app.editor.path.clone().unwrap();
    app.commit_breakpoint_condition(file.clone(), 1, "mine");
    app.commit_breakpoint_condition(file.clone(), 2, "failure");
    app.debug.temp_breakpoint = Some((file.clone(), 2));
    app.settle_bookmarks();
    app.editor.cursor_row = 0;
    app.editor.cursor_col = 0;
    app.editor.insert_str("new\n");
    app.settle_bookmarks();
    let lines = |app: &App| {
        let marks = app.capture_marks();
        let bps = marks.breakpoints[&file].iter();
        bps.map(|bp| bp.condition.clone().unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(app.all_breakpoints()[&file].len(), 2);
    assert_eq!(lines(&app), ["mine"]);
    app.disarm_failure_breakpoint();
    assert_eq!(app.all_breakpoints()[&file][0].line, 2);
    assert_eq!(app.all_breakpoints()[&file].len(), 1);
}

/// #1049: breakpoints (plain, conditional, hit-count, logpoint, and function)
/// and bookmarks persist per workspace across restart, survive external edits
/// by re-anchoring on line text, flush on debounced change even without Ctrl+Q,
/// and carry across a self-update re-exec handoff.
#[test]
fn breakpoints_and_bookmarks_persist_relocate_and_survive_reexec() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    std::fs::create_dir(&ws).unwrap();
    let a = ws.join("big.py");
    std::fs::write(
        &a,
        "def work(x):\n    y = x + 1\n    z = y * 2\n    return z\n",
    )
    .unwrap();
    let sessions = tmp.path().join("sessions");

    let mut app = App::new(ws.clone()).unwrap();
    app.session_dir = Some(sessions.clone());
    app.editor.open_pinned(&a).unwrap();

    // Line 2: conditional + hit-count breakpoint; line 3: logpoint; line 4: bookmark.
    app.commit_breakpoint_condition(a.clone(), 2, "x > 5");
    app.commit_hit_condition(a.clone(), 2, "3");
    app.commit_logpoint(a.clone(), 3, "y={y}");
    app.commit_function_breakpoint(String::from("work"));
    app.add_watch_expression(String::from("x + y"));
    app.watch_vals.insert(
        String::from("x + y"),
        (String::from("private result"), true),
    );
    app.editor.cursor_row = 3;
    app.toggle_bookmark();

    // Debounced save flushes to disk without requiring Ctrl+Q.
    flush_marks(&mut app);
    let saved_path = crate::session_state::saved_path(&sessions, &ws);
    assert!(saved_path.exists(), "debounced save wrote session file");

    // 1. Self-update re-exec handoff carries all breakpoints & bookmarks in SessionState.
    let handoff = app.capture_session_state();
    let mut updated = App::new(ws.clone()).unwrap();
    let _ = updated.apply_session_state(&handoff);
    assert_eq!(updated.function_breakpoints, vec!["work"]);
    assert_eq!(updated.watch_exprs, ["x + y"]);
    assert!(updated.watch_vals.is_empty());
    assert_eq!(
        updated.editor.breakpoints.get(&a),
        Some(&std::collections::BTreeSet::from([2, 3]))
    );
    assert_eq!(
        updated
            .editor
            .breakpoint_conditions
            .get(&a)
            .and_then(|m| m.get(&2))
            .map(String::as_str),
        Some("x > 5")
    );
    assert_eq!(
        updated
            .editor
            .breakpoint_hit_conditions
            .get(&a)
            .and_then(|m| m.get(&2))
            .map(String::as_str),
        Some("3")
    );
    assert_eq!(
        updated
            .editor
            .breakpoint_logs
            .get(&a)
            .and_then(|m| m.get(&3))
            .map(String::as_str),
        Some("y={y}")
    );
    assert_eq!(updated.editor.bookmarked_lines(), vec![4]);
    assert_eq!(updated.run_debug.breakpoints.len(), 2);

    // 2. External edit inserts two header lines before reopening: breakpoints
    // and bookmarks re-anchor by their saved line text to lines 4, 5, and 6.
    std::fs::write(
        &a,
        "# header 1\n# header 2\ndef work(x):\n    y = x + 1\n    z = y * 2\n    return z\n",
    )
    .unwrap();
    let mut reopened = App::new(ws.clone()).unwrap();
    reopened.session_dir = Some(sessions.clone());
    reopened.editor.open_pinned(&a).unwrap();
    reopened.read_saved_session(false);
    assert!(poll_saved_session_until_done(&mut reopened));
    assert_eq!(
        reopened.editor.breakpoints.get(&a),
        Some(&std::collections::BTreeSet::from([4, 5])),
        "breakpoints relocated +2 lines with external edit"
    );
    assert_eq!(
        reopened
            .editor
            .breakpoint_conditions
            .get(&a)
            .and_then(|m| m.get(&4))
            .map(String::as_str),
        Some("x > 5")
    );
    assert_eq!(
        reopened
            .editor
            .breakpoint_hit_conditions
            .get(&a)
            .and_then(|m| m.get(&4))
            .map(String::as_str),
        Some("3")
    );
    assert_eq!(
        reopened
            .editor
            .breakpoint_logs
            .get(&a)
            .and_then(|m| m.get(&5))
            .map(String::as_str),
        Some("y={y}")
    );
    assert_eq!(reopened.editor.bookmarked_lines(), vec![6]);
    assert_eq!(reopened.function_breakpoints, vec!["work"]);
    assert_eq!(reopened.watch_exprs, ["x + y"]);
    assert!(reopened.watch_vals.is_empty());
    assert!(
        !std::fs::read_to_string(&saved_path)
            .unwrap()
            .contains("private result")
    );
    assert_eq!(reopened.run_debug.breakpoints.len(), 2);
}

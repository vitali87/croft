//! Diff views, the merge editor and disk-conflict prompts.

use super::*;

/// Side-by-side diff selection: mouse drag and double-click copy via Cmd+C
/// (cross-platform via the per-thread clipboard mock), and word selection
/// highlights every other occurrence on screen.
#[test]
fn diff_selection_copy_and_occurrence_highlighting() {
    use crossterm::event::{MouseEvent, MouseEventKind};
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let f1 = tmp.path().join("a.txt");
    let f2 = tmp.path().join("b.txt");
    std::fs::write(
        &f1,
        "alpha bravo charlie\nalpha three\ndelta alpha\nalpha four\n",
    )
    .unwrap();
    std::fs::write(
        &f2,
        "alpha BRAVO charlie\nalpha three\nDELTA alpha\nalpha four\nalpha five\n",
    )
    .unwrap();
    app.editor.open_diff(&f1, &f2).unwrap();
    app.focus = Pane::Editor;
    let backend = ratatui::backend::TestBackend::new(140, 50);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    term.draw(|f| app.render(f)).unwrap();

    let diff = app.editor.diff.as_ref().unwrap();
    let l_gutter = (diff.left_lines.len() + 1).to_string().len() as u16 + 1;
    let l_text_x = app.editor.last_inner.x + l_gutter + 2;
    let body_top = app.editor.last_inner.y + 1;

    // Drag across cols 0..5 ("delta") on row 2 left column, then Cmd+C.
    let drag_y = body_top + 2;
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: l_text_x,
        row: drag_y,
        modifiers: KeyModifiers::NONE,
    });
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Drag(MouseButton::Left),
        column: l_text_x + 5,
        row: drag_y,
        modifiers: KeyModifiers::NONE,
    });
    let sel = app
        .editor
        .diff
        .as_ref()
        .unwrap()
        .selection
        .expect("drag must have produced a diff selection");
    assert!(
        sel.has_area(),
        "drag must produce a non-zero-area selection"
    );
    let _ = app.handle_key(key(KeyCode::Char('c'), KeyModifiers::SUPER));
    let got = crate::clipboard::read_string()
        .expect("Cmd+C on a diff selection must put text on the clipboard");
    assert_eq!(
        got, "delta",
        "drag + Cmd+C must copy the exact left-side text"
    );
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        column: l_text_x + 5,
        row: drag_y,
        modifiers: KeyModifiers::NONE,
    });

    // Double-click "bravo" (starts at col 6) on row 0 left column, then Cmd+C.
    let bravo_x = l_text_x + 8;
    for _ in 0..2 {
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: bravo_x,
            row: body_top,
            modifiers: KeyModifiers::NONE,
        });
    }
    let sel = app
        .editor
        .diff
        .as_ref()
        .unwrap()
        .selection
        .expect("double-click must produce a word selection");
    assert!(sel.has_area(), "word selection must span >0 chars");
    let _ = app.handle_key(key(KeyCode::Char('c'), KeyModifiers::SUPER));
    let got = crate::clipboard::read_string()
        .expect("Cmd+C after double-click must put the word on the clipboard");
    assert_eq!(
        got, "bravo",
        "double-click + Cmd+C must copy the clicked word"
    );

    // Selecting "alpha" highlights every other occurrence in the diff.
    {
        let diff = app.editor.diff.as_mut().unwrap();
        diff.select_word_at(crate::widgets::diff::DiffSide::Left, 0, 0);
        assert_eq!(diff.selection_text().as_deref(), Some("alpha"));
    }
    let buf = draw_buffer(&mut app, 140, 50);
    let occurrence = app.theme.ui(Color::Rgb(0x37, 0x61, 0x8e));
    let occ_cells = count_bg(&buf, occurrence);
    assert!(
        occ_cells >= 10,
        "selecting 'alpha' must highlight all other occurrences; got only {occ_cells} cells"
    );
}

/// Diff tab lifecycle: a `diff://` link records one Go-Back entry, opening one
/// of its files opens beside the diff and reuses that tab, Enter jumps to the
/// file/line under the caret, and Cmd+W closes the diff tab.
#[test]
fn diff_tab_open_enter_go_back_and_close() {
    let tmp = tempfile::tempdir().unwrap();
    let origin = tmp.path().join("origin.rs");
    let left = tmp.path().join("left.rs");
    let right = tmp.path().join("right.rs");
    std::fs::write(&origin, "fn main() {}\nlet x = 1;\n").unwrap();
    std::fs::write(&left, "fn left() {}\n").unwrap();
    std::fs::write(&right, "fn right() {}\n").unwrap();

    // A `diff://` link is ONE jump so one Back returns to the click location.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&origin).unwrap();
    app.editor.cursor_row = 1;
    app.editor.cursor_col = 4;
    let lref = crate::file_ref::FileRef {
        path: left.to_string_lossy().into_owned(),
        line: 1,
        column: None,
        end_line: None,
    };
    let rref = crate::file_ref::FileRef {
        path: right.to_string_lossy().into_owned(),
        line: 1,
        column: None,
        end_line: None,
    };
    assert!(app.open_side_by_side(&lref, &rref), "both sides open");
    app.nav_back();
    assert_eq!(app.editor.path.as_deref(), Some(origin.as_path()));
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (1, 4));

    // Opening a file whose diff is open opens it beside the diff, and Enter
    // inside the diff jumps to the file/line under the caret.
    let a = tmp.path().join("a.txt");
    let b = tmp.path().join("b.txt");
    std::fs::write(&a, "alpha\nbravo\n").unwrap();
    std::fs::write(&b, "alpha\nBRAVO\ncharlie\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_diff(&a, &b).unwrap();
    let diff_tab = app.editor.active_index();

    app.editor.open_preview(&a).unwrap();
    assert!(app.editor.diff.is_none(), "must not land back on the diff");
    assert_eq!(app.editor.path.as_deref(), Some(a.as_path()));
    assert_eq!(app.editor.lines[0], "alpha");
    assert_eq!(app.editor.editors.len(), 2, "the diff stays open beside it");
    assert!(app.editor.editors[diff_tab].diff.is_some());
    app.editor.open_preview(&a).unwrap();
    assert_eq!(app.editor.editors.len(), 2, "reuses the file's tab");

    app.editor.select(diff_tab);
    app.focus = Pane::Editor;
    app.editor
        .diff
        .as_mut()
        .unwrap()
        .start_selection(crate::widgets::diff::DiffSide::Right, 2, 0);
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(app.editor.diff.is_none(), "Enter leaves the diff");
    assert_eq!(app.editor.path.as_deref(), Some(b.as_path()));
    assert_eq!(app.editor.cursor_row, 2, "lands on the 'charlie' line");

    // Cmd+W closes a diff tab instead of being swallowed by handle_diff_key.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_diff(&a, &b).unwrap();
    app.focus = Pane::Editor;
    assert!(app.editor.diff.is_some(), "setup: diff must be open");
    app.handle_key(key(KeyCode::Char('w'), KeyModifiers::SUPER))
        .unwrap();
    assert!(
        app.editor.diff.is_none(),
        "Cmd+W on a diff view must close the tab"
    );
}

/// Diff keyboard (Up/Down/PageUp/PageDown/Home/End/Left/Right) and mouse wheel
/// (vertical + horizontal) scrolling and panning.
#[test]
fn diff_keyboard_and_mouse_scrolling_and_panning() {
    use crossterm::event::{MouseEvent, MouseEventKind};
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let f1 = tmp.path().join("a.txt");
    let f2 = tmp.path().join("b.txt");
    let pad: String = std::iter::repeat_n('x', 190).collect();
    let left: String = (0..30).map(|i| format!("left-{i:02}-{pad}\n")).collect();
    let right: String = (0..30).map(|i| format!("right-{i:02}-{pad}\n")).collect();
    std::fs::write(&f1, left).unwrap();
    std::fs::write(&f2, right).unwrap();
    app.editor.open_diff(&f1, &f2).unwrap();
    app.editor.last_inner = Rect {
        x: 0,
        y: 0,
        width: 80,
        height: 12,
    };
    app.editor.last_area = Rect {
        x: 0,
        y: 0,
        width: 80,
        height: 20,
    };
    app.editor.last_full_area = app.editor.last_area;
    app.focus_pane(Pane::Editor);

    // Vertical keyboard scroll (page = 10 for inner height 12).
    app.handle_key(key(KeyCode::Down, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.diff.as_ref().unwrap().scroll, 1);
    app.handle_key(key(KeyCode::PageDown, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.diff.as_ref().unwrap().scroll, 11);
    app.handle_key(key(KeyCode::Up, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.diff.as_ref().unwrap().scroll, 10);
    app.handle_key(key(KeyCode::PageUp, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.diff.as_ref().unwrap().scroll, 0);
    app.handle_key(key(KeyCode::End, KeyModifiers::NONE))
        .unwrap();
    let total = app.editor.diff.as_ref().unwrap().rows.len();
    assert_eq!(app.editor.diff.as_ref().unwrap().scroll, total);
    app.handle_key(key(KeyCode::Home, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.diff.as_ref().unwrap().scroll, 0);

    // Horizontal keyboard panning; vertical Down still scrolls vertically.
    app.handle_key(key(KeyCode::Right, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.diff.as_ref().unwrap().scroll_x, 4);
    app.handle_key(key(KeyCode::Right, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.diff.as_ref().unwrap().scroll_x, 8);
    app.handle_key(key(KeyCode::Left, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.diff.as_ref().unwrap().scroll_x, 4);
    let before_y = app.editor.diff.as_ref().unwrap().scroll;
    app.handle_key(key(KeyCode::Down, KeyModifiers::NONE))
        .unwrap();
    assert!(app.editor.diff.as_ref().unwrap().scroll >= before_y);
    app.editor.diff.as_mut().unwrap().scroll = 0;
    app.editor.diff.as_mut().unwrap().scroll_x = 0;

    // Mouse vertical and horizontal wheels.
    for (kind, want_y, want_x) in [
        (MouseEventKind::ScrollDown, 3, 0),
        (MouseEventKind::ScrollUp, 0, 0),
        (MouseEventKind::ScrollRight, 0, 4),
        (MouseEventKind::ScrollLeft, 0, 0),
    ] {
        app.handle_mouse(MouseEvent {
            kind,
            column: 5,
            row: 5,
            modifiers: KeyModifiers::NONE,
        });
        let diff = app.editor.diff.as_ref().unwrap();
        assert_eq!((diff.scroll, diff.scroll_x), (want_y, want_x), "{kind:?}");
    }
}

/// Compare-anchor shortcuts (Cmd+K S, Ctrl+D toggle/compare) and comparing an
/// unsaved buffer against a file on disk.
#[test]
fn compare_anchor_chords_and_unsaved_buffer_diff() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.txt");
    let b = tmp.path().join("b.txt");
    std::fs::write(&a, "alpha\nbravo\n").unwrap();
    std::fs::write(&b, "alpha\nBRAVO\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    // Cmd+K then S selects the active editor file for compare.
    app.editor.path = Some(a.clone());
    app.handle_key(key(KeyCode::Char('k'), KeyModifiers::SUPER))
        .unwrap();
    app.handle_key(key(KeyCode::Char('s'), KeyModifiers::NONE))
        .unwrap();
    assert!(app.cmd_k_leader.is_none(), "chord consumes armed leader");
    assert_eq!(app.compare_anchor.as_deref(), Some(a.as_path()));

    // Ctrl+D on the already-anchored file toggles the anchor off.
    let a_idx = app.tree.nodes.iter().position(|n| n.path == a).unwrap();
    let b_idx = app.tree.nodes.iter().position(|n| n.path == b).unwrap();
    app.tree.selected = a_idx;
    app.handle_key(key(KeyCode::Char('d'), KeyModifiers::CONTROL))
        .unwrap();
    assert!(app.compare_anchor.is_none(), "second press toggles off");

    // Ctrl+D on a.txt anchors it, then Ctrl+D on b.txt opens a diff tab.
    app.handle_key(key(KeyCode::Char('d'), KeyModifiers::CONTROL))
        .unwrap();
    assert_eq!(app.compare_anchor.as_deref(), Some(a.as_path()));
    app.tree.selected = b_idx;
    app.handle_key(key(KeyCode::Char('d'), KeyModifiers::CONTROL))
        .unwrap();
    assert!(app.compare_anchor.is_none(), "anchor consumed by compare");
    assert!(app.editor.diff.is_some(), "editor must now hold a diff tab");

    // CompareWithSelected diffs an unsaved buffer as it stands vs disk.
    let u = tmp.path().join("u.txt");
    let v = tmp.path().join("v.txt");
    std::fs::write(&u, "x\n").unwrap();
    std::fs::write(&v, "y\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&u).unwrap();
    app.focus_pane(Pane::Editor);
    type_keys(&mut app, "z");
    app.dispatch_menu_action(
        MenuAction::CompareWithSelected {
            anchor: u,
            other: v,
        },
        tmp.path().to_path_buf(),
    );
    let diff = app.editor.diff.as_ref().expect("a diff view is open");
    assert_eq!(diff.left_lines, ["zx"], "unsaved buffer, not disk");
    assert_eq!(diff.right_lines, ["y"], "closed file reads disk");
}

/// Opening a modified file from Source Control parks on the first change hunk,
/// F7 / Shift+F7 step between hunks, and forward F7 wraps from a bottom-clamped
/// last hunk back to the first.
#[test]
fn source_control_diff_auto_scrolls_and_f7_cycles_hunks_with_wrap() {
    let tmp = make_committed_repo();
    let original: String = (0..80).map(|i| format!("line {i}\n")).collect();
    std::fs::write(tmp.path().join("seed.txt"), &original).unwrap();
    let _ = git_succeeds(tmp.path(), &["add", "seed.txt"]);
    let _ = git_succeeds(tmp.path(), &["commit", "-q", "-m", "big seed"]);

    // Two hunks: one well past row 0, one near the very bottom inside the
    // clamped viewport region.
    let mut edited: Vec<String> = original.lines().map(str::to_string).collect();
    edited[28] = "edited-28".to_string();
    edited[78] = "edited-78".to_string();
    std::fs::write(tmp.path().join("seed.txt"), edited.join("\n") + "\n").unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    wait_for_changes(&mut app, |a| {
        a.source_control
            .entries
            .iter()
            .any(|e| e.path == "seed.txt")
    });
    let idx = app
        .source_control
        .entries
        .iter()
        .position(|e| e.path == "seed.txt")
        .unwrap();
    app.open_source_control_entry(idx);

    let initial_scroll = app
        .editor
        .diff
        .as_ref()
        .expect("opening a Modified entry must build a diff")
        .scroll;
    assert!(
        (23..=28).contains(&initial_scroll),
        "diff must auto-scroll near the first change hunk; saw scroll={initial_scroll}"
    );

    // Small viewport forces render_diff to clamp scroll at the bottom hunk.
    let backend = ratatui::backend::TestBackend::new(120, 24);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let first_scroll = app.editor.diff.as_ref().unwrap().scroll;

    // F7 advances to the bottom hunk; render triggers clamp writeback.
    app.handle_editor_key(key(KeyCode::F(7), KeyModifiers::NONE));
    term.draw(|f| app.render(f)).unwrap();
    let bottom_scroll = app.editor.diff.as_ref().unwrap().scroll;
    assert!(
        bottom_scroll > first_scroll,
        "F7 must advance to the bottom hunk (first={first_scroll}, bottom={bottom_scroll})"
    );

    // Shift+F7 walks back to the prior hunk.
    app.handle_editor_key(key(KeyCode::F(7), KeyModifiers::SHIFT));
    term.draw(|f| app.render(f)).unwrap();
    let prev_scroll = app.editor.diff.as_ref().unwrap().scroll;
    assert!(
        prev_scroll < bottom_scroll,
        "Shift+F7 must walk back (bottom={bottom_scroll}, prev={prev_scroll})"
    );

    // Forward to the bottom hunk again, then forward once more MUST wrap.
    app.handle_editor_key(key(KeyCode::F(7), KeyModifiers::NONE));
    term.draw(|f| app.render(f)).unwrap();
    app.handle_editor_key(key(KeyCode::F(7), KeyModifiers::NONE));
    term.draw(|f| app.render(f)).unwrap();
    let wrapped_scroll = app.editor.diff.as_ref().unwrap().scroll;
    assert_eq!(
        wrapped_scroll, first_scroll,
        "forward from the last hunk must wrap to the first (saw {wrapped_scroll}, expected {first_scroll})"
    );
}

/// Inline conflict markers render with distinct tints, refuse outside a block
/// or on non-text tabs, and resolve via the code-action picker in one undo step.
#[test]
fn inline_conflict_rendering_picker_guards_and_undo() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "a.rs", CONFLICTED_BODY);

    // Tinted backgrounds distinguish ours, theirs, and plain rows.
    let backend = ratatui::backend::TestBackend::new(100, 30);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    term.draw(|frame| app.render(frame)).unwrap();
    let x = app.editor.last_inner.x + app.editor.last_gutter_width as u16 + 1;
    let y0 = app.editor.last_inner.y;
    let buf = term.backend().buffer();
    let bg_at = |dy: u16| buf[(x, y0 + dy)].style().bg;
    assert_ne!(bg_at(2), bg_at(0), "ours row tints vs plain row");
    assert_ne!(bg_at(4), bg_at(0), "theirs row tints vs plain row");
    assert_ne!(bg_at(2), bg_at(4), "ours and theirs tint differently");

    // Outside a conflict block: reports and leaves buffer untouched.
    app.editor.cursor_row = 0;
    app.run_command(crate::widgets::command_palette::Command::MergeAcceptCurrent);
    assert_eq!(app.status, "No merge conflict at the cursor");
    assert_eq!(app.editor.lines.len(), 7, "the buffer is untouched");

    // Inside the theirs section: picker resolves the whole block in one undo step.
    app.editor.cursor_row = 4;
    app.start_code_action();
    assert!(app.list_picker.is_some(), "the merge picker must open");
    app.confirm_list_picker(); // first row = Accept Current
    assert_eq!(app.editor.lines, ["fn main() {", "    ours();", "}"]);
    assert!(app.editor.dirty, "resolving a conflict dirties the buffer");
    assert!(app.editor.undo(), "resolution is one undo step");
    assert_eq!(app.editor.lines.len(), 7, "undo restores the marker block");

    // Non-text tab refuses without consulting a stale conflict cache.
    let png = tmp.path().join("p.png");
    image::RgbaImage::new(1, 1).save(&png).unwrap();
    app.editor.open(&png).unwrap();
    app.run_command(crate::widgets::command_palette::Command::MergeAcceptCurrent);
    assert_eq!(app.status, "Merge conflict actions need a text file");
}

/// F7 / Shift+F7 cycle conflicts with wrap in a plain editor tab, and clicking
/// an inline header accept button resolves that conflict block.
#[test]
fn inline_conflict_f7_cycling_and_header_action_click() {
    use crossterm::event::{MouseButton, MouseEventKind};
    let tmp = tempfile::tempdir().unwrap();
    conflicted_repo(tmp.path());
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor
        .open_pinned(&tmp.path().join("shared.txt"))
        .unwrap();
    app.focus_pane(Pane::Editor);
    let headers: Vec<usize> = app
        .editor
        .conflicts()
        .iter()
        .map(|b| b.ours_start)
        .collect();
    assert_eq!(headers.len(), 2, "precondition: two conflict blocks");
    app.editor.cursor_row = 0;
    let f7 = |app: &mut App, shift: bool| {
        let mods = if shift {
            KeyModifiers::SHIFT
        } else {
            KeyModifiers::NONE
        };
        app.handle_key(key(KeyCode::F(7), mods)).unwrap();
    };
    f7(&mut app, false);
    assert_eq!(app.editor.cursor_row, headers[0], "first F7 -> conflict 1");
    assert!(app.status.contains("Conflict 1 of 2"), "{:?}", app.status);
    f7(&mut app, false);
    assert_eq!(app.editor.cursor_row, headers[1], "second F7 -> conflict 2");
    f7(&mut app, false);
    assert_eq!(app.editor.cursor_row, headers[0], "F7 wraps to conflict 1");
    f7(&mut app, true);
    assert_eq!(app.editor.cursor_row, headers[1], "Shift+F7 wraps back");

    // Header row renders accept buttons; clicking Accept Incoming resolves block 1.
    app.editor.cursor_row = 0;
    app.editor.scroll = 0;
    let backend = ratatui::backend::TestBackend::new(160, 44);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let buf = term.backend().buffer();
    let text: String = (0..buf.area.height)
        .map(|y| {
            (0..buf.area.width)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        text.contains(" Accept Current ") && text.contains(" Accept Incoming "),
        "the header row must carry the accept buttons"
    );
    let span = app
        .editor
        .merge_action_spans
        .iter()
        .find(|(_, _, _, res)| *res == crate::merge::Resolution::Incoming)
        .cloned()
        .expect("an incoming action span must be recorded");
    let before = app.editor.conflicts().len();
    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        span.1.start,
        span.0,
    ));
    assert_eq!(
        app.editor.conflicts().len(),
        before - 1,
        "clicked block must resolve; status: {:?}",
        app.status
    );
    assert!(app.editor.lines.contains(&String::from("feature-one")));
    assert!(
        app.status.contains("Accepted incoming change"),
        "{:?}",
        app.status
    );
}

/// Taking either the incoming or current side's deletion in a modify/delete
/// conflict removes the file from disk, stages the deletion, and closes its tab.
#[test]
fn taking_either_sides_deletion_removes_the_file() {
    use crate::widgets::command_palette::Command;
    for (incoming_deleted, cmd, check_status_and_tab) in [
        (true, Command::MergeAcceptAllIncoming, true),
        (false, Command::MergeAcceptAllCurrent, false),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = open_modify_delete(tmp.path(), incoming_deleted);
        app.run_command(cmd);
        app.complete_merge();
        assert!(!tmp.path().join("gone.txt").exists(), "{}", app.status);
        assert_eq!(
            git_stdout_untrimmed(tmp.path(), &["ls-files", "gone.txt"]),
            ""
        );
        if check_status_and_tab {
            assert_eq!(
                git_stdout_untrimmed(tmp.path(), &["status", "--porcelain", "gone.txt"]),
                "D  gone.txt\n"
            );
            assert!(app.status.contains("removed gone.txt"), "{}", app.status);
            assert!(
                app.editor
                    .find_any_tab_with_path(&tmp.path().join("gone.txt"))
                    .is_none(),
                "the tab for the removed file closes"
            );
        }
    }
}

#[test]
fn merge_editor_accepts_toggles_and_manual_edits_update_the_counter() {
    let tmp = tempfile::tempdir().unwrap();
    conflicted_repo(tmp.path());
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let idx = wait_for_conflicted_entry(&mut app);
    app.open_source_control_entry(idx);
    assert!(app.editor.merge.is_some());

    // Accept Current on conflict 1 (cursor already there).
    app.run_command(crate::widgets::command_palette::Command::MergeAcceptCurrent);
    assert_eq!(app.editor.lines[1], "main-one");
    // F7 lands on conflict 2; Accept Combination (Incoming First).
    app.merge_jump(false);
    assert!(app.status.contains("Conflict 2 of 2"), "{:?}", app.status);
    app.run_command(crate::widgets::command_palette::Command::MergeAcceptBothReverse);
    assert_eq!(
        app.editor.lines.join("\n"),
        "alpha\nmain-one\nm1\nm2\nm3\nm4\nm5\nfeature-two\nmain-two\nomega",
        "incoming-first combination splices theirs then ours"
    );
    assert_eq!(app.editor.merge.as_ref().unwrap().resolved_count(), 2);

    // Checkbox toggling: unchecking the only accepted side reverts the
    // region to base and the conflict back to unresolved.
    use crate::merge_editor::{CheckSide, ConflictState};
    app.merge_toggle_side(0, CheckSide::Incoming); // Current -> Both
    assert_eq!(
        app.editor.merge.as_ref().unwrap().conflicts[0].state,
        ConflictState::Both
    );
    assert_eq!(app.editor.lines[1], "main-one");
    assert_eq!(app.editor.lines[2], "feature-one");
    app.merge_toggle_side(0, CheckSide::Current); // Both -> Incoming
    app.merge_toggle_side(0, CheckSide::Incoming); // Incoming -> Unresolved
    let mv = app.editor.merge.as_ref().unwrap();
    assert_eq!(mv.conflicts[0].state, ConflictState::Unresolved);
    assert_eq!(app.editor.lines[1], "base-one", "back to base text");
    assert_eq!(mv.resolved_count(), 1);

    // A manual edit inside the region marks it manually resolved.
    let row = app.editor.merge.as_ref().unwrap().conflicts[0].result_start;
    app.editor.cursor_row = row;
    app.editor.cursor_col = 0;
    app.handle_key(key(KeyCode::Char('x'), KeyModifiers::NONE))
        .unwrap();
    app.merge_view_sync();
    let mv = app.editor.merge.as_ref().unwrap();
    assert_eq!(mv.conflicts[0].state, ConflictState::Manual);
    assert_eq!(mv.resolved_count(), 2, "manual edits count as resolved");

    // Base pane toggle.
    assert!(!app.editor.merge.as_ref().unwrap().show_base);
    app.run_command(crate::widgets::command_palette::Command::MergeToggleBase);
    assert!(app.editor.merge.as_ref().unwrap().show_base);
    assert_eq!(app.status, "Base pane shown");
}

/// Marker-only merge editor synthesis, undo back to markers, 100-column pane
/// rendering, checkbox clicks, and labelled accept buttons (#1169).
#[test]
fn merge_editor_marker_synthesis_rendering_checkbox_and_accept_buttons() {
    use crate::merge_editor::ConflictState;
    use crate::widgets::command_palette::Command;
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};

    let tmp = tempfile::tempdir().unwrap();
    let plain = tmp.path().join("plain.txt");
    std::fs::write(
        &plain,
        "top\n<<<<<<< HEAD\nmine\n=======\nyours\n>>>>>>> other\nbottom\n",
    )
    .unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&plain).unwrap();
    app.focus_pane(Pane::Editor);
    app.run_command(Command::MergeOpenEditor);

    let mv = app.editor.merge.as_ref().expect("marker synthesis worked");
    assert!(mv.from_markers);
    assert_eq!(mv.conflicts.len(), 1);
    assert_eq!(mv.conflicts[0].ours, ["mine"]);
    assert_eq!(mv.conflicts[0].theirs, ["yours"]);
    assert!(
        !app.editor.lines.iter().any(|l| l.starts_with("<<<<<<<")),
        "the Result holds no markers"
    );

    let screen = |term: &ratatui::Terminal<ratatui::backend::TestBackend>| {
        let buf = term.backend().buffer();
        (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    };

    // Render at 100 columns: panes, counter, and checkboxes.
    let mut term100 = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    term100.draw(|f| app.render(f)).unwrap();
    let text = screen(&term100);
    for needle in [
        "MERGE",
        "0/1 conflict resolved",
        "CURRENT (yours)",
        "INCOMING (theirs)",
        "RESULT (editable)",
        "[ ]",
    ] {
        assert!(text.contains(needle), "{needle:?} missing:\n{text}");
    }
    assert_eq!(
        app.editor.merge.as_ref().unwrap().check_spans.len(),
        2,
        "one checkbox per source pane"
    );

    // #1169: labelled accept buttons sit above the conflict alongside `[ ]`.
    let mut term160 = ratatui::Terminal::new(ratatui::backend::TestBackend::new(160, 60)).unwrap();
    term160.draw(|f| app.render(f)).unwrap();
    let text = screen(&term160);
    for label in [" Accept Current ", " Accept Incoming ", " Accept Both "] {
        assert!(text.contains(label), "{label:?} must be painted:\n{text}");
    }
    assert!(text.contains("[ ]"), "checkboxes stay beside the buttons");

    // Clicking the Current checkbox accepts Current (re-draw at 100x30 first
    // so check_spans match the rendered coordinates).
    term100.draw(|f| app.render(f)).unwrap();
    let (y, xs, idx, _) = app.editor.merge.as_ref().unwrap().check_spans[0].clone();
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: xs.start,
        row: y,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(
        app.editor.merge.as_ref().unwrap().conflicts[idx].state,
        ConflictState::Current
    );
    assert_eq!(app.editor.lines[1], "mine");

    // Clicking the Accept Incoming button resolves to Incoming and ticks it.
    term160.draw(|f| app.render(f)).unwrap();
    let (y, xs, idx, _) = app
        .editor
        .merge
        .as_ref()
        .unwrap()
        .action_spans
        .iter()
        .find(|(_, _, _, s)| *s == ConflictState::Incoming)
        .cloned()
        .expect("the incoming pane records its Accept Incoming button");
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: xs.start,
        row: y,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(
        app.editor.merge.as_ref().unwrap().conflicts[idx].state,
        ConflictState::Incoming
    );
    assert_eq!(app.editor.lines[1], "yours", "the Result took incoming");
    term160.draw(|f| app.render(f)).unwrap();
    assert!(
        screen(&term160).contains("\u{2713} Accept Incoming"),
        "the button for the active state is ticked"
    );

    // Accept Both + two undos step back through accept and initial transform.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&plain).unwrap();
    app.focus_pane(Pane::Editor);
    app.run_command(Command::MergeOpenEditor);
    app.run_command(Command::MergeAcceptBoth);
    assert_eq!(app.editor.lines.join("\n"), "top\nmine\nyours\nbottom");
    app.editor.undo();
    app.editor.undo();
    assert!(
        app.editor.lines.iter().any(|l| l.starts_with("<<<<<<<")),
        "the marker buffer is one undo chain away"
    );
}

/// #891: a tab in a source pane takes its cell, so a Makefile recipe is
/// drawn indented under its target rather than flush with it.
#[test]
fn merge_editor_source_panes_draw_a_tab_as_a_cell() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("Makefile"),
        "all:\n<<<<<<< HEAD\n\tmine\n=======\n\tyours\n>>>>>>> other\n",
    )
    .unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor
        .open_pinned(&tmp.path().join("Makefile"))
        .unwrap();
    app.focus_pane(Pane::Editor);
    app.run_command(crate::widgets::command_palette::Command::MergeOpenEditor);
    let backend = ratatui::backend::TestBackend::new(100, 30);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let buf = term.backend().buffer().clone();
    let a = buf.area;
    let x_of = |word: &str| {
        (a.y..a.bottom())
            .find_map(|y| {
                (a.x..a.right()).find(|&x| {
                    word.chars().enumerate().all(|(i, c)| {
                        let x = x + i as u16;
                        x < a.right() && buf[(x, y)].symbol() == c.to_string()
                    })
                })
            })
            .unwrap_or_else(|| panic!("{word} is drawn"))
    };
    assert_eq!(
        x_of("mine"),
        x_of("all:") + 4,
        "the recipe sits one Tab Size (4) in"
    );
}

/// #471: open HeadVsWorking and GitCommand::Staged diff views refresh in place
/// on their respective triggers (disk vs git-status/HEAD-moved) while preserving
/// viewport scroll and source metadata.
#[test]
fn open_git_diff_views_follow_working_tree_head_and_index() {
    use crate::widgets::diff::{DiffSource, GitDiffKind};

    let (tmp, f) = repo_with_seed("one\ntwo\n");
    let root = tmp.path().to_path_buf();
    let mut app = App::new(root.clone()).unwrap();
    std::fs::write(&f, "one\ntwo\nthree\n").unwrap();
    app.editor
        .open_head_diff_with_text(
            std::path::PathBuf::from("seed.txt (HEAD)"),
            "one\ntwo\n",
            &f,
            true,
        )
        .unwrap();
    app.tag_open_diff(DiffSource::HeadVsWorking {
        root: root.clone(),
        rel: String::from("seed.txt"),
    });
    assert_eq!(app.editor.diff.as_ref().unwrap().right_lines.len(), 3);
    assert!(!app.refresh_open_diff_views(false, &[], &no_paths()));

    // Working file grows: fs trigger rebuilds while keeping scroll and metadata.
    rewrite_later(&f, "one\ntwo\nthree\nfour\nfive\n");
    app.editor.diff.as_mut().unwrap().scroll = 1;
    assert!(app.refresh_open_diff_views(false, &[], &no_paths()));
    let d = app.editor.diff.as_ref().unwrap();
    assert_eq!(d.right_lines, ["one", "two", "three", "four", "five"]);
    assert_eq!(d.left_lines, ["one", "two"], "HEAD side untouched");
    assert_eq!(d.scroll, 1, "viewport kept");
    assert!(d.left_is_git_head);
    assert!(matches!(d.source, DiffSource::HeadVsWorking { .. }));
    assert!(!app.refresh_open_diff_views(false, &[], &no_paths()));

    // Commit moves HEAD: only a git-status drain reporting THIS root re-reads HEAD.
    git_ok(&root, &["add", "."]);
    git_ok(&root, &["commit", "-m", "grow", "--quiet"]);
    assert!(!app.refresh_open_diff_views(false, &[], &no_paths()));
    assert!(!app.refresh_open_diff_views(true, &[], &no_paths()));
    assert!(app.refresh_open_diff_views(true, std::slice::from_ref(&root), &no_paths()));
    let d = app.editor.diff.as_ref().unwrap();
    assert_eq!(d.left_lines, d.right_lines, "both sides agree after commit");

    // Staged git-command diff refreshes on git-status triggers only.
    app.editor.close_all();
    let raw = crate::git::diff_staged(&root).unwrap();
    app.editor
        .open_git_diff_side_by_side(std::path::Path::new("git diff --staged"), &raw)
        .unwrap();
    app.tag_open_diff(DiffSource::GitCommand {
        root: root.clone(),
        kind: GitDiffKind::Staged,
    });
    assert!(
        app.editor
            .diff
            .as_ref()
            .unwrap()
            .right_lines
            .contains(&String::from("(no changes)"))
    );
    std::fs::write(&f, "one\ntwo\nthree\nfour\nfive\nbeta\n").unwrap();
    git_ok(&root, &["add", "seed.txt"]);
    assert!(!app.refresh_open_diff_views(false, &[], &no_paths()));
    assert!(app.refresh_open_diff_views(true, &[], &no_paths()));
    assert!(
        app.editor
            .diff
            .as_ref()
            .unwrap()
            .right_lines
            .iter()
            .any(|l| l == "beta")
    );
    assert!(!app.refresh_open_diff_views(true, &[], &no_paths()));
}

/// #471: FixedLeft snapshots, two-file diffs, and diffs in inactive splits all
/// refresh from disk while leaving the active diff's find/anchor untouched and
/// recomputing a background diff's find band in place.
#[test]
fn snapshot_two_file_and_background_split_diffs_refresh_and_preserve_find() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.txt");
    let b = tmp.path().join("b.txt");
    let c = tmp.path().join("c.txt");
    let d = tmp.path().join("d.txt");
    let plain = tmp.path().join("plain.txt");
    std::fs::write(&a, "x\n").unwrap();
    std::fs::write(&b, "x\nneedle\n").unwrap();
    std::fs::write(&c, "p\n").unwrap();
    std::fs::write(&d, "p\nneedle\n").unwrap();
    std::fs::write(&plain, "hi\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    // FixedLeft snapshot: left never changes and cannot stage.
    app.editor
        .open_head_diff_with_text(
            std::path::PathBuf::from("b.txt (local snapshot)"),
            "x\n",
            &b,
            false,
        )
        .unwrap();
    app.tag_open_diff(crate::widgets::diff::DiffSource::FixedLeft {
        left_text: String::from("x\n"),
    });
    rewrite_later(&b, "x\nneedle\nz\n");
    assert!(app.refresh_open_diff_views(false, &[], &no_paths()));
    let dd = app.editor.diff.as_ref().unwrap();
    assert_eq!(dd.right_lines, ["x", "needle", "z"]);
    assert_eq!(dd.left_lines, ["x"]);
    assert!(!dd.left_is_git_head);

    // Two real files: left side moving rebuilds and keeps left_is_real_file.
    app.editor.close_all();
    app.editor.open_diff(&a, &b).unwrap();
    let targets = app.polled_open_file_paths();
    assert!(targets.contains(&a) && targets.contains(&b));
    rewrite_later(&a, "x\nw\n");
    assert!(app.refresh_open_diff_views(false, &[], &no_paths()));
    let dd = app.editor.diff.as_ref().unwrap();
    assert_eq!(dd.left_lines, ["x", "w"]);
    assert!(dd.left_is_real_file);
    assert!(!app.refresh_open_diff_views(false, &[], &no_paths()));

    // Give the a/b diff an active find match, then park it in an inactive split.
    app.open_editor_find();
    app.diff_find_set_query(String::from("needle"));
    assert!(app.editor.diff.as_ref().unwrap().find.active.is_some());
    app.split_editor();
    app.editor.open_diff(&c, &d).unwrap();
    app.open_editor_find();
    app.diff_find_set_query(String::from("needle"));
    app.editor.diff.as_mut().unwrap().nav_anchor = Some(0);
    let active_before = app.editor.diff.as_ref().unwrap().clone();
    assert!(active_before.find.active.is_some());

    // Rebuilding the background split's diff leaves the active diff's anchor,
    // scroll, and active match alone, while refreshing the background diff's
    // lines and find band in place.
    rewrite_later(&b, "x\nstill a needle\nmore\nfourth\n");
    assert!(app.refresh_open_diff_views(false, &[], &no_paths()));
    let active_after = app.editor.diff.as_ref().unwrap();
    assert_eq!(active_after.nav_anchor, Some(0));
    assert_eq!(active_after.scroll, active_before.scroll);
    assert_eq!(active_after.find.active, active_before.find.active);

    // Also verify when the focused split holds a plain file instead of a diff.
    app.editor.open_pinned(&plain).unwrap();
    assert!(app.editor.diff.is_none());
    rewrite_later(&b, "x\nstill a needle\nmore\nfourth\nfifth\n");
    assert!(app.refresh_open_diff_views(false, &[], &no_paths()));
    let mut seen = 0;
    for group in app.editor_layout.inactive_groups_mut() {
        for ed in &group.editors {
            if let Some(bg) = ed.diff.as_ref().filter(|bg| bg.right_path == b) {
                seen += 1;
                assert_eq!(bg.right_lines.len(), 5, "inactive split diff refreshed");
                assert_eq!(bg.find.needle.as_deref(), Some("needle"));
                assert!(bg.find.active.is_some(), "find band recomputed in place");
            }
        }
    }
    assert!(seen >= 1, "background split still holds the diff");
}

#[test]
fn a_head_diff_tagged_with_the_repo_toplevel_refreshes_from_a_subdirectory_workspace() {
    // The Source Control opener tags a view with `scm_root()`, the git
    // TOPLEVEL. From a subdirectory workspace that is not the workspace
    // root the drain keys its HEAD-oid bookkeeping on, so `heads_moved`
    // has to record the toplevel (and compare canonically), or a commit
    // never re-reads the HEAD side. This drives the real drain.
    let (tmp, f) = repo_with_seed("one\n");
    let root = tmp.path().to_path_buf();
    let sub = root.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let mut app = App::new(sub.clone()).unwrap();
    crate::test_budget::await_spawned(
        crate::test_budget::tests::RESTORED_SHELL_BASE,
        "the git worker's first status",
        || {
            app.try_install_pending_init();
            app.git.status().in_repo
        },
    );
    let scm = app.scm_root();
    assert_ne!(
        scm, sub,
        "precondition: the toplevel is not the workspace root"
    );

    std::fs::write(&f, "one\ntwo\n").unwrap();
    app.editor
        .open_head_diff_with_text(
            std::path::PathBuf::from("seed.txt (HEAD)"),
            "one\n",
            &f,
            true,
        )
        .unwrap();
    app.tag_open_diff(crate::widgets::diff::DiffSource::HeadVsWorking {
        root: scm,
        rel: String::from("seed.txt"),
    });
    git_ok(&root, &["add", "."]);
    git_ok(&root, &["commit", "-m", "two", "--quiet"]);
    app.active_git_bypass_debounce();
    app.refresh_git_status_debounced();
    crate::test_budget::await_spawned(
        crate::test_budget::tests::RESTORED_SHELL_BASE,
        "the HEAD side to follow the commit through the status drain",
        || {
            app.try_install_pending_init();
            app.editor
                .diff
                .as_ref()
                .is_some_and(|d| d.left_lines == d.right_lines && d.right_lines.len() == 2)
        },
    );
}

#[test]
fn enter_opens_the_files_diff_and_esc_leaves_review() {
    // The cache-dir override is process-global; serialize with the
    // other tests that redirect it.
    let _guard = relay_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let home = tempfile::tempdir().unwrap();
    with_relay_home(home.path(), || {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.open_pr_review(crate::widgets::pr_review::tests::sample(), "o/r#579".into());
        let patch = "diff --git a/src/sarif/view.rs b/src/sarif/view.rs\nnew file mode 100644\n--- /dev/null\n+++ b/src/sarif/view.rs\n@@ -0,0 +1,2 @@\n+fn a() {}\n+fn b() {}\n";
        app.editor.pr_review.as_mut().unwrap().diff =
            Some(crate::pr_review::split_diff_by_file(patch));
        let pr_tab = app.editor.active_index();
        app.handle_pr_review_key(key(KeyCode::Enter, KeyModifiers::NONE));
        assert!(
            app.editor.diff.is_some(),
            "a diff tab opened: {}",
            app.status
        );
        assert_ne!(app.editor.active_index(), pr_tab, "in its own tab");
        app.editor.select(pr_tab);
        app.handle_pr_review_key(key(KeyCode::Esc, KeyModifiers::NONE));
        assert!(
            (0..app.editor.tab_count()).all(|i| {
                app.editor.select(i);
                app.editor.pr_review.is_none()
            }),
            "Esc leaves review: the PR tab is closed"
        );
    });
}

/// Source Control diff fallbacks: #858 reports git's single `fatal:` line when
/// `HEAD~1` is missing, and a modified binary file still opens without a diff.
#[test]
fn source_control_diff_error_and_binary_fallbacks() {
    // #858: View Changes vs previous on a one-commit repo names git's fatal line.
    let tmp = make_committed_repo();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.view_previous_commit_diff_source_control();
    assert!(app.source_control.commit_feedback_is_error);
    assert_eq!(
        app.status,
        "View Changes vs previous failed: fatal: ambiguous argument 'HEAD~1': unknown revision or path not in the working tree."
    );
    assert_one_line_858(&app);

    // A modified binary file still opens without a diff.
    let (tmp, _) = encoded_repo("blob.bin", b"\x00\xff\x01bin\n", b"\x00\xfemore\n");
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    wait_for_changes(&mut app, |a| {
        a.source_control
            .entries
            .iter()
            .any(|e| e.path == "blob.bin")
    });
    let idx = app
        .source_control
        .entries
        .iter()
        .position(|e| e.path == "blob.bin")
        .unwrap();
    app.open_source_control_entry(idx);
    assert!(app.editor.diff.is_none());
}

/// The disk-conflict prompt starts empty with a discard warning, ignores empty
/// Enter, and keeps unsaved edits if the user keeps typing + Enter or presses Esc.
#[test]
fn disk_conflict_prompt_keeps_unsaved_edits_on_empty_enter_typing_or_escape() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _) = app_with_a_disk_conflict(tmp.path());
    let prompt = app.input_prompt.as_ref().unwrap();
    assert_eq!(prompt.value, "", "nothing pre-filled for a stray Enter");
    assert!(prompt.title.starts_with("tax.py "), "{}", prompt.title);
    let said = format!(
        "{} {}",
        prompt.placeholder,
        prompt.hint.clone().unwrap_or_default()
    );
    assert!(said.contains("discard"), "{said}");

    // Empty Enter does nothing.
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(app.input_prompt.is_some());
    assert!(app.editor.dirty);

    // Typing on into the prompt + Enter keeps unsaved edits.
    type_keys(&mut app, "    print(tax(100))");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(app.input_prompt.is_none(), "prompt is dismissed");
    assert!(app.editor.lines.join("\n").contains("def tax(amount):"));
    assert!(app.editor.dirty);
    assert!(
        app.status.contains("Kept your unsaved edits"),
        "{}",
        app.status
    );

    // Escape also keeps unsaved edits.
    let tmp2 = tempfile::tempdir().unwrap();
    let (mut app, _) = app_with_a_disk_conflict(tmp2.path());
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(app.input_prompt.is_none());
    assert!(app.editor.lines.join("\n").contains("def tax(amount):"));
}

/// #1588: a merge editor in an inactive editor group is not backed up to hot exit.
#[test]
fn a_merge_editor_in_another_group_is_not_backed_up_either() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, file) = app_with_merge_editor_open(tmp.path());
    let other = tmp.path().join("other.txt");
    std::fs::write(&other, "x\n").unwrap();
    app.run_command(crate::widgets::command_palette::Command::SplitEditor);
    app.editor.open_pinned(&other).unwrap();
    assert!(
        app.editor_layout
            .inactive_groups()
            .any(|g| g.editors.iter().any(|e| e.merge.is_some())),
        "setup: the merge editor is in the other group"
    );
    assert!(
        !app.capture_hot_exit()
            .buffers
            .iter()
            .any(|b| b.tab.path.as_deref() == Some(file.as_path()))
    );
}

/// #993: typing `compare` in the changed-on-disk conflict prompt keeps the
/// unsaved buffer intact and opens a diff of the fresh disk contents against
/// the live dirty buffer; `File: Compare Active File with Saved` and
/// `File: Compare Active File with Clipboard` also open non-destructive diff
/// tabs, and the save refusal points to Compare with the platform save chord.
#[test]
fn compare_active_file_with_saved_clipboard_and_disk_conflict_prompt() {
    use crate::widgets::command_palette::Command;
    let tmp = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        let pipe = tmp.path().join("pipe");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&pipe)
                .status()
                .unwrap()
                .success()
        );
        assert!(crate::widgets::editor::read_regular_text_bytes(&pipe).is_err());
        std::fs::remove_file(pipe).unwrap();
    }
    let (mut app, file) = app_with_a_disk_conflict(tmp.path());

    // 1. Typing `compare` in the disk-conflict prompt keeps the dirty buffer
    //    intact and opens a diff tab showing fresh disk text on the left and
    //    the unsaved buffer on the right.
    type_keys(&mut app, "compare");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(app.input_prompt.is_none(), "conflict prompt dismissed");
    assert_eq!(app.editor.tab_count(), 2, "original dirty tab stays open");
    let diff = app
        .editor
        .diff
        .as_ref()
        .expect("compare opens a side-by-side diff view");
    assert!(
        diff.left_lines
            .iter()
            .any(|l| l.contains("RATE = 0.2  # from the other branch")),
        "left side must read fresh disk contents: {:?}",
        diff.left_lines
    );
    assert!(
        diff.right_lines
            .iter()
            .any(|l| l.contains("def tax(amount):")),
        "right side must show the unsaved buffer: {:?}",
        diff.right_lines
    );
    assert!(diff.right_is_unsaved);

    // Switch back to the dirty tab — unsaved edits are untouched, and Cmd+S
    // refuses with the platform save chord + Compare hint (not a blind close).
    app.editor.select(0);
    assert!(app.editor.dirty);
    assert!(app.editor.lines.join("\n").contains("def tax(amount):"));
    app.save();
    let expected_save = if cfg!(target_os = "macos") {
        "Cmd+S again"
    } else {
        "Ctrl+S again"
    };
    let expected_compare = if cfg!(target_os = "macos") {
        "Cmd+K Cmd+D"
    } else {
        "Ctrl+K Ctrl+D"
    };
    assert!(
        app.status.contains("changed on disk")
            && app.status.contains(expected_save)
            && app.status.contains(expected_compare),
        "unexpected save refusal status: {}",
        app.status
    );

    // 2. Running File: Compare Active File with Saved reuses the existing
    //    diff tab instead of piling up duplicates and reflects newer disk edits.
    std::fs::write(&file, "qty: int = 0\n").unwrap();
    app.run_command(Command::CompareActiveFileWithSaved);
    assert_eq!(
        app.editor.tab_count(),
        2,
        "re-running Compare with Saved reuses its diff tab"
    );
    let diff = app.editor.diff.as_ref().expect("diff tab active");
    assert_eq!(diff.left_lines, vec!["qty: int = 0".to_string()]);
    assert!(
        diff.right_lines
            .iter()
            .any(|l| l.contains("def tax(amount):")),
        "{:?}",
        diff.right_lines
    );

    // 3. File: Compare Active File with Clipboard opens a Clipboard <-> file diff.
    app.editor.select(0);
    app.clipboard_reader = || Some(String::from("clipboard snippet\n"));
    app.run_command(Command::CompareActiveFileWithClipboard);
    assert_eq!(app.editor.tab_count(), 3);
    let clip_diff = app.editor.diff.as_ref().expect("clipboard diff open");
    assert_eq!(clip_diff.left_path, std::path::PathBuf::from("Clipboard"));
    assert_eq!(clip_diff.left_lines, vec!["clipboard snippet".to_string()]);
    assert!(
        clip_diff
            .right_lines
            .iter()
            .any(|l| l.contains("def tax(amount):")),
        "{:?}",
        clip_diff.right_lines
    );
}

/// #993: a clean CRLF buffer is compared in the line endings a save would
/// write, so Compare with Saved on an untouched CRLF file shows no change
/// and no "bytes differ" warning, the same as a dirty buffer would.
#[test]
fn compare_with_saved_matches_an_untouched_crlf_file() {
    use crate::widgets::command_palette::Command;
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("win.txt");
    std::fs::write(&file, "alpha\r\nbeta\r\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&file).unwrap();
    app.focus_pane(Pane::Editor);
    assert!(!app.editor.dirty);

    app.run_command(Command::CompareActiveFileWithSaved);
    let diff = app.editor.diff.as_ref().expect("compare opens a diff");
    assert!(!diff.right_is_unsaved);
    assert_eq!(diff.first_change_row(), None, "{:?}", diff.rows);
    assert!(
        !diff.bytes_differ_but_lines_equal,
        "an untouched CRLF buffer matches its file byte for byte"
    );
}

/// #993: `compare` in the changed-on-disk prompt for a CSV edited in the
/// grid refuses instead of diffing the disk against itself, which read as
/// "no changes" while the cell edits were still pending; the edits stay.
#[test]
fn conflict_prompt_compare_refuses_a_sheet_with_pending_cell_edits() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("d.csv");
    std::fs::write(&file, "name,qty\nwidget,3\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&file).unwrap();
    app.focus_pane(Pane::Editor);
    assert!(app.editor.sheet.is_some(), "the CSV opens in the grid");
    app.handle_sheet_key(key(KeyCode::Right, KeyModifiers::NONE));
    type_into_sheet(&mut app, "99");
    app.handle_sheet_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.editor.dirty, "the cell edit is pending");
    std::fs::write(&file, "name,qty\nwidget,7\ngadget,5\n").unwrap();
    app.reload_open_file_after_external_change();
    assert!(
        matches!(
            app.input_prompt.as_ref().map(|p| &p.purpose),
            Some(crate::widgets::input_prompt::InputPurpose::ReloadConflict { .. })
        ),
        "the conflict prompt opens"
    );

    type_keys(&mut app, "compare");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(app.input_prompt.is_none(), "the prompt is answered");
    assert_eq!(app.editor.tab_count(), 1, "no diff tab opens");
    assert!(app.editor.diff.is_none());
    assert!(
        app.status.contains("only text buffers can be compared"),
        "{}",
        app.status
    );
    assert!(app.editor.dirty, "the cell edit is kept");
    let sheet = app.editor.sheet.as_ref().expect("still the grid");
    assert_eq!(sheet.sheets[0].cell(0, 1), "99");
}

/// #993: a format-on-save that lands while Compare with Saved is in front
/// writes the edited buffer, not the diff of the same file, which carries
/// its path but has nothing to save.
#[test]
fn a_pending_format_save_writes_the_buffer_behind_a_compare_with_saved_diff() {
    use crate::widgets::command_palette::Command;
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("m.py");
    std::fs::write(&file, "x=1\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&file).unwrap();
    app.focus_pane(Pane::Editor);
    app.editor.insert_char('y');
    assert!(app.editor.dirty);
    // The save is waiting on its formatter...
    app.save_after_format = Some(file.clone());
    // ...when the user opens Compare with Saved for the same file.
    app.run_command(Command::CompareActiveFileWithSaved);
    assert!(app.editor.diff.is_some(), "the diff is in front");
    assert_eq!(app.editor.path.as_deref(), Some(file.as_path()));

    app.complete_pending_save();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "yx=1\n");
    let buffer = app
        .editor
        .editors
        .iter()
        .find(|e| e.diff.is_none() && e.path.as_deref() == Some(file.as_path()))
        .expect("the buffer tab is still open");
    assert!(!buffer.dirty, "the buffer was saved");
}

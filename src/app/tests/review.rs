//! Code review: pull request review, review comments and sticky notes.

use super::*;

/// The agent review diff must not leave another file's "Restore Snapshot"
/// armed (#345): it opens a snapshot diff like the TIMELINE does, so it
/// owes the same disarm, or restore silently overwrites a file the user is
/// not looking at.
#[test]
fn the_review_diff_disarms_another_files_restore() {
    let tmp = tempfile::tempdir().unwrap();
    let hist = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.txt");
    let b = tmp.path().join("b.txt");
    std::fs::write(&a, "a-disk\n").unwrap();
    std::fs::write(&b, "b-disk\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.history_root = hist.path().to_path_buf();

    // a.txt's timeline snapshot is on screen: restore is armed for a.txt.
    crate::history::record_in(&app.history_root, &a, b"a-old\n", 1000).unwrap();
    app.editor.open(&a).unwrap();
    app.open_timeline_diff(a.clone(), "local:1000".into());
    assert!(app.history_restore.is_some(), "staging: a's snapshot armed");

    // b.txt is in an agent lane and has never been reviewed, so the diff
    // REFUSES - and a refusal leaves a's diff on screen, which is exactly
    // when a stale restore is most dangerous.
    let working = vec![String::from("claude")];
    app.agent_ledger.record_write(&b, 7, &working);
    app.diff_agent_lane_row("claude", &b);
    assert!(
        app.history_restore.is_none(),
        "the review diff left the previous file's restore armed"
    );
    app.restore_history_snapshot();
    assert_eq!(
        std::fs::read_to_string(&a).unwrap(),
        "a-disk\n",
        "restore wrote a stale snapshot over an unrelated file"
    );
}

/// #1585: an Esc that leaves a comment box's reply field or vim's Insert
/// mode did something, so it is not half of Esc Esc.
#[test]
fn an_esc_leaving_a_comment_box_or_insert_mode_is_not_half_of_esc_esc() {
    let (_tmp, mut app) = zen_app();
    app.toggle_zen_mode();
    app.editor.comment_focus = Some(crate::widgets::editor::CommentFocus {
        id: 1,
        reply: String::new(),
        cursor: 0,
    });
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(
        app.editor.comment_focus.is_none(),
        "the first Esc left the box"
    );
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(app.zen_mode(), "the Esc that left the box did not count");

    app.zen_esc_at = None;
    app.vim.enabled = true;
    app.vim.enter_insert_mode();
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.vim.mode(), crate::vim::VimMode::Normal);
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(
        app.zen_mode(),
        "the Esc that left Insert mode did not count"
    );
}

/// `Cmd+K N` annotates a terminal selection with an amber underlined span,
/// clicking it pops and paints the note even over the welcome screen, pointer
/// drift keeps it until leaving the span, and `Cmd+K Shift+N` removes it.
#[test]
fn cmd_k_n_annotates_the_selection_and_a_click_shows_the_note() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.terminals[0] = crate::widgets::terminal::PtyTerminal::new_running(
        "/bin/sh",
        &[
            String::from("-c"),
            String::from("m=mark; echo ${m}-this-output; sleep 30"),
        ],
        tmp.path(),
    )
    .unwrap();
    app.focus_pane(Pane::Terminal);
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "the pane output \"mark-this-output\"",
        || {
            app.terminals[0]
                .grid_lines()
                .0
                .iter()
                .any(|l| l.starts_with("mark-this-output"))
        },
    );
    let backend = ratatui::backend::TestBackend::new(120, 40);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let inner = app.terminals[0].last_inner;
    let (lines, top) = app.terminals[0].grid_lines();
    let vrow = (top
        + lines
            .iter()
            .position(|l| l.starts_with("mark-this-output"))
            .unwrap() as i32) as u16;

    // Select the word and annotate it through the prompt.
    app.terminals[0].start_selection_at(inner.x, inner.y + vrow);
    app.terminals[0].extend_selection_to(inner.x + 15, inner.y + vrow);
    assert!(app.handle_cmd_k_chord(key(KeyCode::Char('n'), KeyModifiers::NONE)));
    assert!(
        app.prompt.is_some(),
        "Cmd+K N must open the annotation prompt"
    );
    app.prompt.as_mut().unwrap().buffer = String::from("broke here");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(app.prompt.is_none());
    let (_, text) = app.terminals[0]
        .annotation_at(inner.x + 3, inner.y + vrow)
        .expect("the annotation must exist over the selected span");
    assert_eq!(text, "broke here");

    // The span renders amber + underlined.
    term.draw(|f| app.render(f)).unwrap();
    let style = term.backend().buffer()[(inner.x + 3, inner.y + vrow)].style();
    assert_eq!(
        style.fg,
        Some(ratatui::style::Color::Rgb(0xe5, 0xc0, 0x7b)),
        "annotated cells are tinted amber"
    );
    assert!(
        style
            .add_modifier
            .contains(ratatui::style::Modifier::UNDERLINED),
        "annotated cells are underlined"
    );

    // A plain click on the span pops and paints the note even over welcome.
    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        inner.x + 3,
        inner.y + vrow,
    ));
    app.handle_mouse(mouse(
        MouseEventKind::Up(MouseButton::Left),
        inner.x + 3,
        inner.y + vrow,
    ));
    let popup = app
        .hover
        .popup
        .as_ref()
        .expect("clicking the span shows the note");
    assert!(popup.lines.iter().any(|l| l.contains("broke here")));
    term.draw(|f| app.render(f)).unwrap();
    let buf = term.backend().buffer();
    let painted = (0..buf.area.height).any(|y| {
        (0..buf.area.width)
            .map(|x| buf[(x, y)].symbol())
            .collect::<String>()
            .contains("broke here")
    });
    assert!(
        painted,
        "the note popup must be painted on screen even with the welcome screen up"
    );

    // Pointer drift inside the span keeps the popup; leaving dismisses it.
    app.handle_mouse(mouse(MouseEventKind::Moved, inner.x + 4, inner.y + vrow));
    assert!(app.hover.popup.is_some());
    app.handle_mouse(mouse(MouseEventKind::Moved, inner.x + 60, inner.y + vrow));
    assert!(app.hover.popup.is_none());

    // Cmd+K Shift+N over the span deletes it.
    app.terminals[0].start_selection_at(inner.x + 2, inner.y + vrow);
    app.terminals[0].extend_selection_to(inner.x + 5, inner.y + vrow);
    assert!(app.handle_cmd_k_chord(key(KeyCode::Char('N'), KeyModifiers::SHIFT)));
    assert!(
        app.terminals[0]
            .annotation_at(inner.x + 3, inner.y + vrow)
            .is_none(),
        "Cmd+K Shift+N deletes the annotation under the selection"
    );
}

/// Pure navigator note helpers: `next_note_by_row` walks rows in file order,
/// wraps, and steps through co-anchored notes on the same row;
/// `turn_note_summary` names a file only when all notes share one file.
#[test]
fn navigator_note_order_and_turn_summary_helpers() {
    use std::collections::BTreeSet;
    let notes = [
        (1u64, 10usize, String::from("late")),
        (2u64, 2usize, String::from("early")),
        (3u64, 6usize, String::from("mid")),
    ];
    for (here, expected_row) in [
        ((0, usize::MAX), 2),
        ((2, usize::MAX), 6),
        ((6, usize::MAX), 10),
        ((10, usize::MAX), 2),
        ((99, usize::MAX), 2),
    ] {
        assert_eq!(notes[super::next_note_by_row(&notes, here)].1, expected_row);
    }

    let co_anchored = [
        (1u64, 5usize, String::from("original")),
        (2u64, 5usize, String::from("answer")),
    ];
    assert_eq!(super::next_note_by_row(&co_anchored, (5, 0)), 1);
    assert_eq!(super::next_note_by_row(&co_anchored, (5, 1)), 0);
    assert_eq!(super::next_note_by_row(&co_anchored, (5, usize::MAX)), 0);

    let one: BTreeSet<String> = [String::from("a.rs")].into();
    assert_eq!(super::turn_note_summary(1, &one), "1 comment in a.rs");
    assert_eq!(super::turn_note_summary(3, &one), "3 comments in a.rs");
    let two: BTreeSet<String> = [String::from("a.rs"), String::from("b.rs")].into();
    assert_eq!(
        super::turn_note_summary(3, &two),
        "3 comments across 2 files"
    );
    assert_eq!(super::turn_note_summary(2, &BTreeSet::new()), "2 comments");
}

/// End-to-end navigator turns against `FAKE_CLAUDE` over a collab relay:
/// TurnDone surfaces comment counts and F4 with prose commentary landing as
/// an anchored comment box, and pressing Enter in a focused comment box sends
/// the formatted reply turn (with note context and EDIT-fence guidance) to
/// claude stdin and releases focus.
#[test]
fn navigator_turn_done_status_and_comment_reply_turn() {
    use std::time::{Duration, Instant};
    if !crate::lsp::manager::is_on_path("python3") {
        eprintln!("SKIPPED: python3 not on PATH");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("demo.txt");
    std::fs::write(&file, "a\nb\nc").unwrap();
    let socket = tmp.path().join("collab.sock");
    {
        let s = socket.clone();
        std::thread::spawn(move || {
            let _ = crate::collab::relay_serve(&s);
        });
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while !crate::session::is_alive(&socket) {
        assert!(Instant::now() < deadline, "relay never came up");
        std::thread::sleep(Duration::from_millis(10));
    }
    let script = tmp.path().join("fake_claude.py");
    std::fs::write(&script, crate::pair::FAKE_CLAUDE).unwrap();
    let log1 = tmp.path().join("stdin1.log");

    // Part 1: full seating + Cmd+K y review turn -> TurnDone status & prose box.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.open_file_at_launch(&file);
    app.pair.record_path = tmp.path().join("x.pair.json");
    app.pair.socket = socket.clone();
    app.pair.host_lock_path = tmp.path().join("x.pair-host.lock");
    let (script2, log1_clone, socket2) = (script.clone(), log1.clone(), socket.clone());
    app.pair.spawn_override = Some(Box::new(move |cfg| {
        let mut cmd = std::process::Command::new("python3");
        cmd.arg(&script2).arg(&log1_clone).arg("notes");
        crate::pair_host::PairHost::spawn_cmd(&socket2, &cfg.name, cfg.task.as_deref(), cmd)
    }));
    crate::session::write_pair_record(
        &app.pair.record_path,
        &crate::session::PairRecord {
            model: None,
            name: "nav".into(),
            enabled: true,
            task: None,
            provider: None,
            base_url: None,
            context: None,
            tuning: Default::default(),
        },
    )
    .unwrap();
    app.pair.last_check = None;
    assert!(app.maybe_seat_navigator());
    let deadline = Instant::now() + Duration::from_secs(5);
    while app.collab.session.is_none() {
        assert!(Instant::now() < deadline, "owner seat never connected");
        app.poll_collab();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(app.handle_cmd_k_chord(key(KeyCode::Char('y'), KeyModifiers::NONE)));

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        app.poll_collab();
        app.poll_pair();
        if app.status.contains("finished") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "turn never finished; status: {}",
            app.status
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        app.status.contains("2 comments") && app.status.contains("F4"),
        "TurnDone status must surface the comments, got: {}",
        app.status
    );
    let host = app.pair.host.as_ref().expect("still seated");
    // notes_snapshot serves its previous frame while the pilot holds the
    // lock. As the UI does, read again until the new commentary is visible.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let snap = host.notes_snapshot("demo.txt");
        if snap.iter().any(|(_, _, body)| body.contains("Reviewing.")) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "commentary must land as a comment box; snapshot: {snap:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    // Part 2: Enter in a focused comment box sends the reply turn to claude stdin.
    drop(app.pair.host.take());
    let log2 = tmp.path().join("stdin2.log");
    let mut cmd = std::process::Command::new("python3");
    cmd.arg(&script).arg(&log2).arg("notes");
    app.pair.host =
        Some(crate::pair_host::PairHost::spawn_cmd(&socket, "nav2", None, cmd).unwrap());
    app.pair
        .navigator_notes
        .insert("demo.txt".into(), vec![(1, 1, "seed note".into())]);
    app.editor.comment_focus = Some(crate::widgets::editor::CommentFocus {
        id: 1,
        reply: String::from("is this hot?"),
        cursor: 12,
    });
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(
        app.editor.comment_focus.is_none(),
        "a sent reply releases the focus; status: {}",
        app.status
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let sent = std::fs::read_to_string(&log2).unwrap_or_default();
        if sent.contains("replied to your note on demo.txt at line 1")
            && sent.contains("seed note")
            && sent.contains("is this hot?")
            && sent.contains("make it with EDIT fences")
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "reply turn never reached claude; log: {sent}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// F4 cycles and wraps through comment boxes, typing/Backspace edits the
/// reply draft without touching the buffer, Esc releases focus, Shift+F4
/// ignores the nearest box, and a failed `AskNavigator` submit keeps the
/// prompt open with the user's draft intact.
#[test]
fn comment_box_f4_draft_editing_and_failed_ask_preserves_draft() {
    use crate::widgets::input_prompt::{InputPrompt, InputPurpose};
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("f.txt");
    std::fs::write(&file, "a\nb\nc\nd\ne").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.open_file_at_launch(&file);
    app.pair.navigator_notes.insert(
        "f.txt".into(),
        vec![(1, 1, "first note".into()), (2, 3, "second note".into())],
    );

    app.handle_key(key(KeyCode::F(4), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.cursor_row, 1);
    assert_eq!(app.editor.comment_focus.as_ref().map(|f| f.id), Some(1));
    app.handle_key(key(KeyCode::F(4), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.cursor_row, 3);
    assert_eq!(app.editor.comment_focus.as_ref().map(|f| f.id), Some(2));
    app.handle_key(key(KeyCode::F(4), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.comment_focus.as_ref().map(|f| f.id), Some(1));

    let before = app.editor.lines.clone();
    for c in ['w', 'h', 'y'] {
        app.handle_key(key(KeyCode::Char(c), KeyModifiers::NONE))
            .unwrap();
    }
    assert_eq!(
        app.editor.comment_focus.as_ref().map(|f| f.reply.as_str()),
        Some("why")
    );
    assert_eq!(app.editor.lines, before, "the buffer is untouched");
    app.handle_key(key(KeyCode::Backspace, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(
        app.editor.comment_focus.as_ref().map(|f| f.reply.as_str()),
        Some("wh")
    );
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(app.editor.comment_focus.is_none());

    app.editor.cursor_row = 0;
    app.handle_key(key(KeyCode::F(4), KeyModifiers::SHIFT))
        .unwrap();
    assert_eq!(
        app.pair.navigator_notes.get("f.txt").map(|n| n.len()),
        Some(1),
        "the ignored box is gone from the snapshot"
    );

    // Failed AskNavigator submit keeps the prompt open and preserves the draft.
    app.input_prompt = Some(
        InputPrompt::new(
            InputPurpose::AskNavigator {
                file: String::from("f.rs"),
                range: (0, 0),
                selection: String::new(),
            },
            "Ask nav",
            "",
        )
        .with_value("check the loop bounds"),
    );
    app.submit_input_prompt();
    let p = app
        .input_prompt
        .as_ref()
        .expect("the failed submit must keep the prompt open");
    assert_eq!(p.value, "check the loop bounds", "the draft survives");
    assert!(
        app.status.to_lowercase().contains("not active"),
        "the failure is announced: {}",
        app.status
    );
}

/// #366: review boxes are reachable by F4 before the first render, survive
/// repeated frames without duplicating, clamp their line when the live buffer
/// shrinks, stay dismissed after `ignore_comment_box`, never follow the user
/// to another file, and follow their file through a real rename prompt.
#[test]
fn review_boxes_render_clamp_walk_ignore_and_follow_rename() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.rs");
    let b = tmp.path().join("b.rs");
    let renamed = tmp.path().join("renamed.rs");
    std::fs::write(&a, "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n").unwrap();
    std::fs::write(&b, "alpha\nbeta\ngamma\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&a).unwrap();
    app.review.boxes = Some((
        a.clone(),
        vec![
            crate::review_threads::Thread {
                id: 55,
                author: String::from("ada"),
                body: String::from("this moved"),
                path: String::from("a.rs"),
                anchor: crate::review_threads::Anchor::Outdated(1),
                resolved: false,
            },
            crate::review_threads::Thread {
                id: 88,
                author: String::from("ada"),
                body: String::from("late"),
                path: String::from("a.rs"),
                anchor: crate::review_threads::Anchor::At(9),
                resolved: false,
            },
        ],
    ));

    // Pre-render: F4 walk reaches review boxes before any frame is drawn.
    app.editor.cursor_row = 0;
    assert_eq!(
        app.next_comment_from_caret().map(|(id, _)| id),
        Some(55),
        "F4 skipped the review box before render"
    );

    // Frame 1 & 2: both survive rebuild without duplicating, id 88 at line 9.
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    assert!(app.editor.comment_boxes.iter().any(|bx| bx.id == 55));
    assert_eq!(
        app.editor
            .comment_boxes
            .iter()
            .find(|bx| bx.id == 88)
            .map(|bx| bx.line),
        Some(9)
    );
    term.draw(|f| app.render(f)).unwrap();
    assert_eq!(
        app.editor
            .comment_boxes
            .iter()
            .filter(|bx| bx.id == 55)
            .count(),
        1,
        "the box was duplicated across frames"
    );

    // Shrinking the live buffer clamps id 88 to the last existing line.
    app.editor.lines.truncate(3);
    term.draw(|f| app.render(f)).unwrap();
    assert_eq!(
        app.editor
            .comment_boxes
            .iter()
            .find(|bx| bx.id == 88)
            .map(|bx| bx.line),
        Some(2),
        "the box kept a row past the end of the shrunken buffer"
    );

    // Ignore dismisses id 88 permanently across subsequent frames.
    app.ignore_comment_box(88);
    term.draw(|f| app.render(f)).unwrap();
    assert!(
        !app.editor.comment_boxes.iter().any(|bx| bx.id == 88),
        "the ignored review box came back on the next frame"
    );
    assert!(app.editor.comment_boxes.iter().any(|bx| bx.id == 55));

    // Switching to b.rs does not carry a.rs's boxes over.
    app.editor.open(&b).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    assert!(
        !app.editor.comment_boxes.iter().any(|bx| bx.id == 55),
        "a.rs's review comments followed the user to b.rs"
    );

    // Back on a.rs, renaming through the real prompt keeps id 55 attached.
    app.editor.open(&a).unwrap();
    app.prompt = Some(super::Prompt {
        label: String::from("Rename a.rs"),
        buffer: String::from("renamed.rs"),
        caret: usize::MAX,
        anchor: None,
        kind: super::PromptKind::Rename(a.clone()),
        target_dir: tmp.path().to_path_buf(),
        error: None,
    });
    app.commit_prompt();
    assert!(app.prompt.is_none());
    assert_eq!(app.editor.path.as_deref(), Some(renamed.as_path()));
    term.draw(|f| app.render(f)).unwrap();
    assert!(
        app.editor.comment_boxes.iter().any(|bx| bx.id == 55),
        "the rename orphaned the review boxes"
    );
}

/// #345: a single-root review queue keeps its flat shape (with truncation
/// ellipsis and empty `()` form), and re-rooting into a child directory
/// clears both Explorer dots and the previous workspace's review queue.
#[test]
fn single_root_review_queue_format_and_reroot_cleanup() {
    let tmp = tempfile::tempdir().unwrap();
    let working = vec![String::from("claude")];

    // Single-root flat format: 2 files, 5 files truncated with ellipsis.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.agent_ledger
        .record_write(&tmp.path().join("a.rs"), 1, &working);
    app.agent_ledger
        .record_write(&tmp.path().join("b.rs"), 2, &working);
    assert_eq!(
        app.agent_lane_rows(),
        [String::from("claude: 2 to review (b.rs, a.rs)")],
        "the pre-grouping shape, unchanged"
    );
    for i in 0..3 {
        app.agent_ledger.record_write(
            &tmp.path().join(format!("f{i}.rs")),
            10 + i as u64,
            &working,
        );
    }
    assert_eq!(
        app.agent_lane_rows().remove(0),
        "claude: 5 to review (f2.rs, f1.rs, f0.rs, \u{2026})",
        "a sample of three says it is a sample"
    );

    // Emptied single-root lane has no dangling tail.
    let mut empty = App::new(tmp.path().to_path_buf()).unwrap();
    let f = tmp.path().join("z.rs");
    std::fs::write(&f, "x").unwrap();
    empty.agent_ledger.record_write(&f, 1, &working);
    let hash = empty.agent_ledger.lane("claude")[0].current_hash;
    empty.agent_ledger.mark_reviewed("claude", &f, hash, None);
    assert_eq!(
        empty.agent_lane_rows(),
        [String::from("claude: 0 to review ()")],
        "an emptied lane keeps the old shape too"
    );

    // #345: re-rooting into a child drops the old workspace's queue and dots.
    let child = tmp.path().join("child");
    std::fs::create_dir(&child).unwrap();
    let inside = child.join("in_child.rs");
    std::fs::write(&inside, "fn a() {}\n").unwrap();
    empty.terminals[0].set_agent(Some(crate::agents::AgentLane {
        name: String::from("claude"),
        status: crate::agents::AgentStatus::Working,
    }));
    let changed = std::collections::BTreeSet::from([inside.clone()]);
    assert!(empty.attribute_writes_to_working_agents(&changed));
    empty.sync_agent_lane_decorations();
    assert!(empty.tree.agent_touched.contains(&inside));

    empty.change_workspace_root(child);
    empty.settle_workspace_load();
    assert!(empty.tree.agent_touched.is_empty());
    assert_eq!(empty.agent_ledger.unreviewed_files(), 0);
    assert!(!empty.tree.is_agent_touched(&inside));
}

/// #348: with a worktree lane in the workspace, the review queue groups by
/// root/branch in root order (without filenames), fits unelided in the 124-col
/// status bar alongside `Ln 1, Col 1`, and counts stray files outside roots.
#[test]
fn multi_root_review_queue_groups_by_lane_and_fits_status_bar() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_lane_repo(&repo);
    let mut app = App::new(repo.clone()).unwrap();
    app.terminal_session_path = tmp.path().join("sessions.json");
    app.lane_agent = None;
    app.create_worktree_lane("fix login");
    app.settle_workspace_load();
    let repo = app.roots.primary().to_path_buf();
    let lane = tmp.path().join("repo-fix-login").canonicalize().unwrap();

    let working = vec![String::from("claude")];
    app.agent_ledger
        .record_write(&repo.join("src/mod.rs"), 1, &working);
    app.agent_ledger
        .record_write(&lane.join("src/mod.rs"), 2, &working);
    app.agent_ledger
        .record_write(&lane.join("src/other.rs"), 3, &working);

    let rows = app.agent_lane_rows();
    assert_eq!(rows.len(), 1, "one row per agent: {rows:?}");
    let row = &rows[0];
    assert!(row.starts_with("claude: 3 to review \u{2014} "), "{row}");
    let repo_label = repo
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap();
    assert!(row.contains(&format!("{repo_label} 1")), "{row}");
    assert!(row.contains("agent/fix-login 2"), "{row}");
    assert!(
        !row.contains("mod.rs"),
        "no filenames in grouped row: {row}"
    );
    assert!(
        row.find(&repo_label) < row.find("agent/fix-login"),
        "root order, primary first: {row}"
    );

    // Reach 4 files per root and verify the status bar keeps the lane group unelided.
    for i in 1..4 {
        app.agent_ledger
            .record_write(&repo.join(format!("src/r{i}.rs")), 10 + i as u64, &working);
    }
    for i in 1..3 {
        app.agent_ledger
            .record_write(&lane.join(format!("src/l{i}.rs")), 100 + i as u64, &working);
    }
    app.run_command(crate::widgets::command_palette::Command::ShowAgentLane);
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(124, 40)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let buf = term.backend().buffer();
    let a = buf.area;
    let last_row: String = (a.x..a.x + a.width)
        .map(|x| buf[(x, a.y + a.height - 1)].symbol().to_string())
        .collect();
    assert!(
        last_row.contains("agent/fix-login 4"),
        "the lane's group must reach the bar unelided: {last_row:?}"
    );
    assert!(
        last_row.contains("Ln 1, Col 1"),
        "the right cluster must still paint: {last_row:?}"
    );

    // Defensive: a file outside every root is counted under its own heading.
    app.agent_ledger
        .record_write(&tmp.path().join("stray.rs"), 200, &working);
    let row = app.agent_lane_rows().remove(0);
    assert!(
        row.contains("outside the workspace 1"),
        "an unowned file is counted, not dropped: {row}"
    );
}

/// A git repo holding `a.rs` and a fake `gh` that answers the review
/// calls (#366, #368): (tempdir, repo root, a.rs, gh's call log, the last
/// review payload, the gh script).
fn review_fixture() -> (
    tempfile::TempDir,
    std::path::PathBuf,
    std::path::PathBuf,
    std::path::PathBuf,
    std::path::PathBuf,
    std::path::PathBuf,
) {
    use std::os::unix::fs::PermissionsExt as _;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    std::fs::create_dir(&root).unwrap();
    git_init_with_identity(&root);
    let f = root.join("a.rs");
    std::fs::write(&f, "fn a() {}\nfn b() {}\n").unwrap();
    for args in [&["add", "."][..], &["commit", "-m", "init", "--quiet"]] {
        let _ = git_succeeds(&root, args);
    }
    let log = tmp.path().join("gh.log");
    let stdin = tmp.path().join("gh.stdin");
    let gh = tmp.path().join("gh");
    std::fs::write(
        &gh,
        format!(
            r#"#!/bin/sh
echo "$@" >> '{log}'
case "$*" in
  "pr view"*) echo 7 ;;
  "pr diff"*) printf 'diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1,1 +1,2 @@\n fn a() {{}}\n+fn b() {{}}\n' ;;
  *graphql*reviewThreads*) echo '{{"data":{{"repository":{{"pullRequest":{{"reviewThreads":{{"nodes":[{{"id":"PRRT_1","isResolved":false,"comments":{{"nodes":[{{"databaseId":5}}]}}}}]}}}}}}}}}}' ;;
  *graphql*) echo '{{}}' ;;
  *"/comments --paginate"*) echo '[{{"id":5,"path":"a.rs","line":1,"user":{{"login":"ada"}},"body":"why?"}}]' ;;
  *reviews*) cat > '{stdin}'; echo '{{}}' ;;
  *) echo '{{}}' ;;
esac
"#,
            log = log.display(),
            stdin = stdin.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();

    (tmp, root, f, log, stdin, gh)
}

/// An app on the review fixture, with git's view of the repo in place.
fn review_app(root: &std::path::Path, f: &std::path::Path, gh: &std::path::Path) -> App {
    let mut app = App::new(root.to_path_buf()).unwrap();
    app.review.gh = gh.display().to_string();
    app.editor.open_pinned(f).unwrap();
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(5),
        "git to find the repository",
        || {
            app.git.drain_into(None);
            app.git.status().repo_root.is_some()
        },
    );
    app
}

/// #366's write side end to end against a fake `gh`: threads load with
/// their GraphQL resolution, a reply and a resolve go to GitHub off the
/// frame loop, and a pending comment is submitted with the chosen verdict.
#[test]
fn review_threads_can_be_replied_to_resolved_and_a_review_submitted() {
    let (_tmp, root, f, log, stdin, gh) = review_fixture();
    let mut app = review_app(&root, &f, &gh);
    app.load_review_threads();
    crate::test_budget::await_spawned(std::time::Duration::from_secs(5), "the threads", || {
        app.drain_review_ops();
        app.review.boxes.is_some()
    });
    let threads = app.review.boxes.as_ref().map(|(_, t)| t.clone()).unwrap();
    assert_eq!(threads.len(), 1);
    assert!(!threads[0].resolved);
    assert_eq!(app.review.nodes.get(&5).map(String::as_str), Some("PRRT_1"));

    let wait_for = |app: &mut App, what: &str, done: &dyn Fn(&App) -> bool| {
        crate::test_budget::await_spawned(std::time::Duration::from_secs(5), what, || {
            app.drain_review_ops();
            done(app)
        });
    };

    app.editor.cursor_row = 0;
    app.toggle_review_thread_resolved();
    wait_for(&mut app, "the resolve", &|a| {
        a.review.boxes.as_ref().is_some_and(|(_, t)| t[0].resolved)
    });

    assert!(app.reply_to_review_thread(5, "done"));
    wait_for(&mut app, "the reply", &|a| {
        a.review
            .boxes
            .as_ref()
            .is_some_and(|(_, t)| t[0].body.ends_with("you: done"))
    });

    app.editor.cursor_row = 1;
    app.open_review_comment_prompt();
    let rel = app.prompt.as_ref().unwrap().target_dir.clone();
    app.prompt = None;
    app.add_pending_review_comment("add a test", rel);
    app.review.verdict = Some(crate::review_threads::ReviewEvent::RequestChanges);
    app.submit_review(String::from("Close."));
    wait_for(&mut app, "the review", &|a| a.review.pending.is_empty());

    let sent: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&stdin).unwrap()).unwrap();
    assert_eq!(sent["event"], "REQUEST_CHANGES");
    assert_eq!(sent["comments"][0]["path"], "a.rs");
    assert_eq!(sent["comments"][0]["line"], 2);
    let calls = std::fs::read_to_string(&log).unwrap();
    assert!(
        calls.contains("pulls/7/comments/5/replies -f body=done"),
        "{calls}"
    );
    assert!(calls.contains("resolveReviewThread"), "{calls}");
}

/// #2578: pending comments stay pinned to their PR (refusing mix/post on
/// another PR, and a failed export settles no navigator notes), unrelated
/// `Outcome::Failed` events do not end an in-flight submission, a crashed
/// submission thread settles and lets the next submit post pending comments,
/// and comments written while a submit is in flight survive while a second
/// concurrent submit is refused.
#[test]
fn pending_comments_pin_pr_survive_inflight_submit_and_recover_from_crash() {
    let (_tmp, root, f, _log, stdin, gh) = review_fixture();
    let mut app = review_app(&root, &f, &gh);

    // Pending comments stay pinned to PR #7 when the branch switches to PR #8.
    app.editor.cursor_row = 0;
    app.open_review_comment_prompt();
    let rel = app.prompt.take().unwrap().target_dir;
    app.add_pending_review_comment("on seven", rel.clone());
    assert_eq!(app.review.pending.len(), 1);
    app.review.pr = Some((root.clone(), String::from("8")));
    app.add_pending_review_comment("on eight", rel.clone());
    assert_eq!(app.review.pending.len(), 1, "not mixed in");
    assert!(app.status.contains("PR #7"), "{}", app.status);
    app.submit_review(String::from("LGTM"));
    assert!(!stdin.exists(), "nothing posted to #8");

    // Failed export settles none of the navigator notes it carried.
    app.review.pending.clear();
    app.review.pending_pr = None;
    app.review.pr = None;
    app.pair
        .navigator_notes
        .insert(String::from("a.rs"), vec![(1, 1, String::from("n"))]);
    app.drain_review_ops();
    app.review
        .tx
        .send(crate::review_ops::Outcome::Failed(String::from("nope")))
        .unwrap();
    app.drain_review_ops();
    app.review
        .tx
        .send(crate::review_ops::Outcome::Submitted {
            inline: 0,
            folded: 0,
            settles: crate::review_ops::Settles::default(),
        })
        .unwrap();
    app.drain_review_ops();
    assert_eq!(app.pair.navigator_notes["a.rs"].len(), 1);

    // Only the submission's own failure ends an in-flight submit.
    let (answer_tx, answer_rx) = std::sync::mpsc::channel::<()>();
    app.review.submit = Some(
        crate::jobs::Job::spawn("review-submit", crate::jobs::Start::Now, move || {
            let _ = answer_rx.recv();
            crate::review_ops::Outcome::SubmitFailed(String::from("no"))
        })
        .unwrap(),
    );
    app.review
        .tx
        .send(crate::review_ops::Outcome::Failed(String::from(
            "Reply failed",
        )))
        .unwrap();
    app.drain_review_ops();
    assert!(app.review.submit.is_some());
    answer_tx.send(()).unwrap();
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(1),
        "the submission's own answer",
        || {
            app.drain_review_ops();
            app.review.submit.is_none()
        },
    );
    assert_eq!(app.status, "no");

    // #2578: a crashed submit thread settles and lets the next submit post.
    app.editor.cursor_row = 0;
    app.open_review_comment_prompt();
    let rel = app.prompt.take().unwrap().target_dir;
    app.add_pending_review_comment("first", rel.clone());
    app.review.submit = Some(
        crate::jobs::Job::spawn(
            "review-submit",
            crate::jobs::Start::Now,
            || -> crate::review_ops::Outcome {
                panic!("the submission crashed (on purpose, in a test)")
            },
        )
        .unwrap(),
    );
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(1),
        "the crashed submission to settle",
        || {
            app.drain_review_ops();
            app.review.submit.is_none()
        },
    );
    assert_eq!(app.review.pending.len(), 1, "comments remain pending");
    app.submit_review(String::from("Looks good"));
    assert!(!app.status.contains("already"), "{}", app.status);
    crate::test_budget::await_spawned(std::time::Duration::from_secs(5), "the next submit", || {
        app.drain_review_ops();
        app.review.submit.is_none()
    });
    assert!(app.review.pending.is_empty(), "the next submit posted them");

    // In-flight submit keeps newly added comments and refuses a second submit.
    app.add_pending_review_comment("first", rel.clone());
    app.submit_review(String::from("Looks good"));
    assert!(app.review.submit.is_some());
    app.editor.cursor_row = 1;
    app.add_pending_review_comment("written meanwhile", rel);
    app.submit_review(String::from("again"));
    assert!(app.status.contains("already"), "{}", app.status);
    crate::test_budget::await_spawned(std::time::Duration::from_secs(5), "the submit", || {
        app.drain_review_ops();
        app.review.submit.is_none()
    });
    let left: Vec<_> = app.review.pending.iter().map(|c| c.body.clone()).collect();
    assert_eq!(left, [String::from("written meanwhile")]);
}

/// #368: the navigator's notes and pending comments are previewed, then
/// posted as one review with the navigator's marked as AI-authored; a note
/// off the diff lands in the summary, and posted notes leave the editor.
#[test]
fn comments_export_to_the_pull_request_after_a_preview() {
    let (_tmp, root, f, log, stdin, gh) = review_fixture();
    let mut app = review_app(&root, &f, &gh);
    app.pair.navigator_notes.insert(
        String::from("a.rs"),
        vec![
            (1, 1, String::from("b is unused")),
            (2, 40, String::from("far")),
        ],
    );
    app.review
        .pending
        .push(crate::review_threads::PendingComment {
            path: String::from("a.rs"),
            line: 0,
            body: String::from("mine"),
        });
    app.open_export_comments();
    crate::test_budget::await_spawned(std::time::Duration::from_secs(5), "the preview", || {
        app.drain_review_ops();
        app.list_picker.is_some()
    });
    let picker = app.list_picker.as_ref().expect("the preview is shown");
    assert_eq!(
        picker.rows[0].label,
        "Post to PR #7: 2 inline, 1 in the summary"
    );
    assert_eq!(picker.rows.len(), 4);
    // A thread load answering for another PR meanwhile does not redirect
    // the post away from the PR the preview named.
    app.review.pr = Some((root.clone(), String::from("8")));
    app.post_exported_comments();
    crate::test_budget::await_spawned(std::time::Duration::from_secs(5), "the post", || {
        app.drain_review_ops();
        app.pair
            .navigator_notes
            .get("a.rs")
            .is_some_and(Vec::is_empty)
    });
    let sent: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&stdin).unwrap()).unwrap();
    assert_eq!(sent["event"], "COMMENT");
    let bodies: Vec<&str> = sent["comments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["body"].as_str().unwrap())
        .collect();
    assert_eq!(bodies, ["mine", "[AI, croft navigator] b is unused"]);
    assert!(
        sent["body"]
            .as_str()
            .unwrap()
            .contains("`a.rs:41`: [AI, croft navigator] far")
    );
    assert!(app.review.pending.is_empty());
    let log = std::fs::read_to_string(&log).unwrap();
    assert!(
        log.contains("pulls/7/reviews") && !log.contains("pulls/8/"),
        "{log}"
    );
}

/// #367: a sticky note hangs under its line as a box, follows the line when
/// lines are added above, takes replies, resolves from its ✕, is counted in
/// the Explorer while open, and is reached by F4.
#[test]
fn a_sticky_note_is_a_box_that_follows_its_line_and_takes_replies() {
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("a.rs");
    std::fs::write(&f, "fn a() {}\nfn b() {}\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&f).unwrap();
    app.editor.cursor_row = 1;
    app.open_sticky_note_prompt();
    assert!(matches!(
        app.prompt.as_ref().map(|p| &p.kind),
        Some(PromptKind::StickyNote)
    ));
    app.prompt = None;
    app.add_sticky_note("why b?");

    let backend = ratatui::backend::TestBackend::new(120, 40);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    term.draw(|fr| app.render(fr)).unwrap();
    let b = app
        .editor
        .comment_boxes
        .iter()
        .find(|b| b.body == "why b?")
        .cloned()
        .expect("the note is drawn as a box");
    assert_eq!(b.line, 1);
    assert_eq!(
        app.tree.note_counts.get(&f).copied(),
        Some(1),
        "the Explorer counts it"
    );

    // Two lines land above it: the box follows fn b.
    app.editor.lines.insert(0, String::from("// one"));
    app.editor.lines.insert(0, String::from("// two"));
    term.draw(|fr| app.render(fr)).unwrap();
    let moved = app
        .editor
        .comment_boxes
        .iter()
        .find(|x| x.id == b.id)
        .unwrap();
    assert_eq!(moved.line, 3);

    app.editor.cursor_row = 0;
    assert_eq!(app.next_comment_from_caret().map(|(id, _)| id), Some(b.id));

    app.editor.comment_focus = Some(crate::widgets::editor::CommentFocus {
        id: b.id,
        reply: String::from("it is used"),
        cursor: 0,
    });
    app.submit_comment_reply();
    app.ignore_comment_box(b.id);
    term.draw(|fr| app.render(fr)).unwrap();
    let after = app
        .editor
        .comment_boxes
        .iter()
        .find(|x| x.id == b.id)
        .unwrap();
    assert!(after.body.ends_with(": it is used"), "{}", after.body);
    assert!(after.author.ends_with("resolved"));
    assert!(
        app.tree.note_counts.is_empty(),
        "a resolved note isn't counted"
    );

    app.editor.comment_focus = None;
    app.editor.cursor_row = 3;
    app.delete_sticky_note_here();
    term.draw(|fr| app.render(fr)).unwrap();
    assert!(!app.editor.comment_boxes.iter().any(|x| x.id == b.id));
}

/// An App on a 120-line `mod.py` with one note on line 113 (row 112), drawn
/// once so the note has its box.
fn app_with_a_note_far_down() -> (
    tempfile::TempDir,
    App,
    ratatui::Terminal<ratatui::backend::TestBackend>,
) {
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("mod.py");
    let src: String = (0..60)
        .map(|i| format!("def f{i}(x):\n    return x + {i}\n"))
        .collect();
    std::fs::write(&f, src).unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&f).unwrap();
    app.editor.cursor_row = 112;
    app.add_sticky_note("TODO before release, f56 must handle negative x");
    let term = draw_terminal(&mut app, 120, 40);
    (tmp, app, term)
}

fn live_note_bodies(app: &App) -> Vec<String> {
    app.notes.live().map(|n| n.body.clone()).collect()
}

/// #1131: `delete_sticky_note_here` leaves notes above or below the caret
/// untouched, deletes the note on the caret's own line with its line/text
/// status, and deletes a focused note box regardless of caret row.
#[test]
fn delete_sticky_note_targets_only_caret_line_or_focused_box() {
    let (_tmp, mut app, mut term) = app_with_a_note_far_down();

    // Above and below the note: untouched.
    for row in [0usize, 119] {
        app.editor.comment_focus = None;
        app.editor.cursor_row = row;
        app.delete_sticky_note_here();
        assert_eq!(
            live_note_bodies(&app),
            ["TODO before release, f56 must handle negative x"],
            "row {row} must leave the note on line 113 alone"
        );
        assert_eq!(app.status, "No note on this line");
    }

    // On the caret's own line: removed and announced.
    app.editor.comment_focus = None;
    app.editor.cursor_row = 112;
    app.delete_sticky_note_here();
    assert!(live_note_bodies(&app).is_empty());
    assert_eq!(
        app.status,
        "Note deleted on line 113: TODO before release, f56 must handle"
    );

    // Focused box: removed whatever the caret row.
    app.editor.cursor_row = 112;
    app.add_sticky_note("TODO before release, f56 must handle negative x");
    term.draw(|f| app.render(f)).unwrap();
    let id = app
        .editor
        .comment_boxes
        .iter()
        .find(|b| b.body.starts_with("TODO before release"))
        .map(|b| b.id)
        .expect("the note is drawn as a box");
    app.editor.cursor_row = 0;
    app.editor.comment_focus = Some(crate::widgets::editor::CommentFocus {
        id,
        reply: String::new(),
        cursor: 0,
    });
    app.delete_sticky_note_here();
    assert!(live_note_bodies(&app).is_empty());
    assert!(
        app.status.starts_with("Note deleted on line 113"),
        "{}",
        app.status
    );
}

/// #365: `Source Control: Review Pull Request` is wired as a palette command,
/// rejects non-numeric PR input, renders changed files/checks/summary on the
/// PR review tab, and persists Space-toggled viewed marks across sessions.
#[test]
fn pr_review_tab_renders_persists_viewed_marks_and_validates_pr_number() {
    use crate::widgets::command_palette::Command;
    assert_eq!(
        Command::from_id("review_pull_request"),
        Some(Command::ReviewPullRequest)
    );
    assert_eq!(
        Command::ReviewPullRequest.title(),
        "Source Control: Review Pull Request"
    );

    let _guard = relay_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let home = tempfile::tempdir().unwrap();
    with_relay_home(home.path(), || {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.submit_pr_number("not a number");
        assert!(
            app.status.contains("not a pull request number"),
            "{}",
            app.status
        );

        app.open_pr_review(crate::widgets::pr_review::tests::sample(), "o/r#579".into());
        assert!(app.editor.pr_review.is_some(), "the PR tab is active");
        let screen = draw_screen(&mut app, 150, 32);
        for want in [
            "PR #579",
            "feat(sarif): model",
            "src/sarif/view.rs",
            "+1048",
            "0 of 2 viewed",
            "docs",
        ] {
            assert!(screen.contains(want), "{want:?} on screen:\n{screen}");
        }

        app.handle_pr_review_key(key(KeyCode::Char(' '), KeyModifiers::NONE));
        let view = app.editor.pr_review.as_ref().unwrap();
        assert!(view.viewed.contains("src/sarif/view.rs"));
        assert!(draw_screen(&mut app, 150, 32).contains("1 of 2 viewed"));

        let mut again = App::new(tmp.path().to_path_buf()).unwrap();
        again.open_pr_review(crate::widgets::pr_review::tests::sample(), "o/r#579".into());
        assert!(
            again
                .editor
                .pr_review
                .as_ref()
                .unwrap()
                .viewed
                .contains("src/sarif/view.rs"),
            "viewed marks persist"
        );
    });
}

/// #365: `Review Pull Request` lists open PRs off the UI thread (falling back
/// to the number prompt when `gh` cannot list), picking a row loads by URL,
/// and pasting another repository's PR URL loads view and diff off the UI
/// thread while preserving the URL's repository.
#[test]
fn pr_review_picker_and_url_load_run_off_ui_thread() {
    use crate::widgets::command_palette::Command;
    use std::os::unix::fs::PermissionsExt;
    let _guard = relay_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let home = tempfile::tempdir().unwrap();
    with_relay_home(home.path(), || {
        let tmp = tempfile::tempdir().unwrap();
        let log = tmp.path().join("gh-args");
        let gh = tmp.path().join("gh");
        std::fs::write(
            &gh,
            format!(
                r#"#!/bin/sh
echo "$@" >> '{}'
case "$2:$3" in
  list:*) echo '[{{"number": 9, "title": "Add it", "author": {{"login": "ada"}}, "url": "https://github.com/o/r/pull/9", "isDraft": false}}]' ;;
  view:https://github.com/x/y/pull/42)
    sleep 0.3
    echo '{{"number": 42, "title": "t", "url": "https://github.com/x/y/pull/42", "author": {{"login": "a"}}, "files": [{{"path": "a.rs", "additions": 1, "deletions": 0, "changeType": "ADDED"}}], "statusCheckRollup": []}}'
    ;;
  diff:https://github.com/x/y/pull/42)
    printf 'diff --git a/a.rs b/a.rs\nnew file mode 100644\n--- /dev/null\n+++ b/a.rs\n@@ -0,0 +1 @@\n+fn a() {{}}\n'
    ;;
  *) exit 1 ;;
esac
"#,
                log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.review.gh = gh.display().to_string();

        // Picker lists open PRs plus PR_BY_NUMBER and loads the chosen URL.
        app.run_command(Command::ReviewPullRequest);
        crate::test_budget::await_spawned(std::time::Duration::from_secs(5), "gh pr list", || {
            app.poll_pr_gh();
            app.list_picker.is_some()
        });
        let picker = app.list_picker.as_ref().unwrap();
        assert_eq!(picker.rows.len(), 2);
        assert!(picker.rows[0].label.contains("#9") && picker.rows[0].label.contains("Add it"));
        assert_eq!(picker.rows[1].id, crate::widgets::list_picker::PR_BY_NUMBER);
        app.confirm_list_picker();
        assert!(
            app.status
                .contains("Loading PR https://github.com/o/r/pull/9"),
            "{}",
            app.status
        );
        crate::test_budget::await_spawned(std::time::Duration::from_secs(5), "gh pr view", || {
            app.poll_pr_gh();
            app.review.pr_gh.is_none()
        });
        let args = std::fs::read_to_string(&log).unwrap();
        assert!(
            args.lines()
                .nth(1)
                .unwrap()
                .starts_with("pr view https://github.com/o/r/pull/9"),
            "{args}"
        );

        // Pasted URL from another repository runs view and diff off the UI thread.
        std::fs::remove_file(&log).unwrap();
        let started = std::time::Instant::now();
        app.submit_pr_number("https://github.com/x/y/pull/42/files");
        assert!(
            started.elapsed() < std::time::Duration::from_millis(250),
            "the prompt returns before gh does"
        );
        assert!(app.status.contains("Loading PR"), "{}", app.status);
        crate::test_budget::await_spawned(std::time::Duration::from_secs(5), "gh pr view", || {
            app.poll_pr_gh();
            app.editor.pr_review.is_some()
        });
        assert_eq!(app.editor.pr_review.as_ref().unwrap().pr.number, 42);

        app.handle_pr_review_key(key(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.status.contains("Fetching the diff"), "{}", app.status);
        crate::test_budget::await_spawned(std::time::Duration::from_secs(5), "gh pr diff", || {
            app.poll_pr_gh();
            app.editor.diff.is_some()
        });
        let args = std::fs::read_to_string(&log).unwrap();
        let lines: Vec<&str> = args.lines().filter(|l| l.starts_with("pr ")).collect();
        assert!(
            lines[0].starts_with("pr view https://github.com/x/y/pull/42 --json"),
            "the URL, not a bare 42 this repository would resolve: {args}"
        );
        assert_eq!(lines[1], "pr diff https://github.com/x/y/pull/42");

        // gh unable to list: straight to the prompt, with the reason.
        app.review.gh = String::from("/nonexistent/gh");
        app.run_command(Command::ReviewPullRequest);
        crate::test_budget::await_spawned(
            std::time::Duration::from_secs(5),
            "the fallback",
            || {
                app.poll_pr_gh();
                app.input_prompt.is_some()
            },
        );
        assert!(
            app.status.contains("Could not list pull requests"),
            "{}",
            app.status
        );
    });
}

/// #917, #2422: `gh` PR lookups report actionable guidance when `gh` is
/// missing or signed out (both in the review tab and in comment PR lookup),
/// reject non-numeric or oversized output as no PR, and wait out a briefly
/// busy (`ETXTBSY`) `gh` binary.
#[test]
fn pr_gh_lookups_handle_errors_invalid_output_and_busy_binary() {
    use std::io::Write as _;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let make_gh = |name: &str, script: &str| {
        let p = tmp.path().join(name);
        std::fs::write(&p, script).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    };
    let missing = tmp.path().join("gh");
    let signed_out = make_gh(
        "signed-out-gh",
        "#!/bin/sh\necho 'gh auth login' >&2\nexit 4\n",
    );
    let no_pr = make_gh("no-pr-gh", "#!/bin/sh\nexit 1\n");
    let words = make_gh("words-gh", "#!/bin/sh\necho 'no pull requests found'\n");
    let digits = make_gh(
        "digits-gh",
        "#!/bin/sh\nhead -c 1048577 /dev/zero | tr '\\0' 7\n",
    );

    // PR review tab load errors.
    for (gh, why) in [
        (&missing, crate::gh::MISSING),
        (&signed_out, crate::gh::SIGNED_OUT),
    ] {
        app.review.gh = gh.display().to_string();
        app.submit_pr_number("42");
        crate::test_budget::await_spawned(std::time::Duration::from_secs(5), "gh pr view", || {
            app.poll_pr_gh();
            app.review.pr_gh.is_none()
        });
        assert_eq!(app.status, format!("Could not load PR 42: {why}"));
    }

    // Comment/submit PR number lookup errors and invalid output.
    for (label, gh, status) in [
        (
            "missing",
            &missing,
            format!("Could not find this branch's PR: {}", crate::gh::MISSING),
        ),
        (
            "signed_out",
            &signed_out,
            format!("Could not find this branch's PR: {}", crate::gh::SIGNED_OUT),
        ),
        (
            "no_pr",
            &no_pr,
            String::from("No PR for this branch — check it out first"),
        ),
        (
            "words",
            &words,
            String::from("No PR for this branch — check it out first"),
        ),
        (
            "oversized_digits",
            &digits,
            String::from("No PR for this branch — check it out first"),
        ),
    ] {
        app.review.gh = gh.display().to_string();
        app.review.pr = None;
        assert_eq!(app.review_pr_number(tmp.path()), None, "{label}");
        assert_eq!(app.status, status, "{label}");
    }

    // #2422: waits out a briefly ETXTBSY `gh` binary.
    let busy = tmp.path().join("busy-gh");
    let mut writer = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o755)
        .open(&busy)
        .unwrap();
    writer.write_all(b"#!/bin/sh\necho 42\n").unwrap();
    writer.flush().unwrap();
    let release = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(100));
        drop(writer);
    });
    app.review.gh = busy.display().to_string();
    app.review.pr = None;
    assert_eq!(
        app.review_pr_number(tmp.path()),
        Some(String::from("42")),
        "{}",
        app.status
    );
    release.join().unwrap();
}

/// Load x/y#42 through `gh` and wait for its viewed-state read to settle.
fn open_synced_pr(app: &mut App) {
    app.submit_pr_number("42");
    crate::test_budget::await_spawned(std::time::Duration::from_secs(5), "gh pr view", || {
        app.poll_pr_gh();
        app.editor.pr_review.is_some() && app.review.pr_viewed_fetch.is_none()
    });
}

/// #365: GitHub's viewed state (paged) is the truth when it loads: VIEWED
/// ticks, DISMISSED (changed since viewed) and UNVIEWED untick even a
/// local mark, and the local store follows. Toggling sends the matching
/// mutation; a failed one keeps the local mark and says so once.
#[test]
fn pr_viewed_state_syncs_with_github() {
    let _guard = relay_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let home = tempfile::tempdir().unwrap();
    with_relay_home(home.path(), || {
        let tmp = tempfile::tempdir().unwrap();
        let page = |nodes: &str, next: &str| {
            format!(
                r#"echo '{{"data":{{"repository":{{"pullRequest":{{"id":"PR_kw42","files":{{"nodes":[{nodes}],"pageInfo":{next}}}}}}}}}}}'"#
            )
        };
        let graphql = format!(
            "  *unmarkFileAsViewed*) echo '{{}}' ;;\n  *markFileAsViewed*) echo 'Resource not accessible' >&2; exit 1 ;;\n  *after=CUR1*) {} ;;\n  *graphql*) {} ;;",
            page(
                r#"{"path":"c.rs","viewerViewedState":"UNVIEWED"}"#,
                r#"{"hasNextPage":false,"endCursor":"CUR2"}"#
            ),
            page(
                r#"{"path":"a.rs","viewerViewedState":"VIEWED"},{"path":"b.rs","viewerViewedState":"DISMISSED"}"#,
                r#"{"hasNextPage":true,"endCursor":"CUR1"}"#
            ),
        );
        let (gh, log) = viewed_sync_gh(tmp.path(), &graphql);
        // Marked locally before; GitHub says otherwise for both.
        let store_path = App::pr_viewed_path();
        let mut store = crate::pr_review::ViewedStore::default();
        store.set("x/y#42", "b.rs", true);
        store.set("x/y#42", "c.rs", true);
        store.save(&store_path).unwrap();

        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.review.gh = gh.display().to_string();
        open_synced_pr(&mut app);
        let view = app.editor.pr_review.as_ref().unwrap();
        assert_eq!(view.github_id.as_deref(), Some("PR_kw42"));
        assert_eq!(
            view.viewed.iter().map(String::as_str).collect::<Vec<_>>(),
            ["a.rs"],
            "both pages applied, GitHub wins"
        );
        assert!(draw_screen(&mut app, 150, 32).contains("1 of 3 viewed"));
        let stored = crate::pr_review::ViewedStore::load(&store_path).viewed("x/y#42");
        assert_eq!(
            stored.iter().map(String::as_str).collect::<Vec<_>>(),
            ["a.rs"],
            "the local store follows GitHub"
        );

        // a.rs is selected and viewed: Space unticks it at once and sends
        // unmarkFileAsViewed, which succeeds.
        app.status.clear();
        app.handle_pr_review_key(key(KeyCode::Char(' '), KeyModifiers::NONE));
        assert!(
            !app.editor
                .pr_review
                .as_ref()
                .unwrap()
                .viewed
                .contains("a.rs")
        );
        settle_viewed_writes(&mut app);
        assert!(app.status.is_empty(), "{}", app.status);
        let args = std::fs::read_to_string(&log).unwrap();
        let unmark = args.lines().last().unwrap();
        assert!(
            unmark.starts_with("api graphql -f query=mutation(")
                && unmark.contains("unmarkFileAsViewed(input: {pullRequestId: $id, path: $path})")
                && unmark.ends_with("-f id=PR_kw42 -f path=a.rs"),
            "{unmark}"
        );

        // b.rs: marking fails on GitHub; the mark stays, locally too, and
        // the reason shows once.
        app.handle_pr_review_key(key(KeyCode::Char(' '), KeyModifiers::NONE));
        assert!(
            app.editor
                .pr_review
                .as_ref()
                .unwrap()
                .viewed
                .contains("b.rs")
        );
        settle_viewed_writes(&mut app);
        assert_eq!(
            app.status,
            "Viewed state saved locally; GitHub could not be updated: Resource not accessible"
        );
        assert!(
            crate::pr_review::ViewedStore::load(&store_path)
                .viewed("x/y#42")
                .contains("b.rs")
        );
        // c.rs fails too, quietly this time.
        app.status.clear();
        app.handle_pr_review_key(key(KeyCode::Char(' '), KeyModifiers::NONE));
        settle_viewed_writes(&mut app);
        assert!(app.status.is_empty(), "said once: {}", app.status);
        assert!(
            app.editor
                .pr_review
                .as_ref()
                .unwrap()
                .viewed
                .contains("c.rs")
        );
        let args = std::fs::read_to_string(&log).unwrap();
        assert!(
            args.lines()
                .last()
                .unwrap()
                .ends_with("-f id=PR_kw42 -f path=c.rs"),
            "{args}"
        );
    });
}

/// #365: when `gh` cannot read viewed state, review falls back quietly to
/// local marks with no mutations; and toggling a file while GitHub's initial
/// viewed-state read is still in flight preserves the user's mark and sends
/// `markFileAsViewed` once the PR id arrives.
#[test]
fn pr_viewed_state_fallback_without_github_and_inflight_toggle_race() {
    let _guard = relay_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let home = tempfile::tempdir().unwrap();
    with_relay_home(home.path(), || {
        // Part 1: signed-out GraphQL stays local without error spam or mutations.
        let tmp = tempfile::tempdir().unwrap();
        let (gh, log) = viewed_sync_gh(
            tmp.path(),
            "  *graphql*) echo 'gh auth login required' >&2; exit 4 ;;",
        );
        let store_path = App::pr_viewed_path();
        let mut store = crate::pr_review::ViewedStore::default();
        store.set("x/y#42", "b.rs", true);
        store.save(&store_path).unwrap();

        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.review.gh = gh.display().to_string();
        open_synced_pr(&mut app);
        assert_eq!(app.status, "Reviewing PR #42", "no error spam");
        let view = app.editor.pr_review.as_ref().unwrap();
        assert_eq!(view.github_id, None);
        assert!(view.viewed.contains("b.rs"), "local marks as before");
        app.handle_pr_review_key(key(KeyCode::Char(' '), KeyModifiers::NONE));
        settle_viewed_writes(&mut app);
        assert!(
            app.editor
                .pr_review
                .as_ref()
                .unwrap()
                .viewed
                .contains("a.rs")
        );
        assert!(
            crate::pr_review::ViewedStore::load(&store_path)
                .viewed("x/y#42")
                .contains("a.rs")
        );
        assert_eq!(app.status, "Reviewing PR #42");
        let args = std::fs::read_to_string(&log).unwrap();
        assert!(!args.contains("FileAsViewed"), "no mutation: {args}");

        // Part 2: toggling before GitHub answers wins and sends mutation once id arrives.
        let tmp2 = tempfile::tempdir().unwrap();
        let (gh2, log2) = viewed_sync_gh(tmp2.path(), "  *FileAsViewed*) echo '{}' ;;");
        let mut racing = App::new(tmp2.path().to_path_buf()).unwrap();
        racing.review.gh = gh2.display().to_string();
        racing.open_pr_review(
            crate::pr_review::parse_pr(
                r#"{"number": 42, "url": "https://github.com/x/y/pull/42", "files": [{"path": "a.rs"}]}"#,
            )
            .unwrap(),
            String::from("x/y#99"),
        );
        let (tx, rx) = std::sync::mpsc::channel();
        racing.review.pr_viewed_fetch =
            Some((String::from("x/y#99"), racing.review.pr_viewed_seq, rx));
        racing.handle_pr_review_key(key(KeyCode::Char(' '), KeyModifiers::NONE));
        let states = std::collections::BTreeMap::from([(
            String::from("a.rs"),
            crate::pr_review::ViewedState::Unviewed,
        )]);
        tx.send(Ok((String::from("PR_kw42"), states))).unwrap();
        settle_viewed_writes(&mut racing);
        let view = racing.editor.pr_review.as_ref().unwrap();
        assert!(view.viewed.contains("a.rs"), "the click is newer");
        assert!(view.unsynced.is_empty());
        let args = std::fs::read_to_string(&log2).unwrap();
        assert!(
            args.contains(" markFileAsViewed(") && args.ends_with("-f id=PR_kw42 -f path=a.rs\n"),
            "{args}"
        );
    });
}

/// #365: an open review tab whose checks are still running re-reads them
/// in the background, and says when the last one finishes.
#[test]
fn running_pr_checks_refresh_themselves_until_they_finish() {
    use std::os::unix::fs::PermissionsExt;
    let _guard = relay_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let home = tempfile::tempdir().unwrap();
    with_relay_home(home.path(), || {
        let tmp = tempfile::tempdir().unwrap();
        let gh = tmp.path().join("gh");
        std::fs::write(
            &gh,
            r#"#!/bin/sh
echo '{"number": 42, "title": "t", "url": "https://github.com/x/y/pull/42", "author": {"login": "a"}, "files": [], "statusCheckRollup": [{"__typename": "CheckRun", "name": "build", "status": "COMPLETED", "conclusion": "SUCCESS"}]}'
"#,
        )
        .unwrap();
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.review.gh = gh.display().to_string();
        let mut pr = crate::pr_review::parse_pr(
            r#"{"number": 42, "title": "t", "url": "https://github.com/x/y/pull/42", "author": {"login": "a"}, "files": [], "statusCheckRollup": [{"__typename": "CheckRun", "name": "build", "status": "IN_PROGRESS", "conclusion": ""}]}"#,
        )
        .unwrap();
        pr.number = 42;
        app.open_pr_review(pr, String::from("x/y#42"));
        assert!(app.editor.pr_review.as_ref().unwrap().has_pending_checks());
        // The first pass only starts the clock; nothing is fetched yet.
        app.poll_pr_gh();
        assert!(app.review.pr_gh.is_none());
        app.review.pr_checks_polled =
            Some(std::time::Instant::now() - std::time::Duration::from_secs(31));
        app.poll_pr_gh();
        crate::test_budget::await_spawned(std::time::Duration::from_secs(5), "the refresh", || {
            app.poll_pr_gh();
            !app.editor.pr_review.as_ref().unwrap().has_pending_checks()
        });
        assert_eq!(
            app.editor.pr_review.as_ref().unwrap().pr.checks[0].state,
            crate::pr_review::CheckState::Pass
        );
        assert!(
            app.status.contains("every check has finished"),
            "{}",
            app.status
        );
        // Nothing pending: no more refreshes.
        app.review.pr_checks_polled =
            Some(std::time::Instant::now() - std::time::Duration::from_secs(31));
        app.poll_pr_gh();
        assert!(app.review.pr_gh.is_none());
    });
}

/// #365: `c` fetches the PR head into a sibling worktree added to the
/// workspace, Esc removes a clean checkout (or settles one that arrives after
/// closing), and an unsaved tab under the checkout keeps it.
#[test]
fn review_mode_checks_the_pr_out_and_leaving_removes_a_clean_checkout() {
    let _guard = relay_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let home = tempfile::tempdir().unwrap();
    with_relay_home(home.path(), || {
        let tmp = tempfile::tempdir().unwrap();
        let git = git_ok;
        // The "GitHub" repository, at a path ending in the PR's `o/r`, so
        // the remote naming it is found without a network.
        let up = tmp.path().join("o").join("r");
        std::fs::create_dir_all(&up).unwrap();
        git_init_with_identity(&up);
        std::fs::write(up.join("a.txt"), "base").unwrap();
        git(&up, &["add", "."]);
        git(&up, &["commit", "-q", "-m", "base"]);
        std::fs::write(up.join("a.txt"), "pr").unwrap();
        git(&up, &["commit", "-q", "-am", "pr"]);
        let head = git(&up, &["rev-parse", "HEAD"]);
        git(&up, &["update-ref", "refs/pull/579/head", &head]);
        git(&up, &["reset", "-q", "--hard", "HEAD~1"]);
        git(tmp.path(), &["clone", "-q", up.to_str().unwrap(), "app"]);
        let root = tmp.path().join("app").canonicalize().unwrap();

        let mut app = App::new(root.clone()).unwrap();
        app.open_pr_review(crate::widgets::pr_review::tests::sample(), "o/r#579".into());
        app.handle_pr_review_key(key(KeyCode::Char('c'), KeyModifiers::NONE));
        assert!(app.status.contains("Fetching PR #579"), "{}", app.status);
        crate::test_budget::await_spawned(
            std::time::Duration::from_secs(10),
            "PR checkout",
            || {
                app.poll_pr_checkout();
                app.review.pr_checkout_rx.is_none()
            },
        );
        app.settle_workspace_load();
        let checkout = tmp.path().join("app-pr-579").canonicalize().unwrap();
        assert!(app.status.contains("checked out"), "{}", app.status);
        assert!(
            app.roots.iter().any(|r| r == checkout),
            "added to the workspace"
        );
        assert_eq!(
            std::fs::read_to_string(checkout.join("a.txt")).unwrap(),
            "pr"
        );

        app.handle_pr_review_key(key(KeyCode::Esc, KeyModifiers::NONE));
        assert!(
            app.status.contains("removed its checkout"),
            "{}",
            app.status
        );
        assert!(!checkout.exists(), "the worktree is gone");
        assert!(!app.roots.iter().any(|r| r == checkout));
        assert!(app.review.pr_checkout.is_none());

        // Leaving before the fetch lands: nobody owns the result, so it is
        // settled on arrival, never adopted.
        app.open_pr_review(crate::widgets::pr_review::tests::sample(), "o/r#579".into());
        app.handle_pr_review_key(key(KeyCode::Char('c'), KeyModifiers::NONE));
        app.handle_pr_review_key(key(KeyCode::Esc, KeyModifiers::NONE));
        crate::test_budget::await_spawned(
            std::time::Duration::from_secs(10),
            "PR checkout",
            || {
                app.poll_pr_checkout();
                app.review.pr_checkout_rx.is_none()
            },
        );
        assert!(
            app.status
                .contains("after its review closed; removed its checkout"),
            "{}",
            app.status
        );
        assert!(app.review.pr_checkout.is_none() && !checkout.exists());
        assert!(!app.roots.iter().any(|r| r == checkout));

        // An unsaved tab under the checkout keeps it.
        app.open_pr_review(crate::widgets::pr_review::tests::sample(), "o/r#579".into());
        app.handle_pr_review_key(key(KeyCode::Char('c'), KeyModifiers::NONE));
        crate::test_budget::await_spawned(
            std::time::Duration::from_secs(10),
            "PR checkout",
            || {
                app.poll_pr_checkout();
                app.review.pr_checkout_rx.is_none()
            },
        );
        app.settle_workspace_load();
        let checkout = tmp.path().join("app-pr-579").canonicalize().unwrap();
        app.editor.open(&checkout.join("a.txt")).unwrap();
        app.editor.dirty = true;
        app.open_pr_review(crate::widgets::pr_review::tests::sample(), "o/r#579".into());
        app.handle_pr_review_key(key(KeyCode::Esc, KeyModifiers::NONE));
        assert!(
            app.status.contains("a.txt has unsaved changes"),
            "{}",
            app.status
        );
        assert!(checkout.exists(), "kept");
    });
}

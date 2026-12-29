//! The integrated terminal inside a pane: keys, the clipboard, scrollback,
//! find, links, recording and shell integration.

use super::*;

/// #192 & #1133: narrow/tiny frames (down to 1 row and 8x3) render welcome,
/// CSV, unsupported-terminal warning, command palette, file finder, and discard
/// confirm without panicking; any key dismisses and swallows the terminal warning.
#[test]
fn tiny_frame_rendering_and_terminal_warning_dismissal() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("data.csv"), "a,b\n1,2\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let draw_at = |app: &mut App, w: u16, h: u16| {
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
        term.draw(|f| app.render(f)).unwrap();
    };

    // 1-row welcome view (#1133).
    for w in [140, 100, 80, 40, 20] {
        draw_at(&mut app, w, 1);
    }

    // Terminal warning modal on narrow/pathological frames (#192) and key dismissal.
    app.pending_terminal_warning = true;
    draw_at(&mut app, 46, 12);
    draw_at(&mut app, 8, 3);
    app.handle_key(key(KeyCode::Char('x'), KeyModifiers::NONE))
        .unwrap();
    assert!(
        !app.pending_terminal_warning,
        "any key should dismiss the nudge for this session"
    );

    // 1-row CSV view (#1133).
    app.editor.open(&tmp.path().join("data.csv")).unwrap();
    for w in [140, 100, 80, 40, 20] {
        draw_at(&mut app, w, 1);
    }

    // Overlays on tiny frames (smaller than their minimum clamp widths).
    app.open_command_palette();
    draw_at(&mut app, 36, 20);
    draw_at(&mut app, 80, 9);
    app.command_palette = None;

    app.open_file_finder();
    draw_at(&mut app, 36, 20);
    draw_at(&mut app, 80, 9);
    app.file_finder = None;

    app.pending_discard = Some(PendingDiscard {
        root: std::path::PathBuf::new(),
        rel_path: String::from("a.txt"),
        untracked: false,
        staged: false,
    });
    draw_at(&mut app, 45, 12);
    draw_at(&mut app, 45, 5);
    draw_at(&mut app, 8, 3);
}

/// #1355: a URL longer than the pane soft-wraps, and Cmd/Ctrl+click from any
/// of its rows must resolve to the whole URL (and `cell_carrying` lands inside
/// the needle at a non-zero column rather than row start).
#[test]
fn a_url_that_wraps_the_pane_edge_resolves_whole_from_any_of_its_rows() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let inner = app.terminals[0].last_inner;
    let w = inner.width as usize;
    let url = format!("https://example.com/oauth?state={}END", "y".repeat(w));
    let chunk = format!("\r\nsee{} {url}\r\nnext line\r\n", "x".repeat(w - 10));
    app.terminals[0].feed_bytes_for_test(chunk.as_bytes());
    term.draw(|f| app.render(f)).unwrap();

    let pane = &app.terminals[0];
    let (head_col, head_row) = cell_carrying(pane, "https:").expect("the URL's first row");
    // Verify `cell_carrying` returns a cell INSIDE the needle off column 0.
    let (head_text, head_idx) = pane
        .line_text_at(head_col, head_row)
        .expect("returned cell maps to a row and char index");
    let start = head_text
        .find("https:")
        .map(|b| head_text[..b].chars().count())
        .expect("row carries needle");
    assert!(
        head_idx > 0 && (start..start + "https:".len()).contains(&head_idx),
        "cell_carrying must land inside needle off column 0: idx={head_idx}, start={start}"
    );

    // Every wrapped row of the URL resolves to the whole URL.
    let clicks = [
        (inner.x + inner.width - 3, head_row),
        (inner.x + 5, head_row + 1),
        (inner.x + 1, head_row + 2),
    ];
    for (col, row) in clicks {
        let (text, idx) = pane.line_text_at(col, row).expect("inside the pane");
        assert_eq!(
            crate::port_detect::url_at(&text, idx).as_deref(),
            Some(url.as_str()),
            "click at ({col}, {row}) on {text:?}"
        );
    }
    // The row after it does not wrap into anything.
    let (text, idx) = pane.line_text_at(inner.x + 1, head_row + 3).unwrap();
    assert!(text.starts_with("next line"), "{text:?}");
    assert_eq!(idx, 1);
    assert!(crate::port_detect::url_at(&text, idx).is_none());
}

/// Terminal `mouse_open_link_at_click` bindings ignore an unrelated non-text
/// view in the editor: misses report `"No link there"` (not the editor's view)
/// and OSC 8 hits still reach the terminal link handler.
#[test]
fn terminal_link_binding_ignores_editor_non_text_view_on_hit_and_miss() {
    let tmp = tempfile::tempdir().unwrap();
    let bin = tmp.path().join("a.bin");
    std::fs::write(&bin, [0u8, 1, 2, 3, 4, 5, 6, 7]).unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.keymap = crate::keymap::Keymap::from_json(
        r#"[{"key": "ctrl+click", "command": "mouse_open_link_at_click", "when": "terminal"}]"#,
    );
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
    term.draw(|f| app.render(f)).unwrap();

    app.editor.hex = Some(crate::hex::HexView::open(&bin).unwrap());
    assert!(
        app.editor.has_non_text_view(),
        "precondition: non-text view"
    );

    // Plain line, a decoy OSC 8 link, and the target OSC 8 link (#397).
    app.terminals[0].feed_bytes_for_test(
        b"\r\njust some words\r\n\
          \x1b]8;;mailto:decoy@example.com\x1b\\decoy\x1b]8;;\x1b\\\r\n\
          \x1b]8;;mailto:t@example.com\x1b\\link\x1b]8;;\x1b\\\r\n",
    );
    term.draw(|f| app.render(f)).unwrap();

    // Miss on plain terminal text must not blame the editor's hex view.
    let (miss_col, miss_row) =
        cell_carrying(&app.terminals[0], "just some words").expect("plain row present");
    assert!(
        app.terminals[0]
            .hyperlink_at_screen(miss_col, miss_row)
            .is_none()
    );
    assert_eq!(app.terminal_at_pos(miss_col, miss_row), Some(0));
    app.focus_pane(Pane::Terminal);
    let mut ev = mouse(MouseEventKind::Down(MouseButton::Left), miss_col, miss_row);
    ev.modifiers = KeyModifiers::CONTROL;
    app.handle_mouse(ev);
    assert_eq!(
        app.status, "No link there",
        "terminal miss must not blame an unsearched editor view"
    );

    // Hit on a non-web OSC 8 link reaches the terminal handler inertly.
    let (link_col, link_row) =
        cell_with_link(&app.terminals[0], "mailto:t@example.com").expect("target link present");
    app.status.clear();
    let mut ev = mouse(MouseEventKind::Down(MouseButton::Left), link_col, link_row);
    ev.modifiers = KeyModifiers::CONTROL;
    app.handle_mouse(ev);
    assert_eq!(
        app.status, "Refused to open non-web link: mailto:t@example.com",
        "terminal link binding must not be refused for an editor-side hex view"
    );
}

/// Over a mouse-tracking child, a bound wheel defers to the child while holding
/// Shift takes the pointer back so `ctrl+shift+click` fires.
#[test]
fn mouse_tracking_child_blocks_bound_wheel_and_yields_to_shift() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.focus_pane(Pane::Terminal);
    app.keymap = crate::keymap::Keymap::from_json(
        r#"[
            {"key": "ctrl+wheel_up", "command": "quick_open", "when": "terminal"},
            {"key": "ctrl+shift+click", "command": "quick_open", "when": "terminal"}
        ]"#,
    );
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    app.terminals[0].feed_bytes_for_test(b"\x1b[?1000h");
    term.draw(|f| app.render(f)).unwrap();
    assert!(app.terminals[0].mouse_reporting());

    let area = app.terminals[0].last_area;
    let (col, row) = (area.x + 2, area.y + 1);
    assert!(app.terminals[0].cell_at(col, row).is_some());

    let mut wheel_ev = mouse(MouseEventKind::ScrollUp, col, row);
    wheel_ev.modifiers = KeyModifiers::CONTROL;
    app.handle_mouse(wheel_ev);
    assert!(
        app.file_finder.is_none(),
        "bound wheel must defer to a mouse-tracking child"
    );

    let mut shifted = mouse(MouseEventKind::Down(MouseButton::Left), col, row);
    shifted.modifiers = KeyModifiers::CONTROL | KeyModifiers::SHIFT;
    app.handle_mouse(shifted);
    assert!(
        app.file_finder.is_some(),
        "Shift takes the pointer back and fires ctrl+shift+click"
    );
}

/// #397 & #474: the `ctrl+double_click` prefix swallow guard reads the clicked
/// pane (not merely the active pane) and defers to the built-in link handler
/// over a mouse-tracking child too.
#[test]
fn double_click_prefix_swallow_guard_defers_for_clicked_pane_and_tracking_child() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.focus_pane(Pane::Terminal);
    app.keymap = crate::keymap::Keymap::from_json(
        r#"[{"key": "ctrl+double_click", "command": "toggle_word_wrap", "when": "terminal"}]"#,
    );
    app.split_terminal().unwrap();
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    assert_eq!(app.terminals.len(), 2);

    // Phase 1: link in pane 0 while pane 1 is active -> prefix defers to clicked pane 0.
    app.terminals[0].feed_bytes_for_test(
        b"\x1b]8;;mailto:decoy@example.com\x1b\\decoy\x1b]8;;\x1b\\\r\n\
          \x1b]8;;mailto:split@example.com\x1b\\split-link\x1b]8;;\x1b\\\r\n",
    );
    app.active_terminal = 1;
    term.draw(|f| app.render(f)).unwrap();
    let (col0, row0) =
        cell_with_link(&app.terminals[0], "mailto:split@example.com").expect("pane 0 link");
    assert_eq!(app.active_terminal, 1);
    let mut ctrl = mouse(MouseEventKind::Down(MouseButton::Left), col0, row0);
    ctrl.modifiers = KeyModifiers::CONTROL;
    app.handle_mouse(ctrl);
    assert_eq!(
        app.status, "Refused to open non-web link: mailto:split@example.com",
        "prefix click must check the clicked pane, not the active pane"
    );

    // Phase 2: link over a mouse-tracking child in pane 1 -> prefix defers to built-in.
    app.terminals[1].feed_bytes_for_test(b"a prompt got here first\r\n");
    app.terminals[1].feed_bytes_for_test(
        b"\x1b]8;;mailto:decoy@example.com\x1b\\decoy\x1b]8;;\x1b\\\r\n\
          \x1b]8;;mailto:x@example.com\x1b\\link\x1b]8;;\x1b\\\r\n\
          \x1b[?1000h",
    );
    app.active_terminal = 1;
    app.focus_pane(Pane::Terminal);
    term.draw(|f| app.render(f)).unwrap();
    assert!(app.terminals[1].mouse_reporting());
    let (col1, row1) = cell_with_link(&app.terminals[1], "mailto:x@example.com")
        .expect("pane 1 link under tracker");
    app.status.clear();
    let mut ctrl = mouse(MouseEventKind::Down(MouseButton::Left), col1, row1);
    ctrl.modifiers = KeyModifiers::CONTROL;
    app.handle_mouse(ctrl);
    assert_eq!(
        app.status, "Refused to open non-web link: mailto:x@example.com",
        "double-click prefix over a tracking child must leave the built-in link handler alone"
    );
}

#[test]
fn terminal_decoration_dot_click_is_not_hijacked_by_the_sidebar_splitter() {
    use crossterm::event::{MouseButton, MouseEventKind};
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    // A pane whose script emits the OSC 133 protocol, so a decoration dot
    // lands on its left border.
    let script = "printf '\\033]133;A\\007$ \\033]133;B\\007cmd\\n\\033]133;C\\007out\\n\\033]133;D;0\\007'; sleep 30";
    app.terminals[0] = crate::widgets::terminal::PtyTerminal::new_running(
        "/bin/sh",
        &[String::from("-c"), script.into()],
        tmp.path(),
    )
    .unwrap();
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "the shell to emit a decoration mark",
        || !app.terminals[0].command_decorations().is_empty(),
    );
    let backend = ratatui::backend::TestBackend::new(120, 40);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    term.draw(|frame| app.render(frame)).unwrap();
    let deco = app.terminals[0].command_decorations()[0];
    let pane = app.terminals[0].last_area;
    let inner_y = app.terminals[0].last_inner.y;
    let (col, row) = (pane.x, inner_y + u16::try_from(deco.line).unwrap());
    assert_eq!(
        app.terminals[0].decoration_at_screen(col, row),
        Some(deco),
        "the dot cell must hit-test to the decoration"
    );
    // The regression: a lone pane's left border sits exactly in the sidebar
    // splitter's two-column grab zone, which used to swallow the click as a
    // resize drag before the decoration handler could see it.
    let x = app
        .sidebar_splitter_x
        .expect("sidebar shown, so the splitter seam exists");
    assert!(
        col == x || col == x.saturating_sub(1),
        "the dot column ({col}) must lie in the splitter grab zone ({x})"
    );
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), col, row));
    assert!(
        !matches!(app.gesture, Some(Gesture::Splitter(_))),
        "pressing a decoration dot must not start a sidebar resize"
    );
    assert!(
        app.context_menu.is_some(),
        "pressing a decoration dot must open the command's action menu"
    );
}

/// VS Code and iTerm2 on macOS reserve Cmd+F for terminal find and let
/// Ctrl+F through to the child — it is a control byte programs bind
/// (vim's page-forward, the shell's emacs forward-char). Stealing both
/// chords left no way to send 0x06 to a pane at all. Linux keeps Ctrl+F
/// opening find, the VS Code default there.
#[cfg(target_os = "macos")]
#[test]
fn ctrl_f_reaches_the_terminal_child_on_macos() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.focus_pane(Pane::Terminal);
    app.handle_terminal_key(key(KeyCode::Char('f'), KeyModifiers::CONTROL));
    assert!(
        app.terminal_find.is_none(),
        "Ctrl+F must not open find on macOS"
    );
    let written = app.terminals[0].written_bytes_for_test();
    assert!(
        written.ends_with(&[0x06]),
        "Ctrl+F must be encoded to the child, wrote {written:?}"
    );
}

/// Run Terminal: Run Selected Text in Active Terminal the way the palette
/// does, and return what the active pane was sent.
fn run_selected_text(app: &mut App) -> String {
    let cmd = crate::widgets::command_palette::Command::from_id("run_selected_text")
        .expect("there is a Run Selected Text command");
    let before = app.terminals[app.active_terminal]
        .written_bytes_for_test()
        .len();
    app.run_command(cmd);
    let written = app.terminals[app.active_terminal].written_bytes_for_test();
    String::from_utf8_lossy(&written[before..]).into_owned()
}

/// What a pane was sent, without bracketed-paste marks: the test pane's
/// shell turns bracketed paste on by itself, at a time the test can't pin.
fn unbracketed(sent: &str) -> String {
    sent.replace("\x1b[200~", "").replace("\x1b[201~", "")
}

/// #1274 & #1292: Run Selected Text sends the selection + Enter while keeping
/// focus in the editor, skips the multiline paste confirmation even when always
/// on, brackets the block when the pane enabled bracketed paste (Enter outside),
/// steps over blank lines with no selection, and sends nothing for a blank line.
#[test]
fn run_selected_text_sends_selection_line_brackets_and_skips_confirm() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(
        tmp.path(),
        "explore.py",
        "import csv\nrows = [1, 2]\n\n\ntotal = sum(rows)\nprint(total)\n",
    );

    // Selection + Enter, skipping multiline confirm even with warning Always on.
    app.multiline_paste_warning = crate::prefs::MultilinePasteWarning::Always;
    app.editor.selection = Some(crate::widgets::editor::EditorSelection {
        anchor: (4, 0),
        head: (5, 12),
    });
    assert_eq!(
        unbracketed(&run_selected_text(&mut app)),
        "total = sum(rows)\nprint(total)\r"
    );
    assert!(app.pending_terminal_paste.is_none(), "nothing held");
    assert!(app.focus == Pane::Editor, "focus stays in the editor");
    assert!(app.show_terminal, "the terminal is shown");

    // With bracketed paste enabled, multi-line block is wrapped and Enter follows outside.
    app.terminals[app.active_terminal].feed_bytes_for_test(b"\x1b[?2004h");
    app.editor.selection = Some(crate::widgets::editor::EditorSelection {
        anchor: (4, 0),
        head: (5, 12),
    });
    assert_eq!(
        run_selected_text(&mut app),
        "\x1b[200~total = sum(rows)\nprint(total)\x1b[201~\r"
    );

    // Without a selection, sends the caret's line and steps over blank lines.
    app.editor.selection = None;
    app.editor.cursor_row = 1;
    assert_eq!(unbracketed(&run_selected_text(&mut app)), "rows = [1, 2]\r");
    assert_eq!(app.editor.cursor_row, 4, "blank lines are stepped over");
    assert_eq!(
        unbracketed(&run_selected_text(&mut app)),
        "total = sum(rows)\r"
    );

    // Blank line and past-EOF cursor send nothing, not even a bare Enter.
    app.editor.cursor_row = 2;
    assert!(app.editor.lines[2].is_empty());
    assert_eq!(unbracketed(&run_selected_text(&mut app)), "");
    app.editor.cursor_row = 6;
    assert_eq!(unbracketed(&run_selected_text(&mut app)), "");
}

#[test]
fn cmd_opt_up_parks_the_previous_prompt_mark_at_the_viewport_top() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    // Swap in a pane that emits an OSC 133 prompt mark and then scrolls it
    // into history with filler output.
    let script = "printf '\\033]133;A\\007PROMPT\\n'; i=0; while [ $i -lt 40 ]; do echo filler-$i; i=$((i+1)); done";
    app.terminals[0] = crate::widgets::terminal::PtyTerminal::new_running(
        "/bin/sh",
        &[String::from("-c"), script.into()],
        tmp.path(),
    )
    .unwrap();
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "the prompt mark, the filler output and the exit footer",
        || {
            // The pane prints `[Process exited]` once the script ends: wait
            // for it, so no output lands while the keys are pressed and the
            // view read (#2726).
            let (lines, _) = app.terminals[0].grid_lines();
            !app.terminals[0].prompt_lines().is_empty()
                && lines.iter().any(|l| l.contains("filler-39"))
                && lines.iter().any(|l| l.contains("[Process exited]"))
        },
    );
    app.focus_pane(Pane::Terminal);
    assert_eq!(
        app.terminal().viewport_top_line(),
        0,
        "starts at the live bottom"
    );

    app.handle_terminal_key(key(KeyCode::Up, KeyModifiers::SUPER | KeyModifiers::ALT));
    let mark = app.terminal().prompt_lines()[0];
    assert!(mark < 0, "the mark scrolled into history");
    assert_eq!(
        app.terminal().viewport_top_line(),
        mark,
        "Cmd+Opt+Up must park the previous prompt mark at the viewport top"
    );

    // Only one mark: jumping forward finds nothing past it.
    app.handle_terminal_key(key(KeyCode::Down, KeyModifiers::SUPER | KeyModifiers::ALT));
    assert!(
        app.status.contains("No next command"),
        "status was: {}",
        app.status
    );
}

/// #2726: Cmd+Opt+Down works out its jump from the marks and the view as
/// they stand at one moment. It read them one after the other, so a line
/// printed in between (a build still running) moved the view but not the
/// marks already read: the mark at the view's top then looked like a next
/// one, the key said nothing and parked the view lines below the mark.
#[test]
fn cmd_opt_down_at_the_last_mark_stays_put_while_output_streams() {
    use alacritty_terminal::vte::ansi::{Processor, StdSyncHandler};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

    /// Lines the writer may print in all, well inside the 5,000-line
    /// scrollback, so the mark never rotates out of history.
    const STREAMED_MAX: usize = 2000;
    const PRESSES: usize = 50;

    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    // A pane whose program prints nothing: every line is the test's own.
    app.terminals[0] = crate::widgets::terminal::PtyTerminal::new_running(
        "/bin/sleep",
        &[String::from("60")],
        tmp.path(),
    )
    .unwrap();
    let grid = app.terminals[0].grid_lock_for_test();
    let paint = |bytes: &[u8]| Processor::<StdSyncHandler>::new().advance(&mut *grid.lock(), bytes);
    app.terminals[0].push_mark_for_test(crate::shell_integration::OscEvent::PromptStart, 0);
    paint(b"PROMPT\r\n");
    for i in 0..40 {
        paint(format!("filler-{i}\r\n").as_bytes());
    }
    app.focus_pane(Pane::Terminal);
    // Park the view's top on the only mark while nothing prints.
    app.handle_terminal_key(key(KeyCode::Up, KeyModifiers::SUPER | KeyModifiers::ALT));
    let mark = app.terminal().prompt_lines()[0];
    assert!(mark < 0, "the mark scrolled into history");
    assert_eq!(app.terminal().viewport_top_line(), mark);

    // A writer that prints line after line while armed. The pane's lock
    // serves waiters in turn, so a press that lets go of it part-way lets
    // the writer's next line in before it looks again.
    let armed = Arc::new(AtomicBool::new(false));
    let idle = Arc::new(AtomicBool::new(true));
    let stop = Arc::new(AtomicBool::new(false));
    let writer = {
        let (grid, armed, idle, stop) = (grid.clone(), armed.clone(), idle.clone(), stop.clone());
        std::thread::spawn(move || {
            let mut p = Processor::<StdSyncHandler>::new();
            let mut n = 0;
            while !stop.load(SeqCst) {
                if armed.load(SeqCst) && n < STREAMED_MAX {
                    p.advance(&mut *grid.lock(), format!("streamed-{n}\r\n").as_bytes());
                    n += 1;
                } else {
                    idle.store(true, SeqCst);
                    std::thread::yield_now();
                }
            }
        })
    };

    let mut failure = None;
    for press in 0..PRESSES {
        app.status.clear();
        armed.store(true, SeqCst);
        app.handle_terminal_key(key(KeyCode::Down, KeyModifiers::SUPER | KeyModifiers::ALT));
        // Quiet the writer before looking, so the checks see one moment.
        armed.store(false, SeqCst);
        idle.store(false, SeqCst);
        while !idle.load(SeqCst) {
            std::thread::yield_now();
        }
        let mark = app.terminal().prompt_lines()[0];
        let top = app.terminal().viewport_top_line();
        if !app.status.contains("No next command") || top != mark {
            failure = Some(format!(
                "press {press}: status {:?}, view top {top}, mark {mark}",
                app.status
            ));
            break;
        }
    }
    stop.store(true, SeqCst);
    writer.join().unwrap();
    if let Some(failure) = failure {
        panic!("Cmd+Opt+Down at the last mark must say so and stay put: {failure}");
    }
}

/// `Ctrl+Shift+Space` quick-select labels URLs & hashes (cheapest label bottom-
/// most), paints black-on-gold hints on screen, cancels on Esc, and copies on
/// label commit.
#[test]
fn ctrl_shift_space_quick_select_labels_paints_and_commits() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let script = "echo see-https://example.com/quick; echo sha de40bdf12ab34; sleep 60";
    app.terminals[0] = crate::widgets::terminal::PtyTerminal::new_running(
        "/bin/sh",
        &[String::from("-c"), String::from(script)],
        tmp.path(),
    )
    .unwrap();
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "the hash on its own echoed row as well as in the run-label header",
        || {
            app.terminals[0]
                .grid_lines()
                .0
                .iter()
                .filter(|l| l.contains("de40bdf12ab34"))
                .count()
                >= 2
        },
    );
    app.focus_pane(Pane::Terminal);
    assert!(app.terminal_quick_select.is_none(), "starts off");
    // Render before opening quick-select so hints match the reflowed geometry.
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 50)).unwrap();
    term.draw(|f| app.render(f)).unwrap();

    app.handle_terminal_key(key(
        KeyCode::Char(' '),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ));
    let state = app
        .terminal_quick_select
        .as_ref()
        .expect("Ctrl+Shift+Space must enter quick-select");
    assert!(
        state
            .hints
            .iter()
            .any(|h| h.text == "https://example.com/quick"),
        "the URL must be labelled"
    );
    let sha = state.hints.last().expect("hints must not be empty");
    assert_eq!(
        (sha.text.as_str(), sha.label.as_str()),
        ("de40bdf12ab34", "a"),
        "the bottom-most match gets the cheapest label"
    );

    // Quick-select paints black-on-gold hint labels on screen.
    term.draw(|f| app.render(f)).unwrap();
    let buf = term.backend().buffer();
    let gold = Color::Rgb(0xff, 0xd7, 0x4a);
    let label_cell = (0..buf.area.height)
        .flat_map(|y| (0..buf.area.width).map(move |x| (x, y)))
        .find(|&(x, y)| buf[(x, y)].bg == gold && buf[(x, y)].fg == Color::Black);
    assert!(
        label_cell.is_some(),
        "a quick-select label must paint black-on-gold somewhere in the pane"
    );

    // Esc cancels cleanly.
    app.handle_terminal_key(key(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.terminal_quick_select.is_none(), "Esc must cancel");

    // Re-enter and commit the SHA's label: copies and closes.
    app.handle_terminal_key(key(
        KeyCode::Char(' '),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ));
    let label = app
        .terminal_quick_select
        .as_ref()
        .unwrap()
        .hints
        .iter()
        .find(|h| h.text == "de40bdf12ab34")
        .unwrap()
        .label
        .clone();
    for c in label.chars() {
        app.handle_terminal_key(key(KeyCode::Char(c), KeyModifiers::NONE));
    }
    assert!(app.terminal_quick_select.is_none());
    assert!(
        app.status.contains("Copied"),
        "commit must report the copy, status was: {}",
        app.status
    );
}

/// Shift+PageUp/Home/End navigate primary scrollback and snap back to live
/// bottom, while in the alternate screen Shift+End passes through to the child.
#[test]
fn shift_scrollback_keys_page_history_and_pass_through_on_alt_screen() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let mut feed = Vec::new();
    for i in 0..80 {
        feed.extend_from_slice(format!("page-{i}\r\n").as_bytes());
    }
    app.terminals[0].feed_bytes_for_test(&feed);
    app.focus_pane(Pane::Terminal);
    let at_bottom = app.terminal().viewport_top_line();

    app.handle_terminal_key(key(KeyCode::PageUp, KeyModifiers::SHIFT));
    let paged = app.terminal().viewport_top_line();
    assert!(paged < at_bottom, "Shift+PageUp scrolls into history");

    app.handle_terminal_key(key(KeyCode::Home, KeyModifiers::SHIFT));
    let top = app.terminal().viewport_top_line();
    assert!(top < paged, "Shift+Home jumps to oldest line");

    app.handle_terminal_key(key(KeyCode::End, KeyModifiers::SHIFT));
    assert_eq!(app.terminal().viewport_top_line(), at_bottom);

    // In the alternate screen, Shift+End is encoded to the child program.
    app.terminals[0].feed_bytes_for_test(b"\x1b[?1049h");
    let before = app.terminals[0].written_bytes_for_test().len();
    app.handle_terminal_key(key(KeyCode::End, KeyModifiers::SHIFT));
    let expected = key_to_bytes(
        key(KeyCode::End, KeyModifiers::SHIFT),
        app.terminals[0].app_cursor_keys(),
    );
    assert!(!expected.is_empty());
    let written = app.terminals[0].written_bytes_for_test();
    assert!(
        written[before..].ends_with(&expected),
        "Shift+End must reach the alt-screen program, wrote {:?}",
        &written[before..]
    );
}

/// Terminal inline image overlay: `cell_pixel_of` requires non-zero pixel and
/// cell counts; an OSC 1337 image hides when scrolled off, anchors inside the
/// pane when scrolled into view, yields to an overlapping context menu, and
/// arms the clear latch when hidden after display.
#[test]
fn pane_inline_image_overlay_scroll_clear_and_context_menu_suppression() {
    use base64::Engine;
    assert_eq!(cell_pixel_of(100, 40, 800, 640), Some((8, 16)));
    assert_eq!(cell_pixel_of(100, 40, 0, 0), None);
    assert_eq!(cell_pixel_of(0, 40, 800, 640), None);

    let mut png_buf = Vec::new();
    image::RgbaImage::from_pixel(1, 1, image::Rgba([255, 0, 0, 255]))
        .write_to(
            &mut std::io::Cursor::new(&mut png_buf),
            image::ImageFormat::Png,
        )
        .expect("encode test png");
    let b64 = base64::engine::general_purpose::STANDARD.encode(&png_buf);
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.inline_protocol = crate::iterm2_inline::InlineImageProtocol::ITerm2;
    app.cell_pixel = Some((10, 20));
    let script = format!(
        "printf '\\033]1337;File=inline=1:{b64}\\007\\n'; i=0; while [ $i -lt 80 ]; do echo fill-$i; i=$((i+1)); done; sleep 60"
    );
    app.terminals[0] = crate::widgets::terminal::PtyTerminal::new_running(
        "/bin/sh",
        &[String::from("-c"), script],
        tmp.path(),
    )
    .unwrap();
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "the image and its filler",
        || {
            !app.terminals[0].pane_images().is_empty()
                && app.terminals[0]
                    .grid_lines()
                    .0
                    .iter()
                    .any(|l| l.contains("fill-79"))
        },
    );
    app.focus_pane(Pane::Terminal);
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 50)).unwrap();

    // At the live bottom the anchor sits in scrollback: no overlay.
    term.draw(|f| app.render(f)).unwrap();
    assert!(app.terminal_image_payload().is_none());

    // Scrolling to the top brings the anchor into view inside the pane.
    app.terminal_mut().scroll_to_top();
    term.draw(|f| app.render(f)).unwrap();
    let (osc, layout) = app
        .terminal_image_payload()
        .expect("a visible anchor must produce an overlay payload");
    assert!(osc.contains("1337;File=inline=1"));
    let inner = app.terminal().last_inner;
    assert_eq!(layout.pane, 0);
    assert!(layout.cell_y >= inner.y && layout.cell_y < inner.y + inner.height);
    assert!(layout.cell_w >= 1 && layout.cell_h >= 1);
    let origin = (layout.cell_x, layout.cell_y);

    // An open right-click menu over the picture suppresses the iTerm2 overlay.
    app.context_menu = Some(ContextMenu {
        crumb: None,
        scroll: Default::default(),
        submenu_scroll: Default::default(),
        look: MenuLook::Panel,
        keyed: true,
        origin,
        items: vec![
            MenuEntry::Item {
                label: String::from("Rename Terminal"),
                action: MenuAction::RenameTerminal(0),
            },
            MenuEntry::Item {
                label: String::from("Clear"),
                action: MenuAction::ClearTerminal(0),
            },
        ],
        selected: 0,
        open_submenu: None,
        submenu_selected: 0,
        target_dir: PathBuf::new(),
    });
    app.update_terminal_image_overlay();
    assert!(
        app.terminal_image_payload().is_none(),
        "context menu must win over the inline picture while open"
    );

    // Closing the menu restores the overlay; snapping to live bottom hides it and arms clear.
    app.context_menu = None;
    term.draw(|f| app.render(f)).unwrap();
    assert!(app.terminal_image_payload().is_some());
    app.mark_terminal_image_displayed();
    app.terminal_mut().reset_scrollback();
    term.draw(|f| app.render(f)).unwrap();
    assert!(app.terminal_image_payload().is_none());
    assert!(
        app.consume_terminal_image_clear(),
        "hiding a displayed picture must arm the clear latch"
    );
}

/// `Cmd+K I` paints the broadcast confirm modal, enables broadcasting with `⇶`
/// pills on Enter, fans typed input out to every pane, excludes the active pane
/// via `Cmd+K Shift+I`, and auto-disables when only one pane remains.
#[test]
fn cmd_k_i_broadcasts_input_to_every_pane_with_confirm_and_auto_off() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let mk = || {
        crate::widgets::terminal::PtyTerminal::new_running(
            "/bin/sh",
            &[
                String::from("-c"),
                String::from("read x; echo got-$x; sleep 30"),
            ],
            tmp.path(),
        )
        .unwrap()
    };
    app.terminals[0] = mk();
    app.terminals.push(mk());
    app.active_terminal = 0;
    app.focus_pane(Pane::Terminal);
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 50)).unwrap();

    // Cmd+K I opens and renders the confirm modal before enabling broadcast.
    assert!(app.handle_cmd_k_chord(key(KeyCode::Char('i'), KeyModifiers::NONE)));
    assert!(app.pending_broadcast_enable);
    assert!(!app.broadcast_input);
    term.draw(|f| app.render(f)).unwrap();
    assert!(
        screen_char_rows(&term)
            .iter()
            .any(|r| r.contains("BROADCAST INPUT TO ALL PANES?")),
        "the confirm modal must be painted while pending"
    );
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(app.broadcast_input, "Enter must confirm");
    assert!(!app.pending_broadcast_enable);
    term.draw(|f| app.render(f)).unwrap();
    let marks: usize = screen_char_rows(&term)
        .iter()
        .map(|r| r.matches('\u{21f6}').count())
        .sum();
    assert_eq!(marks, 2, "both receiving panes must wear the ⇶ pill");

    // Typed keys now reach every pane.
    for c in ['h', 'i'] {
        app.handle_terminal_key(key(KeyCode::Char(c), KeyModifiers::NONE));
    }
    app.handle_terminal_key(key(KeyCode::Enter, KeyModifiers::NONE));
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "the broadcast input to reach every pane",
        || {
            app.terminals
                .iter()
                .all(|t| t.grid_lines().0.iter().any(|l| l.contains("got-hi")))
        },
    );

    // Cmd+K Shift+I excludes the active pane; closing to one pane disables broadcast.
    assert!(app.handle_cmd_k_chord(key(KeyCode::Char('I'), KeyModifiers::SHIFT)));
    assert!(app.terminals[0].broadcast_excluded);
    assert!(app.close_active_terminal());
    assert!(
        !app.broadcast_input,
        "broadcast must switch off when only one pane remains"
    );
}

/// #1107: Broadcast input must never deliver keystrokes or pastes into hidden
/// terminal panes (collapsed strips or panes hidden behind a maximized pane),
/// and the confirm/status counts must match the visible receiving panes.
#[test]
fn broadcast_input_skips_collapsed_and_maximized_hidden_panes() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let mk = || {
        crate::widgets::terminal::PtyTerminal::new_running(
            "/bin/sh",
            &[
                String::from("-c"),
                String::from("while IFS= read -r line; do echo got-$line; done"),
            ],
            tmp.path(),
        )
        .unwrap()
    };
    app.terminals[0] = mk();
    app.terminals.push(mk());
    app.terminals.push(mk());
    app.active_terminal = 0;
    app.focus_pane(Pane::Terminal);

    // Collapse pane 2: only panes 0 and 1 are visible.
    app.terminals[2].collapsed = true;
    assert_eq!(app.broadcast_target_count(), 2);

    // Enable broadcast input: confirm succeeds for the 2 visible panes.
    app.toggle_broadcast_input();
    assert!(app.pending_broadcast_enable);
    app.confirm_pending_broadcast();
    assert!(app.broadcast_input);
    assert!(
        app.status.contains("2 panes"),
        "expected visible pane count in status, got: {}",
        app.status
    );
    assert!(app.pane_receives_broadcast(0, 0));
    assert!(app.pane_receives_broadcast(1, 0));
    assert!(
        !app.pane_receives_broadcast(2, 0),
        "collapsed pane must not receive broadcast"
    );

    // Keystrokes and pastes reach panes 0 and 1, never collapsed pane 2.
    for c in ['o', 'k'] {
        app.handle_terminal_key(key(KeyCode::Char(c), KeyModifiers::NONE));
    }
    app.handle_terminal_key(key(KeyCode::Enter, KeyModifiers::NONE));
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "visible panes to receive broadcast keystrokes",
        || {
            app.terminals[0]
                .grid_lines()
                .0
                .iter()
                .any(|l| l.contains("got-ok"))
                && app.terminals[1]
                    .grid_lines()
                    .0
                    .iter()
                    .any(|l| l.contains("got-ok"))
        },
    );
    assert!(
        !app.terminals[2]
            .grid_lines()
            .0
            .iter()
            .any(|l| l.contains("got-ok")),
        "collapsed pane 2 must not receive broadcast keystrokes"
    );

    // Maximize pane 0: panes 1 and 2 are hidden behind it, so neither receives
    // broadcast keystrokes or pastes.
    app.terminal_pane_maximized = true;
    assert_eq!(app.broadcast_target_count(), 1);
    assert!(app.pane_receives_broadcast(0, 0));
    assert!(!app.pane_receives_broadcast(1, 0));
    assert!(!app.pane_receives_broadcast(2, 0));

    app.paste_terminal_input_now(b"maxonly\n");
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "maximized active pane to receive paste",
        || {
            app.terminals[0]
                .grid_lines()
                .0
                .iter()
                .any(|l| l.contains("got-maxonly"))
        },
    );
    assert!(
        !app.terminals[1]
            .grid_lines()
            .0
            .iter()
            .any(|l| l.contains("got-maxonly")),
        "pane hidden behind maximized pane must not receive broadcast paste"
    );
    assert!(
        !app.terminals[2]
            .grid_lines()
            .0
            .iter()
            .any(|l| l.contains("got-maxonly")),
        "collapsed pane must not receive broadcast paste"
    );

    // Turning off broadcast and trying to re-enable while maximized is refused
    // because fewer than two panes are visible.
    app.toggle_broadcast_input();
    assert!(!app.broadcast_input);
    app.toggle_broadcast_input();
    assert!(
        !app.pending_broadcast_enable,
        "broadcast enable must be refused when only one pane is visible"
    );
    assert!(app.status.contains("two visible terminal panes"));
}

/// Bracketed paste while the terminal is focused never leaks into the open
/// editor-find bar or Search sidebar, inserts at the caret when the terminal
/// find bar is open, and fills a modal `InputPrompt` when one is open.
#[test]
fn paste_routing_while_terminal_focused_respects_active_bar_and_prompt() {
    let mut app = editor_app_with_lines(&["alpha beta", "alpha gamma"]);

    // Open editor Find bar, then focus Terminal -> paste must not touch editor_find.
    app.handle_key(key(KeyCode::Char('f'), KeyModifiers::SUPER))
        .unwrap();
    assert!(app.editor_find.is_some());
    let query_before = app
        .editor_find
        .as_ref()
        .map(|s| s.query.clone())
        .unwrap_or_default();
    app.focus_pane(Pane::Terminal);
    app.handle_paste("ls -la");
    assert_eq!(
        app.editor_find.as_ref().map(|s| s.query.clone()),
        Some(query_before),
        "paste must not leak into editor Find when terminal is focused"
    );
    assert!(matches!(app.focus, Pane::Terminal));
    app.editor_find = None;

    // Visible Search sidebar -> paste while terminal focused must not leak into search box.
    app.set_sidebar_view(SidebarView::Search);
    app.search.query = String::from("hello");
    app.search.clear_selection();
    app.focus_pane(Pane::Terminal);
    app.handle_paste("machi");
    assert_eq!(app.search.query, "hello");
    assert!(matches!(app.focus, Pane::Terminal));

    // Open terminal find bar -> paste lands at the caret.
    app.open_terminal_find();
    app.terminal_find_set_query(String::from("ac"));
    app.terminal_find.as_mut().unwrap().set_caret(1);
    app.handle_paste("b\n");
    let find = app.terminal_find.as_ref().unwrap();
    assert_eq!(find.query, "abc");
    assert_eq!(find.caret(), 2, "caret stays after what was pasted");
    app.terminal_find = None;

    // Open modal InputPrompt -> paste fills the prompt rather than leaking to terminal.
    app.input_prompt = Some(crate::widgets::input_prompt::InputPrompt::new(
        crate::widgets::input_prompt::InputPurpose::McpArg {
            command_id: String::from("fetch.url"),
        },
        "Web: Fetch URL as Markdown",
        "URL to fetch",
    ));
    app.handle_paste("https://example.com/x");
    assert_eq!(
        app.input_prompt.as_ref().unwrap().value,
        "https://example.com/x"
    );
}

/// `key_to_bytes` encodes normal, modified, UTF-8, function, unknown, and
/// DECCKM (application cursor mode SS3) key events accurately.
#[test]
fn key_to_bytes_encodes_normal_modified_and_app_cursor_keys() {
    let cases: &[(&str, KeyCode, KeyModifiers, bool, &[u8])] = &[
        // Normal cursor & editing keys
        ("up", KeyCode::Up, KeyModifiers::NONE, false, b"\x1b[A"),
        ("down", KeyCode::Down, KeyModifiers::NONE, false, b"\x1b[B"),
        (
            "right",
            KeyCode::Right,
            KeyModifiers::NONE,
            false,
            b"\x1b[C",
        ),
        ("left", KeyCode::Left, KeyModifiers::NONE, false, b"\x1b[D"),
        ("enter", KeyCode::Enter, KeyModifiers::NONE, false, b"\r"),
        ("tab", KeyCode::Tab, KeyModifiers::NONE, false, b"\t"),
        (
            "backspace",
            KeyCode::Backspace,
            KeyModifiers::NONE,
            false,
            b"\x7f",
        ),
        // DECCKM on: cursor keys & Home/End switch to SS3; others stay CSI/normal
        (
            "decckm up",
            KeyCode::Up,
            KeyModifiers::NONE,
            true,
            b"\x1bOA",
        ),
        (
            "decckm down",
            KeyCode::Down,
            KeyModifiers::NONE,
            true,
            b"\x1bOB",
        ),
        (
            "decckm right",
            KeyCode::Right,
            KeyModifiers::NONE,
            true,
            b"\x1bOC",
        ),
        (
            "decckm left",
            KeyCode::Left,
            KeyModifiers::NONE,
            true,
            b"\x1bOD",
        ),
        (
            "decckm home",
            KeyCode::Home,
            KeyModifiers::NONE,
            true,
            b"\x1bOH",
        ),
        (
            "decckm end",
            KeyCode::End,
            KeyModifiers::NONE,
            true,
            b"\x1bOF",
        ),
        (
            "decckm pageup unchanged",
            KeyCode::PageUp,
            KeyModifiers::NONE,
            true,
            b"\x1b[5~",
        ),
        (
            "decckm enter unchanged",
            KeyCode::Enter,
            KeyModifiers::NONE,
            true,
            b"\r",
        ),
        // Control & Alt combinations
        (
            "ctrl+a",
            KeyCode::Char('a'),
            KeyModifiers::CONTROL,
            false,
            b"\x01",
        ),
        (
            "ctrl+c",
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
            false,
            b"\x03",
        ),
        (
            "ctrl+z",
            KeyCode::Char('z'),
            KeyModifiers::CONTROL,
            false,
            b"\x1a",
        ),
        (
            "ctrl+space",
            KeyCode::Char(' '),
            KeyModifiers::CONTROL,
            false,
            b"\x00",
        ),
        (
            "ctrl+/",
            KeyCode::Char('/'),
            KeyModifiers::CONTROL,
            false,
            b"\x1f",
        ),
        (
            "alt+x",
            KeyCode::Char('x'),
            KeyModifiers::ALT,
            false,
            b"\x1bx",
        ),
        (
            "alt+backspace",
            KeyCode::Backspace,
            KeyModifiers::ALT,
            false,
            b"\x1b\x7f",
        ),
        (
            "ctrl+alt+a",
            KeyCode::Char('a'),
            KeyModifiers::CONTROL | KeyModifiers::ALT,
            false,
            b"\x1b\x01",
        ),
        (
            "alt+left readline backward-word",
            KeyCode::Left,
            KeyModifiers::ALT,
            false,
            b"\x1bb",
        ),
        (
            "alt+right readline forward-word",
            KeyCode::Right,
            KeyModifiers::ALT,
            false,
            b"\x1bf",
        ),
        // Modified navigation keys
        (
            "ctrl+left",
            KeyCode::Left,
            KeyModifiers::CONTROL,
            false,
            b"\x1b[1;5D",
        ),
        (
            "shift+right",
            KeyCode::Right,
            KeyModifiers::SHIFT,
            false,
            b"\x1b[1;2C",
        ),
        (
            "ctrl+home",
            KeyCode::Home,
            KeyModifiers::CONTROL,
            false,
            b"\x1b[1;5H",
        ),
        (
            "ctrl+delete",
            KeyCode::Delete,
            KeyModifiers::CONTROL,
            false,
            b"\x1b[3;5~",
        ),
        // Plain ASCII & UTF-8, function keys, and unknown key
        (
            "plain ascii",
            KeyCode::Char('a'),
            KeyModifiers::NONE,
            false,
            b"a",
        ),
        (
            "plain utf8",
            KeyCode::Char('é'),
            KeyModifiers::NONE,
            false,
            "é".as_bytes(),
        ),
        ("f1", KeyCode::F(1), KeyModifiers::NONE, false, b"\x1bOP"),
        ("f5", KeyCode::F(5), KeyModifiers::NONE, false, b"\x1b[15~"),
        (
            "f12",
            KeyCode::F(12),
            KeyModifiers::NONE,
            false,
            b"\x1b[24~",
        ),
        (
            "unknown capslock",
            KeyCode::CapsLock,
            KeyModifiers::NONE,
            false,
            b"",
        ),
    ];
    for &(label, code, mods, app_cursor, expected) in cases {
        assert_eq!(
            key_to_bytes(key(code, mods), app_cursor),
            expected,
            "{label}"
        );
    }
}

/// Terminal key predicates accept their documented chords and reject shell/editor
/// neighbours (`Ctrl+W`, `Ctrl+C`, `Ctrl+Shift+J`, `Cmd+T`, `Ctrl+K` in shell/vim #843).
#[test]
fn terminal_chord_predicates_and_cmd_k_leader_routing() {
    let ctrl_shift = KeyModifiers::CONTROL | KeyModifiers::SHIFT;
    let cmd_shift = KeyModifiers::SUPER | KeyModifiers::SHIFT;

    for (label, code, mods, want) in [
        (
            "close: Cmd+w",
            KeyCode::Char('w'),
            KeyModifiers::SUPER,
            true,
        ),
        ("close: Ctrl+Shift+w", KeyCode::Char('w'), ctrl_shift, true),
        (
            "close: plain Ctrl+w stays readline",
            KeyCode::Char('w'),
            KeyModifiers::CONTROL,
            false,
        ),
    ] {
        assert_eq!(is_terminal_close_key(key(code, mods)), want, "{label}");
    }

    for (label, code, mods, want) in [
        ("copy: Ctrl+Shift+C", KeyCode::Char('C'), ctrl_shift, true),
        ("copy: Cmd+c", KeyCode::Char('c'), KeyModifiers::SUPER, true),
        (
            "copy: plain Ctrl+c stays SIGINT",
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
            false,
        ),
    ] {
        assert_eq!(is_terminal_copy_key(key(code, mods)), want, "{label}");
    }

    for (label, code, mods, want) in [
        (
            "toggle: Ctrl+j",
            KeyCode::Char('j'),
            KeyModifiers::CONTROL,
            true,
        ),
        (
            "toggle: Ctrl+Shift+J rejected",
            KeyCode::Char('J'),
            ctrl_shift,
            false,
        ),
        (
            "toggle: Ctrl+Shift+j rejected",
            KeyCode::Char('j'),
            ctrl_shift,
            false,
        ),
        (
            "toggle: plain j rejected",
            KeyCode::Char('j'),
            KeyModifiers::NONE,
            false,
        ),
    ] {
        assert_eq!(is_terminal_toggle_key(key(code, mods)), want, "{label}");
    }

    for (label, code, mods, want) in [
        (
            "maximize: Ctrl+Shift+J",
            KeyCode::Char('J'),
            ctrl_shift,
            true,
        ),
        (
            "maximize: Ctrl+Shift+j",
            KeyCode::Char('j'),
            ctrl_shift,
            true,
        ),
        (
            "maximize: plain Ctrl+j rejected",
            KeyCode::Char('j'),
            KeyModifiers::CONTROL,
            false,
        ),
        (
            "maximize: plain Shift+J rejected",
            KeyCode::Char('J'),
            KeyModifiers::SHIFT,
            false,
        ),
        (
            "maximize: Alt blocks",
            KeyCode::Char('J'),
            ctrl_shift | KeyModifiers::ALT,
            false,
        ),
        (
            "maximize: Super blocks",
            KeyCode::Char('J'),
            ctrl_shift | KeyModifiers::SUPER,
            false,
        ),
    ] {
        assert_eq!(is_terminal_maximize_key(key(code, mods)), want, "{label}");
    }

    for (label, code, mods, want) in [
        ("focus: Cmd+Shift+t", KeyCode::Char('t'), cmd_shift, true),
        ("focus: Cmd+Shift+T", KeyCode::Char('T'), cmd_shift, true),
        (
            "focus: Cmd+t is split",
            KeyCode::Char('t'),
            KeyModifiers::SUPER,
            false,
        ),
        (
            "focus: Ctrl+Shift+t is split",
            KeyCode::Char('t'),
            ctrl_shift,
            false,
        ),
        (
            "focus: Cmd+Opt+Shift+t reserved",
            KeyCode::Char('t'),
            cmd_shift | KeyModifiers::ALT,
            false,
        ),
    ] {
        assert_eq!(is_terminal_focus_key(key(code, mods)), want, "{label}");
    }

    // #843: off macOS Ctrl+K leads outside the focused shell and vim editor.
    for (label, macos, in_shell, in_vim, want) in [
        ("non-macOS editor", false, false, false, true),
        ("focused shell keeps Ctrl+K", false, true, false, false),
        ("vim editor keeps kill-line", false, false, true, false),
        ("macOS keeps Ctrl+K kill", true, false, false, false),
    ] {
        assert_eq!(ctrl_k_leads(macos, in_shell, in_vim), want, "{label}");
    }
    let ctrl_k = key(KeyCode::Char('k'), KeyModifiers::CONTROL);
    assert!(is_cmd_k_leader_key(ctrl_k, true));
    assert!(!is_cmd_k_leader_key(ctrl_k, false));
    for ctrl_leads in [false, true] {
        assert!(is_cmd_k_leader_key(
            key(KeyCode::Char('k'), KeyModifiers::SUPER),
            ctrl_leads
        ));
        assert!(!is_cmd_k_leader_key(
            key(KeyCode::Char('K'), ctrl_shift),
            ctrl_leads
        ));
    }
}

/// Tighter regression: a real `App` with a real `PtyTerminal`, a
/// terminal-pane selection, and `App::copy_terminal_selection` must
/// land the text on the macOS system clipboard. Exercises the full
/// wire from PTY bytes → alacritty grid → `selection_text` →
/// `App::copy_where_pasted` → `NSPasteboard.setString:forType:` → what
/// `pbpaste` / `NSPasteboard.stringForType:` returns. A refactor
/// that reintroduces an OSC-52-only path in the terminal copy
/// handler would fail this test even if `copy_where_pasted` itself
/// still resolved to the native path elsewhere.
#[cfg(target_os = "macos")]
#[test]
fn cmd_c_on_terminal_selection_lands_text_on_macos_clipboard() {
    let _g = crate::clipboard::lock_clipboard_for_test();
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    // Render once so `terminal.last_inner` is populated and the
    // `start_selection_at` / `extend_selection_to` chord can map
    // viewport coordinates to cell coordinates the way the live
    // input handler does on a real keystroke.
    let backend = ratatui::backend::TestBackend::new(120, 40);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    app.terminal_mut().focused = true;
    term.draw(|f| app.render(f)).unwrap();

    let probe = format!("croft-terminal-cmdc-{}", std::process::id());
    await_terminal_probe(&mut app, &probe);
    // Re-render to refresh `last_inner` after the grid has grown.
    term.draw(|f| app.render(f)).unwrap();

    let snapshot = app.terminal().visible_text();
    assert!(
        snapshot.contains(&probe),
        "shell must echo the probe within 3s; got:\n{snapshot}"
    );

    let row_idx = snapshot
        .lines()
        .position(|l| l.contains(&probe))
        .expect("probe row must exist");
    let line = snapshot.lines().nth(row_idx).unwrap();
    let col_start = line.find(&probe).unwrap();
    let col_end = col_start + probe.len() - 1;

    let inner = app.terminal().last_inner;
    let screen_y = inner.y + row_idx as u16;
    let screen_x_a = inner.x + col_start as u16;
    let screen_x_b = inner.x + col_end as u16;
    app.terminal_mut().start_selection_at(screen_x_a, screen_y);
    app.terminal_mut().extend_selection_to(screen_x_b, screen_y);
    assert_eq!(
        app.terminal().selection_text(),
        probe,
        "selection_text must reproduce the probe exactly so a Cmd+C copy is byte-faithful"
    );

    app.copy_terminal_selection();
    let got = crate::clipboard::read_string()
        .expect("read_string must surface what copy_terminal_selection just wrote");
    assert_eq!(
        got, probe,
        "after a Cmd+C on a terminal selection, the system clipboard must contain the exact selection text - this is the non-negotiable round-trip the user relies on for every copy out of croft"
    );
}

/// `Ctrl+Shift+J` toggles terminal maximize (forcing visibility and focus),
/// arms a one-shot welcome-image clear only when displayed, re-arms welcome
/// dirty on restore, and cycling focus into the editor (`F6`) also restores it.
#[test]
fn terminal_maximize_toggles_clears_welcome_overlay_and_restores_on_focus_cycle() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let chord = key(
        KeyCode::Char('J'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    );
    assert!(!app.terminal_maximized, "fresh app starts un-maximized");

    // Without a previously displayed welcome image, maximizing arms no clear.
    app.overlays.welcome.set_displayed(false);
    app.handle_key(chord).unwrap();
    assert!(app.terminal_maximized, "first chord maximizes");
    assert!(app.show_terminal, "maximize forces terminal visible");
    assert!(matches!(app.focus, Pane::Terminal));
    assert!(
        !app.consume_welcome_image_clear(),
        "no clear armed when welcome image was never displayed"
    );

    // Restoring from maximize re-arms welcome overlay dirty so wordmark repaints.
    app.overlays.welcome.set_dirty(false);
    app.handle_key(chord).unwrap();
    assert!(!app.terminal_maximized, "second chord restores split");
    assert!(
        app.overlays.welcome.is_dirty(),
        "exiting maximize must re-arm welcome_overlay_dirty"
    );

    // When the welcome image was displayed, maximizing arms a one-shot clear.
    app.overlays.welcome.set_displayed(true);
    app.handle_key(chord).unwrap();
    assert!(app.terminal_maximized);
    assert!(
        app.consume_welcome_image_clear(),
        "maximize must arm a one-shot welcome image clear"
    );

    // Cycling focus into the editor (F6) also restores a maximized terminal.
    for _ in 0..3 {
        app.cycle_focus();
        if matches!(app.focus, Pane::Editor) {
            break;
        }
    }
    assert!(matches!(app.focus, Pane::Editor));
    assert!(
        !app.terminal_maximized,
        "cycling into the editor must restore a maximized terminal"
    );
}

/// User-visible regression (issue #23): on mobile (Termux) a
/// multiline drag-selection that begins inside the terminal pane and
/// then travels *up* past the terminal's top edge into the editor
/// region must stay local to the terminal. The terminal sits below the
/// editor in the split layout, so a drag headed upward crosses into the
/// editor's rectangle. Before the fix, the editor pane reacted to the
/// out-of-bounds drag and started its own selection, so the user saw
/// text highlighted in BOTH the terminal and the left editor pane. The
/// drag must only ever extend the terminal's own selection (clamped to
/// the terminal grid) and never seed an editor selection.
#[test]
fn multiline_terminal_drag_above_the_pane_does_not_bleed_into_the_editor() {
    let tmp = tempfile::tempdir().unwrap();
    // Seed and open a real file so the editor claims a non-empty rect
    // directly above the terminal — the region the upward drag enters.
    let f = tmp.path().join("probe.txt");
    std::fs::write(&f, "alpha\nbeta\ngamma\ndelta\nepsilon\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&f).unwrap();

    // Render once in the split layout (editor on top, terminal on the
    // bottom, sharing the same column band).
    let backend = ratatui::backend::TestBackend::new(120, 40);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    term.draw(|f| app.render(f)).unwrap();

    let term_inner = app.terminal().last_inner;
    let editor_area = app.editor.last_area;
    assert!(
        term_inner.width > 4 && term_inner.height > 2,
        "precondition: the split terminal must own a real rect"
    );
    assert!(
        editor_area.height > 0 && editor_area.y < term_inner.y,
        "precondition: the editor pane must sit above the terminal so the upward drag crosses into it"
    );

    // The user first has an active selection in the editor pane (e.g. left
    // over from editing). Seed it so the editor owns a real selection band
    // that would render alongside any new terminal selection.
    app.focus_pane(Pane::Editor);
    app.editor.start_selection_at_cursor();
    app.editor.move_right();
    app.editor.move_right();
    app.editor.extend_selection_to_cursor();
    assert!(
        app.editor.selection.is_some_and(|s| s.has_area()),
        "precondition: the editor must hold an active selection before the terminal gesture"
    );

    // Down inside the terminal, a couple of rows below its top edge so
    // there is vertical room to drag upward out of the pane.
    let click_col = term_inner.x + 3;
    let click_row = term_inner.y + 2;
    app.handle_mouse(crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
        column: click_col,
        row: click_row,
        modifiers: KeyModifiers::NONE,
    });
    // Drag UP into the editor region (row above the terminal's top edge)
    // and toward the left — the gesture that used to overflow the pane.
    let drag_col = term_inner.x + 1;
    let drag_row = editor_area.y + 1; // well inside the editor's rectangle
    assert!(
        drag_row < term_inner.y,
        "precondition: the drag end-point must land above the terminal pane"
    );
    app.handle_mouse(crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::Drag(crossterm::event::MouseButton::Left),
        column: drag_col,
        row: drag_row,
        modifiers: KeyModifiers::NONE,
    });

    // The editor must NOT have started a selection of its own.
    assert!(
        app.editor.selection.is_none_or(|s| !s.has_area()),
        "a terminal drag that overflowed upward must not seed an editor selection - that is the cross-pane bleed reported in issue #23"
    );

    // The terminal's selection head must be clamped to the terminal's
    // own grid: with no scrollback the topmost reachable viewport line
    // is 0 and the column stays within the inner width.
    let sel = app
        .terminal()
        .selection()
        .expect("the terminal Down must have seeded a selection");
    let (head_line, head_col) = sel.head;
    assert!(
        head_line >= 0 && (head_line as u16) < term_inner.height,
        "terminal selection head line {head_line} must clamp inside the terminal viewport (0..{})",
        term_inner.height
    );
    assert!(
        head_col < term_inner.width,
        "terminal selection head col {head_col} must clamp inside the terminal inner width {}",
        term_inner.width
    );
}

/// Cross-pane paste matrix. In production, Cmd+V on macOS arrives as
/// `Event::Paste(s)` dispatched to `App::handle_paste(&s)`. Every destination
/// (editor, editor-find, search query, file-finder query, terminal,
/// source-control commit box) must consume the payload in BOTH terminal
/// layouts (split + maximised).
#[test]
fn cross_pane_paste_via_bracketed_paste_works_in_every_destination_and_terminal_layout() {
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("probe.txt");
    std::fs::write(&f, "alpha\nbeta\ngamma\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&f).unwrap();
    let set_layout = |app: &mut App, maximise: bool| {
        if app.terminal_maximized != maximise {
            app.toggle_terminal_maximize();
        }
        let _draw = draw_terminal(app, 140, 50);
    };

    for (tag, maximise) in [("split", false), ("maximised", true)] {
        // Editor body.
        let payload_editor = format!("clip-into-editor-{tag}");
        set_layout(&mut app, maximise);
        app.focus_pane(Pane::Editor);
        app.handle_paste(&payload_editor);
        assert!(
            app.editor.lines.iter().any(|l| l.contains(&payload_editor)),
            "bracketed paste into editor ({tag}) failed; lines={:?}",
            app.editor.lines
        );

        // Editor-find bar.
        let payload_find = format!("clip-into-find-{tag}");
        set_layout(&mut app, maximise);
        app.focus_pane(Pane::Editor);
        app.open_editor_find();
        app.handle_paste(&payload_find);
        let q = app
            .editor_find
            .as_ref()
            .map(|s| s.query.clone())
            .unwrap_or_default();
        assert!(
            q.contains(&payload_find),
            "bracketed paste into editor-find ({tag}) failed; query={q:?}"
        );
        app.editor_find = None;

        // Search sidebar query.
        let payload_search = format!("clip-into-search-{tag}");
        set_layout(&mut app, maximise);
        app.set_sidebar_view(SidebarView::Search);
        let _draw = draw_terminal(&mut app, 140, 50);
        app.handle_paste(&payload_search);
        assert!(
            app.search.query.contains(&payload_search),
            "bracketed paste into Search ({tag}) failed; query={:?}",
            app.search.query
        );
        app.search.query.clear();

        // Embedded terminal pane.
        set_layout(&mut app, maximise);
        app.focus_pane(Pane::Terminal);
        app.handle_paste(&format!("clip-into-terminal-{tag}"));
    }

    // Source Control commit message box.
    set_layout(&mut app, false);
    app.set_sidebar_view(SidebarView::SourceControl);
    let _draw = draw_terminal(&mut app, 140, 50);
    app.handle_paste("clip-into-source-control");
    assert!(
        app.source_control
            .message
            .contains("clip-into-source-control"),
        "bracketed paste in Source Control commit box failed; got: {:?}",
        app.source_control.message
    );

    // File finder (Cmd+P quick-open).
    app.open_file_finder();
    app.handle_paste("clip-into-file-finder");
    let q = app
        .file_finder
        .as_ref()
        .map(|f| f.query.clone())
        .unwrap_or_default();
    assert!(
        q.contains("clip-into-file-finder"),
        "bracketed paste in file finder failed; query={q:?}"
    );
}

/// Double-clicking a word in the terminal pane must word-select in BOTH
/// terminal layouts (split and maximised).
#[test]
fn double_click_in_terminal_word_selects_in_split_and_maximised_layout() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 50)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    app.focus_pane(Pane::Terminal);
    let probe = format!("croft-dclick-{}", std::process::id());
    await_terminal_probe(&mut app, &probe);

    for maximise in [false, true] {
        if maximise {
            app.toggle_terminal_maximize();
        }
        term.draw(|f| app.render(f)).unwrap();
        app.focus_pane(Pane::Terminal);
        app.terminal_mut().clear_selection();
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

        for _ in 0..2 {
            app.handle_mouse(mouse(
                MouseEventKind::Down(MouseButton::Left),
                screen_x,
                screen_y,
            ));
        }
        let sel_text = app.terminal().selection_text();
        assert!(
            sel_text.contains(&probe) || probe.contains(&sel_text),
            "double-click on probe must word-select in {} layout; got selection={sel_text:?}",
            if maximise { "maximised" } else { "split" }
        );
    }
}

/// End-to-end variant exercising terminal text → `copy_terminal_selection` →
/// switch to destination pane → `handle_paste` across Search, editor-find,
/// editor body, and Source Control in both split and maximised layouts.
#[test]
fn terminal_copy_paste_into_other_panes_works_in_split_and_maximised_layout() {
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("probe.txt");
    std::fs::write(&f, "alpha\nbeta\ngamma\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&f).unwrap();
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 50)).unwrap();

    let set_layout = |app: &mut App,
                      term: &mut ratatui::Terminal<ratatui::backend::TestBackend>,
                      maximise: bool| {
        if app.terminal_maximized != maximise {
            app.toggle_terminal_maximize();
        }
        term.draw(|f| app.render(f)).unwrap();
    };
    let select_and_copy = |app: &mut App, probe: &str| {
        let snap = app.terminal().visible_text();
        let row_idx = snap
            .lines()
            .position(|l| l.contains(probe))
            .unwrap_or_else(|| panic!("probe {probe:?} missing from visible text:\n{snap}"));
        let line = snap.lines().nth(row_idx).unwrap();
        let col_start = line.find(probe).unwrap();
        let col_end = col_start + probe.len() - 1;
        let inner = app.terminal().last_inner;
        let screen_y = inner.y + row_idx as u16;
        app.terminal_mut()
            .start_selection_at(inner.x + col_start as u16, screen_y);
        app.terminal_mut()
            .extend_selection_to(inner.x + col_end as u16, screen_y);
        assert_eq!(app.terminal().selection_text(), probe);
        app.copy_terminal_selection();
    };

    for (tag, maximise) in [("split", false), ("maximised", true)] {
        let probe = format!("croft-e2e-{tag}-{}", std::process::id());
        set_layout(&mut app, &mut term, maximise);
        app.focus_pane(Pane::Terminal);
        await_terminal_probe(&mut app, &probe);
        term.draw(|f| app.render(f)).unwrap();

        // Destination: Search sidebar (via Cmd+Shift+F).
        select_and_copy(&mut app, &probe);
        app.search.query.clear();
        app.handle_key(key(
            KeyCode::Char('F'),
            KeyModifiers::SUPER | KeyModifiers::SHIFT,
        ))
        .unwrap();
        term.draw(|f| app.render(f)).unwrap();
        let clip = crate::clipboard::read_string().expect("clipboard written");
        assert_eq!(clip, probe);
        app.handle_paste(&clip);
        assert!(
            app.search.query.contains(&probe),
            "terminal copy -> Search ({tag}) failed; query={:?}",
            app.search.query
        );

        // Destination: editor-find.
        set_layout(&mut app, &mut term, maximise);
        app.focus_pane(Pane::Terminal);
        select_and_copy(&mut app, &probe);
        app.focus_pane(Pane::Editor);
        app.open_editor_find();
        term.draw(|f| app.render(f)).unwrap();
        let clip = crate::clipboard::read_string().unwrap();
        assert_eq!(clip, probe);
        app.handle_paste(&clip);
        let q = app
            .editor_find
            .as_ref()
            .map(|s| s.query.clone())
            .unwrap_or_default();
        assert!(
            q.contains(&probe),
            "terminal copy -> editor-find ({tag}) failed; query={q:?}"
        );
        app.editor_find = None;

        // Destination: editor body.
        set_layout(&mut app, &mut term, maximise);
        app.focus_pane(Pane::Terminal);
        select_and_copy(&mut app, &probe);
        app.focus_pane(Pane::Editor);
        term.draw(|f| app.render(f)).unwrap();
        let clip = crate::clipboard::read_string().unwrap();
        assert_eq!(clip, probe);
        app.handle_paste(&clip);
        assert!(
            app.editor.lines.iter().any(|l| l.contains(&probe)),
            "terminal copy -> editor body ({tag}) failed; lines={:?}",
            app.editor.lines
        );

        // Destination: Source Control commit box.
        set_layout(&mut app, &mut term, maximise);
        app.focus_pane(Pane::Terminal);
        select_and_copy(&mut app, &probe);
        app.source_control.message.clear();
        app.set_sidebar_view(SidebarView::SourceControl);
        term.draw(|f| app.render(f)).unwrap();
        let clip = crate::clipboard::read_string().unwrap();
        assert_eq!(clip, probe);
        app.handle_paste(&clip);
        assert!(
            app.source_control.message.contains(&probe),
            "terminal copy -> Source Control ({tag}) failed; msg={:?}",
            app.source_control.message
        );
    }
}

/// Issue #226: the probe command must not spell the probe out, or the
/// shell's echo of it becomes a second row that matches the grid search
/// (and wins the race under load). Pins both halves of `probe_command`:
/// the echoed text can't contain the probe, and running it still puts the
/// probe on screen.
#[test]
fn the_terminal_probe_command_prints_the_probe_without_echoing_it() {
    let probe = format!("croft-probe-echo-{}", std::process::id());
    let cmd = probe_command(&probe);
    assert!(
        !cmd.contains(&probe),
        "the typed command line must not contain the probe verbatim, or the shell echo matches the grid search alongside the output; got {cmd:?}"
    );
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let backend = ratatui::backend::TestBackend::new(120, 40);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    app.terminal_mut().focused = true;
    term.draw(|f| app.render(f)).unwrap();
    // Runs the very command asserted on above, on the same budget every other
    // probe site uses.
    await_terminal_probe(&mut app, &probe);
    let snap = app.terminal().visible_text();
    let rows: Vec<&str> = snap.lines().filter(|l| l.contains(&probe)).collect();
    assert_eq!(
        rows.len(),
        1,
        "exactly one row may carry the probe (the command's output); got {rows:?}"
    );
    assert_eq!(
        rows[0].trim(),
        probe,
        "the matching row must be the printed probe alone, not a command line quoting it"
    );
}

/// User-reported root cause: with the Search sidebar open, Cmd+C /
/// Cmd+V in the terminal silently no-op because the search-editing
/// shortcut guard fired on `focus != Editor`, swallowing the keys
/// into the (empty) search query instead of the focused terminal.
/// Copying from the terminal must work regardless of which sidebar
/// view is showing.
#[test]
fn terminal_cmd_c_copies_even_when_search_sidebar_is_open() {
    // Cross-platform: the assertion reads back via `clipboard::read_string()`,
    // so the per-thread mock validates the Cmd+C-routing logic on every OS.
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let backend = ratatui::backend::TestBackend::new(140, 50);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    app.set_sidebar_view(SidebarView::Search);
    term.draw(|f| app.render(f)).unwrap();

    let probe = format!("croft-search-open-{}", std::process::id());
    await_terminal_probe(&mut app, &probe);
    term.draw(|f| app.render(f)).unwrap();
    let snap = app.terminal().visible_text();
    let row_idx = snap.lines().position(|l| l.contains(&probe)).unwrap();
    let line = snap.lines().nth(row_idx).unwrap();
    let col_start = line.find(&probe).unwrap();
    let col_end = col_start + probe.len() - 1;
    let inner = app.terminal().last_inner;
    let screen_y = inner.y + row_idx as u16;
    app.handle_mouse(crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::Down(MouseButton::Left),
        column: inner.x + col_start as u16,
        row: screen_y,
        modifiers: KeyModifiers::NONE,
    });
    app.handle_mouse(crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::Drag(MouseButton::Left),
        column: inner.x + col_end as u16,
        row: screen_y,
        modifiers: KeyModifiers::NONE,
    });
    app.handle_mouse(crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::Up(MouseButton::Left),
        column: inner.x + col_end as u16,
        row: screen_y,
        modifiers: KeyModifiers::NONE,
    });
    assert!(
        app.focus == Pane::Terminal,
        "terminal click must focus terminal"
    );
    app.handle_key(key(KeyCode::Char('c'), KeyModifiers::SUPER))
        .unwrap();
    assert_eq!(
        crate::clipboard::read_string().as_deref(),
        Some(probe.as_str()),
        "Cmd+C in the terminal must copy the terminal selection even when the Search sidebar is the active view"
    );
    assert!(
        app.search.query.is_empty(),
        "Cmd+C in the terminal must NOT leak into the search query; query={:?}",
        app.search.query
    );
}

#[test]
fn dtach_reattach_mode_reassert_reenables_mouse_tracking() {
    // dtach `-r winch` delivers only a SIGWINCH on reattach: the newly
    // attached terminal never received the startup DECSETs, so without a
    // re-assert the mouse is dead after every reconnect to a persisted
    // session (0.1.610 bug on `various`). The Resize-time sequence must
    // re-enable the alt screen, mouse tracking with SGR encoding, and
    // bracketed paste, and must SET (not push) the kitty keyboard flags so
    // repeated WINCHes don't leak stack entries the single exit pop can't
    // unwind.
    let s = String::from_utf8(mode_reassert_seq()).unwrap();
    for m in ["\x1b[?1049h", "\x1b[?1000h", "\x1b[?1006h", "\x1b[?2004h"] {
        assert!(s.contains(m), "reattach re-assert missing {m:?}");
    }
    // Structural guarantee, not just spot checks: the re-assert embeds the
    // startup takeover block verbatim, so a mode added at startup (via
    // takeover_mode_seq) can never be missing from the reattach path.
    let takeover = String::from_utf8(takeover_mode_seq()).unwrap();
    assert!(
        s.starts_with(&takeover),
        "mode_reassert_seq must embed takeover_mode_seq verbatim"
    );
    let set_kbd = format!("\x1b[={};1u", keyboard_enhancement_flags().bits());
    assert!(s.contains(&set_kbd), "kitty keyboard flags must be re-SET");
    assert!(
        !s.contains("\x1b[>"),
        "a push (CSI > flags u) per WINCH would leak stack entries"
    );
}

#[test]
fn change_workspace_root_writes_cd_into_active_terminal_pty() {
    let tmp = tempfile::tempdir().unwrap();
    let target_dir = tmp.path().join("seeded");
    std::fs::create_dir(&target_dir).unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    // Clear the freshly-spawned shell's "first paint" dirty bit so
    // the next take_dirty() exclusively reflects bytes written by
    // change_workspace_root itself. change_workspace_root performs
    // no other write_input on the terminal, so a dirty flag after
    // the call can only have come from the change_cwd seed.
    let _ = app.terminal_mut().take_dirty();
    app.change_workspace_root(target_dir.clone());
    app.settle_workspace_load();

    assert!(
        app.terminal_mut().take_dirty(),
        "change_workspace_root must seed the active terminal's PTY with a cd command so the shell follows the Explorer; nothing was written"
    );
    assert_eq!(
        app.workspace_root(),
        target_dir,
        "workspace_root must still flip to the new path"
    );
}

#[test]
fn change_workspace_root_skips_cd_when_terminal_runs_a_foreground_app() {
    let tmp = tempfile::tempdir().unwrap();
    let target_dir = tmp.path().join("seeded");
    std::fs::create_dir(&target_dir).unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    // Put the active terminal into a long-lived foreground command.
    // 60s, not 10 (#169): under a loaded suite this test thread can be
    // descheduled >10s between the busy precondition and the re-root —
    // the sleep then exits and the shell GENUINELY reclaims the tty, so
    // the seed was correct and the assert wrong. Pane Drop kills the
    // shell tree, so nothing outlives the test.
    //
    // Proving the sleep is REALLY the foreground command needs more than
    // pgrp samples (#186): rc-startup children also own the tty, so a
    // resolved non-shell reading can be rc — the input above then sits as
    // type-ahead and the re-root races the first prompt. The marker's
    // OUTPUT is the proof: quote-split so the echoed command line cannot
    // match, it can only be printed by the shell's MAIN loop executing
    // the line — rc is done, and the very next resolved non-shell sample
    // can only be the sleep.
    app.terminal_mut()
        .write_input(b"echo GO''-MARKER; sleep 60\n");
    // Load-scaled (#397): the hand-rolled 8000ms loop this replaced did not
    // stretch under load at all, and its failure said only "marker output
    // never arrived" — true of a starved shell and a broken one alike.
    // `await_spawned` names what it waited for and how long it actually had.
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "the shell's main loop to print the marker",
        || {
            let (lines, _) = app.terminal().grid_lines();
            lines
                .iter()
                .any(|l| l.contains("GO-MARKER") && !l.contains("echo"))
        },
    );
    // `Some(false)` is a kernel-confirmed foreign foreground group, and
    // with rc ruled out above it can only be the sleep. The fail-closed
    // retry inside `foreground_is_shell` can answer false on an
    // UNRESOLVED sample, so poll the strict accessor, not the policy one.
    // Retain the loop's own sample for the assert: re-sampling could see
    // a transient `None` (a failed tcgetpgrp) after the loop already
    // observed the confirmed reading.
    // Load-scaled like the marker wait above (#397): a shell that wins the
    // marker race inside a stretched budget could still lose a fixed 4000ms
    // here, and this one does not assert on timeout — it falls through to
    // the precondition assert below, which then reads as a broken
    // foreground-group check rather than a starved box. Captured from
    // inside the closure so the assert keeps the sample the wait observed.
    let mut foreground = None;
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "the kernel to report a foreign foreground group (the sleep)",
        || {
            foreground = app.terminal().foreground_resolved_for_test();
            foreground == Some(false)
        },
    );
    // `await_spawned` panics rather than returning on timeout, so this can
    // only be `Some(false)`; it pins the sample the wait observed rather
    // than guarding the wait. Same shape as `wait_for_conflicted_entry`.
    assert_eq!(
        foreground,
        Some(false),
        "await_spawned returns only once the kernel reports the foreign group"
    );

    app.change_workspace_root(target_dir.clone());
    app.settle_workspace_load();

    // The "terminal busy" status is set by the very branch that skips
    // change_cwd, so it is a deterministic proxy for "no cd was injected"
    // - far more reliable than the async PTY dirty bit, which the running
    // sleep and residual echo can flip independently of any cd seed.
    assert!(
        app.status.contains("terminal busy"),
        "a busy terminal must take the suppress-cd branch and say so; injecting a cd would type the path into the running app. status was: {}",
        app.status
    );
    assert_eq!(
        app.workspace_root(),
        target_dir,
        "the Explorer root must still flip even when the shell cannot be synced"
    );
}

#[test]
fn change_workspace_root_seeds_cd_while_shell_startup_owns_the_tty() {
    let tmp = tempfile::tempdir().unwrap();
    let target_dir = tmp.path().join("seeded");
    std::fs::create_dir(&target_dir).unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    // Reproduce the #94 window deterministically: a shell whose rc startup
    // holds the tty's foreground process group before the first prompt.
    // `set -m` turns job control on, so the foreground `sleep` gets its own
    // process group and the tty — exactly the state an rc-startup child
    // leaves the pane in under full-suite load.
    let script = tmp.path().join("slow-startup.sh");
    std::fs::write(&script, "#!/bin/bash\nset -m\nsleep 30\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    app.terminals[app.active_terminal] = crate::widgets::terminal::PtyTerminal::new_running(
        script.to_str().unwrap(),
        &[],
        tmp.path(),
    )
    .unwrap();
    let active = app.active_terminal;
    app.terminals[active].act_as_shell_for_test();
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "the startup child to take the foreground group from the shell",
        || !app.terminal().foreground_is_shell(),
    );
    // await_spawned panics on timeout, so this pins the state the rest of
    // the test reads rather than guarding the wait, the same shape as
    // wait_for_conflicted_entry.
    assert!(
        !app.terminal().foreground_is_shell(),
        "precondition: the startup child must own the foreground group"
    );

    let _ = app.terminal_mut().take_dirty();
    app.change_workspace_root(target_dir.clone());
    app.settle_workspace_load();

    assert!(
        app.terminal_mut().take_dirty(),
        "a Make Root during shell startup must still seed the cd: nothing has ever been \
         written into the pane, so a non-shell foreground group can only be shell startup \
         and the seed is type-ahead for the first prompt"
    );
    assert!(
        !app.status.contains("terminal busy"),
        "the startup window must not be reported as a busy terminal; status was: {}",
        app.status
    );
}

/// #1562: `Terminal: Clear` from the palette empties the active pane, and
/// opening terminal modes (Copy Mode, Quick Select, Command History) from the
/// palette focuses the terminal and brings the Terminal tab forward.
#[test]
fn terminal_palette_clear_and_modes_focus_and_raise_terminal_tab() {
    use crate::widgets::command_palette::Command;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.split_terminal().unwrap();
    app.active_terminal = 1;
    await_terminal_probe(&mut app, "cleared-1562");
    app.focus_pane(Pane::Editor);
    assert!(run_palette_row_titled(&mut app, "Terminal: Clear"));
    assert!(
        !app.terminals[1].visible_text().contains("cleared-1562"),
        "{}",
        app.terminals[1].visible_text()
    );
    assert_eq!(app.status, "Cleared terminal");

    draw(&mut app, 100, 30);
    for cmd in [
        Command::TerminalCopyMode,
        Command::TerminalQuickSelect,
        Command::TerminalCommandHistory,
    ] {
        app.terminal_copy_mode = None;
        app.terminal_quick_select = None;
        app.command_history_popup = None;
        app.set_bottom_panel_tab(BottomPanelTab::Output);
        app.focus_pane(Pane::Editor);
        app.run_command(cmd);
        assert!(app.bottom_panel_tab == BottomPanelTab::Terminal, "{cmd:?}");
        assert!(app.focus == Pane::Terminal, "{cmd:?}");
        match cmd {
            Command::TerminalCopyMode => assert!(app.terminal_copy_mode.is_some()),
            Command::TerminalCommandHistory => assert!(app.command_history_popup.is_some()),
            _ => {}
        }
    }
}

/// #1562: a terminal menu row shows the chord the user bound to its
/// command, and its built-in one otherwise.
#[test]
fn terminal_menu_rows_show_the_user_s_chord() {
    // The built-in chords as this platform spells them (#885).
    let (clear, rename) = if cfg!(target_os = "macos") {
        ("⌘K K", "⌘K R")
    } else {
        ("Ctrl+K K", "Ctrl+K R")
    };
    let none = crate::keymap::Keymap::from_json("[]");
    assert_eq!(
        menu_hint(&MenuAction::ClearTerminal(0), &none).as_deref(),
        Some(clear)
    );
    let bound = crate::keymap::Keymap::from_json(
        r#"[{ "key": "ctrl+alt+k", "command": "terminal_clear" }]"#,
    );
    assert_eq!(
        menu_hint(&MenuAction::ClearTerminal(0), &bound).as_deref(),
        Some("ctrl+alt+k")
    );
    assert_eq!(
        menu_hint(&MenuAction::RenameTerminal(0), &bound).as_deref(),
        Some(rename),
        "only the rebound row changes"
    );
}

/// #1667: off a relay session Copy Output writes the local clipboard without
/// creating a relay log; on a relay session Copy Output, Quick Select, Copy
/// Mode, and Copy-on-Select all route home to the local clipboard.
#[test]
fn every_terminal_copy_and_command_output_route_by_relay_session() {
    let _guard = relay_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let script = "x=de40; printf '\\033]133;A\\007$ \\033]133;B\\007cmd\\n\\033]133;C\\007sha '\"$x\"'bdf12ab34\\n\\033]133;D;0\\007'; sleep 60";
    app.terminals[0] = crate::widgets::terminal::PtyTerminal::new_running(
        "/bin/sh",
        &[String::from("-c"), String::from(script)],
        tmp.path(),
    )
    .unwrap();
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "command decoration and output \"sha de40bdf12ab34\"",
        || {
            !app.terminals[0].command_decorations().is_empty()
                && app.terminals[0]
                    .grid_lines()
                    .0
                    .iter()
                    .any(|l| l.starts_with("sha de40bdf12ab34"))
        },
    );
    let deco = app.terminals[0].command_decorations()[0];

    // Off relay: Copy Output writes this machine's clipboard and queues no relay log.
    assert!(!app.session.is_relay_session());
    let log = with_relay_home(home.path(), || {
        app.copy_command_output(0, deco);
        app.relay_log_path().expect("relay log path derivable")
    });
    assert!(!log.exists(), "nothing goes over a relay");
    assert_eq!(
        crate::clipboard::read_string()
            .unwrap_or_default()
            .trim_end(),
        "sha de40bdf12ab34"
    );
    assert!(
        app.status.starts_with("Copied command output (1 line)"),
        "{}",
        app.status
    );

    // On relay: Copy Output reaches the local clipboard.
    let sent = relay_copied(&mut app, |app| app.copy_command_output(0, deco));
    assert_eq!(
        sent.as_deref().map(str::trim_end),
        Some("sha de40bdf12ab34")
    );
    assert_eq!(
        app.status,
        "Sent command output (1 line) to the local clipboard"
    );

    app.terminals[0].clear_selection();
    app.show_terminal = true;
    app.focus_pane(Pane::Terminal);
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(160, 30)).unwrap();
    term.draw(|f| app.render(f)).unwrap();

    // Quick select on relay.
    let sent = relay_copied(&mut app, |app| {
        app.handle_terminal_key(key(
            KeyCode::Char(' '),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        ));
        let label = app
            .terminal_quick_select
            .as_ref()
            .expect("Ctrl+Shift+Space enters quick select")
            .hints
            .iter()
            .find(|h| h.text == "de40bdf12ab34")
            .expect("the hash is labelled")
            .label
            .clone();
        for c in label.chars() {
            app.handle_terminal_key(key(KeyCode::Char(c), KeyModifiers::NONE));
        }
    });
    assert_eq!(sent.as_deref(), Some("de40bdf12ab34"), "quick select");
    assert!(
        app.status.ends_with("to the local clipboard"),
        "{}",
        app.status
    );

    // Copy mode on relay.
    let (lines, _) = app.terminals[0].grid_lines();
    let row = lines
        .iter()
        .position(|l| l.starts_with("sha de40bdf12ab34"))
        .unwrap();
    let sent = relay_copied(&mut app, |app| {
        app.handle_terminal_key(key(
            KeyCode::Char('y'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        ));
        assert!(app.terminal_copy_mode.is_some());
        app.handle_terminal_key(key(KeyCode::Char('g'), KeyModifiers::NONE));
        for _ in 0..row {
            app.handle_terminal_key(key(KeyCode::Char('j'), KeyModifiers::NONE));
        }
        app.handle_terminal_key(key(KeyCode::Char('V'), KeyModifiers::NONE));
        app.handle_terminal_key(key(KeyCode::Char('y'), KeyModifiers::NONE));
    });
    assert_eq!(
        sent.as_deref().map(str::trim_end),
        Some("sha de40bdf12ab34"),
        "copy mode"
    );
    assert!(
        app.status.ends_with("to the local clipboard"),
        "{}",
        app.status
    );

    // Copy on select on relay.
    app.copy_on_select = true;
    let inner = app.terminals[0].last_inner;
    let (lines, top) = app.terminals[0].grid_lines();
    let vrow = (top
        + lines
            .iter()
            .position(|l| l.starts_with("sha de40bdf12ab34"))
            .unwrap() as i32) as u16;
    app.terminals[0].start_selection_at(inner.x, inner.y + vrow);
    app.terminals[0].extend_selection_to(inner.x + 2, inner.y + vrow);
    let expected = app.terminals[0].selection_text();
    assert!(expected.starts_with("sh"), "precondition: {expected:?}");
    let sent = relay_copied(&mut app, |app| {
        app.handle_mouse(mouse(
            MouseEventKind::Up(MouseButton::Left),
            inner.x + 2,
            inner.y + vrow,
        ));
    });
    assert_eq!(sent, Some(expected), "copy on select");
}

/// Terminal horizontal splitter grabs both its seam row and the border row one
/// row above, and dragging resizes `terminal_height`.
#[test]
fn terminal_splitter_grabs_seam_and_row_above_to_resize() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.terminal_splitter_y = Some(15);
    app.last_content_height = 20;
    app.last_content_width = 60;
    app.terminal_height = Some(5); // bottom = 15 + 5 = 20

    // One row above seam grabs the splitter too.
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 50, 14));
    assert_eq!(app.gesture, Some(Gesture::Splitter(SplitterDrag::Terminal)));
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), 50, 14));

    // Seam row grabs and dragging up to row 10 grows height to 20 - 10 = 10.
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 50, 15));
    assert_eq!(app.gesture, Some(Gesture::Splitter(SplitterDrag::Terminal)));
    app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 50, 10));
    assert_eq!(app.terminal_height, Some(10));
}

/// Fresh app terminal basics: starts with one active terminal, `peek_terminals_dirty`
/// does not clear the dirty flag until drained, `Cmd+Shift+T` focuses the terminal
/// from Editor and Tree, accessibility announces `"Terminal 1"`, and `focused`
/// flags stay restricted to the active pane only while the terminal has focus.
#[test]
fn terminal_focus_dirty_flag_and_a11y_basics() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    assert_eq!(app.terminals.len(), 1);
    assert_eq!(app.active_terminal, 0);

    // Dirty peek is non-destructive; drain consumes the flag once.
    assert!(app.peek_terminals_dirty(), "fresh app should be dirty");
    assert!(app.peek_terminals_dirty(), "peek must not consume dirty");
    assert!(app.drain_terminals_dirty(), "drain reports dirty once");
    assert!(!app.peek_terminals_dirty(), "after drain, peek is clean");

    // Cmd+Shift+T focuses the terminal from both Editor and Tree.
    let f = tmp.path().join("x.txt");
    std::fs::write(&f, "x\n").unwrap();
    app.editor.open_pinned(&f).unwrap();
    let cmd_shift_t = key(
        KeyCode::Char('t'),
        KeyModifiers::SUPER | KeyModifiers::SHIFT,
    );
    for (label, start) in [("editor", Pane::Editor), ("tree", Pane::Tree)] {
        app.focus_pane(start);
        app.handle_key(cmd_shift_t).unwrap();
        assert!(
            matches!(app.focus, Pane::Terminal),
            "Cmd+Shift+T must focus Terminal from {label}"
        );
    }

    // Accessibility snapshot announces the active terminal tab.
    app.bottom_panel_tab = BottomPanelTab::Terminal;
    let snap = app.a11y_snapshot();
    assert_eq!(snap.focus, "Terminal 1");
    assert_eq!(snap.item, None);

    // Focus flag is set only on the active terminal while Terminal is focused.
    app.split_terminal().unwrap();
    app.focus_pane(Pane::Terminal);
    let active = app.active_terminal;
    for (i, t) in app.terminals.iter().enumerate() {
        assert_eq!(t.focused, i == active);
    }
    app.focus_pane(Pane::Editor);
    for t in &app.terminals {
        assert!(!t.focused);
    }
}

/// Multi-pane terminal chrome records distinct `[+]`/`[-]` hit rects per pane,
/// clears stale panel and status-bar hit areas when hidden or behind another
/// tab, restores split layout when clicking the focus-mode restore button, and
/// closes the active pane on `Ctrl+Shift+W`.
#[test]
fn terminal_panel_chrome_hit_areas_restore_and_close_chord() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.split_terminal().unwrap();
    app.split_terminal().unwrap();
    assert_eq!(app.terminals.len(), 3);
    app.status = String::from("Saved");
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(180, 40)).unwrap();

    // Per-pane [+] and [-] buttons sit on distinct columns; status bar hits populate.
    term.draw(|f| app.render(f)).unwrap();
    assert_eq!(app.panel_hits.add_buttons.len(), 3);
    assert_eq!(app.panel_hits.close_buttons.len(), 3);
    let xs: std::collections::HashSet<u16> =
        app.panel_hits.add_buttons.iter().map(|r| r.x).collect();
    assert_eq!(xs.len(), 3, "add buttons sit on three distinct columns");
    assert!(!app.status_hits.message.is_empty());
    assert!(!app.status_hits.diagnostics.is_empty());

    // Maximized pane paints focus button & rail; switching to Problems clears them.
    app.terminal_pane_maximized = true;
    term.draw(|f| app.render(f)).unwrap();
    let hits = &app.panel_hits;
    assert!(!hits.terminal_tab.is_empty() && !hits.maximize_button.is_empty());
    assert!(!hits.focus_button.is_empty());
    assert!(!hits.rail.is_empty() && hits.rail_rows.len() == 3);
    assert_eq!(hits.add_buttons.len(), 3);

    app.bottom_panel_tab = BottomPanelTab::Problems;
    term.draw(|f| app.render(f)).unwrap();
    let hits = &app.panel_hits;
    assert!(!hits.problems_tab.is_empty());
    assert!(hits.focus_button.is_empty());
    assert!(hits.rail.is_empty() && hits.rail_rows.is_empty());
    for (name, list) in [
        ("add", &hits.add_buttons),
        ("profile", &hits.profile_buttons),
        ("close", &hits.close_buttons),
        ("label", &hits.pane_labels),
        ("collapse", &hits.collapse_buttons),
        ("strip", &hits.collapsed_strips),
    ] {
        assert!(
            list.is_empty(),
            "no {name} button behind PROBLEMS: {list:?}"
        );
    }

    // Hiding the panel and status bar leaves no clickable hit areas.
    app.show_terminal = false;
    app.status_bar_visible = false;
    term.draw(|f| app.render(f)).unwrap();
    assert_eq!(app.panel_hits, PanelHitAreas::default());
    assert_eq!(app.status_hits, StatusHitAreas::default());

    // Clicking the focus-mode restore button returns to split layout with all panes visible.
    app.show_terminal = true;
    app.bottom_panel_tab = BottomPanelTab::Terminal;
    term.draw(|f| app.render(f)).unwrap();
    let r = app.panel_hits.focus_button;
    assert!(r.width > 0, "panel row paints a restore button");
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), r.x + 1, r.y));
    assert!(!app.terminal_pane_maximized);
    term.draw(|f| app.render(f)).unwrap();
    assert!(app.terminals.iter().all(|t| t.last_area.width > 0));
    assert!(app.panel_hits.rail_rows.is_empty());

    // Ctrl+Shift+W closes the active terminal pane.
    app.focus_pane(Pane::Terminal);
    app.handle_key(key(
        KeyCode::Char('W'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ))
    .unwrap();
    assert_eq!(app.terminals.len(), 2);
}

/// Negative (#1630): the block still runs from the pane's directory, so a
/// module beside the document imports as it did through the heredoc.
#[test]
fn a_python_block_still_imports_from_the_pane_s_directory() {
    if !(crate::markdown::runnable_interpreter("python") == Some("python3")) {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("helper_1630.py"), "X = 'local'\n").unwrap();
    let scripts = tempfile::tempdir().unwrap();
    let cmd = super::fence_command(
        "python3",
        "import helper_1630\nprint(helper_1630.X)\n",
        scripts.path(),
        "/bin/sh",
    );
    assert_eq!(run_typed_line(&cmd, tmp.path()), "local\n");
}

#[test]
fn undo_close_restores_a_closed_terminal_pane_with_its_process_alive() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let mk = || {
        crate::widgets::terminal::PtyTerminal::new_running(
            "/bin/sh",
            &[
                String::from("-c"),
                String::from("read x; echo revived-$x; sleep 30"),
            ],
            tmp.path(),
        )
        .unwrap()
    };
    app.terminals[0] = mk();
    app.terminals.push(mk());
    app.terminals[1].set_manual_name(Some(String::from("keepme")));
    app.active_terminal = 1;
    app.focus_pane(Pane::Terminal);

    assert!(app.close_active_terminal());
    assert_eq!(app.terminals.len(), 1);

    // Cmd+K Shift+T brings the pane back: same slot, same name, and the
    // child process never died in the grace window.
    assert!(app.handle_cmd_k_chord(key(KeyCode::Char('T'), KeyModifiers::SHIFT)));
    assert_eq!(app.terminals.len(), 2, "undo close must restore the pane");
    assert_eq!(app.terminals[1].label(), "keepme");
    assert_eq!(app.active_terminal, 1, "the restored pane takes focus");
    app.terminals[1].write_input(b"back\n");
    // The same operation and the same old constant as the wait in
    // `terminal_session_restores_pane_layout_names_and_focus_across_restarts`:
    // a shell echoing one line, waited on under whatever load the suite is
    // running. Same 2s base, so the same 8s floor.
    crate::test_budget::await_spawned(
        crate::test_budget::tests::RESTORED_SHELL_BASE,
        "the reopened pane's shell to answer",
        || {
            app.terminals[1]
                .grid_lines()
                .0
                .iter()
                .any(|l| l.contains("revived-back"))
        },
    );

    // Past the grace window the parked pane is dropped for real: the tick
    // reaps it and undo has nothing left to restore.
    assert!(app.close_active_terminal());
    for parked in &mut app.closed_terminals {
        parked.closed_at =
            std::time::Instant::now() - UNDO_CLOSE_GRACE - std::time::Duration::from_secs(1);
    }
    app.drain_terminal_bells();
    assert!(
        app.closed_terminals.is_empty(),
        "expired parked panes must be reaped by the tick"
    );
    assert!(app.handle_cmd_k_chord(key(KeyCode::Char('T'), KeyModifiers::SHIFT)));
    assert_eq!(app.terminals.len(), 1, "nothing to restore after expiry");
}

/// Copy mode navigates scrollback with vi keys, copies char (`v`), line (`V`),
/// and block (`Ctrl+V`) selections, clears highlight on Esc, and closes cleanly
/// instead of hijacking a newly activated sibling pane.
#[test]
fn copy_mode_navigates_scrollback_copies_modes_and_closes_on_pane_switch() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.terminals[0] = crate::widgets::terminal::PtyTerminal::new_running(
        "/bin/sh",
        &[
            String::from("-c"),
            String::from("x=a; y=b; z=c; printf \"${x}aaa1\\n${y}bbb2\\n${z}cc3\\n\"; sleep 30"),
        ],
        tmp.path(),
    )
    .unwrap();
    app.focus_pane(Pane::Terminal);
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "the pane output \"ccc3\"",
        || {
            app.terminals[0]
                .grid_lines()
                .0
                .iter()
                .any(|l| l.contains("ccc3"))
        },
    );
    let enter_copy_mode = key(
        KeyCode::Char('y'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    );
    let press = |app: &mut App, code: KeyCode| {
        app.handle_terminal_key(key(code, KeyModifiers::NONE));
    };
    let (lines, top) = app.terminals[0].grid_lines();
    let hops = lines
        .iter()
        .position(|l| l.starts_with("aaaa1"))
        .expect("printf output must be on the grid");
    assert!(top <= 0, "no scrollback expected in this tiny session");
    let down = |app: &mut App, n: usize| {
        for _ in 0..n {
            app.handle_terminal_key(key(KeyCode::Char('j'), KeyModifiers::NONE));
        }
    };

    // Char selection: g, j*hops, 0, v, $, y.
    app.handle_terminal_key(enter_copy_mode);
    assert!(app.terminal_copy_mode.is_some());
    press(&mut app, KeyCode::Char('g'));
    down(&mut app, hops);
    press(&mut app, KeyCode::Char('0'));
    press(&mut app, KeyCode::Char('v'));
    press(&mut app, KeyCode::Char('$'));
    press(&mut app, KeyCode::Char('y'));
    assert_eq!(crate::clipboard::read_string().unwrap_or_default(), "aaaa1");
    assert!(app.terminal_copy_mode.is_none());

    // Line selection: V spans full rows regardless of cursor column.
    app.handle_terminal_key(enter_copy_mode);
    press(&mut app, KeyCode::Char('g'));
    down(&mut app, hops);
    press(&mut app, KeyCode::Char('l'));
    press(&mut app, KeyCode::Char('l'));
    press(&mut app, KeyCode::Char('V'));
    press(&mut app, KeyCode::Char('j'));
    press(&mut app, KeyCode::Char('y'));
    assert_eq!(
        crate::clipboard::read_string().unwrap_or_default(),
        "aaaa1\nbbbb2"
    );

    // Block selection: 2-wide, 3-tall column slice.
    app.handle_terminal_key(enter_copy_mode);
    press(&mut app, KeyCode::Char('g'));
    down(&mut app, hops);
    press(&mut app, KeyCode::Char('0'));
    app.handle_terminal_key(key(KeyCode::Char('v'), KeyModifiers::CONTROL));
    press(&mut app, KeyCode::Char('j'));
    press(&mut app, KeyCode::Char('j'));
    press(&mut app, KeyCode::Char('l'));
    press(&mut app, KeyCode::Char('y'));
    assert_eq!(
        crate::clipboard::read_string().unwrap_or_default(),
        "aa\nbb\ncc"
    );

    // Esc exits and clears highlight.
    app.handle_terminal_key(enter_copy_mode);
    press(&mut app, KeyCode::Char('v'));
    press(&mut app, KeyCode::Esc);
    assert!(app.terminal_copy_mode.is_none());
    assert!(app.terminals[0].selection().is_none());

    // Switching panes while copy mode is open closes it instead of hijacking the sibling.
    app.open_terminal_copy_mode();
    assert!(app.terminal_copy_mode.is_some());
    app.terminals.push(
        crate::widgets::terminal::PtyTerminal::new_running(
            "/bin/sleep",
            &[String::from("30")],
            tmp.path(),
        )
        .unwrap(),
    );
    app.active_terminal = 1;
    app.handle_terminal_copy_mode_key(key(KeyCode::Char('j'), KeyModifiers::NONE));
    assert!(
        app.terminal_copy_mode.is_none(),
        "a pane switch closes copy mode instead of hijacking the new pane"
    );
    assert!(app.terminals[1].selection().is_none());
}

/// #372 & #1450: notify triggers surface interpolated messages via the drain
/// tick; capture triggers collect into the CAPTURES panel, jump to each repeat's
/// own copy across re-wrapping resizes, and expose the Navigator action.
#[test]
fn notify_and_capture_triggers_collect_jump_and_survive_rewrap() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.triggers = std::sync::Arc::new(crate::triggers::TriggerSet::from_json(
        r#"[
            { "regex": "BUILD (\\w+)", "action": "notify", "message": "build: \\1" },
            { "regex": "err-(\\d+)", "action": "capture", "message": "boom \\1" }
        ]"#,
    ));
    let long = "printf '%0200d\\n' 0";
    let script = format!(
        "read x; b=BUILD; echo ${{b}} OK; read y; e=err; \
         echo ${{e}}-7 broke; echo first; {long}; echo ${{e}}-7 broke; echo second; \
         {long}; {long}; {long}; sleep 30"
    );
    app.terminals[0] = crate::widgets::terminal::PtyTerminal::new_running(
        "/bin/sh",
        &[String::from("-c"), script],
        tmp.path(),
    )
    .unwrap();
    app.drain_terminal_bells();
    app.terminals[0].write_input(b"\n");
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "the notify trigger to surface in the status line",
        || {
            app.drain_terminal_bells();
            app.status.starts_with("Trigger in")
        },
    );
    assert!(
        app.status.contains("build: OK"),
        "interpolated message expected, status: {}",
        app.status
    );

    // Release capture lines and await both entries.
    app.terminals[0].write_input(b"\n");
    await_captures(&mut app, 2);
    assert!(!app.captures.is_empty());
    app.captures.select_index(0);
    let entry = app.captures.selected_entry().expect("first capture");
    assert_eq!(entry.message, "boom 7");
    assert!(entry.line.contains("err-7 broke"));

    // Jumping selects the line on the Terminal tab, and each repeated capture
    // stays pinned to its own copy across re-wrapping column widths (#1450).
    for (cols, when) in [(80, "as printed"), (40, "narrower"), (120, "wider")] {
        app.terminals[0].resize(cols, 24);
        let mut anchors = Vec::new();
        for (i, next) in ["first", "second"].into_iter().enumerate() {
            app.captures.select_index(i);
            app.captures_open_selected();
            assert_eq!(app.bottom_panel_tab, BottomPanelTab::Terminal);
            let line = app.terminals[0]
                .selection()
                .unwrap_or_else(|| panic!("{when}: entry {i}: {}", app.status))
                .anchor
                .0;
            assert!(app.terminals[0].selection_text().contains("err-7 broke"));
            anchors.push(line);
            let (lines, top) = app.terminals[0].grid_lines();
            assert_eq!(
                lines[(line - top) as usize + 1].trim_end(),
                next,
                "{when}: entry {i} selects its own copy"
            );
        }
        assert!(
            anchors[1] > anchors[0],
            "{when}: second copy must sit below first: {anchors:?}"
        );
    }

    // `n` asks the Navigator about the line (#372); reports inactive when none seated.
    app.ask_navigator_about_capture();
    assert!(
        app.status.to_lowercase().contains("not active"),
        "{}",
        app.status
    );
    assert!(
        crate::widgets::command_palette::ALL_COMMANDS
            .contains(&crate::widgets::command_palette::Command::AskNavigatorAboutCapture)
    );
    assert_eq!(
        crate::widgets::command_palette::Command::AskNavigatorAboutCapture.id(),
        "captures_ask_navigator"
    );
}

/// An app whose only pane runs `script` (with `$e` set to `err`) under an
/// `err-N` capture trigger, once `want` lines have been captured. Read-gated
/// and assembled at runtime like the test above, so the trigger set reaches
/// the pane first and the `▶ …` header never fires it.
fn app_with_captures(script: &str, want: usize) -> (tempfile::TempDir, App) {
    app_with_triggers(ERR_CAPTURE, script, want)
}

const ERR_CAPTURE: &str =
    r#"[ { "regex": "err-(\\d+)", "action": "capture", "message": "boom \\1" } ]"#;

/// [`app_with_captures`] with the pane's triggers given as JSON.
fn app_with_triggers(triggers: &str, script: &str, want: usize) -> (tempfile::TempDir, App) {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.triggers = std::sync::Arc::new(crate::triggers::TriggerSet::from_json(triggers));
    app.terminals[0] = crate::widgets::terminal::PtyTerminal::new_running(
        "/bin/sh",
        &[
            String::from("-c"),
            format!("read x; e=err; {script}; sleep 30"),
        ],
        tmp.path(),
    )
    .unwrap();
    app.drain_terminal_bells();
    app.terminals[0].write_input(b"\n");
    await_captures(&mut app, want);
    (tmp, app)
}

/// Drain the pane until the CAPTURES panel holds `want` entries.
fn await_captures(app: &mut App, want: usize) {
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "the error lines to be captured",
        || {
            app.drain_terminal_bells();
            app.captures.len() >= want
        },
    );
}

/// #1450: captures evicted by scrollback rotation, erased by an in-band clear
/// (`ED3`), or cleared via `clear_screen_and_scrollback` report gone rather than
/// jumping to a later repeated copy.
#[test]
fn evicted_and_cleared_captures_are_not_stood_in_for_by_repeats() {
    let (_tmp, mut app) = app_with_captures(
        "echo ${e}-7 broke; yes 'filler line' | head -n 6000; echo ${e}-7 broke; \
         read y; printf '\\033[H\\033[2J\\033[3J'; echo ${e}-7 broke; \
         read z; echo ${e}-7 broke",
        2,
    );
    // Phase 1: entry 0 rotated off the 5000-row scrollback; entry 1 is still live.
    let (lines, _) = app.terminals[0].grid_lines();
    assert_eq!(
        lines
            .iter()
            .filter(|l| l.starts_with("err-7 broke"))
            .count(),
        1,
        "precondition: first copy rotated off scrollback"
    );
    app.captures.select_index(0);
    app.captures_open_selected();
    assert_eq!(app.status, "Captured line is no longer in the scrollback");
    assert!(app.terminals[0].selection().is_none());
    app.captures.select_index(1);
    app.captures_open_selected();
    assert!(app.terminals[0].selection_text().contains("err-7 broke"));

    // Phase 2: in-band ED3 erases entry 1, then Clear erases entry 2; only entry 3 resolves.
    app.terminals[0].clear_selection();
    app.terminals[0].write_input(b"\n");
    await_captures(&mut app, 3);
    app.terminals[0].clear_screen_and_scrollback();
    app.terminals[0].write_input(b"\n");
    await_captures(&mut app, 4);
    for i in 0..3 {
        app.captures.select_index(i);
        app.captures_open_selected();
        assert_eq!(
            app.status, "Captured line is no longer in the scrollback",
            "entry {i}"
        );
        assert!(app.terminals[0].selection().is_none(), "entry {i}");
    }
    app.captures.select_index(3);
    app.captures_open_selected();
    assert!(
        app.terminals[0].selection_text().contains("err-7 broke"),
        "the copy printed after Clear is found: {}",
        app.status
    );
}

/// Run `before`, then a full-screen program that the pane is resized to 40
/// columns under (using `triggers` JSON), then `after` once it exits (#1450).
fn app_resized_under_a_full_screen_program_with(
    triggers: &str,
    before: &str,
    want: usize,
    after: &str,
) -> (tempfile::TempDir, App) {
    let (tmp, mut app) = app_with_triggers(
        triggers,
        &format!(
            "{before}; printf '\\033[?1049h'; read y; printf '\\033[?1049l'; {after}; echo back"
        ),
        want,
    );
    let wait = |app: &mut App, what: &str, done: &dyn Fn(&App) -> bool| {
        crate::test_budget::await_spawned(
            crate::test_budget::tests::SHELL_PAINT_BASE,
            what,
            || {
                app.drain_terminal_bells();
                done(app)
            },
        );
    };
    wait(&mut app, "the full-screen program", &|app| {
        app.terminals[0].alt_screen()
    });
    app.terminals[0].resize(40, 24);
    app.terminals[0].write_input(b"\n");
    wait(&mut app, "the shell back on the primary screen", &|app| {
        !app.terminals[0].alt_screen()
            && app.terminals[0]
                .grid_lines()
                .0
                .iter()
                .any(|l| l.trim_end() == "back")
    });
    (tmp, app)
}

/// #1450: resizing under a full-screen program re-wraps the hidden primary grid,
/// yet multiple triggers firing on repeated copies still locate each entry's own
/// printed line by line order (not entry count or newest copy).
#[test]
fn full_screen_resize_preserves_capture_copies_with_multiple_triggers() {
    let both = r#"[
        { "regex": "err-(\\d+)", "action": "capture", "message": "boom \\1" },
        { "regex": "broke", "action": "capture", "message": "broke" }
    ]"#;
    let long = "printf '%0200d\\n' 0";
    let (_tmp, mut app) = app_resized_under_a_full_screen_program_with(
        both,
        &format!(
            "echo ${{e}}-7 broke; echo first; {long}; echo ${{e}}-7 broke; echo second; \
             {long}; {long}; {long}"
        ),
        4,
        "true",
    );
    for (i, next) in ["first", "first", "second", "second"]
        .into_iter()
        .enumerate()
    {
        app.captures.select_index(i);
        app.captures_open_selected();
        let line = app.terminals[0]
            .selection()
            .unwrap_or_else(|| panic!("entry {i}: {}", app.status))
            .anchor
            .0;
        let (lines, top) = app.terminals[0].grid_lines();
        assert_eq!(
            lines[(line - top) as usize + 1].trim_end(),
            next,
            "entry {i} selects its own copy"
        );
    }
}

/// #1450: after a resize under a full-screen program, a copy rotated off
/// scrollback is not stood in for by its repeat, and a subsequent RIS reset
/// (`\033c`) drops remaining captures even if uncaptured text starts the same.
#[test]
fn full_screen_resize_handles_eviction_and_ris_reset() {
    let exact =
        r#"[ { "regex": "^err-(\\d+) broke$", "action": "capture", "message": "boom \\1" } ]"#;
    let (_tmp, mut app) = app_resized_under_a_full_screen_program_with(
        exact,
        "echo ${e}-7 broke; yes 'filler line' | head -n 4995; echo ${e}-7 broke; echo second",
        2,
        "yes 'filler line' | head -n 100; echo back; read z; printf '\\033c'; echo ${e}-7 broke again; echo ris_done",
    );
    // Phase 1: copy 0 rotated off after full-screen resize; copy 1 is still found.
    let (lines, _) = app.terminals[0].grid_lines();
    assert_eq!(
        lines
            .iter()
            .filter(|l| l.starts_with("err-7 broke"))
            .count(),
        1,
        "precondition: first copy rotated off scrollback"
    );
    app.captures.select_index(0);
    app.captures_open_selected();
    assert_eq!(app.status, "Captured line is no longer in the scrollback");
    assert!(app.terminals[0].selection().is_none());
    app.captures.select_index(1);
    app.captures_open_selected();
    assert!(app.terminals[0].selection_text().contains("err-7 broke"));

    // Phase 2: RIS reset drops entry 1 despite a later uncaptured matching prefix.
    app.terminals[0].clear_selection();
    app.terminals[0].write_input(b"\n");
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "the RIS reset and post-reset output",
        || {
            app.drain_terminal_bells();
            app.terminals[0]
                .grid_lines()
                .0
                .iter()
                .any(|l| l.trim_end() == "ris_done")
        },
    );
    assert_eq!(app.captures.len(), 2, "post-RIS line is not captured");
    app.captures.select_index(1);
    app.captures_open_selected();
    assert_eq!(app.status, "Captured line is no longer in the scrollback");
    assert!(app.terminals[0].selection().is_none());
}

/// #1450: jumping to a captured line expands and focuses a folded pane that
/// owns it, and falls back to the newest text match in the active pane when the
/// original pane has closed.
#[test]
fn capture_jump_reveals_folded_pane_and_falls_back_when_pane_closed() {
    let (tmp, mut app, mut term) = app_with_terminal_panes(3);
    // Silent child so no live shell prompt lands on the cursor row and shifts
    // `feed_bytes_for_test` output off column 0, where `find_captured_line`
    // matches by prefix (#1450).
    app.terminals[1] = crate::widgets::terminal::PtyTerminal::new_running(
        "/bin/sh",
        &[String::from("-c"), String::from("exec sleep 60")],
        tmp.path(),
    )
    .unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let pid = app.terminals[1]
        .shell_pid()
        .expect("a real shell to key on");
    app.terminals[1].feed_bytes_for_test(b"a captured line worth jumping to\r\n");
    app.toggle_terminal_collapse(1);
    assert!(app.terminals[1].collapsed);
    assert_ne!(app.active_terminal, 1);

    app.captures.push(crate::widgets::captures::CapturedLine {
        pane: String::from("build"),
        shell_pid: Some(pid),
        message: String::from("captured"),
        line: String::from("a captured line worth jumping to"),
        anchor: None,
    });
    app.captures_open_selected();
    assert_eq!(
        app.active_terminal, 1,
        "jump lands on the pane holding the capture"
    );
    assert!(
        !app.terminals[1].collapsed,
        "folded target pane is revealed"
    );

    // Closed pane: anchor from another pane is ignored and active pane matches by text.
    app.terminals[1].feed_bytes_for_test(b"a line from a closed pane\r\n");
    app.captures.push(crate::widgets::captures::CapturedLine {
        pane: String::from("gone"),
        shell_pid: None,
        message: String::from("captured"),
        line: String::from("a line from a closed pane"),
        anchor: Some(u64::MAX),
    });
    app.captures.select_index(1);
    app.captures_open_selected();
    assert!(
        app.terminals[1]
            .selection_text()
            .contains("a line from a closed pane"),
        "{}",
        app.status
    );
}

/// #1458: re-rooting an untouched panel restores the incoming workspace's saved
/// pane layout, names, and active index while dropping outgoing pane-bound
/// state (copy mode and parked undo-close PTYs).
#[test]
fn change_workspace_root_restores_saved_layout_and_drops_outgoing_state() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a");
    let b = tmp.path().join("b");
    let b_sub = b.join("sub");
    std::fs::create_dir(&a).unwrap();
    std::fs::create_dir(&b).unwrap();
    std::fs::create_dir(&b_sub).unwrap();
    let session_path = tmp.path().join("sessions.json");
    crate::terminal_session::save_for_root(
        &session_path,
        &b.display().to_string(),
        crate::terminal_session::SessionRecord {
            panes: vec![
                crate::terminal_session::PaneRecord {
                    host: None,
                    cwd: b.display().to_string(),
                    name: None,
                    transcript: Vec::new(),
                    lane: None,
                },
                crate::terminal_session::PaneRecord {
                    host: None,
                    cwd: b_sub.display().to_string(),
                    name: Some(String::from("srv")),
                    transcript: Vec::new(),
                    lane: None,
                },
            ],
            active: 1,
        },
    )
    .unwrap();

    let mut app = App::new(a.clone()).unwrap();
    app.terminal_session_path = session_path;
    app.terminal_restore_respawns = true;
    // Park an undo-close entry (split writes no input into pane 0, keeping the
    // panel pristine) and open copy mode on the surviving pane.
    app.split_terminal().unwrap();
    assert!(app.close_terminal_at(1));
    assert!(!app.closed_terminals.is_empty());
    app.open_terminal_copy_mode();
    assert!(app.terminal_copy_mode.is_some());

    app.change_workspace_root(b.clone());
    app.settle_workspace_load();

    assert_eq!(app.terminals.len(), 2, "saved layout restored");
    assert_eq!(app.terminals[1].label(), "srv", "names restored");
    assert_eq!(app.active_terminal, 1, "active pane restored");
    assert!(
        app.terminal_copy_mode.is_none(),
        "outgoing copy mode cleared on restore"
    );
    assert!(
        app.closed_terminals.is_empty(),
        "outgoing undo-close PTYs dropped on restore"
    );
}

#[test]
fn osc_9_4_progress_paints_a_border_gauge_and_pill_percent() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    // Pane 0 reports 46% (state 1), then a read gates the state-0 clear so
    // the test controls both phases. A second pane makes the name pill paint.
    app.terminals[0] = crate::widgets::terminal::PtyTerminal::new_running(
        "/bin/sh",
        &[
            String::from("-c"),
            String::from(
                "printf '\\033]9;4;1;46\\007'; read x; printf '\\033]9;4;0\\007'; sleep 30",
            ),
        ],
        tmp.path(),
    )
    .unwrap();
    app.terminals[0].set_manual_name(Some(String::from("bld")));
    app.terminals.push(
        crate::widgets::terminal::PtyTerminal::new_running(
            "/bin/sh",
            &[String::from("-c"), String::from("sleep 30")],
            tmp.path(),
        )
        .unwrap(),
    );
    app.terminals[1].set_manual_name(Some(String::from("idle")));
    app.focus_pane(Pane::Terminal);
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "the 1-of-46 progress report",
        || app.terminals[0].progress() == Some((1, 46)),
    );

    let backend = ratatui::backend::TestBackend::new(140, 50);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let area = app.terminals[0].last_area;
    let inner = app.terminals[0].last_inner;
    let rows = screen_char_rows(&term);
    let border_row = &rows[(area.y + area.height - 1) as usize];
    // The gauge's fill glyph contrasts with the pane's own border weight
    // (#470): a focused pane draws a heavy border, so its fill is `═`
    // against `━`; an unfocused one draws light, so its fill is `━`
    // against `─`; under a `surfaces` theme, with no border to outweigh, a
    // quarter block sits on the frame row. Counting the glyph that marks FILL
    // keeps this test about the gauge rather than about which border is in
    // force.
    let fill_glyph = if app.theme.surfaces().is_some() {
        '\u{2582}'
    } else if app.terminals[0].focused {
        '═'
    } else {
        '━'
    };
    let fill: usize = border_row
        .chars()
        .skip(inner.x as usize)
        .take(inner.width as usize)
        .filter(|c| *c == fill_glyph)
        .count();
    let expected = (inner.width as u32 * 46 / 100) as usize;
    assert!(
        expected > 0,
        "pane too narrow for the test to mean anything"
    );
    assert_eq!(
        fill, expected,
        "the bottom border must fill to 46% with heavy strokes: {border_row:?}"
    );
    let top_row = &rows[area.y as usize];
    assert!(
        top_row.contains("bld \u{b7} 46%"),
        "the name pill carries the percent: {top_row:?}"
    );
    // Croft Loch keeps the gauge on its palette: the accent eased into the
    // canvas, not VS Code's blue. The focused pane's name is the strong ink.
    if let Some(t) = crate::theme::tones(app.theme) {
        let buf = term.backend().buffer();
        let quiet = crate::gradient::rgb_color(crate::gradient::lerp_rgb(t.accent, t.canvas, 0.25));
        assert_eq!(buf[(inner.x, area.y + area.height - 1)].fg, quiet);
        let b = (area.x..area.right())
            .find(|&x| buf[(x, area.y)].symbol() == "b")
            .unwrap();
        assert!(app.terminals[0].focused);
        assert_eq!(buf[(b, area.y)].fg, t.strong(), "the focused pane's name");
        let other = app.terminals[1].last_area;
        let i = (other.x..other.right())
            .find(|&x| buf[(x, other.y)].symbol() == "i")
            .expect("the other pane's name");
        assert_eq!(buf[(i, other.y)].fg, t.muted(), "an unfocused pane's name");
    }

    // State 0 clears: the gauge and the pill percent both vanish.
    app.terminals[0].write_input(b"\n");
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "state 0 to clear the progress",
        || app.terminals[0].progress().is_none(),
    );
    term.draw(|f| app.render(f)).unwrap();
    let rows = screen_char_rows(&term);
    let border_row = &rows[(area.y + area.height - 1) as usize];
    // No FILL glyph remains. `━` is the border's own glyph on a focused
    // pane (#470), so a literal check here would fail on an intact border
    // rather than on a leftover gauge.
    assert!(
        !border_row.contains(fill_glyph),
        "a cleared gauge restores the plain border: {border_row:?}"
    );
    assert!(
        !rows[area.y as usize].contains("46%"),
        "the pill percent must clear too"
    );
}

/// #257: `Cmd+K D` dumps scrollback to a pid- and uid-scoped pinned `.log`
/// rendered log tab preserving ANSI colours without trailing blank padding,
/// refreshes on a second dump, and keeps same-labelled panes in separate files.
#[test]
fn cmd_k_d_scrollback_dump_renders_colours_pins_updates_and_separates_panes() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.scrollback_dir = tmp.path().join("dumps");
    let pane0 = crate::widgets::terminal::PtyTerminal::new_running(
        "/bin/sh",
        &[
            String::from("-c"),
            String::from(
                "s=QQ; printf \"\\033[32m${s}GREEN\\033[0m rest\\n\"; read line; \
                 printf \"\\033[32m${s}TWO\\033[0m\\n\"; sleep 30",
            ),
        ],
        tmp.path(),
    )
    .unwrap();
    let pane1 = crate::widgets::terminal::PtyTerminal::new_running(
        "/bin/sh",
        &[
            String::from("-c"),
            String::from("s=QQ; printf \"\\033[32m${s}OTHER\\033[0m\\n\"; sleep 30"),
        ],
        tmp.path(),
    )
    .unwrap();
    app.terminals = vec![pane0, pane1];
    app.terminals[0].set_manual_name(Some(String::from("bldlog")));
    app.terminals[1].set_manual_name(Some(String::from("bldlog")));
    for (i, needle) in [(0, "QQGREEN rest"), (1, "QQOTHER")] {
        crate::test_budget::await_spawned(
            crate::test_budget::tests::SHELL_PAINT_BASE,
            "pane coloured output",
            || {
                app.terminals[i]
                    .grid_lines()
                    .0
                    .iter()
                    .any(|l| l.contains(needle))
            },
        );
    }

    // First dump via Cmd+K d: focuses editor, pinned .log under scrollback_dir,
    // pid-scoped name, preserves symbolic green, and trims blank tail.
    app.active_terminal = 0;
    app.focus_pane(Pane::Terminal);
    assert!(app.handle_cmd_k_chord(key(KeyCode::Char('d'), KeyModifiers::NONE)));
    assert!(matches!(app.focus, Pane::Editor));
    let first = app.editor.path.clone().expect("dump has a path");
    let fname = first.file_name().unwrap().to_string_lossy();
    assert!(
        first.starts_with(&app.scrollback_dir)
            && first.extension().is_some_and(|e| e == "log")
            && first.is_file(),
        "dump must be a .log on disk under scrollback_dir: {first:?}"
    );
    assert!(
        fname.contains("bldlog")
            && fname.contains("scrollback")
            && fname.contains(&format!("-{}-", std::process::id())),
        "dump name must include label, scrollback, and pid: {fname}"
    );
    let idx = app.editor.find_tab_with_path(&first).unwrap();
    assert!(
        !app.editor.is_preview(idx),
        "dump tab must be pinned, not preview"
    );

    let text: Vec<String> = {
        let log = app.editor.log.as_mut().expect("opens in rendered log view");
        log.finish_index();
        let n = log.len();
        log.ensure(0, n).unwrap();
        let row = (0..n)
            .find(|&i| {
                log.visible_text(i)
                    .is_some_and(|t| t.contains("QQGREEN rest"))
            })
            .expect("coloured row present");
        let line = log.line(row).expect("row parsed");
        let green = line
            .spans
            .iter()
            .find(|s| line.text[s.start..s.end].contains("QQGREEN"))
            .unwrap_or_else(|| panic!("span colours green run: {:?}", line.spans));
        assert_eq!(
            green.style.fg,
            Some(crate::ansi_text::AnsiColor::Indexed(2))
        );
        (0..n)
            .map(|i| log.visible_text(i).unwrap_or("").to_string())
            .collect()
    };
    let blank_tail = text
        .iter()
        .rev()
        .take_while(|l| l.trim().is_empty())
        .count();
    assert!(
        blank_tail <= 1,
        "unused live rows padded tail: {blank_tail}"
    );

    // Second dump of pane 0 reflects new output rather than stale index.
    app.terminals[0].write_input(b"\n");
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "second coloured row",
        || {
            app.terminals[0]
                .grid_lines()
                .0
                .iter()
                .any(|l| l.contains("QQTWO"))
        },
    );
    app.focus_pane(Pane::Terminal);
    app.open_scrollback_in_editor();
    let refreshed: Vec<String> = {
        let log = app.editor.log.as_mut().expect("second dump rendered log");
        log.finish_index();
        let n = log.len();
        log.ensure(0, n).unwrap();
        (0..n)
            .map(|i| log.visible_text(i).unwrap_or("").to_string())
            .collect()
    };
    assert!(
        refreshed.iter().any(|l| l.contains("QQTWO")),
        "second dump shows new row: {refreshed:?}"
    );

    // Same-labelled pane 1 dumps to a separate file and preserves pane 0's tab.
    app.active_terminal = 1;
    app.focus_pane(Pane::Terminal);
    app.open_scrollback_in_editor();
    let second = app.editor.path.clone().expect("second dump path");
    assert_ne!(first, second, "one file per pane uid, not per label");
    assert!(first.is_file() && second.is_file());
    assert!(app.editor.find_tab_with_path(&first).is_some());
}

/// Re-dumping scrollback leaves user-blanked split groups alone and prunes only
/// an inactive group emptied by closing the previous dump tab.
#[test]
fn scrollback_dump_group_pruning_keeps_user_blank_groups() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.scrollback_dir = tmp.path().join("dumps");
    app.terminals[0] = crate::widgets::terminal::PtyTerminal::new_running(
        "/bin/sh",
        &[
            String::from("-c"),
            String::from("s=QQ; printf \"\\033[32m${s}KEEP\\033[0m\\n\"; read line; sleep 30"),
        ],
        tmp.path(),
    )
    .unwrap();
    app.focus_pane(Pane::Terminal);
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "the coloured row",
        || {
            app.terminals[0]
                .grid_lines()
                .0
                .iter()
                .any(|l| l.contains("QQKEEP"))
        },
    );
    app.open_scrollback_in_editor();

    // [A(dump, focused) | B(blank, inactive)]: re-dump keeps B alive.
    app.split_editor();
    assert!(app.editor_layout.is_split());
    app.editor.close_tab(0);
    assert!(app.editor.is_blank_initial());
    app.focus_editor_group(true);
    assert!(app.editor.path.is_some());
    assert!(
        app.editor_layout
            .inactive_groups()
            .any(|g| g.is_blank_initial())
    );
    app.focus_pane(Pane::Terminal);
    app.open_scrollback_in_editor();
    assert!(
        app.editor_layout.is_split(),
        "a blank group this dump did not empty survives it"
    );

    // Split A again: [[A(dump) | C(focused)] | B(blank)] -> re-dump prunes only A.
    app.split_editor();
    let inactive = app.editor_layout.inactive_groups().collect::<Vec<_>>();
    assert_eq!(inactive.len(), 2);
    assert!(
        inactive.iter().any(|g| g.is_blank_initial())
            && inactive.iter().any(|g| g
                .find_tab_with_path(app.editor.path.as_ref().unwrap())
                .is_some())
    );
    app.focus_pane(Pane::Terminal);
    app.open_scrollback_in_editor();
    let inactive = app.editor_layout.inactive_groups().collect::<Vec<_>>();
    assert!(app.editor_layout.is_split());
    assert_eq!(inactive.len(), 1, "only the emptied group is pruned");
    assert!(
        inactive[0].is_blank_initial(),
        "the user's blank group survives"
    );
}

/// Scrollback dump gating and fallbacks: colour past the 8 KiB sniff prefix
/// stays plain, redact rules mask matching rows on disk (stripping only their
/// colour), and an unwritable `scrollback_dir` falls back to a plain buffer.
#[test]
fn scrollback_dump_redacts_sniffs_and_falls_back_when_unwritable() {
    // Pure 8 KiB sniff-prefix gate.
    let plain: Vec<String> = (0..400)
        .map(|i| format!("plain row {i:04} with padding text"))
        .collect();
    let mut late = plain.clone();
    late.push(String::from("\x1b[32mlate colour\x1b[0m"));
    assert!(late.iter().map(|r| r.len() + 1).take(400).sum::<usize>() > 8192);
    assert!(!scrollback_opens_as_log(&late));
    let mut early = vec![String::from("\x1b[32mearly colour\x1b[0m")];
    early.extend(plain.iter().cloned());
    assert!(scrollback_opens_as_log(&early));
    assert!(!scrollback_opens_as_log(&plain));

    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.scrollback_dir = tmp.path().join("dumps");
    app.triggers = std::sync::Arc::new(crate::triggers::TriggerSet::from_json(
        r#"[{ "regex": "token \\S+", "action": "redact" }]"#,
    ));
    app.terminals[0] = crate::widgets::terminal::PtyTerminal::new_running(
        "/bin/sh",
        &[
            String::from("-c"),
            String::from(
                "s=QQ; printf \"\\033[32m${s}SAFE\\033[0m\\n\"; \
                 printf \"\\033[31mtoken ${s}SECRET99\\033[0m\\n\"; sleep 30",
            ),
        ],
        tmp.path(),
    )
    .unwrap();
    app.focus_pane(Pane::Terminal);
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "both rows",
        || {
            app.terminals[0]
                .grid_lines()
                .0
                .iter()
                .any(|l| l.contains("QQSECRET99"))
        },
    );

    // On disk: secret masked without escapes, neighbour keeps green SGR.
    app.open_scrollback_in_editor();
    let path = app.editor.path.clone().expect("dump path");
    let on_disk = std::fs::read_to_string(&path).unwrap();
    assert!(!on_disk.contains("QQSECRET99"));
    let masked_row = on_disk
        .lines()
        .find(|l| l.contains(crate::triggers::MASK))
        .expect("matching row is written masked");
    assert!(!masked_row.contains('\x1b'));
    let safe_row = on_disk
        .lines()
        .find(|l| l.contains("QQSAFE"))
        .expect("neighbour row present");
    assert!(safe_row.contains("\x1b[32m"));

    // Unwritable dir falls back to a plain scratch buffer and explains why.
    let blocker = tmp.path().join("blocker");
    std::fs::write(&blocker, "not a dir").unwrap();
    app.scrollback_dir = blocker.join("dumps");
    app.focus_pane(Pane::Terminal);
    app.open_scrollback_in_editor();
    assert!(app.editor.log.is_none(), "no rendered log view opened");
    assert!(app.editor.lines.iter().any(|l| l.contains("QQSAFE")));
    assert!(!app.editor.lines.iter().any(|l| l.contains("QQSECRET99")));
    assert!(
        app.status.starts_with("Rendered scrollback unavailable"),
        "status was: {:?}",
        app.status
    );
}

/// On Unix, scrollback dump dirs/files are created owner-only (`0700`/`0600`)
/// and subsequent dumps reap stale dump files belonging to exited processes
/// while preserving live-pid, non-dump, and out-of-`pid_t`-range files.
#[cfg(unix)]
#[test]
fn scrollback_dump_unix_permissions_and_dead_pid_reaping() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.scrollback_dir = tmp.path().join("dumps");
    app.terminals[0] = crate::widgets::terminal::PtyTerminal::new_running(
        "/bin/sh",
        &[
            String::from("-c"),
            String::from("s=QQ; printf \"\\033[32m${s}SEC\\033[0m\\n\"; sleep 30"),
        ],
        tmp.path(),
    )
    .unwrap();
    app.focus_pane(Pane::Terminal);
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "the coloured row",
        || {
            app.terminals[0]
                .grid_lines()
                .0
                .iter()
                .any(|l| l.contains("QQSEC"))
        },
    );

    // First dump creates the dir (0700) and file (0600).
    app.open_scrollback_in_editor();
    let path = app.editor.path.clone().expect("dump path");
    let file_mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    let dir_mode = std::fs::metadata(&app.scrollback_dir)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(file_mode, 0o600, "dump file is owner-only");
    assert_eq!(dir_mode, 0o700, "dump dir is owner-only");

    // Seed dead-pid, live-pid, unrelated, and overflowing-pid files, then re-dump.
    let mut child = std::process::Command::new("true").spawn().unwrap();
    child.wait().unwrap();
    let dead = app
        .scrollback_dir
        .join(format!("shell-{}-1-scrollback.log", child.id()));
    std::fs::write(&dead, "gone").unwrap();
    let live = app
        .scrollback_dir
        .join(format!("shell-{}-99-scrollback.log", std::process::id()));
    std::fs::write(&live, "mine").unwrap();
    let other = app.scrollback_dir.join("notes.txt");
    std::fs::write(&other, "not a dump").unwrap();
    let huge = app.scrollback_dir.join("shell-4294967295-1-scrollback.log");
    std::fs::write(&huge, "?").unwrap();

    app.focus_pane(Pane::Terminal);
    app.open_scrollback_in_editor();
    assert!(app.editor.path.is_some());
    assert!(!dead.exists(), "dead process dump is reaped");
    assert!(live.exists(), "live process dump stays");
    assert!(other.exists(), "non-dump file untouched");
    assert!(huge.exists(), "pid outside pid_t left alone");
}

#[test]
fn a_plain_click_on_the_prompt_row_moves_the_shell_cursor() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let sink = tmp.path().join("clicks.bin");
    // The shell's `dd` captures exactly what the click writes to the PTY.
    let script = format!(
        "h=hello; printf '\\033]133;A\\007$ \\033]133;B\\007'; printf \"${{h}}-world\"; stty raw -echo 2>/dev/null; dd bs=1 count=33 of={} 2>/dev/null; sleep 30",
        sink.display()
    );
    app.terminals[0] = crate::widgets::terminal::PtyTerminal::new_running(
        "/bin/sh",
        &[String::from("-c"), script],
        tmp.path(),
    )
    .unwrap();
    app.focus_pane(Pane::Terminal);
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "the prompt text",
        || {
            app.terminals[0]
                .grid_lines()
                .0
                .iter()
                .any(|l| l.contains("hello-world"))
        },
    );
    let backend = ratatui::backend::TestBackend::new(120, 40);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let inner = app.terminals[0].last_inner;
    let (lines, top) = app.terminals[0].grid_lines();
    let vrow = (lines
        .iter()
        .position(|l| l.contains("hello-world"))
        .unwrap() as i32
        + top) as u16;
    let (x, y) = (inner.x + 2, inner.y + vrow);
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), x, y));
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), x, y));
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "the click's arrow keys to reach the shell (33 bytes)",
        || std::fs::read(&sink).unwrap_or_default().len() == 33,
    );
    assert_eq!(
        std::fs::read(&sink).unwrap(),
        b"\x1b[D".repeat(11),
        "eleven left-arrows bring the cursor from after 'd' to 'h'"
    );
}

/// Application cursor keys (DECCKM, `\e[?1h`): arrows and Home/End reach an
/// app-cursor child as SS3 (`\eOA`…) individually, and broadcast input encodes
/// per-pane cursor mode (normal pane gets CSI, DECCKM pane gets SS3).
#[test]
fn app_cursor_mode_encodes_ss3_individually_and_per_pane_on_broadcast() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let sink_norm = tmp.path().join("norm.bin");
    let sink_single = tmp.path().join("single.bin");
    let sink_bcast = tmp.path().join("bcast.bin");
    // Runtime-assembled sentinel because the pane header echoes the script text.
    let script_norm = format!(
        "s=REA; printf \"${{s}}DY_MARK\"; stty raw -echo 2>/dev/null; dd bs=1 count=3 of={} 2>/dev/null; sleep 30",
        sink_norm.display()
    );
    let script_decckm = format!(
        "s=REA; printf '\\033[?1h'; printf \"${{s}}DY_MARK\"; stty raw -echo 2>/dev/null; dd bs=1 count=18 of={} 2>/dev/null; dd bs=1 count=3 of={} 2>/dev/null; sleep 30",
        sink_single.display(),
        sink_bcast.display()
    );
    app.terminals[0] = crate::widgets::terminal::PtyTerminal::new_running(
        "/bin/sh",
        &[String::from("-c"), script_norm],
        tmp.path(),
    )
    .unwrap();
    app.terminals.push(
        crate::widgets::terminal::PtyTerminal::new_running(
            "/bin/sh",
            &[String::from("-c"), script_decckm],
            tmp.path(),
        )
        .unwrap(),
    );
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "both children to reach their prompts",
        || {
            app.terminals
                .iter()
                .all(|t| t.grid_lines().0.iter().any(|l| l.contains("READY_MARK")))
        },
    );

    // Single-pane DECCKM: all 6 cursor keys arrive as SS3.
    app.active_terminal = 1;
    app.broadcast_input = false;
    app.focus_pane(Pane::Terminal);
    for code in [
        KeyCode::Up,
        KeyCode::Down,
        KeyCode::Right,
        KeyCode::Left,
        KeyCode::Home,
        KeyCode::End,
    ] {
        app.handle_terminal_key(key(code, KeyModifiers::NONE));
    }
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "the six SS3 key presses (18 bytes)",
        || std::fs::read(&sink_single).unwrap_or_default().len() == 18,
    );
    assert_eq!(
        std::fs::read(&sink_single).unwrap(),
        b"\x1bOA\x1bOB\x1bOC\x1bOD\x1bOH\x1bOF",
        "DECCKM is on: keys must arrive in the SS3 application form"
    );

    // Broadcast across mixed panes: normal pane gets CSI, DECCKM pane gets SS3.
    app.active_terminal = 0;
    app.broadcast_input = true;
    app.handle_terminal_key(key(KeyCode::Up, KeyModifiers::NONE));
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "the broadcast to reach both panes (3 bytes each)",
        || {
            std::fs::read(&sink_norm).unwrap_or_default().len() == 3
                && std::fs::read(&sink_bcast).unwrap_or_default().len() == 3
        },
    );
    assert_eq!(
        std::fs::read(&sink_norm).unwrap(),
        b"\x1b[A",
        "normal-mode pane must get the CSI form"
    );
    assert_eq!(
        std::fs::read(&sink_bcast).unwrap(),
        b"\x1bOA",
        "DECCKM pane must get the SS3 form"
    );
}

#[test]
fn host_accent_rules_dress_matching_panes() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.set_host_accents(&[crate::prefs::HostAccentRule {
        pattern: String::from("prod-*"),
        accent: None, // defaults to the danger red
        badge: Some(String::from("PROD")),
    }]);
    // Pane 0 reports a production hostname over OSC 7; pane 1 stays plain.
    app.terminals[0] = crate::widgets::terminal::PtyTerminal::new_running(
        "/bin/sh",
        &[
            String::from("-c"),
            String::from("printf '\\033]7;file://prod-db-1/tmp\\007'; sleep 30"),
        ],
        tmp.path(),
    )
    .unwrap();
    app.terminals[0].set_manual_name(Some(String::from("db")));
    app.terminals.push(
        crate::widgets::terminal::PtyTerminal::new_running(
            "/bin/sh",
            &[String::from("-c"), String::from("sleep 30")],
            tmp.path(),
        )
        .unwrap(),
    );
    app.focus_pane(Pane::Terminal);
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "the OSC 7 host",
        || app.terminals[0].shell_host().as_deref() == Some("prod-db-1"),
    );
    let backend = ratatui::backend::TestBackend::new(140, 40);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    term.draw(|f| app.render(f)).unwrap();

    let area = app.terminals[0].last_area;
    let red = Some(ratatui::style::Color::Rgb(0xf1, 0x4c, 0x4c));
    let border = term.backend().buffer()[(area.x, area.y + 1)].style();
    assert_eq!(
        border.fg, red,
        "a matching pane's border wears the accent color"
    );
    let inner = app.terminals[0].last_inner;
    let top_row: String = (inner.x..inner.x + inner.width)
        .map(|x| {
            term.backend().buffer()[(x, inner.y)]
                .symbol()
                .chars()
                .next()
                .unwrap_or(' ')
        })
        .collect();
    assert!(
        top_row.contains("PROD"),
        "the badge watermark sits on the pane's top row: {top_row:?}"
    );
    let pill_row: String = (area.x..area.x + area.width)
        .map(|x| {
            term.backend().buffer()[(x, area.y)]
                .symbol()
                .chars()
                .next()
                .unwrap_or(' ')
        })
        .collect();
    assert!(
        pill_row.contains("\u{26a0} db"),
        "the name pill carries the warning mark: {pill_row:?}"
    );

    // The plain pane keeps croft's normal border color.
    let other = app.terminals[1].last_area;
    let other_border = term.backend().buffer()[(other.x, other.y + 1)].style();
    assert_ne!(
        other_border.fg, red,
        "a non-matching pane must not wear the accent"
    );
}

#[test]
fn alt_screen_upward_drag_through_the_real_mouse_pipeline_selects_upward() {
    // Field report: mouse-down on a word mid-pane inside Claude Code,
    // drag UP, and the highlight ran DOWNWARD instead — the drift math
    // measured against the selection's top, which mid-drag is the pointer,
    // so every event "corrected" a phantom shift and walked the anchor
    // down. Reproduce through the production dispatch: an alt-screen
    // mouse-tracking app, a press mid-pane, upward drags, with app
    // repaints (animated status row) and renders between every event.
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let backend = ratatui::backend::TestBackend::new(120, 40);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    term.draw(|f| app.render(f)).unwrap();

    // Few enough rows that nothing scrolls in the pane's alt grid. The
    // modes are Claude Code's own pair: click-only 1000 with SGR 1006. Since
    // #474 the press is forwarded to such a child, but a drag is croft's
    // selection because the child never asked for motion -- under 1002 this
    // same plain drag would be the app's and Shift would be needed.
    let mut screen = String::from("\x1b[?1049h\x1b[?1000h\x1b[?1006h\x1b[H\x1b[2J");
    for i in 0..6 {
        screen.push_str(&format!("transcript line number {i:02}\r\n"));
    }
    screen.push_str("tokens 100");
    app.terminal().feed_bytes_for_test(screen.as_bytes());

    let area = app.terminal().last_area;
    assert!(area.height > 9, "terminal pane must be real: {area:?}");
    let (ix, iy) = (area.x + 1, area.y + 1);
    // Press on grid row 4, then drag up to rows 3 and 2, the app
    // repainting its animated row and croft rendering between events.
    app.handle_mouse(crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
        column: ix,
        row: iy + 4,
        modifiers: KeyModifiers::NONE,
    });
    term.draw(|f| app.render(f)).unwrap();
    for (step, drag_row) in [iy + 3, iy + 2].into_iter().enumerate() {
        app.terminal()
            .feed_bytes_for_test(format!("\x1b[7;1Htokens 10{step}\x1b[K").as_bytes());
        app.handle_mouse(crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Drag(crossterm::event::MouseButton::Left),
            column: ix,
            row: drag_row,
            modifiers: KeyModifiers::NONE,
        });
        term.draw(|f| app.render(f)).unwrap();
    }
    let sel = app.terminal().selection().expect("drag built a selection");
    let (sr, _, er, _) = sel.normalised();
    assert_eq!(
        (sr, er),
        (2, 4),
        "dragging up two rows from row 4 must select rows 2..=4, never run downward: {sel:?}"
    );
    app.handle_mouse(crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::Up(crossterm::event::MouseButton::Left),
        column: ix,
        row: iy + 2,
        modifiers: KeyModifiers::NONE,
    });
    let sel = app
        .terminal()
        .selection()
        .expect("selection survives release");
    let (sr, _, er, _) = sel.normalised();
    assert_eq!(
        (sr, er),
        (2, 4),
        "release must not move the selection: {sel:?}"
    );
    assert_eq!(
        app.terminal().selection_text(),
        "transcript line number 02\ntranscript line number 03\nt",
        "the extracted text names the rows the pointer actually crossed"
    );
}

/// A keystroke into a fresh, not-yet-attached pane of a live file (a split
/// or reopen holding stale disk text) used to land in the stale buffer and
/// be silently wiped when the attach pass seeded the pane one tick later.
/// The bootstrap input gate must cover this window too: refuse the key
/// with a hint instead of losing it.
#[test]
fn typing_into_an_unattached_pane_of_a_live_file_is_gated_not_wiped() {
    use std::time::{Duration, Instant};
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("f.txt");
    std::fs::write(&file, "hello world").unwrap();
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
    let mut owner = App::new(tmp.path().to_path_buf()).unwrap();
    owner.collab.config = Some((socket.clone(), crate::collab::CollabRole::Owner));
    let mut guest = App::new(tmp.path().to_path_buf()).unwrap();
    guest.collab.config = Some((socket.clone(), crate::collab::CollabRole::Guest));
    owner.open_file_at_launch(&file);
    guest.open_file_at_launch(&file);
    let pump_until =
        |owner: &mut App, guest: &mut App, what: &str, done: &dyn Fn(&App, &App) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !done(owner, guest) {
                assert!(Instant::now() < deadline, "never settled: {what}");
                owner.poll_collab();
                guest.poll_collab();
                std::thread::sleep(Duration::from_millis(5));
            }
        };
    pump_until(&mut owner, &mut guest, "bootstrap", &|_, g| {
        g.collab
            .session
            .as_ref()
            .is_some_and(|s| s.is_live("f.txt"))
    });
    guest.editor.insert_str("SESSION ");
    pump_until(&mut owner, &mut guest, "session edit converges", &|o, g| {
        o.editor.lines == g.editor.lines && o.editor.lines[0].contains("SESSION")
    });

    // The split duplicate holds stale disk text and has not attached yet;
    // a keystroke arriving before the next tick must be refused, not
    // absorbed into text the attach pass is about to replace.
    guest.split_editor_dir(crate::app::editor_layout::SplitDir::Horizontal, true);
    guest
        .handle_key(key(KeyCode::Char('x'), KeyModifiers::NONE))
        .unwrap();
    assert!(
        !guest.editor.lines.join("\n").contains('x'),
        "the keystroke went into a stale unattached pane and will be wiped"
    );
    pump_until(&mut owner, &mut guest, "the split pane seeds", &|o, g| {
        g.editor.lines == o.editor.lines && g.editor.lines[0].contains("SESSION")
    });
    assert!(
        !owner.editor.lines.join("\n").contains('x'),
        "the gated keystroke must not reach the session"
    );
}

/// Copy-mode `e` wraps across line ends and skips blank rows to the next word
/// end, and copy-mode keystrokes re-anchor cleanly when output streams between
/// presses.
#[test]
fn copy_mode_word_end_wrapping_and_streaming_reanchor() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.terminals[0] = crate::widgets::terminal::PtyTerminal::new_running(
        "/bin/sleep",
        &[String::from("30")],
        tmp.path(),
    )
    .unwrap();
    app.focus_pane(Pane::Terminal);
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    term.draw(|f| app.render(f)).unwrap();

    // `e` wraps from a row's last word to the next row's first word end.
    app.terminals[0].feed_bytes_for_test(b"\r\nalpha beta\r\nnext word");
    app.open_terminal_copy_mode();
    app.handle_terminal_copy_mode_key(key(KeyCode::Char('k'), KeyModifiers::NONE));
    app.handle_terminal_copy_mode_key(key(KeyCode::Char('0'), KeyModifiers::NONE));
    app.handle_terminal_copy_mode_key(key(KeyCode::Char('e'), KeyModifiers::NONE));
    let st = app.terminal_copy_mode.as_ref().unwrap();
    let first_row = st.line;
    assert_eq!(st.col, 4, "first e lands on the end of 'alpha'");
    app.handle_terminal_copy_mode_key(key(KeyCode::Char('e'), KeyModifiers::NONE));
    assert_eq!(
        app.terminal_copy_mode.as_ref().unwrap().col,
        9,
        "second e lands on the end of 'beta'"
    );
    app.handle_terminal_copy_mode_key(key(KeyCode::Char('e'), KeyModifiers::NONE));
    let st = app.terminal_copy_mode.as_ref().unwrap();
    assert_eq!(st.line, first_row + 1, "e wraps to the next row");
    assert_eq!(st.col, 3, "and lands on the end of 'next'");
    app.handle_terminal_copy_mode_key(key(KeyCode::Esc, KeyModifiers::NONE));

    // `e` skips blank rows to land on the next word's end.
    app.terminals[0].feed_bytes_for_test(b"\r\nalpha\r\n\r\n\r\nnext word");
    app.open_terminal_copy_mode();
    for _ in 0..3 {
        app.handle_terminal_copy_mode_key(key(KeyCode::Char('k'), KeyModifiers::NONE));
    }
    app.handle_terminal_copy_mode_key(key(KeyCode::Char('0'), KeyModifiers::NONE));
    app.handle_terminal_copy_mode_key(key(KeyCode::Char('e'), KeyModifiers::NONE));
    let st = app.terminal_copy_mode.as_ref().unwrap();
    let alpha_row = st.line;
    assert_eq!(st.col, 4);
    app.handle_terminal_copy_mode_key(key(KeyCode::Char('e'), KeyModifiers::NONE));
    let st = app.terminal_copy_mode.as_ref().unwrap();
    assert_eq!(st.line, alpha_row + 3, "e skips the two blank rows");
    assert_eq!(st.col, 3);
    app.handle_terminal_copy_mode_key(key(KeyCode::Esc, KeyModifiers::NONE));

    // Selection re-anchors when output streams between copy-mode keystrokes.
    let mut fill = String::new();
    for i in 0..40 {
        fill.push_str(&format!("\r\nrow-{i}"));
    }
    fill.push_str("\r\nrow-40");
    app.terminals[0].feed_bytes_for_test(fill.as_bytes());
    app.open_terminal_copy_mode();
    app.handle_terminal_copy_mode_key(key(KeyCode::Char('v'), KeyModifiers::NONE));
    let mut more = String::new();
    for i in 0..5 {
        more.push_str(&format!("\r\nx-{i}"));
    }
    app.terminals[0].feed_bytes_for_test(more.as_bytes());
    app.handle_terminal_copy_mode_key(key(KeyCode::Char('k'), KeyModifiers::NONE));
    let text = app.terminals[0].selection_text();
    assert!(
        text.contains("row-40"),
        "the selection must stay on the content the user was on, got: {text:?}"
    );
}

/// #397 & #641: quick-select labels ride the scroll clock as output (including
/// a 4-row wrapped prompt) streams below them on a maximized pane.
#[test]
fn quick_select_labels_follow_streaming_and_wrapped_prompt() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.terminals[0] = crate::widgets::terminal::PtyTerminal::new_running(
        "/bin/sleep",
        &[String::from("30")],
        tmp.path(),
    )
    .unwrap();
    app.focus_pane(Pane::Terminal);
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
    app.toggle_terminal_maximize();
    term.draw(|f| app.render(f)).unwrap();
    let inner = app.terminals[0].last_inner;
    let h = inner.height as usize;
    assert!(
        h >= 16,
        "maximized panel must leave rows for the scroll; got {h} rows"
    );

    app.terminals[0].feed_bytes_for_test("\r\n".repeat(h * 2).as_bytes());
    app.terminals[0].feed_bytes_for_test(b"\r\nhttp://drift.io");
    app.open_terminal_quick_select();
    assert!(
        app.terminal_quick_select
            .as_ref()
            .is_some_and(|s| s.hints.iter().any(|h| h.text.contains("drift.io"))),
        "staging: the URL is hinted"
    );

    let pane_text = |term: &mut ratatui::Terminal<ratatui::backend::TestBackend>, app: &mut App| {
        term.draw(|f| app.render(f)).unwrap();
        let buf = term.backend().buffer();
        let inner = app.terminals[0].last_inner;
        (inner.y..inner.y + inner.height)
            .flat_map(|y| (inner.x..inner.x + inner.width).map(move |x| (x, y)))
            .map(|(x, y)| buf[(x, y)].symbol().chars().next().unwrap_or(' '))
            .collect::<String>()
    };

    // Streaming three rows keeps a gold label covering 'h'.
    app.terminals[0].feed_bytes_for_test(b"\r\nx1\r\nx2\r\nx3");
    let joined = pane_text(&mut term, &mut app);
    assert!(
        joined.contains("ttp://drift.io") && !joined.contains("http://drift.io"),
        "label must follow streamed lines (covering 'h'): {joined:?}"
    );

    // A four-row wrapped prompt plus more rows still keeps the labelled URL visible.
    app.terminals[0]
        .feed_bytes_for_test(format!("\r\n{}", "p".repeat(inner.width as usize * 4)).as_bytes());
    let joined = pane_text(&mut term, &mut app);
    assert!(
        joined.contains("ttp://drift.io") && !joined.contains("http://drift.io"),
        "four-row wrapped prompt must not push the labelled URL off screen: {joined:?}"
    );
}

/// #64 & #360: quick-select stages soft-wrapped URLs whole without labelling
/// the wrapped path tail, skips hints inside redacted spans, and closes cleanly
/// instead of hijacking a newly activated sibling pane.
#[test]
fn quick_select_handles_wrapped_urls_redaction_and_pane_switch() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.focus_pane(Pane::Terminal);
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
    term.draw(|f| app.render(f)).unwrap();

    // Soft-wrapped URL staged whole at its head column and copied on commit (#64).
    let w = app.terminals[0].last_inner.width as usize;
    let chunk = format!("\r\n{}http://drift.io", "x".repeat(w - 6));
    app.terminals[0].feed_bytes_for_test(chunk.as_bytes());
    app.open_terminal_quick_select();
    let state = app
        .terminal_quick_select
        .as_ref()
        .expect("staging: wrapped URL");
    let url = state
        .hints
        .iter()
        .find(|h| h.text.starts_with("http://drift.io"))
        .expect("wrapped URL must be staged whole");
    assert_eq!(url.start, w - 6, "label anchors on the URL's first cell");
    assert!(!url.tail.is_empty(), "continuation row rides as a tail");
    assert!(
        !state.hints.iter().any(|h| h.text == "/drift.io"),
        "wrapped tail must not be labelled as a path fragment"
    );
    let label = url.label.clone();
    for c in label.chars() {
        app.handle_terminal_key(key(KeyCode::Char(c), KeyModifiers::NONE));
    }
    assert!(app.terminal_quick_select.is_none());
    assert!(app.status.contains("Copied"), "status was: {}", app.status);
    assert!(!app.terminals[0].has_hints_for_test());

    // Redacted spans yield no hints while neighbouring hashes still do (#360).
    app.triggers = std::sync::Arc::new(crate::triggers::TriggerSet::from_json(
        r#"[{ "regex": "token \\S+", "action": "redact" }]"#,
    ));
    let pane1 = crate::widgets::terminal::PtyTerminal::new_with_transcript(
        tmp.path(),
        &[
            String::from("token deadbeefcafe0123 end"),
            String::from("commit cafebabe0123456 fixed it"),
        ],
    )
    .unwrap();
    app.insert_terminal(pane1);
    assert_eq!(app.active_terminal, 1);
    app.open_terminal_quick_select();
    let texts: Vec<&str> = app
        .terminal_quick_select
        .as_ref()
        .expect("quick select opened")
        .hints
        .iter()
        .map(|h| h.text.as_str())
        .collect();
    assert!(
        texts.iter().any(|t| t.contains("cafebabe0123456")),
        "ordinary hash is still a hint: {texts:?}"
    );
    assert!(
        !texts.iter().any(|t| t.contains("deadbeefcafe0123")),
        "hex run inside masked token is not a hint: {texts:?}"
    );
    app.handle_terminal_key(key(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.terminal_quick_select.is_none());

    // Switching panes while two-char labels are active closes quick select
    // instead of pushing hints onto the newly active sibling pane.
    app.triggers = std::sync::Arc::new(crate::triggers::TriggerSet::from_json("[]"));
    let mut feed = Vec::new();
    for i in 0..10 {
        feed.extend_from_slice(
            format!("\r\nhttp://a{i}.io http://b{i}.io http://c{i}.io").as_bytes(),
        );
    }
    feed.extend_from_slice(b"\r\n");
    app.terminals[1].feed_bytes_for_test(&feed);
    app.open_terminal_quick_select();
    let st = app.terminal_quick_select.as_ref().expect("staging: hints");
    assert!(st.hints.len() > 26, "two-char labels required");
    let prefix = st
        .hints
        .iter()
        .find(|h| h.label.len() == 2)
        .expect("a two-char label")
        .label
        .chars()
        .next()
        .unwrap();
    app.active_terminal = 0;
    app.handle_terminal_quick_select_key(key(KeyCode::Char(prefix), KeyModifiers::NONE));
    assert!(
        app.terminal_quick_select.is_none(),
        "pane switch closes quick select instead of hijacking the new pane"
    );
    assert!(
        !app.terminals[0].has_hints_for_test(),
        "sibling pane must not inherit the old pane's hint labels"
    );
}

/// #947: terminal find bar owns its own Aa / ab / .* toggles too, independent
/// of the Search sidebar, and flips them with Alt+C / Alt+W / Alt+R and clicks.
#[test]
fn terminal_find_bar_mode_toggles_are_independent_of_sidebar() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.search.opts.use_regex = true;
    app.focus_pane(Pane::Terminal);
    app.open_terminal_find();
    assert!(
        !app.terminal_find.as_ref().unwrap().opts.use_regex,
        "terminal find must not silently inherit sidebar regex mode"
    );
    app.terminal_find_set_query(String::from("err("));
    app.handle_terminal_find_key(key(KeyCode::Char('r'), KeyModifiers::ALT));
    let st = app.terminal_find.as_mut().unwrap();
    assert!(st.opts.use_regex);
    assert_eq!(
        st.query, "err(",
        "Alt+R must not type 'r' into terminal find"
    );
    assert!(
        st.query_error()
            .is_some_and(|e| e.starts_with("Invalid regex:")),
        "terminal find should also expose invalid regex errors"
    );
}

/// Terminal find bar lifecycle: Cmd+F opens and captures typing/backspace/Esc,
/// leaving the terminal closes it, navigation stays anchored across streaming
/// output, clearing resets anchor & count, and switching panes closes find and
/// clears the owning pane's highlight.
#[test]
fn terminal_find_lifecycle_streaming_clear_and_pane_switch() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.focus_pane(Pane::Terminal);
    assert!(app.terminal_find.is_none(), "find starts closed");

    // Cmd+F opens, captures typing & backspace, Esc closes.
    app.handle_terminal_key(key(KeyCode::Char('f'), KeyModifiers::SUPER));
    assert!(app.terminal_find.is_some());
    app.handle_terminal_key(key(KeyCode::Char('l'), KeyModifiers::NONE));
    app.handle_terminal_key(key(KeyCode::Char('s'), KeyModifiers::NONE));
    assert_eq!(app.terminal_find.as_ref().unwrap().query, "ls");
    app.handle_terminal_key(key(KeyCode::Backspace, KeyModifiers::NONE));
    assert_eq!(app.terminal_find.as_ref().unwrap().query, "l");
    app.handle_terminal_key(key(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.terminal_find.is_none());

    // Moving focus off the terminal closes the find bar.
    app.handle_terminal_key(key(KeyCode::Char('f'), KeyModifiers::SUPER));
    assert!(app.terminal_find.is_some());
    app.focus_pane(Pane::Editor);
    assert!(app.terminal_find.is_none());

    // Navigation survives streaming output and clear resets anchor & match count.
    app.focus_pane(Pane::Terminal);
    let mut feed = Vec::new();
    for i in 0..40 {
        feed.extend_from_slice(format!("pad-{i}\r\n").as_bytes());
    }
    feed.extend_from_slice(b"match-one\r\nmatch-two\r\nmatch-three\r\n");
    app.terminals[0].feed_bytes_for_test(&feed);
    app.handle_terminal_key(key(KeyCode::Char('f'), KeyModifiers::SUPER));
    for c in "match".chars() {
        app.handle_terminal_key(key(KeyCode::Char(c), KeyModifiers::NONE));
    }
    let anchored_line = |app: &App| -> String {
        let (lines, now) = app.terminals[0].find_lines_and_clock();
        let (clock, abs, _c, _l) = app.terminal_find_match.expect("an anchored match");
        let abs = abs - (now - clock) as i32;
        let row = lines.iter().rposition(|l| l.start <= abs).unwrap_or(0);
        lines[row].text.clone()
    };
    assert!(anchored_line(&app).contains("match-three"));
    app.terminals[0].feed_bytes_for_test(b"filler\r\nfiller\r\nfiller\r\nfiller\r\nfiller\r\n");
    app.handle_terminal_key(key(KeyCode::Enter, KeyModifiers::SHIFT));
    assert!(
        anchored_line(&app).contains("match-two"),
        "prev from drifted anchor must land on match-two, got {:?}",
        anchored_line(&app)
    );
    assert!(app.terminal_find.as_ref().unwrap().match_count > 0);
    app.clear_terminal_at(0);
    assert!(app.terminal_find_match.is_none());
    assert_eq!(app.terminal_find.as_ref().unwrap().match_count, 0);
    app.handle_terminal_key(key(KeyCode::Esc, KeyModifiers::NONE));

    // Pane switch closes find and clears the owning pane's search highlight.
    app.terminals[0].feed_bytes_for_test(b"\r\nerror one\r\nerror two\r\n");
    app.handle_terminal_key(key(KeyCode::Char('f'), KeyModifiers::SUPER));
    app.handle_terminal_key(key(KeyCode::Char('e'), KeyModifiers::NONE));
    assert!(app.terminals[0].has_search_for_test());
    app.terminals.push(
        crate::widgets::terminal::PtyTerminal::new_running(
            "/bin/sleep",
            &[String::from("30")],
            tmp.path(),
        )
        .unwrap(),
    );
    app.active_terminal = 1;
    app.sync_focus_flags();
    assert!(app.terminal_find.is_none());
    assert!(!app.terminals[0].has_search_for_test());
}

#[test]
fn the_deleted_side_says_so_in_its_pane_title() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = open_modify_delete(tmp.path(), true);
    let backend = ratatui::backend::TestBackend::new(100, 30);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let buf = term.backend().buffer().clone();
    let a = buf.area;
    let text: String = (a.y..a.y + a.height)
        .map(|y| {
            (a.x..a.x + a.width)
                .map(|x| buf[(x, y)].symbol().to_string())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("INCOMING (theirs): deleted"), "{text}");
    assert!(text.contains("CURRENT (yours)") && !text.contains("CURRENT (yours): deleted"));
}

/// Parked pre-launch commands settle only on matching pane + command and abort
/// immediately on pane death or after the mark grace window while idle (never
/// while busy).
#[test]
fn parked_launch_settlement_and_abort_predicates() {
    use std::time::Duration;
    assert!(finished_settles_pending(
        7,
        " cargo build\n",
        7,
        "cargo build"
    ));
    assert!(
        !finished_settles_pending(8, "cargo build", 7, "cargo build"),
        "wrong pane"
    );
    assert!(
        !finished_settles_pending(7, "cargo test", 7, "cargo build"),
        "different command"
    );

    let quick = Duration::from_secs(1);
    let over = PRELAUNCH_MARK_GRACE + Duration::from_secs(1);
    assert!(
        pending_abort_reason(false, false, quick).is_some(),
        "a closed pane aborts immediately"
    );
    assert_eq!(
        pending_abort_reason(true, false, over),
        None,
        "a busy pane (long build) waits indefinitely"
    );
    assert_eq!(
        pending_abort_reason(true, true, quick),
        None,
        "an idle pane inside the grace window keeps waiting for the mark"
    );
    assert!(
        pending_abort_reason(true, true, over).is_some(),
        "idle past the grace with no mark = shell integration never reported; abort"
    );
}

/// #249 & #298: terminal session persistence saves primary-screen scrollback
/// (never alternate-screen TUI frames), repaints restored transcripts in order
/// above the new prompt, and parses legacy `PaneRecord` JSON without transcripts.
#[test]
fn terminal_session_persists_and_restores_transcript_above_prompt() {
    use crate::widgets::terminal::PtyTerminal;
    let rec: crate::terminal_session::PaneRecord =
        serde_json::from_str(r#"{"cwd":"/tmp","name":null}"#).unwrap();
    assert!(rec.transcript.is_empty());

    let tmp = tempfile::tempdir().unwrap();
    let session_path = tmp.path().join("sessions.json");
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.terminal_session_path = session_path.clone();
    app.split_terminal().unwrap();

    // Pane 0 carries primary-screen output; pane 1 enters alt-screen (must not persist).
    app.terminals[0].resize(80, 24);
    app.terminals[0].feed_bytes_for_test(b"unique-marker-249\r\n");
    app.terminals[1].resize(80, 24);
    app.terminals[1].feed_bytes_for_test(b"real-scrollback-line\r\n");
    app.terminals[1].feed_bytes_for_test(b"\x1b[?1049hFULLSCREEN-TUI-FRAME\r\n");
    assert!(
        app.terminals[1].alt_screen(),
        "pane 1 is on the alternate screen"
    );

    app.save_terminal_session();
    let raw = std::fs::read_to_string(&session_path).unwrap();
    assert!(
        raw.contains("unique-marker-249"),
        "the store carries the primary pane's output: {raw}"
    );
    assert!(
        !raw.contains("FULLSCREEN-TUI-FRAME"),
        "an alt-screen frame must not reach the store: {raw}"
    );

    // Restoring in a fresh app repaints pane 0's saved output.
    let mut app2 = App::new(tmp.path().to_path_buf()).unwrap();
    app2.terminal_session_path = session_path;
    app2.restore_terminal_session_with(true);
    app2.terminals[0].resize(80, 24);
    let (lines, _) = app2.terminals[0].grid_lines();
    assert!(
        lines.iter().any(|l| l.contains("unique-marker-249")),
        "the restored pane repaints its previous output: {lines:?}"
    );

    // Preamble transcript is painted in order above any subsequent shell output.
    let transcript: Vec<String> = (1..=3).map(|i| format!("restored-line-{i}")).collect();
    let t = PtyTerminal::new_with_transcript(tmp.path(), &transcript).unwrap();
    let (lines, _) = t.grid_lines();
    let first = lines
        .iter()
        .position(|l| l.contains("restored-line-1"))
        .expect("first restored line is on screen");
    let last = lines
        .iter()
        .position(|l| l.contains("restored-line-3"))
        .expect("last restored line is on screen");
    assert!(
        first < last,
        "the transcript keeps its order: {first} then {last} in {lines:?}"
    );
    assert!(
        lines
            .iter()
            .skip(last + 1)
            .all(|l| !l.contains("restored-line")),
        "nothing restored appears below the last restored line"
    );
}

/// #961: an asciicast recording pins the terminal pane it started on (so
/// focusing or running commands in another terminal pane never splices that
/// pane into the cast), writes the starting screen immediately at `t = 0.0`,
/// labels the pane number on the `● CAST` badge when multiple panes exist, and
/// stops cleanly if the recorded pane closes.
#[test]
fn recording_pins_starting_terminal_and_captures_initial_screen_at_t0() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let quiet = || {
        crate::widgets::terminal::PtyTerminal::new_running(
            "/bin/sh",
            &[String::from("-c"), String::from("exec sleep 600")],
            tmp.path(),
        )
        .unwrap()
    };
    app.terminals[0] = quiet();
    app.terminals[0].last_inner = ratatui::layout::Rect::new(1, 1, 50, 10);
    app.terminals[0].resize(50, 10);
    app.terminals[0].feed_bytes_for_test(b"TERM_ONE_INITIAL\r\n");

    let mut second = quiet();
    second.last_inner = ratatui::layout::Rect::new(52, 1, 50, 10);
    second.resize(50, 10);
    second.feed_bytes_for_test(b"TERM_TWO_SECRET\r\n");
    app.terminals.push(second);
    app.active_terminal = 0;

    // Start recording on terminal 0: initial screen must land immediately at t=0.
    app.toggle_session_recording();
    assert!(app.recording.is_some(), "{}", app.status);
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 30)).unwrap();
    app.status.clear();
    term.draw(|f| app.render(f)).unwrap();
    let row = status_row(&term);
    assert!(
        row.contains("● CAST #1 "),
        "multi-pane cast badge must name the recorded pane: {row}"
    );

    // Switch focus to terminal 1 and emit dirty output there: must NOT enter the cast.
    app.active_terminal = 1;
    app.terminals[1].feed_bytes_for_test(b"TERM_TWO_NEW_OUTPUT\r\n");
    app.drain_terminals_dirty();
    // Even a direct screen snapshot while terminal 1 is focused targets terminal 0.
    app.record_active_screen();

    // Output on pinned terminal 0 while terminal 1 is still focused IS recorded.
    app.terminals[0].feed_bytes_for_test(b"TERM_ONE_AFTER\r\n");
    app.record_active_screen();
    app.toggle_session_recording();

    let path = std::fs::read_dir(app.workspace_root())
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .find(|p| p.extension().is_some_and(|x| x == "cast"))
        .expect("a .cast file was written");
    let text = std::fs::read_to_string(&path).unwrap();
    let events: Vec<serde_json::Value> = text
        .lines()
        .skip(1)
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .collect();
    assert!(!events.is_empty(), "initial frame must be recorded at t=0");
    assert_eq!(
        events[0][0].as_f64(),
        Some(0.0),
        "first event must be stamped at t=0.0: {:?}",
        events[0]
    );
    assert!(
        events[0][2]
            .as_str()
            .is_some_and(|s| s.contains("TERM_ONE_INITIAL")),
        "t=0 frame must contain terminal 1's starting screen: {:?}",
        events[0]
    );
    let all_output: String = events
        .iter()
        .filter(|e| e[1] == "o")
        .filter_map(|e| e[2].as_str())
        .collect();
    assert!(
        all_output.contains("TERM_ONE_AFTER"),
        "later output on pinned terminal 1 must be recorded"
    );
    assert!(
        !all_output.contains("TERM_TWO_SECRET") && !all_output.contains("TERM_TWO_NEW_OUTPUT"),
        "output from unfocused/other terminal 2 must never splice into the cast: {all_output:?}"
    );

    // Closing the recorded pane stops the recording cleanly.
    app.active_terminal = 1;
    app.toggle_session_recording();
    assert!(app.recording.is_some());
    assert!(app.close_terminal_at(1));
    assert!(app.recording.is_none());
    assert!(app.status.contains("terminal closed"), "{}", app.status);
}

/// #356 & #397: a recorded frame carries only the visible screen (never
/// scrollback), matches the header geometry in both dimensions, and wraps long
/// rows at the exact column width its header declares.
#[test]
fn recorded_frame_captures_visible_screen_and_wraps_at_header_width() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.terminals[0] = crate::widgets::terminal::PtyTerminal::new_running(
        "/bin/sleep",
        &[String::from("30")],
        tmp.path(),
    )
    .unwrap();
    app.terminals[0].last_inner = ratatui::layout::Rect {
        x: 1,
        y: 1,
        width: 40,
        height: 20,
    };
    app.terminals[0].resize(40, 20);

    // Flood 200 lines so most sit in scrollback, followed by a period-7 100-col
    // line whose wrap at column 40 is uniquely readable by exact row equality.
    let long: String = (0..100u8).map(|i| char::from(b'0' + (i % 7))).collect();
    let mut flood = String::new();
    for i in 0..200 {
        flood.push_str(&format!("line-{i}\r\n"));
    }
    flood.push_str(&format!("{long}\r\n"));
    app.terminals[0].feed_bytes_for_test(flood.as_bytes());

    app.run_command(crate::widgets::command_palette::Command::ToggleSessionRecording);
    app.record_active_screen();
    app.run_command(crate::widgets::command_palette::Command::ToggleSessionRecording);

    let path = std::fs::read_dir(app.workspace_root())
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .find(|p| p.extension().is_some_and(|x| x == "cast"))
        .expect("a .cast file was written");
    let text = std::fs::read_to_string(&path).unwrap();
    let header: serde_json::Value =
        serde_json::from_str(text.lines().next().expect("a header")).expect("the header is JSON");
    let frame = text
        .lines()
        .skip(1)
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .find(|ev| ev[1] == "o")
        .and_then(|ev| ev[2].as_str().map(String::from))
        .expect("an output event");

    let body = frame
        .strip_prefix("\u{1b}[H\u{1b}[2J")
        .expect("a recorded frame opens with clear-and-home, then the rows");
    let rows: Vec<&str> = body.split("\r\n").collect();
    let (all, top) = app.terminals[0].grid_lines();
    let visible = all.len() - (-top).max(0) as usize;
    assert_eq!(
        rows.len(),
        visible,
        "frame must be the {visible}-row screen, not {} rows of history",
        rows.len()
    );
    assert_eq!(
        (header["width"].as_u64(), header["height"].as_u64()),
        (Some(40), Some(rows.len() as u64)),
        "header geometry must match the recorded frame"
    );
    assert!(!frame.contains("line-100"), "frame reached into scrollback");
    assert!(
        !frame.contains("line-0\r\n"),
        "frame reached to first line ever printed"
    );
    assert!(
        frame.contains("line-198\r\nline-199"),
        "visible rows must stay in order"
    );
    assert!(
        rows.iter().any(|r| r.starts_with(&long[..8])),
        "payload must be on the visible screen: {body:?}"
    );
    assert!(
        rows.windows(2)
            .any(|w| w[0] == &long[..40] && w[1] == &long[40..80]),
        "the long line must wrap at column 40: {body:?}"
    );
    let widest = rows.iter().copied().map(visible_width).max().unwrap_or(0);
    assert!(
        widest <= 40,
        "widest row ({widest}) must fit the declared 40-column header"
    );
}

/// #356's playback criterion with `agg`, the GIF converter: a recording
/// with colour, a resize and a wrapped line converts without complaint.
/// Set `CROFT_TEST_AGG` to an agg binary (`cargo install --git
/// https://github.com/asciinema/agg`).
#[test]
#[ignore = "needs agg; set CROFT_TEST_AGG"]
fn a_recorded_cast_converts_to_a_gif_with_agg() {
    let agg = std::env::var("CROFT_TEST_AGG").unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let size = |app: &mut App, w: u16, h: u16| {
        app.terminals[0].last_inner = ratatui::layout::Rect {
            x: 1,
            y: 1,
            width: w,
            height: h,
        };
        app.terminals[0].resize(w, h);
    };
    size(&mut app, 60, 10);
    app.run_command(crate::widgets::command_palette::Command::ToggleSessionRecording);
    app.terminals[0].feed_bytes_for_test(
        b"\x1b[1;31mbold red\x1b[0m \x1b[30;42mblack on green\x1b[0m \x1b[4;34munderlined\x1b[0m\r\n",
    );
    app.record_active_screen();
    size(&mut app, 40, 8);
    app.terminals[0].feed_bytes_for_test(
        "a line long enough to wrap at forty columns, with \u{4e00} wide text\r\n".as_bytes(),
    );
    app.record_active_screen();
    app.run_command(crate::widgets::command_palette::Command::ToggleSessionRecording);

    let cast = std::fs::read_dir(app.workspace_root())
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .find(|p| p.extension().is_some_and(|x| x == "cast"))
        .expect("a .cast file was written");
    let gif = tmp.path().join("out.gif");
    let out = std::process::Command::new(&agg)
        .arg(&cast)
        .arg(&gif)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "agg refused the cast: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let bytes = std::fs::read(&gif).unwrap();
    assert!(bytes.starts_with(b"GIF89a"), "a GIF was written");
}

/// #397: a mid-recording resize announces `COLSxROWS` before the wider frame
/// (exactly once, updating `recorded_size`), while a fold (`last_inner.width == 0`)
/// narrows the recorded grid to its 2-column floor without emitting an `r` event.
#[test]
fn recorded_resize_precedes_wider_frame_and_fold_announces_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.terminals[0] = crate::widgets::terminal::PtyTerminal::new_running(
        "/bin/sleep",
        &[String::from("30")],
        tmp.path(),
    )
    .unwrap();
    let take_cast = |app: &App| -> String {
        let path = std::fs::read_dir(app.workspace_root())
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .find(|p| p.extension().is_some_and(|x| x == "cast"))
            .expect("a .cast file was written");
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        text
    };

    // Recording captures the initial frame at t=0 (#961).
    // Phase 1: widening 40x20 -> 80x10 announces "80x10" once before the wider frame.
    app.terminals[0].last_inner = ratatui::layout::Rect {
        x: 1,
        y: 1,
        width: 40,
        height: 20,
    };
    app.terminals[0].resize(40, 20);
    app.run_command(crate::widgets::command_palette::Command::ToggleSessionRecording);
    app.terminals[0].last_inner.width = 80;
    app.terminals[0].last_inner.height = 10;
    app.terminals[0].resize(80, 10);
    let wide: String = std::iter::repeat_n('w', 60).collect();
    app.terminals[0].feed_bytes_for_test(format!("\r\n{wide}\r\n").as_bytes());
    app.record_active_screen();
    app.record_active_screen();
    app.run_command(crate::widgets::command_palette::Command::ToggleSessionRecording);

    let text = take_cast(&app);
    let header: serde_json::Value =
        serde_json::from_str(text.lines().next().expect("a header")).expect("header is JSON");
    let declared = header["width"].as_u64().expect("header width");
    let events: Vec<serde_json::Value> = text
        .lines()
        .skip(1)
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .collect();
    let kinds: Vec<&str> = events.iter().filter_map(|ev| ev[1].as_str()).collect();
    assert_eq!(
        kinds,
        ["o", "r", "o", "o"],
        "resize must precede the wider frame and fire once, got {kinds:?}"
    );
    assert_eq!(
        events[1][2].as_str(),
        Some("80x10"),
        "resize must carry both new dimensions, got {:?}",
        events[1]
    );
    let widest = events[2][2]
        .as_str()
        .expect("second frame text")
        .strip_prefix("\u{1b}[H\u{1b}[2J")
        .expect("clear-and-home prefix")
        .split("\r\n")
        .map(visible_width)
        .max()
        .unwrap_or(0);
    assert!(
        widest as u64 > declared,
        "wider frame ({widest}) must exceed initial header ({declared})"
    );

    // Phase 2: folding zeroes `last_inner.width` and floors the grid at 2 cols,
    // narrowing the recorded rows without emitting an `r` event.
    app.terminals[0].last_inner = ratatui::layout::Rect {
        x: 1,
        y: 1,
        width: 40,
        height: 20,
    };
    app.terminals[0].resize(40, 20);
    app.terminals[0].feed_bytes_for_test(b"\x1b[2J\x1b[Hbefore the fold\r\n");
    app.run_command(crate::widgets::command_palette::Command::ToggleSessionRecording);
    app.terminals[0].last_inner.width = 0;
    app.terminals[0].resize(0, 20);
    app.record_active_screen();
    app.run_command(crate::widgets::command_palette::Command::ToggleSessionRecording);

    let text = take_cast(&app);
    let fold_events: Vec<(String, String)> = text
        .lines()
        .skip(1)
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter_map(|ev| {
            Some((
                ev[1].as_str()?.to_string(),
                ev[2].as_str().unwrap_or_default().to_string(),
            ))
        })
        .collect();
    assert!(
        fold_events.iter().all(|(kind, _)| kind == "o"),
        "a fold announces no geometry, got {:?}",
        fold_events.iter().map(|(k, _)| k).collect::<Vec<_>>()
    );
    let widths: Vec<usize> = fold_events
        .iter()
        .map(|(_, frame)| {
            frame
                .strip_prefix("\u{1b}[H\u{1b}[2J")
                .expect("clear-and-home prefix")
                .split("\r\n")
                .map(visible_width)
                .max()
                .unwrap_or(0)
        })
        .collect();
    assert_eq!(widths.len(), 2, "one frame each side of the fold");
    assert!(
        widths[1] < widths[0] && widths[1] == 2,
        "fold narrows rows to the 2-col grid floor, got {widths:?}"
    );
}

/// #356: session recording shows its own `CAST` status-bar badge (distinct from
/// macro `REC`) until stopped, sizes the header from `last_inner`, and writes a
/// parseable asciicast v2 file with monotonic timestamps and escaped content.
#[test]
fn recording_writes_parseable_asciicast_with_inner_geometry_and_status_badge() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 30)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    assert!(!status_row(&term).contains("CAST"));

    app.terminals[0].last_area = ratatui::layout::Rect {
        x: 0,
        y: 0,
        width: 80,
        height: 24,
    };
    app.terminals[0].last_inner = ratatui::layout::Rect {
        x: 1,
        y: 1,
        width: 78,
        height: 22,
    };

    app.run_command(crate::widgets::command_palette::Command::ToggleSessionRecording);
    assert!(app.recording.is_some(), "recording started: {}", app.status);
    // The badge stands on its own without the start status message.
    app.status.clear();
    term.draw(|f| app.render(f)).unwrap();
    let row = status_row(&term);
    assert!(row.contains("● CAST 0:00"), "{row}");
    assert!(!row.contains("REC "), "not the macro badge: {row}");

    // Output carrying escapes, quotes, and backslashes plus a resize event.
    app.record_terminal_output("\u{1b}[32m\"quoted\" \\ back\u{1b}[0m");
    app.record_resize(132, 50);
    app.record_terminal_output("after the resize");

    app.run_command(crate::widgets::command_palette::Command::ToggleSessionRecording);
    assert!(app.recording.is_none(), "recording stopped: {}", app.status);
    term.draw(|f| app.render(f)).unwrap();
    assert!(!status_row(&term).contains("CAST"));

    let path = std::fs::read_dir(app.workspace_root())
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .find(|p| p.extension().is_some_and(|x| x == "cast"))
        .expect("a .cast file was written");
    let text = std::fs::read_to_string(&path).expect("the cast file exists");
    let mut lines = text.lines();

    let header: serde_json::Value =
        serde_json::from_str(lines.next().expect("a header line")).expect("header is JSON");
    assert_eq!(header["version"], 2);
    assert_eq!(
        header["width"], 78,
        "header must carry inner grid width, not bordered pane width"
    );
    assert_eq!(header["height"], 22);

    let mut kinds = Vec::new();
    let mut last_time = -1.0f64;
    for line in lines {
        let ev: serde_json::Value = serde_json::from_str(line)
            .unwrap_or_else(|e| panic!("event is not JSON: {line:?} — {e}"));
        let t = ev[0].as_f64().expect("a numeric timestamp");
        assert!(t >= last_time, "time went backwards: {t} after {last_time}");
        last_time = t;
        kinds.push(ev[1].as_str().unwrap_or("?").to_string());
    }
    assert!(
        kinds.iter().any(|k| k == "o") && kinds.iter().any(|k| k == "r"),
        "both output and resize events must reach the file: {kinds:?}"
    );
}

/// #313: `-` closes while the collapse chevron folds; right-clicking a folded
/// strip offers Expand and Maximize; `Cmd+K ]` is inert while maximized; and
/// maximizing from a folded strip paints the named pane across the panel.
#[test]
fn collapsed_pane_strip_buttons_context_menu_and_maximize() {
    let (_tmp, mut app, mut term) = app_with_terminal_panes(3);

    // Collapse chevron folds pane 1 without closing any pane.
    let fold = app.panel_hits.collapse_buttons[1];
    assert!(fold.width > 0, "the collapse button must be painted");
    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        fold.x + 1,
        fold.y,
    ));
    assert_eq!(app.terminals.len(), 3, "collapsing must never close a pane");
    assert!(app.terminals[1].collapsed, "the clicked pane folded");

    // While pane 0 is maximized, Cmd+K ] must not silently clear folded panes.
    app.active_terminal = 0;
    app.toggle_terminal_pane_maximize();
    assert!(app.terminal_pane_maximized, "precondition");
    assert!(app.handle_cmd_k_chord(key(KeyCode::Char(']'), KeyModifiers::NONE)));
    assert!(
        app.terminals[1].collapsed,
        "restore must not silently clear folding the user cannot see"
    );
    app.toggle_terminal_pane_maximize();
    term.draw(|f| app.render(f)).unwrap();

    // Right-clicking the collapsed strip offers both Expand and Maximize.
    let strip = app.panel_hits.collapsed_strips[1];
    assert_eq!(strip.width, 1, "precondition: the strip is painted");
    let folded_width = app.terminals[1].last_area.width;
    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Right),
        strip.x,
        strip.y + 1,
    ));
    let menu = app
        .context_menu
        .as_ref()
        .expect("a strip right-click opens the pane menu");
    let labels: Vec<&str> = menu
        .items
        .iter()
        .filter_map(|e| match e {
            MenuEntry::Item { label, .. } => Some(label.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        labels.contains(&"Expand Terminal"),
        "the folded pane offers the way back out: {labels:?}"
    );
    let max_action = menu
        .items
        .iter()
        .find_map(|e| match e {
            MenuEntry::Item { label, action } if label == "Maximize Terminal" => {
                Some(action.clone())
            }
            _ => None,
        })
        .expect("a folded pane still offers maximize: the entry carries its own index");
    app.context_menu = None;

    // Dispatching Maximize from the strip paints pane 1 across the panel.
    let root = app.workspace_root().to_path_buf();
    app.dispatch_menu_action(max_action, root);
    term.draw(|f| app.render(f)).unwrap();
    assert_eq!(
        app.active_terminal, 1,
        "the maximized pane is the one the menu named"
    );
    assert!(
        app.terminals[1].last_area.width > folded_width,
        "the folded pane is painted across the panel, not left as a strip: {folded_width} then {}",
        app.terminals[1].last_area.width
    );
    assert!(
        app.panel_hits.collapsed_strips.iter().all(|r| r.width == 0),
        "no strip survives maximize"
    );

    // Restoring and clicking `-` still closes the pane rather than folding it.
    app.toggle_terminal_pane_maximize();
    term.draw(|f| app.render(f)).unwrap();
    let close = app.panel_hits.close_buttons[0];
    assert!(close.width > 0, "the close button must be painted");
    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        close.x + 1,
        close.y,
    ));
    assert_eq!(
        app.terminals.len(),
        2,
        "`-` still closes the pane - it was NOT repurposed to collapse"
    );
}

fn pty_bytes(app: &App) -> Vec<u8> {
    app.terminals[app.active_terminal].written_bytes_for_test()
}

/// #304, #865 & #1290: in a focused terminal, Ctrl+B/Q/V and bare F9 belong to
/// the running program (reaching the PTY without toggling the sidebar, quitting,
/// pasting, relaunching, or toggling breakpoints), while Cmd+B and shifted/Cmd
/// paste keep working.
#[test]
fn focused_terminal_forwards_ctrl_b_q_v_and_f9_to_child() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = focused_terminal_app(tmp.path());

    // Ctrl+V -> 0x16 to PTY (not paste); Ctrl+Shift+V & Cmd+V still paste.
    app.handle_key(key(KeyCode::Char('v'), KeyModifiers::CONTROL))
        .unwrap();
    assert_eq!(pty_bytes(&app), [0x16], "Ctrl+V must reach the PTY as 0x16");
    assert!(!app.status.starts_with("Paste"), "Ctrl+V must not paste");
    for chord in [
        key(
            KeyCode::Char('V'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        ),
        key(KeyCode::Char('v'), KeyModifiers::SUPER),
    ] {
        app.status.clear();
        let before = pty_bytes(&app).len();
        app.handle_key(chord).unwrap();
        let sent = pty_bytes(&app)[before..].to_vec();
        assert!(
            !sent.contains(&0x16),
            "{chord:?} pastes rather than sending 0x16"
        );
        assert!(
            !sent.is_empty() || app.status.starts_with("Paste"),
            "{chord:?} still pastes the clipboard"
        );
    }

    // Ctrl+Q -> 0x11 to PTY (does not quit croft).
    let before = pty_bytes(&app).len();
    app.handle_key(key(KeyCode::Char('q'), KeyModifiers::CONTROL))
        .unwrap();
    assert!(!app.quit, "Ctrl+Q in the terminal must not quit croft");
    assert!(
        pty_bytes(&app)[before..].contains(&0x11),
        "Ctrl+Q must reach the PTY as 0x11"
    );

    // Ctrl+B -> 0x02 to PTY (does not toggle sidebar); Cmd+B still toggles it.
    let tree_before = app.show_tree;
    let before = pty_bytes(&app).len();
    app.handle_key(key(KeyCode::Char('b'), KeyModifiers::CONTROL))
        .unwrap();
    assert_eq!(
        app.show_tree, tree_before,
        "Ctrl+B in a focused terminal must not move the side bar"
    );
    assert!(
        pty_bytes(&app)[before..].contains(&0x02),
        "Ctrl+B must reach the PTY as 0x02"
    );
    app.handle_key(key(KeyCode::Char('b'), KeyModifiers::SUPER))
        .unwrap();
    assert_ne!(
        app.show_tree, tree_before,
        "Cmd+B still toggles the side bar from the terminal"
    );

    // Bare F9 belongs to the shell even with an update ready (#865).
    app.update_status = UpdateStatus::Ready;
    let _ = app.handle_key(key(KeyCode::F(9), KeyModifiers::NONE));
    assert!(!app.pending_reexec && !app.quit, "croft did not relaunch");
    assert!(
        app.editor.breakpoints.is_empty(),
        "nor toggled a breakpoint"
    );
}

/// #474: a rendered app whose only pane is tracking the mouse with SGR
/// reports, exactly the pair Claude Code sends (`?1000h` + `?1006h`), plus
/// a cell inside the grid and that cell's local coordinates.
fn tracking_terminal_app(modes: &[u8]) -> (App, tempfile::TempDir, u16, u16, u16, u16) {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    draw(&mut app, 120, 40);
    app.terminals[0].feed_bytes_for_test(modes);
    let inner = app.terminals[0].last_inner;
    assert!(
        inner.width > 6 && inner.height > 3,
        "terminal grid must be laid out, got {inner:?}"
    );
    let (col, row) = (inner.x + 3, inner.y + 2);
    let (lr, lc) = app.terminals[0]
        .cell_at(col, row)
        .expect("the test cell lies inside the grid");
    (app, tmp, col, row, lc, lr)
}

/// #474: mouse clicks on a non-tracking child stay croft selections; once SGR
/// tracking (`1000h/1006h`) is on, clicks & double-clicks forward press/release
/// pairs without word-selecting, outside releases clamp to the grid, Shift
/// bypasses to croft, and border clicks/wheels fall back to croft.
#[test]
fn mouse_tracking_click_forwarding_bypass_and_border_fallbacks() {
    let (mut app, _tmp, col, row, lc, lr) = tracking_terminal_app(b"");
    let uid = app.terminals[0].uid();
    let area = app.terminals[0].last_area;
    let inner = app.terminals[0].last_inner;

    // Non-tracking child keeps croft's click-to-select and gets no reports.
    assert!(!app.terminals[0].mouse_reporting());
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), col, row));
    assert!(
        app.terminals[0].written_bytes_for_test().is_empty(),
        "no report is written to a child that never asked for the mouse"
    );
    assert!(app.terminals[0].selection().is_some());
    assert!(!matches!(
        app.gesture,
        Some(Gesture::TerminalForwarded { .. })
    ));
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), col, row));
    app.terminals[0].clear_selection();

    // Fill scrollback, enable click tracking (1000h + 1006h), and plant a token
    // on grid row 2 (the test cell's row) so a double-click would word-select
    // if it were not forwarded.
    let mut feed = Vec::new();
    for i in 0..80 {
        feed.extend_from_slice(format!("row-{i}\r\n").as_bytes());
    }
    feed.extend_from_slice(b"\x1b[?1000h\x1b[?1006h\x1b[3;1Hhello_world_token\r\n");
    app.terminals[0].feed_bytes_for_test(&feed);
    assert!(app.terminals[0].mouse_reporting());
    let (text, idx) = app.terminals[0]
        .line_text_at(col, row)
        .expect("the click must resolve to a grid cell");
    assert!(
        text.contains("hello_world_token") && idx < text.len(),
        "the click must land ON the token: {text:?} at {idx}"
    );

    // Border click is outside the grid and never forwarded.
    let border_row = area.y;
    assert!(app.terminals[0].cell_at(col, border_row).is_none());
    let before = app.terminals[0].written_bytes_for_test().len();
    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        col,
        border_row,
    ));
    assert!(app.terminals[0].written_bytes_for_test()[before..].is_empty());
    assert!(!matches!(
        app.gesture,
        Some(Gesture::TerminalForwarded { .. })
    ));
    app.handle_mouse(mouse(
        MouseEventKind::Up(MouseButton::Left),
        col,
        border_row,
    ));

    // Wheel notch on the pane border falls back to scrolling croft's scrollback.
    app.handle_mouse(mouse(MouseEventKind::ScrollUp, area.x, area.y));
    assert!(
        app.terminals[0].scroll_display_offset() > 0,
        "the border notch must scroll the scrollback, not vanish"
    );
    app.terminals[0].reset_scrollback();

    // Shift+click bypasses forwarding and anchors croft's own selection.
    let before = app.terminals[0].written_bytes_for_test().len();
    let mut shift = mouse(MouseEventKind::Down(MouseButton::Left), col, row);
    shift.modifiers = KeyModifiers::SHIFT;
    app.handle_mouse(shift);
    assert!(app.terminals[0].written_bytes_for_test()[before..].is_empty());
    assert!(app.terminals[0].selection().is_some());
    assert!(!matches!(
        app.gesture,
        Some(Gesture::TerminalForwarded { .. })
    ));
    let mut shift_up = mouse(MouseEventKind::Up(MouseButton::Left), col, row);
    shift_up.modifiers = KeyModifiers::SHIFT;
    app.handle_mouse(shift_up);
    app.terminals[0].clear_selection();

    // Plain click forwards press + release SGR reports and tracks by uid; an
    // immediate second click forwards a second pair instead of word-selecting.
    let before = app.terminals[0].written_bytes_for_test().len();
    let press_seq = format!("\x1b[<0;{};{}M", lc + 1, lr + 1);
    let pair = format!("\x1b[<0;{c};{r}M\x1b[<0;{c};{r}m", c = lc + 1, r = lr + 1);
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), col, row));
    assert_eq!(
        String::from_utf8_lossy(&app.terminals[0].written_bytes_for_test()[before..]),
        press_seq,
        "press is an SGR button-0 report at the 1-based grid cell"
    );
    assert!(app.terminals[0].selection().is_none());
    assert!(matches!(
        app.gesture,
        Some(Gesture::TerminalForwarded { fp, .. })
            if fp.pane == uid && fp.press == (col, row) && !fp.selecting
    ));
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), col, row));
    assert_eq!(
        String::from_utf8_lossy(&app.terminals[0].written_bytes_for_test()[before..]),
        pair,
        "release follows as the lower-case SGR terminator"
    );
    assert!(!matches!(
        app.gesture,
        Some(Gesture::TerminalForwarded { .. })
    ));
    assert!(app.terminals[0].selection().is_none());

    // Second click within DOUBLE_CLICK_WINDOW: two forwarded pairs, no word select.
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), col, row));
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), col, row));
    assert_eq!(
        String::from_utf8_lossy(&app.terminals[0].written_bytes_for_test()[before..]),
        format!("{pair}{pair}"),
        "double-click over a tracker is two forwarded pairs, not a word select"
    );
    assert!(app.terminals[0].selection().is_none());

    // Release outside the pane clamps to the nearest grid cell (1, 1).
    assert!(app.terminals[0].cell_at(0, 0).is_none());
    let before = app.terminals[0].written_bytes_for_test().len();
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), col, row));
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), 0, 0));
    assert_eq!(
        String::from_utf8_lossy(&app.terminals[0].written_bytes_for_test()[before..]),
        format!("\x1b[<0;{};{}M\x1b[<0;1;1m", lc + 1, lr + 1),
        "outside release clamps to the grid's top-left cell"
    );
    assert_eq!(
        app.terminals[0].clamp_to_grid(u16::MAX, u16::MAX),
        (inner.x + inner.width - 1, inner.y + inner.height - 1),
        "far corner clamps to the last cell"
    );
    assert!(app.gesture.is_none());
}

/// #474 & #538: under click-only 1000, drags stay croft selections (firing
/// copy-on-select while bare clicks never touch the clipboard); under 1002
/// drags report motion (`+32`), leave no selection so Cmd+C explains the Shift
/// bypass, and Shift+drag selects with croft silently.
#[test]
fn mouse_tracking_drag_modes_1000_vs_1002_copy_on_select_and_shift_bypass() {
    let (mut app, _tmp, col, row, lc, lr) = tracking_terminal_app(b"\x1b[?1000h\x1b[?1006h");
    app.copy_on_select = true;
    crate::clipboard::test_clip::mock_write("");
    app.terminals[0].feed_bytes_for_test(b"\x1b[Hcopy-me-please\r\n");
    let inner = app.terminals[0].last_inner;
    let (x0, y0) = (inner.x, inner.y);
    let (r0, c0) = app.terminals[0].cell_at(x0, y0).unwrap();

    // Bare click under 1000 never touches the clipboard.
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), x0 + 2, y0));
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), x0 + 2, y0));
    assert_eq!(
        crate::clipboard::read_string().as_deref().unwrap_or(""),
        "",
        "a bare forwarded click copies nothing"
    );
    assert!(app.terminals[0].selection().is_none());

    // Drag under 1000 reports no motion, builds croft's selection, and copies on Up.
    let before = app.terminals[0].written_bytes_for_test().len();
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), x0, y0));
    app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), x0 + 13, y0));
    assert_eq!(
        String::from_utf8_lossy(&app.terminals[0].written_bytes_for_test()[before..]),
        format!("\x1b[<0;{};{}M", c0 + 1, r0 + 1),
        "under 1000 the drag adds no motion report"
    );
    let sel = app.terminals[0]
        .selection()
        .expect("under 1000 the drag is croft's selection");
    assert_eq!(sel.normalised(), (r0 as i32, c0, r0 as i32, c0 + 13));
    assert!(matches!(
        app.gesture,
        Some(Gesture::TerminalForwarded { fp, .. }) if fp.selecting
    ));
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), x0 + 13, y0));
    assert_eq!(
        String::from_utf8_lossy(&app.terminals[0].written_bytes_for_test()[before..]),
        format!(
            "\x1b[<0;{};{}M\x1b[<0;{};{}m",
            c0 + 1,
            r0 + 1,
            c0 + 14,
            r0 + 1
        ),
        "the child still receives the release"
    );
    assert!(app.terminals[0].selection().is_some_and(|s| s.has_area()));
    assert!(app.gesture.is_none());
    assert_eq!(
        crate::clipboard::read_string().as_deref(),
        Some("copy-me-please"),
        "copy-on-select fires for a click-only forwarded drag"
    );

    // Switch to 1002 (button-drag motion): plain drag reports +32 motion and
    // leaves no croft selection, so Cmd+C explains how Shift selects (#538).
    app.terminals[0].feed_bytes_for_test(b"\x1b[?1000l\x1b[?1002h\x1b[?1006h");
    app.copy_on_select = false;
    app.terminals[0].clear_selection();
    app.focus_pane(Pane::Terminal);
    let before = app.terminals[0].written_bytes_for_test().len();
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), col, row));
    app.handle_mouse(mouse(
        MouseEventKind::Drag(MouseButton::Left),
        col + 2,
        row + 1,
    ));
    assert_eq!(
        String::from_utf8_lossy(&app.terminals[0].written_bytes_for_test()[before..]),
        format!(
            "\x1b[<0;{};{}M\x1b[<32;{};{}M",
            lc + 1,
            lr + 1,
            lc + 3,
            lr + 2
        ),
        "under 1002 the drag emits a button-0 motion report"
    );
    assert!(app.terminals[0].selection().is_none());
    app.handle_mouse(mouse(
        MouseEventKind::Up(MouseButton::Left),
        col + 2,
        row + 1,
    ));
    assert!(!app.terminals[0].selection().is_some_and(|s| s.has_area()));
    app.status.clear();
    app.handle_key(key(KeyCode::Char('c'), KeyModifiers::SUPER))
        .unwrap();
    assert!(
        !app.status.is_empty() && app.status.contains("Shift"),
        "Cmd+C with no selection over a tracker must explain the Shift bypass, got {:?}",
        app.status
    );

    // Shift+drag over 1002 selects with croft and emits nothing to the child.
    let before = app.terminals[0].written_bytes_for_test().len();
    for (kind, x, y) in [
        (MouseEventKind::Down(MouseButton::Left), col, row),
        (MouseEventKind::Drag(MouseButton::Left), col + 3, row + 1),
        (MouseEventKind::Up(MouseButton::Left), col + 3, row + 1),
    ] {
        let mut ev = mouse(kind, x, y);
        ev.modifiers = KeyModifiers::SHIFT;
        app.handle_mouse(ev);
    }
    assert!(
        app.terminals[0].written_bytes_for_test()[before..].is_empty(),
        "Shift keeps every event of the gesture from the 1002 child"
    );
    assert!(app.terminals[0].selection().is_some_and(|s| s.has_area()));
}

/// #474: forwarded mouse gestures track their origin pane by uid across sibling
/// releases, active-pane cycling (`Cmd+]`), and closing an earlier pane.
#[test]
fn forwarded_mouse_across_split_panes_tracks_origin_by_uid() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.split_terminal().unwrap();
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    assert_eq!(app.terminals.len(), 2);

    // Only pane 0 tracks; release over pane 1 goes to pane 0 at its nearest edge.
    app.terminals[0].feed_bytes_for_test(b"\x1b[?1000h\x1b[?1006h");
    let inner0 = app.terminals[0].last_inner;
    let inner1 = app.terminals[1].last_inner;
    let (col0, row0) = (inner0.x + 2, inner0.y + 1);
    let (lr0, lc0) = app.terminals[0].cell_at(col0, row0).unwrap();
    let (far_col, far_row) = (inner1.x + 2, row0);
    assert!(
        app.terminals[1].cell_at(far_col, far_row).is_some()
            && app.terminals[0].cell_at(far_col, far_row).is_none()
    );
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), col0, row0));
    app.handle_mouse(mouse(
        MouseEventKind::Up(MouseButton::Left),
        far_col,
        far_row,
    ));
    let (clamped_col, clamped_row) = app.terminals[0].clamp_to_grid(far_col, far_row);
    let (er, ec) = app.terminals[0].cell_at(clamped_col, clamped_row).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&app.terminals[0].written_bytes_for_test()),
        format!(
            "\x1b[<0;{};{}M\x1b[<0;{};{}m",
            lc0 + 1,
            lr0 + 1,
            ec + 1,
            er + 1
        ),
        "pane 0 gets the press and clamped release"
    );
    assert!(app.terminals[1].written_bytes_for_test().is_empty());
    assert!(app.gesture.is_none());

    // Click-only drag keeps extending origin pane 0 even after Cmd+] moves active.
    let before0 = app.terminals[0].written_bytes_for_test().len();
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), col0, row0));
    assert_eq!(app.active_terminal, 0);
    app.cycle_terminal();
    assert_eq!(app.active_terminal, 1);
    app.handle_mouse(mouse(
        MouseEventKind::Drag(MouseButton::Left),
        col0 + 3,
        row0 + 1,
    ));
    let sel = app.terminals[0]
        .selection()
        .expect("origin pane carries the drag-selection");
    assert_eq!(sel.normalised(), (lr0 as i32, lc0, lr0 as i32 + 1, lc0 + 3));
    assert!(app.terminals[1].selection().is_none());
    app.handle_mouse(mouse(
        MouseEventKind::Up(MouseButton::Left),
        col0 + 3,
        row0 + 1,
    ));
    assert!(app.terminals[0].selection().is_some_and(|s| s.has_area()));
    assert!(
        String::from_utf8_lossy(&app.terminals[0].written_bytes_for_test()[before0..])
            .ends_with('m')
    );
    assert!(app.terminals[1].written_bytes_for_test().is_empty());
    assert!(app.gesture.is_none());

    // Closing earlier pane 0 slides tracking pane 1 to index 0; release still finds it by uid.
    app.terminals[1].feed_bytes_for_test(b"\x1b[?1000h\x1b[?1006h");
    let pressed_uid = app.terminals[1].uid();
    let (col1, row1) = (inner1.x + 2, inner1.y + 1);
    let (lr1, lc1) = app.terminals[1].cell_at(col1, row1).unwrap();
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), col1, row1));
    assert!(matches!(
        app.gesture,
        Some(Gesture::TerminalForwarded { fp, .. }) if fp.pane == pressed_uid
    ));
    assert!(app.close_terminal_at(0));
    assert_eq!(app.terminals.len(), 1);
    assert_eq!(app.terminals[0].uid(), pressed_uid);
    term.draw(|f| app.render(f)).unwrap();
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), col1, row1));
    let written = String::from_utf8_lossy(&app.terminals[0].written_bytes_for_test()).into_owned();
    assert!(
        written.starts_with(&format!("\x1b[<0;{};{}M", lc1 + 1, lr1 + 1))
            && written.ends_with('m')
            && written.matches("\x1b[<0;").count() == 2,
        "release reaches the pane after it moved to index 0: {written:?}"
    );
    assert!(app.gesture.is_none());
}

/// #474: forwarded edge auto-scroll stands down while another pane is active
/// and resumes on return, sends a release and drops auto-scroll on a lost
/// release replaced by a new press, and drops cleanly if the origin pane closes.
#[test]
fn forwarded_edge_autoscroll_standdown_resume_pane_close_and_lost_release() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.split_terminal().unwrap();
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    app.terminals[0].feed_bytes_for_test(b"\x1b[?1000h\x1b[?1006h");
    app.terminals[1].feed_bytes_for_test("row\r\n".repeat(200).as_bytes());
    let inner = app.terminals[0].last_inner;
    let (col, row) = (inner.x + 2, inner.y + 1);

    // Park drag above pane 0's top edge -> arms auto-scroll.
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), col, row));
    app.handle_mouse(mouse(
        MouseEventKind::Drag(MouseButton::Left),
        col,
        inner.y.saturating_sub(1),
    ));
    assert!(matches!(
        app.gesture,
        Some(Gesture::TerminalForwarded {
            autoscroll: Some(_),
            ..
        })
    ));

    // Switch to pane 1: tick stands down without scrolling pane 1; returning resumes.
    app.cycle_terminal();
    assert_eq!(app.active_terminal, 1);
    let pane1_before = app.terminals[1].viewport_top_line();
    std::thread::sleep(std::time::Duration::from_millis(40));
    assert!(!app.tick_terminal_autoscroll());
    assert_eq!(app.terminals[1].viewport_top_line(), pane1_before);
    assert!(matches!(
        app.gesture,
        Some(Gesture::TerminalForwarded {
            autoscroll: Some(_),
            ..
        })
    ));
    app.cycle_terminal_back();
    assert_eq!(app.active_terminal, 0);
    std::thread::sleep(std::time::Duration::from_millis(40));
    assert!(app.tick_terminal_autoscroll());

    // Lost release: pressing the sidebar splitter releases the child and drops auto-scroll.
    assert!(
        !String::from_utf8_lossy(&app.terminals[0].written_bytes_for_test()).ends_with('m'),
        "precondition: child has not seen a release yet"
    );
    let seam = app.sidebar_splitter_x.expect("sidebar splitter drawn");
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), seam, 5));
    assert!(
        String::from_utf8_lossy(&app.terminals[0].written_bytes_for_test()).ends_with('m'),
        "abandoning the forwarded press must still send a release to the child"
    );
    assert_eq!(app.gesture, Some(Gesture::Splitter(SplitterDrag::Sidebar)));
    std::thread::sleep(std::time::Duration::from_millis(40));
    assert!(!app.tick_terminal_autoscroll());
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), seam, 5));

    // Re-arm and close pane 0 mid-gesture: tick drops the gesture cleanly.
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), col, row));
    app.handle_mouse(mouse(
        MouseEventKind::Drag(MouseButton::Left),
        col,
        inner.y.saturating_sub(1),
    ));
    assert!(matches!(
        app.gesture,
        Some(Gesture::TerminalForwarded {
            autoscroll: Some(_),
            ..
        })
    ));
    assert!(app.close_terminal_at(0));
    std::thread::sleep(std::time::Duration::from_millis(40));
    assert!(!app.tick_terminal_autoscroll());
    assert!(app.gesture.is_none());
}

/// Finishing a normal terminal drag puts the selection on the clipboard when
/// `copy_on_select` is enabled, and a stray drag after release leaves the
/// finished selection untouched and never arms edge auto-scroll.
#[test]
fn normal_terminal_drag_copies_on_select_and_ignores_stray_drag_after_release() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.copy_on_select = true;
    app.focus_pane(Pane::Terminal);
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    app.terminals[0].feed_bytes_for_test("select-line-text\r\n".repeat(120).as_bytes());
    let inner = app.terminals[0].last_inner;
    let (col, row) = (inner.x + 2, inner.y + 2);

    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), col, row));
    app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), col + 6, row));
    let expected = app.terminals[0].selection_text();
    assert!(!expected.is_empty(), "selection must cover pane text");
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), col + 6, row));
    assert_eq!(
        crate::clipboard::read_string().unwrap_or_default(),
        expected,
        "finishing the drag must copy the selection when copy_on_select is on"
    );
    let finished = app.terminals[0]
        .selection()
        .expect("selection survives mouse-up");
    assert!(finished.has_area(), "precondition: selection has area");

    // A stray drag after release leaves the finished selection untouched and
    // does not arm edge auto-scroll.
    app.handle_mouse(mouse(
        MouseEventKind::Drag(MouseButton::Left),
        col + 1,
        inner.y.saturating_sub(1),
    ));
    assert_eq!(app.terminals[0].selection(), Some(finished));
    std::thread::sleep(std::time::Duration::from_millis(40));
    assert!(!app.tick_terminal_autoscroll());
}

/// SSH remote offers expire after their TTL, drop when the pane moves to
/// another (even excluded) host, reset per-pane memory across disable/re-enable,
/// and disappear with their memory when the owning pane closes.
#[test]
fn ssh_remote_offer_expiry_host_change_pane_close_and_toggle() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.remote_offer_refused.clear();
    let pane = app.terminals[0].uid();

    // TTL expiry.
    app.consider_ssh_offer(pane, Some(String::from("db-1")));
    app.ssh_offer.as_mut().unwrap().since =
        std::time::Instant::now() - SSH_OFFER_TTL - std::time::Duration::from_secs(1);
    app.expire_ssh_offer();
    assert!(app.ssh_offer.is_none(), "offer past TTL clears itself");

    // Moving to an excluded host drops the prior offer without status noise.
    app.remote_offer_excluded = vec![String::from("b")];
    app.consider_ssh_offer(pane, Some(String::from("a")));
    assert!(app.ssh_offer.as_ref().is_some_and(|o| o.host == "a"));
    app.consider_ssh_offer(pane, Some(String::from("b")));
    assert!(app.ssh_offer.is_none(), "offer for A fell on move to B");
    assert!(app.status.is_empty());

    // Toggling disable_remote_offer off and back on forgets last-seen host.
    app.consider_ssh_offer(pane, Some(String::from("db-1")));
    assert!(app.ssh_offer.is_some());
    let mut prefs = crate::prefs::Prefs {
        disable_remote_offer: true,
        ..Default::default()
    };
    app.apply_merged_settings(&prefs);
    assert!(app.ssh_offer.is_none(), "disable takes the offer down");
    prefs.disable_remote_offer = false;
    app.apply_merged_settings(&prefs);
    app.consider_ssh_offer(pane, Some(String::from("db-1")));
    assert!(
        app.ssh_offer.as_ref().is_some_and(|o| o.host == "db-1"),
        "first session seen after re-enable is offered"
    );

    // Closing the owning pane clears both the offer and its per-pane memory.
    app.split_terminal().unwrap();
    let second = app.terminals[1].uid();
    app.consider_ssh_offer(second, Some(String::from("db-1")));
    assert!(app.ssh_offer.as_ref().is_some_and(|o| o.pane == second));
    assert!(app.close_terminal_at(1));
    app.expire_ssh_offer();
    assert!(app.ssh_offer.is_none());
    assert!(!app.ssh_offer_seen.contains_key(&second));
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_restore_reattaches_a_shell_still_running_in_its_pane_host() {
    // #694: croft was killed, not quit, so the pane's host still holds its
    // shell. Restoring reattaches to it (same shell, its screen redrawn)
    // instead of starting a fresh one; a pane whose host is gone falls back
    // to a fresh shell as before. The record keeps naming the live host, so
    // a second crash finds it again.
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("ws");
    std::fs::create_dir_all(&root).unwrap();
    let spec = crate::pane_host::PaneSpec {
        socket: tmp.path().join("pane.sock"),
        cwd: Some(root.clone()),
        env: Vec::new(),
        cols: 80,
        rows: 24,
        argv: ["sh", "-c", "echo still-$((6*7)); exec sh"]
            .iter()
            .map(|a| a.to_string())
            .collect(),
    };
    let socket = spec.socket.clone();
    let host = std::thread::spawn(move || crate::pane_host::serve(&spec));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !crate::session::is_alive(&socket) {
        assert!(
            std::time::Instant::now() < deadline,
            "the host never listened"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let root_key = root.display().to_string();
    let pane = |name: &str, host: Option<String>| crate::terminal_session::PaneRecord {
        cwd: root_key.clone(),
        name: Some(String::from(name)),
        lane: None,
        transcript: vec![String::from("old transcript")],
        host,
    };
    let session = tmp.path().join("sessions.json");
    let rec = crate::terminal_session::SessionRecord {
        panes: vec![
            pane("kept", Some(socket.display().to_string())),
            pane(
                "gone",
                Some(tmp.path().join("dead.sock").display().to_string()),
            ),
        ],
        active: 0,
    };
    crate::terminal_session::save_for_root(&session, &root_key, rec).unwrap();

    let mut app = App::new(root.clone()).unwrap();
    app.terminal_session_path = session.clone();
    app.restore_terminal_session_with(true);
    assert_eq!(app.terminals.len(), 2);
    let kept = &app.terminals[0];
    if kept.host_socket() != Some(socket.as_path()) {
        // Rare, and only under a loaded suite so far (#2553): the restore
        // gave this pane a fresh shell. Say why, so the failure names its
        // cause: whether the host still answers, and what attaching gives.
        let alive = crate::session::is_alive(&socket);
        let attach = crate::widgets::terminal::PtyTerminal::attach_hosted(&socket)
            .map(|_| ())
            .map_err(|e| format!("{e:#}"));
        panic!(
            "not reattached: the pane's host is {:?}; the live host answers a probe now: \
             {alive}; attaching to it now gives {attach:?}",
            kept.host_socket()
        );
    }
    assert_eq!(kept.manual_name(), Some("kept"));
    // A real shell painting into the pane, so a load-scaled wait (#307): a
    // fixed 4 s ran out under a full parallel suite (#2553).
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "the reattached pane to show the live shell's screen",
        || kept.grid_lines().0.iter().any(|l| l.contains("still-42")),
    );
    let (lines, _) = kept.grid_lines();
    assert!(
        !lines.iter().any(|l| l.contains("old transcript")),
        "the live screen, not the saved transcript: {lines:?}"
    );
    let gone = &app.terminals[1];
    assert_eq!(
        gone.host_socket(),
        None,
        "a dead host falls back to a fresh shell"
    );
    assert_eq!(gone.manual_name(), Some("gone"));

    let saved = crate::terminal_session::load(&session);
    let saved = &saved[&root_key];
    assert_eq!(
        saved.panes[0].host.as_deref(),
        Some(socket.to_str().unwrap())
    );
    assert_eq!(saved.panes[1].host, None);

    // Quitting closes the panes, which ends the reattached shell too.
    drop(app);
    host.join().unwrap().unwrap();
}

#[test]
fn a_view_request_from_a_pane_opens_the_file_in_the_editor() {
    // #362: the point of the whole channel. A shell prompt asks, and the file
    // arrives as an editor tab exactly as an Explorer click would leave it.
    let tmp = tempfile::tempdir().unwrap();
    let target = tmp.path().join("report.txt");
    std::fs::write(&target, "hello from a pane").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.focus_pane(Pane::Terminal);
    let sock = seat_view_listener(&mut app, tmp.path());

    let client = view_from_a_pane(&sock, &target);
    drain_until_answered(&mut app, &client);
    assert_eq!(client.join().unwrap(), crate::view_ipc::ViewReply::Ok);

    let open = app.editor.editors[app.editor.active_index()].path.clone();
    assert_eq!(
        open.as_deref(),
        Some(target.as_path()),
        "the requested file must be the active tab"
    );
    assert!(
        app.focus == Pane::Editor,
        "the user asked to look at it, so focus follows"
    );
}

/// #362 & #1453: `apply_pane_env` propagates or clears `CROFT_VIEW_SOCK`
/// (including inherited values), sets `TERM_PROGRAM=croft` and `TERM`, strips
/// host terminal markers, and preserves unrelated user environment variables.
#[test]
fn apply_pane_env_sets_croft_identity_and_view_socket_policy() {
    // Bound socket: carried alongside TERM.
    let mut cmd = portable_pty::CommandBuilder::new("/bin/sh");
    crate::widgets::terminal::apply_pane_env(
        &mut cmd,
        Some(std::path::Path::new("/tmp/croft-view-probe.sock")),
    );
    let carried: Vec<(String, String)> = cmd
        .iter_extra_env_as_str()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    assert!(
        carried
            .iter()
            .any(|(k, v)| k == crate::view_ipc::SOCK_ENV && v == "/tmp/croft-view-probe.sock"),
        "a pane's command must carry the view socket: {carried:?}"
    );
    assert!(
        carried
            .iter()
            .any(|(k, v)| k == "TERM" && v == "xterm-256color"),
        "TERM must still be applied: {carried:?}"
    );

    // Unbound socket without an inherited value: omitted from extra env.
    let mut cmd = portable_pty::CommandBuilder::new("/bin/sh");
    crate::widgets::terminal::apply_pane_env(&mut cmd, None);
    let extra: Vec<(String, String)> = cmd
        .iter_extra_env_as_str()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    assert!(
        !extra.iter().any(|(k, _)| k == crate::view_ipc::SOCK_ENV),
        "no socket bound means no variable: {extra:?}"
    );
    assert!(
        extra.iter().any(|(k, _)| k == "TERM"),
        "and the pane is still given its terminal identity: {extra:?}"
    );

    // Unbound socket WITH an inherited outer socket and host terminal markers:
    // read through `iter_full_env_as_str` (what the child actually receives).
    let mut cmd = portable_pty::CommandBuilder::new("/bin/sh");
    cmd.env(crate::view_ipc::SOCK_ENV, "/tmp/outer-croft.sock");
    cmd.env("TERM_PROGRAM", "ghostty");
    cmd.env("KITTY_WINDOW_ID", "1");
    cmd.env("GHOSTTY_RESOURCES_DIR", "/usr/share/ghostty");
    cmd.env("LC_TERMINAL", "iTerm2");
    cmd.env("PATH_PROBE_1453", "kept");
    crate::widgets::terminal::apply_pane_env(&mut cmd, None);
    let env: std::collections::HashMap<String, String> = cmd
        .iter_full_env_as_str()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    assert!(
        !env.contains_key(crate::view_ipc::SOCK_ENV),
        "an inherited socket must be CLEARED when none is bound: {env:?}"
    );
    assert_eq!(env.get("TERM_PROGRAM").map(String::as_str), Some("croft"));
    assert_eq!(
        env.get("TERM_PROGRAM_VERSION").map(String::as_str),
        Some(env!("CARGO_PKG_VERSION"))
    );
    for host_only in ["KITTY_WINDOW_ID", "GHOSTTY_RESOURCES_DIR", "LC_TERMINAL"] {
        assert!(!env.contains_key(host_only), "{host_only} leaked: {env:?}");
    }
    assert!(
        matches!(
            env.get("CROFT_INLINE_IMAGES").map(String::as_str),
            Some("0" | "1")
        ),
        "a pane says whether its images show: {env:?}"
    );
    assert_eq!(env.get("PATH_PROBE_1453").map(String::as_str), Some("kept"));
    assert_eq!(env.get("TERM").map(String::as_str), Some("xterm-256color"));
}

/// #678: Claude Code (or tmux, nvim) copying a selection through OSC 52 in
/// a croft pane must land where croft's own copy lands. Dropping it broke
/// copy on a remote box, where OSC 52 is the program's only clipboard.
#[test]
fn a_pane_program_osc52_copy_reaches_the_clipboard_on_the_drain_tick() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    crate::clipboard::test_clip::mock_write("before");
    // "Y29waWVk" is "copied"; the empty store first is a program clearing
    // the clipboard at startup and must not wipe it.
    let script =
        "read x; printf '\\033]52;c;\\007'; read y; printf '\\033]52;c;Y29waWVk\\007'; sleep 30";
    app.terminals[0] = crate::widgets::terminal::PtyTerminal::new_running(
        "/bin/sh",
        &[String::from("-c"), String::from(script)],
        tmp.path(),
    )
    .unwrap();
    app.terminals[0].write_input(b"\n");
    // The empty store has no visible output to wait on, so give it the
    // same budget the real copy gets and require that nothing changed.
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(300);
    while std::time::Instant::now() < deadline {
        app.drain_terminal_bells();
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(
        crate::clipboard::test_clip::mock_read().as_deref(),
        Some("before"),
        "an empty OSC 52 store must not wipe the clipboard"
    );
    app.terminals[0].write_input(b"\n");
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "the pane's OSC 52 copy to reach the clipboard",
        || {
            app.drain_terminal_bells();
            crate::clipboard::test_clip::mock_read().as_deref() == Some("copied")
        },
    );
    assert!(
        app.status.starts_with("Copied 6 chars"),
        "the copy is reported like croft's own, status: {}",
        app.status
    );
}

/// A recorded row's width as a player draws it: its characters with the
/// SGR and cursor escapes (#356) taken out, since those occupy no column.
fn visible_width(row: &str) -> usize {
    crate::remote_connect::strip_ansi(row.as_bytes())
        .chars()
        .count()
}

/// The output frames of the one cast `app` wrote into its workspace.
fn recorded_frames(app: &App) -> Vec<String> {
    let path = std::fs::read_dir(app.workspace_root())
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .find(|p| p.extension().is_some_and(|x| x == "cast"))
        .expect("a .cast file was written");
    std::fs::read_to_string(&path)
        .unwrap()
        .lines()
        .skip(1)
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|ev| ev[1] == "o")
        .filter_map(|ev| ev[2].as_str().map(String::from))
        .collect()
}

/// #356: recorded frames preserve SGR colour runs, cursor position/hiding,
/// redact sensitive rows plain while keeping neighbours coloured, and do not
/// split single-colour runs across soft wraps or wide characters.
#[test]
fn recorded_frame_preserves_colours_cursor_redaction_and_wide_runs() {
    assert_eq!(super::cursor_suffix(None), "\u{1b}[?25l");
    assert_eq!(super::cursor_suffix(Some((0, 0))), "\u{1b}[1;1H\u{1b}[?25h");
    assert_eq!(super::cursor_suffix(Some((3, 6))), "\u{1b}[4;7H\u{1b}[?25h");

    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    // Silent child so no live shell prompt moves the cursor between recording
    // and checking `screen_ansi_wrapped`.
    app.terminals[0] = crate::widgets::terminal::PtyTerminal::new_running(
        "/bin/sh",
        &[String::from("-c"), String::from("exec sleep 600")],
        tmp.path(),
    )
    .unwrap();
    app.terminals[0].last_inner = ratatui::layout::Rect {
        x: 1,
        y: 1,
        width: 60,
        height: 10,
    };
    app.terminals[0].resize(60, 10);
    let secret = "AKIAIOSFODNN7EXAMPLE";
    app.terminals[0].feed_bytes_for_test(
        format!(
            "\r\n\x1b[1;31mQQRED\x1b[0m plain\r\n\x1b[32mexport KEY={secret}\x1b[0m\r\n\x1b[34mQQBLUE\x1b[0m\r\n"
        )
        .as_bytes(),
    );

    app.run_command(crate::widgets::command_palette::Command::ToggleSessionRecording);
    app.record_active_screen();
    app.run_command(crate::widgets::command_palette::Command::ToggleSessionRecording);

    let frames = recorded_frames(&app);
    let frame = frames.first().expect("an output event");
    assert!(
        frame.contains("\u{1b}[1;31mQQRED\u{1b}[0m plain"),
        "the red, bold run is recorded as SGR: {frame:?}"
    );
    let (row, col) = app.terminals[0]
        .screen_ansi_wrapped()
        .1
        .expect("the quiet pane shows its cursor");
    assert!(
        frame.ends_with(&format!("\u{1b}[{};{}H\u{1b}[?25h", row + 1, col + 1)),
        "the cursor is put back where the pane has it: {frame:?}"
    );
    assert!(
        !frame.contains(secret),
        "the key reached the cast: {frame:?}"
    );
    let masked = frame
        .split("\r\n")
        .find(|row| row.contains("export KEY="))
        .expect("the masked row is recorded");
    assert!(
        !masked.contains('\u{1b}'),
        "the masked row carries no escapes: {masked:?}"
    );
    assert!(
        frame.contains("\u{1b}[34mQQBLUE\u{1b}[0m"),
        "the next row keeps its colour: {frame:?}"
    );

    // A single-colour run stays whole across a soft-wrap column and a wide char.
    app.terminals[0].resize(20, 6);
    let long = "y".repeat(30);
    app.terminals[0].feed_bytes_for_test(
        format!("\r\n\x1b[33m{long}\x1b[0m\r\n\x1b[32mab\u{4e2d}cd\x1b[0m\r\n").as_bytes(),
    );
    let (rows, _) = app.terminals[0].screen_ansi_wrapped();
    let ansi: Vec<&str> = rows.iter().map(|(_, a, _)| a.as_str()).collect();
    let first = format!("\x1b[33m{}\x1b[0m", "y".repeat(20));
    assert!(
        ansi.contains(&first.as_str()),
        "the wrapped row is one run: {ansi:?}"
    );
    assert!(
        ansi.contains(&"\x1b[32mab\u{4e2d}cd\x1b[0m"),
        "the wide char sits inside its run: {ansi:?}"
    );
}

/// Negatives (#1580): `Ctrl`+`N` in a terminal or vim mode and shifted/alt
/// `Cmd+N` chords do not open a tab; Esc on the Save As prompt keeps the
/// untitled tab dirty with its text.
#[test]
fn ctrl_n_leaves_terminals_vim_and_shifted_chords_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "b.txt", "keep\n");
    app.handle_key(key(
        KeyCode::Char('n'),
        KeyModifiers::SUPER | KeyModifiers::SHIFT,
    ))
    .unwrap();
    app.handle_key(key(
        KeyCode::Char('n'),
        KeyModifiers::SUPER | KeyModifiers::ALT,
    ))
    .unwrap();
    app.focus = Pane::Terminal;
    app.handle_key(key(KeyCode::Char('n'), KeyModifiers::CONTROL))
        .unwrap();
    app.focus_pane(Pane::Editor);
    app.vim.enabled = true;
    app.handle_key(key(KeyCode::Char('n'), KeyModifiers::CONTROL))
        .unwrap();
    assert_eq!(app.editor.tab_count(), 1, "no untitled tab opened");
    assert_eq!(
        app.editor.path.as_deref(),
        Some(tmp.path().join("b.txt").as_path())
    );

    app.vim.enabled = false;
    app.handle_key(key(KeyCode::Char('n'), KeyModifiers::SUPER))
        .unwrap();
    type_keys(&mut app, "note");
    app.save();
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(app.prompt.is_none());
    assert_eq!(app.editor.path, None);
    assert_eq!(app.editor.lines[0], "note");
    assert!(app.editor.dirty);
}

/// #1274: a multi-line paste into a plain shell waits for confirmation, ignores
/// pane-switch clicks while asking, and delivers to the checked pane on Enter.
#[test]
fn multiline_paste_confirmation_holds_and_ignores_pane_switch_click() {
    let (mut app, _tmp) = two_pane_paste_app();
    app.handle_paste(TWO_LINES);
    assert_eq!(pasted(&app), "", "nothing runs before the user agrees");
    assert!(app.pending_terminal_paste.is_some());
    let other = app.panel_hits.rail_rows[1];
    left_click(&mut app, other.x + 1, other.y);
    assert_eq!(app.active_terminal, 0, "the click is ignored while asking");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(pasted(&app), TWO_LINES, "the checked pane gets the paste");
    assert!(app.pending_terminal_paste.is_none());
}

/// A quiet 30-column pane holding `text`, with the find bar open on it. On
/// Croft Black, which leaves an unmatched cell on the host's own background
/// (`Color::Reset`) where Croft Loch fills it with its canvas.
fn wrapped_find_app(text: &str) -> (tempfile::TempDir, App) {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.apply_theme(crate::theme::Theme::BLACK);
    app.terminals[0] = crate::widgets::terminal::PtyTerminal::new_running(
        "/bin/sleep",
        &[String::from("60")],
        tmp.path(),
    )
    .unwrap();
    app.terminals[0].resize(30, 10);
    app.terminals[0].feed_bytes_for_test(format!("\x1b[2J\x1b[H{text}").as_bytes());
    app.focus_pane(Pane::Terminal);
    app.open_terminal_find();
    (tmp, app)
}

fn terminal_find_count(app: &mut App, query: &str) -> usize {
    app.terminal_find_set_query(query.to_string());
    app.terminal_find.as_ref().unwrap().match_count
}

/// The background the pane paints at `col` of the `row`th screen row of
/// the fed text (the pane's run-label header may sit above it).
fn terminal_cell_bg(app: &mut App, row: u16, col: u16) -> ratatui::style::Color {
    let area = ratatui::layout::Rect::new(0, 0, 32, 12);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    ratatui::widgets::Widget::render(&mut app.terminals[0], area, &mut buf);
    let first = (1..area.height - 1)
        .find(|&y| buf[(1, y)].symbol() == "x")
        .expect("the fed text is on screen");
    buf[(col + 1, first + row)].bg
}

/// #1275: terminal find matches and highlights across a soft wrap, never joins
/// hard-newline rows, and counts exact-edge and edge-spanning matches once.
#[test]
fn terminal_find_soft_wrap_and_boundary_matching() {
    let line = format!("{}connection-refused port 5432\r\n", "x".repeat(24));
    let (_tmp, mut app) = wrapped_find_app(&line);
    assert_eq!(terminal_find_count(&mut app, "connection-refused"), 1);
    assert_eq!(
        app.terminal_find.as_ref().unwrap().match_index,
        Some(1),
        "1 of 1"
    );
    let reset = ratatui::style::Color::Reset;
    // `connec` ends row 0; `tion-refused` starts row 1.
    let first_half = terminal_cell_bg(&mut app, 0, 26);
    let second_half = terminal_cell_bg(&mut app, 1, 8);
    assert_ne!(first_half, reset, "the half before the wrap is painted");
    assert_eq!(first_half, second_half, "both halves are the active match");
    assert_eq!(terminal_cell_bg(&mut app, 0, 10), reset, "the x run is not");
    assert_eq!(terminal_cell_bg(&mut app, 1, 14), reset, "nor is `port`");

    // Hard newline between rows must never match across the boundary.
    let hard = format!("{}connec\r\ntion-refused\r\n", "x".repeat(24));
    app.terminals[0].clear_screen_and_scrollback();
    app.terminals[0].feed_bytes_for_test(format!("\x1b[2J\x1b[H{hard}").as_bytes());
    assert_eq!(terminal_find_count(&mut app, "connection-refused"), 0);
    assert_eq!(terminal_cell_bg(&mut app, 0, 26), reset);
    assert_eq!(terminal_find_count(&mut app, "connec"), 1);

    // Exact-edge and edge-spanning matches each count once.
    let edge = format!("{}abcdef{}\r\n", "x".repeat(24), "y".repeat(10));
    app.terminals[0].clear_screen_and_scrollback();
    app.terminals[0].feed_bytes_for_test(format!("\x1b[2J\x1b[H{edge}").as_bytes());
    assert_eq!(terminal_find_count(&mut app, "abcdef"), 1);
    assert_eq!(
        terminal_find_count(&mut app, "fyy"),
        1,
        "and across the edge"
    );
}

/// #1488 negative: a command that prints nothing (`clear`, `cd`) leaves the
/// pane's problems as they were; only a scan of real output replaces them.
#[test]
fn a_command_with_no_output_keeps_the_panes_problems() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let pane = app.run_project_task(long_task("make")).unwrap();
    let cwd = tmp.path().to_path_buf();
    assert!(app.apply_build_scan(
        pane,
        Some(&cwd),
        "make",
        "main.c:7:3: error: expected ';'\n"
    ));
    finish_pane_command(&mut app, pane, Some(0), 10);
    assert_eq!(app.problems.groups().len(), 1, "still listed");
    // And the skip still covers the watcher's own finish when it does
    // report output.
    app.watch_published_panes.insert(pane);
    assert!(!app.apply_build_scan(pane, Some(&cwd), "tsc --watch", "a.c:1:1: error: old\n"));
    assert!(app.apply_build_scan(pane, Some(&cwd), "make", "b.c:1:1: error: new\n"));
}

/// OSC 22: the pointer is an I-beam over a terminal pane.
#[test]
fn the_pointer_is_an_i_beam_over_a_terminal_pane() {
    use crate::pointer_shape::PointerShape::{Arrow, Text};
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let area = app.terminals[app.active_terminal].last_area;
    assert!(area.width > 2 && area.height > 2, "the pane is on screen");
    let (col, row) = (area.x + area.width / 2, area.y + area.height / 2);
    assert_eq!(app.pointer_shape_at(col, row), Text);
    assert_eq!(
        app.pointer_shape_at(area.x + area.width - 1, row),
        Arrow,
        "the pane's border is not text"
    );
    assert_eq!(app.pointer_shape_at(0, 0), Arrow, "the title row is chrome");
}

#[test]
fn the_pointer_is_a_double_arrow_over_the_seams_that_resize_a_split() {
    use crate::pointer_shape::PointerShape::{Arrow, ResizeCols, ResizeRows};
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.show_terminal = true;
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let x = app.sidebar_splitter_x.expect("the sidebar seam is drawn");
    let y = app.terminal_splitter_y.expect("the terminal seam is drawn");
    // Sidebar | editor: a vertical line, dragged left and right. Either of
    // the two columns that grab it shows the arrow.
    assert_eq!(app.pointer_shape_at(x, 5), ResizeCols);
    assert_eq!(app.pointer_shape_at(x - 1, 5), ResizeCols);
    // Editor / terminal: a horizontal line, dragged up and down.
    // The panel header's tabs and buttons sit on that seam and act on a
    // click, so they keep the arrow; the free cells between them resize.
    let tab = app.panel_hits.terminal_tab;
    assert!(tab.width > 0, "the TERMINAL tab is drawn");
    assert_eq!(app.pointer_shape_at(tab.x, tab.y), Arrow, "a panel tab");
    let free = (x..100).find(|&c| app.pointer_shape_at(c, y) == ResizeRows);
    assert!(free.is_some(), "some header cell still resizes");
    assert_eq!(app.pointer_shape_at(free.unwrap(), y - 1), ResizeRows);
    // Inside the sidebar on the seam's row it is chrome again.
    assert_eq!(app.pointer_shape_at(2, y), Arrow);
    // A drag in progress keeps its arrow wherever the pointer strays.
    app.gesture = Some(Gesture::Splitter(SplitterDrag::Sidebar));
    assert_eq!(app.pointer_shape_at(x + 30, 3), ResizeCols);
}

#[test]
fn a_bracketed_paste_into_the_terminal_find_bar_lands_at_the_caret() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.focus_pane(Pane::Terminal);
    app.open_terminal_find();
    app.terminal_find_set_query(String::from("ac"));
    app.terminal_find.as_mut().unwrap().set_caret(1);
    app.handle_paste("b\n");
    let find = app.terminal_find.as_ref().unwrap();
    assert_eq!(find.query, "abc");
    assert_eq!(find.caret(), 2, "the caret stays after what was pasted");
}

/// The bug (#2667, #614): the shell's grey history suggestion is drawn with
/// the shell's line under every pop-up (never over Settings or confirms), and
/// typing past a painted suggestion invalidates it so Right does not accept a
/// stale completion.
#[test]
fn the_shell_suggestion_never_draws_over_a_popup() {
    use crate::app::popups::Popup;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.command_history =
        crate::command_history::CommandHistory::load(&tmp.path().join("hist.jsonl"));
    // A long typed line puts the suggestion in the middle of the screen,
    // under the pop-ups drawn there; the newlines put it mid-terminal.
    let typed = format!("echo {}", "a".repeat(60));
    app.command_history
        .entries
        .push(crate::command_history::HistoryEntry {
            cmd: format!("{typed} && echo done"),
            cwd: String::new(),
            host: String::new(),
            exit: Some(0),
            dur_ms: 0,
            ts: 0,
        });
    let script = format!(
        "printf '\\n\\n\\n\\n\\n\\n\\n\\n\\n\\n\\033]133;A\\007$ \\033]133;B\\007{typed}'; sleep 30"
    );
    app.terminals[0] = crate::widgets::terminal::PtyTerminal::new_running(
        "/bin/sh",
        &[String::from("-c"), script],
        tmp.path(),
    )
    .unwrap();
    app.active_terminal = 0;
    app.show_terminal = true;
    app.terminal_maximized = true;
    app.focus_pane(Pane::Terminal);
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 45)).unwrap();
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "the shell's suggestion to show",
        || {
            term.draw(|f| app.render(f)).unwrap();
            app.term_suggestion.is_some()
        },
    );
    let mut draw = |app: &mut App, suggest: bool| {
        app.term_suggest_enabled = suggest;
        term.draw(|f| app.render(f)).unwrap().buffer.clone()
    };
    let base = draw(&mut app, false);
    let shown = draw(&mut app, true);
    let suggestion: Vec<(u16, u16)> = base
        .content
        .iter()
        .enumerate()
        .filter(|(i, c)| shown.content[*i] != **c)
        .map(|(i, _)| base.pos_of(i))
        .collect();
    assert!(
        !suggestion.is_empty(),
        "the suggestion must show with no pop-up open"
    );

    let mut over = Vec::new();
    let mut covering = Vec::new();
    for p in Popup::ALL {
        let _hook = super::popups::open(&mut app, p);
        let without = draw(&mut app, false);
        let with = draw(&mut app, true);
        // Cells the pop-up drew, and cells the suggestion drew over it.
        // A backdrop that only dims the text behind a picker is not the
        // pop-up itself: the suggestion is dimmed with the rest of the line.
        let popup = |xy: (u16, u16)| {
            without[xy].symbol() != base[xy].symbol() || without[xy].bg != base[xy].bg
        };
        if suggestion.iter().any(|&xy| popup(xy)) {
            covering.push(p);
        }
        // Only the suggestion's own cells: a spinner elsewhere in a pop-up
        // may move between the two frames.
        let drawn_over = suggestion
            .iter()
            .filter(|&&xy| with[xy] != without[xy] && popup(xy))
            .count();
        if drawn_over > 0 {
            over.push(format!("{p:?} ({drawn_over} cells)"));
        }
        super::popups::close(&mut app, p);
        assert!(!p.is_open(&app), "{p:?} must close again");
    }
    assert!(
        covering.contains(&Popup::SettingsEditor),
        "Settings must cover the suggestion, or this test proves nothing: {covering:?}"
    );
    assert!(
        over.is_empty(),
        "the shell's suggestion was drawn over these pop-ups: {}",
        over.join(", ")
    );

    // #614: a key typed after a suggestion was painted makes it stale; Right
    // before the echo arrives moves the cursor instead of accepting it.
    let before = app.terminals[0].written_bytes_for_test().len();
    app.term_suggestion = Some((0, String::from("g"), String::from("it status")));
    app.handle_terminal_key(key(KeyCode::Char('i'), KeyModifiers::NONE));
    app.term_suggestion = Some((0, String::from("g"), String::from("it status")));
    app.handle_terminal_key(key(KeyCode::Right, KeyModifiers::NONE));
    let written =
        String::from_utf8_lossy(&app.terminals[0].written_bytes_for_test()[before..]).into_owned();
    assert!(!written.contains("it status"), "{written:?}");
}

#[test]
fn failed_terminal_inline_image_is_not_rebaked_on_every_frame() {
    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        let mut crc = flate2::Crc::new();
        crc.update(kind);
        crc.update(data);
        out.extend_from_slice(&crc.sum().to_be_bytes());
    }
    // Valid 16x16 IHDR (passes header validation), corrupt IDAT (fails decode).
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&16u32.to_be_bytes());
    ihdr.extend_from_slice(&16u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    let mut broken_png = b"\x89PNG\r\n\x1a\n".to_vec();
    chunk(&mut broken_png, b"IHDR", &ihdr);
    chunk(&mut broken_png, b"IDAT", b"not-valid-zlib");
    chunk(&mut broken_png, b"IEND", &[]);

    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.inline_protocol = crate::iterm2_inline::InlineImageProtocol::ITerm2;
    app.cell_pixel = Some((10, 20));
    app.focus_pane(Pane::Terminal);
    app.terminals[0] = crate::widgets::terminal::PtyTerminal::new_running(
        "/bin/sleep",
        &[String::from("30")],
        tmp.path(),
    )
    .unwrap();
    app.terminals[0].push_image_for_test(broken_png);

    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 50)).unwrap();
    crate::iterm2_inline::FIT_IMAGE_BAKES.with(|c| c.set(0));
    term.draw(|f| app.render(f)).unwrap();
    let after_first = crate::iterm2_inline::FIT_IMAGE_BAKES.with(|c| c.get());
    term.draw(|f| app.render(f)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let after_three = crate::iterm2_inline::FIT_IMAGE_BAKES.with(|c| c.get());
    assert_eq!(after_first, 1, "first frame attempts the bake once");
    assert_eq!(
        after_three, 1,
        "subsequent frames must not retry a failed terminal inline image"
    );
    assert!(app.terminal_image_payload().is_none());
}

/// Unauthenticated OSC 133 marks never poison command history or suggestions,
/// their decoration menu flags them as unverified while previewing the command,
/// and rerunning requires un-modified confirmation (`y` runs, Esc/modified keys
/// do not).
#[test]
fn unauthenticated_osc133_blocks_history_and_requires_rerun_confirmation() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.command_history =
        crate::command_history::CommandHistory::load(&tmp.path().join("hist.jsonl"));
    let marker = tmp.path().join("ran.txt");
    let script = format!(
        "printf '\\033]133;A\\007$ \\033]133;B\\007echo SAFE_PREVIEW\\n\\033]133;C\\007out\\n\\033]133;D;0\\007'; read line; printf '%s' \"$line\" > '{}'; sleep 30",
        marker.display()
    );
    app.terminals[0] = crate::widgets::terminal::PtyTerminal::new_running(
        "/bin/sh",
        &[String::from("-c"), script],
        tmp.path(),
    )
    .unwrap();
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "command decoration to land",
        || !app.terminals[0].command_decorations().is_empty(),
    );
    app.drain_terminal_bells();
    assert!(
        app.command_history.is_empty(),
        "unauthenticated OSC 133 must not record into durable command history: {:?}",
        app.command_history.entries
    );
    assert_eq!(
        app.command_history
            .suggest("echo", &tmp.path().display().to_string(), ""),
        None,
        "unauthenticated OSC 133 must not surface in autosuggestions"
    );

    let deco = app.terminals[0].command_decorations()[0];
    assert!(!deco.authenticated);

    // Decoration menu header must preview the command and tag unverified marks.
    app.open_command_decoration_menu((5, 5), deco);
    let menu = app.context_menu.as_ref().expect("menu opened");
    let MenuEntry::Header(ref header) = menu.items[0] else {
        panic!("expected header entry");
    };
    assert!(
        header.contains("unverified") && header.contains("echo SAFE_PREVIEW"),
        "menu header must warn on unverified marks and preview command: {header:?}"
    );
    app.context_menu = None;

    // Invoking rerun_command must park a confirm popup and NOT write to PTY.
    app.rerun_command(0, deco);
    let pending = app
        .pending_rerun_command
        .as_ref()
        .expect("rerun must open confirm modal");
    assert_eq!(pending.cmd, "echo SAFE_PREVIEW");
    assert!(!pending.authenticated);
    assert!(pending.destructive);
    assert!(!marker.exists(), "must not execute before confirmation");

    // Modified keys (Ctrl+Shift+Y, Ctrl+Enter) must not confirm the pending rerun.
    app.handle_key(key(
        KeyCode::Char('Y'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ))
    .unwrap();
    app.handle_key(key(KeyCode::Enter, KeyModifiers::CONTROL))
        .unwrap();
    assert!(
        app.pending_rerun_command.is_some(),
        "modified keys must not confirm or dismiss rerun modal"
    );
    assert!(!marker.exists(), "must not execute on modified keys");

    // Pressing Esc cancels without writing to the PTY.
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(app.pending_rerun_command.is_none());
    assert!(!marker.exists());

    // Re-opening and pressing Y executes the command.
    app.rerun_command(0, deco);
    app.handle_key(key(KeyCode::Char('y'), KeyModifiers::NONE))
        .unwrap();
    assert!(app.pending_rerun_command.is_none());
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "confirmed rerun to reach PTY",
        || marker.exists(),
    );
    assert_eq!(
        std::fs::read_to_string(&marker).unwrap(),
        "echo SAFE_PREVIEW"
    );
}

/// #1046: a row's text carries each cell's combining marks, and a mark is
/// part of its base char's word. A decomposed accent inside a word
/// (`a` + U+0301) must not split it for `w` and `b`, and `b` from the
/// accented first cell still wraps to the row above.
#[test]
fn copy_mode_word_motions_keep_a_combining_mark_inside_its_word() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.focus_pane(Pane::Terminal);
    app.terminals[0].feed_bytes_for_test("\r\nxy\r\na\u{301}bc def".as_bytes());
    app.open_terminal_copy_mode();
    app.handle_terminal_copy_mode_key(key(KeyCode::Char('0'), KeyModifiers::NONE));
    let accent_row = app.terminal_copy_mode.as_ref().unwrap().line;
    app.handle_terminal_copy_mode_key(key(KeyCode::Char('w'), KeyModifiers::NONE));
    let st = app.terminal_copy_mode.as_ref().unwrap();
    assert_eq!(
        (st.line, st.col),
        (accent_row, 4),
        "w from the accented word lands on 'def', not inside the word"
    );
    app.handle_terminal_copy_mode_key(key(KeyCode::Char('h'), KeyModifiers::NONE));
    app.handle_terminal_copy_mode_key(key(KeyCode::Char('h'), KeyModifiers::NONE));
    assert_eq!(app.terminal_copy_mode.as_ref().unwrap().col, 2, "on 'c'");
    app.handle_terminal_copy_mode_key(key(KeyCode::Char('b'), KeyModifiers::NONE));
    assert_eq!(
        app.terminal_copy_mode.as_ref().unwrap().col,
        0,
        "b from 'c' goes back to the accented 'a', the word's start"
    );
    app.handle_terminal_copy_mode_key(key(KeyCode::Char('b'), KeyModifiers::NONE));
    let st = app.terminal_copy_mode.as_ref().unwrap();
    assert_eq!(
        (st.line, st.col),
        (accent_row - 1, 1),
        "b from the accented first cell wraps to the end of the row above"
    );
}

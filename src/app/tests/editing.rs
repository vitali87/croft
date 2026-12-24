//! Editing a buffer: typing, the caret, selections, the clipboard, undo and
//! line operations.

use super::*;

/// Core editor/tree key-predicate table covering copy, cut, select-all, undo,
/// redo, paste, open-line-above, and delete-node chords.
#[test]
fn editor_key_predicates_match_expected_chords() {
    type Pred = fn(KeyEvent) -> bool;
    let cases: [(&str, Pred, KeyCode, KeyModifiers, bool); 31] = [
        (
            "Ctrl+C copy",
            is_editor_copy_key,
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
            true,
        ),
        (
            "Cmd+C copy",
            is_editor_copy_key,
            KeyCode::Char('c'),
            KeyModifiers::SUPER,
            true,
        ),
        (
            "plain c not copy",
            is_editor_copy_key,
            KeyCode::Char('c'),
            KeyModifiers::NONE,
            false,
        ),
        (
            "Ctrl+Insert copy",
            is_editor_copy_key,
            KeyCode::Insert,
            KeyModifiers::CONTROL,
            true,
        ),
        (
            "Insert not copy",
            is_editor_copy_key,
            KeyCode::Insert,
            KeyModifiers::NONE,
            false,
        ),
        (
            "Shift+Insert not copy",
            is_editor_copy_key,
            KeyCode::Insert,
            KeyModifiers::SHIFT,
            false,
        ),
        (
            "Ctrl+Shift+Insert not copy",
            is_editor_copy_key,
            KeyCode::Insert,
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
            false,
        ),
        (
            "Alt+Insert not copy",
            is_editor_copy_key,
            KeyCode::Insert,
            KeyModifiers::ALT,
            false,
        ),
        (
            "Ctrl+X cut",
            is_editor_cut_key,
            KeyCode::Char('x'),
            KeyModifiers::CONTROL,
            true,
        ),
        (
            "Cmd+X cut",
            is_editor_cut_key,
            KeyCode::Char('x'),
            KeyModifiers::SUPER,
            true,
        ),
        (
            "plain x not cut",
            is_editor_cut_key,
            KeyCode::Char('x'),
            KeyModifiers::NONE,
            false,
        ),
        (
            "Ctrl+A select all",
            is_editor_select_all_key,
            KeyCode::Char('a'),
            KeyModifiers::CONTROL,
            true,
        ),
        (
            "Cmd+A select all",
            is_editor_select_all_key,
            KeyCode::Char('a'),
            KeyModifiers::SUPER,
            true,
        ),
        (
            "plain a not select all",
            is_editor_select_all_key,
            KeyCode::Char('a'),
            KeyModifiers::NONE,
            false,
        ),
        (
            "Ctrl+Z undo",
            is_editor_undo_key,
            KeyCode::Char('z'),
            KeyModifiers::CONTROL,
            true,
        ),
        (
            "Cmd+Z undo",
            is_editor_undo_key,
            KeyCode::Char('z'),
            KeyModifiers::SUPER,
            true,
        ),
        (
            "plain z not undo",
            is_editor_undo_key,
            KeyCode::Char('z'),
            KeyModifiers::NONE,
            false,
        ),
        (
            "Cmd+Shift+Z not undo",
            is_editor_undo_key,
            KeyCode::Char('z'),
            KeyModifiers::SUPER | KeyModifiers::SHIFT,
            false,
        ),
        (
            "Cmd+Shift+Z redo",
            is_editor_redo_key,
            KeyCode::Char('z'),
            KeyModifiers::SUPER | KeyModifiers::SHIFT,
            true,
        ),
        (
            "Ctrl+Shift+Z redo",
            is_editor_redo_key,
            KeyCode::Char('z'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
            true,
        ),
        (
            "Cmd+Z not redo",
            is_editor_redo_key,
            KeyCode::Char('z'),
            KeyModifiers::SUPER,
            false,
        ),
        (
            "Ctrl+Z not redo",
            is_editor_redo_key,
            KeyCode::Char('z'),
            KeyModifiers::CONTROL,
            false,
        ),
        (
            "Cmd+V paste",
            is_editor_paste_key,
            KeyCode::Char('v'),
            KeyModifiers::SUPER,
            true,
        ),
        (
            "Ctrl+V paste",
            is_editor_paste_key,
            KeyCode::Char('v'),
            KeyModifiers::CONTROL,
            true,
        ),
        (
            "0x16 paste",
            is_editor_paste_key,
            KeyCode::Char('\u{16}'),
            KeyModifiers::NONE,
            true,
        ),
        (
            "plain v not paste",
            is_editor_paste_key,
            KeyCode::Char('v'),
            KeyModifiers::NONE,
            false,
        ),
        (
            "Cmd+A not paste",
            is_editor_paste_key,
            KeyCode::Char('a'),
            KeyModifiers::SUPER,
            false,
        ),
        (
            "Shift+Insert editor paste",
            is_editor_paste_key,
            KeyCode::Insert,
            KeyModifiers::SHIFT,
            true,
        ),
        (
            "Shift+Insert search paste",
            is_search_paste_key,
            KeyCode::Insert,
            KeyModifiers::SHIFT,
            true,
        ),
        (
            "Cmd+Backspace delete node",
            is_delete_node_key,
            KeyCode::Backspace,
            KeyModifiers::SUPER,
            true,
        ),
        (
            "Backspace delete node",
            is_delete_node_key,
            KeyCode::Backspace,
            KeyModifiers::NONE,
            true,
        ),
    ];
    for (label, pred, code, mods, want) in cases {
        assert_eq!(pred(key(code, mods)), want, "{label}");
    }

    // Other Insert modifier combinations must not paste.
    for mods in [
        KeyModifiers::NONE,
        KeyModifiers::CONTROL,
        KeyModifiers::SHIFT | KeyModifiers::CONTROL,
        KeyModifiers::SHIFT | KeyModifiers::ALT,
    ] {
        assert!(!is_editor_paste_key(key(KeyCode::Insert, mods)), "{mods:?}");
    }

    // Open-line-above lives on Cmd/Ctrl+Shift+Enter, not Cmd+Shift+O.
    assert!(is_editor_open_line_above_key(key(
        KeyCode::Enter,
        KeyModifiers::SUPER | KeyModifiers::SHIFT
    )));
    assert!(is_editor_open_line_above_key(key(
        KeyCode::Enter,
        KeyModifiers::CONTROL | KeyModifiers::SHIFT
    )));
    assert!(!is_editor_open_line_above_key(key(
        KeyCode::Char('o'),
        KeyModifiers::SUPER | KeyModifiers::SHIFT
    )));
}

/// Cmd+C from the croft terminal pane must land the selection on the
/// real macOS clipboard. This is the user-visible regression test
/// for the long-standing "I copied from croft and pbpaste shows the
/// previous value" bug, where the old OSC 52 path was silently
/// dropped by the host terminal. The contract: a copy through
/// `App::copy_where_pasted`, which every copy croft makes goes through
/// (#2070), puts the text on the system pasteboard such
/// that `clipboard::read_string` (which is what Cmd+V uses) returns
/// the same bytes. If this ever fails again, copy/paste between
/// croft and other apps is broken and the test must catch it before
/// the binary ships.
#[cfg(target_os = "macos")]
#[test]
fn a_copy_writes_text_to_the_macos_system_pasteboard() {
    let _g = crate::clipboard::lock_clipboard_for_test();
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let sentinel = format!(
        "croft-copy-helper-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    assert_eq!(
        app.copy_where_pasted(&sentinel),
        CopyLanding::Clipboard,
        "on macOS, a copy must land via NSPasteboard rather than fall back to OSC 52 (whose host-terminal quirks can silently drop the write)"
    );
    let got = crate::clipboard::read_string().expect("read_string must see what we just wrote");
    assert_eq!(
        got, sentinel,
        "round-trip through the system pasteboard must be byte-exact - if this ever drifts, every Cmd+C from croft is silently lossy"
    );
}

// Exercises the macOS-native NSPasteboard backend (`clipboard::macos`), which
// only exists on macOS — gate it like the sibling native tests in
// `clipboard.rs` so the Linux/Android test binaries still compile and run
// everything else (an ungated macOS-only test fails to *compile* off-macOS,
// poisoning the whole test target rather than just skipping).
#[cfg(target_os = "macos")]
#[test]
fn lock_clipboard_for_test_restores_prior_clipboard_text_on_drop() {
    // Tests that hit the real NSPasteboard must never leave their
    // sentinels behind. This test simulates a user already having
    // text on the clipboard, runs a guarded section that writes a
    // sentinel, drops the guard, and asserts the clipboard now
    // reads back the simulated "user" text rather than the test
    // sentinel.
    //
    // To avoid leaking the simulated text into the developer's real
    // clipboard, capture the genuine pre-test contents first and
    // restore them at the very end via a Drop guard so even a panic
    // in the middle leaves the host clipboard untouched.
    struct RestoreClip(Option<String>);
    impl Drop for RestoreClip {
        fn drop(&mut self) {
            match self.0.take() {
                Some(s) => {
                    crate::clipboard::macos::write_string_native(&s);
                }
                None => crate::clipboard::macos::clear_native(),
            }
        }
    }
    let _restore = RestoreClip(crate::clipboard::macos::read_string_native());

    let pre = format!("user-preexisting-clip-{}", std::process::id());
    crate::clipboard::macos::write_string_native(&pre);
    {
        let _g = crate::clipboard::lock_clipboard_for_test();
        let sentinel = "test-sentinel-should-not-leak";
        assert!(
            crate::clipboard::write_string(sentinel),
            "guard-held write must hit the real NSPasteboard"
        );
        assert_eq!(
            crate::clipboard::read_string().as_deref(),
            Some(sentinel),
            "while the guard is held the test reads what it just wrote"
        );
    }
    let after = crate::clipboard::macos::read_string_native();
    assert_eq!(
        after.as_deref(),
        Some(pre.as_str()),
        "dropping the guard MUST restore the pre-test clipboard so a cargo test run never leaves a test sentinel on the developer's system clipboard for the next paste to surface"
    );
}

/// #1161, #1181: palette comment commands handle XML-family files, `Ctrl+/`
/// comments by extension (e.g. `.kt`), reports unsupported extensions, and
/// stays silent on blank lines of comment-capable languages.
#[test]
fn comment_commands_and_ctrl_slash_handle_xml_extensions_and_blank_lines() {
    use crate::widgets::command_palette::Command as Cmd;
    let tmp = tempfile::tempdir().unwrap();
    for name in ["doc.xml", "schema.xsd", "Info.plist"] {
        let f = tmp.path().join(name);
        std::fs::write(&f, "<root>\n  <item id=\"1\">hello</item>\n</root>\n").unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.editor.open_pinned(&f).unwrap();
        app.editor.cursor_row = 1;
        for cmd in [Cmd::ToggleBlockComment, Cmd::ToggleLineComment] {
            app.run_command(cmd);
            assert_eq!(
                app.editor.lines[1], "  <!-- <item id=\"1\">hello</item> -->",
                "{name} {cmd:?}"
            );
            assert!(!app.status.contains("no "), "{name}: {}", app.status);
            app.editor.cursor_row = 1;
            app.run_command(cmd);
            assert_eq!(
                app.editor.lines[1], "  <item id=\"1\">hello</item>",
                "{name}"
            );
            app.editor.cursor_row = 1;
        }
    }

    // Unsupported extension reports no comment for both palette and Ctrl+/.
    let plain = tmp.path().join("data.unknownext");
    std::fs::write(&plain, "hello\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&plain).unwrap();
    app.focus_pane(Pane::Editor);
    app.run_command(Cmd::ToggleLineComment);
    assert_eq!(app.editor.lines[0], "hello");
    assert!(app.status.contains("no comment"), "{}", app.status);
    app.status.clear();
    app.handle_key(key(KeyCode::Char('/'), KeyModifiers::CONTROL))
        .unwrap();
    assert_eq!(app.editor.lines[0], "hello");
    assert_eq!(
        app.status,
        "Toggle Line Comment: no comment for this language"
    );

    // Extension-known language without a grammar comments cleanly.
    let kt = tmp.path().join("App.kt");
    std::fs::write(&kt, "class App\n").unwrap();
    app.editor.open_pinned(&kt).unwrap();
    app.status.clear();
    app.handle_key(key(KeyCode::Char('/'), KeyModifiers::CONTROL))
        .unwrap();
    assert_eq!(app.editor.lines[0], "// class App");
    assert!(app.status.is_empty(), "{}", app.status);

    // Blank lines of comment-capable languages do not claim "no comment".
    for (name, text) in [("main.rs", "   \n"), ("index.html", "\n")] {
        let path = tmp.path().join(name);
        std::fs::write(&path, text).unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.editor.open_pinned(&path).unwrap();
        app.focus_pane(Pane::Editor);
        app.status.clear();
        app.handle_key(key(KeyCode::Char('/'), KeyModifiers::CONTROL))
            .unwrap();
        assert_eq!(app.editor.lines[0], text.trim_end_matches('\n'), "{name}");
        assert!(app.status.is_empty(), "{name}: {}", app.status);
    }
}

/// #1007: without the kitty keyboard protocol Ctrl+/ arrives as 0x1F,
/// which crossterm reads as Ctrl+7: it comments the line instead of
/// switching to tab 7, and Ctrl+\ and Ctrl+] (Ctrl+4, Ctrl+5) switch no
/// tab either. A terminal that does speak the protocol keeps Ctrl+7 as
/// tab 7.
#[test]
fn legacy_ctrl_slash_comments_the_line_instead_of_switching_tabs() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let files: Vec<PathBuf> = (0..7)
        .map(|i| {
            let p = tmp.path().join(format!("f{i}.py"));
            std::fs::write(&p, "x = 1\n").unwrap();
            p
        })
        .collect();
    for f in &files {
        app.editor.open_pinned(f).unwrap();
    }
    app.editor.select(0);
    app.focus_pane(Pane::Editor);
    let shown = |app: &App| app.editor.path.clone();

    app.legacy_ctrl_punct = true;
    for digit in ['4', '5'] {
        app.handle_key(key(KeyCode::Char(digit), KeyModifiers::CONTROL))
            .unwrap();
        assert_eq!(shown(&app).as_ref(), Some(&files[0]), "Ctrl+{digit}");
    }
    app.handle_key(key(KeyCode::Char('7'), KeyModifiers::CONTROL))
        .unwrap();
    assert_eq!(shown(&app).as_ref(), Some(&files[0]));
    assert_eq!(app.editor.lines[0], "# x = 1");

    app.legacy_ctrl_punct = false;
    app.handle_key(key(KeyCode::Char('7'), KeyModifiers::CONTROL))
        .unwrap();
    assert_eq!(shown(&app).as_ref(), Some(&files[6]), "a real Ctrl+7");
}

/// #1563: Down/Up keep column between interior lines, reach line ends on the
/// first and last line, and Shift+Down/Shift+Up select through document ends.
#[test]
fn up_down_arrows_keep_column_and_reach_document_ends() {
    let (_tmp, mut app) = app_with_run_script();
    let last = app.editor.lines.len() - 1;
    assert_eq!(app.editor.lines[last], "done");

    // Interior lines keep the column.
    app.editor.cursor_col = 5;
    app.handle_key(key(KeyCode::Down, KeyModifiers::NONE))
        .unwrap();
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (1, 5));
    app.handle_key(key(KeyCode::Up, KeyModifiers::NONE))
        .unwrap();
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (0, 5));

    // Edge lines jump to line end / line start.
    app.editor.cursor_row = last;
    app.editor.cursor_col = 1;
    app.handle_key(key(KeyCode::Down, KeyModifiers::NONE))
        .unwrap();
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (last, 4));
    app.editor.cursor_row = 0;
    app.editor.cursor_col = 8;
    app.handle_key(key(KeyCode::Up, KeyModifiers::NONE))
        .unwrap();
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (0, 0));

    // Shift+Up selects back to the start of the file.
    app.editor.cursor_row = 1;
    app.editor.cursor_col = 4;
    for _ in 0..3 {
        app.handle_key(key(KeyCode::Up, KeyModifiers::SHIFT))
            .unwrap();
    }
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (0, 0));
    assert_eq!(app.editor.selection_text(), "echo one\necho");

    // Shift+Down selects through the end of the last line.
    let (_tmp, mut app) = app_with_run_script();
    for _ in 0..6 {
        app.handle_key(key(KeyCode::Down, KeyModifiers::SHIFT))
            .unwrap();
    }
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (last, 4));
    assert_eq!(
        app.editor.selection_text(),
        "echo one\necho two\nfor i in 1 2; do\n  echo loop $i\ndone"
    );
}

/// #843, #909, #994: macOS retains readline-style `Ctrl+A`/`Ctrl+E`,
/// `Cmd+A` selects all, and `Ctrl+Home`/`Ctrl+End` jump or select to document ends.
#[test]
fn editor_emacs_line_and_document_navigation_chords() {
    let mut app = editor_app_with_lines(&["hello world", "next"]);
    app.editor.cursor_col = 5;
    app.handle_key(key(KeyCode::Char('a'), KeyModifiers::CONTROL))
        .unwrap();
    if cfg!(target_os = "macos") {
        assert_eq!(app.editor.cursor_col, 0);
        assert!(app.editor.selection.is_none());
        app.handle_key(ctrl('e')).unwrap();
        assert_eq!(app.editor.cursor_col, 11);
    } else {
        assert_eq!(app.editor.selection_text(), "hello world\nnext");
    }

    app.handle_key(key(KeyCode::Char('a'), KeyModifiers::SUPER))
        .unwrap();
    assert_eq!(app.editor.selection_text(), "hello world\nnext");

    let mut app = editor_app_with_lines(&["alpha beta", "second line", "third"]);
    app.editor.cursor_row = 2;
    app.editor.cursor_col = 3;
    app.handle_key(key(KeyCode::Home, KeyModifiers::CONTROL))
        .unwrap();
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (0, 0));
    app.handle_key(key(
        KeyCode::End,
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ))
    .unwrap();
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (2, 5));
    assert_eq!(
        app.editor.selection_text(),
        "alpha beta\nsecond line\nthird"
    );
    app.handle_key(key(KeyCode::Home, KeyModifiers::CONTROL))
        .unwrap();
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (0, 0));
    assert!(app.editor.selection.is_none());
}

/// #994: a symbol search must never transpose text, redo must never
/// start a yank and Replace accepts only an actual Ctrl+H event.
#[test]
fn editor_platform_shortcuts_route_without_mutating_the_buffer() {
    let mut app = editor_app_with_lines(&["float"]);
    app.editor.cursor_col = 3;
    app.handle_key(ctrl('t')).unwrap();
    if cfg!(target_os = "macos") {
        assert_eq!(app.editor.lines, ["flaot"]);
        assert!(app.workspace_symbols.is_none());
        assert!(!is_editor_replace_key(ctrl('h')));
        assert!(is_vim_chord_y(ctrl('y')));
        return;
    }
    assert!(app.workspace_symbols.is_some());
    type_keys(&mut app, "total");
    assert_eq!(app.editor.lines, ["float"]);
    assert!(!app.editor.dirty);
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Char('t'), KeyModifiers::ALT))
        .unwrap();
    assert_eq!(app.editor.lines, ["flaot"]);
    app.handle_key(ctrl('z')).unwrap();
    assert_eq!(app.editor.lines, ["float"]);
    app.handle_key(ctrl('y')).unwrap();
    assert_eq!(app.editor.lines, ["flaot"]);
    assert_eq!(app.status, "Redo");
    assert!(is_vim_chord_y(key(KeyCode::Char('y'), KeyModifiers::SUPER)));
    app.handle_key(ctrl('e')).unwrap();
    assert!(app.file_finder.is_some());
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    app.kitty_keyboard_supported = true;
    app.handle_key(ctrl('h')).unwrap();
    assert!(app.editor_find.as_ref().unwrap().replace_visible);
    assert_eq!(
        editor_erase_key_for_verase(ctrl('h'), false, Some(0x08)).code,
        KeyCode::Backspace
    );
    assert_eq!(
        editor_erase_key_for_verase(ctrl('h'), true, Some(0x08)),
        ctrl('h')
    );
    assert_eq!(
        editor_erase_key_for_verase(ctrl('h'), false, Some(0x7f)),
        ctrl('h')
    );
    assert_eq!(
        editor_erase_key_for_verase(
            key(KeyCode::Backspace, KeyModifiers::NONE),
            false,
            Some(0x08)
        )
        .code,
        KeyCode::Backspace
    );
    assert!(!is_editor_replace_key(key(
        KeyCode::Backspace,
        KeyModifiers::NONE
    )));
    assert!(!is_editor_replace_key(key(
        KeyCode::Char('h'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT
    )));
}

/// #994: the palette commands operate on the editor's current selection,
/// using the same clipboard as their menu and keyboard counterparts.
#[test]
fn editor_clipboard_palette_commands_act_on_the_current_selection() {
    use crate::command_registry::Command;
    let mut app = editor_app_with_lines(&["draft"]);
    app.run_command(Command::SelectAll);
    app.run_command(Command::EditorCopy);
    assert_eq!(app.status, "Copied 5 chars to clipboard");
    assert_eq!(app.editor.lines, ["draft"]);
    app.run_command(Command::EditorCut);
    assert_eq!(app.status, "Cut 5 chars to clipboard");
    assert_eq!(app.editor.lines, [""]);
    app.clipboard_reader = || Some(String::from("final"));
    app.run_command(Command::EditorPaste);
    assert_eq!(app.editor.lines, ["final"]);

    // Palette Cut and Paste must refuse edits while a history view is open.
    app.scrub.view = Some(crate::widgets::editor::Editor::new());
    app.editor.select_all();
    app.run_command(Command::EditorCut);
    assert_eq!(app.editor.lines, ["final"]);
    assert!(app.status.contains("working tree"), "{}", app.status);
    app.run_command(Command::EditorPaste);
    assert_eq!(app.editor.lines, ["final"]);
    assert!(app.status.contains("working tree"), "{}", app.status);
    app.scrub.view = None;
}

/// #909: `Alt`/`Ctrl` arrows step and select by word, and `Ctrl`/`Alt`
/// Backspace/Delete remove whole words while plain keys remove single chars.
#[test]
fn editor_word_navigation_and_deletion_chords() {
    let mut app = editor_app_with_lines(&["hello world rest"]);
    app.handle_key(key(KeyCode::Right, KeyModifiers::ALT))
        .unwrap();
    assert_eq!(app.editor.cursor_col, 5);
    app.handle_key(key(KeyCode::Right, KeyModifiers::ALT))
        .unwrap();
    assert_eq!(app.editor.cursor_col, 11);
    app.editor.cursor_col = 16;
    app.handle_key(key(KeyCode::Left, KeyModifiers::ALT))
        .unwrap();
    assert_eq!(app.editor.cursor_col, 12);
    app.handle_key(key(KeyCode::Left, KeyModifiers::ALT))
        .unwrap();
    assert_eq!(app.editor.cursor_col, 6);

    let mut app = editor_app_with_lines(&["alpha beta gamma delta"]);
    for _ in 0..2 {
        app.handle_key(key(KeyCode::Right, KeyModifiers::CONTROL))
            .unwrap();
    }
    assert_eq!(app.editor.cursor_col, 10);
    app.handle_key(key(
        KeyCode::Left,
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ))
    .unwrap();
    assert_eq!(app.editor.selection_text(), "beta");
    app.handle_key(key(KeyCode::Left, KeyModifiers::CONTROL))
        .unwrap();
    assert_eq!((app.editor.cursor_col, app.editor.selection), (0, None));

    app.editor.cursor_col = 22;
    app.handle_key(key(KeyCode::Backspace, KeyModifiers::CONTROL))
        .unwrap();
    assert_eq!(app.editor.lines, ["alpha beta gamma "]);
    app.handle_key(key(KeyCode::Backspace, KeyModifiers::ALT))
        .unwrap();
    assert_eq!(app.editor.lines, ["alpha beta "]);
    app.editor.cursor_col = 0;
    app.handle_key(key(KeyCode::Delete, KeyModifiers::CONTROL))
        .unwrap();
    assert_eq!(app.editor.lines, [" beta "]);
    app.handle_key(key(KeyCode::Backspace, KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Delete, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.lines, ["beta "], "plain keys still take one");
}

fn caret_on_screen(app: &App) -> bool {
    let bar = usize::from(app.editor.last_scrollbar.width > 0);
    let width = (app.editor.last_inner.width as usize)
        .saturating_sub(app.editor.last_gutter_width as usize + 2 + bar);
    app.editor.cursor_col >= app.editor.scroll_col
        && app.editor.cursor_col < app.editor.scroll_col + width
}

/// #1215: horizontal scrolling follows `End`, `Shift+End`, typing past the
/// right edge, and resets on `Enter` while leaving short lines unscrolled.
#[test]
fn horizontal_scroll_follows_caret_on_wide_lines() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _term) = wide_line_app(tmp.path());

    // Short line stays unscrolled.
    app.editor.cursor_row = 1;
    app.handle_key(key(KeyCode::End, KeyModifiers::NONE))
        .unwrap();
    assert_eq!((app.editor.cursor_col, app.editor.scroll_col), (5, 0));

    // Wide line End scrolls caret into view, and Enter returns to col 0.
    app.editor.cursor_row = 0;
    app.editor.cursor_col = 0;
    app.handle_key(key(KeyCode::End, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.cursor_col, 609);
    assert!(app.editor.scroll_col > 0);
    assert!(
        caret_on_screen(&app),
        "scroll_col {}",
        app.editor.scroll_col
    );
    app.editor.scroll_col = 560;
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (1, 0));
    assert_eq!(app.editor.scroll_col, 0);

    // Shift+End extends selection and keeps caret visible.
    let (mut app, _term) = wide_line_app(tmp.path());
    app.handle_key(key(KeyCode::End, KeyModifiers::SHIFT))
        .unwrap();
    assert!(app.editor.selection.is_some());
    assert!(
        caret_on_screen(&app),
        "scroll_col {}",
        app.editor.scroll_col
    );

    // Typing past the right edge keeps the caret in view.
    let (mut app, _term) = wide_line_app(tmp.path());
    app.editor.cursor_col = 60;
    for _ in 0..40 {
        app.handle_key(key(KeyCode::Char('x'), KeyModifiers::NONE))
            .unwrap();
    }
    assert_eq!(app.editor.cursor_col, 100);
    assert!(
        caret_on_screen(&app),
        "scroll_col {}",
        app.editor.scroll_col
    );
}

/// #1571: `Ctrl/Cmd+Enter`, `Cmd+O`, and `Cmd+Shift+Enter` open indented lines
/// below or above without splitting the current line.
#[test]
fn cmd_and_ctrl_enter_open_lines_below_and_above_with_indent() {
    let chords: &[KeyModifiers] = if cfg!(target_os = "macos") {
        &[KeyModifiers::SUPER]
    } else {
        &[KeyModifiers::CONTROL, KeyModifiers::SUPER]
    };
    for &mods in chords {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = app_with_open_file(tmp.path(), "i.py", "total = price * qty\nprint(total)\n");
        app.editor.cursor_row = 0;
        app.editor.cursor_col = 8;
        app.handle_key(key(KeyCode::Enter, mods)).unwrap();
        assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (1, 0));
        app.handle_key(key(KeyCode::Char('X'), KeyModifiers::SHIFT))
            .unwrap();
        assert_eq!(
            app.editor.lines,
            ["total = price * qty", "X", "print(total)"],
            "{mods:?}+Enter"
        );
        assert_eq!(app.status, "Opened line below");
    }

    // Preserves current line's indentation.
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "i.py", "def f():\n    x = 1\n");
    app.editor.cursor_row = 1;
    app.editor.cursor_col = 5;
    app.handle_key(key(KeyCode::Enter, KeyModifiers::SUPER))
        .unwrap();
    assert_eq!(app.editor.lines, ["def f():", "    x = 1", "    "]);
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (2, 4));

    // Cmd+O opens below with indent; Cmd+Shift+Enter opens above with indent.
    let mut app = editor_app_with_lines(&["    foo", "bar"]);
    app.editor.cursor_row = 0;
    app.editor.cursor_col = 4;
    app.handle_key(key(KeyCode::Char('o'), KeyModifiers::SUPER))
        .unwrap();
    assert_eq!(app.editor.lines, ["    foo", "    ", "bar"]);
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (1, 4));

    let mut app = editor_app_with_lines(&["foo", "    bar"]);
    app.editor.cursor_row = 1;
    app.editor.cursor_col = 6;
    app.handle_key(key(
        KeyCode::Enter,
        KeyModifiers::SUPER | KeyModifiers::SHIFT,
    ))
    .unwrap();
    assert_eq!(app.editor.lines, ["foo", "    ", "    bar"]);
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (1, 4));
}

/// #843, #1571: `Ctrl+Enter` outside Markdown never runs a fence, other Enter
/// chords inside a fence never run it, and `Cmd+Enter` in Markdown prose opens
/// a line below.
#[test]
fn ctrl_and_cmd_enter_in_markdown_prose_and_fences() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "notes.txt", "abcdef");
    app.editor.cursor_col = 3;
    app.handle_key(key(KeyCode::Enter, KeyModifiers::CONTROL))
        .unwrap();
    assert!(app.pending_run_block.is_none());
    let want: &[&str] = if cfg!(target_os = "macos") {
        &["abc", "def"]
    } else {
        &["abcdef", ""]
    };
    assert_eq!(app.editor.lines, want, "outside Markdown: no run");

    for mods in [
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        KeyModifiers::CONTROL | KeyModifiers::ALT,
        KeyModifiers::NONE,
    ] {
        let mut app = markdown_fence_app(tmp.path());
        let rows = app.editor.lines.len();
        app.handle_key(key(KeyCode::Enter, mods)).unwrap();
        assert!(
            app.pending_run_block.is_none(),
            "{mods:?}+Enter ran the fence"
        );
        if mods != KeyModifiers::CONTROL | KeyModifiers::ALT {
            assert_eq!(
                app.editor.lines.len(),
                rows + 1,
                "{mods:?}+Enter adds a line"
            );
        }
    }

    let mut app = markdown_fence_app(tmp.path());
    app.editor.cursor_row = 0;
    app.editor.cursor_col = 2;
    app.handle_key(key(KeyCode::Enter, KeyModifiers::SUPER))
        .unwrap();
    assert!(app.pending_run_block.is_none());
    assert_eq!(app.status, "Opened line below");
    assert_eq!(app.editor.lines[..3], ["# Run", "", ""]);
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (1, 0));
}

/// #211: `Shift+Tab` (`BackTab`) dedents the current line one detected indent
/// level, and `Tab` indents a multi-line selection.
#[test]
fn editor_tab_and_shift_tab_indent_and_dedent() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(
        tmp.path(),
        "snippet.py",
        "def f():\n    if x:\n        pass\n",
    );
    app.editor.cursor_row = 2;
    app.editor.cursor_col = 8;
    app.handle_editor_key(key(KeyCode::BackTab, KeyModifiers::SHIFT));
    assert_eq!(app.editor.lines[2], "    pass");
    assert_eq!(app.editor.cursor_col, 4);

    let mut app = app_with_open_file(tmp.path(), "block.py", "a = 1\nb = 2\n");
    select(&mut app, (0, 0), (1, 5));
    app.handle_editor_key(key(KeyCode::Tab, KeyModifiers::NONE));
    assert_eq!(app.editor.lines[0], "    a = 1");
    assert_eq!(app.editor.lines[1], "    b = 2");
}

/// #956: whitespace-only auto-indentation left by `Enter` is cleared when
/// moving off the line or switching to another tab.
#[test]
fn auto_indent_from_enter_clears_on_move_or_tab_switch() {
    let mut app = editor_app_with_lines(&["def f():", "    x = 10", "x = 2"]);
    app.editor.cursor_row = 1;
    app.editor.cursor_col = 10;
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.lines[2], "    ");
    app.handle_key(key(KeyCode::Down, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.lines, ["def f():", "    x = 10", "", "x = 2"]);

    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.py");
    let b = tmp.path().join("b.py");
    std::fs::write(&a, "def f():\n    x = 10\n").unwrap();
    std::fs::write(&b, "x = 1\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&a).unwrap();
    app.focus_pane(Pane::Editor);
    app.editor.cursor_row = 1;
    app.editor.cursor_col = 10;
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.lines[2], "    ", "the caret's line keeps it");
    let a_tab = app.editor.active_index();
    app.editor.open_in_new_tab(&b).unwrap();
    app.trim_auto_indents();
    assert_eq!(
        app.editor.editors[a_tab].lines[2], "",
        "a.py's line was left"
    );
}

/// A Russian layout sends the Cyrillic letter even with Ctrl, Alt or Cmd
/// held: those chords mean the US key under it, while a bare letter stays
/// text.
#[test]
fn a_russian_layout_reaches_the_shortcuts_of_the_us_keys() {
    use super::super::key_input::latin_for_layout;
    let code = |c, m| latin_for_layout(key(KeyCode::Char(c), m), false);
    assert_eq!(
        code('л', KeyModifiers::CONTROL),
        key(KeyCode::Char('k'), KeyModifiers::CONTROL)
    );
    assert_eq!(
        code('Л', KeyModifiers::CONTROL | KeyModifiers::SHIFT),
        key(
            KeyCode::Char('K'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT
        )
    );
    assert_eq!(
        code('х', KeyModifiers::ALT),
        key(KeyCode::Char('['), KeyModifiers::ALT)
    );
    assert_eq!(
        code('ё', KeyModifiers::SUPER),
        key(KeyCode::Char('`'), KeyModifiers::SUPER)
    );
    // Text stays text; so do keys that are not on the Russian layout.
    assert_eq!(
        code('л', KeyModifiers::NONE),
        key(KeyCode::Char('л'), KeyModifiers::NONE)
    );
    assert_eq!(
        code('é', KeyModifiers::CONTROL),
        key(KeyCode::Char('é'), KeyModifiers::CONTROL)
    );
    // The second key of a `Cmd+K` chord is a command key with no modifier.
    assert_eq!(
        latin_for_layout(key(KeyCode::Char('т'), KeyModifiers::NONE), true),
        key(KeyCode::Char('n'), KeyModifiers::NONE)
    );
}

/// `Ctrl+л` (`Cmd+л` on macOS) leads and `т` answers it as `n` does (a sticky note on the
/// line); typing Russian without a modifier still types it.
#[test]
fn a_russian_layout_runs_the_cmd_k_chords() {
    // Cmd leads on macOS; elsewhere Ctrl does.
    let lead = if cfg!(target_os = "macos") {
        KeyModifiers::SUPER
    } else {
        KeyModifiers::CONTROL
    };
    let mut app = editor_app_with_lines(&["one"]);
    app.handle_key(key(KeyCode::Char('л'), lead)).unwrap();
    assert!(app.cmd_k_leader.is_some(), "Cmd/Ctrl+л arms the leader");
    app.handle_key(key(KeyCode::Char('т'), KeyModifiers::NONE))
        .unwrap();
    assert!(app.cmd_k_leader.is_none());
    assert!(
        !app.status.contains("is not a command"),
        "the chord ran: {}",
        app.status
    );

    let mut app = editor_app_with_lines(&["one"]);
    app.handle_key(key(KeyCode::Char('ж'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.lines[0], "жone");
}

/// #843: `Ctrl/Cmd+Shift+K` delete the line without arming `Cmd+K`, `Ctrl+Alt+K`
/// never leads, `Ctrl+K` / `KillToEndOfLine` kill to EOL (no-op at EOL), and
/// `Ctrl+U` kills to start of line.
#[test]
fn editor_line_kill_and_delete_chords() {
    use crate::widgets::command_palette::Command;

    let mut app = editor_app_with_lines(&["one", "two", "three"]);
    app.handle_key(key(
        KeyCode::Char('K'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ))
    .unwrap();
    assert!(app.cmd_k_leader.is_none());
    assert_eq!(app.editor.lines, ["two", "three"]);
    app.handle_key(key(
        KeyCode::Char('k'),
        KeyModifiers::CONTROL | KeyModifiers::ALT,
    ))
    .unwrap();
    assert!(app.cmd_k_leader.is_none());
    app.editor.cursor_row = 1;
    app.handle_key(key(
        KeyCode::Char('k'),
        KeyModifiers::SUPER | KeyModifiers::SHIFT,
    ))
    .unwrap();
    assert_eq!(app.editor.lines, ["two"]);

    // Ctrl+K kills to EOL where it is not the Cmd+K leader.
    let mut app = editor_app_with_lines(&["hello world", "next"]);
    app.vim.enabled = cfg!(not(target_os = "macos"));
    app.editor.cursor_col = 5;
    app.handle_key(key(KeyCode::Char('k'), KeyModifiers::CONTROL))
        .unwrap();
    assert_eq!(app.editor.lines, ["hello", "next"]);

    // KillToEndOfLine at EOL changes nothing and leaves status empty.
    app.vim.enabled = false;
    app.status.clear();
    app.run_command(Command::KillToEndOfLine);
    assert_eq!(app.editor.lines, ["hello", "next"]);
    assert!(app.status.is_empty(), "{}", app.status);

    // Ctrl+U kills to start of line.
    let mut app = editor_app_with_lines(&["hello world"]);
    app.editor.cursor_col = 6;
    app.handle_key(key(KeyCode::Char('u'), KeyModifiers::CONTROL))
        .unwrap();
    assert_eq!(app.editor.lines, ["world"]);
    assert_eq!(app.editor.cursor_col, 0);
}

/// `Shift+Alt+Down/Up` duplicate lines while tracking the cursor, and
/// `MoveLineDown` reorders the buffer.
#[test]
fn editor_duplicate_and_move_line_operations() {
    let mut app = editor_app_with_lines(&["alpha", "beta"]);
    app.editor.cursor_col = 3;
    app.handle_key(key(KeyCode::Down, KeyModifiers::ALT | KeyModifiers::SHIFT))
        .unwrap();
    assert_eq!(app.editor.lines, ["alpha", "alpha", "beta"]);
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (1, 3));

    let mut app = editor_app_with_lines(&["alpha", "beta"]);
    app.editor.cursor_row = 1;
    app.editor.cursor_col = 2;
    app.handle_key(key(KeyCode::Up, KeyModifiers::ALT | KeyModifiers::SHIFT))
        .unwrap();
    assert_eq!(app.editor.lines, ["alpha", "beta", "beta"]);
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (1, 2));

    let mut app = editor_app_with_lines(&["a", "b", "c"]);
    app.run_command(crate::widgets::command_palette::Command::MoveLineDown);
    assert_eq!(app.editor.lines, ["b", "a", "c"]);
}

/// #902: `Cmd/Ctrl+G` jump chords (`gg`, count+`g`, count+`Enter`, leading
/// counts, `Cmd+Shift+G` without hijacking Source Control) and `Cmd+Y` yanks.
#[test]
fn editor_cmd_g_and_y_chords_with_counts() {
    // Cmd+g Cmd+g and Cmd+g g both jump to top.
    for second_mods in [KeyModifiers::SUPER, KeyModifiers::NONE] {
        let mut app = editor_app_with_lines(&["a", "b", "c", "d"]);
        app.editor.cursor_row = 3;
        app.handle_key(key(KeyCode::Char('g'), KeyModifiers::SUPER))
            .unwrap();
        app.handle_key(key(KeyCode::Char('g'), second_mods))
            .unwrap();
        assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (0, 0));
    }

    // Cmd+Shift+G jumps to bottom without switching sidebar to Source Control.
    let mut app = editor_app_with_lines(&["a", "b", "c", "d"]);
    app.handle_key(key(
        KeyCode::Char('G'),
        KeyModifiers::SUPER | KeyModifiers::SHIFT,
    ))
    .unwrap();
    assert_eq!(app.editor.cursor_row, 3);
    assert_ne!(app.sidebar_view, SidebarView::SourceControl);

    // Single-digit, multi-digit, and Ctrl+G <digits> Enter (#902).
    let lines: Vec<String> = (1..=30).map(|n| format!("line {n}")).collect();
    let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
    let mut app = editor_app_with_lines(&refs);
    app.handle_key(key(KeyCode::Char('g'), KeyModifiers::SUPER))
        .unwrap();
    type_keys(&mut app, "3g");
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (2, 0));
    app.handle_key(key(KeyCode::Char('g'), KeyModifiers::SUPER))
        .unwrap();
    type_keys(&mut app, "12g");
    assert_eq!(app.editor.cursor_row, 11);
    app.handle_key(key(KeyCode::Char('g'), KeyModifiers::CONTROL))
        .unwrap();
    type_keys(&mut app, "25");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.lines, lines, "Enter must not reach the buffer");
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (24, 0));
    assert_eq!(app.status, "Line 25");

    // Leading counts: Cmd+3 Cmd+g Cmd+g and Cmd+4 Cmd+Shift+G.
    let mut app = editor_app_with_lines(&["a", "b", "c", "d", "e"]);
    app.handle_key(key(KeyCode::Char('3'), KeyModifiers::SUPER))
        .unwrap();
    app.handle_key(key(KeyCode::Char('g'), KeyModifiers::SUPER))
        .unwrap();
    app.handle_key(key(KeyCode::Char('g'), KeyModifiers::SUPER))
        .unwrap();
    assert_eq!(app.editor.cursor_row, 2);
    app.handle_key(key(KeyCode::Char('4'), KeyModifiers::SUPER))
        .unwrap();
    app.handle_key(key(
        KeyCode::Char('G'),
        KeyModifiers::SUPER | KeyModifiers::SHIFT,
    ))
    .unwrap();
    assert_eq!(app.editor.cursor_row, 3);

    // Cmd+y Cmd+y and counted Cmd+2 Cmd+y Cmd+y yank without mutating buffer.
    let mut app = editor_app_with_lines(&["a", "b", "c", "d"]);
    app.editor.cursor_row = 1;
    app.handle_key(key(KeyCode::Char('y'), KeyModifiers::SUPER))
        .unwrap();
    app.handle_key(key(KeyCode::Char('y'), KeyModifiers::SUPER))
        .unwrap();
    assert_eq!(app.editor.lines, ["a", "b", "c", "d"]);
    assert!(app.status.starts_with("Yanked"));
    app.editor.cursor_row = 0;
    app.handle_key(key(KeyCode::Char('2'), KeyModifiers::SUPER))
        .unwrap();
    app.handle_key(key(KeyCode::Char('y'), KeyModifiers::SUPER))
        .unwrap();
    app.handle_key(key(KeyCode::Char('y'), KeyModifiers::SUPER))
        .unwrap();
    assert_eq!(app.editor.lines, ["a", "b", "c", "d"]);
    assert!(app.status.contains("Yanked 2"));
}

/// #902: a key that cancels a chord after its count was typed goes with the
/// swallowed digits instead of editing the buffer on its own. Without a count
/// the key keeps its meaning, except Esc, which only cancels.
#[test]
fn editor_key_cancelling_a_counted_chord_does_not_edit_the_buffer() {
    let g = key(KeyCode::Char('g'), KeyModifiers::SUPER);
    let y = key(KeyCode::Char('y'), KeyModifiers::SUPER);
    let plain = |c| key(KeyCode::Char(c), KeyModifiers::NONE);
    let leaders = [
        vec![g, plain('1'), plain('2')],
        vec![y, plain('2')],
        vec![key(KeyCode::Char('3'), KeyModifiers::SUPER)],
    ];
    let cancels = [
        key(KeyCode::Tab, KeyModifiers::NONE),
        key(KeyCode::Backspace, KeyModifiers::NONE),
        key(KeyCode::Enter, KeyModifiers::NONE),
        plain('x'),
        key(KeyCode::Esc, KeyModifiers::NONE),
    ];
    for leader in &leaders {
        for &cancel in &cancels {
            if leader[0] == g && cancel.code == KeyCode::Enter {
                continue; // completes Go to Line, tested above
            }
            let mut app = editor_app_with_lines(&["alpha", "beta", "gamma"]);
            app.editor.cursor_row = 1;
            app.editor.cursor_col = 2;
            for &k in leader.iter().chain([&cancel]) {
                app.handle_key(k).unwrap();
            }
            let case = format!("{leader:?} then {cancel:?}");
            assert_eq!(app.editor.lines, ["alpha", "beta", "gamma"], "{case}");
            assert_eq!(
                (app.editor.cursor_row, app.editor.cursor_col),
                (1, 2),
                "{case}"
            );
            assert_eq!(app.status, "Chord cancelled", "{case}");
        }
    }

    let mut app = editor_app_with_lines(&["alpha"]);
    app.handle_key(g).unwrap();
    app.handle_key(plain('x')).unwrap();
    assert_eq!(app.editor.lines, ["xalpha"], "no count: the key types");
    app.editor.start_selection_at_cursor();
    app.editor.move_right();
    app.editor.extend_selection_to_cursor();
    app.handle_key(g).unwrap();
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(
        app.editor.selection.is_some(),
        "Esc cancels the chord and nothing else"
    );
    assert_eq!(app.status, "Chord cancelled");
}

/// #1558: `Cmd+D` selects the word under the caret without deleting, adds
/// whole-word matches on repeat, switches to plain-text matching from a
/// hand-made selection (including after `Esc` + reselection), and `Cmd+Shift+L`
/// selects every whole-word occurrence.
#[test]
fn cmd_d_and_cmd_shift_l_select_occurrences_and_respect_word_mode() {
    let tmp = tempfile::tempdir().unwrap();
    let cmd_d = key(KeyCode::Char('d'), KeyModifiers::SUPER);

    // Caret-started Cmd+D selects word only first, then adds whole-word matches (skipping `food`).
    let mut app = occurrences_app(tmp.path());
    app.editor.cursor_col = 1;
    app.handle_key(cmd_d).unwrap();
    assert_eq!(
        app.editor.lines,
        ["foo = 1", "bar = foo", "foo += 2", "food = 3"]
    );
    assert_eq!(app.editor.selection.unwrap().normalised(), ((0, 0), (0, 3)));
    assert!(
        !app.editor.has_multi_cursor(),
        "first Cmd+D selects word only"
    );
    app.handle_key(cmd_d).unwrap();
    assert!(
        app.editor.has_multi_cursor(),
        "second Cmd+D adds next match"
    );
    for _ in 0..2 {
        app.handle_key(cmd_d).unwrap();
    }
    assert_eq!(app.editor.carets.len() + 1, 3, "`food` is no whole `foo`");

    // Dropping the word selection with Esc and reselecting by hand matches as text.
    let mut app = occurrences_app(tmp.path());
    app.editor.cursor_col = 1;
    app.handle_key(cmd_d).unwrap();
    assert_eq!(app.editor.selection.unwrap().normalised(), ((0, 0), (0, 3)));
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(app.editor.selection.is_none());
    app.editor.cursor_col = 0;
    for _ in 0..3 {
        app.handle_key(key(KeyCode::Right, KeyModifiers::SHIFT))
            .unwrap();
    }
    assert_eq!(app.editor.selection.unwrap().normalised(), ((0, 0), (0, 3)));
    for _ in 0..4 {
        app.handle_key(cmd_d).unwrap();
    }
    assert_eq!(app.editor.carets.len() + 1, 4, "`food` holds a text `foo`");

    // Hand-made partial selection matches as plain text and edits all matches.
    let mut app = occurrences_app(tmp.path());
    select(&mut app, (0, 1), (0, 3));
    for _ in 0..2 {
        app.handle_key(cmd_d).unwrap();
    }
    type_char(&mut app, 'Q');
    assert_eq!(
        app.editor.lines,
        ["fQ = 1", "bar = fQ", "fQ += 2", "food = 3"]
    );

    // Cmd+Shift+L selects every whole-word occurrence and replaces them all.
    let mut app = occurrences_app(tmp.path());
    app.editor.cursor_col = 1;
    cmd_shift_l(&mut app);
    assert_eq!(app.editor.carets.len() + 1, 3);
    type_char(&mut app, 'X');
    assert_eq!(app.editor.lines, ["X = 1", "bar = X", "X += 2", "food = 3"]);
}

/// #1558: `Shift+Alt+I` and the palette add carets to each selected line end
/// (omitting a trailing col-0 line), and Delete Line deletes every caret's line.
#[test]
fn multi_cursor_line_ends_and_delete_every_carets_line() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = occurrences_app(tmp.path());
    select(&mut app, (0, 0), (2, 8));
    app.handle_key(key(
        KeyCode::Char('I'),
        KeyModifiers::SHIFT | KeyModifiers::ALT,
    ))
    .unwrap();
    assert!(app.editor.selection.is_none_or(|s| s.anchor == s.head));
    type_char(&mut app, 'Z');
    assert_eq!(
        app.editor.lines,
        ["foo = 1Z", "bar = fooZ", "foo += 2Z", "food = 3"]
    );

    let mut app = occurrences_app(tmp.path());
    select(&mut app, (0, 0), (2, 0));
    assert!(run_palette_row_titled(&mut app, "Add Cursors to Line Ends"));
    type_char(&mut app, ';');
    assert_eq!(
        app.editor.lines,
        ["foo = 1;", "bar = foo;", "foo += 2", "food = 3"]
    );

    // Delete Line composes with Cmd+D multi-cursor and leaves no stale carets.
    let mut app = app_with_open_file(tmp.path(), "a.txt", "foo\nbar\nfoo\nbaz\n");
    (app.editor.cursor_row, app.editor.cursor_col) = (0, 0);
    app.start_select_next_occurrence();
    app.start_select_next_occurrence();
    assert_eq!(app.editor.carets.len(), 1);
    assert_eq!(app.editor.cursor_row, 2);
    app.delete_current_line();
    assert_eq!(app.editor.lines, ["bar", "baz"]);
    assert!(app.editor.carets.is_empty());
}

/// #254: `Shift+Alt+Right/Left` expand and shrink the selection (not word-step),
/// and still collapse to a single-caret expand even with multi-cursor persist on.
#[test]
fn editor_shift_alt_arrows_expand_and_shrink_selection() {
    let mut app = editor_app_with_lines(&["hello world"]);
    app.handle_key(key(KeyCode::Right, KeyModifiers::ALT | KeyModifiers::SHIFT))
        .unwrap();
    assert_eq!(app.editor.selection_text(), "hello world");
    app.handle_key(key(KeyCode::Left, KeyModifiers::ALT | KeyModifiers::SHIFT))
        .unwrap();
    assert!(app.editor.selection.is_none());

    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "m.py", "foo bar\nbaz qux");
    app.apply_merged_settings(&crate::prefs::Prefs {
        multi_cursor_persist: crate::prefs::DefaultOn(true),
        ..Default::default()
    });
    (app.editor.cursor_row, app.editor.cursor_col) = (0, 0);
    app.editor.carets = vec![crate::widgets::editor::EditorSelection::new(1, 0)];
    app.handle_key(key(KeyCode::Right, KeyModifiers::ALT | KeyModifiers::SHIFT))
        .unwrap();
    assert!(
        !app.editor.has_multi_cursor(),
        "smart-select stays a single-caret gesture"
    );
}

/// #1570: `Ctrl+L` and `Expand Line Selection` select successive lines through
/// the end of the last line, and merge overlapping multi-caret line selections.
#[test]
fn ctrl_l_expands_line_selection_and_merges_overlapping_carets() {
    use crate::widgets::command_palette::Command;
    assert_eq!(
        Command::from_id("expand_line_selection"),
        Some(Command::ExpandLineSelection)
    );
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "h.py", "a = 1\nb = 2\nc = 3");
    app.handle_key(ctrl('l')).unwrap();
    assert_eq!(app.editor.selection.unwrap().normalised(), ((0, 0), (1, 0)));
    app.handle_key(ctrl('l')).unwrap();
    assert_eq!(app.editor.selection.unwrap().normalised(), ((0, 0), (2, 0)));
    app.handle_key(ctrl('l')).unwrap();
    assert_eq!(app.editor.selection.unwrap().normalised(), ((0, 0), (2, 5)));
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    (app.editor.cursor_row, app.editor.cursor_col) = (1, 2);
    assert!(run_palette_row_titled(&mut app, "Expand Line Selection"));
    type_char(&mut app, 'Z');
    assert_eq!(app.editor.lines, ["a = 1", "Zc = 3"]);

    // Two carets: touching selections stay two, overlapping ones merge into one.
    let mut app = app_with_open_file(tmp.path(), "h2.py", "a\nb\nc\nd");
    app.run_command(Command::AddCursorBelow);
    app.handle_key(ctrl('l')).unwrap();
    assert_eq!(app.editor.carets.len(), 1, "touching selections stay two");
    app.handle_key(ctrl('l')).unwrap();
    assert!(!app.editor.has_multi_cursor(), "overlap merges into one");
    assert_eq!(app.editor.selection.unwrap().normalised(), ((0, 0), (3, 0)));
    type_char(&mut app, 'Z');
    assert_eq!(app.editor.lines, ["Zd"]);
}

const COLUMN_PY: &str = "alpha = 1\nbeta  = 2\ngamma = 3\n";

fn column_chord(code: KeyCode, cmd: KeyModifiers) -> KeyEvent {
    key(code, cmd | KeyModifiers::SHIFT | KeyModifiers::ALT)
}

/// #1560: column-selection chords build boxes in `VsCode` and `ShiftAlt` modes,
/// clamp at row 0, and leave `Ctrl+Alt+Down` / `Shift+Alt+Down` intact in default mode.
#[test]
fn column_select_chords_modes_and_boundaries() {
    use crate::prefs::ColumnSelectMode;
    let tmp = tempfile::tempdir().unwrap();

    // Default VsCode mode: Ctrl+Shift+Alt and Cmd+Shift+Alt build a box.
    let mut app = app_with_open_file(tmp.path(), "s.py", COLUMN_PY);
    assert_eq!(app.column_select_mode, ColumnSelectMode::VsCode);
    (app.editor.cursor_row, app.editor.cursor_col) = (0, 0);
    for code in [KeyCode::Down, KeyCode::Down, KeyCode::Right, KeyCode::Right] {
        app.handle_key(column_chord(code, KeyModifiers::CONTROL))
            .unwrap();
    }
    assert_eq!(app.editor.carets.len(), 2, "one selection per row");
    type_keys(&mut app, "Y");
    assert_eq!(&app.editor.lines[..3], ["Ypha = 1", "Yta  = 2", "Ymma = 3"]);

    let mut app = app_with_open_file(tmp.path(), "s.py", COLUMN_PY);
    (app.editor.cursor_row, app.editor.cursor_col) = (0, 1);
    for code in [KeyCode::Down, KeyCode::Right, KeyCode::Right] {
        app.handle_key(column_chord(code, KeyModifiers::SUPER))
            .unwrap();
    }
    assert_eq!(app.editor.selection.unwrap().normalised(), ((1, 1), (1, 3)));
    assert_eq!(app.editor.carets.len(), 1);
    assert_eq!(app.editor.carets[0].normalised(), ((0, 1), (0, 3)));

    // Up from row 0 keeps one row; Ctrl+Alt+Down without Shift adds a caret only;
    // Shift+Alt+Down in default mode still copies the line.
    let mut app = app_with_open_file(tmp.path(), "s.py", COLUMN_PY);
    (app.editor.cursor_row, app.editor.cursor_col) = (0, 0);
    app.handle_key(column_chord(KeyCode::Right, KeyModifiers::CONTROL))
        .unwrap();
    app.handle_key(column_chord(KeyCode::Up, KeyModifiers::CONTROL))
        .unwrap();
    assert!(app.editor.carets.is_empty());
    assert_eq!(app.editor.selection.unwrap().normalised(), ((0, 0), (0, 1)));

    let mut app = app_with_open_file(tmp.path(), "s.py", COLUMN_PY);
    (app.editor.cursor_row, app.editor.cursor_col) = (0, 0);
    app.handle_key(key(
        KeyCode::Down,
        KeyModifiers::CONTROL | KeyModifiers::ALT,
    ))
    .unwrap();
    assert_eq!(app.editor.carets.len(), 1);
    assert_eq!(app.editor.carets[0].head, (1, 0));
    assert_eq!(app.editor.cursor_row, 0);
    assert!(app.editor.selection.is_none());

    let mut app = app_with_open_file(tmp.path(), "c.py", "a\nb\n");
    app.editor.cursor_row = 0;
    app.handle_key(column_chord(KeyCode::Down, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(&app.editor.lines[..3], ["a", "a", "b"]);
    assert!(app.editor.carets.is_empty());

    // ShiftAlt mode moves column select to Shift+Alt, expand to Ctrl+Shift+Alt+Right,
    // and copy line to Ctrl+Shift+Down.
    let mut app = app_with_open_file(tmp.path(), "s.py", COLUMN_PY);
    app.column_select_mode = ColumnSelectMode::ShiftAlt;
    (app.editor.cursor_row, app.editor.cursor_col) = (0, 0);
    for code in [KeyCode::Down, KeyCode::Down, KeyCode::Right, KeyCode::Right] {
        app.handle_key(column_chord(code, KeyModifiers::NONE))
            .unwrap();
    }
    assert_eq!(app.editor.carets.len(), 2);
    type_keys(&mut app, "Y");
    assert_eq!(&app.editor.lines[..3], ["Ypha = 1", "Yta  = 2", "Ymma = 3"]);

    let mut app = app_with_open_file(tmp.path(), "s.py", COLUMN_PY);
    app.column_select_mode = ColumnSelectMode::ShiftAlt;
    (app.editor.cursor_row, app.editor.cursor_col) = (0, 1);
    app.handle_key(column_chord(KeyCode::Down, KeyModifiers::CONTROL))
        .unwrap();
    assert_eq!(app.editor.cursor_row, 1);
    app.handle_key(column_chord(KeyCode::Right, KeyModifiers::CONTROL))
        .unwrap();
    assert!(app.editor.carets.len() < 2);

    let mut app = app_with_open_file(tmp.path(), "c.py", "a\nb\n");
    app.column_select_mode = ColumnSelectMode::ShiftAlt;
    app.editor.cursor_row = 0;
    app.handle_key(key(
        KeyCode::Down,
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ))
    .unwrap();
    assert_eq!(&app.editor.lines[..3], ["a", "a", "b"]);
}

/// #1560: Column Selection Mode toggles `Shift+arrows` between box and stream
/// selection, displays a status-bar badge, and exposes all palette commands.
#[test]
fn column_selection_mode_toggle_status_bar_and_palette() {
    use crate::widgets::command_palette::{ALL_COMMANDS, Command};
    for (cmd, title) in [
        (Command::ColumnSelectUp, "Column Select Up"),
        (Command::ColumnSelectDown, "Column Select Down"),
        (Command::ColumnSelectLeft, "Column Select Left"),
        (Command::ColumnSelectRight, "Column Select Right"),
        (Command::ColumnSelectPageUp, "Column Select Page Up"),
        (Command::ColumnSelectPageDown, "Column Select Page Down"),
        (
            Command::ToggleColumnSelection,
            "View: Toggle Column Selection Mode",
        ),
    ] {
        assert!(ALL_COMMANDS.contains(&cmd), "{title}");
        assert_eq!(cmd.title(), title);
    }

    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "s.py", COLUMN_PY);
    (app.editor.cursor_row, app.editor.cursor_col) = (0, 0);
    app.run_command(Command::ColumnSelectDown);
    app.run_command(Command::ColumnSelectRight);
    assert_eq!(app.editor.carets.len(), 1);

    let mut app = app_with_open_file(tmp.path(), "s.py", COLUMN_PY);
    let backend = ratatui::backend::TestBackend::new(140, 30);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    assert!(!status_row(&term).contains("Column Selection"));

    (app.editor.cursor_row, app.editor.cursor_col) = (0, 0);
    app.run_command(Command::ToggleColumnSelection);
    assert!(app.editor.column_selection_mode);
    term.draw(|f| app.render(f)).unwrap();
    assert!(
        status_row(&term).contains("Column Selection"),
        "{}",
        status_row(&term)
    );
    for code in [KeyCode::Down, KeyCode::Right] {
        app.handle_key(key(code, KeyModifiers::SHIFT)).unwrap();
    }
    assert_eq!(app.editor.carets.len(), 1, "a box over two rows");
    assert_eq!(app.editor.selection.unwrap().normalised(), ((1, 0), (1, 1)));

    app.run_command(Command::ToggleColumnSelection);
    assert!(!app.editor.column_selection_mode);
    app.editor.carets.clear();
    app.editor.selection = None;
    (app.editor.cursor_row, app.editor.cursor_col) = (0, 0);
    for code in [KeyCode::Down, KeyCode::Right] {
        app.handle_key(key(code, KeyModifiers::SHIFT)).unwrap();
    }
    assert!(app.editor.carets.is_empty(), "a stream selection again");
    assert_eq!(app.editor.selection.unwrap().normalised(), ((0, 0), (1, 1)));
}

/// Cmd+K Shift+K toggles multi-cursor persistence in both shifted-char and
/// CSI-u lowercase+SHIFT forms, while plain Cmd+K K still clears the terminal.
#[test]
fn cmd_k_shift_k_toggles_multi_cursor_persist_without_taking_cmd_k_k() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "m.py", "aaa\nbbb\n");
    assert!(app.multi_cursor_persist);

    // Classic terminal encoding: uppercase 'K' + SHIFT.
    app.handle_key(key(KeyCode::Char('k'), KeyModifiers::SUPER))
        .unwrap();
    app.handle_key(key(KeyCode::Char('K'), KeyModifiers::SHIFT))
        .unwrap();
    assert!(!app.multi_cursor_persist, "{}", app.status);
    assert_eq!(app.status, "Multi-Cursor Persistence: off");

    // CSI-u encoding: lowercase 'k' + SHIFT.
    app.handle_key(key(KeyCode::Char('k'), KeyModifiers::SUPER))
        .unwrap();
    app.handle_key(key(KeyCode::Char('k'), KeyModifiers::SHIFT))
        .unwrap();
    assert!(app.multi_cursor_persist, "{}", app.status);
    assert_eq!(app.status, "Multi-Cursor Persistence: on");

    // Negative: plain Cmd+K K keeps clearing the terminal and leaves the toggle alone.
    app.handle_key(key(KeyCode::Char('k'), KeyModifiers::SUPER))
        .unwrap();
    app.handle_key(key(KeyCode::Char('k'), KeyModifiers::NONE))
        .unwrap();
    assert!(app.multi_cursor_persist, "plain Cmd+K K must not toggle");
}

/// #1022's two keyboard repros use the defaults on both desktop platforms.
#[test]
fn multi_cursors_survive_end_and_repeated_add_cursor_below_by_default() {
    let tmp = tempfile::tempdir().unwrap();
    let text = "const a\nconst bb\nconst ccc\nconst dddd";
    let mut app = app_with_open_file(tmp.path(), "a.txt", text);
    for _ in 0..4 {
        app.handle_key(key(KeyCode::Char('d'), KeyModifiers::CONTROL))
            .unwrap();
    }
    assert_eq!(app.editor.carets.len(), 3);
    app.handle_key(key(KeyCode::End, KeyModifiers::NONE))
        .unwrap();
    for c in " // done".chars() {
        app.handle_key(key(KeyCode::Char(c), KeyModifiers::NONE))
            .unwrap();
    }
    assert_eq!(
        app.editor.lines,
        [
            "const a // done",
            "const bb // done",
            "const ccc // done",
            "const dddd // done"
        ]
    );
    assert!(app.editor.undo());
    assert_eq!(app.editor.lines.join("\n"), text);

    let mut app = app_with_open_file(tmp.path(), "b.txt", text);
    for _ in 0..3 {
        app.handle_key(key(
            KeyCode::Down,
            KeyModifiers::CONTROL | KeyModifiers::ALT,
        ))
        .unwrap();
    }
    assert_eq!(app.editor.carets.len(), 3);
    app.handle_paste("export ");
    assert!(
        app.editor
            .lines
            .iter()
            .all(|s| s.starts_with("export const"))
    );
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(!app.editor.has_multi_cursor());
}

/// The primary selection is the last match. Clipboard lines still run
/// from the first document match to the last for both paste routes.
#[test]
fn multi_cursor_paste_replaces_every_match_in_document_order() {
    let tmp = tempfile::tempdir().unwrap();
    let text = "name: 1\nname: 2\nname: 3";
    let mut app = app_with_open_file(tmp.path(), "names.txt", text);
    for _ in 0..3 {
        app.handle_key(key(KeyCode::Char('d'), KeyModifiers::SUPER))
            .unwrap();
    }
    assert_eq!(app.editor.cursor_row, 2);
    app.clipboard_reader = || Some("red\r\n🟢\r\nblue\r\n".to_owned());
    app.handle_key(key(KeyCode::Char('v'), KeyModifiers::CONTROL))
        .unwrap();
    assert_eq!(app.editor.lines, ["red: 1", "🟢: 2", "blue: 3"]);
    assert_eq!(app.editor.carets.len(), 2);
    app.handle_paste("A\nB\nC");
    assert_eq!(app.editor.lines, ["redA: 1", "🟢B: 2", "blueC: 3"]);
    assert!(app.editor.undo());
    assert_eq!(app.editor.lines, ["red: 1", "🟢: 2", "blue: 3"]);
    assert!(app.editor.undo());
    assert_eq!(app.editor.lines.join("\n"), text);
}

/// #1022: shift-drag and keyboard boxes should accept one line per row.
#[test]
fn multi_cursor_box_paste_assigns_one_line_to_each_row() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "box.txt", "one\ntwo\nthree\nfour\nfive");
    for _ in 0..4 {
        app.handle_key(key(
            KeyCode::Down,
            KeyModifiers::CONTROL | KeyModifiers::SHIFT | KeyModifiers::ALT,
        ))
        .unwrap();
    }
    assert_eq!(app.editor.carets.len(), 4);
    app.handle_paste("A_\nB_\nC_\nD_\nE_");
    assert_eq!(
        app.editor.lines,
        ["A_one", "B_two", "C_three", "D_four", "E_five"]
    );
    assert!(app.editor.undo());
    assert_eq!(app.editor.lines, ["one", "two", "three", "four", "five"]);
}

/// Both deletion directions, Tab and BackTab route through the editor's
/// usual rules for each caret, including the line commands on Alt+arrows.
#[test]
fn multi_cursor_word_delete_indent_and_line_commands_keep_the_carets() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "m.txt", "aa one!\nother\nb two!");
    app.editor.cursor_col = 6;
    app.editor.carets = vec![crate::widgets::editor::EditorSelection::new(2, 5)];
    app.handle_key(key(KeyCode::Backspace, KeyModifiers::ALT))
        .unwrap();
    assert_eq!(app.editor.lines, ["aa !", "other", "b !"]);
    app.handle_key(key(KeyCode::Tab, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.lines, ["aa  !", "other", "b   !"]);
    app.handle_key(key(KeyCode::Home, KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Delete, KeyModifiers::CONTROL))
        .unwrap();
    assert_eq!(app.editor.lines, ["  !", "other", "   !"]);
    app.handle_key(key(KeyCode::BackTab, KeyModifiers::SHIFT))
        .unwrap();
    assert_eq!(app.editor.lines, ["!", "other", "!"]);
    app.handle_key(key(KeyCode::Down, KeyModifiers::ALT | KeyModifiers::SHIFT))
        .unwrap();
    assert_eq!(app.editor.lines, ["!", "!", "other", "!", "!"]);
    assert_eq!(app.editor.carets.len(), 1);
    assert!(app.editor.undo());
    assert_eq!(app.editor.lines, ["!", "other", "!"]);
}

/// With `multi_cursor_persist` on, carets survive moves, typing, indented Enter,
/// and repeated Add Cursor Below/Above until `Esc`; with it off, moving collapses.
#[test]
fn multi_cursor_persist_moves_enter_collapse_and_add_cursors() {
    let all_carets = |app: &App| -> Vec<(usize, usize)> {
        std::iter::once((app.editor.cursor_row, app.editor.cursor_col))
            .chain(app.editor.carets.iter().map(|c| c.head))
            .collect()
    };

    // Negative: with persistence explicitly off, Down collapses extra carets.
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "m.py", "aaa\nbbb\nccc");
    app.apply_merged_settings(&serde_json::from_str(r#"{"multi_cursor_persist":false}"#).unwrap());
    assert!(!app.multi_cursor_persist);
    (app.editor.cursor_row, app.editor.cursor_col) = (0, 0);
    app.editor.carets = vec![
        crate::widgets::editor::EditorSelection::new(1, 0),
        crate::widgets::editor::EditorSelection::new(2, 0),
    ];
    app.handle_key(key(KeyCode::Down, KeyModifiers::NONE))
        .unwrap();
    assert!(!app.editor.has_multi_cursor());
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (1, 0));

    // With persist on: Down, typing, Enter, and Esc collapse.
    let mut app = app_with_open_file(tmp.path(), "m2.py", "aaa\nbbb\nccc\nddd\neee");
    app.apply_merged_settings(&crate::prefs::Prefs {
        multi_cursor_persist: crate::prefs::DefaultOn(true),
        ..Default::default()
    });
    assert!(app.multi_cursor_persist);
    (app.editor.cursor_row, app.editor.cursor_col) = (0, 3);
    app.editor.carets = vec![
        crate::widgets::editor::EditorSelection::new(1, 3),
        crate::widgets::editor::EditorSelection::new(2, 3),
    ];
    for _ in 0..2 {
        app.handle_key(key(KeyCode::Down, KeyModifiers::NONE))
            .unwrap();
    }
    assert_eq!(all_carets(&app), [(2, 3), (3, 3), (4, 3)]);
    type_char(&mut app, 'X');
    assert_eq!(app.editor.lines, ["aaa", "bbb", "cccX", "dddX", "eeeX"]);
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(
        app.editor.lines,
        ["aaa", "bbb", "cccX", "", "dddX", "", "eeeX", ""]
    );
    assert_eq!(app.editor.carets.len() + 1, 3);
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(!app.editor.has_multi_cursor());

    // Enter preserves each caret's indentation.
    let mut app = app_with_open_file(tmp.path(), "ind.py", "def f():\n    a = 1\n    b = 2");
    app.apply_merged_settings(&crate::prefs::Prefs {
        multi_cursor_persist: crate::prefs::DefaultOn(true),
        ..Default::default()
    });
    (app.editor.cursor_row, app.editor.cursor_col) = (1, 9);
    app.editor.carets = vec![crate::widgets::editor::EditorSelection::new(2, 9)];
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(
        app.editor.lines,
        ["def f():", "    a = 1", "    ", "    b = 2", "    "]
    );

    // Repeating Ctrl+Alt+Down/Up accumulates carets without collapsing existing ones.
    let mut app = app_with_open_file(tmp.path(), "lines.txt", "a0\na1\na2\na3\na4\n");
    app.apply_merged_settings(&crate::prefs::Prefs {
        multi_cursor_persist: crate::prefs::DefaultOn(true),
        ..Default::default()
    });
    (app.editor.cursor_row, app.editor.cursor_col) = (2, 1);
    let add_down = key(KeyCode::Down, KeyModifiers::CONTROL | KeyModifiers::ALT);
    let add_up = key(KeyCode::Up, KeyModifiers::CONTROL | KeyModifiers::ALT);
    app.handle_key(add_down).unwrap();
    app.handle_key(add_down).unwrap();
    assert_eq!(all_carets(&app), [(2, 1), (3, 1), (4, 1)]);
    app.handle_key(add_up).unwrap();
    assert_eq!(all_carets(&app), [(2, 1), (3, 1), (4, 1), (1, 1)]);
}

/// With `multi_cursor_persist` on, word motions (`Alt`/`Ctrl` arrows) and page
/// motions (`PageDown`, `Shift+PageUp`) move every caret; with it off, `PageDown`
/// collapses extra carets.
#[test]
fn multi_cursor_persist_word_and_page_motions() {
    let all_carets = |app: &App| -> Vec<(usize, usize)> {
        std::iter::once((app.editor.cursor_row, app.editor.cursor_col))
            .chain(app.editor.carets.iter().map(|c| c.head))
            .collect()
    };

    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "m.py", "foo bar\nfoo bar\nfoo bar");
    app.apply_merged_settings(&crate::prefs::Prefs {
        multi_cursor_persist: crate::prefs::DefaultOn(true),
        ..Default::default()
    });
    (app.editor.cursor_row, app.editor.cursor_col) = (0, 7);
    app.editor.carets = vec![
        crate::widgets::editor::EditorSelection::new(1, 7),
        crate::widgets::editor::EditorSelection::new(2, 7),
    ];
    app.handle_key(key(KeyCode::Left, KeyModifiers::ALT))
        .unwrap();
    assert_eq!(all_carets(&app), [(0, 4), (1, 4), (2, 4)]);
    app.handle_key(key(KeyCode::Right, KeyModifiers::ALT))
        .unwrap();
    assert_eq!(all_carets(&app), [(0, 7), (1, 7), (2, 7)]);
    app.handle_key(key(KeyCode::Left, KeyModifiers::CONTROL))
        .unwrap();
    assert!(app.editor.has_multi_cursor());

    // PageDown and Shift+PageUp on disjoint carets.
    let body: String = (0..40).map(|i| format!("line-{i:02}-abcdef\n")).collect();
    let mut app = app_with_open_file(tmp.path(), "pages.txt", &body);
    app.apply_merged_settings(&crate::prefs::Prefs {
        multi_cursor_persist: crate::prefs::DefaultOn(true),
        ..Default::default()
    });
    app.editor.last_inner = ratatui::layout::Rect::new(0, 0, 80, 5);
    let page = app.editor.page_size();
    assert_eq!(page, 5);
    (app.editor.cursor_row, app.editor.cursor_col) = (1, 2);
    app.editor.carets = vec![crate::widgets::editor::EditorSelection::new(11, 5)];
    app.handle_key(key(KeyCode::PageDown, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(all_carets(&app), [(1 + page, 2), (11 + page, 5)]);
    app.handle_key(key(KeyCode::PageUp, KeyModifiers::SHIFT))
        .unwrap();
    assert_eq!(
        app.editor.selection.unwrap().normalised(),
        ((1, 2), (1 + page, 2))
    );
    assert_eq!(app.editor.carets.len(), 1);
    assert_eq!(app.editor.carets[0].normalised(), ((11, 5), (11 + page, 5)));

    app.apply_merged_settings(&crate::prefs::Prefs {
        multi_cursor_persist: crate::prefs::DefaultOn(false),
        ..Default::default()
    });
    app.handle_key(key(KeyCode::PageDown, KeyModifiers::NONE))
        .unwrap();
    assert!(!app.editor.has_multi_cursor());
}

/// Align Cursors pads carets/selections into one column, explains no-op states
/// in the status bar, and honors indentation settings on `Ctrl+Alt+U`.
#[test]
fn align_cursors_pads_selections_reports_status_and_uses_indent_settings() {
    use crate::widgets::command_palette::Command;
    let tmp = tempfile::tempdir().unwrap();

    // Status reporting: single caret, already aligned, and aligned.
    let mut app = app_with_open_file(tmp.path(), "t.txt", "aaa\nbbbbb\ncc");
    app.run_command(Command::AlignCursors);
    assert_eq!(app.status, "Align Cursors needs more than one caret");
    (app.editor.cursor_row, app.editor.cursor_col) = (0, 3);
    app.editor.carets = vec![crate::widgets::editor::EditorSelection::new(1, 3)];
    app.run_command(Command::AlignCursors);
    assert_eq!(app.status, "Align Cursors: nothing to align");
    app.editor.carets = vec![crate::widgets::editor::EditorSelection::new(1, 5)];
    app.run_command(Command::AlignCursors);
    assert_eq!(app.status, "Aligned every caret");

    // End + Shift+Left x2 + AlignCursors puts every selection start in column 3.
    let mut app = app_with_open_file(tmp.path(), "t2.txt", "aaa\nbbbbb\ncc\ndddddd");
    app.apply_merged_settings(&crate::prefs::Prefs {
        multi_cursor_persist: crate::prefs::DefaultOn(true),
        ..Default::default()
    });
    (app.editor.cursor_row, app.editor.cursor_col) = (0, 0);
    app.run_command(Command::AddCursorBelow);
    app.run_command(Command::AddCursorBelow);
    app.handle_key(key(KeyCode::End, KeyModifiers::NONE))
        .unwrap();
    for _ in 0..2 {
        app.handle_key(key(KeyCode::Left, KeyModifiers::SHIFT))
            .unwrap();
    }
    app.run_command(Command::AlignCursors);
    assert_eq!(app.editor.lines, ["a  aa", "bbbbb", "   cc", "dddddd"]);

    // Mixed selection starts and widths pad both start and length while keeping carets.
    let mut app = app_with_open_file(tmp.path(), "m.py", "abc\ndefgh\nij");
    (app.editor.cursor_row, app.editor.cursor_col) = (0, 3);
    app.editor.selection = Some(crate::widgets::editor::EditorSelection {
        anchor: (0, 1),
        head: (0, 3),
    });
    app.editor.carets = vec![
        crate::widgets::editor::EditorSelection {
            anchor: (1, 3),
            head: (1, 5),
        },
        crate::widgets::editor::EditorSelection {
            anchor: (2, 0),
            head: (2, 1),
        },
    ];
    app.run_command(Command::AlignCursors);
    assert_eq!(app.editor.lines, ["a  bc", "defgh", "   i j"]);
    assert!(app.editor.has_multi_cursor());

    // Ctrl+Alt+U: Align Cursors Using Indentation Settings (1-caret guard + space align).
    let mut app = app_with_open_file(tmp.path(), "t.rs", "a = 1\nlong = 2\n");
    app.editor
        .set_indent_style(crate::widgets::editor::IndentStyle {
            use_spaces: true,
            width: 4,
        });
    let ctrl_alt_u = key(
        KeyCode::Char('u'),
        KeyModifiers::CONTROL | KeyModifiers::ALT,
    );
    app.handle_key(ctrl_alt_u).unwrap();
    assert_eq!(
        app.status,
        "Align Cursors Using Indentation Settings needs more than one caret"
    );
    assert_eq!(app.editor.lines, ["a = 1", "long = 2"]);
    (app.editor.cursor_row, app.editor.cursor_col) = (0, 2);
    app.editor.carets = vec![crate::widgets::editor::EditorSelection::new(1, 5)];
    app.handle_key(ctrl_alt_u).unwrap();
    assert_eq!(app.status, "Aligned every caret");
    assert_eq!(app.editor.lines, ["a    = 1", "long = 2"]);
}

/// `Cmd+Opt+=` and `Ctrl+Alt+-` bump the number under the cursor, and explain
/// themselves when no number is under the cursor.
#[test]
fn increment_and_decrement_number_chords() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "a.txt", "port = 8080");
    app.editor.cursor_col = 8;
    app.handle_key(key(
        KeyCode::Char('='),
        KeyModifiers::ALT | KeyModifiers::SUPER,
    ))
    .unwrap();
    assert_eq!(app.editor.lines, ["port = 8081"]);
    app.handle_key(key(
        KeyCode::Char('-'),
        KeyModifiers::ALT | KeyModifiers::CONTROL,
    ))
    .unwrap();
    assert_eq!(app.editor.lines, ["port = 8080"]);

    let mut app = app_with_open_file(tmp.path(), "b.txt", "let name = value;");
    app.handle_key(key(
        KeyCode::Char('='),
        KeyModifiers::ALT | KeyModifiers::SUPER,
    ))
    .unwrap();
    assert_eq!(app.editor.lines, ["let name = value;"]);
    assert!(
        app.status.contains("No number"),
        "status should explain the no-op, got {:?}",
        app.status
    );
}

/// #1640: the Emmet expand chord expands nested and climb-up (`^`) abbreviations,
/// leaves prose powers and invalid syntax alone, and names unsupported languages.
#[test]
fn emmet_expand_chord_handles_abbreviations_climb_up_and_errors() {
    let cases: [(&str, &str, usize, &[&str], &str); 5] = [
        (
            "page.html",
            "ul>li*2\n",
            7,
            &["<ul>", "    <li></li>", "    <li></li>", "</ul>"],
            "Emmet: expanded abbreviation",
        ),
        (
            "climb.html",
            "header>nav>a*2^h1\n",
            17,
            &[
                "<header>",
                "    <nav>",
                "        <a href=\"\"></a>",
                "        <a href=\"\"></a>",
                "    </nav>",
                "    <h1></h1>",
                "</header>",
            ],
            "Emmet: expanded abbreviation",
        ),
        (
            "prose.html",
            "<p>2^10\n",
            7,
            &["<p>2^10"],
            "Emmet: no abbreviation at the cursor",
        ),
        (
            "bad.html",
            "div>(span\n",
            9,
            &["div>(span"],
            "Emmet: no abbreviation at the cursor",
        ),
        (
            "main.rs",
            "ul>li*2\n",
            7,
            &["ul>li*2"],
            "Emmet: not available in Rust files",
        ),
    ];
    let tmp = tempfile::tempdir().unwrap();
    for (name, body, col, want_lines, want_status) in cases {
        let f = tmp.path().join(name);
        std::fs::write(&f, body).unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.editor.open(&f).unwrap();
        app.editor.cursor_row = 0;
        app.editor.cursor_col = col;
        app.handle_editor_key(key(
            KeyCode::Char('e'),
            KeyModifiers::SUPER | KeyModifiers::ALT | KeyModifiers::SHIFT,
        ));
        assert_eq!(app.editor.lines, want_lines, "{name}");
        assert_eq!(app.status, want_status, "{name}");
    }
}

const EMMET_PAGE: &str = "<ul>\n  <li>Home</li>\n  <li>About</li>\n</ul>\n<p>Some text</p>\n";

/// Run palette command `cmd`, then, if it opened a prompt, answer it.
fn run_emmet(app: &mut App, cmd: crate::widgets::command_palette::Command, answer: Option<&str>) {
    app.run_command(cmd);
    if let Some(answer) = answer {
        assert!(app.input_prompt.is_some(), "a prompt asks first");
        type_keys(app, answer);
        app.submit_input_prompt();
    }
}

/// #1557: Wrap with Abbreviation (on selection, element around caret, and plain
/// line fallback with single-step undo), Match/Update/Remove Tag, and Balance
/// Outward/Inward.
#[test]
fn emmet_wrap_tag_ops_and_balance_commands() {
    use crate::widgets::command_palette::Command;
    let tmp = tempfile::tempdir().unwrap();

    // Wrap selected lines + single-step undo.
    let mut app = app_with_open_file(tmp.path(), "page.html", EMMET_PAGE);
    app.editor.selection = Some(crate::widgets::editor::EditorSelection {
        anchor: (0, 0),
        head: (3, 5),
    });
    run_emmet(
        &mut app,
        Command::EmmetWrapWithAbbreviation,
        Some("nav.menu"),
    );
    assert_eq!(
        app.editor.lines.join("\n"),
        "<nav class=\"menu\">\n  <ul>\n    <li>Home</li>\n    <li>About</li>\n  </ul>\n</nav>\n<p>Some text</p>"
    );
    assert!(app.status.contains("wrapped"), "{}", app.status);
    app.editor.undo();
    assert_eq!(app.editor.lines.join("\n"), EMMET_PAGE.trim_end());

    // With nothing selected: wraps enclosing element (including past `</ul>`),
    // nested element, or plain line fallback.
    let mut app = app_with_open_file(tmp.path(), "page.html", EMMET_PAGE);
    (app.editor.cursor_row, app.editor.cursor_col) = (3, 5);
    run_emmet(&mut app, Command::EmmetWrapWithAbbreviation, Some("nav"));
    assert_eq!(
        app.editor.lines.join("\n"),
        "<nav>\n  <ul>\n    <li>Home</li>\n    <li>About</li>\n  </ul>\n</nav>\n<p>Some text</p>"
    );
    let mut app = app_with_open_file(
        tmp.path(),
        "page2.html",
        "<ul>\n  <li>Home</li>\n</ul>\nplain words\n",
    );
    (app.editor.cursor_row, app.editor.cursor_col) = (1, 7);
    run_emmet(&mut app, Command::EmmetWrapWithAbbreviation, Some("b"));
    assert_eq!(
        app.editor.lines.join("\n"),
        "<ul>\n  <b>\n    <li>Home</li>\n  </b>\n</ul>\nplain words"
    );
    (app.editor.cursor_row, app.editor.cursor_col) = (5, 3);
    run_emmet(&mut app, Command::EmmetWrapWithAbbreviation, Some("p"));
    assert_eq!(
        app.editor.lines.join("\n"),
        "<ul>\n  <b>\n    <li>Home</li>\n  </b>\n</ul>\n<p>\n  plain words\n</p>"
    );

    // Match Tag, Update Tag, Remove Tag.
    let mut app = app_with_open_file(tmp.path(), "page.html", EMMET_PAGE);
    (app.editor.cursor_row, app.editor.cursor_col) = (0, 1);
    run_emmet(&mut app, Command::EmmetMatchTag, None);
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (3, 0));
    run_emmet(&mut app, Command::EmmetUpdateTag, Some("ol"));
    assert_eq!(app.editor.lines[0], "<ol>");
    assert_eq!(app.editor.lines[3], "</ol>");
    run_emmet(&mut app, Command::EmmetRemoveTag, None);
    assert_eq!(
        app.editor.lines.join("\n"),
        "<li>Home</li>\n<li>About</li>\n<p>Some text</p>"
    );

    // Balance Outward and Inward.
    let mut app = app_with_open_file(tmp.path(), "page.html", EMMET_PAGE);
    (app.editor.cursor_row, app.editor.cursor_col) = (1, 7);
    run_emmet(&mut app, Command::EmmetBalanceOutward, None);
    assert_eq!(app.editor.selection_text(), "Home");
    run_emmet(&mut app, Command::EmmetBalanceOutward, None);
    assert_eq!(app.editor.selection_text(), "<li>Home</li>");
    run_emmet(&mut app, Command::EmmetBalanceInward, None);
    assert_eq!(app.editor.selection_text(), "Home");
}

/// #1557: Emmet editing commands register in the palette, import from VS Code
/// keybindings, refuse non-markup files without prompting, and report missing tags.
#[test]
fn emmet_editing_commands_palette_import_and_guards() {
    use crate::widgets::command_palette::{ALL_COMMANDS, Command};
    for (cmd, title, vscode) in [
        (
            Command::EmmetWrapWithAbbreviation,
            "Emmet: Wrap with Abbreviation",
            "editor.emmet.action.wrapWithAbbreviation",
        ),
        (
            Command::EmmetRemoveTag,
            "Emmet: Remove Tag",
            "editor.emmet.action.removeTag",
        ),
        (
            Command::EmmetUpdateTag,
            "Emmet: Update Tag",
            "editor.emmet.action.updateTag",
        ),
        (
            Command::EmmetBalanceOutward,
            "Emmet: Balance (outward)",
            "editor.emmet.action.balanceOut",
        ),
        (
            Command::EmmetBalanceInward,
            "Emmet: Balance (inward)",
            "editor.emmet.action.balanceIn",
        ),
        (
            Command::EmmetMatchTag,
            "Emmet: Go to Matching Pair",
            "editor.emmet.action.matchTag",
        ),
    ] {
        assert!(ALL_COMMANDS.contains(&cmd), "{cmd:?}");
        assert_eq!(cmd.title(), title);
        let mut report = crate::import_vscode::Report::default();
        crate::import_vscode::convert_keybindings(
            &serde_json::json!([{ "key": "ctrl+alt+w", "command": vscode }]),
            &mut report,
        );
        assert_eq!(
            report.keybindings,
            [(String::from("ctrl+alt+w"), String::from(cmd.id()), None)],
            "{vscode}"
        );
    }

    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "notes.txt", "<ul>\n</ul>\n");
    for cmd in [
        Command::EmmetWrapWithAbbreviation,
        Command::EmmetUpdateTag,
        Command::EmmetRemoveTag,
        Command::EmmetMatchTag,
        Command::EmmetBalanceOutward,
    ] {
        app.run_command(cmd);
        assert!(app.input_prompt.is_none(), "{cmd:?} asks nothing");
        assert!(
            app.status.contains("not available"),
            "{cmd:?}: {}",
            app.status
        );
    }
    assert_eq!(app.editor.lines.join("\n"), "<ul>\n</ul>");

    let mut html = app_with_open_file(tmp.path(), "plain.html", "just text\n");
    run_emmet(&mut html, Command::EmmetRemoveTag, None);
    assert!(html.status.contains("no tag"), "{}", html.status);
    assert_eq!(html.editor.lines.join("\n"), "just text");
}

const LOG_PY: &str = "import logging\nlog = logging.getLogger(__name__)\n\nlog.debug(\"start\")\nlog.info(\"loaded config\")\nlog.debug(\"done\")\nlog.info(\"ready\")\n";

/// #1592: Find/Replace initial focus depends on whether text was chosen
/// (single-line selection or open find bar -> Replace; off-word, word-at-caret,
/// or multi-line selection -> Query), and `Tab` switches fields cleanly.
#[test]
fn find_and_replace_bar_focus_and_seeding_rules() {
    use crate::widgets::editor_find::FindField;
    let tmp = tempfile::tempdir().unwrap();

    // Off any word: starts in Query; Tab moves typing to Replace without touching Query.
    let mut app = app_with_open_file(tmp.path(), "a.txt", "- alpha beta");
    app.handle_key(replace_chord()).unwrap();
    type_keys(&mut app, "alpha");
    assert_eq!(app.editor_find.as_ref().unwrap().query, "alpha");
    app.handle_key(key(KeyCode::Tab, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor_find.as_ref().unwrap().focus, FindField::Replace);
    type_keys(&mut app, "x");
    let s = app.editor_find.as_ref().unwrap();
    assert_eq!((s.query.as_str(), s.replace.as_str()), ("alpha", "x"));

    // Caret in word: seeded with word, starts in Query so typing replaces seed.
    let mut app = app_with_open_file(tmp.path(), "app.py", LOG_PY);
    (app.editor.cursor_row, app.editor.cursor_col) = (3, 12);
    app.handle_key(replace_chord()).unwrap();
    let s = app.editor_find.as_ref().unwrap();
    assert_eq!(s.query, "start");
    assert_eq!(s.focus, FindField::Query);
    type_keys(&mut app, "debug");
    app.handle_key(key(KeyCode::Tab, KeyModifiers::NONE))
        .unwrap();
    type_keys(&mut app, "info");
    let s = app.editor_find.as_ref().unwrap();
    assert_eq!((s.query.as_str(), s.replace.as_str()), ("debug", "info"));
    app.editor_find_replace_all();
    assert_eq!(app.editor.lines[3], "log.info(\"start\")");
    assert_eq!(app.editor.lines[5], "log.info(\"done\")");
    assert_eq!(app.editor.lines[4], "log.info(\"loaded config\")");

    // One-line selection -> seeded and starts in Replace.
    let mut app = app_with_open_file(tmp.path(), "app.py", LOG_PY);
    select(&mut app, (3, 4), (3, 9));
    app.handle_key(replace_chord()).unwrap();
    let s = app.editor_find.as_ref().unwrap();
    assert_eq!((s.query.as_str(), s.focus), ("debug", FindField::Replace));

    // Open Find bar with typed query + Replace chord -> moves to Replace.
    let mut app = app_with_open_file(tmp.path(), "app.py", LOG_PY);
    (app.editor.cursor_row, app.editor.cursor_col) = (3, 12);
    app.handle_key(key(KeyCode::Char('f'), KeyModifiers::SUPER))
        .unwrap();
    type_keys(&mut app, "debug");
    app.handle_key(replace_chord()).unwrap();
    let s = app.editor_find.as_ref().unwrap();
    assert_eq!((s.query.as_str(), s.focus), ("debug", FindField::Replace));

    // Multi-line selection -> starts in Query.
    let mut app = app_with_open_file(tmp.path(), "app.py", LOG_PY);
    select(&mut app, (3, 0), (4, 3));
    app.handle_key(replace_chord()).unwrap();
    assert_eq!(app.editor_find.as_ref().unwrap().focus, FindField::Query);
}

/// Select-all and word-delete editing inside the editor find bar and sidebar
/// search query input.
#[test]
fn find_and_search_input_select_all_and_word_delete() {
    let (mut app, _tmp) = find_seed_app(2, 0);
    app.handle_key(ctrl('f')).unwrap();
    type_keys(&mut app, "write rows");
    app.handle_key(key(KeyCode::Backspace, KeyModifiers::CONTROL))
        .unwrap();
    assert_eq!(find_query(&app), "write ");
    app.handle_key(ctrl('a')).unwrap();
    type_keys(&mut app, "read");
    assert_eq!(find_query(&app), "read");

    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.set_sidebar_view(SidebarView::Search);
    app.search.query = String::from("alpha");
    app.handle_search_key(key(KeyCode::Char('a'), KeyModifiers::SUPER));
    app.handle_search_key(key(KeyCode::Char('z'), KeyModifiers::NONE));
    assert_eq!(app.search.query, "z");
}

/// #1577: find-in-selection range tracks longer replace-all, step-by-step
/// replacements, and regex `\r` line-breaking replacements without leaking past
/// the range.
#[test]
fn find_in_selection_range_tracks_longer_and_multiline_replacements() {
    let tmp = tempfile::tempdir().unwrap();

    // Replace All with a longer replacement shifts the range end.
    let mut app = app_with_open_file(tmp.path(), "f.py", FIND_IN_SELECTION_SRC);
    app.editor.selection = Some(crate::widgets::editor::EditorSelection {
        anchor: (3, 0),
        head: (4, 12),
    });
    (app.editor.cursor_row, app.editor.cursor_col) = (5, 0);
    app.handle_key(replace_chord()).unwrap();
    type_char(&mut app, 'x');
    alt_l(&mut app);
    assert_eq!(find_count(&app), 2);
    app.handle_key(key(KeyCode::Tab, KeyModifiers::NONE))
        .unwrap();
    type_keys(&mut app, "xx");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::ALT | KeyModifiers::SUPER))
        .unwrap();
    assert_eq!(app.editor.lines[3], "def b(xx):");
    assert_eq!(app.editor.lines[4], "    return xx * 2");
    assert_eq!(app.editor.find_range, Some(((3, 0), (4, 13))));
    assert_eq!(find_count(&app), 4);
    assert_eq!(app.editor.lines[0], "def a(x):");
    assert_eq!(app.editor.lines[7], "    return x - 3");

    // Step-by-step Enter replacements advance the range end too.
    let mut app = app_with_open_file(tmp.path(), "g.py", FIND_IN_SELECTION_SRC);
    (app.editor.cursor_row, app.editor.cursor_col) = (5, 0);
    app.handle_key(replace_chord()).unwrap();
    type_char(&mut app, 'x');
    app.editor.selection = Some(crate::widgets::editor::EditorSelection {
        anchor: (4, 0),
        head: (4, 12),
    });
    alt_l(&mut app);
    app.handle_key(key(KeyCode::Tab, KeyModifiers::NONE))
        .unwrap();
    type_keys(&mut app, "value");
    for _ in 0..3 {
        app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
            .unwrap();
    }
    assert_eq!(app.editor.lines[4], "    return value * 2");
    assert_eq!(app.editor.find_range, Some(((4, 0), (4, 16))));
    assert_eq!(app.editor.lines[7], "    return x - 3", "past the range");

    // Regex `\r` replacement shifts the range down to keep later matches in range.
    let mut app = find_in_selection_app(tmp.path());
    app.editor_find.as_mut().unwrap().opts.use_regex = true;
    alt_l(&mut app);
    assert_eq!(app.editor.active_search_match, Some((3, 6, 1)));
    app.handle_key(key(KeyCode::Tab, KeyModifiers::NONE))
        .unwrap();
    type_keys(&mut app, "a\\rb");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.lines[3], "def b(a");
    assert_eq!(app.editor.lines[4], "b):");
    assert_eq!(app.editor.find_range, Some(((3, 0), (6, 0))));
    assert_eq!(find_count(&app), 1, "the `x` the break pushed down");
}

// ── #1483 / #1484 / #1641: user & project snippets ──────────────────────────

const TEAM_SNIPPETS_1484: &str = r#"{
  // committed by the team
  "Team logger": {
    "scope": "python",
    "prefix": "tlog",
    "body": ["log = get_logger(__name__)", "log.info(\"$1\")$0"]
  }
}"#;

/// Open `name` in an app on `root` and expand `typed` with Tab; the first
/// line after.
fn expand_in_project_1484(root: &std::path::Path, name: &str, typed: &str) -> String {
    let f = root.join(name);
    std::fs::write(&f, "").unwrap();
    let mut app = App::new(root.to_path_buf()).unwrap();
    app.editor.open(&f).unwrap();
    app.editor.insert_str(typed);
    app.handle_editor_tab();
    app.editor.lines[0].clone()
}

/// A Python buffer holding `typed`, with a snippet set that mixes a plain
/// prefix and an array one; returns the first line after Tab.
fn expand_with_array_prefix_snippets(typed: &str) -> String {
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("loop.py");
    std::fs::write(&f, "").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&f).unwrap();
    app.snippets = crate::snippets::SnippetSet::from_json(
        r#"{
            "Python main guard": { "prefix": "main", "body": "if __name__ == '__main__':", "scope": "python" },
            "For loop": { "prefix": ["for", "fori"], "body": ["for ${1:i} in range(${2:10}):", "    $0"], "scope": "python" }
        }"#,
    );
    app.editor.insert_str(typed);
    app.handle_editor_tab();
    app.editor.lines[0].clone()
}

/// Snippets the way `croft import-vscode` writes them from VS Code's
/// per-language files (#1641).
fn react_snippets() -> crate::snippets::SnippetSet {
    crate::snippets::SnippetSet::from_json(
        r#"{
          "Component": { "prefix": "rfc", "body": "function $1() {}", "scope": "javascriptreact" },
          "TS component": { "prefix": "tfc", "body": "const $1: FC = () => null", "scope": "typescriptreact" },
          "Log": { "prefix": "clg", "body": "console.log($1)", "scope": "javascript" },
          "Main": { "prefix": "ifm", "body": "if __name__ == '__main__':", "scope": "python" },
          "Key": { "prefix": "key", "body": "\"$1\": ", "scope": "jsonc" }
        }"#,
    )
}

/// Open `name` (empty) with the snippets above, type `prefix`, press Tab,
/// and return the line.
fn tab_after(name: &str, prefix: &str) -> String {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join(name);
    std::fs::write(&p, "\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&p).unwrap();
    app.snippets = react_snippets();
    app.editor.insert_str(prefix);
    app.handle_editor_tab();
    app.editor.lines[app.editor.cursor_row].clone()
}

/// #914, #1483, #1641: Tab expands user snippets with `$1` caret placement,
/// buffer/workspace/clipboard variables and unknown-var tabstops, array
/// prefixes, and React/JSONC language scopes.
#[test]
fn tab_expands_user_snippets_variables_scopes_and_array_prefixes() {
    // Basic placeholder caret placement.
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.snippets = crate::snippets::SnippetSet::from_json(
        r#"{ "Log": { "prefix": "log", "body": "console.log($1)" } }"#,
    );
    app.editor.insert_str("log");
    app.handle_editor_tab();
    assert_eq!(app.editor.lines[app.editor.cursor_row], "console.log()");
    assert_eq!(app.editor.cursor_col, 12);

    // #914: variables expand and unknown variables become trailing tabstops.
    std::fs::create_dir_all(tmp.path().join("pkg")).unwrap();
    let f = tmp.path().join("pkg/t.py");
    std::fs::write(&f, "").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&f).unwrap();
    app.snippets = crate::snippets::SnippetSet::from_json(
        r#"{ "Mirror": { "prefix": "mirror", "scope": "python",
             "body": "${1:x} = x + 1  $LINE_COMMENT $TM_FILENAME $RELATIVE_FILEPATH $CLIPBOARD $NOPE" } }"#,
    );
    crate::clipboard::test_clip::mock_write("clip");
    app.editor.insert_str("mirror");
    app.handle_editor_tab();
    assert_eq!(app.editor.lines[0], "x = x + 1  # t.py pkg/t.py clip NOPE");
    assert_eq!(app.editor.selection_text(), "x");
    app.handle_editor_tab();
    assert_eq!(app.editor.selection_text(), "NOPE");

    // #1483: array prefixes expand alongside plain prefixes.
    assert_eq!(
        expand_with_array_prefix_snippets("fori"),
        "for i in range(10):"
    );
    assert_eq!(
        expand_with_array_prefix_snippets("for"),
        "for i in range(10):"
    );
    assert_eq!(
        expand_with_array_prefix_snippets("main"),
        "if __name__ == '__main__':"
    );

    // #1641: JSX/TSX/JSONC scopes match positive files and stay out of others.
    assert_eq!(tab_after("App.jsx", "rfc"), "function () {}");
    assert_eq!(tab_after("tsconfig.jsonc", "key"), "\"\": ");
    assert_eq!(tab_after("App.tsx", "tfc"), "const : FC = () => null");
    assert_eq!(tab_after("App.jsx", "clg"), "console.log()");
    assert!(!tab_after("app.js", "rfc").contains("function"));
    assert!(!tab_after("App.jsx", "ifm").contains("__main__"));
}

/// #914: end-to-end snippet expansion with `$TM_FILENAME` and repeated `$1`
/// mirrors typing, Backspace, and paste across both occurrences, and Tab / Esc
/// collapses the mirror carets cleanly.
#[test]
fn snippet_with_variables_and_repeated_stop_mirrors_end_to_end() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "t.py", "");
    app.snippets = crate::snippets::SnippetSet::from_json(
        r#"{ "Mirror": { "prefix": "mirror", "body": "${1:x} = ${1:x} + 1  # $TM_FILENAME", "scope": "python" } }"#,
    );
    for c in "mirror".chars() {
        app.handle_key(key(KeyCode::Char(c), KeyModifiers::NONE))
            .unwrap();
    }
    app.handle_key(key(KeyCode::Tab, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.lines[0], "x = x + 1  # t.py");
    assert!(app.editor.snippet_active());
    assert!(app.editor.has_multi_cursor());

    // Type `countx`, then Backspace the `x` — both occurrences mirror live.
    for c in "countx".chars() {
        app.handle_key(key(KeyCode::Char(c), KeyModifiers::NONE))
            .unwrap();
    }
    app.handle_key(key(KeyCode::Backspace, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.lines[0], "count = count + 1  # t.py");

    // Tab advances to the implicit `$0` at the end and collapses mirror carets.
    app.handle_key(key(KeyCode::Tab, KeyModifiers::NONE))
        .unwrap();
    assert!(!app.editor.snippet_active());
    assert!(!app.editor.has_multi_cursor());
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (0, 25));

    app.editor.lines = vec![String::new()];
    (app.editor.cursor_row, app.editor.cursor_col) = (0, 0);
    app.expand_snippet("$1 = $1 + 1", 0);
    app.handle_paste("stock");
    assert_eq!(app.editor.lines[0], "stock = stock + 1");
    app.handle_key(key(KeyCode::Tab, KeyModifiers::NONE))
        .unwrap();
    assert!(!app.editor.has_multi_cursor());

    // Esc mid-snippet cancels the session and collapses the mirror carets too.
    app.editor.lines = vec![String::new()];
    (app.editor.cursor_row, app.editor.cursor_col) = (0, 0);
    for c in "mirror".chars() {
        app.handle_key(key(KeyCode::Char(c), KeyModifiers::NONE))
            .unwrap();
    }
    app.handle_key(key(KeyCode::Tab, KeyModifiers::NONE))
        .unwrap();
    assert!(app.editor.has_multi_cursor());
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(!app.editor.snippet_active());
    assert!(!app.editor.has_multi_cursor());
}

/// #1484: repo snippets load from `.vscode/*.code-snippets` and
/// `.croft/snippets.json`, respect language scope and folder rules, and reload
/// when the workspace root changes.
#[test]
fn project_snippets_load_from_vscode_and_croft_respecting_scope() {
    let vs = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(vs.path().join(".vscode")).unwrap();
    std::fs::write(
        vs.path().join(".vscode/team.code-snippets"),
        TEAM_SNIPPETS_1484,
    )
    .unwrap();
    assert_eq!(
        expand_in_project_1484(vs.path(), "app.py", "tlog"),
        "log = get_logger(__name__)"
    );
    assert_eq!(
        expand_in_project_1484(vs.path(), "main.rs", "tlog").trim_end(),
        "tlog"
    );

    let cr = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(cr.path().join(".croft")).unwrap();
    std::fs::write(cr.path().join(".croft/snippets.json"), TEAM_SNIPPETS_1484).unwrap();
    assert_eq!(
        expand_in_project_1484(cr.path(), "app.py", "tlog"),
        "log = get_logger(__name__)"
    );

    // Wrong folder or wrong extension are ignored.
    let other = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(other.path().join(".vscode")).unwrap();
    std::fs::write(other.path().join("team.code-snippets"), TEAM_SNIPPETS_1484).unwrap();
    std::fs::write(other.path().join(".vscode/team.json"), TEAM_SNIPPETS_1484).unwrap();
    assert_eq!(
        expand_in_project_1484(other.path(), "app.py", "tlog").trim_end(),
        "tlog"
    );

    // Re-rooting swaps old project snippets for the new root's snippets.
    let new = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(new.path().join(".croft")).unwrap();
    std::fs::write(
        new.path().join(".croft/snippets.json"),
        TEAM_SNIPPETS_1484.replace("tlog", "nlog"),
    )
    .unwrap();
    let mut app = App::new(vs.path().to_path_buf()).unwrap();
    app.change_workspace_root(new.path().to_path_buf());
    app.settle_workspace_load();
    let f = new.path().join("app.py");
    std::fs::write(&f, "").unwrap();
    app.editor.open(&f).unwrap();
    app.editor.insert_str("tlog");
    app.handle_editor_tab();
    assert_eq!(app.editor.lines[0].trim_end(), "tlog");
    let g = new.path().join("b.py");
    std::fs::write(&g, "").unwrap();
    app.editor.open(&g).unwrap();
    app.editor.insert_str("nlog");
    app.handle_editor_tab();
    assert_eq!(app.editor.lines[0], "log = get_logger(__name__)");
}

/// #1484: the config watch picks up `.vscode/*.code-snippets` and
/// `.croft/snippets.json` created while running, stays quiet on the next tick,
/// and ignores unrelated `.vscode/settings.json` edits.
#[test]
fn project_snippets_config_watch_reloads_only_on_snippet_changes() {
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("app.py");
    std::fs::write(&f, "").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.config_watch = crate::config_sync::ConfigWatch::new(Vec::new());
    app.watch_project_snippets();
    app.editor.open(&f).unwrap();
    std::fs::create_dir_all(tmp.path().join(".vscode")).unwrap();
    std::fs::write(
        tmp.path().join(".vscode/team.code-snippets"),
        TEAM_SNIPPETS_1484,
    )
    .unwrap();
    let t0 = std::time::Instant::now();
    assert!(app.tick_config_watch_at(t0 + crate::config_sync::ConfigWatch::INTERVAL * 2));
    assert_eq!(app.status, "Project snippets reloaded");
    app.editor.insert_str("tlog");
    app.handle_editor_tab();
    assert_eq!(app.editor.lines[0], "log = get_logger(__name__)");
    assert!(!app.tick_config_watch_at(t0 + crate::config_sync::ConfigWatch::INTERVAL * 4));

    // `.croft/snippets.json` created later is picked up too.
    let tmp2 = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp2.path().to_path_buf()).unwrap();
    app.config_watch = crate::config_sync::ConfigWatch::new(Vec::new());
    app.watch_project_snippets();
    std::fs::create_dir_all(tmp2.path().join(".croft")).unwrap();
    std::fs::write(tmp2.path().join(".croft/snippets.json"), TEAM_SNIPPETS_1484).unwrap();
    let t0 = std::time::Instant::now();
    assert!(app.tick_config_watch_at(t0 + crate::config_sync::ConfigWatch::INTERVAL * 2));
    assert_eq!(app.status, "Project snippets reloaded");

    // Negative: saving `.vscode/settings.json` does not announce snippets.
    let tmp3 = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp3.path().join(".vscode")).unwrap();
    let mut app = App::new(tmp3.path().to_path_buf()).unwrap();
    app.config_watch = crate::config_sync::ConfigWatch::new(Vec::new());
    app.watch_project_snippets();
    app.status = String::from("Ready");
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(tmp3.path().join(".vscode/settings.json"), "{}").unwrap();
    let t0 = std::time::Instant::now();
    app.tick_config_watch_at(t0 + crate::config_sync::ConfigWatch::INTERVAL * 2);
    assert_eq!(app.status, "Ready");
}

/// #933: where the host clipboard can't be read (Linux with no wl-paste,
/// xclip or xsel, as over SSH), Ctrl+V pastes what croft itself last
/// copied. Before, a copy went out by OSC 52 only and Ctrl+V found nothing.
#[test]
fn ctrl_v_pastes_croft_s_own_copy_where_the_host_clipboard_cant_be_read() {
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("c.py");
    std::fs::write(&f, "one\ntwo").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&f).unwrap();
    app.focus = Pane::Editor;
    app.clipboard_reader = || None;
    let ctrl_v = key(KeyCode::Char('v'), KeyModifiers::CONTROL);
    // Negative: nothing copied yet, so nothing to paste, and it says so.
    app.handle_key(ctrl_v).unwrap();
    assert_eq!(app.editor.lines, ["one", "two"]);
    assert!(app.status.contains("read failed"), "{}", app.status);
    app.handle_key(key(KeyCode::End, KeyModifiers::SHIFT))
        .unwrap();
    assert_eq!(app.editor.selection_text(), "one", "precondition");
    app.handle_key(key(KeyCode::Char('c'), KeyModifiers::CONTROL))
        .unwrap();
    app.editor.clear_selection();
    app.editor.cursor_row = 1;
    app.editor.cursor_col = 3;
    app.handle_key(ctrl_v).unwrap();
    assert_eq!(app.editor.lines, ["one", "twoone"]);
}

/// Negative: with the editor focused, Ctrl+Z is still undo and never the
/// jump.
#[test]
fn ctrl_z_in_the_editor_still_undoes_and_opens_no_jump() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("a.txt");
    std::fs::write(&file, "one\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.open_at(&file, 0, 0).unwrap();
    app.focus = Pane::Editor;
    app.editor.cursor_col = 3;
    app.editor.insert_char('!');
    assert_eq!(app.editor.lines[0], "one!");
    app.handle_key(key(KeyCode::Char('z'), KeyModifiers::CONTROL))
        .unwrap();
    assert!(app.zoxide_jump.is_none());
    assert_eq!(app.editor.lines[0], "one", "Ctrl+Z undid the edit");
}

/// Scratch buffer paths anchor safely under the workspace root, and
/// `relative_clipboard_text` relativizes inside the root while staying absolute outside.
#[test]
fn workspace_path_helpers_relativize_and_sanitize() {
    use std::path::Path;
    let tmp = tempfile::tempdir().unwrap();
    let app = App::new(tmp.path().to_path_buf()).unwrap();
    assert_eq!(
        app.scratch_buffer_path("Web: a/b.md"),
        tmp.path().join("Web: a-b.md")
    );
    assert_eq!(
        relative_clipboard_text(Path::new("/ws/src/a.rs"), Path::new("/ws")),
        "src/a.rs"
    );
    assert_eq!(
        relative_clipboard_text(Path::new("/other/a.rs"), Path::new("/ws")),
        "/other/a.rs"
    );
    assert_eq!(
        relative_clipboard_text(Path::new("/ws"), Path::new("/ws")),
        "."
    );
}

// --- #1218: a multi-line paste keeps its shape under the caret ----------------

fn shop_app(tmp: &std::path::Path) -> App {
    let mut app = app_with_open_file(
        tmp,
        "shop.py",
        "class Shop:\n    def total(self, items):\n        if items:\n            n = 0\n            \n        return 0\n",
    );
    app.focus_pane(Pane::Editor);
    app.editor.cursor_row = 4;
    app.editor.cursor_col = 12;
    app
}

/// #1218: bracketed multi-line paste reindents nested blocks under the caret,
/// unless `paste_reindent` is turned off.
#[test]
fn bracketed_paste_reindents_nested_block_unless_disabled() {
    let tmp = tempfile::tempdir().unwrap();
    let snippet = "for x in items:\n    if x:\n        print(x)";
    let mut app = shop_app(tmp.path());
    app.handle_paste(snippet);
    assert_eq!(
        &app.editor.lines[4..7],
        &[
            "            for x in items:",
            "                if x:",
            "                    print(x)",
        ]
    );

    let mut app = shop_app(tmp.path());
    app.paste_reindent = false;
    app.handle_paste(snippet);
    assert_eq!(app.editor.lines[5], "    if x:");
}

/// #1274: single-line and bracketed-mode terminal pastes go straight in, while
/// unbracketed multi-line pastes prompt with line count, support Esc cancel,
/// and support collapsing to one line via `l`.
#[test]
fn terminal_multiline_paste_confirmation_flows() {
    // Single-line and bracketed-paste mode bypass the prompt.
    let (mut app, _tmp) = plain_paste_app();
    app.handle_paste("echo one-line");
    assert_eq!(pasted(&app), "echo one-line");
    app.terminals[0].feed_bytes_for_test(b"\x1b[?2004h");
    app.handle_paste(TWO_LINES);
    assert!(app.pending_terminal_paste.is_none());
    assert!(
        pasted(&app).ends_with(&format!("\x1b[200~{TWO_LINES}\x1b[201~")),
        "{:?}",
        pasted(&app)
    );

    // Unbracketed multi-line paste shows line count, and Esc cancels cleanly.
    let (mut app, _tmp) = plain_paste_app();
    app.handle_paste(TWO_LINES);
    let backend = ratatui::backend::TestBackend::new(120, 40);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let screen: String = term
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(screen.contains("PASTE 2 LINES"), "{screen}");
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(pasted(&app), "");
    assert!(app.pending_terminal_paste.is_none());
    app.handle_key(key(KeyCode::Char('l'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(pasted(&app), "l");

    // Pressing `l` at the prompt flattens the paste onto one line.
    let (mut app, _tmp) = plain_paste_app();
    app.handle_paste("echo a\r\n  echo b\r\n\r\n");
    app.handle_key(key(KeyCode::Char('l'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(pasted(&app), "echo a   echo b");
}

/// #1274: while a terminal paste confirmation is pending, re-entrant pastes are
/// refused without displacing the first paste, and once resolved clicks and
/// pastes resume normally.
#[test]
fn terminal_pending_paste_blocks_reentrant_pastes_until_resolved() {
    let (mut app, _tmp) = plain_paste_app();
    app.handle_paste(TWO_LINES);
    app.handle_paste("rm -rf build\nls\n");
    app.handle_paste("echo sneaked");
    assert_eq!(pasted(&app), "", "nothing reaches the shell");
    assert_eq!(app.status, "Resolve the pending paste before pasting again");
    assert_eq!(
        app.pending_terminal_paste.as_deref(),
        Some(TWO_LINES.as_bytes()),
        "the first paste is the one still asked about"
    );
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(pasted(&app), TWO_LINES);

    // Once resolved on a multi-pane layout, pastes and rail clicks work again.
    let (mut app, _tmp) = two_pane_paste_app();
    app.handle_paste(TWO_LINES);
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    app.handle_paste("echo again");
    assert_eq!(pasted(&app), "echo again");
    let other = app.panel_hits.rail_rows[1];
    left_click(&mut app, other.x + 1, other.y);
    assert_eq!(app.active_terminal, 1);
}

#[test]
fn a_multi_line_validated_range_falls_back_to_the_word_prompt() {
    // The server may validate a span crossing lines; there is no single-line
    // text to pre-fill from, so the word-under-cursor fallback takes over
    // rather than opening a prompt with an empty buffer.
    use crate::lsp::manager::PrepareRenameResult;
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("lib.rs");
    std::fs::write(&path, "fn main() {\n    let value = 1;\n}\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&path).unwrap();
    app.focus_pane(Pane::Editor);
    app.editor.cursor_row = 1;
    app.editor.cursor_col = 9; // inside `value`
    app.prepare_rename_request = Some(CaretRequest {
        id: 4,
        at: CaretSpot {
            path: path.clone(),
            row: 1,
            col: 9,
            seq: app.editor.edit_seq,
        },
    });
    assert!(app.apply_prepare_rename_verdict(PrepareRenameResult {
        request_id: 4,
        unsupported: false,
        error: None,
        target: Some(((1, 8, 2, 4), None)),
    }));
    assert_eq!(
        app.prompt.as_ref().expect("fallback prompt opened").buffer,
        "value",
        "a cross-line range yields no pre-fill text, so the fallback runs"
    );
}

/// Moving the caret or editing is a new position, asked once more; a
/// non-empty answer there still installs its ranges.
#[test]
fn a_moved_caret_or_an_edit_asks_once_more_and_ranges_still_install() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = linked_ts_app(tmp.path());
    app.tick_linked_editing();
    assert!(linked_wake(&mut app).is_some());

    app.editor.cursor_col = 8;
    app.tick_linked_editing();
    let moved: Vec<u64> = (0..20).filter_map(|_| linked_wake(&mut app)).collect();
    assert_eq!(
        moved.len(),
        1,
        "the moved caret asks exactly once: {moved:?}"
    );

    app.handle_key(key(KeyCode::Char('x'), KeyModifiers::NONE))
        .unwrap();
    app.tick_linked_editing();
    let id = linked_tick_only(&mut app).expect("an edit asks again");
    answer_linked(&app, id, vec![(1, 0, 1, 7), (1, 9, 1, 16)]);
    app.drain_lsp_linked_editing();
    assert!(app.editor.has_linked_ranges(), "a real answer installs");
    let more: Vec<u64> = (0..20).filter_map(|_| linked_wake(&mut app)).collect();
    assert!(
        more.is_empty(),
        "inside the installed set nothing is asked: {more:?}"
    );
}

#[test]
fn editing_drops_stale_document_links() {
    use crate::lsp::manager::DocumentLinkItem;
    // Link ranges are measured against the text the server saw; an edit
    // shifts them, so a Ctrl+click would otherwise follow the wrong span
    // until the next batch lands.
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("a.rs");
    std::fs::write(&path, "// link here\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&path).unwrap();
    app.focus_pane(Pane::Editor);
    app.editor.apply_document_links(
        path.clone(),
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
        Some("https://example.com"),
        "the link is live before the edit"
    );
    app.editor.cursor_row = 0;
    app.editor.cursor_col = 0;
    app.editor.insert_char('x');
    assert_eq!(
        app.editor.document_link_at(0, 5),
        None,
        "the edit dropped the stale ranges"
    );
}

/// #257 round-3 review finding: a step that runs out of budget must leave
/// the user where they are. Marking the count partial and then clearing the
/// active match left the bar reading "1+ matches" with nothing highlighted
/// and no way back to the match they were on.
#[test]
fn a_step_that_runs_out_of_reach_keeps_the_match_it_already_had() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("far.log");
    // One match at the very top, then far more filler than a sweep may read,
    // so stepping forward from it exhausts the budget without finding another.
    let mut body = String::from("\u{1b}[31mERROR\u{1b}[0m first and only\n");
    let filler = "quiet line with nothing of interest ".repeat(4);
    for _ in 0..(crate::log_view::FIND_SCAN_BYTES / filler.len() + 3000) {
        body.push_str(&filler);
        body.push('\n');
    }
    std::fs::write(&p, &body).unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.focus_pane(Pane::Editor);
    app.editor.open(&p).unwrap();
    assert!(app.editor.log.is_some());

    app.handle_key(key(KeyCode::Char('f'), KeyModifiers::SUPER))
        .unwrap();
    for ch in "ERROR".chars() {
        app.handle_key(key(KeyCode::Char(ch), KeyModifiers::NONE))
            .unwrap();
    }
    assert_eq!(
        app.editor.active_search_match.map(|(r, _, _)| r),
        Some(0),
        "typing lands on the only match"
    );

    // Enter steps forward, runs out of budget, and finds nothing more.
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(
        app.editor.active_search_match.map(|(r, _, _)| r),
        Some(0),
        "an out-of-reach step must leave the highlight where it was, not \
         clear it and leave the user with a count and nothing to look at"
    );
    assert!(
        app.editor_find
            .as_ref()
            .is_some_and(|s| s.count_truncated()),
        "and the bar must say the search did not cover the whole file"
    );
}

/// #404 review: a wide character whose first half lands on the body's last
/// cell does not fit whole, and `set_stringn` drops it entirely. The
/// selection band must not colour that cell, or the annotator paints where
/// the painter deliberately put nothing, the same disagreement the cell map
/// exists to close, at the boundary.
#[test]
fn a_wide_character_clipped_at_the_right_edge_gets_no_selection_band() {
    use ratatui::layout::Rect;
    use ratatui::widgets::Widget;

    let tmp = tempfile::tempdir().unwrap();
    let area = Rect {
        x: 0,
        y: 0,
        width: 40,
        height: 8,
    };
    // Learn the body width from a probe render, so the fixture puts the
    // wide character exactly on the last cell whatever the chrome costs.
    let probe = tmp.path().join("probe.log");
    std::fs::write(&probe, "\u{1b}[31mx\u{1b}[0m\n").unwrap();
    let mut e = crate::widgets::editor::Editor::new();
    e.open(&probe).unwrap();
    let mut buf = ratatui::buffer::Buffer::empty(area);
    (&mut e).render(area, &mut buf);
    let width = e.log.as_ref().unwrap().last_body.width as usize;
    assert!(width > 2);

    let p = tmp.path().join("edge.log");
    let text = format!("{}\u{4e2d}", "x".repeat(width - 1));
    std::fs::write(&p, format!("\u{1b}[31m{text}\u{1b}[0m\n")).unwrap();
    let mut e = crate::widgets::editor::Editor::new();
    e.open(&p).unwrap();
    let chars = text.chars().count();
    e.log.as_mut().unwrap().selection = Some(((0, 0), (0, chars)));
    let mut buf = ratatui::buffer::Buffer::empty(area);
    (&mut e).render(area, &mut buf);
    let body = e.log.as_ref().unwrap().last_body;
    let last = body.x + body.width - 1;
    let selected_bg = crate::theme::Theme::BLACK.selection();
    assert_eq!(
        buf[(last, body.y)].symbol(),
        " ",
        "the painter drops a wide character that does not fit whole"
    );
    assert_ne!(
        buf[(last, body.y)].style().bg,
        Some(selected_bg),
        "so the band must not colour the cell it left blank"
    );
    assert_eq!(
        buf[(last - 1, body.y)].style().bg,
        Some(selected_bg),
        "while the character before it is selected as usual"
    );
}

/// #369: a mirrored tab undoes as far as the tab that was typed in.
///
/// A typing burst is one undo step where it was typed, so it is one step in
/// the file's tab too, and a selection away from the edit survives it.
#[test]
fn a_mirrored_typing_burst_is_one_undo_step_and_keeps_a_distant_selection() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _) = app_with_symbol_tab_on_b(&tmp);
    app.sync_symbol_views();
    let before = app.editor.lines.clone();
    let mut sel = crate::widgets::editor::EditorSelection::new(0, 0);
    sel.head = (0, 4);
    app.editor.editors[0].selection = Some(sel);

    app.editor.cursor_row = 4;
    app.editor.cursor_col = 5;
    for c in ['a', 'b', 'c'] {
        app.handle_key(key(KeyCode::Char(c), KeyModifiers::NONE))
            .unwrap();
    }
    assert_eq!(app.editor.editors[0].lines[4], "    2abc");
    assert_eq!(
        app.editor.editors[0].selection,
        Some(sel),
        "a selection clear of the edit is kept"
    );
    assert!(app.editor.editors[0].undo());
    assert!(app.editor.editors[1].undo());
    assert_eq!(app.editor.editors[1].lines, before);
    assert_eq!(
        app.editor.editors[0].lines, before,
        "one undo takes back the whole burst in the file's tab too"
    );
}

#[test]
fn a_rewrite_that_only_changes_bytes_still_refreshes_the_byte_facts() {
    // A switch back from CRLF changes no line text, so the rows come back
    // identical -- but `right_crlf` and the "bytes differ, lines equal"
    // banner feed the hunk patch and the header. The
    // same-content skip must see those facts as content, or stage/revert
    // would build a patch from bytes no longer on disk.
    let (tmp, f) = repo_with_seed("a\nb\n");
    let root = tmp.path().to_path_buf();
    let mut app = App::new(root.clone()).unwrap();
    std::fs::write(&f, "a\r\nb\r\n").unwrap();
    app.editor
        .open_head_diff_with_text(
            std::path::PathBuf::from("seed.txt (HEAD)"),
            "a\nb\n",
            &f,
            true,
        )
        .unwrap();
    app.tag_open_diff(crate::widgets::diff::DiffSource::HeadVsWorking {
        root: root.clone(),
        rel: String::from("seed.txt"),
    });
    let d = app.editor.diff.as_ref().unwrap();
    assert!(
        d.right_crlf.iter().all(|&cr| cr) && d.bytes_differ_but_lines_equal,
        "precondition: {d:?}"
    );

    rewrite_later(&f, "a\nb\n");
    assert!(
        app.refresh_open_diff_views(false, &[], &no_paths()),
        "the byte-only rewrite counts as a change"
    );
    let d = app.editor.diff.as_ref().unwrap();
    assert!(
        !d.right_crlf.iter().any(|&cr| cr),
        "the working side is LF again"
    );
    assert!(
        !d.bytes_differ_but_lines_equal,
        "and the banner's fact is cleared"
    );
    assert!(
        !app.refresh_open_diff_views(false, &[], &no_paths()),
        "and it is not rebuilt again"
    );
}

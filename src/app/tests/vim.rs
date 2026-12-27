//! Vim-style modal editing.

use super::*;

/// #862: ex `:line` jumps to a 1-based line, while `:q`/`:qa` prompt on
/// unsaved changes and `:q!`/`:qa!` discard without asking.
#[test]
fn vim_ex_commands_goto_and_quit_prompting() {
    let (mut app, _t) = vim_app("l1\nl2\nl3\nl4");
    type_char(&mut app, ':');
    type_char(&mut app, '3');
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.cursor_row, 2, ":3 jumps to line 3");

    let (mut app, tmp) = vim_app("one\n");
    let f = tmp.path().join("buf.txt");
    app.editor.lines[0] = String::from("edited");
    app.editor.dirty = true;
    app.vim_run_ex("qa");
    assert!(!app.quit);
    assert_eq!(app.pending_unsaved, Some(UnsavedExit::Quit));
    app.cancel_unsaved();
    app.vim_run_ex("q");
    assert!(matches!(
        app.pending_unsaved,
        Some(UnsavedExit::CloseTab { .. })
    ));
    app.cancel_unsaved();
    app.vim_run_ex("qa!");
    assert!(app.quit, ":qa! quits without asking");
    app.quit = false;
    app.vim_run_ex("q!");
    assert_eq!(app.pending_unsaved, None);
    assert_eq!(app.editor.path, None, ":q! closed the tab");
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "one\n");
}

/// Normal-mode vertical/end motions, sticky column across short lines, and
/// unmapped keys and repeat (`.`, #934).
#[test]
fn vim_normal_motions_and_unmapped_keys() {
    // j and k stop at the first and last line without moving along it.
    let (_tmp, mut app) = app_with_run_script();
    app.vim.enabled = true;
    let last = app.editor.lines.len() - 1;
    app.editor.cursor_row = last;
    app.editor.cursor_col = 1;
    type_char(&mut app, 'j');
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (last, 1));
    app.editor.cursor_row = 0;
    app.editor.cursor_col = 3;
    type_char(&mut app, 'k');
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (0, 3));

    // G and gg jump between document ends.
    let (mut app, _t) = vim_app("one\ntwo\nthree");
    app.handle_key(key(KeyCode::Char('G'), KeyModifiers::SHIFT))
        .unwrap();
    assert_eq!(app.editor.cursor_row, 2);
    type_keys(&mut app, "gg");
    assert_eq!(app.editor.cursor_row, 0);

    // j/k carry the target column across short lines; horizontal `l` clears it.
    let long = "abcdefghijklmnopqrstuvwxyz";
    let mut app = editor_app_with_lines(&[long, "abc", long]);
    app.vim.enabled = true;
    app.editor.cursor_col = 20;
    // Normal mode stops on the last character of the short line (#1041).
    type_char(&mut app, 'j');
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (1, 2));
    type_char(&mut app, 'j');
    assert_eq!(
        (app.editor.cursor_row, app.editor.cursor_col),
        (2, 20),
        "Vim j must keep the carried column across a short line"
    );
    type_char(&mut app, 'k');
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (1, 2));
    type_char(&mut app, 'k');
    assert_eq!(
        (app.editor.cursor_row, app.editor.cursor_col),
        (0, 20),
        "Vim k must keep the carried column across a short line"
    );
    type_char(&mut app, 'j');
    type_char(&mut app, 'l');
    type_char(&mut app, 'j');
    assert_eq!(
        (app.editor.cursor_row, app.editor.cursor_col),
        (2, 2),
        "horizontal Vim motion must drop the carried column"
    );

    // Unmapped letters report an error and leave the last change intact.
    let (mut app, _t) = vim_app("a\nb\nc");
    type_char(&mut app, 'z');
    assert_eq!(app.editor.lines, ["a", "b", "c"]);
    assert!(app.status.contains("not supported"));
    type_keys(&mut app, "dd.");
    assert_eq!(app.editor.lines, ["c"]);
}

/// #1041: in Normal and Visual mode the cursor never lands past the last
/// character (`len - 1`, or `0` on an empty line), `$` keeps a sticky
/// end-of-line goal across `j`/`k`, and operators preserve inclusive `$`
/// (`d$`/`c$`/`y$`) and exclusive `0`/`^` (`$d0`, `$d^`).
#[test]
fn vim_normal_mode_eol_clamp_and_sticky_dollar() {
    let fixture =
        "def compute_total(items, tax_rate=0.2):\n    total = sum(items)\n    return total\n";

    // `$` and `50l` land on the last char (`:` at col 38), never col 39.
    {
        let (mut app, _t) = vim_app(fixture);
        type_char(&mut app, '$');
        assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (0, 38));
        type_char(&mut app, '0');
        type_keys(&mut app, "50l");
        assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (0, 38));
    }

    // `$x` deletes `:` and clamps onto `)`; a second `x` deletes `)`.
    {
        let (mut app, _t) = vim_app(fixture);
        type_keys(&mut app, "$x");
        assert_eq!(
            app.editor.lines[0],
            "def compute_total(items, tax_rate=0.2)"
        );
        assert_eq!(app.editor.cursor_col, 37);
        type_char(&mut app, 'x');
        assert_eq!(app.editor.lines[0], "def compute_total(items, tax_rate=0.2");
        assert_eq!(app.editor.cursor_col, 36);
    }

    // `j$d0` keeps `)`, `j$d^` keeps `    )` (0 and ^ are exclusive).
    {
        let (mut app, _t) = vim_app(fixture);
        type_keys(&mut app, "j$d0");
        assert_eq!(app.editor.lines[1], ")");
    }
    {
        let (mut app, _t) = vim_app(fixture);
        type_keys(&mut app, "j$d^");
        assert_eq!(app.editor.lines[1], "    )");
    }

    // `j$bdw` deletes `items` and keeps `)` without joining line 3.
    {
        let (mut app, _t) = vim_app(fixture);
        type_keys(&mut app, "j$bdw");
        assert_eq!(app.editor.lines[1], "    total = sum()");
        assert_eq!(app.editor.lines[2], "    return total");
    }

    // `2G$k` and `$` across shorter/empty lines preserve sticky EOL.
    {
        let (mut app, _t) = vim_app(
            "def compute_total(items, tax_rate=0.2):\n    total = sum(items)\n\nshort\na longer bottom line!!",
        );
        type_keys(&mut app, "2G$k");
        assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (0, 38));
        type_keys(&mut app, "jjjj");
        assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (4, 21));
        type_keys(&mut app, "kj");
        assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (4, 21));
        // A horizontal motion clears the sticky EOL goal.
        type_keys(&mut app, "khj");
        assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (4, 3));
    }
}

#[test]
fn vim_inclusive_operators_at_end_of_line() {
    // `d$`, `c$`, `dl` on the last char, and `v$d` stay inclusive/complete.
    {
        let (mut app, _t) = vim_app("hello world");
        type_keys(&mut app, "wd$");
        assert_eq!(app.editor.lines, vec!["hello "]);
        assert_eq!(app.editor.cursor_col, 5);
    }
    {
        let (mut app, _t) = vim_app("hello world");
        type_keys(&mut app, "wc$rust");
        app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
            .unwrap();
        assert_eq!(app.editor.lines, vec!["hello rust"]);
        assert_eq!(app.editor.cursor_col, 9);
    }
    {
        let (mut app, _t) = vim_app("abc");
        type_keys(&mut app, "$dl");
        assert_eq!(app.editor.lines, vec!["ab"]);
        assert_eq!(app.editor.cursor_col, 1);
    }
    {
        let (mut app, _t) = vim_app("hello");
        type_keys(&mut app, "0v$");
        assert_eq!(app.editor.cursor_col, 4, "cursor lands on 'o', not past it");
        assert_eq!(
            app.editor.selection_text(),
            "hello",
            "0v$ highlights the entire line inclusively"
        );
        type_char(&mut app, 'd');
        assert_eq!(app.editor.lines, vec![""]);
        assert_eq!(app.editor.cursor_col, 0);
    }
    {
        let (mut app, _t) = vim_app("hello");
        type_keys(&mut app, "$v0");
        assert_eq!(app.editor.cursor_col, 0);
        assert_eq!(
            app.editor.selection_text(),
            "hello",
            "$v0 highlights the entire line inclusively"
        );
    }
    {
        let (mut app, _t) = vim_app("abc");
        type_keys(&mut app, "v$d");
        assert_eq!(app.editor.lines, vec![""]);
        assert_eq!(app.editor.cursor_col, 0);
    }
}

#[test]
fn vim_eol_preserves_grapheme_clusters() {
    // Multi-code-point trailing grapheme clusters (`cafe\u{0301}`, emoji with
    // skin tone) are never split by Normal-mode EOL clamping, `$`, `i`/`a`,
    // `x`, `d$`, `dl`, or `v$d` (#1041).
    {
        let (mut app, _t) = vim_app("cafe\u{0301}");
        app.toggle_vim_mode();
        app.editor.cursor_col = app.editor.lines[0].chars().count();
        app.toggle_vim_mode();
        assert_eq!(app.editor.cursor_col, 3);
        type_keys(&mut app, "iX");
        app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
            .unwrap();
        assert_eq!(app.editor.lines[0], "cafXe\u{0301}");
    }
    {
        let (mut app, _t) = vim_app("cafe\u{0301}");
        type_keys(&mut app, "$aX");
        app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
            .unwrap();
        assert_eq!(app.editor.lines[0], "cafe\u{0301}X");
    }
    {
        let (mut app, _t) = vim_app("cafe\u{0301}");
        type_keys(&mut app, "$x");
        assert_eq!(app.editor.lines[0], "caf");
        assert_eq!(app.editor.cursor_col, 2);
    }
    {
        let (mut app, _t) = vim_app("a\u{1f44d}\u{1f3fd}");
        type_keys(&mut app, "$");
        assert_eq!(app.editor.cursor_col, 1);
        type_keys(&mut app, "d$");
        assert_eq!(app.editor.lines[0], "a");
        assert_eq!(app.editor.cursor_col, 0);
    }
    {
        let (mut app, _t) = vim_app("cafe\u{0301}");
        type_keys(&mut app, "v$d");
        assert_eq!(app.editor.lines[0], "");
        assert_eq!(app.editor.cursor_col, 0);
    }
}

/// #1041 review: `p` after `$` puts the text after the whole last cluster,
/// so a trailing `e` + combining accent stays one letter.
#[test]
fn vim_put_after_dollar_keeps_a_trailing_cluster_whole() {
    let (mut app, _t) = vim_app("cafe\u{0301}");
    app.clipboard_reader = || Some(String::from("X"));
    type_keys(&mut app, "$p");
    assert_eq!(app.editor.lines[0], "cafe\u{0301}X");

    let (mut app, _t) = vim_app("abc");
    app.clipboard_reader = || Some(String::from("X"));
    type_keys(&mut app, "$p");
    assert_eq!(app.editor.lines[0], "abcX");
    type_keys(&mut app, "0p");
    assert_eq!(app.editor.lines[0], "aXbcX");
}

/// #1041 review: a count far past what the line or buffer holds ends with
/// the line or buffer, instead of spinning through the rest of the count
/// and freezing the editor.
#[test]
fn vim_huge_counts_stop_at_the_end_of_the_line_or_buffer() {
    let (mut app, _t) = vim_app("abc\nnext");
    app.clipboard_reader = || None;
    type_keys(&mut app, "999999999999x");
    assert_eq!(app.editor.lines, vec!["", "next"]);
    assert_eq!(app.editor.cursor_col, 0);
    type_keys(&mut app, "jp");
    assert_eq!(app.editor.lines[1], "nabcext", "x copied what it deleted");

    // Counted `x` steps by cluster: `2x` takes the accented `e` whole.
    let (mut app, _t) = vim_app("e\u{0301}bc");
    type_keys(&mut app, "2x");
    assert_eq!(app.editor.lines[0], "c");

    let (mut app, _t) = vim_app("one line");
    type_keys(&mut app, "999999999999$");
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (0, 7));

    // A count within reach still moves down that many lines first.
    let (mut app, _t) = vim_app("ab\ncdef\ngh");
    type_keys(&mut app, "2$");
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (1, 3));
    type_keys(&mut app, "gg5$");
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (2, 1));
}

/// #1041 review: counted `x` deletes exactly the text it copies, in one
/// undo step. On `🇦x🇧🇨`, `l2x` takes `x` and the flag `🇧🇨`. Deleting
/// one cluster at a time paired `🇦` with `🇧` once `x` was gone, so the
/// second step took only `🇧`, leaving `🇦🇨` while the copy held `x🇧🇨`.
#[test]
fn vim_counted_x_deletes_exactly_what_it_copies() {
    let line = "\u{1f1e6}x\u{1f1e7}\u{1f1e8}";
    let (mut app, _t) = vim_app(line);
    type_keys(&mut app, "l2x");
    assert_eq!(
        crate::clipboard::last_copy().as_deref(),
        Some("x\u{1f1e7}\u{1f1e8}")
    );
    assert_eq!(app.editor.lines[0], "\u{1f1e6}");
    assert_eq!(app.editor.cursor_col, 0);
    type_char(&mut app, 'u');
    assert_eq!(app.editor.lines[0], line, "one undo step restores it all");

    // Plain text too: `3x` is one undo step, not one per character.
    let (mut app, _t) = vim_app("abcdef");
    type_keys(&mut app, "l3xu");
    assert_eq!(app.editor.lines[0], "abcdef");
}

/// #1041 review: counted `l` and `h` on a long line of multi-code-point
/// clusters land on cluster starts and walk the line once, not once per
/// step.
#[test]
fn vim_counted_h_and_l_cross_long_unicode_lines() {
    let line = "e\u{0301}".repeat(100_000);
    let (mut app, _t) = vim_app(&line);
    type_keys(&mut app, "99998l");
    assert_eq!(app.editor.cursor_col, 2 * 99_998);
    type_keys(&mut app, "1000000l");
    assert_eq!(
        app.editor.cursor_col,
        2 * 99_999,
        "stops on the last cluster"
    );
    type_keys(&mut app, "3h");
    assert_eq!(app.editor.cursor_col, 2 * 99_996);
    type_keys(&mut app, "1000000h");
    assert_eq!(app.editor.cursor_col, 0);
}

/// #255: `q<reg>…q` records, `@<reg>`/`@@`/`N@<reg>` replay, and counts
/// before opening or closing `q` are discarded rather than leaking.
#[test]
fn vim_macro_record_replay_and_counts() {
    // Record, replay via `@a`, and repeat via `@@`.
    let (mut app, tmp) = vim_app("one\ntwo\nthree\n");
    app.macros_path = tmp.path().join("macros.json");
    app.editor.cursor_row = 0;
    app.editor.cursor_col = 0;
    type_keys(&mut app, "qa");
    assert_eq!(
        app.macro_recording.as_ref().and_then(|r| r.register),
        Some('a'),
        "qa remembers the target register for the status badge"
    );
    type_keys(&mut app, "IX");
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    type_keys(&mut app, "jq");
    assert!(app.macro_recording.is_none(), "closing q stops recording");
    assert_eq!(app.editor.lines[0], "Xone");
    type_keys(&mut app, "@a");
    assert_eq!(app.editor.lines[1], "Xtwo", "@a replays the register");
    type_keys(&mut app, "@@");
    assert_eq!(app.editor.lines[2], "Xthree", "@@ repeats the last macro");

    // Counted replay `3@z`.
    let (mut app, tmp) = vim_app("a\nb\nc\nd\n");
    app.macros_path = tmp.path().join("macros.json");
    app.editor.cursor_row = 0;
    app.editor.cursor_col = 0;
    type_keys(&mut app, "qzIX");
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    type_keys(&mut app, "jq");
    type_keys(&mut app, "3@z");
    assert_eq!(
        (
            app.editor.lines[1].as_str(),
            app.editor.lines[2].as_str(),
            app.editor.lines[3].as_str()
        ),
        ("Xb", "Xc", "Xd"),
        "3@z ran the macro three times"
    );

    // Counts before opening `q` or closing `q` must be discarded.
    let (mut app, tmp) = vim_app("aaaa\nbbbb\ncccc\ndddd\neeee\n");
    app.macros_path = tmp.path().join("macros.json");
    app.editor.cursor_row = 0;
    app.editor.cursor_col = 0;
    type_keys(&mut app, "3qa");
    type_char(&mut app, 'j');
    assert_eq!(
        app.editor.cursor_row, 1,
        "stale count before qa must not leak into recording"
    );
    type_keys(&mut app, "3q");
    assert!(
        app.macro_recording.is_none(),
        "3q still stops the recording"
    );
    type_char(&mut app, 'j');
    assert_eq!(
        app.editor.cursor_row, 2,
        "discarded count on closing 3q must not leak to the next motion"
    );
}

/// Normal-mode delete operators, counts, motions, and inner-word text objects.
#[test]
fn vim_delete_operators_and_text_objects() {
    let cases: [(&str, &str, &str, &[&str]); 7] = [
        ("dd", "alpha\nbeta\ngamma", "dd", &["beta", "gamma"]),
        ("2dd", "a\nb\nc\nd", "2dd", &["c", "d"]),
        ("x", "hello", "x", &["ello"]),
        ("dw", "foo bar", "dw", &["bar"]),
        ("de", "foo bar", "de", &[" bar"]),
        ("diw", "foo bar baz", "diw", &[" bar baz"]),
        ("wd$", "hello world", "wd$", &["hello "]),
    ];
    for (label, initial, keys, want) in cases {
        let (mut app, _t) = vim_app(initial);
        type_keys(&mut app, keys);
        assert_eq!(app.editor.lines, want, "{label}");
    }
}

/// #934: `cw` on a word changes it up to its end and keeps the blank after
/// it, as Vim's `ce`; on a word's last letter it changes only that letter,
/// a count spans that many words, and on a blank it is still `dw`'s span.
#[test]
fn vim_cw_keeps_the_blank_after_the_word() {
    for (start, keys, want) in [
        (0, "cwONE", "ONE two three"),
        (2, "cwE", "onE two three"),
        (0, "2cwX", "X three"),
        (3, "cwX", "oneXtwo three"),
    ] {
        let (mut app, _t) = vim_app("one two three");
        app.editor.cursor_col = start;
        type_keys(&mut app, keys);
        app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
            .unwrap();
        assert_eq!(app.editor.lines, [want], "{keys} from column {start}");
    }
}

/// #934: a change and its Insert session are one undo step, an edit after
/// `Esc` undoes separately without leaving a stale selection, and `Esc` on
/// another tab closes the original tab's change session too.
#[test]
fn vim_undo_groups_changes_and_closes_on_esc_across_tabs() {
    for keys in ["wciwTWO", "cwONE", "ccNEW", "oNEW", "iA\rB"] {
        let (mut app, _t) = vim_app("one two three\nsecond line");
        for c in keys.chars() {
            let code = if c == '\r' {
                KeyCode::Enter
            } else {
                KeyCode::Char(c)
            };
            app.handle_key(key(code, KeyModifiers::NONE)).unwrap();
        }
        app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
            .unwrap();
        type_char(&mut app, 'u');
        assert_eq!(
            app.editor.lines,
            ["one two three", "second line"],
            "one u after {keys}"
        );
    }

    // Negative: an edit after Esc is its own undo step, and undoing the
    // change leaves no selection behind.
    let (mut app, _t) = vim_app("one two");
    type_keys(&mut app, "cwONE");
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    type_keys(&mut app, "xu");
    assert_eq!(app.editor.lines, ["ONE two"]);
    type_char(&mut app, 'u');
    assert_eq!(app.editor.lines, ["one two"]);
    assert_eq!(app.editor.selection, None);
    type_char(&mut app, 'x');
    assert_eq!(app.editor.lines[0].chars().count(), 6);

    // Esc pressed on another tab closes the change session on tab 0 too.
    let (mut app, tmp) = vim_app("one two");
    type_keys(&mut app, "cwONE");
    let other = tmp.path().join("other.txt");
    std::fs::write(&other, "x").unwrap();
    app.editor.open_pinned(&other).unwrap();
    assert_eq!(app.editor.active_index(), 1);
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    app.editor.select(0);
    app.editor.insert_str(" PASTE");
    assert_eq!(app.editor.lines, ["ONE PASTE two"]);
    type_char(&mut app, 'u');
    assert_eq!(app.editor.lines, ["ONE two"], "only the paste");
}

/// Insert entry points (`i`, `a`, `o` + `Esc` back to Normal) and characterwise
/// visual selection deletion (`vlld`).
#[test]
fn vim_insert_entries_and_visual_delete() {
    let cases: [(&str, &str, &str, &[&str]); 3] = [
        ("i", "bc", "ia", &["abc"]),
        ("a", "ac", "ab", &["abc"]),
        ("o", "first", "osecond", &["first", "second"]),
    ];
    for (label, initial, keys, want) in cases {
        let (mut app, _t) = vim_app(initial);
        type_keys(&mut app, keys);
        app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
            .unwrap();
        assert_eq!(app.editor.lines, want, "{label}");
        assert_eq!(app.vim.mode(), crate::vim::VimMode::Normal, "{label}");
    }

    let (mut app, _t) = vim_app("abcdef");
    type_keys(&mut app, "vlld");
    assert_eq!(app.editor.lines, ["def"]);
}

/// #933: `yy`/`p` duplicates a line, and when the host clipboard cannot be
/// read `p` falls back to croft's own register or reports nothing to paste.
#[test]
fn vim_yank_and_put_with_clipboard_fallback() {
    let (mut app, _t) = vim_app("one");
    app.clipboard_reader = || None;
    type_char(&mut app, 'p');
    assert_eq!(app.editor.lines, ["one"]);
    assert_eq!(app.status, "Nothing to paste: the clipboard can't be read");

    let (mut app, _t) = vim_app("dup\ntail");
    type_keys(&mut app, "yyp");
    assert_eq!(app.editor.lines, ["dup", "dup", "tail"]);

    let (mut app, _t) = vim_app("one\ntwo");
    app.clipboard_reader = || None;
    type_keys(&mut app, "yyp");
    assert_eq!(app.editor.lines, ["one", "one", "two"]);
    type_keys(&mut app, "Gddggp");
    assert_eq!(app.editor.lines, ["one", "two", "one"]);
}

/// `/pattern` lands on the match, records `active_search_match`, advances on
/// `n`, and clears both highlight fields when vim mode toggles off.
#[test]
fn vim_search_tracks_matches_advances_and_clears_on_toggle_off() {
    let (mut app, _t) = vim_app("alpha needle omega");
    type_keys(&mut app, "/needle");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (0, 6));

    let (mut app, _t) = vim_app("x needle y needle z");
    type_keys(&mut app, "/needle");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(app.editor.search_highlight.is_some());
    assert_eq!(app.editor.active_search_match, Some((0, 2, 6)));
    type_char(&mut app, 'n');
    assert_eq!(app.editor.active_search_match, Some((0, 11, 6)));

    app.handle_key(key(KeyCode::Char('e'), KeyModifiers::SUPER))
        .unwrap();
    assert!(!app.vim.enabled);
    assert!(app.editor.search_highlight.is_none());
    assert!(app.editor.active_search_match.is_none());
}

/// #843, #1580: `Cmd+E` toggles vim globally across panes, `Ctrl+E` stays
/// end-of-line, `Cmd+S` passes through Normal mode, and `Ctrl/Cmd+N` still
/// opens an untitled tab when the side bar is focused.
#[test]
fn vim_toggle_and_pane_shortcut_routing() {
    // Ctrl+E never toggles vim mode (#843, #994).
    let mut app = editor_app_with_lines(&["hello world"]);
    app.editor.cursor_col = 0;
    app.handle_key(key(KeyCode::Char('e'), KeyModifiers::CONTROL))
        .unwrap();
    if cfg!(target_os = "macos") {
        assert_eq!(app.editor.cursor_col, 11);
    } else {
        assert!(app.file_finder.is_some());
    }
    assert!(!app.vim.enabled);

    // Cmd+E from a plain editor enables Normal mode, Cmd+S saves through it,
    // and toggling back off restores plain typing.
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("buf.txt");
    std::fs::write(&f, "abc").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&f).unwrap();
    app.focus = Pane::Editor;
    app.handle_key(key(KeyCode::Char('e'), KeyModifiers::SUPER))
        .unwrap();
    assert!(app.vim.enabled);
    assert_eq!(app.vim.mode(), crate::vim::VimMode::Normal);
    type_char(&mut app, 'x');
    assert_eq!(app.editor.lines, ["bc"]);
    app.handle_key(key(KeyCode::Char('s'), KeyModifiers::SUPER))
        .unwrap();
    assert!(
        !app.editor.dirty,
        "Cmd+S should have saved through Normal mode"
    );
    app.handle_key(key(KeyCode::Char('e'), KeyModifiers::SUPER))
        .unwrap();
    assert!(!app.vim.enabled);
    type_keys(&mut app, "hi");
    assert_eq!(app.editor.lines, ["hibc"]);

    // Cmd+E toggles from non-editor panes too (e.g. Pane::Tree).
    app.focus = Pane::Tree;
    app.handle_key(key(KeyCode::Char('e'), KeyModifiers::SUPER))
        .unwrap();
    assert!(app.vim.enabled, "Cmd+E toggles on from Pane::Tree");
    app.handle_key(key(KeyCode::Char('e'), KeyModifiers::SUPER))
        .unwrap();
    assert!(!app.vim.enabled, "Cmd+E toggles off from Pane::Tree");

    // #1580: with vim enabled and Pane::Tree focused, Ctrl/Cmd+N opens Untitled-1.
    let mut app = app_with_open_file(tmp.path(), "b.txt", "keep\n");
    app.vim.enabled = true;
    app.focus_pane(Pane::Tree);
    let ctrl_or_cmd = new_untitled_chords()[0];
    app.handle_key(key(KeyCode::Char('n'), ctrl_or_cmd))
        .unwrap();
    assert_eq!(app.editor.tab_count(), 2, "{ctrl_or_cmd:?}");
    assert_eq!(
        app.editor.tab_display_label(app.editor.active_index()),
        "Untitled-1"
    );
}

/// #1286, #923: saved `vim_mode` applies unless the vim extension is disabled,
/// `Cmd+E` persists the choice to `config.json`, and a malformed config still
/// toggles for the session while reporting the parse error without overwriting.
#[test]
fn vim_mode_settings_persistence_and_extension_guard() {
    let (mut app, _t) = vim_app("alpha one");
    app.vim.enabled = false;
    let on = crate::prefs::Prefs {
        vim_mode: true,
        ..Default::default()
    };
    app.apply_merged_settings(&on);
    assert!(app.vim.enabled);
    assert_eq!(app.vim.mode(), crate::vim::VimMode::Normal);
    type_keys(&mut app, "dd");
    assert_eq!(app.editor.lines, [""], "dd deletes the line, not typed");
    app.apply_merged_settings(&crate::prefs::Prefs::default());
    assert!(!app.vim.enabled);

    // Negative: a disabled vim extension keeps saved vim_mode off.
    app.disabled_extensions.insert(String::from("vim"));
    app.apply_merged_settings(&on);
    assert!(!app.vim.enabled);

    // Toggle persists true and false to config.json.
    let (mut app, t) = vim_app("abc");
    app.vim.enabled = false;
    let croft = t.path().join("croft-config");
    std::fs::create_dir_all(&croft).unwrap();
    app.config_dir = croft.clone();
    let saved = || {
        crate::prefs::Prefs::load(&croft.join("config.json"))
            .expect("config written")
            .vim_mode
    };
    app.handle_key(key(KeyCode::Char('e'), KeyModifiers::SUPER))
        .unwrap();
    assert!(app.vim.enabled && saved());
    app.handle_key(key(KeyCode::Char('e'), KeyModifiers::SUPER))
        .unwrap();
    assert!(!app.vim.enabled && !saved());

    // #923: malformed config.json keeps toggle active for session, reports why,
    // and leaves the user's file untouched.
    let broken = "{\n  \"auto_save\": true,\n  \"theme\": black\n}\n";
    std::fs::write(croft.join("config.json"), broken).unwrap();
    app.handle_key(key(KeyCode::Char('e'), KeyModifiers::SUPER))
        .unwrap();
    assert!(app.vim.enabled);
    assert!(
        app.status.starts_with("Setting not saved: "),
        "{}",
        app.status
    );
    assert!(app.status.contains("line 3"), "{}", app.status);
    assert_eq!(
        std::fs::read_to_string(croft.join("config.json")).unwrap(),
        broken
    );
}

/// A file of three functions with a symbol tab on the middle one, `b`
/// (lines 3 to 5), active, and vim on.
fn vim_symbol_tab_on_b(tmp: &tempfile::TempDir) -> App {
    let file = tmp.path().join("three.rs");
    std::fs::write(
        &file,
        "fn a() {\n    1\n}\nfn b() {\n    2\n}\nfn c() {\n    3\n}",
    )
    .unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&file).unwrap();
    app.editor.cursor_row = 4;
    app.run_command(crate::widgets::command_palette::Command::OpenAsSymbolTab);
    app.sync_symbol_views();
    let view = app.editor.symbol_view.as_ref().expect("a symbol tab on b");
    assert_eq!((view.first, view.last), (3, 5));
    app.focus = Pane::Editor;
    app.vim.enabled = true;
    app
}

/// #369: vim operators and counted line operators in a symbol tab stay inside
/// its symbol rather than reaching hidden lines above or below.
#[test]
fn vim_operators_in_a_symbol_tab_stay_inside_its_symbol() {
    let a = ["fn a() {", "    1", "}"];
    let c = ["fn c() {", "    3", "}"];
    let whole = [&a[..], &["fn b() {", "    2", "}"], &c[..]].concat();
    let cases: [(&str, (usize, usize), Vec<&str>); 5] = [
        ("dgg", (4, 0), [&a[..], &["}"], &c[..]].concat()),
        ("d5k", (4, 0), [&a[..], &["}"], &c[..]].concat()),
        ("db", (3, 0), whole),
        ("dG", (4, 0), [&a[..], &["fn b() {"], &c[..]].concat()),
        (
            "dw",
            (5, 0),
            [&a[..], &["fn b() {", "    2", ""], &c[..]].concat(),
        ),
    ];
    for (keys, (row, col), after) in cases {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = vim_symbol_tab_on_b(&tmp);
        app.editor.cursor_row = row;
        app.editor.cursor_col = col;
        type_keys(&mut app, keys);
        assert_eq!(app.editor.lines, after, "{keys}");
    }

    // A counted line operator stops at the symbol's last line.
    let tmp = tempfile::tempdir().unwrap();
    let mut app = vim_symbol_tab_on_b(&tmp);
    app.editor.cursor_row = 4;
    app.editor.cursor_col = 0;
    type_keys(&mut app, "5yy");
    assert_eq!(app.status, "Yanked 2 line(s)");
}

/// #1043: Vim `/` and `?` search as regex patterns (`^`, `$`, `\<...\>`, `\|`,
/// `\.`), `3n` and `3/pat` jump to the 3rd match without leaking the count to
/// the following `x`, and a failed `d/missing` leaves both buffer and operator
/// state untouched.
#[test]
fn vim_regex_search_and_counts_match_vim_behavior() {
    let src = "\
def compute_total(items):
    return sum(item.qty * item.price for item in items)
class Cart:
    def add(self, item):
        self.a = item
        self.b = item
        self.c = item";

    // `/^class<Enter>dd` deletes `class Cart:`, not line 1.
    let (mut app, _t) = vim_app(src);
    type_keys(&mut app, "/^class");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.cursor_row, 2);
    assert_eq!(app.editor.cursor_col, 0);
    assert_eq!(app.editor.active_search_match, Some((2, 0, 5)));
    type_keys(&mut app, "dd");
    assert_eq!(app.editor.lines[0], "def compute_total(items):");
    assert_eq!(app.editor.lines[2], "    def add(self, item):");

    // `/\<item\><Enter>x` lands on whole-word `item` (skipping `items`), and
    // deletes only `'i'`.
    let (mut app, _t) = vim_app(src);
    type_keys(&mut app, r"/\<item\>");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.cursor_row, 1);
    assert_eq!(app.editor.cursor_col, 15);
    type_char(&mut app, 'x');
    assert!(app.editor.lines[1].contains("sum(tem.qty"));

    // `/qty\|price<Enter>` matches `qty`, then `n` matches `price`.
    let (mut app, _t) = vim_app(src);
    type_keys(&mut app, r"/qty\|price");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.active_search_match, Some((1, 20, 3)));
    type_char(&mut app, 'n');
    assert_eq!(app.editor.active_search_match, Some((1, 31, 5)));

    // `/item\.qty<Enter>` matches literal `item.qty` (not `itemXqty`).
    let (mut app, _t) = vim_app("itemXqty item.qty");
    type_keys(&mut app, r"/item\.qty");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.cursor_col, 9);

    // `/item<Enter>3nx` jumps 3 matches ahead and deletes 1 char, not 3.
    let (mut app, _t) = vim_app("zero item one item two item three item four");
    type_keys(&mut app, "/item");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.cursor_col, 5);
    type_keys(&mut app, "3nx");
    assert_eq!(
        app.editor.lines[0],
        "zero item one item two item three tem four"
    );

    // `3/self<Enter>` lands on the 3rd `self` (line 5 `self.b`).
    let (mut app, _t) = vim_app(src);
    type_keys(&mut app, "3/self");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.cursor_row, 5);
    assert_eq!(app.editor.cursor_col, 8);

    // `d/missing<Enter>` fails cleanly and clears the pending operator so a
    // subsequent `j` only moves down instead of deleting two lines.
    let (mut app, _t) = vim_app("one\ntwo\nthree");
    type_keys(&mut app, "d/missing");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.lines, vec!["one", "two", "three"]);
    assert!(!app.vim.has_pending());
    type_char(&mut app, 'j');
    assert_eq!(app.editor.lines, vec!["one", "two", "three"]);
    assert_eq!(app.editor.cursor_row, 1);

    // `d/bar<Enter>` deletes exclusively up to `bar`.
    let (mut app, _t) = vim_app("foo bar baz");
    type_keys(&mut app, "d/bar");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.lines[0], "bar baz");
}

/// Type `keys`, then Enter: one `/` or `?` search, or an operator over one.
fn vim_search_keys(app: &mut App, keys: &str) {
    type_keys(app, keys);
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
}

/// #1043: in Visual mode a search is a motion, as in Vim: the selection
/// reaches the match, so the operator after it covers the span through the
/// match, in Visual Line mode the lines through it, and `n` extends it on.
#[test]
fn vim_visual_search_extends_the_selection_to_the_match() {
    let (mut app, _t) = vim_app("foo bar");
    vim_search_keys(&mut app, "v/bar");
    type_char(&mut app, 'd');
    assert_eq!(app.editor.lines, vec!["ar"]);

    let (mut app, _t) = vim_app("abcd target");
    vim_search_keys(&mut app, "vl/target");
    type_char(&mut app, 'd');
    assert_eq!(app.editor.lines, vec!["arget"]);

    let (mut app, _t) = vim_app("foo bar bar x");
    vim_search_keys(&mut app, "v/bar");
    type_keys(&mut app, "nd");
    assert_eq!(app.editor.lines, vec!["ar x"]);

    let (mut app, _t) = vim_app("one\ntwo\nbar x\nfour");
    vim_search_keys(&mut app, "V/bar");
    type_char(&mut app, 'd');
    assert_eq!(app.editor.lines, vec!["four"]);
}

/// #1043: `c/bar<Enter>NEW<Esc>` is one change, as `cw` is: one `u` takes
/// back both the deletion and the typed text.
#[test]
fn vim_change_to_a_search_match_undoes_as_one_step() {
    let (mut app, _t) = vim_app("foo bar baz");
    vim_search_keys(&mut app, "c/bar");
    type_keys(&mut app, "NEW");
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.lines, vec!["NEWbar baz"]);
    type_char(&mut app, 'u');
    assert_eq!(app.editor.lines, vec!["foo bar baz"]);
}

/// #1043: an operator over a search that lands in column 1 of a later line
/// follows Vim's `:help exclusive-linewise`: started past the first
/// non-blank it stops at the end of the line before and keeps that line
/// break; started at or before it, it takes the whole lines.
#[test]
fn vim_operator_to_a_match_at_a_line_start_follows_vims_exclusive_rule() {
    let (mut app, _t) = vim_app("abcdef\nstop rest");
    vim_search_keys(&mut app, "lld/^stop");
    assert_eq!(app.editor.lines, vec!["ab", "stop rest"]);

    // An empty line before the match: the span ends at its start, so the
    // line break before it goes, as in Vim.
    let (mut app, _t) = vim_app("abcdef\n\nstop rest");
    vim_search_keys(&mut app, "lld/^stop");
    assert_eq!(app.editor.lines, vec!["ab", "stop rest"]);

    // Inside the indent: linewise.
    let (mut app, _t) = vim_app("  abcdef\nstop rest");
    vim_search_keys(&mut app, "ld/^stop");
    assert_eq!(app.editor.lines, vec!["stop rest"]);

    // Backward, the caret in column 1 is the span's end.
    let (mut app, _t) = vim_app("xx foo\nabc\ndef");
    vim_search_keys(&mut app, "jjd?foo");
    assert_eq!(app.editor.lines, vec!["xx ", "def"]);
    let (mut app, _t) = vim_app("foo x\nabc\ndef");
    vim_search_keys(&mut app, "jjd?foo");
    assert_eq!(app.editor.lines, vec!["def"]);

    // A match on the same line stays characterwise.
    let (mut app, _t) = vim_app("foo bar baz");
    vim_search_keys(&mut app, "d/baz");
    assert_eq!(app.editor.lines, vec!["baz"]);
}

/// #1043: `\<` holds only where a word starts and `\>` only where one ends,
/// and in very magic mode a bare `<` / `>` is that boundary while `\<` is
/// the character.
#[test]
fn vim_search_word_start_and_end_stay_distinct() {
    let (mut app, _t) = vim_app("keep this");
    vim_search_keys(&mut app, r"d/\< ");
    assert_eq!(app.editor.lines, vec!["keep this"]);
    assert_eq!(app.status, r"Pattern not found: \< ");

    let (mut app, _t) = vim_app("keep item then <item>");
    vim_search_keys(&mut app, r"d/\v<item>");
    assert_eq!(app.editor.lines, vec!["item then <item>"]);

    let (mut app, _t) = vim_app("keep item <item");
    vim_search_keys(&mut app, r"d/\v\<item");
    assert_eq!(app.editor.lines, vec!["<item"]);
}

/// Guard (#1043): with Vim's default 'cpoptions' flag `c`, a search goes on
/// from the end of the match under the caret, so matches never overlap:
/// `n` after `/ana` in `banana` wraps back to column 1, and `/aa` from
/// column 0 of `aaa` comes back to column 0, as in Vim.
#[test]
fn vim_search_skips_matches_overlapping_the_one_under_the_caret() {
    let (mut app, _t) = vim_app("banana");
    vim_search_keys(&mut app, "/ana");
    assert_eq!(app.editor.active_search_match, Some((0, 1, 3)));
    type_char(&mut app, 'n');
    assert_eq!(app.editor.active_search_match, Some((0, 1, 3)));

    let (mut app, _t) = vim_app("aaa");
    vim_search_keys(&mut app, "/aa");
    assert_eq!(app.editor.cursor_col, 0);
    vim_search_keys(&mut app, "$?aa");
    assert_eq!(app.editor.cursor_col, 0);
}

/// #1043: a huge count on `n` comes back at once, landing where the count
/// takes it round the matches.
#[test]
fn vim_huge_search_count_returns_at_once() {
    let (mut app, _t) = vim_app("a needle\nb needle\nc needle");
    vim_search_keys(&mut app, "/needle");
    assert_eq!(app.editor.cursor_row, 0);
    // 999999999999 hops round three matches: 999999999999 % 3 == 0.
    type_keys(&mut app, "999999999999n");
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (0, 2));
    type_keys(&mut app, "1000000000000n");
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (1, 2));
}

/// #1043: a half-typed `d/needle` is dropped when the tab it was typed in
/// closes, so Enter can never run it against the tab that takes over.
#[test]
fn vim_search_operator_is_dropped_when_its_tab_closes() {
    let (mut app, tmp) = vim_app("prefix needle");
    let other = tmp.path().join("other.txt");
    std::fs::write(&other, "other needle").unwrap();
    app.editor.open_pinned(&other).unwrap();
    type_keys(&mut app, "d/needle");
    assert_eq!(app.vim.command_line().as_deref(), Some("/needle"));
    app.handle_key(key(KeyCode::Char('w'), KeyModifiers::SUPER))
        .unwrap();
    assert_eq!(
        app.editor.path.as_deref(),
        Some(tmp.path().join("buf.txt").as_path())
    );
    assert_eq!(app.vim.mode(), crate::vim::VimMode::Normal);
    assert_eq!(app.vim.command_line(), None);
    assert!(!app.vim.has_half_typed_command());
    type_char(&mut app, 'l');
    assert_eq!(app.editor.lines, vec!["prefix needle"]);
    assert_eq!(app.editor.cursor_col, 1);
}

/// #1043: a half-typed `d/z` is dropped when focus moves to another split,
/// and kept while the split it was typed in stays focused.
#[test]
fn vim_search_operator_is_dropped_when_focus_moves_to_another_split() {
    let (mut app, _t) = vim_app("keep z");
    app.split_editor();
    let focus_left = key(KeyCode::Left, KeyModifiers::SUPER | KeyModifiers::ALT);
    app.handle_key(focus_left).unwrap();
    assert_eq!(app.editor_layout.active_dfs_index(), 0);
    type_keys(&mut app, "d/z");
    app.handle_key(key(KeyCode::Right, KeyModifiers::SUPER | KeyModifiers::ALT))
        .unwrap();
    assert_eq!(app.editor_layout.active_dfs_index(), 1);
    assert_eq!(app.vim.mode(), crate::vim::VimMode::Normal);
    assert!(!app.vim.has_half_typed_command());
    assert_eq!(app.editor.lines, vec!["keep z"]);

    // Typed and finished in the same split, it still applies.
    vim_search_keys(&mut app, "d/z");
    assert_eq!(app.editor.lines, vec!["z"]);
}

/// #1042: `ci"` inside a quoted string changes only the quoted contents and
/// undoes in one step, instead of silently dropping the operator and letting
/// the typed replacement run as Normal-mode commands.
#[test]
fn vim_ci_quote_replaces_quoted_text_and_undoes_in_one_step() {
    let line = "discount = apply_discount(subtotal, code=\"SPRING\")";
    let (mut app, _t) = vim_app(line);
    app.editor.cursor_col = line.find("SPRING").unwrap() + 2;
    type_keys(&mut app, "ci\"WINTER");
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(
        app.editor.lines,
        vec!["discount = apply_discount(subtotal, code=\"WINTER\")"]
    );
    type_char(&mut app, 'u');
    assert_eq!(app.editor.lines, vec![line], "one u undoes ci\"WINTER");
}

/// #1042: delimiter, paragraph, sentence, and tag text objects work in
/// operator-pending and Visual mode, and unsupported text objects report a
/// clear status message without corrupting the buffer.
#[test]
fn vim_text_objects_cover_delimiters_paragraphs_tags_and_report_unsupported() {
    // Brackets: `ci(`, `di{`, `da[`, `ya<`.
    let (mut app, _t) = vim_app("fn f(alpha, beta) {\n    body\n}");
    app.editor.cursor_col = 7;
    type_keys(&mut app, "ci(x");
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.lines[0], "fn f(x) {");
    app.editor.cursor_row = 1;
    app.editor.cursor_col = 4;
    type_keys(&mut app, "di{");
    assert_eq!(app.editor.lines, ["fn f(x) {", "}"]);

    // Paragraphs: `dap` deletes paragraph plus trailing blank line.
    let (mut app, _t) = vim_app("p1a\np1b\n\np2a\np2b");
    type_keys(&mut app, "dap");
    assert_eq!(app.editor.lines, vec!["p2a", "p2b"]);

    // HTML/XML tags: `cit` replaces tag body.
    let (mut app, _t) = vim_app("<div><span>old</span></div>");
    app.editor.cursor_col = 12;
    type_keys(&mut app, "citnew");
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.lines, vec!["<div><span>new</span></div>"]);

    // Visual text object: `vi"d` deletes inner double-quoted text.
    let (mut app, _t) = vim_app("say \"hello\" now");
    app.editor.cursor_col = 6;
    type_keys(&mut app, "vi\"d");
    assert_eq!(app.editor.lines, vec!["say \"\" now"]);

    // Unsupported text object reports instead of dropping silently.
    let (mut app, _t) = vim_app("keep me");
    type_keys(&mut app, "ciz");
    assert_eq!(app.editor.lines, vec!["keep me"]);
    assert_eq!(app.vim.mode(), crate::vim::VimMode::Normal);
    assert_eq!(app.status, "vim: text object 'iz' is not supported");
}

/// #1042: daily-driver single-key edits (`r`, `3r`, `J`, `3J`, `D`, `C`, `s`,
/// `S`, `Y`, `~`), indent (`>>`, `<<`, Visual `>`), and case (`gUiw`, `guu`,
/// Visual `U`/`u`/`~`).
#[test]
fn vim_single_key_edits_indent_and_case_operators() {
    // `r` and `3r`
    let (mut app, _t) = vim_app("abcdef");
    type_keys(&mut app, "rX");
    assert_eq!(app.editor.lines, vec!["Xbcdef"]);
    type_keys(&mut app, "l3rZ");
    assert_eq!(app.editor.lines, vec!["XZZZef"]);

    // `J` and `3J`
    let (mut app, _t) = vim_app("one\n  two\n  three\nfour");
    type_keys(&mut app, "3J");
    assert_eq!(app.editor.lines, vec!["one two three", "four"]);

    // `D`, `C`, `s`, `S`, `Y`, `~`
    let (mut app, _t) = vim_app("hello world");
    app.editor.cursor_col = 5;
    type_char(&mut app, 'D');
    assert_eq!(app.editor.lines, vec!["hello"]);

    let (mut app, _t) = vim_app("hello world");
    app.editor.cursor_col = 6;
    type_keys(&mut app, "Crust");
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.lines, vec!["hello rust"]);

    let (mut app, _t) = vim_app("cat");
    type_keys(&mut app, "sb");
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.lines, vec!["bat"]);

    let (mut app, _t) = vim_app("first\nsecond");
    app.editor.cursor_row = 1;
    type_keys(&mut app, "Sreplaced");
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.lines, vec!["first", "replaced"]);

    let (mut app, _t) = vim_app("aBc");
    type_keys(&mut app, "3~");
    assert_eq!(app.editor.lines, vec!["AbC"]);

    // Indent `>>`, `<<`, and Visual `>`
    let (mut app, _t) = vim_app("one\ntwo\nthree");
    type_keys(&mut app, "2>>");
    assert!(app.editor.lines[0].starts_with("  ") || app.editor.lines[0].starts_with('\t'));
    assert!(app.editor.lines[1].starts_with("  ") || app.editor.lines[1].starts_with('\t'));
    assert_eq!(app.editor.lines[2], "three");
    type_keys(&mut app, "2<<");
    assert_eq!(app.editor.lines, vec!["one", "two", "three"]);

    // Case operators: `gUiw` (called out directly in #1042) and `guu`.
    let (mut app, _t) = vim_app("hello world");
    type_keys(&mut app, "gUiw");
    assert_eq!(app.editor.lines, vec!["HELLO world"]);
    assert_eq!(app.vim.mode(), crate::vim::VimMode::Normal);
    type_keys(&mut app, "guu");
    assert_eq!(app.editor.lines, vec!["hello world"]);
}

/// #1042: `verx`, `f(%x`, `jw*x`, Visual `o` (swap ends), and `gv`.
#[test]
fn vim_visual_replace_bracket_percent_word_search_and_gv() {
    // `verx` replaces the selected word with `x` instead of deleting it.
    let (mut app, _t) = vim_app("word rest");
    type_keys(&mut app, "verx");
    assert_eq!(app.editor.lines, vec!["xxxx rest"]);

    // `f(%x` jumps from `(` to its matching `)` and deletes `)`.
    let (mut app, _t) = vim_app("call(a, b)");
    type_keys(&mut app, "f(%x");
    assert_eq!(app.editor.lines, vec!["call(a, b"]);

    // `jw*x` jumps to the next whole-word match (skipping substring `barista`)
    // and deletes its first char.
    let (mut app, _t) = vim_app("head\nfoo bar barista\nagain bar end");
    type_keys(&mut app, "jw*x");
    assert_eq!(app.editor.lines[2], "again ar end");

    // Visual `o` swaps ends, and `gv` reselects the previous selection.
    let (mut app, _t) = vim_app("abcdef");
    app.editor.cursor_col = 1;
    type_keys(&mut app, "vll"); // selects b..=d (anchor=1, cursor=3)
    assert_eq!(app.editor.cursor_col, 3);
    type_char(&mut app, 'o');
    assert_eq!(app.editor.cursor_col, 1);
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    type_keys(&mut app, "gvU");
    assert_eq!(app.editor.lines, vec!["aBCDef"]);
}

/// #1042: named registers (`"ayyj"ap`), marks (`majj'add`), and Ctrl chords
/// (`G` + `Ctrl+O` returns to line 1 untouched; `Ctrl+V` never pastes;
/// `Ctrl+F`/`Ctrl+B`/`Ctrl+D`/`Ctrl+U` scroll instead of Find/Sidebar/Select).
#[test]
fn vim_registers_marks_and_ctrl_navigation_chords() {
    // `"ayyj"ap` duplicates line 1 below line 2 even across a yank-clobbering dd.
    let (mut app, _t) = vim_app("line 1\nline 2\nline 3");
    type_keys(&mut app, "\"ayyj\"ap");
    assert_eq!(
        app.editor.lines,
        vec!["line 1", "line 2", "line 1", "line 3"]
    );

    // `majj'add` sets mark `a` on line 1, moves down 2 lines, jumps back to `a`,
    // and deletes line 1.
    let (mut app, _t) = vim_app("line 1\nline 2\nline 3");
    type_keys(&mut app, "majj'add");
    assert_eq!(app.editor.lines, vec!["line 2", "line 3"]);

    // `G` then `Ctrl+O` returns to line 1 with the buffer completely unchanged;
    // `Ctrl+I` steps back forward to the last line.
    let body = (1..=30)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let (mut app, _t) = vim_app(&body);
    let before = app.editor.lines.clone();
    app.handle_key(key(KeyCode::Char('G'), KeyModifiers::SHIFT))
        .unwrap();
    assert_eq!(app.editor.cursor_row, 29);
    app.handle_key(key(KeyCode::Char('o'), KeyModifiers::CONTROL))
        .unwrap();
    assert_eq!(app.editor.cursor_row, 0, "Ctrl+O returns to line 1");
    assert_eq!(app.editor.lines, before, "Ctrl+O must not open a line");
    app.handle_key(key(KeyCode::Char('i'), KeyModifiers::CONTROL))
        .unwrap();
    assert_eq!(app.editor.cursor_row, 29, "Ctrl+I returns forward");

    // `Ctrl+V` in Normal mode must NOT paste clipboard contents into the file.
    app.clipboard_reader = || Some(String::from("SHOULD_NOT_PASTE"));
    app.handle_key(key(KeyCode::Char('v'), KeyModifiers::CONTROL))
        .unwrap();
    assert_eq!(app.editor.lines, before);
    assert_eq!(app.vim.mode(), crate::vim::VimMode::VisualBlock);
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();

    // `Ctrl+B` / `Ctrl+F` / `Ctrl+D` / `Ctrl+U` / `Ctrl+E` / `Ctrl+Y` scroll
    // instead of toggling sidebar, opening Find, or adding next occurrence.
    app.show_tree = true;
    app.editor.cursor_row = 0;
    app.editor.scroll = 0;
    draw(&mut app, 105, 20);
    let half_page = (app.editor.page_size() / 2).max(1);
    app.handle_key(key(KeyCode::Char('f'), KeyModifiers::CONTROL))
        .unwrap();
    assert!(app.editor_find.is_none(), "Ctrl+F scrolls, not Find");
    assert!(app.editor.cursor_row > 0);
    app.handle_key(key(KeyCode::Char('b'), KeyModifiers::CONTROL))
        .unwrap();
    assert!(app.show_tree, "Ctrl+B scrolls, does not toggle sidebar");
    assert_eq!(app.editor.cursor_row, 0);
    app.handle_key(key(KeyCode::Char('d'), KeyModifiers::CONTROL))
        .unwrap();
    assert!(
        !app.editor.has_multi_cursor(),
        "Ctrl+D scrolls, not Add Next Match"
    );
    assert_eq!(app.editor.cursor_row, half_page);
    app.handle_key(key(KeyCode::Char('u'), KeyModifiers::CONTROL))
        .unwrap();
    assert_eq!(app.editor.cursor_row, 0);
    app.editor.scroll = 0;
    app.handle_key(key(KeyCode::Char('e'), KeyModifiers::CONTROL))
        .unwrap();
    assert!(app.file_finder.is_none());
    assert_eq!(app.editor.scroll, 1);
    app.handle_key(key(KeyCode::Char('y'), KeyModifiers::CONTROL))
        .unwrap();
    assert_eq!(app.editor.scroll, 0);
    assert_eq!(app.editor.lines, before);
}

/// #1042: extended Ex commands (`:%s`, `:3,5d`, `:g/.../d`, `:noh`, `:$`,
/// `:e`, `:w {file}`, `:wa`, `:sp`, `:vs`, `:bn`, `:bp`).
#[test]
fn vim_extended_ex_commands() {
    let (mut app, tmp) = vim_app("item 1\nitem 2\n# drop\nitem 3\nitem 4");
    app.vim_run_ex("%s/item/entry/g");
    assert_eq!(
        app.editor.lines,
        vec!["entry 1", "entry 2", "# drop", "entry 3", "entry 4"]
    );
    app.vim_run_ex("g/^#/d");
    assert_eq!(
        app.editor.lines,
        vec!["entry 1", "entry 2", "entry 3", "entry 4"]
    );
    app.vim_run_ex("2,3d");
    assert_eq!(app.editor.lines, vec!["entry 1", "entry 4"]);
    app.vim_run_ex("$");
    assert_eq!(app.editor.cursor_row, 1);

    // `:noh` clears search highlight.
    type_char(&mut app, '/');
    type_keys(&mut app, "entry");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(app.editor.search_highlight.is_some());
    app.vim_run_ex("noh");
    assert!(app.editor.search_highlight.is_none());
    assert!(app.editor.active_search_match.is_none());

    // `:w {file}` saves under a new path.
    app.vim_run_ex("w copy.txt");
    assert!(tmp.path().join("copy.txt").exists());

    // `:e {file}` opens another file and `:bn`/`:bp` cycle tabs.
    let second = tmp.path().join("second.txt");
    std::fs::write(&second, "hello second\n").unwrap();
    app.vim_run_ex("e second.txt");
    assert_eq!(app.editor.path.as_deref(), Some(second.as_path()));
    let tab_after_e = app.editor.active_index();
    app.vim_run_ex("bn");
    assert_ne!(app.editor.active_index(), tab_after_e);
    app.vim_run_ex("bp");
    assert_eq!(app.editor.active_index(), tab_after_e);

    // `:e` with no argument opens Quick Open.
    app.vim_run_ex("e");
    assert!(app.file_finder.is_some());
    app.file_finder = None;

    // `:vs` and `:sp` split the editor.
    let leaves_before = app.editor_layout.leaf_count();
    app.vim_run_ex("vs");
    assert_eq!(app.editor_layout.leaf_count(), leaves_before + 1);
    app.vim_run_ex("sp");
    assert_eq!(app.editor_layout.leaf_count(), leaves_before + 2);
}

#[test]
fn vim_dot_repeats_a_completed_change_with_one_undo_step() {
    let (mut app, _tmp) = vim_app("a = \"fall\"\nb = \"spring\"\nkeep");
    type_keys(&mut app, "f\"ci\"winter");
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    type_keys(&mut app, "j.");
    assert_eq!(
        app.editor.lines,
        ["a = \"winter\"", "b = \"winter\"", "keep"]
    );
    assert_eq!(app.vim.mode(), crate::vim::VimMode::Normal);
    type_char(&mut app, 'u');
    assert_eq!(
        app.editor.lines,
        ["a = \"winter\"", "b = \"spring\"", "keep"]
    );
    type_keys(&mut app, "G.");
    assert_eq!(app.editor.lines[2], "keep");
    assert_eq!(app.status, "Vim text object not found");
    assert!(!app.editor.undo_group_open());

    let (mut app, _tmp) = vim_app("abcdef\nabcdef");
    type_keys(&mut app, "2rXj03.");
    assert_eq!(app.editor.lines, ["XXcdef", "XXXdef"]);
    type_keys(&mut app, "0sy");
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    type_keys(&mut app, "l.");
    assert_eq!(app.editor.lines[1], "yyXdef");
    assert_eq!(app.vim.mode(), crate::vim::VimMode::Normal);
}

/// The review's three cases and their neighbours: a mark stays on its line
/// through edits above it, goes with its line and comes back with an undo.
#[test]
fn vim_marks_follow_their_line_through_edits_and_undo() {
    let (mut app, _tmp) = vim_app("header\nkeep\ntarget\ntail");
    type_keys(&mut app, "jjmaggdd'add");
    assert_eq!(app.editor.lines, ["keep", "tail"]);

    let (mut app, _tmp) = vim_app("same\nsame\nsame\nend");
    // Identical lines: the second one is marked, the first one goes.
    type_keys(&mut app, "jmaggdd'a");
    assert_eq!(app.editor.cursor_row, 0);
    type_keys(&mut app, "u'a");
    assert_eq!(app.editor.cursor_row, 1);
    // Upper-case marks move too, and `gv` finds its lines again.
    type_keys(&mut app, "GmBVyggOnew");
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    type_keys(&mut app, "'B");
    assert_eq!(app.editor.cursor_row, 4);
    type_keys(&mut app, "gggvd");
    assert_eq!(app.editor.lines, ["new", "same", "same", "same"]);
    // The marked line itself went, and an undo brings the mark back.
    type_keys(&mut app, "gg'B");
    assert_eq!(app.status, "Mark 'B' not set");
    type_keys(&mut app, "ugg'B");
    assert_eq!(app.editor.cursor_row, 4);
}

/// A formatter can change the text with the number of lines left as it was.
#[test]
fn vim_marks_follow_their_line_when_the_line_count_stays() {
    let (mut app, _tmp) = vim_app("header\nkeep\ntarget\ntail");
    type_keys(&mut app, "jjma");
    let lines = |text: &str| text.lines().map(str::to_string).collect::<Vec<_>>();
    app.editor
        .replace_all_lines(lines("keep\ntarget\ntail\nfooter"));
    type_keys(&mut app, "'a");
    assert_eq!(app.editor.cursor_row, 1);
    // A moved line takes its mark along, and a rewritten one keeps it.
    app.editor
        .replace_all_lines(lines("target\nkeep\ntail\nfooter"));
    type_keys(&mut app, "G'a");
    assert_eq!(app.editor.cursor_row, 0);
    app.editor
        .replace_all_lines(lines("TARGET\nKEEP\nTAIL\nfooter"));
    type_keys(&mut app, "G'a");
    assert_eq!(app.editor.cursor_row, 0);
}

/// `Untitled-1` is a name the next new tab can get; its marks are not.
#[test]
fn vim_marks_of_an_untitled_tab_follow_its_file_not_its_number() {
    let (mut app, tmp) = vim_app("a");
    app.new_untitled_file();
    app.editor.lines = vec!["one".into(), "two".into()];
    type_keys(&mut app, "jmagg");
    app.save_as(&tmp.path().join("named.txt")).unwrap();
    type_keys(&mut app, "'a");
    assert_eq!(app.editor.cursor_row, 1, "{}", app.status);
    app.new_untitled_file();
    app.editor.lines = vec!["one".into(), "two".into()];
    type_keys(&mut app, "'a");
    assert_eq!(app.status, "Mark 'a' not set");
}

#[test]
fn vim_block_registers_are_put_as_a_rectangle() {
    let block = |app: &mut App, keys: &str| {
        app.handle_key(key(KeyCode::Char('v'), KeyModifiers::CONTROL))
            .unwrap();
        type_keys(app, keys);
    };
    let (mut app, _tmp) = vim_app("abc\ndef\nghi");
    block(&mut app, "j\"ay");
    type_keys(&mut app, "\"ap");
    assert_eq!(app.editor.lines, ["aabc", "ddef", "ghi"]);
    type_char(&mut app, 'u');
    assert_eq!(app.editor.lines, ["abc", "def", "ghi"]);
    // Short lines are padded, a missing row is added, a count repeats it.
    type_keys(&mut app, "G$2\"ap");
    assert_eq!(app.editor.lines, ["abc", "def", "ghiaa", "   dd"]);
    // Appending keeps the block: rows are added to it, and into an empty
    // register it is a plain write.
    let (mut other, _tmp) = vim_app("abc\ndef\nghi");
    block(&mut other, "j\"Ay");
    type_keys(&mut other, "\"ap");
    assert_eq!(other.editor.lines, ["aabc", "ddef", "ghi"]);
    type_keys(&mut other, "uG0");
    block(&mut other, "\"Ay");
    type_keys(&mut other, "gg\"ap");
    assert_eq!(other.editor.lines, ["aabc", "ddef", "gghi"]);
    // Ordinary text in the same register is ordinary text again.
    type_keys(&mut app, "gg\"ayiw\"aP");
    assert_eq!(app.editor.lines[0], "abcabc");

    // A new untitled tab has no line to select at all.
    app.new_untitled_file();
    block(&mut app, "d");
    assert!(app.editor.lines.iter().all(String::is_empty));
}

#[test]
fn vim_dot_repeats_a_change_filled_by_a_paste() {
    let (mut app, _tmp) = vim_app("one\ntwo");
    type_keys(&mut app, "cc");
    app.handle_paste("replacement");
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    type_keys(&mut app, "j.");
    assert_eq!(app.editor.lines, ["replacement", "replacement"]);
}

/// `:w` with a path keeps the checks a plain save has: a newer version on
/// disk is not overwritten by naming the tab's own file, and text never
/// lands on a file that is open in another tab.
#[test]
fn vim_write_to_a_path_keeps_the_save_checks() {
    let (mut app, tmp) = vim_app("mine\n");
    let own = app.editor.path.clone().unwrap();
    let name = own.file_name().unwrap().to_str().unwrap().to_string();
    type_keys(&mut app, "ix");
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    std::fs::write(&own, "theirs, and longer\n").unwrap();
    app.vim_run_ex(&format!("w {name}"));
    assert_eq!(
        std::fs::read_to_string(&own).unwrap(),
        "theirs, and longer\n",
        "{}",
        app.status
    );
    app.vim_run_ex(&format!("w! {name}"));
    assert!(std::fs::read_to_string(&own).unwrap().starts_with("xmine"));

    let other = tmp.path().join("other.txt");
    std::fs::write(&other, "other\n").unwrap();
    app.open_at(&other, 0, 0).unwrap();
    app.vim_run_ex(&format!("w! {name}"));
    assert!(app.status.contains("open in another tab"), "{}", app.status);
    assert_eq!(app.editor.path.as_deref(), Some(other.as_path()));
    assert!(std::fs::read_to_string(&own).unwrap().starts_with("xmine"));
}

#[test]
fn vim_dot_after_open_line_repeats_the_whole_line_count_times() {
    let (mut app, _tmp) = vim_app("top");
    type_keys(&mut app, "ohello");
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    type_keys(&mut app, "3.");
    assert_eq!(
        app.editor.lines,
        ["top", "hello", "hello", "hello", "hello"]
    );
    assert_eq!(app.vim.mode(), crate::vim::VimMode::Normal);
    type_char(&mut app, 'u');
    assert_eq!(app.editor.lines, ["top", "hello"]);

    let (mut app, _tmp) = vim_app("end");
    type_keys(&mut app, "Ohi");
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    type_keys(&mut app, "2.");
    assert_eq!(app.editor.lines, ["hi", "hi", "hi", "end"]);
}

/// The completion list takes its keys before Vim sees them, so `.` has to
/// replay the text it left, or nothing at all.
#[test]
fn vim_dot_repeats_an_accepted_completion() {
    use crate::widgets::completion_popup::CompletionPopup;
    let open_list = |app: &mut App, prefix: &str, label: &str, insert: &str| {
        let item = crate::lsp::manager::CompletionItem {
            label: label.into(),
            insert_text: Some(insert.into()),
            ..Default::default()
        };
        app.completion.popup = Some(CompletionPopup::new(
            vec![item],
            prefix.into(),
            (0, 0),
            app.editor.path.clone().unwrap(),
            0,
        ));
    };
    let (mut app, _tmp) = vim_app("old one\nold two");
    type_keys(&mut app, "ciwp");
    open_list(&mut app, "p", "println", "println");
    type_keys(&mut app, "rin");
    assert!(app.completion.popup.is_some());
    app.handle_key(key(KeyCode::Tab, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.lines[0], "println one");
    type_char(&mut app, 'X');
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    type_keys(&mut app, "j0.");
    assert_eq!(app.editor.lines, ["printlnX one", "printlnX two"]);
    type_char(&mut app, 'u');
    assert_eq!(app.editor.lines, ["printlnX one", "old two"]);
}

#[test]
fn vim_block_uses_inclusive_display_cells_and_exits_cleanly() {
    let (mut app, _tmp) = vim_app("abcd\ne\u{301}fgh\n界jk");
    app.handle_key(key(KeyCode::Char('v'), KeyModifiers::CONTROL))
        .unwrap();
    type_keys(&mut app, "jj");
    assert_eq!(app.vim.mode_label(), Some("V-BLOCK"));
    assert_eq!(app.editor.carets.len(), 2);
    type_keys(&mut app, "rx");
    assert_eq!(app.editor.lines, ["xxcd", "xxgh", "xjk"]);
    assert!(!app.editor.has_multi_cursor());
    type_char(&mut app, 'u');
    assert_eq!(app.editor.lines, ["abcd", "e\u{301}fgh", "界jk"]);
    type_keys(&mut app, "gv");
    assert_eq!(app.vim.mode_label(), Some("V-BLOCK"));
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(!app.editor.has_multi_cursor());
    assert!(app.editor.selection.is_none());

    let (mut app, _tmp) = vim_app("abc\ndef\nghi");
    app.handle_key(key(KeyCode::Char('v'), KeyModifiers::CONTROL))
        .unwrap();
    type_keys(&mut app, "jjI>>");
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.lines, [">>abc", ">>def", ">>ghi"]);
    assert_eq!(app.vim.mode(), crate::vim::VimMode::Normal);
    assert!(!app.editor.has_multi_cursor());
    type_char(&mut app, 'u');
    assert_eq!(app.editor.lines, ["abc", "def", "ghi"]);
}

#[test]
fn vim_counted_joins_and_line_end_aliases_cover_the_last_row() {
    let (mut app, _tmp) = vim_app("one.\n two!\n  three");
    type_keys(&mut app, "VjjJ");
    assert_eq!(app.editor.lines, ["one.  two!  three"]);
    assert_eq!(app.editor.cursor_col, 10);
    type_char(&mut app, 'u');
    assert_eq!(app.editor.lines, ["one.", " two!", "  three"]);
    let (mut app, _tmp) = vim_app("ab\n cd\n  ef");
    type_keys(&mut app, "l2D");
    assert_eq!(app.editor.lines, ["a", "  ef"]);
    type_keys(&mut app, "ugg0l3Chello");
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.lines, ["ahello"]);
}

#[test]
fn vim_invalid_ex_ranges_do_not_modify_the_nearest_line() {
    let (mut app, _tmp) = vim_app("keep me\nkeep this too");
    for command in [
        "3,4d",
        "2,1d",
        "3s/keep/delete/",
        "9g/keep/d",
        "g//d",
        "%s/keep/keep/g",
    ] {
        app.vim_run_ex(command);
        assert_eq!(app.editor.lines, ["keep me", "keep this too"], "{command}");
        assert!(!app.editor.dirty, "{command}");
    }
    app.vim_run_ex("%s//save/gn");
    assert!(!app.editor.dirty);
    assert!(app.status.contains("2 match"));
    app.vim_run_ex(r"1s//save\r/");
    assert_eq!(app.editor.lines, ["save", " me", "keep this too"]);
    type_char(&mut app, 'u');
    assert_eq!(app.editor.lines, ["keep me", "keep this too"]);
}

#[test]
fn vim_set_validates_all_options_before_applying_them() {
    use crate::widgets::editor::LineNumbers;
    let (mut app, _tmp) = vim_app("one\ntwo");
    app.vim_run_ex("set nowrap nonumber expandtab ts=3");
    assert!(!app.editor.wrap_enabled());
    assert_eq!(app.editor.line_numbers, LineNumbers::Off);
    assert_eq!(app.editor.indent_preference(), (3, true));
    app.vim_run_ex("set wrap rnu sw=0");
    assert!(!app.editor.wrap_enabled());
    assert_eq!(app.editor.line_numbers, LineNumbers::Off);
    assert!(app.status.contains("1 to 16"));
    app.vim_run_ex("set wrap rnu noet sw=2");
    assert!(app.editor.wrap_enabled());
    assert_eq!(app.editor.line_numbers, LineNumbers::Relative);
    assert_eq!(app.editor.indent_preference(), (2, false));
    app.vim_run_ex("set imaginary");
    assert!(app.status.contains("imaginary"));
    assert!(!app.editor.dirty);
}

#[test]
fn vim_extended_edits_respect_graphemes_and_saturate_counts() {
    let (mut app, _tmp) = vim_app("e\u{301}👍🏽bar\none\ntwo");
    type_keys(&mut app, "2rQ");
    assert_eq!(app.editor.lines[0], "QQbar");
    type_keys(&mut app, "u0vlrx");
    assert_eq!(app.editor.lines[0], "xxbar");
    let huge = "9".repeat(80);
    type_keys(&mut app, &format!("{huge}rX"));
    assert_eq!(app.editor.lines[0], "xxbar");
    type_keys(&mut app, &format!("\"ayy\"a{huge}p"));
    assert!(app.status.contains("too large"));
    type_keys(&mut app, &format!("{huge}J"));
    assert_eq!(app.editor.lines, ["xxbar one two"]);
}

#[test]
fn vim_register_prefix_and_selection_do_not_cross_files() {
    let (mut app, tmp) = vim_app("abc\ndef");
    std::fs::write(tmp.path().join("other.txt"), "123\n456").unwrap();
    type_keys(&mut app, "malv");
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    app.vim_run_ex("e other.txt");
    type_keys(&mut app, "gv");
    assert_eq!(app.vim.mode(), crate::vim::VimMode::Normal);
    type_keys(&mut app, "'a");
    assert!(app.status.contains("not set"));
    assert_eq!(app.editor.lines, ["123", "456"]);
    type_keys(&mut app, "\"a");
    assert!(app.vim.has_half_typed_command());
    app.handle_key(key(KeyCode::Char('w'), KeyModifiers::SUPER))
        .unwrap();
    assert!(!app.vim.has_half_typed_command());
}

//! The editor's own tests, moved out of editor.rs (#2062).

/// #369: a symbol tab turned into its file's tab keeps the step it
/// last mirrored, so should a sibling's undo step span the change, the
/// rest of it folds in rather than taking another undo step.
#[test]
fn dropping_the_symbol_clip_keeps_folding_the_siblings_burst() {
    let lines = |s: &[&str]| s.iter().map(|l| l.to_string()).collect::<Vec<_>>();
    let mut e = Editor::new();
    e.lines = lines(&["fn m() {}"]);
    e.mirror_lines_from(&lines(&["fn m() {}x"]), 7, (0, 10));
    e.drop_symbol_clip();
    e.mirror_lines_from(&lines(&["fn m() {}xy"]), 7, (0, 11));
    assert_eq!(e.undo_stack.len(), 1);
    assert!(e.undo());
    assert_eq!(e.lines, lines(&["fn m() {}"]));
}

/// An over-cap document reaches the hex viewer WITH a reason (#506).
///
/// End to end rather than by inspection: this drives the real `open`
/// and reads the status line the user sees, so it stays true if either
/// side is reworded. The docx branch has no second route to explain
/// itself -- `archive::kind_from_ext` does not claim `.docx` -- so
/// without the note this open is a silent hex dump.
#[test]
fn an_over_cap_document_says_why_it_landed_in_hex() {
    use std::io::Write as _;
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("huge.docx");
    {
        let f = std::fs::File::create(&p).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let o = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        z.start_file("word/document.xml", o).unwrap();
        z.write_all(b"<?xml version=\"1.0\"?><w:document/>")
            .unwrap();
        z.finish().unwrap();
    }
    std::fs::OpenOptions::new()
        .append(true)
        .open(&p)
        .unwrap()
        .set_len(crate::docx::MAX_DOC_LISTING_BYTES + 1)
        .unwrap();

    let mut ed = Editor::new();
    ed.open(&p)
        .expect("an over-cap document still opens, as hex");
    assert!(
        ed.status.contains("hex viewer:"),
        "the open must carry a reason, not land silently: {:?}",
        ed.status
    );
    assert!(
        crate::archive::is_list_cap_refusal(&ed.status),
        "and the reason must be recognisable as a SIZE refusal by the \
             predicate that owns that vocabulary, so a reword on either \
             side cannot silently decouple them: {:?}",
        ed.status
    );
}

/// #1979 review: a docx saved under a `.doc` name takes the zip route and
/// its listing cap, so past that cap it says why too. The cap follows the
/// bytes, as the route does, not the name.
#[test]
fn an_over_cap_docx_named_doc_says_why_it_landed_in_hex() {
    use std::io::Write as _;
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("huge.doc");
    {
        let f = std::fs::File::create(&p).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let o = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        z.start_file("word/document.xml", o).unwrap();
        z.write_all(b"<?xml version=\"1.0\"?><w:document/>")
            .unwrap();
        z.finish().unwrap();
    }
    std::fs::OpenOptions::new()
        .append(true)
        .open(&p)
        .unwrap()
        .set_len(crate::docx::MAX_DOC_LISTING_BYTES + 1)
        .unwrap();
    assert!(crate::docx::is_past_listing_cap(&p));

    let mut ed = Editor::new();
    ed.open(&p).expect("it still opens, as hex");
    assert!(
        crate::archive::is_list_cap_refusal(&ed.status),
        "the open says it was refused for its size: {:?}",
        ed.status
    );
}

use super::*;
use std::io::Write;
use tempfile::NamedTempFile;

/// Borrow each `String` in `lines` as a `&str` for tuple `assert_eq!` checks.
fn line_strs(lines: &[String]) -> Vec<&str> {
    lines.iter().map(String::as_str).collect()
}

fn blame_line(
    author: &str,
    summary: &str,
    age: i64,
    uncommitted: bool,
) -> std::sync::Arc<crate::git::BlameCommit> {
    std::sync::Arc::new(crate::git::BlameCommit {
        hash: "abc12345".into(),
        summary: summary.into(),
        author: author.into(),
        age_secs: age,
        uncommitted,
    })
}

/// Blame for lines whose text as blamed is not known.
fn blame_of(commits: Vec<std::sync::Arc<crate::git::BlameCommit>>) -> crate::git::Blame {
    crate::git::Blame::new(commits, None)
}

#[test]
fn snippet_expansion_places_caret_and_tab_advances_with_drift() {
    let mut e = editor_with("");
    e.insert_str("for");
    e.expand_snippet("for ${1:i} in ${2:xs}:", 3);
    // Prefix removed, body inserted, caret on the first placeholder with it
    // selected so the next keystroke replaces it.
    assert_eq!(e.lines[0], "for i in xs:");
    assert_eq!((e.cursor_row, e.cursor_col), (0, 5));
    assert!(e.snippet_active());
    assert_eq!(e.selection_text(), "i");
    // Replacing the 1-char placeholder with a 3-char name shifts $2 right.
    e.insert_str("idx");
    assert_eq!(e.lines[0], "for idx in xs:");
    assert!(e.snippet_next());
    assert_eq!(
        e.selection_text(),
        "xs",
        "$2 must track the drift from the longer $1"
    );
    // Implicit $0 keeps the session active so Tab after the last placeholder
    // jumps past `:` to the end of the snippet instead of indenting mid-line (#1023).
    assert!(e.snippet_active());
    e.insert_str("orders");
    assert_eq!(e.lines[0], "for idx in orders:");
    assert!(e.snippet_next());
    assert_eq!((e.cursor_row, e.cursor_col), (0, 18));
    assert_eq!(e.selection_text(), "");
    // Reaching the implicit final stop ends the session.
    assert!(!e.snippet_active());
}

/// #1023: single-placeholder snippets without `$0` (such as LSP call
/// completions `foo(${1:arg})`) and snippets with text following the cursor
/// get an implicit `$0` at the end of the inserted snippet, while an explicit
/// `$0` or a trailing bare `$1` is respected without adding a redundant stop.
#[test]
fn snippet_without_dollar_zero_tabs_to_end_of_inserted_text() {
    // Single placeholder inside call parens, with trailing comment already on the line.
    let mut e = editor_with("  # tail");
    (e.cursor_row, e.cursor_col) = (0, 0);
    e.expand_snippet("foo(${1:arg})", 0);
    assert_eq!(e.lines[0], "foo(arg)  # tail");
    assert_eq!(e.selection_text(), "arg");
    assert!(e.snippet_active());
    e.insert_str("value");
    assert!(e.snippet_next());
    assert_eq!(
        (e.cursor_row, e.cursor_col),
        (0, 10),
        "Tab lands right after `)`, before the pre-existing trailing comment"
    );
    assert!(!e.snippet_active());

    // Explicit $0 still wins and does not add an extra stop after it.
    let mut e = editor_with("");
    e.expand_snippet("try:\n    $0\nexcept ${1:Err}:", 0);
    assert_eq!(e.selection_text(), "Err");
    assert!(e.snippet_next());
    assert_eq!((e.cursor_row, e.cursor_col), (1, 4));
    assert!(!e.snippet_active());

    // Trailing zero-length stop already at the end of the snippet needs no extra Tab.
    let mut e = editor_with("");
    e.expand_snippet("return $1", 0);
    assert_eq!((e.cursor_row, e.cursor_col), (0, 7));
    assert!(!e.snippet_active());
}

#[test]
fn replacing_an_outer_placeholder_drops_the_stops_nested_in_it() {
    let mut e = editor_with("");
    e.expand_snippet("${1:foo(${2:x})} ${3:z}", 0);
    assert_eq!(e.selection_text(), "foo(x)");
    e.insert_str("bar");
    assert!(e.snippet_next());
    assert_eq!(
        e.selection_text(),
        "z",
        "the nested $2 went with its placeholder"
    );
    // A same-length replacement is still a replacement.
    let mut e = editor_with("");
    e.expand_snippet("${1:foo(${2:x})} ${3:z}", 0);
    e.insert_str("barbaz");
    assert!(e.snippet_next());
    assert_eq!(e.selection_text(), "z");
    // A plain Tab through an untouched placeholder keeps the nested stop.
    let mut e = editor_with("");
    e.expand_snippet("${1:foo(${2:x})} ${3:z}", 0);
    assert!(e.snippet_next());
    assert_eq!(e.selection_text(), "x");
}

/// #914: repeated tab stops mirror live via multi-cursor across same-line and
/// multi-line occurrences, keep later stop offsets exact, support bare repeats
/// inheriting the placeholder default, and collapse mirror carets on Tab/Esc.
#[test]
fn snippet_repeated_stops_mirror_live_and_shift_later_stops() {
    // 1. Same-line repeated placeholder + following stops (`<div class="box">hi</div>`).
    let mut e = editor_with("");
    e.expand_snippet("<${1:div} class=\"${2:box}\">${3:hi}</$1>$0", 0);
    assert_eq!(e.lines[0], "<div class=\"box\">hi</div>");
    assert!(e.has_multi_cursor(), "repeated $1 places a mirror caret");
    assert_eq!(e.selection_text(), "div");
    for c in "section".chars() {
        e.multi_insert_char(c);
    }
    assert_eq!(e.lines[0], "<section class=\"box\">hi</section>");
    assert!(e.snippet_next(), "advance to $2");
    assert!(!e.has_multi_cursor(), "single $2 collapses mirror carets");
    assert_eq!(e.selection_text(), "box");
    e.insert_str("card");
    assert!(e.snippet_next(), "advance to $3");
    assert_eq!(e.selection_text(), "hi");
    e.insert_str("hello");
    assert!(e.snippet_next(), "advance to $0");
    assert_eq!(e.lines[0], "<section class=\"card\">hello</section>");
    assert_eq!((e.cursor_row, e.cursor_col), (0, 37));
    assert!(!e.snippet_active());

    // 2. Multi-line repeated stop with indentation + paste into mirrors + Esc cancel.
    let mut e = editor_with("    ");
    (e.cursor_row, e.cursor_col) = (0, 4);
    e.expand_snippet("if ${1:cond}:\n\tprint($1)\n\t$2", 0);
    assert_eq!(
        e.lines,
        vec!["    if cond:", "        print(cond)", "        "]
    );
    assert!(e.has_multi_cursor());
    e.paste_str("ready", false);
    assert_eq!(
        e.lines,
        vec!["    if ready:", "        print(ready)", "        "]
    );
    assert!(e.snippet_next(), "advance to $2 on line 2");
    assert!(!e.has_multi_cursor());
    assert_eq!((e.cursor_row, e.cursor_col), (2, 8));

    // 3. Repeated final stop without `$0` gets implicit `$0` so Tab exits cleanly.
    let mut e = editor_with("");
    e.expand_snippet("$1 = $1", 0);
    assert!(e.has_multi_cursor());
    assert!(e.snippet_active());
    for c in "val".chars() {
        e.multi_insert_char(c);
    }
    assert_eq!(e.lines[0], "val = val");
    assert!(e.snippet_next());
    assert!(!e.has_multi_cursor());
    assert_eq!((e.cursor_row, e.cursor_col), (0, 9));
    assert!(!e.snippet_active());

    // 4. Cancelling a snippet while on a mirrored stop collapses its mirror carets.
    let mut e = editor_with("");
    e.expand_snippet("${1:x} = ${1:x} + 1", 0);
    assert!(e.has_multi_cursor());
    e.cancel_snippet();
    assert!(!e.snippet_active());
    assert!(!e.has_multi_cursor());

    // 5. $TM_CURRENT_WORD resolves the word under or right before the caret.
    let mut e = editor_with("total");
    (e.cursor_row, e.cursor_col) = (0, 5);
    e.expand_snippet(" -> $TM_CURRENT_WORD", 0);
    assert_eq!(e.lines[0], "total -> total");

    // 6. Clearing adjacent mirror placeholders (`${1:x}$1 ${2:next}`) keeps
    // both logical occurrences alive for subsequent typing and Tab navigation.
    let mut e = editor_with("");
    e.expand_snippet("${1:x}$1 ${2:next}", 0);
    assert_eq!(e.lines[0], "xx next");
    assert!(e.has_multi_cursor());
    e.multi_backspace();
    assert_eq!(e.lines[0], " next");
    assert!(e.has_multi_cursor(), "coincident mirror caret preserved");
    // Extra backspace at empty start stays a no-op and keeps both occurrences.
    e.multi_backspace();
    assert_eq!(e.lines[0], " next");
    for c in "ab".chars() {
        e.multi_insert_char(c);
    }
    assert_eq!(e.lines[0], "abab next");
    assert!(e.snippet_next(), "Tab still advances to $2");
    assert!(!e.has_multi_cursor());
    assert_eq!(e.selection_text(), "next");

    // Backspace then immediate Tab (leaving $1 empty) also reaches $2.
    let mut e = editor_with("");
    e.expand_snippet("${1:x}$1 ${2:next}", 0);
    e.multi_backspace();
    assert_eq!(e.lines[0], " next");
    assert!(e.snippet_next());
    assert_eq!(e.selection_text(), "next");

    // Initially empty adjacent mirrors (`$1$1 ${2:next}`) mirror typing and Tab.
    let mut e = editor_with("");
    e.expand_snippet("$1$1 ${2:next}", 0);
    assert!(e.has_multi_cursor());
    for c in "hi".chars() {
        e.multi_insert_char(c);
    }
    assert_eq!(e.lines[0], "hihi next");
    assert!(e.snippet_next());
    assert_eq!(e.selection_text(), "next");
}

#[test]
fn snippet_mirrors_preserve_surrounding_punctuation() {
    let mut e = editor_with("");
    e.auto_close_pairs = true;
    e.expand_snippet("f(${1:x}) = $1; ${2:next}", 0);
    e.multi_delete_forward();
    e.multi_backspace();
    e.multi_delete_forward();
    assert_eq!(e.lines, ["f() = ; next"]);
    e.multi_insert_char('(');
    assert_eq!(e.lines, ["f(() = (; next"]);
    e.multi_backspace();
    e.multi_insert_char('z');
    assert_eq!(e.lines, ["f(z) = z; next"]);
    assert!(e.snippet_next());
    assert_eq!(e.selection_text(), "next");
}

/// A multiline paste changes the row and column of every following stop.
#[test]
fn snippet_mirrors_multiline_paste_and_undo_as_one_edit() {
    let mut e = editor_with("");
    e.expand_snippet("let ${1:x} = $1; ${2:end}$0", 0);
    e.paste_str("α\r\nβ", false);
    assert_eq!(e.lines, ["let α", "β = α", "β; end"]);
    assert!(e.snippet_next());
    assert_eq!(e.selection_text(), "end");
    assert_eq!((e.cursor_row, e.cursor_col), (2, 6));
    assert!(e.snippet_next());
    assert!(e.undo());
    assert_eq!(e.lines, ["let x = x; end"]);
    assert!(e.redo());
    assert_eq!(e.lines, ["let α", "β = α", "β; end"]);
}

/// Skipping an outer stop visits its mirrored inner stops. Overwriting it
/// discards every nested selection, leaving the next independent stop.
#[test]
fn snippet_nested_mirrors_follow_skips_and_replacements() {
    let mut e = editor_with("");
    e.expand_snippet("${1:box(${2:x})} $1 ${3:done}$0", 0);
    assert_eq!(e.lines, ["box(x) box(x) done"]);
    assert!(e.snippet_next());
    assert!(e.has_multi_cursor());
    assert_eq!(e.selection_text(), "x");
    e.multi_insert_char('名');
    e.multi_insert_char('前');
    assert_eq!(e.lines, ["box(名前) box(名前) done"]);
    assert!(e.snippet_next());
    assert_eq!(e.selection_text(), "done");
    let mut e = editor_with("");
    e.expand_snippet("${1:box(${2:x})} $1 ${3:done}$0", 0);
    e.multi_insert_char('n');
    assert!(e.snippet_next());
    assert_eq!(e.selection_text(), "done");
    assert_eq!(e.lines, ["n n done"]);
    assert!(!e.has_multi_cursor());
}

#[test]
fn snippet_mirrors_selected_text_at_the_beginning_of_the_replaced_range() {
    let mut e = editor_with("a 🎯 b");
    e.selection = Some(EditorSelection {
        anchor: (0, 2),
        head: (0, 3),
    });
    e.cursor_col = 3;
    e.expand_snippet("${1:$TM_SELECTED_TEXT}/$1$0", 0);
    assert_eq!(e.lines, ["a 🎯/🎯 b"]);
    assert_eq!(e.selection_text(), "🎯");
    e.multi_insert_char('x');
    assert_eq!(e.lines, ["a x/x b"]);
    assert!(e.snippet_next());
    assert_eq!((e.cursor_row, e.cursor_col), (0, 5));
}

/// On-type formatting (#254) keys off real keystrokes only: the typed
/// paths (`insert_char`, auto-pairs included, and `insert_newline`)
/// record the trigger, while paste/snippet insertion through
/// `insert_str` must not — VS Code never fires formatOnType on paste.
#[test]
fn typing_records_last_typed_but_paste_does_not() {
    let mut e = editor_with("");
    e.insert_char(';');
    assert_eq!(e.last_typed, Some((';', e.edit_seq)));
    e.insert_newline();
    assert_eq!(e.last_typed, Some(('\n', e.edit_seq)));
    e.auto_close_pairs = true;
    e.insert_char('(');
    assert_eq!(
        e.last_typed,
        Some(('(', e.edit_seq)),
        "an auto-paired opener is still a keystroke"
    );
    // Typing the closer over the auto-inserted one moves the caret but
    // changes no content, so the seq deliberately stays put: `edit_seq`
    // means "buffer content unchanged", and an in-flight formatting
    // reply computed against byte-identical text is still safe to apply.
    let seq_before_typeover = e.edit_seq;
    e.insert_char(')');
    assert_eq!(
        e.last_typed,
        Some((')', seq_before_typeover)),
        "a type-over records the keystroke against the unchanged seq"
    );
    assert_eq!(
        e.edit_seq, seq_before_typeover,
        "caret-only motion must not masquerade as a buffer edit"
    );
    let before = e.last_typed;
    e.insert_str("let x = 1;");
    assert_eq!(e.last_typed, before, "paste must not count as typing");
    e.multi_insert_char(';');
    assert_eq!(
        e.last_typed, before,
        "multi-cursor typing must not arm the trigger: one reply cannot \
             be right at every caret"
    );
    assert_ne!(
        e.last_typed.unwrap().1,
        e.edit_seq,
        "and the stale record can no longer match the buffer seq"
    );
}

/// UTF-16 mapping for LSP positions: characters count by UTF-16 code
/// units, and an empty buffer (a fresh scratch tab before any edit)
/// answers the origin instead of panicking.
#[test]
fn pos_to_utf16_counts_utf16_units_and_survives_an_empty_buffer() {
    let e = editor_with("日本🙂x");
    assert_eq!(e.pos_to_utf16(0, 0), (0, 0));
    assert_eq!(e.pos_to_utf16(0, 2), (0, 2));
    assert_eq!(e.pos_to_utf16(0, 3), (0, 4), "🙂 is a surrogate pair");
    assert_eq!(e.pos_to_utf16(0, 4), (0, 5));
    assert_eq!(e.pos_to_utf16(9, 99), (0, 5), "past-the-end clamps");
    let mut empty = Editor::new();
    empty.lines.clear();
    assert_eq!(empty.pos_to_utf16(0, 0), (0, 0));
}

/// #288: every position-carrying LSP request sends UTF-16 columns and every
/// server answer comes back in them, so the two conversions must be exact
/// inverses. A char column used raw as UTF-16 (or the reverse) lands the
/// caret to the LEFT of the symbol on any line with a surrogate pair, which
/// is what made hover/definition/completion miss on emoji lines.
#[test]
fn utf16_and_char_columns_round_trip_across_surrogate_pairs() {
    let e = editor_with("let 🙂 = 🙂🙂;");
    let chars = e.lines[0].chars().count();
    for col in 0..=chars {
        let (_, u16col) = e.pos_to_utf16(0, col);
        assert_eq!(
            e.utf16_col_to_char_pub(0, u16col),
            col,
            "char col {col} must survive the round trip"
        );
    }
    // The divergence the bug rode on: past three surrogate pairs the UTF-16
    // column runs three units ahead of the character column.
    let (_, after_three) = e.pos_to_utf16(0, 10);
    assert_eq!(after_three, 13, "each pair costs one extra unit");
    assert_eq!(
        e.utf16_col_to_char_pub(0, 10),
        9,
        "reading a UTF-16 column as a char column would slip two to the left"
    );
}

/// A failed revert must not launder the buffer clean: clearing `dirty`
/// before the fallible reload meant a file deleted between the conflict
/// popup and the Enter left unsaved edits flagged clean — the tab lost
/// its unsaved marker, auto-save ignored it, and the next FS sweep
/// silently auto-reverted the edits when the file reappeared.
#[test]
fn a_failed_revert_keeps_the_buffer_dirty() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("gone.txt");
    std::fs::write(&path, "disk\n").unwrap();
    let mut e = Editor::new();
    e.open(&path).unwrap();
    e.insert_char('x');
    assert!(e.dirty, "staging: unsaved edits");
    std::fs::remove_file(&path).unwrap();
    assert!(e.revert_to_disk().is_err(), "staging: the reload fails");
    assert!(
        e.dirty,
        "a failed reload must keep the unsaved edits marked dirty"
    );
}

/// A snippet stop can outlive its row: rows deleted mid-session (the
/// backspace join) leave later stops pointing past the end of the
/// buffer, and Tab then planted a selection on the vanished row — the
/// next edit indexed `lines[row]` out of bounds and panicked the TUI.
#[test]
fn a_snippet_stop_on_a_deleted_row_cannot_plant_a_selection_out_of_bounds() {
    let mut e = editor_with("");
    e.insert_str("try");
    e.expand_snippet(
        "try:\n    ${1:pass}\nexcept ${2:Exception}:\n    ${3:raise}",
        3,
    );
    assert!(e.snippet_active());
    assert_eq!(e.selection_text(), "pass");
    // Delete the placeholder, its indent, and the row join — the buffer
    // shrinks below stop $3's recorded row, and backspace keeps the
    // session alive by design.
    for _ in 0..6 {
        e.backspace();
    }
    assert!(e.lines.len() < 4, "staging: a row was joined away");
    e.snippet_next();
    e.snippet_next();
    // The next edit must not panic on a selection past the buffer end.
    e.insert_char('x');
}

/// A reused tab (the preview tab navigating file to file) must drop its
/// collab attachment when it loads a DIFFERENT path: the old generation
/// belongs to another file's doc, and keeping it lets the next collab
/// tick broadcast this file's disk text as edits to that doc. A
/// same-path reload keeps the attachment on purpose — that is how an
/// owner's reload-diff (external change, Replace All) converges as ops.
#[test]
fn open_resets_collab_attachment_only_on_a_path_change() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.txt");
    let b = tmp.path().join("b.txt");
    std::fs::write(&a, "aaa").unwrap();
    std::fs::write(&b, "bbb").unwrap();
    let mut e = Editor::new();
    e.open(&a).unwrap();
    e.collab_doc_gen = 7;
    e.collab_synced_seq = 3;
    e.open(&b).unwrap();
    assert_eq!(
        e.collab_doc_gen, 0,
        "opening another path must detach the buffer from the old doc"
    );
    assert_eq!(
        e.collab_synced_seq, e.edit_seq,
        "a fresh open has nothing pending to extract"
    );
    e.collab_doc_gen = 7;
    e.open(&b).unwrap();
    assert_eq!(
        e.collab_doc_gen, 7,
        "a same-path reload must keep its attachment so the reload broadcasts as edits"
    );
}

/// #928: a snippet expanded in an undo group removes its typed prefix
/// in that group too, so one Undo brings the prefix back with the body
/// gone, not an empty line.
#[test]
fn a_grouped_snippet_undoes_its_prefix_removal_with_its_body() {
    let mut e = editor_with("");
    e.insert_str("for");
    e.expand_snippet_with_in("for ${1:i} in ${2:xs}:", 3, &|_| None, Some(9));
    assert_eq!(e.lines[0], "for i in xs:");
    assert!(e.undo());
    assert_eq!(e.lines[0], "for", "one undo restores the typed prefix");
}

#[test]
fn snippet_indents_continuation_lines_to_the_caret() {
    let mut e = editor_with("    ");
    e.cursor_row = 0;
    e.cursor_col = 4;
    e.expand_snippet("if x:\n    $0", 0);
    assert_eq!(e.lines[0], "    if x:");
    assert_eq!(
        e.lines[1], "        ",
        "continuation line keeps the 4-space block indent plus its own"
    );
}

/// #1554: a snippet body's `\t` is one indent level (VS Code's
/// convention) and was inserted as a literal tab, leaving a tab after
/// spaces in a space-indented file (ruff W191 / E101). It becomes the
/// buffer's indent unit, and the tab stop on that line moves with it.
#[test]
fn a_snippet_tab_becomes_the_buffers_indent_unit() {
    let mut e = editor_with("def run():\n    ");
    e.lang = Some(LangKind::Python);
    e.cursor_row = 1;
    e.cursor_col = 4;
    e.expand_snippet("if __name__ == \"__main__\":\n\t${1:main()}", 0);
    assert_eq!(e.lines[1], "    if __name__ == \"__main__\":");
    assert_eq!(
        e.lines[2], "        main()",
        "four spaces of block indent, four for the tab"
    );
    assert_eq!((e.cursor_row, e.cursor_col), (2, 14));
    assert_eq!(
        e.selection_text(),
        "main()",
        "the stop still selects its placeholder"
    );
}

/// #1554: nested levels (`\t\t`) each become a unit, and a stop past
/// the indentation on such a line lands on its text.
#[test]
fn nested_snippet_tabs_each_become_an_indent_unit() {
    let mut e = editor_with("");
    e.lang = Some(LangKind::Python);
    e.expand_snippet(
        "try:\n\tfor x in xs:\n\t\t${1:pass}\nexcept ${2:E}:\n\t${0}",
        0,
    );
    assert_eq!(
        e.lines,
        vec![
            "try:",
            "    for x in xs:",
            "        pass",
            "except E:",
            "    "
        ]
    );
    assert_eq!(e.selection_text(), "pass");
}

/// Negative: a tab-indented buffer keeps the body's tabs, and a tab
/// inside a line (not leading) is left alone in any buffer.
#[test]
fn snippet_tabs_stay_tabs_in_a_tab_indented_buffer_and_mid_line() {
    let mut e = editor_with("func f() {\n\t\n}");
    e.set_indent_style(IndentStyle {
        width: 4,
        use_spaces: false,
    });
    e.cursor_row = 1;
    e.cursor_col = 1;
    e.expand_snippet("if x {\n\t${1:y}\n}", 0);
    assert_eq!(e.lines[1], "\tif x {");
    assert_eq!(e.lines[2], "\t\ty");
    assert_eq!(e.selection_text(), "y");

    let mut e = editor_with("");
    e.lang = Some(LangKind::Python);
    e.expand_snippet("a\tb\n\tc\td", 0);
    assert_eq!(e.lines, vec!["a\tb", "    c\td"]);
}

#[test]
fn current_line_blame_annotation_reads_author_age_and_summary() {
    let mut e = editor_with("one\ntwo\n");
    e.path = Some(PathBuf::from("f.rs"));
    e.set_blame(
        PathBuf::from("f.rs"),
        Some(blame_of(vec![
            blame_line("Vitali", "fix: the thing", 90, false),
            blame_line("Alice", "feat: two", 7200, false),
        ])),
    );
    e.cursor_row = 0;
    assert_eq!(
        e.current_line_blame_annotation().as_deref(),
        Some("Vitali, 1 minute ago • fix: the thing")
    );
    e.cursor_row = 1;
    assert_eq!(
        e.current_line_blame_annotation().as_deref(),
        Some("Alice, 2 hours ago • feat: two")
    );
}

#[test]
fn blame_is_not_shown_on_a_row_that_holds_another_lines_text() {
    let mut e = editor_with("one\ntwo\nthree\n");
    e.path = Some(PathBuf::from("f.rs"));
    let commits = ["A", "B", "C"].map(|author| blame_line(author, "s", 90, false));
    e.set_blame(
        PathBuf::from("f.rs"),
        Some(crate::git::Blame::new(
            commits.to_vec(),
            Some(PackedLines::from(&["one", "two", "three"][..])),
        )),
    );
    // A cut and paste that keeps the count: `one` moved to the end.
    e.lines = vec!["two".into(), "three".into(), "one".into()];
    e.cursor_row = 0;
    assert_eq!(e.current_line_blame_annotation(), None);
}

#[test]
fn current_line_blame_annotation_marks_uncommitted_lines() {
    let mut e = editor_with("edited\n");
    e.path = Some(PathBuf::from("f.rs"));
    e.set_blame(
        PathBuf::from("f.rs"),
        Some(blame_of(vec![blame_line(
            "Not Committed Yet",
            "x",
            0,
            true,
        )])),
    );
    e.cursor_row = 0;
    assert_eq!(
        e.current_line_blame_annotation().as_deref(),
        Some("Uncommitted changes")
    );
}

#[test]
fn current_line_blame_annotation_is_none_when_disabled_or_unavailable() {
    let mut e = editor_with("one\n");
    e.path = Some(PathBuf::from("f.rs"));
    // No blame fetched yet.
    assert!(e.current_line_blame_annotation().is_none());
    e.set_blame(
        PathBuf::from("f.rs"),
        Some(blame_of(vec![blame_line("V", "s", 5, false)])),
    );
    e.blame_enabled = false;
    assert!(
        e.current_line_blame_annotation().is_none(),
        "the toggle suppresses the annotation without dropping the data"
    );
    // A cursor past the blamed range (line added after the fetch) is safe.
    e.blame_enabled = true;
    e.cursor_row = 9;
    assert!(e.current_line_blame_annotation().is_none());
}

/// A blame reply fetched for one file must never paint on another: the
/// preview tab is reused across files, and the async refetch takes frames
/// to land, so a same-line-count neighbour would wear the old blame.
#[test]
fn blame_for_another_file_never_paints_on_this_one() {
    let mut e = editor_with("one\ntwo\n");
    e.path = Some(PathBuf::from("a.rs"));
    e.set_blame(
        PathBuf::from("a.rs"),
        Some(blame_of(vec![
            blame_line("Alice", "s", 5, false),
            blame_line("Alice", "s", 5, false),
        ])),
    );
    e.path = Some(PathBuf::from("b.rs"));
    assert!(
        e.current_line_blame_annotation().is_none(),
        "a.rs blame painted on b.rs while its own fetch was still in flight"
    );
}

#[test]
fn opening_a_fifo_is_refused_instead_of_blocking() {
    let dir = tempfile::tempdir().unwrap();
    let fifo = dir.path().join("pipe");
    let made = std::process::Command::new("mkfifo").arg(&fifo).status();
    if !made.is_ok_and(|s| s.success()) {
        eprintln!("skipping: mkfifo unavailable");
        return;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut e = Editor::new();
        let _ = tx.send(e.open(&fifo).map_err(|e| e.to_string()));
    });
    let result = rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("open returned instead of blocking on the pipe");
    assert!(result.unwrap_err().contains("not a regular file"));
}

#[test]
fn deleting_closes_clean_tabs_under_the_path_and_keeps_dirty_ones() {
    let mut tabs = EditorTabs::new();
    tabs.add_tab_with_path(PathBuf::from("/w/dir/a.rs"));
    tabs.add_tab_with_path(PathBuf::from("/w/dir/sub/b.rs"));
    tabs.editors[2].dirty = true;
    tabs.add_tab_with_path(PathBuf::from("/w/other.rs"));
    tabs.add_tab_with_path(PathBuf::from("/w/dirt.rs"));
    assert_eq!(tabs.close_clean_tabs_under(Path::new("/w/dir")), 1);
    let left: Vec<_> = tabs.editors.iter().filter_map(|e| e.path.clone()).collect();
    assert_eq!(
        left,
        vec![
            PathBuf::from("/w/dir/sub/b.rs"),
            PathBuf::from("/w/other.rs"),
            PathBuf::from("/w/dirt.rs"),
        ]
    );
}

/// #258: every diff opener must apply the configured default, not just
/// the HEAD-vs-working one. `open_diff` backs the Compare actions, and
/// missing the setter there meant Compare always started in `Off`
/// regardless of config (caught in review on #292).
#[test]
fn every_diff_opener_applies_the_configured_whitespace_default() {
    use crate::widgets::diff::DiffWhitespace;
    let tmp = tempfile::TempDir::new().unwrap();
    let a = tmp.path().join("a.txt");
    let b = tmp.path().join("b.txt");
    std::fs::write(&a, "x = 1;\n").unwrap();
    std::fs::write(&b, "    x = 1;\n").unwrap();

    // The openers live on EditorTabs, which derefs to the active tab, so
    // the default is read from the tab the app syncs it onto.
    let mut tabs = EditorTabs::new();
    tabs.editors[tabs.active].diff_ws_default = DiffWhitespace::Leading;

    // Compare two explorer files.
    tabs.open_diff(&a, &b).unwrap();
    assert_eq!(
        tabs.diff.as_ref().unwrap().ws_mode,
        DiffWhitespace::Leading,
        "open_diff (the Compare actions) must honour the default"
    );

    // HEAD-vs-working, the other user-facing entry point.
    let mut t2 = EditorTabs::new();
    t2.editors[t2.active].diff_ws_default = DiffWhitespace::All;
    t2.open_head_diff_with_text(a.clone(), "x = 1;\n", &b, true)
        .unwrap();
    assert_eq!(
        t2.diff.as_ref().unwrap().ws_mode,
        DiffWhitespace::All,
        "the HEAD diff must honour it too"
    );
}

/// Opening a real file into an editor showing a diff must drop the diff
/// view, or a restore-then-reload keeps rendering the stale side-by-side.
#[test]
fn opening_a_real_file_clears_a_stale_diff_view() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("a.txt");
    std::fs::write(&path, "disk\n").unwrap();
    let mut e = Editor::new();
    e.diff = Some(crate::widgets::diff::DiffData::build_unified_deletion(
        path.clone(),
        "old\n",
    ));
    e.open(&path).unwrap();
    assert!(
        e.diff.is_none(),
        "the stale diff kept rendering over the freshly opened file"
    );
}

/// Deduping a snapshot/HEAD diff onto an existing tab must not destroy a
/// dirty buffer: the TIMELINE always targets the file being edited, so
/// replacing the tab wholesale silently discards unsaved edits.
#[test]
fn a_head_diff_never_replaces_a_dirty_tab_in_place() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("a.txt");
    std::fs::write(&path, "disk\n").unwrap();
    let mut tabs = EditorTabs::new();
    tabs.open(&path).unwrap();
    tabs.lines[0].push('x');
    tabs.dirty = true;
    tabs.open_head_diff_with_text(
        PathBuf::from("a.txt (local snapshot)"),
        "old\n",
        &path,
        false,
    )
    .unwrap();
    assert!(
        tabs.editors
            .iter()
            .any(|e| e.dirty && e.diff.is_none() && e.lines[0] == "diskx"),
        "the dirty buffer was destroyed by the snapshot diff"
    );
    assert!(
        tabs.editors.iter().any(|e| e.diff.is_some()),
        "staging: the diff itself still opened in some tab"
    );
}

#[test]
fn disabling_the_csv_viewer_opens_the_file_as_plain_text() {
    // A .csv opens in the inline sheet viewer by default, but when the CSV
    // extension is disabled in the Extensions panel the same file must fall
    // through to a normal text buffer (no sheet, raw rows as lines).
    let f = tempfile::Builder::new()
        .suffix(".csv")
        .tempfile()
        .expect("temp csv");
    std::fs::write(f.path(), "a,b\n1,2\n").expect("write csv");

    let mut on = Editor::new();
    on.open(f.path()).expect("open with viewer enabled");
    assert!(on.sheet.is_some(), "enabled CSV viewer renders the sheet");

    let mut off = Editor::new();
    off.csv_viewer_enabled = false;
    off.open(f.path()).expect("open with viewer disabled");
    assert!(
        off.sheet.is_none(),
        "disabled CSV viewer must not build a sheet"
    );
    assert_eq!(
        off.lines,
        vec!["a,b".to_string(), "1,2".to_string()],
        "disabled CSV viewer opens the raw rows as text lines"
    );
}

/// A whole-buffer swap leaves no stale attribution behind (#349).
///
/// A reload replaces `lines` outright, and the map described the text
/// that was replaced; keeping it would credit lines to whoever wrote the
/// buffer's PREVIOUS contents, the invariant's worst form, because
/// nothing about the resulting overlay looks wrong. An undo swaps the
/// buffer too, but brings back the map of the text it brings back:
/// here that text had no attribution, so none is left behind.
#[test]
fn a_whole_buffer_swap_forgets_the_old_attributions() {
    let mut ed = Editor::new();
    ed.lines = vec![String::from("a"), String::from("b")];
    ed.cursor_row = 0;
    ed.cursor_col = 0;
    ed.insert_str_as("x\ny", crate::provenance::Seat::Navigator);
    assert!(
        ed.provenance.attributed() > 0,
        "staging: something is attributed before the swap"
    );

    ed.undo();
    assert_eq!(
        ed.provenance.attributed(),
        0,
        "undo left a map describing text that is gone: {:?}",
        ed.provenance
    );

    // A reload is the same shape: `load_text` replaces the buffer, so
    // whatever the map said described the file's previous contents.
    let mut re = Editor::new();
    re.lines = vec![String::from("old")];
    re.cursor_row = 0;
    re.cursor_col = 0;
    re.insert_str_as("mine", crate::provenance::Seat::Me);
    assert!(re.provenance.attributed() > 0, "staging: attributed");
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("other.txt");
    std::fs::write(&f, "entirely different\ntext\n").unwrap();
    re.open(&f).unwrap();
    assert_eq!(
        re.provenance.attributed(),
        0,
        "a reload kept attributions for text it replaced: {:?}",
        re.provenance
    );
}

/// An undo/redo cycle restores the provenance the buffer had at each
/// step (#349, criterion 2): the snapshot carries the map, so undoing an
/// edit brings back the attributions of the text it brings back, and
/// redoing brings back the edit's own. Distinguishable seats per line,
/// or a seat landing on the wrong line would be invisible.
#[test]
fn an_undo_cycle_restores_the_provenance_of_each_step() {
    use crate::provenance::Seat;
    let mut ed = Editor::new();
    ed.lines = vec![String::from("a"), String::from("b")];
    ed.provenance.record(0..1, Seat::Peer(String::from("ada")));
    ed.provenance.record(1..2, Seat::Generated);
    ed.cursor_row = 1;
    ed.cursor_col = 0;
    ed.insert_str_as("x\n", Seat::Navigator);
    assert_eq!(ed.lines, vec!["a", "x", "b"], "staging: the edit landed");
    // Inserting at column 0 splits `b`, and a split credits both halves
    // to the splitting seat (the shipped rule), so `b` reads Navigator
    // now; the undo below must bring back the Generated it had.
    assert_eq!(
        ed.provenance.seat(1),
        Some(&Seat::Navigator),
        "staging: attributed"
    );
    assert_eq!(
        ed.provenance.seat(2),
        Some(&Seat::Navigator),
        "staging: the split half too"
    );

    assert!(ed.undo(), "the edit undoes");
    assert_eq!(ed.lines, vec!["a", "b"]);
    assert_eq!(
        ed.provenance.seat(0),
        Some(&Seat::Peer(String::from("ada"))),
        "undo restores the first line's seat: {:?}",
        ed.provenance
    );
    assert_eq!(
        ed.provenance.seat(1),
        Some(&Seat::Generated),
        "and the second line's, which the edit had moved: {:?}",
        ed.provenance
    );

    assert!(ed.redo(), "the edit redoes");
    assert_eq!(ed.lines, vec!["a", "x", "b"]);
    assert_eq!(
        ed.provenance.seat(1),
        Some(&Seat::Navigator),
        "redo restores the edit's seat"
    );
    assert_eq!(
        ed.provenance.seat(2),
        Some(&Seat::Navigator),
        "and the split half's, exactly as the edit left it"
    );
}

/// Splitting a line attributes BOTH halves to the seat that split it,
/// and that is deliberate (#349).
///
/// It looks wrong on first read — the tail is someone else's text — but
/// the line they wrote no longer exists. Neither half is a line they
/// wrote, so crediting them would be the wrong answer in the other
/// direction. Pinned with this note so the next reader finds the
/// reasoning rather than filing it as a bug.
#[test]
fn splitting_a_line_gives_both_halves_to_the_splitting_seat() {
    let mut ed = Editor::new();
    ed.lines = vec![String::from("hello world")];
    ed.provenance
        .record(0..1, crate::provenance::Seat::Peer(String::from("ada")));
    ed.cursor_row = 0;
    ed.cursor_col = 5;
    ed.insert_str_as("\n", crate::provenance::Seat::Me);

    assert_eq!(
        ed.lines,
        vec![String::from("hello"), String::from(" world")]
    );
    assert_eq!(ed.provenance.seat(0), Some(&crate::provenance::Seat::Me));
    assert_eq!(
        ed.provenance.seat(1),
        Some(&crate::provenance::Seat::Me),
        "the tail is a NEW line, not ada's old one"
    );
}

/// Inserted text is attributed to the seat that inserted it, and
/// nothing else in the buffer is (#349).
///
/// Asserted as a contrast: an untouched line beside the written ones,
/// because "the new lines are attributed" passes just as well against an
/// implementation that attributes the whole buffer to whoever edited
/// last — which is precisely the wrong answer this feature exists to
/// avoid giving.
#[test]
fn inserted_text_carries_the_seat_that_wrote_it() {
    let mut ed = Editor::new();
    ed.lines = vec![String::from("existing"), String::from("tail")];
    ed.cursor_row = 1;
    ed.cursor_col = 0;

    ed.insert_str_as("one\ntwo", crate::provenance::Seat::Navigator);

    assert_eq!(
        ed.provenance.seat(1),
        Some(&crate::provenance::Seat::Navigator),
        "the first inserted line is the navigator's"
    );
    assert_eq!(
        ed.provenance.seat(2),
        Some(&crate::provenance::Seat::Navigator),
        "and so is the second"
    );
    // The line that was already there is NOT attributed: croft did not
    // watch it being written.
    assert_eq!(
        ed.provenance.seat(0),
        None,
        "a pre-existing line must not inherit the editing seat"
    );

    // An insert into an EMPTY buffer: `insert_char_raw` pushes the first
    // line, so the line count moves 0 -> 1 and the recorded range covers
    // exactly the line that now exists. Worth pinning because reasoning
    // about it from the arithmetic alone gets it wrong — `added` looks
    // like 0 until you notice the push.
    let mut empty = Editor::new();
    empty.insert_str_as("hello", crate::provenance::Seat::Me);
    assert_eq!(empty.lines.len(), 1, "staging: the buffer has one line");
    assert_eq!(
        empty.provenance.seat(0),
        Some(&crate::provenance::Seat::Me),
        "the only line must be attributed"
    );
    assert_eq!(
        empty.provenance.attributed(),
        1,
        "and nothing beyond it: {:?}",
        empty.provenance
    );

    // Replacing a MULTI-LINE selection. `delete_selection_inner` runs
    // before the line-count snapshot, so `added` measures only the
    // insertion — but the lines the selection removed must lose their
    // attribution rather than carry it onto the replacement, which is
    // the invariant in its most tempting-to-break form.
    let mut sel = Editor::new();
    sel.lines = vec![
        String::from("keep"),
        String::from("gone one"),
        String::from("gone two"),
        String::from("tail"),
    ];
    // FOUR DISTINCT SEATS, deliberately. With one seat on every line a
    // misattribution is invisible — the wrong seat and the right one are
    // the same value — so the assertions below would pass against the
    // very bug they exist to catch. Only the count would fail.
    sel.provenance.record(0..1, crate::provenance::Seat::Me);
    sel.provenance
        .record(1..2, crate::provenance::Seat::Navigator);
    sel.provenance
        .record(2..3, crate::provenance::Seat::Agent(String::from("pane 2")));
    sel.provenance
        .record(3..4, crate::provenance::Seat::Peer(String::from("ada")));
    sel.cursor_row = 1;
    sel.cursor_col = 0;
    sel.selection = Some(EditorSelection {
        anchor: (1, 0),
        head: (2, 8),
    });
    sel.insert_str_as("replaced", crate::provenance::Seat::Generated);

    assert_eq!(
        sel.provenance.seat(0),
        Some(&crate::provenance::Seat::Me),
        "the line above the selection keeps its own seat"
    );
    assert_eq!(
        sel.provenance.seat(1),
        Some(&crate::provenance::Seat::Generated),
        "the replacement belongs to the seat that made it"
    );
    // The surviving `tail` was ada's. Before the fix it painted as the
    // AGENT — the seat of a line the selection destroyed — which is the
    // bug in the form that matters, and the form a same-seat fixture
    // cannot see.
    assert_eq!(
        sel.provenance.seat(2),
        Some(&crate::provenance::Seat::Peer(String::from("ada"))),
        "the surviving line kept its own seat, not a destroyed line's"
    );
    assert_eq!(
        sel.provenance.attributed(),
        sel.lines.len(),
        "one seat per line, none past the end: {:?}",
        sel.provenance
    );

    // A second seat writing elsewhere does not repaint the first's work.
    ed.cursor_row = 0;
    ed.cursor_col = 0;
    ed.insert_str_as("mine", crate::provenance::Seat::Me);
    assert_eq!(ed.provenance.seat(0), Some(&crate::provenance::Seat::Me));
    assert_eq!(
        ed.provenance.seat(2),
        Some(&crate::provenance::Seat::Navigator),
        "the navigator's lines kept their seat through another edit"
    );
}

#[test]
fn toggle_breakpoint_adds_then_removes_on_cursor_line() {
    let mut e = Editor::new();
    e.path = Some(PathBuf::from("/x/a.py"));
    e.lines = vec!["a".into(), "b".into(), "c".into()];
    e.cursor_row = 1; // 0-based row 1 => 1-based line 2
    // First toggle adds it (now_set = true).
    assert_eq!(
        e.toggle_breakpoint(),
        Some((PathBuf::from("/x/a.py"), 2, true))
    );
    assert_eq!(e.breakpoint_lines(Path::new("/x/a.py")), vec![2u32]);
    // Second toggle removes it (now_set = false).
    assert_eq!(
        e.toggle_breakpoint(),
        Some((PathBuf::from("/x/a.py"), 2, false))
    );
    assert!(e.breakpoint_lines(Path::new("/x/a.py")).is_empty());
}

#[test]
fn toggle_breakpoint_without_open_file_is_noop() {
    let mut e = Editor::new();
    assert_eq!(e.toggle_breakpoint(), None);
}

#[test]
fn removing_a_breakpoint_discards_its_logpoint_and_condition() {
    // F9 twice on a logpoint line reads as "remove, then set a plain
    // breakpoint" — but the orphaned message survived in
    // `breakpoint_logs` and re-attached on the next set, resurrecting a
    // logpoint that never pauses. Same leak for conditions.
    let path = PathBuf::from("/x/a.py");
    let mut e = Editor::new();
    e.path = Some(path.clone());
    e.lines = vec!["a".into(), "b".into(), "c".into()];
    e.toggle_breakpoint_line(2);
    e.breakpoint_logs
        .entry(path.clone())
        .or_default()
        .insert(2, String::from("x is {x}"));
    e.breakpoint_conditions
        .entry(path.clone())
        .or_default()
        .insert(2, String::from("x > 1"));
    e.toggle_breakpoint_line(2); // remove
    e.toggle_breakpoint_line(2); // re-add: a PLAIN breakpoint
    let lines = e.breakpoints.get(&path).cloned().unwrap();
    let specs = e.source_breakpoints(&path, &lines);
    assert_eq!(specs.len(), 1);
    assert_eq!(
        specs[0].log_message, None,
        "a re-added breakpoint must pause, not print"
    );
    assert_eq!(
        specs[0].condition, None,
        "a re-added breakpoint must be unconditional"
    );
}

#[test]
fn removing_a_breakpoint_drops_its_hit_condition() {
    let mut e = Editor::new();
    let p = PathBuf::from("/x/a.py");
    e.path = Some(p.clone());
    e.lines = vec!["a".into(), "b".into()];
    e.toggle_breakpoint_line(1);
    e.breakpoint_hit_conditions
        .entry(p.clone())
        .or_default()
        .insert(1, String::from(">= 5"));
    e.toggle_breakpoint_line(1);
    e.toggle_breakpoint_line(1);
    assert!(
        !e.breakpoint_hit_conditions.contains_key(&p),
        "a fresh breakpoint on the line must not inherit the old hit count"
    );
}

#[test]
fn toggle_breakpoint_line_targets_an_explicit_line_not_the_cursor() {
    let mut e = Editor::new();
    e.path = Some(PathBuf::from("/x/a.py"));
    e.lines = vec!["a".into(), "b".into(), "c".into()];
    e.cursor_row = 0; // cursor on line 1, but we target line 3
    assert_eq!(
        e.toggle_breakpoint_line(3),
        Some((PathBuf::from("/x/a.py"), 3, true))
    );
    assert_eq!(e.breakpoint_lines(Path::new("/x/a.py")), vec![3u32]);
    // Cursor never moved.
    assert_eq!(e.cursor_row, 0);
    // Toggling the same line removes it again.
    assert_eq!(
        e.toggle_breakpoint_line(3),
        Some((PathBuf::from("/x/a.py"), 3, false))
    );
    assert!(e.breakpoint_lines(Path::new("/x/a.py")).is_empty());
}

#[test]
fn gutter_line_at_maps_gutter_clicks_and_ignores_the_body() {
    let mut e = editor_with("a\nbb\nccc\ndddd\neeeee");
    e.last_inner = Rect {
        x: 0,
        y: 0,
        width: 80,
        height: 25,
    };
    e.last_gutter_width = 2; // text_x = 0 + 2 + 1 = 3
    // A click in the glyph margin / line-number columns maps to the line.
    assert_eq!(e.gutter_line_at(0, 0), Some(0), "col 0 is the glyph margin");
    assert_eq!(e.gutter_line_at(2, 2), Some(2), "col 2 is the line number");
    // The body (col >= text_x) is NOT the gutter.
    assert_eq!(e.gutter_line_at(3, 0), None, "col 3 is the text body");
    assert_eq!(e.gutter_line_at(10, 1), None, "deep in the body");
    // Past the last line there is no gutter target.
    assert_eq!(e.gutter_line_at(0, 20), None, "row past content");
}

#[test]
fn gutter_line_at_follows_vertical_scroll() {
    let mut e = editor_with("a\nbb\nccc\ndddd\neeeee");
    e.last_inner = Rect {
        x: 0,
        y: 0,
        width: 80,
        height: 25,
    };
    e.last_gutter_width = 2;
    e.scroll = 2;
    assert_eq!(
        e.gutter_line_at(1, 0),
        Some(2),
        "the top visible gutter row is buffer line scroll = 2"
    );
}

/// A bookmark editor over a real temp file: bookmarks are keyed by path,
/// so an unsaved scratch buffer cannot carry any.
fn bookmark_editor(lines: usize) -> (Editor, tempfile::NamedTempFile) {
    let f = NamedTempFile::new().unwrap();
    let body: String = (1..=lines).map(|i| format!("line {i}\n")).collect();
    std::fs::write(f.path(), &body).unwrap();
    let mut e = Editor::new();
    e.open(f.path()).unwrap();
    (e, f)
}

#[test]
fn toggling_a_bookmark_adds_then_removes_the_cursor_line() {
    let (mut e, _f) = bookmark_editor(10);
    e.cursor_row = 3; // 0-based; the mark is stored 1-based
    assert_eq!(e.toggle_bookmark(), Some(true), "first toggle sets it");
    assert_eq!(e.bookmarked_lines(), vec![4]);
    assert_eq!(e.toggle_bookmark(), Some(false), "second toggle clears it");
    assert!(e.bookmarked_lines().is_empty());
}

#[test]
fn a_bookmark_moves_with_its_line_on_move_line_down_and_back() {
    let (mut e, _f) = bookmark_editor(10);
    e.cursor_row = 3;
    e.toggle_bookmark();
    e.move_lines_down();
    assert_eq!(e.lines[4], "line 4");
    assert_eq!(e.bookmarked_lines(), vec![5]);
    e.move_lines_up();
    assert_eq!(e.bookmarked_lines(), vec![4]);
    // An in-place edit keeps the mark on its row.
    e.cursor_col = 0;
    e.insert_char('x');
    assert_eq!(e.bookmarked_lines(), vec![4]);
}

#[test]
fn breakpoints_and_their_conditions_follow_edits_like_bookmarks() {
    let (mut e, _tmp) = bookmark_editor(10);
    let f = e.path.clone().unwrap();
    e.toggle_breakpoint_line(4);
    e.breakpoint_conditions
        .entry(f.clone())
        .or_default()
        .insert(4, String::from("x > 1"));
    // Enter at the very top pushes every line down one.
    e.cursor_row = 0;
    e.cursor_col = 0;
    e.insert_newline();
    assert_eq!(e.breakpoint_lines(&f), vec![5]);
    assert_eq!(
        e.breakpoint_conditions[&f].get(&5).map(String::as_str),
        Some("x > 1")
    );
    // Moving the line carries its breakpoint along.
    e.cursor_row = 4;
    e.move_lines_down();
    assert_eq!(e.breakpoint_lines(&f), vec![6]);
    // Deleting the line drops it rather than leaving it on a neighbour.
    e.cursor_row = 5;
    e.selection = Some(EditorSelection {
        anchor: (5, 0),
        head: (6, 0),
    });
    e.backspace();
    assert!(
        e.breakpoint_lines(&f).is_empty(),
        "{:?}",
        e.breakpoint_lines(&f)
    );
}

#[test]
fn mirrored_edits_above_move_the_extra_carets_too() {
    let (mut e, _f) = bookmark_editor(5);
    e.cursor_row = 4;
    e.carets = vec![EditorSelection {
        anchor: (3, 0),
        head: (3, 0),
    }];
    let mut new = e.lines.clone();
    new.drain(0..2);
    assert!(e.mirror_lines_from(&new, 1, (0, 0)));
    assert_eq!(e.cursor_row, 2);
    assert_eq!(e.carets[0].head, (1, 0));
}

#[test]
fn clearing_the_last_bookmark_drops_the_files_entry_entirely() {
    let (mut e, f) = bookmark_editor(10);
    e.cursor_row = 0;
    e.toggle_bookmark();
    e.toggle_bookmark();
    assert!(
        !e.bookmarks.contains_key(f.path()),
        "an emptied set must be removed, not left as a hollow entry"
    );
}

#[test]
fn a_scratch_buffer_with_no_path_cannot_be_bookmarked() {
    let mut e = editor_with("a\nb\n");
    assert_eq!(e.toggle_bookmark(), None);
    assert!(e.bookmarked_lines().is_empty());
}

#[test]
fn bookmarks_report_ascending_regardless_of_the_order_they_were_set() {
    let (mut e, _f) = bookmark_editor(30);
    for row in [20, 4, 11] {
        e.cursor_row = row;
        e.toggle_bookmark();
    }
    assert_eq!(e.bookmarked_lines(), vec![5, 12, 21]);
}

#[test]
fn next_bookmark_walks_down_and_wraps_to_the_first() {
    let (mut e, _f) = bookmark_editor(40);
    for row in [4, 14, 29] {
        e.cursor_row = row;
        e.toggle_bookmark();
    }
    e.cursor_row = 0;
    assert_eq!(e.goto_next_bookmark(), Some(5));
    assert_eq!(e.cursor_row, 4);
    assert_eq!(e.goto_next_bookmark(), Some(15));
    assert_eq!(e.goto_next_bookmark(), Some(30));
    assert_eq!(
        e.goto_next_bookmark(),
        Some(5),
        "past the last mark it wraps to the top of the file"
    );
    assert_eq!(e.cursor_row, 4);
}

#[test]
fn previous_bookmark_walks_up_and_wraps_to_the_last() {
    let (mut e, _f) = bookmark_editor(40);
    for row in [4, 14, 29] {
        e.cursor_row = row;
        e.toggle_bookmark();
    }
    e.cursor_row = 39;
    assert_eq!(e.goto_prev_bookmark(), Some(30));
    assert_eq!(e.goto_prev_bookmark(), Some(15));
    assert_eq!(e.goto_prev_bookmark(), Some(5));
    assert_eq!(
        e.goto_prev_bookmark(),
        Some(30),
        "above the first mark it wraps to the bottom of the file"
    );
}

#[test]
fn navigating_with_no_bookmarks_reports_none_and_leaves_the_cursor() {
    let (mut e, _f) = bookmark_editor(10);
    e.cursor_row = 6;
    assert_eq!(e.goto_next_bookmark(), None);
    assert_eq!(e.goto_prev_bookmark(), None);
    assert_eq!(e.cursor_row, 6, "a failed jump must not move the cursor");
}

#[test]
fn a_lone_bookmark_on_the_cursors_own_line_still_reports_itself() {
    let (mut e, _f) = bookmark_editor(10);
    e.cursor_row = 5;
    e.toggle_bookmark();
    assert_eq!(
        e.goto_next_bookmark(),
        Some(6),
        "wrapping onto the only mark must report it, not look broken"
    );
    assert_eq!(e.goto_prev_bookmark(), Some(6));
}

#[test]
fn jumping_to_a_bookmark_drops_any_selection() {
    let (mut e, _f) = bookmark_editor(20);
    e.cursor_row = 15;
    e.toggle_bookmark();
    e.cursor_row = 0;
    e.selection = Some(EditorSelection {
        anchor: (0, 0),
        head: (0, 3),
    });
    e.goto_next_bookmark();
    assert!(
        e.selection.is_none(),
        "a jump is a navigation, not an extend"
    );
}

#[test]
fn clear_bookmarks_reports_how_many_it_removed() {
    let (mut e, _f) = bookmark_editor(20);
    for row in [1, 5, 9] {
        e.cursor_row = row;
        e.toggle_bookmark();
    }
    assert_eq!(e.clear_bookmarks(), 3);
    assert!(e.bookmarked_lines().is_empty());
    assert_eq!(e.clear_bookmarks(), 0, "clearing twice is a no-op");
}

#[test]
fn bookmarks_are_per_file_so_switching_tabs_keeps_each_files_marks() {
    let (mut e, first) = bookmark_editor(10);
    e.cursor_row = 2;
    e.toggle_bookmark();
    let second = NamedTempFile::new().unwrap();
    std::fs::write(second.path(), "x\ny\nz\n").unwrap();
    e.open(second.path()).unwrap();
    assert!(
        e.bookmarked_lines().is_empty(),
        "the second file starts unmarked"
    );
    e.cursor_row = 0;
    e.toggle_bookmark();
    e.open(first.path()).unwrap();
    assert_eq!(
        e.bookmarked_lines(),
        vec![3],
        "coming back restores the first file's marks"
    );
}

/// Set a bookmark on each 0-based row through the real toggle path.
fn mark_rows(e: &mut Editor, rows: &[usize]) {
    for &row in rows {
        e.cursor_row = row;
        e.cursor_col = 0;
        e.toggle_bookmark();
    }
}

/// Several edit paths change lines in more than one place and sync once
/// (multi-cursor line delete, LSP formatting, Replace All with newlines,
/// and their undo). A mark between two such regions must move by the
/// lines removed above it, not stay put because a single prefix/suffix
/// span swallowed it.
#[test]
fn bookmark_shift_follows_lines_through_a_multi_region_edit() {
    let old: Vec<String> = (1..=10).map(|i| format!("line {i}")).collect();
    let new: Vec<String> = old
        .iter()
        .filter(|l| *l != "line 2" && *l != "line 7")
        .cloned()
        .collect();
    let marks: std::collections::BTreeSet<usize> = [2, 5, 7, 9].into_iter().collect();
    let moved: Vec<usize> = shift_bookmark_lines(&marks, &old, &new)
        .into_iter()
        .collect();
    // `line 5` is now row 4 and `line 9` row 7; the marks on the two
    // deleted lines go with them.
    assert_eq!(moved, vec![4, 7]);
    assert_eq!(new[3], "line 5");
    assert_eq!(new[6], "line 9");
}

#[test]
fn bookmark_shift_a_newline_above_a_mark_pushes_it_down() {
    let (mut e, _f) = bookmark_editor(10);
    mark_rows(&mut e, &[1, 5]); // lines 2 and 6
    e.cursor_row = 2;
    e.cursor_col = 0;
    e.insert_newline();
    assert_eq!(
        e.bookmarked_lines(),
        vec![2, 7],
        "the mark above the edit stays, the one below follows its line"
    );
    assert!(e.is_bookmarked(6), "row 6 now holds `line 6`");
    assert_eq!(e.lines[6], "line 6");
}

#[test]
fn bookmark_shift_a_multi_line_paste_moves_marks_by_the_pasted_count() {
    let (mut e, _f) = bookmark_editor(10);
    mark_rows(&mut e, &[5]); // `line 6`
    e.cursor_row = 0;
    e.cursor_col = 0;
    e.insert_str("a\nb\nc\n");
    assert_eq!(e.lines[8], "line 6");
    assert_eq!(e.bookmarked_lines(), vec![9]);
}

#[test]
fn bookmark_shift_deleting_lines_drops_marks_inside_and_pulls_up_the_rest() {
    let (mut e, _f) = bookmark_editor(10);
    mark_rows(&mut e, &[2, 4, 8]); // lines 3, 5, 9
    e.cursor_row = 3;
    e.delete_lines(3); // removes lines 4, 5, 6
    assert_eq!(e.lines[5], "line 9");
    assert_eq!(
        e.bookmarked_lines(),
        vec![3, 6],
        "line 5 went with its line; line 9 is now line 6"
    );
}

#[test]
fn bookmark_shift_undo_and_redo_of_a_line_delete_move_marks_back_and_forth() {
    let (mut e, _f) = bookmark_editor(10);
    mark_rows(&mut e, &[8]); // `line 9`
    e.cursor_row = 3;
    e.delete_lines(3);
    assert_eq!(e.bookmarked_lines(), vec![6]);
    assert!(e.undo());
    assert_eq!(e.lines[8], "line 9");
    assert_eq!(e.bookmarked_lines(), vec![9], "undo restores the line");
    assert!(e.redo());
    assert_eq!(e.bookmarked_lines(), vec![6], "redo deletes it again");
}

#[test]
fn bookmark_shift_a_selection_delete_collapses_inner_marks_onto_the_join_line() {
    let (mut e, _f) = bookmark_editor(10);
    mark_rows(&mut e, &[3, 7]); // lines 4 and 8
    e.selection = Some(EditorSelection {
        anchor: (2, 2),
        head: (5, 1),
    });
    e.cursor_row = 5;
    e.cursor_col = 1;
    assert!(e.delete_selection());
    assert_eq!(e.lines[4], "line 8");
    assert_eq!(
        e.bookmarked_lines(),
        vec![3, 5],
        "line 4 folded into the join line 3; line 8 moved up by 3"
    );
}

#[test]
fn bookmark_shift_backspace_joining_lines_keeps_the_mark_on_the_join_line() {
    let (mut e, _f) = bookmark_editor(10);
    mark_rows(&mut e, &[4, 6]); // lines 5 and 7
    e.cursor_row = 4;
    e.cursor_col = 0;
    e.backspace();
    assert_eq!(e.lines[3], "line 4line 5");
    assert_eq!(e.bookmarked_lines(), vec![4, 6]);
}

#[test]
fn bookmark_shift_an_external_reload_that_shrinks_the_file_clamps_marks() {
    let (mut e, f) = bookmark_editor(10);
    mark_rows(&mut e, &[1, 9]); // lines 2 and 10
    std::fs::write(f.path(), "line 1\nline 2\nline 3\n").unwrap();
    assert!(matches!(e.reload_if_clean(), Some(Ok(()))));
    assert_eq!(e.lines.len(), 3);
    let marks = e.bookmarked_lines();
    assert!(
        marks.iter().all(|&l| l <= e.lines.len()),
        "no mark may outlive the buffer; was {marks:?}"
    );
    assert!(marks.contains(&2), "the untouched line keeps its mark");
    assert!(
        e.bookmarks.values().flatten().all(|&l| l <= 3),
        "the stored set is clamped too, not only the view"
    );
}

#[test]
fn bookmark_nav_next_wraps_after_a_delete_pulled_the_last_mark_up() {
    let (mut e, _f) = bookmark_editor(10);
    mark_rows(&mut e, &[1, 9]); // lines 2 and 10
    e.cursor_row = 3;
    e.delete_lines(3);
    e.cursor_row = e.lines.len() - 1; // `line 10`, now line 7
    assert_eq!(
        e.goto_next_bookmark(),
        Some(2),
        "from the last mark, next wraps to the first"
    );
    assert_eq!(e.cursor_row, 1);
}

#[test]
fn bookmark_nav_ignores_a_mark_past_the_end_of_the_buffer() {
    // Defence in depth for navigation itself: a stale mark beyond the
    // last line (however it got there) must not become a target the
    // jump clamps back onto the cursor's own row, which froze the ring.
    let (mut e, f) = bookmark_editor(10);
    mark_rows(&mut e, &[1]);
    e.bookmarks
        .get_mut(f.path())
        .expect("marked above")
        .insert(50);
    e.cursor_row = 9;
    assert_eq!(e.goto_next_bookmark(), Some(2), "wraps past the stale mark");
    e.cursor_row = 0;
    assert_eq!(
        e.goto_prev_bookmark(),
        Some(2),
        "prev wraps to the last in-range mark, not line 50"
    );
    assert_eq!(e.bookmarked_lines(), vec![2]);
}

#[test]
fn is_bookmarked_is_zero_based_to_match_the_render_loop() {
    let (mut e, _f) = bookmark_editor(10);
    e.cursor_row = 4; // stored as line 5
    e.toggle_bookmark();
    assert!(e.is_bookmarked(4), "0-based row 4 is the bookmarked line");
    assert!(
        !e.is_bookmarked(5),
        "off-by-one would light up the wrong row"
    );
}

/// #1625: a ghost continuation row of wide (CJK) characters is clipped
/// by terminal cells, so it never paints past the editor's own area.
#[test]
fn a_wide_character_ghost_row_stays_inside_the_editor() {
    let mut e = editor_with("x = 1");
    e.focused = true;
    e.cursor_row = 0;
    e.cursor_col = 5;
    let wide: String = "\u{4e2d}".repeat(60);
    e.ghost = Some(crate::inline_complete::Ghost::insert(
        0,
        5,
        e.edit_seq,
        format!("\n{wide}"),
    ));
    let area = Rect {
        x: 0,
        y: 0,
        width: 30,
        height: 10,
    };
    let mut buf = ratatui::buffer::Buffer::empty(Rect { width: 80, ..area });
    ratatui::widgets::Widget::render(&mut e, area, &mut buf);
    let row = (0..area.height)
        .find(|&y| (0..area.width).any(|x| buf[(x, y)].symbol() == "\u{4e2d}"))
        .expect("the ghost row is painted");
    for x in area.width..80 {
        assert_eq!(buf[(x, row)].symbol(), " ", "nothing painted at column {x}");
    }
}

#[test]
fn the_bookmark_flag_is_painted_in_the_left_glyph_margin() {
    let (mut e, _f) = bookmark_editor(5);
    e.cursor_row = 1; // line 2
    e.toggle_bookmark();
    let area = Rect {
        x: 0,
        y: 0,
        width: 30,
        height: 10,
    };
    let mut buf = ratatui::buffer::Buffer::empty(area);
    ratatui::widgets::Widget::render(&mut e, area, &mut buf);
    let row = e.last_inner.y + 1; // line 2 is the 2nd content row
    assert_eq!(
        buf[(e.last_inner.x, row)].symbol(),
        "\u{2691}",
        "the flag belongs in the sign margin at inner.x"
    );
    let unmarked = e.last_inner.y + 2; // line 3 carries no mark
    assert_ne!(buf[(e.last_inner.x, unmarked)].symbol(), "\u{2691}");
}

#[test]
fn a_breakpoint_outranks_a_bookmark_in_the_shared_sign_cell() {
    let (mut e, f) = bookmark_editor(5);
    e.cursor_row = 1;
    e.toggle_bookmark();
    e.breakpoints
        .entry(f.path().to_path_buf())
        .or_default()
        .insert(2); // same line
    let area = Rect {
        x: 0,
        y: 0,
        width: 30,
        height: 10,
    };
    let mut buf = ratatui::buffer::Buffer::empty(area);
    ratatui::widgets::Widget::render(&mut e, area, &mut buf);
    assert_eq!(
        buf[(e.last_inner.x, e.last_inner.y + 1)].symbol(),
        "\u{25cf}",
        "debugger state must never be hidden behind a reader's own mark"
    );
}

#[test]
fn breakpoint_glyph_sits_in_left_margin_not_over_the_line_number() {
    let f = NamedTempFile::new().unwrap();
    std::fs::write(f.path(), "aaa\nbbb\nccc\n").unwrap();
    let mut ed = Editor::new();
    ed.open(f.path()).unwrap();
    ed.breakpoints
        .entry(f.path().to_path_buf())
        .or_default()
        .insert(2); // breakpoint on line 2
    let area = Rect {
        x: 0,
        y: 0,
        width: 30,
        height: 10,
    };
    let mut buf = ratatui::buffer::Buffer::empty(area);
    ratatui::widgets::Widget::render(&mut ed, area, &mut buf);
    // The editor insets by a 1-col border, so inner.x == 1 and content rows
    // start at y == 1; line 2 is therefore at y == 2.
    let inner_x = ed.last_inner.x;
    let gutter = ed.last_gutter_width;
    let row = ed.last_inner.y + 1; // line 2 is the 2nd content row
    let mut line = String::new();
    for x in 0..area.width {
        line.push_str(buf[(x, row)].symbol());
    }
    // The dot lives in the far-left glyph margin...
    assert_eq!(
        buf[(inner_x, row)].symbol(),
        "●",
        "breakpoint dot must be in the left glyph margin; row was {line:?}"
    );
    // ...the line number is right-aligned after the margin (its last digit
    // sits one cell before the gutter's trailing space) and is intact...
    assert_eq!(
        buf[(inner_x + gutter - 2, row)].symbol(),
        "2",
        "line number must survive after the margin; row was {line:?}"
    );
    // ...and the margin never overwrites a digit (the cell after the dot is
    // a blank, not a number).
    assert_eq!(
        buf[(inner_x + 1, row)].symbol(),
        " ",
        "a space separates the dot from the line number; row was {line:?}"
    );
}

#[test]
fn source_breakpoints_attach_conditions() {
    let mut e = Editor::new();
    let p = PathBuf::from("/x/a.py");
    let mut lines = std::collections::BTreeSet::new();
    lines.insert(3usize);
    lines.insert(5usize);
    e.breakpoint_conditions
        .entry(p.clone())
        .or_default()
        .insert(5, String::from("i == 10"));
    let specs = e.source_breakpoints(&p, &lines);
    assert_eq!(specs.len(), 2);
    assert_eq!(specs[0].line, 3);
    assert_eq!(specs[0].condition, None);
    assert_eq!(specs[1].line, 5);
    assert_eq!(specs[1].condition.as_deref(), Some("i == 10"));
}

#[test]
fn source_breakpoints_attach_log_messages() {
    let mut e = Editor::new();
    let p = PathBuf::from("/x/a.py");
    let mut lines = std::collections::BTreeSet::new();
    lines.insert(3usize);
    lines.insert(5usize);
    e.breakpoint_logs
        .entry(p.clone())
        .or_default()
        .insert(5, String::from("value is {v}"));
    let specs = e.source_breakpoints(&p, &lines);
    assert_eq!(specs[0].log_message, None);
    assert_eq!(specs[1].log_message.as_deref(), Some("value is {v}"));
}

#[test]
fn logpoint_wears_an_amber_diamond_in_the_gutter() {
    let mut e = editor_with("a\nb\nc");
    let p = PathBuf::from("/x/lp.py");
    e.path = Some(p.clone());
    e.breakpoints.entry(p.clone()).or_default().insert(2);
    e.breakpoint_logs
        .entry(p)
        .or_default()
        .insert(2, String::from("hit {x}"));
    let area = Rect {
        x: 0,
        y: 0,
        width: 40,
        height: 6,
    };
    let mut buf = ratatui::buffer::Buffer::empty(area);
    (&mut e as &mut Editor).render(area, &mut buf);
    let cell = &buf[(e.last_inner.x, e.last_inner.y + 1)];
    assert_eq!(
        cell.symbol(),
        "◆",
        "a logpoint paints the diamond in the glyph margin"
    );
    assert_eq!(
        cell.fg,
        Color::Rgb(0xe5, 0xc0, 0x7b),
        "the logpoint diamond is amber, distinct from the conditional's red"
    );
}

#[test]
fn word_string_at_reads_identifier_under_cursor() {
    let mut e = Editor::new();
    e.lines = vec!["    total = count + 1".into()];
    // cursor inside "total" (chars 4..9)
    assert_eq!(e.word_string_at(0, 6).as_deref(), Some("total"));
    // cursor inside "count"
    assert_eq!(e.word_string_at(0, 13).as_deref(), Some("count"));
    // over the '=' (non-word) => None
    assert_eq!(e.word_string_at(0, 10), None);
}

// ---- Paste keeps relative indentation (#1218) ----

const SHOP: &str = "class Shop:\n    def total(self, items):\n        if items:\n            n = 0\n            \n        return 0";
const LOOP: &str = "for x in items:\n    if x:\n        print(x)";

fn shop() -> Editor {
    let mut e = editor_with(SHOP);
    e.lang = Some(LangKind::Python);
    e.cursor_row = 4;
    e.cursor_col = 12;
    e
}

#[test]
fn a_pasted_block_keeps_its_shape_under_the_caret() {
    let mut e = shop();
    e.paste_str(LOOP, true);
    assert_eq!(
        &e.lines[4..8],
        &[
            "            for x in items:",
            "                if x:",
            "                    print(x)",
            "        return 0",
        ]
    );
    assert_eq!(
        (e.cursor_row, e.cursor_col),
        (6, 28),
        "the caret ends after print(x)"
    );
}

#[test]
fn one_undo_restores_the_verbatim_paste_and_a_second_removes_it() {
    let mut e = shop();
    e.paste_str(LOOP, true);
    assert!(e.undo());
    assert_eq!(
        &e.lines[4..7],
        &[
            "            for x in items:",
            "    if x:",
            "        print(x)"
        ]
    );
    assert!(e.undo());
    assert_eq!(e.lines.join("\n"), SHOP);
}

#[test]
fn a_pasted_block_copied_with_its_own_indentation_lands_at_the_caret() {
    let mut e = shop();
    e.paste_str(
        "    for x in items:\n        if x:\n            print(x)\n",
        true,
    );
    assert_eq!(
        &e.lines[4..8],
        &[
            "            for x in items:",
            "                if x:",
            "                    print(x)",
            "",
        ]
    );
}

#[test]
fn tabs_in_the_paste_follow_the_buffers_spaces() {
    let mut e = shop();
    e.paste_str("for x in items:\n\tif x:\n\t\tprint(x)", true);
    assert_eq!(e.lines[5], "                if x:");
    assert_eq!(e.lines[6], "                    print(x)");
}

#[test]
fn a_paste_at_column_zero_is_unchanged() {
    let mut e = editor_with("x = 1\n\nz");
    e.lang = Some(LangKind::Python);
    e.cursor_row = 1;
    e.cursor_col = 0;
    e.paste_str(LOOP, true);
    assert_eq!(
        &e.lines[1..4],
        &["for x in items:", "    if x:", "        print(x)"]
    );
    assert!(e.undo());
    assert_eq!(
        e.lines[1], "",
        "a paste needing no re-indent is one undo step"
    );
}

#[test]
fn an_indented_paste_at_column_zero_keeps_its_indentation() {
    let mut e = editor_with("x = 1\n\nz");
    e.lang = Some(LangKind::Python);
    e.cursor_row = 1;
    e.cursor_col = 0;
    e.paste_str("    if x:\n        run()", true);
    assert_eq!(&e.lines[1..3], &["    if x:", "        run()"]);
}

#[test]
fn a_first_line_deeper_than_a_later_one_keeps_the_difference() {
    let mut e = shop();
    e.paste_str("    if cond:\n        body()\nelse:", true);
    assert_eq!(
        &e.lines[4..7],
        &[
            "                if cond:",
            "                    body()",
            "            else:",
        ]
    );
}

#[test]
fn a_paste_inside_a_docstring_is_left_verbatim() {
    let mut e = editor_with("def f():\n    \"\"\"\n    \n    \"\"\"");
    e.lang = Some(LangKind::Python);
    e.recompute_highlights();
    e.cursor_row = 2;
    e.cursor_col = 4;
    e.paste_str("hello\nworld", true);
    assert_eq!(&e.lines[2..4], &["    hello", "world"]);
    let mut e = editor_with("def f():\n    x = \"\"\"a");
    e.lang = Some(LangKind::Python);
    e.cursor_row = 1;
    e.cursor_col = 14;
    e.paste_str("hello\nworld", true);
    assert_eq!(&e.lines[1..3], &["    x = \"\"\"ahello", "world"]);
}

#[test]
fn paste_reindent_off_or_in_plain_text_pastes_verbatim() {
    let mut e = shop();
    e.paste_str(LOOP, false);
    assert_eq!(e.lines[5], "    if x:");
    let mut e = shop();
    e.lang = None;
    e.paste_str(LOOP, true);
    assert_eq!(
        e.lines[5], "    if x:",
        "plain text keeps the clipboard's spacing"
    );
}

#[test]
fn a_one_line_paste_is_never_touched() {
    let mut e = shop();
    e.paste_str("    total = 1", true);
    assert_eq!(e.lines[4], "                total = 1");
}

fn editor_with(text: &str) -> Editor {
    let mut e = Editor::new();
    e.lines = if text.is_empty() {
        vec![String::new()]
    } else {
        text.lines().map(|s| s.to_string()).collect()
    };
    if e.lines.is_empty() {
        e.lines.push(String::new());
    }
    e
}

fn head(lines: &[&str]) -> Option<PackedLines> {
    Some(PackedLines::from(lines))
}

#[test]
fn git_gutter_marks_added_modified_and_deleted_lines() {
    let mut e = editor_with("a\nB2\nINSERTED\nc");
    // HEAD: a / b / c / d  → b became B2 (modified), INSERTED is new (added),
    // and d was removed before EOF.
    e.set_git_head_lines(PathBuf::from("f.rs"), head(&["a", "b", "c", "d"]));
    e.refresh_git_marks();
    assert_eq!(e.git_mark_at(0), None, "unchanged line carries no mark");
    assert_eq!(e.git_mark_at(1), Some(GitMark::Modified { staged: false }));
    assert_eq!(e.git_mark_at(2), Some(GitMark::Added { staged: false }));
    // `c` survives at line 3 with the deletion of `d` just below it.
    assert_eq!(e.git_mark_at(3), Some(GitMark::Deleted { staged: false }));
}

#[test]
fn git_gutter_background_marks_track_staged_lines_and_drop_stale_jobs() {
    let mut e = editor_with("x");
    let added = super::gutter::GIT_MARKS_BG_THRESHOLD + 1;
    e.lines = (0..added).map(|i| format!("new {i}")).collect();
    e.lines.extend(["a".into(), "B".into()]);
    e.set_git_head_lines(PathBuf::from("f.rs"), head(&["a", "b"]));
    e.set_git_index_lines(PathBuf::from("f.rs"), head(&["a", "B"]));
    e.refresh_git_marks();
    assert!(e.git_marks_job.is_some());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !e.poll_git_marks() {
        assert!(std::time::Instant::now() < deadline, "gutter job stalled");
        std::thread::yield_now();
    }
    assert_eq!(e.git_mark_at(0), Some(GitMark::Added { staged: false }));
    assert_eq!(e.git_mark_at(added), None);
    assert_eq!(
        e.git_mark_at(added + 1),
        Some(GitMark::Modified { staged: true })
    );
    e.set_git_index_lines(PathBuf::from("f.rs"), head(&["a", "b"]));
    e.refresh_git_marks();
    assert!(e.git_marks_job.is_some());
    assert_eq!(e.current_git_mark_at(added + 1), None);
    e.set_git_index_lines(PathBuf::from("f.rs"), head(&["a", "B"]));
    assert!(e.git_marks_job.is_none());
    assert!(!e.poll_git_marks());
}

#[test]
fn history_gutter_is_ready_when_a_large_view_is_published() {
    let count = super::gutter::GIT_MARKS_BG_THRESHOLD + 1;
    let text = vec!["added"; count].join("\n");
    let e = Editor::historical(std::path::Path::new("first.txt"), &text, vec![]);
    assert!(e.git_marks_job.is_none());
    assert_eq!(
        e.git_mark_at(count - 1),
        Some(GitMark::Added { staged: false })
    );
}

#[test]
fn git_gutter_reuses_the_staged_diff_until_a_baseline_changes() {
    let mut e = editor_with("A\nb\nC");
    let path = PathBuf::from("f.rs");
    e.set_git_head_lines(path.clone(), head(&["a", "b", "c"]));
    e.set_git_index_lines(path.clone(), head(&["A", "b", "C"]));
    e.refresh_git_marks();
    let cached = e.staged_diff.clone().unwrap();
    e.lines[1].push('!');
    e.edit_seq += 1;
    e.refresh_git_marks();
    assert!(std::sync::Arc::ptr_eq(
        &cached,
        e.staged_diff.as_ref().unwrap()
    ));
    assert_eq!(e.git_mark_at(1), Some(GitMark::Modified { staged: false }));
    assert_eq!(e.git_mark_at(2), Some(GitMark::Modified { staged: true }));
    e.set_git_index_lines(path, head(&["a", "b", "c"]));
    assert!(e.staged_diff.is_none());
}

#[test]
fn git_gutter_no_baseline_means_no_marks() {
    let mut e = editor_with("a\nb\nc");
    e.refresh_git_marks();
    assert_eq!(e.git_mark_at(0), None);
    assert_eq!(e.git_mark_at(1), None);
}

#[test]
fn git_gutter_recomputes_after_an_edit() {
    let mut e = editor_with("a\nb");
    e.set_git_head_lines(PathBuf::from("f.rs"), head(&["a", "b"]));
    e.refresh_git_marks();
    assert_eq!(e.git_mark_at(1), None, "buffer matches HEAD: clean");
    // Edit line 1, then a fresh render-time refresh must light it up.
    e.cursor_row = 1;
    e.cursor_col = 1;
    e.insert_char('X');
    e.refresh_git_marks();
    assert_eq!(e.git_mark_at(1), Some(GitMark::Modified { staged: false }));
}

/// The provenance lens paints a bar in the seat's hue in the gutter's
/// spacer cell (#349): two seats, two colours, and a line with no record
/// paints nothing there. Off, the lane is the git gutter's alone. On
/// Croft Loch (the default) the bar is the one-eighth block, the quarter
/// block being the change bar's there.
#[test]
fn provenance_overlay_paints_a_seat_coloured_bar_per_line() {
    use crate::provenance::Seat;
    use ratatui::buffer::Buffer;
    let mut e = editor_with("a\nb\nc");
    e.provenance.record(0..1, Seat::Me);
    e.provenance
        .record(1..2, Seat::Agent(String::from("pane 2")));
    let area = Rect {
        x: 0,
        y: 0,
        width: 30,
        height: 5,
    };
    let mut buf = Buffer::empty(area);
    (&mut e).render(area, &mut buf);
    let bar_x = e.last_inner.x + e.last_gutter_width;
    assert_ne!(
        buf[(bar_x, e.last_inner.y)].symbol(),
        "\u{258f}",
        "off, the lens paints nothing"
    );
    e.provenance_overlay = true;
    let mut buf = Buffer::empty(area);
    (&mut e).render(area, &mut buf);
    let me = &buf[(bar_x, e.last_inner.y)];
    let agent = &buf[(bar_x, e.last_inner.y + 1)];
    let unknown = &buf[(bar_x, e.last_inner.y + 2)];
    assert_eq!(me.symbol(), "\u{258f}", "a line you typed gets a bar");
    assert_eq!(
        agent.symbol(),
        "\u{258f}",
        "a line an agent typed gets a bar"
    );
    assert_ne!(me.style().fg, agent.style().fg, "in distinct hues");
    assert_ne!(
        unknown.symbol(),
        "\u{258f}",
        "a line with no record is never guessed"
    );
}

/// Inside a conflict block the annotation stays off with the lens on
/// (#349): the [Accept …] actions own the header row's cells, and a seat
/// standing alone there would paint over the affordance that resolves
/// the conflict.
#[test]
fn provenance_overlay_stays_silent_on_a_conflict_header() {
    use crate::provenance::Seat;
    let mut e = editor_with("<<<<<<< HEAD\na\n=======\nb\n>>>>>>> x");
    let _ = e.conflicts();
    e.provenance.record(0..1, Seat::Me);
    e.provenance_overlay = true;
    e.blame_enabled = true;
    e.cursor_row = 0;
    assert!(
        e.current_line_blame_annotation().is_none(),
        "the accept affordance still owns the header row"
    );
}

/// With the lens on, the inline-blame annotation names the seat that
/// typed the cursor's line (#349), and says nothing extra for a line
/// with no record.
#[test]
fn provenance_overlay_names_the_seat_in_the_blame_annotation() {
    use crate::provenance::Seat;
    let mut e = editor_with("one\ntwo\n");
    e.path = Some(PathBuf::from("f.rs"));
    e.set_blame(
        PathBuf::from("f.rs"),
        Some(blame_of(vec![
            blame_line("Vitali", "fix: the thing", 90, false),
            blame_line("Alice", "feat: two", 7200, false),
        ])),
    );
    e.provenance
        .record(0..1, Seat::Agent(String::from("pane 2")));
    e.cursor_row = 0;
    assert_eq!(
        e.current_line_blame_annotation().as_deref(),
        Some("Vitali, 1 minute ago • fix: the thing"),
        "off, the annotation is git's alone"
    );
    e.provenance_overlay = true;
    assert_eq!(
        e.current_line_blame_annotation().as_deref(),
        Some("Vitali, 1 minute ago • fix: the thing • agent (pane 2)"),
        "on, the seat joins it"
    );
    e.cursor_row = 1;
    assert_eq!(
        e.current_line_blame_annotation().as_deref(),
        Some("Alice, 2 hours ago • feat: two"),
        "a line with no record adds nothing"
    );
}

#[test]
fn git_gutter_render_paints_bar_in_the_spacer_cell() {
    use ratatui::buffer::Buffer;
    let mut e = editor_with("a\nb");
    e.set_git_head_lines(PathBuf::from("f.rs"), head(&["a", "DIFFERENT"]));
    let area = Rect {
        x: 0,
        y: 0,
        width: 30,
        height: 5,
    };
    let mut buf = Buffer::empty(area);
    (&mut e).render(area, &mut buf);
    // Line 1 (`b` vs `DIFFERENT`) is modified; the bar sits in the spacer
    // cell at `inner.x + gutter_width`, one cell left of the text.
    let bar_x = e.last_inner.x + e.last_gutter_width;
    let cell = &buf[(bar_x, e.last_inner.y + 1)];
    // Croft Loch (the default) draws the bar as a quarter block on the
    // cell's left edge; a boxed theme keeps the heavy centred bar.
    assert_eq!(
        cell.symbol(),
        "\u{258e}",
        "modified line shows a gutter bar"
    );
    e.theme = crate::theme::Theme::BLACK;
    let mut buf = Buffer::empty(area);
    (&mut e).render(area, &mut buf);
    assert_eq!(buf[(bar_x, e.last_inner.y + 1)].symbol(), "\u{2503}");
}

/// The gutter of a rendered `e` (#1576): each screen row's number
/// column, trimmed, and the cell style of each row's number.
fn gutter_column(e: &mut Editor, rows: u16) -> (Vec<String>, Vec<ratatui::style::Style>) {
    use ratatui::buffer::Buffer;
    let area = Rect::new(0, 0, 40, rows + 2);
    let mut buf = Buffer::empty(area);
    e.render(area, &mut buf);
    let (x0, x1) = (e.last_inner.x + 2, e.last_inner.x + e.last_gutter_width);
    let ys = e.last_inner.y..e.last_inner.y + rows;
    let text = ys
        .clone()
        .map(|y| (x0..x1).map(|x| buf[(x, y)].symbol()).collect::<String>())
        .map(|t| t.trim().to_string())
        .collect();
    let styles = ys.map(|y| buf[(x1 - 2, y)].style()).collect();
    (text, styles)
}

fn ten_lines() -> Editor {
    editor_with(
        &(1..=10)
            .map(|n| format!("line {n}"))
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

/// #1576: relative numbers count from the caret's line, which shows its
/// own number, as the issue's gutter "4 3 2 1 5 1 2 3 4 5" does.
#[test]
fn relative_line_numbers_count_from_the_caret() {
    let mut e = ten_lines();
    e.cursor_row = 4;
    e.line_numbers = LineNumbers::Relative;
    let (numbers, _) = gutter_column(&mut e, 10);
    assert_eq!(numbers, ["4", "3", "2", "1", "5", "1", "2", "3", "4", "5"]);
}

/// #1576: a collapsed fold counts as one line, as in Vim, so the
/// number after it is what `j` needs to reach it.
#[test]
fn relative_line_numbers_count_a_fold_as_one_line() {
    let mut e = editor_with("fn a() {\n    one\n    two\n}\nafter\nend");
    e.line_numbers = LineNumbers::Relative;
    e.toggle_fold(0);
    e.cursor_row = 0;
    assert_eq!(
        e.gutter_number(4),
        Some(2),
        "the brace line is one, `after` two"
    );
    assert_eq!(e.gutter_number(5), Some(3));
    e.cursor_row = 5;
    assert_eq!(e.gutter_number(0), Some(3), "upwards too");
}

/// #1576: interval numbers every tenth line and the caret's line; off
/// shows no numbers and narrows the gutter by the number column.
#[test]
fn interval_and_off_line_numbers() {
    let mut e = ten_lines();
    e.cursor_row = 2;
    e.line_numbers = LineNumbers::Interval;
    let (numbers, _) = gutter_column(&mut e, 10);
    assert_eq!(numbers, ["", "", "3", "", "", "", "", "", "", "10"]);
    let on_width = e.last_gutter_width;
    e.line_numbers = LineNumbers::Off;
    let (numbers, _) = gutter_column(&mut e, 10);
    assert!(numbers.iter().all(String::is_empty), "{numbers:?}");
    assert_eq!(e.last_gutter_width, on_width - 2, "two digits fewer");
}

/// #1576: the caret's line number, and each extra caret's, is in the
/// active colour; the others stay grey.
#[test]
fn the_caret_line_number_is_brighter() {
    let mut e = ten_lines();
    e.cursor_row = 4;
    e.carets.push(EditorSelection::new(7, 0));
    let (numbers, styles) = gutter_column(&mut e, 10);
    assert_eq!(numbers[4], "5", "absolute numbers by default");
    let active = Some(e.theme.line_number_active());
    assert_eq!(styles[4].fg, active);
    assert_eq!(styles[7].fg, active, "an extra caret's line too");
    assert_eq!(styles[3].fg, Some(e.theme.line_number_fg()));
    assert_ne!(active, Some(e.theme.line_number_fg()));
}

/// Croft Loch's gutter is in its own inks, not the host's named greys:
/// the faint tone for the numbers, body text for the caret's; a boxed
/// theme keeps the terminal's dark grey.
#[test]
fn a_surfaces_gutter_numbers_in_the_themes_inks() {
    let mut e = ten_lines();
    e.cursor_row = 4;
    let (_, styles) = gutter_column(&mut e, 10);
    let t = crate::theme::tones(e.theme).expect("Loch is the default");
    assert_eq!(styles[3].fg, Some(t.faint()));
    assert_eq!(styles[4].fg, Some(t.text()));
    let mut e = ten_lines();
    e.theme = crate::theme::Theme::BLACK;
    e.cursor_row = 4;
    let (_, styles) = gutter_column(&mut e, 10);
    assert_eq!(styles[3].fg, Some(Color::DarkGray));
}

/// Negative (#1576): the default is absolute numbers, and an unknown
/// pref falls back to it.
#[test]
fn line_numbers_default_to_on() {
    let mut e = ten_lines();
    e.cursor_row = 4;
    let (numbers, _) = gutter_column(&mut e, 10);
    assert_eq!(numbers, ["1", "2", "3", "4", "5", "6", "7", "8", "9", "10"]);
    assert_eq!(LineNumbers::from_pref(""), LineNumbers::On);
    assert_eq!(LineNumbers::from_pref("absolute"), LineNumbers::On);
    assert_eq!(LineNumbers::from_pref("relative"), LineNumbers::Relative);
    let mut mode = LineNumbers::On;
    let cycle: Vec<&str> = (0..4)
        .map(|_| {
            mode = mode.next();
            mode.pref_id()
        })
        .collect();
    assert_eq!(cycle, ["relative", "interval", "off", "on"]);
}

#[test]
fn save_on_a_preview_tab_never_touches_the_file() {
    // #185: the save choke point used to serialise the placeholder
    // text buffer over the previewed file, truncating a PNG to zero
    // bytes. Every preview kind must refuse at the choke point so no
    // caller (explicit save, force save, auto save, format-on-save)
    // can route around the guard.
    let tmp = tempfile::tempdir().unwrap();

    let png = tmp.path().join("pic.png");
    image::RgbaImage::new(2, 2).save(&png).unwrap();
    let png_bytes = std::fs::read(&png).unwrap();
    let mut e = Editor::new();
    e.open(&png).unwrap();
    assert!(e.image.is_some());
    assert!(e.save_to_disk().is_err(), "image tab save must refuse");
    assert!(e.save_to_disk_force().is_err(), "force save too");
    assert_eq!(std::fs::read(&png).unwrap(), png_bytes, "file intact");

    let bin = tmp.path().join("blob.bin");
    std::fs::write(&bin, b"\x00\x01\x02\x03").unwrap();
    let mut e = Editor::new();
    e.open(&bin).unwrap();
    assert!(e.hex.is_some());
    assert!(e.save_to_disk().is_err(), "hex tab save must refuse");
    assert_eq!(std::fs::read(&bin).unwrap(), b"\x00\x01\x02\x03");

    let csv = tmp.path().join("t.csv");
    std::fs::write(&csv, "a,b\n1,2\n").unwrap();
    let mut e = Editor::new();
    e.open(&csv).unwrap();
    assert!(e.sheet.is_some());
    assert!(e.save_to_disk().is_err(), "sheet tab save must refuse");
    assert_eq!(std::fs::read(&csv).unwrap(), b"a,b\n1,2\n");
}

#[test]
fn save_on_a_scratch_tab_writes_nothing_until_save_as() {
    // #951: a scratch tab's path is its label, so the choke point
    // refuses it for every caller, force save included. The label is
    // absolute here so a regression writes into the tempdir, not into
    // the test's working directory.
    let tmp = tempfile::tempdir().unwrap();
    let label = tmp.path().join("stats.py @ 4affdca");
    let mut tabs = EditorTabs::default();
    tabs.open_text_buffer(&label, "def mean(xs):\n").unwrap();
    tabs.insert_str("x");
    assert!(tabs.scratch && tabs.dirty);
    assert!(tabs.save_to_disk().is_err(), "explicit save refuses");
    assert!(tabs.auto_save_to_disk().is_err(), "auto save too");
    assert!(tabs.save_to_disk_force().is_err(), "and force save");
    assert!(!label.exists(), "nothing was written");
    let kept = tmp.path().join("stats.py");
    assert_eq!(tabs.save_as(&kept).unwrap(), SaveOutcome::Saved);
    assert!(!tabs.scratch, "the tab is that file now");
    let written = std::fs::read_to_string(&kept).unwrap();
    assert!(written.starts_with("xdef mean(xs):"), "{written:?}");
}

#[test]
fn a_real_file_opened_into_a_scratch_tab_saves() {
    // The tab stops being scratch once it holds a file: kept, the flag
    // refused the file's saves and let its edits close unasked.
    let tmp = tempfile::tempdir().unwrap();
    let real = tmp.path().join("query.ql");
    std::fs::write(&real, "select 1\n").unwrap();
    let mut tabs = EditorTabs::default();
    tabs.open_text_buffer(&tmp.path().join("Search: mean"), "hits\n")
        .unwrap();
    (*tabs).open(&real).unwrap();
    assert!(!tabs.scratch);
    tabs.insert_str("x");
    tabs.save_to_disk().expect("the file saves");
    assert_eq!(std::fs::read_to_string(&real).unwrap(), "xselect 1\n");
}
#[test]
fn is_binary_detects_nul() {
    assert!(is_binary(b"hello\0world"));
    assert!(!is_binary(b"hello world"));
    assert!(!is_binary(b""));
}

#[test]
fn binary_file_opens_in_the_hex_viewer_instead_of_erroring() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("blob.bin");
    std::fs::write(&p, b"\x00\x01\x02payload\xff\xfe").unwrap();
    let mut e = Editor::new();
    e.open(&p).unwrap();
    assert!(e.hex.is_some(), "binary files land in the hex viewer");
    assert_eq!(
        e.lines,
        vec![String::new()],
        "the whole-buffer-swap convention: one empty line, like image/sheet tabs"
    );
    assert_eq!(e.path.as_deref(), Some(p.as_path()));
    assert!(!e.dirty, "hex tabs are read-only");
}

/// #935 review: a file over the in-memory cap opens in the windowed log
/// view decoded as the encoding it declares, the way the text editor would
/// decode it, not as UTF-8. One declared in an encoding whose lines are not
/// split by `\n` bytes (UTF-16 without a BOM) is refused by name.
#[test]
fn an_oversized_file_opens_in_the_log_view_in_its_declared_encoding() {
    let grow = |file: &Path| {
        std::fs::OpenOptions::new()
            .append(true)
            .open(file)
            .unwrap()
            .set_len(MAX_FILE_BYTES + 5)
            .unwrap();
    };
    // Repeated past the 4 KiB head the sniff reads, so the head is text.
    let (_dir, file) = project_1432(
        Some("root = true\n[*]\ncharset = latin1\n"),
        &LEGACY_1432.repeat(200),
    );
    grow(&file);
    let mut e = Editor::new();
    e.open(&file).unwrap();
    assert_eq!(e.encoding, encoding_rs::WINDOWS_1252);
    let log = e.log.as_mut().expect("over the cap: the windowed log view");
    log.finish_index();
    log.ensure(0, 2).unwrap();
    assert_eq!(log.visible_text(0), Some("Grüße aus Köln"));
    assert_eq!(log.visible_text(1), Some("Café crème"));

    let (_dir, file) = project_1432(
        Some("root = true\n[*]\ncharset = utf-16le\n"),
        &b"plain ascii line\n".repeat(400),
    );
    grow(&file);
    let err = Editor::new().open(&file).unwrap_err().to_string();
    assert!(
        err.contains("too large") && err.contains("UTF-16LE"),
        "refused by name: {err}"
    );
}

#[test]
fn oversized_binary_opens_in_hex_and_oversized_plain_text_opens_in_windowed_log() {
    // Only the head is sniffed, so neither viewer loads the whole file:
    // - an over-limit BINARY opens in the windowed hex viewer (#172);
    // - an over-limit plain-TEXT file opens read-only in the windowed log
    //   viewer (#935) instead of dead-ending with "File too large";
    // - explicitly forcing text mode (`force_text`) still refuses past the cap.
    let tmp = tempfile::tempdir().unwrap();
    let bin = tmp.path().join("huge.bin");
    let f = std::fs::File::create(&bin).unwrap();
    f.set_len(MAX_FILE_BYTES + 5).unwrap(); // sparse: leading NULs = binary
    drop(f);
    let mut e = Editor::new();
    e.open(&bin).unwrap();
    assert!(e.hex.is_some(), "an over-limit binary opens in hex");

    let txt = tmp.path().join("huge.log");
    let f = std::fs::File::create(&txt).unwrap();
    use std::io::Write as _;
    let mut w = std::io::BufWriter::new(f);
    w.write_all(&vec![b'a'; 8192]).unwrap();
    drop(w);
    std::fs::OpenOptions::new()
        .append(true)
        .open(&txt)
        .unwrap()
        .set_len(MAX_FILE_BYTES + 5)
        .unwrap();
    let mut e2 = Editor::new();
    e2.open(&txt).unwrap();
    let log = e2
        .log
        .as_mut()
        .expect("an over-limit plain-text log opens in windowed log view");
    assert_eq!(
        log.read_only_reason.as_deref(),
        Some("read-only: larger than 50 MB")
    );
    assert!(
        log.header_label("huge.log")
            .contains("read-only: larger than 50 MB")
    );
    assert!(
        log.indexing(),
        "large plain-text open must defer indexing beyond the 64 KiB head chunk"
    );
    log.ensure(0, 1).unwrap();
    let first_line = log
        .visible_text(0)
        .expect("single-line >50 MB plain-text file must still render a bounded preview");
    assert!(
        first_line.starts_with("aaaaaaaa") && first_line.contains("[line truncated]"),
        "expected bounded preview with truncation marker, got len={}",
        first_line.len()
    );
    assert!(e2.status.contains("larger than 50 MB"), "{}", e2.status);

    // Negative: over-limit UTF-16 BOM files are refused explicitly rather than
    // rendered with NULs/broken lines in the UTF-8 log viewer.
    let utf16 = tmp.path().join("huge_utf16.txt");
    {
        let mut f = std::fs::File::create(&utf16).unwrap();
        let mut head = vec![0xFFu8, 0xFE];
        for ch in "hello world\n".encode_utf16() {
            head.extend_from_slice(&ch.to_le_bytes());
        }
        f.write_all(&head).unwrap();
        f.set_len(MAX_FILE_BYTES + 6).unwrap();
    }
    let mut e3 = Editor::new();
    let utf16_err = e3.open(&utf16).unwrap_err().to_string();
    assert!(
        utf16_err.contains("UTF-16"),
        "over-limit UTF-16 file must be rejected cleanly: {utf16_err}"
    );

    // Negative: explicit Reopen as Text (`force_text`) still refuses to load
    // >50 MB into the editable in-memory text buffer.
    e2.force_text = true;
    let err = e2.open(&txt).unwrap_err().to_string();
    assert!(
        err.contains("too large"),
        "forced text mode keeps the size guard: {err}"
    );
}

#[test]
fn hex_tab_renders_offsets_hex_bytes_ascii_and_status() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("blob.bin");
    let mut data = b"MZ\x90\x00".to_vec();
    data.extend_from_slice(b"Hello!\x00\xde\xad\xbe\xef");
    std::fs::write(&p, &data).unwrap();
    let mut ed = Editor::new();
    ed.open(&p).unwrap();
    assert!(ed.hex.is_some());
    let area = Rect {
        x: 0,
        y: 0,
        width: 92,
        height: 12,
    };
    let mut buf = ratatui::buffer::Buffer::empty(area);
    ratatui::widgets::Widget::render(&mut ed, area, &mut buf);
    let mut rows = Vec::new();
    for y in 0..area.height {
        let mut line = String::new();
        for x in 0..area.width {
            line.push_str(buf[(x, y)].symbol());
        }
        rows.push(line);
    }
    let all = rows.join("\n");
    assert!(all.contains("blob.bin"), "header names the file: {all}");
    assert!(all.contains("00000000"), "offset column paints: {all}");
    assert!(
        all.contains("4D 5A 90 00"),
        "hex bytes paint uppercase: {all}"
    );
    assert!(
        all.contains("MZ·"),
        "ascii gutter: printables verbatim, non-printables as ·: {all}"
    );
    assert!(
        all.contains("0x00000000"),
        "status row shows the cursor offset: {all}"
    );
    let view = ed.hex.as_ref().unwrap();
    assert_eq!(view.bytes_per_row, 16, "a 92-col pane fits 16 bytes/row");
    assert!(
        view.layout.data_rows > 0,
        "layout written back for mouse hit-testing"
    );
}

/// #1548: on High Contrast Light the hex editor's selected bytes are
/// black on the pale selection, not white; other themes keep white.
#[test]
fn hex_selected_bytes_use_a_readable_ink_on_high_contrast_light() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("blob.bin");
    std::fs::write(&p, (0u8..32).collect::<Vec<_>>()).unwrap();
    for (id, want) in [
        ("hc-light", Color::Rgb(0, 0, 0)),
        ("hc-black", Color::Rgb(0xff, 0xff, 0xff)),
        ("dark", Color::White),
    ] {
        let mut ed = Editor::new();
        ed.theme = crate::theme::Theme::from_id(id);
        ed.open(&p).unwrap();
        {
            let view = ed.hex.as_mut().unwrap();
            view.sel_anchor = Some(0);
            view.cursor = 3;
        }
        let area = Rect {
            x: 0,
            y: 0,
            width: 92,
            height: 12,
        };
        let mut buf = ratatui::buffer::Buffer::empty(area);
        ratatui::widgets::Widget::render(&mut ed, area, &mut buf);
        let l = ed.hex.as_ref().unwrap().layout;
        // Byte 1 is selected and is not the cursor.
        let cell = &buf[(l.hex_x + 3, l.data_top)];
        assert_eq!(cell.symbol(), "0", "{id}: byte 1's hex cell");
        assert_eq!(cell.fg, want, "{id}: selected byte ink");
        assert_eq!(cell.bg, ed.theme.selection(), "{id}: selection fill");
    }
}

#[test]
fn hex_mouse_hit_test_round_trips_through_the_painted_layout() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("blob.bin");
    // 60 bytes: the last 16-byte row is PARTIAL, so its tail cells
    // genuinely sit past EOF.
    std::fs::write(&p, (0u8..60).collect::<Vec<_>>()).unwrap();
    let mut ed = Editor::new();
    ed.open(&p).unwrap();
    let area = Rect {
        x: 0,
        y: 0,
        width: 92,
        height: 12,
    };
    let mut buf = ratatui::buffer::Buffer::empty(area);
    ratatui::widgets::Widget::render(&mut ed, area, &mut buf);
    let view = ed.hex.as_ref().unwrap();
    let l = view.layout;
    // Row 1 (second data row), byte 3: base 16 + 3 = 19.
    let y = l.data_top + 1;
    assert_eq!(view.hit_test(l.hex_x + 3 * 3, y), Some(19), "hex cell");
    assert_eq!(view.hit_test(l.ascii_x + 3, y), Some(19), "ascii cell");
    // Byte 10 sits past the 8-byte group gap in the hex grid.
    assert_eq!(
        view.hit_test(l.hex_x + 10 * 3 + 1, y),
        Some(26),
        "post-gap hex cell accounts for the group divider"
    );
    // Cells past EOF, the offset gutter, and the header all miss.
    let last_row_y = l.data_top + 3;
    assert_eq!(
        view.hit_test(l.ascii_x + 15, last_row_y),
        None,
        "past EOF misses"
    );
    assert_eq!(view.hit_test(area.x + 1, y), None, "offset gutter misses");
    assert_eq!(
        view.hit_test(l.hex_x, l.data_top - 1),
        None,
        "header misses"
    );
}

/// Smallest xlsx calamine accepts: the four structural parts plus one
/// worksheet, stored uncompressed. Used by the content-routing tests.
fn write_minimal_xlsx(p: &Path) {
    use std::io::Write as _;
    let f = std::fs::File::create(p).unwrap();
    let mut z = zip::ZipWriter::new(f);
    let opts =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let parts: &[(&str, &str)] = &[
        (
            "[Content_Types].xml",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
<Default Extension="xml" ContentType="application/xml"/>
<Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>
<Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
</Types>"#,
        ),
        (
            "_rels/.rels",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>
</Relationships>"#,
        ),
        (
            "xl/workbook.xml",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
<sheets><sheet name="Data" sheetId="1" r:id="rId1"/></sheets>
</workbook>"#,
        ),
        (
            "xl/_rels/workbook.xml.rels",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>
</Relationships>"#,
        ),
        (
            "xl/worksheets/sheet1.xml",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
<sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>hello</t></is></c><c r="B1"><v>42</v></c></row></sheetData>
</worksheet>"#,
        ),
    ];
    for (name, body) in parts {
        z.start_file(*name, opts).unwrap();
        z.write_all(body.as_bytes()).unwrap();
    }
    z.finish().unwrap();
}

#[test]
fn svg_opens_as_a_rendered_preview_and_reopen_as_text_edits_the_source() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("logo.svg");
    std::fs::write(
        &p,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="50">
<rect width="100" height="50" fill="#3366ff"/></svg>"##,
    )
    .unwrap();
    let mut e = Editor::new();
    e.open(&p).unwrap();
    let img = e.image.as_ref().expect("svg opens rendered");
    assert_eq!(img.format_label, "SVG");
    assert!(img.pixel_w > 0 && img.pixel_h > 0);
    assert!(
        image::load_from_memory(&img.bytes).is_ok(),
        "the overlay pipeline gets a decodable raster"
    );

    // Reopen as Text: the per-tab override lands in the XML source
    // and STICKS across the same-path reload behind FS sync.
    e.force_text = true;
    e.open(&p).unwrap();
    assert!(e.image.is_none());
    assert!(e.lines[0].contains("<svg"), "editing the source");
    e.open(&p).unwrap();
    assert!(
        e.image.is_none(),
        "the override survives a same-path reload (FS sync)"
    );
    // Reopen as Preview: clearing the override routes normally
    // again (the command's dispatch does exactly this).
    e.force_text = false;
    e.open(&p).unwrap();
    assert!(
        e.image.is_some(),
        "clearing the override restores the render"
    );
    // A DIFFERENT file drops the override: routing is per tab, not
    // per session.
    e.force_text = true;
    e.open(&p).unwrap();
    let q = tmp.path().join("other.svg");
    std::fs::copy(&p, &q).unwrap();
    e.open(&q).unwrap();
    assert!(e.image.is_some(), "a path change resets force_text");
}

/// #1008: the header names the SVG's own size. croft rasterises toward
/// a fixed long edge, so the raster's 1600×800 says nothing about a
/// 200×100 drawing.
#[test]
fn the_svg_header_shows_the_drawings_size_not_the_rasters() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("diagram.svg");
    std::fs::write(
        &p,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="100">
<rect width="200" height="100" fill="#0000ff"/></svg>"##,
    )
    .unwrap();
    let mut e = Editor::new();
    e.open(&p).unwrap();
    let img = e.image.as_ref().expect("svg opens rendered");
    assert_eq!((img.pixel_w, img.pixel_h), (1600, 800), "the raster");
    let area = Rect::new(0, 0, 60, 4);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    render_image_placeholder(
        img,
        false,
        Some(&p),
        area,
        &mut buf,
        Color::Reset,
        crate::theme::Theme::default(),
    );
    let header: String = (0..area.width)
        .map(|x| buf[(x, 0)].symbol().to_string())
        .collect();
    assert!(header.contains("diagram.svg · 200×100 ·"), "{header}");
    assert!(!header.contains("1600"), "{header}");
    assert_eq!(css_px_size((37.795_277, 96.0)), "37.8×96");
    assert_eq!(css_px_size((199.98, 0.25)), "200×0.3");
}

/// #257: a colour-bearing log opens rendered, escapes never reach the
/// text, and "Reopen as Text" round-trips back to the raw bytes.
#[test]
fn a_color_log_opens_rendered_and_reopen_as_text_round_trips() {
    let tmp = tempfile::TempDir::new().unwrap();
    let p = tmp.path().join("build.log");
    std::fs::write(
        &p,
        "plain\n\u{1b}[31mERROR\u{1b}[0m boom\n\u{1b}[32mok\u{1b}[0m\n",
    )
    .unwrap();
    let mut e = Editor::new();
    e.open(&p).unwrap();

    let log = e.log.as_mut().expect("a colour log opens rendered");
    assert_eq!(log.len(), 3);
    log.ensure(0, 3).unwrap();
    assert_eq!(
        log.visible_text(1),
        Some("ERROR boom"),
        "escapes are stripped from what the user sees"
    );
    assert_eq!(
        log.line(1).unwrap().spans[0].style.fg,
        Some(crate::ansi_text::AnsiColor::Indexed(1)),
        "the theme palette resolves the colour, so it stays symbolic"
    );

    // Reopen as Text: raw escapes, and the override sticks across the
    // same-path reload the FS sweep performs.
    e.force_text = true;
    e.open(&p).unwrap();
    assert!(e.log.is_none());
    assert!(
        e.lines[1].contains('\u{1b}'),
        "the text view shows the real bytes"
    );
    e.open(&p).unwrap();
    assert!(e.log.is_none(), "the override survives a same-path reload");
    e.force_text = false;
    e.open(&p).unwrap();
    assert!(e.log.is_some(), "clearing the override renders again");
}

/// #257: the find highlight must reach the rendered log. The search runs
/// on the stripped text, and the renderer paints spans from that same
/// text, so the highlight columns land on the match the user searched
/// for rather than being shifted by the escapes in the raw bytes.
#[test]
fn the_find_highlight_paints_over_a_rendered_log_line() {
    use ratatui::buffer::Buffer;
    let tmp = tempfile::TempDir::new().unwrap();
    let p = tmp.path().join("build.log");
    // The escape before `boom` would shift the columns by five if the
    // highlight were computed against the raw bytes.
    std::fs::write(&p, "plain\n\u{1b}[31mboom\u{1b}[0m tail\n").unwrap();
    let mut e = Editor::new();
    // The boxed themes' orange active match; the columns are the point.
    e.theme = crate::theme::Theme::BLACK;
    e.open(&p).unwrap();
    e.set_search_highlight(Some(String::from("boom")));
    e.active_search_match = Some((1, 0, 4));

    let area = Rect {
        x: 0,
        y: 0,
        width: 40,
        height: 6,
    };
    let mut buf = Buffer::empty(area);
    (&mut e).render(area, &mut buf);

    // Body row 1 is file line 1; the log body starts below the header.
    let y = e.last_inner.y + 2;
    let cell = &buf[(e.last_inner.x, y)];
    assert_eq!(cell.symbol(), "b", "the match starts at column 0");
    assert_eq!(
        cell.style().bg,
        Some(Color::Rgb(0xff, 0x8c, 0x2a)),
        "the ACTIVE match paints orange over the log's own colour"
    );
    let after = &buf[(e.last_inner.x + 4, y)];
    assert_ne!(
        after.style().bg,
        Some(Color::Rgb(0xff, 0x8c, 0x2a)),
        "the highlight stops at the end of the match"
    );
}

/// The sniff must not hijack ordinary files: a plain log routes to text,
/// while ANSI inside a `.txt` still renders. Extension alone is not the
/// signal, and neither is the mere presence of an escape byte.
#[test]
fn only_files_carrying_sgr_sequences_route_to_the_log_view() {
    let tmp = tempfile::TempDir::new().unwrap();
    let plain = tmp.path().join("plain.log");
    std::fs::write(&plain, "no colours here\njust text\n").unwrap();
    let mut e = Editor::new();
    e.open(&plain).unwrap();
    assert!(
        e.log.is_none(),
        "a log without colours is an ordinary editable file"
    );

    let txt = tmp.path().join("pytest.txt");
    std::fs::write(&txt, "\u{1b}[32mPASSED\u{1b}[0m\n").unwrap();
    e.open(&txt).unwrap();
    assert!(e.log.is_some(), "the sniff catches ANSI under a .txt name");

    // A screen recording (cursor movement, no SGR) is not a colour log.
    let rec = tmp.path().join("session.log");
    std::fs::write(&rec, "\u{1b}[2J\u{1b}[10;1Hmoved\n").unwrap();
    e.open(&rec).unwrap();
    assert!(e.log.is_none(), "cursor movement alone does not render");
}

/// The fg of the highlight span covering byte `at` of line `row`.
fn fg_at(e: &Editor, row: usize, at: usize) -> Option<Color> {
    e.highlights
        .get(row)?
        .iter()
        .find(|s| s.range().contains(&at))
        .and_then(|s| s.style.fg)
}

/// #1537: a plain `.log` with no escapes stays an editable text tab but
/// reads as Log and wears tailspin's colours: ERROR is not INFO.
#[test]
fn a_plain_log_gets_log_colours_in_the_text_editor() {
    let _exclusive = crate::log_view::DEFAULT_HIGHLIGHT_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let before = crate::log_view::default_highlight();
    crate::log_view::set_default_highlight(true);
    let tmp = tempfile::TempDir::new().unwrap();
    let p = tmp.path().join("app.log");
    std::fs::write(
        &p,
        "2026-10-08T12:00:01Z ERROR worker-1 took 120ms\n2026-10-08T12:00:02Z INFO worker-2 ok\n",
    )
    .unwrap();
    let mut e = Editor::new();
    e.open(&p).unwrap();
    crate::log_view::set_default_highlight(before);
    assert!(e.log.is_none(), "still the editable text tab");
    assert_eq!(e.language_label(), "Log");
    let error = fg_at(&e, 0, e.lines[0].find("ERROR").unwrap());
    let info = fg_at(&e, 1, e.lines[1].find("INFO").unwrap());
    assert!(error.is_some(), "ERROR is coloured: {:?}", e.highlights[0]);
    assert!(info.is_some(), "INFO is coloured: {:?}", e.highlights[1]);
    assert_ne!(error, info, "and ERROR does not look like INFO");
    assert!(
        fg_at(&e, 0, 0).is_some(),
        "the timestamp is coloured too: {:?}",
        e.highlights[0]
    );
    let plain = fg_at(&e, 0, e.lines[0].find("worker").unwrap());
    assert!(plain.is_none(), "a bare word keeps the editor's colour");
}

/// #1537: a line typed into a plain log is coloured like the rest, and
/// one whose text changed loses the spans of the text it replaced.
#[test]
fn an_edit_to_a_plain_log_recolours_the_edited_line() {
    let _exclusive = crate::log_view::DEFAULT_HIGHLIGHT_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let before = crate::log_view::default_highlight();
    crate::log_view::set_default_highlight(true);
    let tmp = tempfile::TempDir::new().unwrap();
    let p = tmp.path().join("app.log");
    std::fs::write(&p, "ERROR one\n").unwrap();
    let mut e = Editor::new();
    e.open(&p).unwrap();
    assert!(fg_at(&e, 0, 0).is_some(), "ERROR is coloured on open");
    e.cursor_row = 0;
    e.cursor_col = 0;
    for c in "xx ".chars() {
        e.insert_char(c);
    }
    let shifted = fg_at(&e, 0, 3);
    e.cursor_col = 12;
    e.insert_newline();
    for c in "WARN two".chars() {
        e.insert_char(c);
    }
    crate::log_view::set_default_highlight(before);
    assert_eq!(e.lines, vec!["xx ERROR one", "WARN two"]);
    assert!(shifted.is_some(), "ERROR keeps its colour where it moved");
    assert!(fg_at(&e, 0, 0).is_none(), "the typed prefix is plain");
    assert!(fg_at(&e, 1, 0).is_some(), "the typed WARN line is coloured");
}

/// #1537 negatives: the colours belong to `.log` files, and to the
/// "Log: Highlighting (tailspin)" setting. The same lines under a
/// `.txt` name, or with the setting off, stay plain.
#[test]
fn only_a_log_with_highlighting_on_gets_log_colours() {
    let _exclusive = crate::log_view::DEFAULT_HIGHLIGHT_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let before = crate::log_view::default_highlight();
    let tmp = tempfile::TempDir::new().unwrap();
    let body = "2026-10-08T12:00:01Z ERROR worker-1 took 120ms\n";
    let txt = tmp.path().join("notes.txt");
    std::fs::write(&txt, body).unwrap();
    let log = tmp.path().join("app.log");
    std::fs::write(&log, body).unwrap();

    crate::log_view::set_default_highlight(true);
    let mut t = Editor::new();
    t.open(&txt).unwrap();
    assert_eq!(t.language_label(), "Plain Text");
    assert!(t.highlights.iter().all(Vec::is_empty), "a .txt is plain");

    crate::log_view::set_default_highlight(false);
    let mut l = Editor::new();
    l.open(&log).unwrap();
    assert_eq!(l.language_label(), "Log");
    assert!(
        l.highlights.iter().all(Vec::is_empty),
        "the setting off leaves the log plain"
    );
    crate::log_view::set_default_highlight(true);
    l.refresh_log_highlight();
    assert!(fg_at(&l, 0, 0).is_some(), "and on again colours it");
    crate::log_view::set_default_highlight(before);
}

/// #1537: a line that would need its text changed to colour it gets no
/// spans rather than spans at the wrong offsets.
#[test]
fn plain_line_spans_cover_the_raw_text_only() {
    let line = "2026-10-08 ERROR id=7";
    let spans = crate::log_view::plain_line_spans(line);
    assert!(!spans.is_empty());
    assert!(spans.iter().all(|s| s.end <= line.len() && s.start < s.end));
    assert!(crate::log_view::plain_line_spans("").is_empty());
    assert!(crate::log_view::plain_line_spans("just words here").is_empty());
    assert!(
        crate::log_view::plain_line_spans("\u{1b}[31mERROR\u{1b}[0m").is_empty(),
        "a line with its own escapes is not re-coloured"
    );
}

/// #257 acceptance: a log far past the text size guard still opens,
/// because the view is windowed rather than loaded whole. Under the old
/// route this exact file was a "File too large" dead end.
#[test]
fn a_huge_color_log_opens_rendered_instead_of_hitting_the_size_guard() {
    let tmp = tempfile::TempDir::new().unwrap();
    let p = tmp.path().join("huge-color.log");
    // Real colour bytes up front so the sniff fires, then a sparse tail
    // that pushes the file well past MAX_FILE_BYTES without writing it.
    std::fs::write(&p, "\u{1b}[31mERROR\u{1b}[0m first line\n").unwrap();
    let f = std::fs::OpenOptions::new().append(true).open(&p).unwrap();
    f.set_len(MAX_FILE_BYTES + 4096).unwrap();
    drop(f);

    let mut e = Editor::new();
    e.open(&p).expect("a windowed log open has no size ceiling");
    let log = e.log.as_mut().expect("opens rendered, not refused");
    assert!(log.file_len > MAX_FILE_BYTES);
    log.ensure(0, 1).unwrap();
    assert_eq!(
        log.visible_text(0),
        Some("ERROR first line"),
        "the first window parses without reading the whole file"
    );
}

/// #257 acceptance: the view must scroll past its first screen. It could
/// not before — `scroll_view_to` clamped against `lines`, which is a
/// one-line stub for a log, pinning scroll at 0 — so the windowing this
/// feature exists for was unreachable in the shipped UI.
#[test]
fn a_rendered_log_scrolls_past_the_first_screen() {
    let tmp = tempfile::TempDir::new().unwrap();
    let p = tmp.path().join("big.log");
    let mut body = String::from("\u{1b}[31mstart\u{1b}[0m\n");
    for i in 1..2_000 {
        body.push_str(&format!("line{i}\n"));
    }
    std::fs::write(&p, body).unwrap();

    let mut e = Editor::new();
    e.open(&p).unwrap();
    let area = Rect::new(0, 0, 40, 12);
    let mut buf = Buffer::empty(area);
    e.render(area, &mut buf);
    assert_eq!(e.scroll, 0);

    e.scroll_down(500);
    assert_eq!(e.scroll, 500, "the log scrolls by file line");
    e.render(area, &mut buf);
    let total = {
        let log = e.log.as_ref().unwrap();
        assert_eq!(
            log.visible_text(500),
            Some("line500"),
            "and the window follows the viewport"
        );
        log.len()
    };

    // Clamped at the tail rather than scrolling into blank space.
    e.scroll_down(usize::MAX / 2);
    assert!(e.scroll < total, "scroll stays inside the file");
    e.scroll_up(usize::MAX / 2);
    assert_eq!(e.scroll, 0, "and back to the top");
}

/// A rendered log of `n` lines (`line1` .. `line{n}`) behind a colour
/// escape, so it routes to the log view, opened and painted once.
fn open_rendered_log(dir: &Path, n: usize) -> (Editor, PathBuf, Rect) {
    let p = dir.join("app.log");
    let mut body = String::from("\u{1b}[32mINFO\u{1b}[0m start\n");
    for i in 1..=n {
        body.push_str(&format!("line{i}\n"));
    }
    std::fs::write(&p, body).unwrap();
    let mut e = Editor::new();
    e.open(&p).unwrap();
    assert!(e.log.is_some(), "the fixture opens as a rendered log");
    let area = Rect::new(0, 0, 40, 12);
    let mut buf = Buffer::empty(area);
    e.render(area, &mut buf);
    (e, p, area)
}

fn append_log_lines(p: &Path, from: usize, to: usize) {
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new().append(true).open(p).unwrap();
    for i in from..=to {
        writeln!(f, "line{i}").unwrap();
    }
}

/// The rows the log body shows under its header.
fn log_body_rows(e: &Editor) -> usize {
    (e.last_inner.height as usize).saturating_sub(1).max(1)
}

/// #1538: a log that grew on disk reloaded with the view back on line 1,
/// so a reader at line 240 lost their place on every append.
#[test]
fn a_grown_log_keeps_its_scroll_through_an_external_reload() {
    let tmp = tempfile::TempDir::new().unwrap();
    let (mut e, p, _) = open_rendered_log(tmp.path(), 2_000);
    e.scroll_down(240);
    assert_eq!(e.scroll, 240);
    append_log_lines(&p, 2_001, 2_010);
    assert_eq!(e.reload_or_flag_conflict(), ExternalChange::Reloaded);
    assert_eq!(
        e.log.as_ref().unwrap().len(),
        2_011,
        "the reload saw the append"
    );
    assert_eq!(e.scroll, 240, "the reader stays where they were");
}

/// #1538: a view at the end of the log follows it, so new lines come into
/// view on each reload the way `tail -f` shows them.
#[test]
fn a_log_viewed_at_its_end_follows_new_lines_on_reload() {
    let tmp = tempfile::TempDir::new().unwrap();
    let (mut e, p, area) = open_rendered_log(tmp.path(), 2_000);
    e.scroll_down(usize::MAX / 2);
    let rows = log_body_rows(&e);
    assert_eq!(e.scroll + rows, 2_001, "the view is on the last line");
    append_log_lines(&p, 2_001, 2_005);
    assert_eq!(e.reload_or_flag_conflict(), ExternalChange::Reloaded);
    assert_eq!(e.scroll + rows, 2_006, "the new last line is in view");
    let mut buf = Buffer::empty(area);
    e.render(area, &mut buf);
    let text: String = buf.content().iter().map(|c| c.symbol()).collect();
    assert!(text.contains("line2005"), "and painted");
}

/// #1538: a log too large to index on open (past the synchronous head)
/// still follows its end: the place is settled again as the background
/// index catches up, rather than clamped to the head's line count.
#[test]
fn a_large_log_viewed_at_its_end_follows_it_once_the_index_catches_up() {
    let tmp = tempfile::TempDir::new().unwrap();
    let lines = (crate::log_view::HEAD_INDEX_BYTES as usize) / 9 + 50_000;
    let (mut e, p, _) = open_rendered_log(tmp.path(), lines);
    e.log.as_mut().unwrap().finish_index();
    e.scroll_down(usize::MAX / 2);
    let rows = log_body_rows(&e);
    assert_eq!(e.scroll + rows, lines + 1);
    append_log_lines(&p, lines + 1, lines + 3);
    assert_eq!(e.reload_or_flag_conflict(), ExternalChange::Reloaded);
    assert!(
        e.log.as_ref().unwrap().indexing(),
        "the tail indexes in the background"
    );
    e.log.as_mut().unwrap().finish_index();
    e.settle_log_reload();
    assert_eq!(e.scroll + rows, lines + 4, "the view lands on the new end");
}

/// Negative: a reader who scrolls while the reload's index is still
/// running keeps the place they scrolled to; the settle does not drag
/// them back to where the reload left them.
#[test]
fn scrolling_during_a_reload_index_cancels_the_pending_place() {
    let tmp = tempfile::TempDir::new().unwrap();
    let lines = (crate::log_view::HEAD_INDEX_BYTES as usize) / 9 + 50_000;
    let (mut e, p, _) = open_rendered_log(tmp.path(), lines);
    e.log.as_mut().unwrap().finish_index();
    e.scroll_down(usize::MAX / 2);
    append_log_lines(&p, lines + 1, lines + 3);
    assert_eq!(e.reload_or_flag_conflict(), ExternalChange::Reloaded);
    e.scroll_view_to(10);
    e.log.as_mut().unwrap().finish_index();
    e.settle_log_reload();
    assert_eq!(e.scroll, 10, "the reader's own scroll wins");
}

/// #1538: a second change to a large log while the first reload is still
/// indexing keeps following the end, rather than pinning the view to the
/// scroll the first reload's partial index clamped it to.
#[test]
fn a_second_reload_during_indexing_keeps_following_the_end() {
    let tmp = tempfile::TempDir::new().unwrap();
    let lines = (crate::log_view::HEAD_INDEX_BYTES as usize) / 9 + 50_000;
    let (mut e, p, _) = open_rendered_log(tmp.path(), lines);
    e.log.as_mut().unwrap().finish_index();
    e.scroll_down(usize::MAX / 2);
    let rows = log_body_rows(&e);
    append_log_lines(&p, lines + 1, lines + 3);
    assert_eq!(e.reload_or_flag_conflict(), ExternalChange::Reloaded);
    assert!(e.log.as_ref().unwrap().indexing());
    append_log_lines(&p, lines + 4, lines + 6);
    assert_eq!(e.reload_or_flag_conflict(), ExternalChange::Reloaded);
    assert!(e.log.as_ref().unwrap().indexing());
    e.log.as_mut().unwrap().finish_index();
    e.settle_log_reload();
    assert_eq!(
        e.scroll + rows,
        lines + 7,
        "the view lands on the newest end"
    );
}

/// Negative: a log truncated under the view (rotation, `> app.log`)
/// clamps to what is left instead of scrolling into blank rows, and one
/// shorter than a screen goes back to the top.
#[test]
fn a_truncated_log_clamps_its_scroll_on_reload() {
    let tmp = tempfile::TempDir::new().unwrap();
    let (mut e, p, _) = open_rendered_log(tmp.path(), 2_000);
    let rows = log_body_rows(&e);
    e.scroll_down(1_500);
    let mut body = String::from("\u{1b}[32mINFO\u{1b}[0m start\n");
    for i in 1..=99 {
        body.push_str(&format!("line{i}\n"));
    }
    std::fs::write(&p, &body).unwrap();
    assert_eq!(e.reload_or_flag_conflict(), ExternalChange::Reloaded);
    assert_eq!(e.log.as_ref().unwrap().len(), 100);
    assert_eq!(e.scroll, 100 - rows, "clamped to the last screen");

    std::fs::write(&p, "\u{1b}[32mINFO\u{1b}[0m rotated\n").unwrap();
    assert_eq!(e.reload_or_flag_conflict(), ExternalChange::Reloaded);
    assert_eq!(
        e.scroll, 0,
        "a log shorter than a screen shows from the top"
    );
}

/// A reload keeps the reader's selection and colour toggle, and drops a
/// selection that no longer points into the file.
#[test]
fn a_log_reload_keeps_the_selection_and_highlight_toggle() {
    let tmp = tempfile::TempDir::new().unwrap();
    let (mut e, p, _) = open_rendered_log(tmp.path(), 2_000);
    let flipped = !e.log.as_ref().unwrap().highlight();
    {
        let log = e.log.as_mut().unwrap();
        log.set_highlight(flipped);
        log.selection = Some(((10, 0), (12, 3)));
    }
    append_log_lines(&p, 2_001, 2_002);
    assert_eq!(e.reload_or_flag_conflict(), ExternalChange::Reloaded);
    let log = e.log.as_ref().unwrap();
    assert_eq!(log.highlight(), flipped);
    assert_eq!(log.selection, Some(((10, 0), (12, 3))));

    e.log.as_mut().unwrap().selection = Some(((1_900, 0), (1_950, 2)));
    std::fs::write(&p, "\u{1b}[32mINFO\u{1b}[0m rotated\nline1\n").unwrap();
    assert_eq!(e.reload_or_flag_conflict(), ExternalChange::Reloaded);
    assert_eq!(e.log.as_ref().unwrap().selection, None, "past the new end");
}

/// Colours resolve through the ACTIVE theme's ANSI palette, so a rendered
/// log matches the terminal panes rather than a hardcoded table.
#[test]
fn rendered_log_paints_colors_from_the_theme_palette() {
    let tmp = tempfile::TempDir::new().unwrap();
    let p = tmp.path().join("c.log");
    std::fs::write(&p, "\u{1b}[31mRED\u{1b}[0m\n").unwrap();
    let mut e = Editor::new();
    e.open(&p).unwrap();

    let area = Rect::new(0, 0, 40, 4);
    let mut buf = Buffer::empty(area);
    e.render(area, &mut buf);

    let (r, g, b) = e.theme.ansi()[1];
    // Find the painted "RED" rather than assuming where the frame and
    // header put it.
    let mut found = None;
    for y in 0..area.height {
        for x in 0..area.width {
            if buf[(x, y)].symbol() == "R" && buf[(x, y)].style().fg == Some(Color::Rgb(r, g, b)) {
                found = Some((x, y));
            }
        }
    }
    let (x, y) = found.expect("the red R paints somewhere in the body");
    assert_eq!(buf[(x + 1, y)].symbol(), "E", "the stripped text paints");
    assert_eq!(
        buf[(x + 1, y)].style().fg,
        Some(Color::Rgb(r, g, b)),
        "SGR 31 resolves through the theme's ANSI slot 1 across the span"
    );
}

/// SGR 9 reaches the painter as CROSSED_OUT, so a pane's struck-through
/// cells stay struck through in a rendered log.
#[test]
fn rendered_log_paints_strikeout() {
    let tmp = tempfile::TempDir::new().unwrap();
    let p = tmp.path().join("s.log");
    std::fs::write(&p, "\u{1b}[9mSTRUCK\u{1b}[0m plain\n").unwrap();
    let mut e = Editor::new();
    e.open(&p).unwrap();
    assert!(e.log.is_some(), "the fixture opens rendered");
    let area = Rect::new(0, 0, 40, 4);
    let mut buf = Buffer::empty(area);
    e.render(area, &mut buf);
    let mut struck = None;
    for y in 0..area.height {
        for x in 0..area.width {
            if buf[(x, y)].symbol() == "S"
                && buf[(x, y)]
                    .style()
                    .add_modifier
                    .contains(Modifier::CROSSED_OUT)
            {
                struck = Some((x, y));
            }
        }
    }
    let (x, y) = struck.expect("the struck S paints somewhere in the body");
    assert!(
        !buf[(x + 7, y)]
            .style()
            .add_modifier
            .contains(Modifier::CROSSED_OUT),
        "the reset ends the run before `plain`"
    );
}

#[test]
fn broken_svg_falls_through_to_the_text_editor() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("broken.svg");
    std::fs::write(&p, "this is not xml").unwrap();
    let mut e = Editor::new();
    e.open(&p).unwrap();
    assert!(e.image.is_none());
    assert_eq!(e.lines, vec!["this is not xml".to_string()]);
}

#[test]
fn extensionless_png_routes_to_the_image_preview_by_content() {
    let tmp = tempfile::tempdir().unwrap();
    let png = tmp.path().join("pic.png");
    image::RgbaImage::new(2, 2).save(&png).unwrap();
    let bare = tmp.path().join("logo");
    std::fs::copy(&png, &bare).unwrap();
    let mut e = Editor::new();
    e.open(&bare).unwrap();
    assert!(
        e.image.is_some(),
        "content routing must recognise the PNG without an extension"
    );
    assert!(e.hex.is_none());
}

#[test]
fn misnamed_image_extension_falls_through_to_the_real_content() {
    let tmp = tempfile::tempdir().unwrap();
    // Plain text wearing .png: the decode failure must fall through
    // to the text editor, not fail the whole open.
    let fake = tmp.path().join("notes.png");
    std::fs::write(&fake, "just words\n").unwrap();
    let mut e = Editor::new();
    e.open(&fake).unwrap();
    assert!(e.image.is_none());
    assert_eq!(e.lines, vec!["just words".to_string()]);

    // Binary garbage wearing .png: decode fails, content is binary,
    // the hex fallback catches it — never a dead-end.
    let junk = tmp.path().join("junk.png");
    std::fs::write(&junk, b"\x00\x01\x02\x03garbage").unwrap();
    let mut e = Editor::new();
    e.open(&junk).unwrap();
    assert!(e.hex.is_some(), "misnamed binary lands in hex");
}

#[test]
fn extensionless_workbook_routes_to_the_sheet_viewer_by_content() {
    let tmp = tempfile::tempdir().unwrap();
    let bare = tmp.path().join("report");
    write_minimal_xlsx(&bare);
    let mut e = Editor::new();
    e.open(&bare).unwrap();
    let sheet = e
        .sheet
        .as_ref()
        .expect("zip content routed to the sheet viewer");
    assert_eq!(sheet.kind, crate::sheet::SheetKind::Xlsx);
    let data = &sheet.sheets[0];
    let all: String = data
        .headers
        .iter()
        .chain(data.rows.iter().flatten())
        .cloned()
        .collect::<Vec<_>>()
        .join(",");
    assert!(all.contains("hello") && all.contains("42"), "cells: {all}");
}

/// #1002: the grid shows a SQL NULL as a dimmed `NULL`, apart from an
/// empty string, and a cell's newline and tab as `⏎` and `→` instead of
/// dropping them.
#[test]
fn the_sheet_grid_shows_null_and_control_characters() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("shop.db");
    rusqlite::Connection::open(&p)
        .unwrap()
        .execute_batch(
            "CREATE TABLE c (country TEXT, notes TEXT);
                 INSERT INTO c VALUES (NULL, 'a' || char(10) || 'b' || char(9) || 'c'), ('', 'x');",
        )
        .unwrap();
    let mut view = crate::sqlite_view::open_database(&p).unwrap();
    // The cursor sits on row 2's first cell, so row 1 draws plainly.
    view.sheets[0].cur_row = 1;
    let area = Rect::new(0, 0, 40, 6);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    render_sheet(
        &mut view,
        Some(&p),
        area,
        &mut buf,
        Color::Reset,
        crate::theme::Theme::default(),
    );
    let row = |y: u16| -> String { (0..area.width).map(|x| buf[(x, y)].symbol()).collect() };
    // Header pill, column headers, then the body.
    let first = row(2);
    assert!(first.contains("NULL"), "{first}");
    assert!(first.contains("a\u{23ce}b\u{2192}c"), "{first}");
    let null_x = first.find("NULL").unwrap() as u16;
    let cell = &buf[(null_x, 2)];
    assert!(
        cell.modifier.contains(Modifier::ITALIC),
        "NULL is styled apart"
    );
    assert_eq!(cell.fg, Color::DarkGray);
    assert!(!row(3).contains("NULL"), "'' stays empty: {}", row(3));
}

/// #1138: CJK, Hangul and emoji take two columns each. The grid sized
/// and filled cells in chars, so `서울특별시` showed as `서울특` and ran
/// into the next column (`大阪府2750000`).
#[test]
fn wide_characters_fit_their_column_and_keep_the_gap() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("cities.csv");
    std::fs::write(
        &p,
        "city,pref,pop\n東京都,東京,13960000\n大阪市,大阪府,2750000\n\
             Seoul,서울특별시,9500000\nemoji 🎉🎉🎉,x,1\n",
    )
    .unwrap();
    let mut e = Editor::new();
    e.open(&p).unwrap();
    let view = e.sheet.as_mut().unwrap();
    // The caret sits on the header-less last row, so the rows above
    // draw plainly.
    view.sheets[0].cur_row = 3;
    let area = Rect::new(0, 0, 60, 8);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    render_sheet(
        view,
        Some(&p),
        area,
        &mut buf,
        Color::Reset,
        crate::theme::Theme::default(),
    );
    // What a terminal shows on row `y`: a wide glyph's covered cell is
    // skipped, as the terminal draws the glyph over it.
    let row = |y: u16| -> String {
        let mut out = String::new();
        let mut x = 0;
        while x < area.width {
            let sym = buf[(x, y)].symbol();
            out.push_str(sym);
            x += unicode_width::UnicodeWidthStr::width(sym).max(1) as u16;
        }
        out
    };
    let screen: Vec<String> = (0..area.height).map(row).collect();
    let body = screen.join("\n");
    for whole in ["東京都", "大阪府", "서울특별시", "emoji 🎉🎉🎉"] {
        assert!(body.contains(whole), "{whole} is drawn whole:\n{body}");
    }
    assert!(
        !body.contains("大阪府2750000"),
        "a gap between columns:\n{body}"
    );
    assert!(
        !body.contains("시9500000"),
        "a gap between columns:\n{body}"
    );
    // Every value of a column starts at the same screen column.
    let col_of = |needle: &str| -> usize {
        let line = screen.iter().find(|l| l.contains(needle)).unwrap();
        let byte = line.find(needle).unwrap();
        unicode_width::UnicodeWidthStr::width(&line[..byte])
    };
    assert_eq!(col_of("13960000"), col_of("2750000"));
    assert_eq!(col_of("2750000"), col_of("9500000"));
    assert_eq!(col_of("大阪府"), col_of("서울특별시"));
}

/// #1138: the in-grid editor windows its text in screen columns too. A
/// value of wide characters longer than the column shows its tail with
/// the caret inside the slot, not twice the slot running over the next
/// column.
#[test]
fn the_in_grid_editor_keeps_wide_text_inside_its_column() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("cities.csv");
    std::fs::write(&p, "city,pref,pop\nSeoul,서울특별시,9500000\nx,y,1\n").unwrap();
    let mut e = Editor::new();
    e.open(&p).unwrap();
    let view = e.sheet.as_mut().unwrap();
    let value = "서울특별시서울특별시".to_string();
    view.sheets[0].cur_row = 0;
    view.sheets[0].cur_col = 1;
    view.editing = Some(crate::sheet::CellEdit {
        cursor: value.len(),
        value,
    });
    let area = Rect::new(0, 0, 50, 6);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    render_sheet(
        view,
        Some(&p),
        area,
        &mut buf,
        Color::Reset,
        crate::theme::Theme::default(),
    );
    let line = (0..area.height)
        .map(|y| {
            (0..area.width)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
        })
        .find(|l| l.contains("Seoul"))
        .unwrap();
    assert!(
        line.contains("9500000"),
        "the next column is intact: {line:?}"
    );
    // The tail that fits: 4 of the 10 glyphs (8 columns), then the caret.
    assert!(line.contains("울 특 별 시"), "{line:?}");
    assert!(!line.contains("서 울 특 별 시 서"), "{line:?}");
}

/// #1138 review: 20 CJK characters make a 40-column-wide column. In a
/// pane narrower than that, the grid drew no column at all; it now
/// draws that one clipped to the pane.
#[test]
fn a_column_wider_than_a_narrow_pane_is_drawn_clipped() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("long.csv");
    let long = "東京都".repeat(7);
    std::fs::write(&p, format!("name,n\n{long},1\nx,2\n")).unwrap();
    let mut e = Editor::new();
    e.open(&p).unwrap();
    let view = e.sheet.as_mut().unwrap();
    view.sheets[0].cur_row = 1;
    let area = Rect::new(0, 0, 30, 6);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    render_sheet(
        view,
        Some(&p),
        area,
        &mut buf,
        Color::Reset,
        crate::theme::Theme::default(),
    );
    let body = (0..area.height)
        .map(|y| {
            (0..area.width)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(body.contains("name"), "the header is drawn:\n{body}");
    assert!(
        body.contains("東 京 都 東 京 都"),
        "the value, clipped:\n{body}"
    );
}

#[test]
fn xlsx_manual_consent_precedes_writes_and_bulk_saves_never_confirm() {
    let dir = tempfile::tempdir().unwrap();
    let path = crate::sheet::tests::formatted_report_with_calc(
        dir.path(),
        "manual.xlsx",
        false,
        "",
        Some(
            r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>
        <row r="1"><c r="A1"><v>1</v></c></row>
        <row r="2"><c r="A2"><v>3</v></c><c r="B2"><f>A2*2</f><v>6</v></c></row>
        </sheetData></worksheet>"#,
        ),
        true,
    );
    let original = std::fs::read(&path).unwrap();
    let mut ed = Editor::new();
    ed.open(&path).unwrap();
    let view = ed.sheet.as_mut().unwrap();
    view.sheets[0].set_cell(0, 0, String::from("4"));
    view.cell_edits.push((0, 0, 0));
    view.dirty = true;
    ed.set_dirty(true);
    for direct in [false, false, true] {
        let err = ed.sheet_save(false, direct).expect_err("must confirm");
        assert!(err.to_string().contains("Manual calculation"));
        assert!(ed.dirty);
        assert_eq!(std::fs::read(&path).unwrap(), original);
    }
    ed.sheet_save(false, true).unwrap();
    assert!(!ed.dirty);
    assert!(ed.status.contains("Recalculate"));
    assert_eq!(
        crate::sheet::open_sheet(&path).unwrap().sheets[0].cell(0, 0),
        "4"
    );
}

#[test]
fn xlsx_disk_confirmation_never_overwrites_a_new_formula_or_clears_manual_results() {
    let dir = tempfile::tempdir().unwrap();
    for manual in [false, true] {
        let write = |formula: &str| {
            let xml = format!(
                r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>
            <row r="1"><c r="A1"><v>1</v></c></row>
            <row r="2"><c r="A2"><v>3</v></c><c r="B2"><f>{formula}</f><v>6</v></c></row>
            </sheetData></worksheet>"#
            );
            crate::sheet::tests::formatted_report_with_calc(
                dir.path(),
                "conflict.xlsx",
                false,
                "",
                Some(&xml),
                manual,
            )
        };
        let path = write("A2*2");
        let mut ed = Editor::new();
        ed.open(&path).unwrap();
        let col = usize::from(!manual);
        let view = ed.sheet.as_mut().unwrap();
        view.sheets[0].set_cell(0, col, String::from("9"));
        view.cell_edits.push((0, 0, col));
        view.dirty = true;
        ed.set_dirty(true);
        assert_eq!(ed.sheet_save(false, true).is_err(), manual);
        assert!(ed.dirty);
        write("A2*3+100");
        assert!(matches!(
            ed.sheet_save(false, true),
            Ok(SaveOutcome::DiskConflict)
        ));
        write("A2*4+200");
        assert!(matches!(
            ed.sheet_save(true, true),
            Ok(SaveOutcome::DiskConflict)
        ));
        let before = std::fs::read(&path).unwrap();
        assert_eq!(ed.sheet_save(true, true).is_err(), manual);
        assert!(ed.dirty);
        assert_eq!(std::fs::read(&path).unwrap(), before);
        ed.sheet_save(false, true).unwrap();
        assert!(!ed.dirty);
        assert_eq!(
            crate::sheet::open_sheet(&path).unwrap().sheets[0].cell(0, col),
            "9"
        );
    }
}

#[test]
fn xlsx_array_edits_remain_pending_while_neighboring_cells_save() {
    let dir = tempfile::tempdir().unwrap();
    let path = crate::sheet::tests::formatted_report_with_grid(
        dir.path(),
        "array.xlsx",
        false,
        "",
        Some(
            r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>
        <row r="1"><c r="A1"><v>1</v></c></row>
        <row r="2"><c r="A2"><v>3</v></c><c r="C2"><f t="array" ref="C2:D3">A2:B3*2</f><v>6</v></c><c r="D2"><v>4</v></c></row>
        <row r="3"><c r="C3"><v>8</v></c><c r="D3"><v>10</v></c></row>
        </sheetData></worksheet>"#,
        ),
    );
    let mut ed = Editor::new();
    ed.open(&path).unwrap();
    let view = ed.sheet.as_mut().unwrap();
    view.sheets[0].set_cell(0, 0, String::from("4"));
    view.sheets[0].set_cell(1, 3, String::from("55"));
    view.cell_edits.extend([(0, 0, 0), (0, 1, 3)]);
    view.dirty = true;
    ed.set_dirty(true);
    for _ in 0..2 {
        ed.sheet_save(false, true).unwrap();
        assert!(ed.dirty);
        assert!(ed.status.contains("Report!D3"), "{}", ed.status);
        let view = ed.sheet.as_ref().unwrap();
        assert_eq!(view.cell_edits, [(0, 1, 3)]);
        assert_eq!(view.sheets[0].cell(1, 3), "55");
        assert_eq!(
            crate::sheet::open_sheet(&path).unwrap().sheets[0].cell(0, 0),
            "4"
        );
    }
    let (_, cells) = ed.sheet_backup().unwrap();
    let mut reopened = Editor::new();
    reopened.open(&path).unwrap();
    assert!(reopened.restore_sheet_edits(None, &cells, true).is_empty());
    assert_eq!(reopened.sheet.as_ref().unwrap().sheets[0].cell(1, 3), "55");
    reopened.sheet_save(false, true).unwrap();
    assert!(reopened.dirty);
    assert!(reopened.status.contains("Report!D3"));
}

#[test]
fn xlsx_backups_keep_workbook_addresses_across_grid_origin_changes() {
    let dir = tempfile::tempdir().unwrap();
    let file = crate::sheet::tests::formatted_report_with_grid(
        dir.path(),
        "restore.xlsx",
        false,
        "",
        Some(
            r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>
            <row r="1"><c r="A1"><f>B3+1</f></c></row>
            <row r="2"><c r="B2"><v>11</v></c></row>
            <row r="3"><c r="B3"><v>22</v></c></row>
        </sheetData></worksheet>"#,
        ),
    );
    let mut ed = Editor::new();
    ed.sheet = Some(crate::sheet::open_sheet(&file).unwrap());
    let data = &ed.sheet.as_ref().unwrap().sheets[0];
    assert_eq!(data.origin, (0, 0));
    assert_eq!(data.value_origin, Some((1, 1)));
    let name = data.name.clone();
    let legacy = [(name.clone(), 0, 0, String::from("55"))];
    assert!(ed.restore_sheet_edits(None, &legacy, false).is_empty());
    assert_eq!(ed.sheet.as_ref().unwrap().sheets[0].cell(1, 1), "55");
    let (_, cells) = ed.sheet_backup().unwrap();
    assert_eq!(cells, [(name, 1, 1, String::from("55"))]);
    let data = &mut ed.sheet.as_mut().unwrap().sheets[0];
    data.origin = (1, 1);
    assert!(ed.restore_sheet_edits(None, &cells, true).is_empty());
    assert_eq!(ed.sheet.as_ref().unwrap().sheets[0].cell(0, 0), "55");
}

#[test]
fn a_wide_glyph_that_would_straddle_the_cell_edge_is_left_out() {
    let area = Rect::new(0, 0, 6, 1);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    buf.set_string(0, 0, "zzzzzz", Style::default());
    // Three columns hold one wide glyph; the second would need 4.
    write_cell(&mut buf, 0, 0, 3, "表表", Style::default());
    assert_eq!(buf[(0, 0)].symbol(), "表");
    assert_eq!(buf[(2, 0)].symbol(), " ", "the edge column is blank");
    assert_eq!(
        buf[(3, 0)].symbol(),
        "z",
        "nothing past the slot is touched"
    );
}

#[test]
fn oversized_csv_falls_back_with_explicit_note_while_oversized_xlsx_refuses() {
    // #1003: plain-text CSV/TSV files between the 25 MB grid cap and the 50 MB
    // text cap open as text with an explicit status note rather than dead-ending;
    // binary files wearing .csv open in hex with the cap note, and binary
    // workbooks (.xlsx) still keep their hard size refusal.
    let tmp = tempfile::tempdir().unwrap();

    // 1. Plain-text CSV past CSV_BYTES_CAP opens in text editor with note.
    let txt_csv = tmp.path().join("sales.csv");
    {
        use std::io::Write as _;
        let mut w = std::io::BufWriter::new(std::fs::File::create(&txt_csv).unwrap());
        let line = b"1,2026-01-01,customer_name,sku_12345,10,99.95\n";
        let mut written = 0u64;
        while written <= crate::sheet::CSV_BYTES_CAP {
            w.write_all(line).unwrap();
            written += line.len() as u64;
        }
        w.flush().unwrap();
    }
    let mut e = Editor::new();
    e.open(&txt_csv).unwrap();
    assert!(e.sheet.is_none() && e.hex.is_none());
    assert!(
        e.status.contains("as text: CSV over 25 MB grid limit"),
        "expected explicit text fallback note: {}",
        e.status
    );
    assert!(e.lines[0].starts_with("1,2026-01-01"));

    // 2. Binary/NUL-padded .csv past CSV_BYTES_CAP opens in hex with cap note.
    let bin_csv = tmp.path().join("sparse.csv");
    let f = std::fs::File::create(&bin_csv).unwrap();
    f.set_len(26 * 1024 * 1024).unwrap();
    drop(f);
    let mut e_bin = Editor::new();
    e_bin.open(&bin_csv).unwrap();
    assert!(e_bin.sheet.is_none() && e_bin.hex.is_some());
    assert!(
        e_bin.status.contains("CSV/TSV too large"),
        "hex fallback must carry cap note: {}",
        e_bin.status
    );

    // 3. Oversized .xlsx still errors loudly.
    let big_xlsx = tmp.path().join("huge.xlsx");
    let f = std::fs::File::create(&big_xlsx).unwrap();
    f.set_len(51 * 1024 * 1024).unwrap();
    drop(f);
    let mut e_xlsx = Editor::new();
    let err = e_xlsx.open(&big_xlsx).unwrap_err().to_string();
    assert!(
        err.contains("too large"),
        "xlsx keeps the size refusal: {err}"
    );
}

/// #1003: a cell edit survives hot exit without changing the quoted
/// bytes of its neighbours or the original delimiter and line endings.
#[test]
fn csv_european_edit_and_backup_preserve_untouched_records() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("kunden.csv");
    let prefix = "\u{feff}sep=;\r\nName;Stadt;Betrag\r\n\"Müller; Hans\";Berlin;\"1.234,50\"\r\n\"Schmidt, Anna\";München;\"99,00\"\r\n";
    std::fs::write(&path, format!("{prefix}Klein;Hamburg;\"12,30\"\r\n")).unwrap();
    let mut e = Editor::new();
    e.open(&path).unwrap();
    let view = e.sheet.as_mut().unwrap();
    assert_eq!(view.sheets[0].cell(2, 2), "12,30");
    view.sheets[0].set_cell(2, 2, "12,40".into());
    view.dirty = true;
    let (text, cells) = e.sheet_backup().unwrap();
    let mut restored = Editor::new();
    restored.open(&path).unwrap();
    restored.restore_sheet_edits(text.as_deref(), &cells, false);
    assert_eq!(
        restored.sheet.as_ref().unwrap().sheets[0].cell(2, 2),
        "12,40"
    );
    restored.sheet_save(false, true).unwrap();
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(saved.starts_with(prefix), "{saved:?}");
    let reopened = crate::sheet::open_sheet(&path).unwrap();
    assert_eq!(reopened.sheets[0].cell(2, 2), "12,40");

    // Replacing the disk file with a comma CSV before recovery must still
    // parse the semicolon backup using its own BOM, sep=, and delimiter.
    std::fs::write(&path, "a,b\n1,2\n").unwrap();
    let mut replaced = Editor::new();
    replaced.open(&path).unwrap();
    assert_eq!(replaced.sheet.as_ref().unwrap().delim, b',');
    replaced.restore_sheet_edits(text.as_deref(), &cells, false);
    let rview = replaced.sheet.as_ref().unwrap();
    assert_eq!(rview.delim, b';');
    assert!(rview.has_utf8_bom);
    assert_eq!(rview.sep_header.as_deref(), Some("sep=;"));
    assert_eq!(rview.sheets[0].headers, ["Name", "Stadt", "Betrag"]);
    assert_eq!(rview.sheets[0].cell(2, 2), "12,40");

    // Same when the semicolon backup had no `sep=` directive (pure sniffed `;`).
    let plain_path = tmp.path().join("plain_semi.csv");
    std::fs::write(&plain_path, "Item;Price\nBolt;1,23\nNut;2,34\n").unwrap();
    let mut e2 = Editor::new();
    e2.open(&plain_path).unwrap();
    let v2 = e2.sheet.as_mut().unwrap();
    v2.sheets[0].set_cell(0, 1, "1,99".into());
    v2.dirty = true;
    let (text2, cells2) = e2.sheet_backup().unwrap();
    std::fs::write(&plain_path, "x,y\n9,8\n").unwrap();
    let mut r2 = Editor::new();
    r2.open(&plain_path).unwrap();
    assert_eq!(r2.sheet.as_ref().unwrap().delim, b',');
    r2.restore_sheet_edits(text2.as_deref(), &cells2, false);
    let rv2 = r2.sheet.as_ref().unwrap();
    assert_eq!(rv2.delim, b';');
    assert!(!rv2.has_utf8_bom);
    assert_eq!(rv2.sep_header, None);
    assert_eq!(rv2.sheets[0].headers, ["Item", "Price"]);
    assert_eq!(rv2.sheets[0].cell(0, 1), "1,99");
}

/// #1003: embedded newlines/tabs show visibly in cells and the selected cell's
/// full value appears in the sheet status bar.
#[test]
fn sheet_status_bar_shows_selected_multiline_cell_value() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("quoted.csv");
    std::fs::write(&p, "id,name,comment\n2,Ann,\"multi\nline\tnote\"\n").unwrap();
    let mut e = Editor::new();
    e.open(&p).unwrap();
    let view = e.sheet.as_mut().unwrap();
    view.sheets[0].cur_row = 0;
    view.sheets[0].cur_col = 2;
    let area = Rect::new(0, 0, 80, 6);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    render_sheet(
        view,
        Some(&p),
        area,
        &mut buf,
        Color::Reset,
        crate::theme::Theme::default(),
    );
    let row = |y: u16| -> String { (0..area.width).map(|x| buf[(x, y)].symbol()).collect() };
    assert!(
        row(2).contains("multi\u{23ce}line\u{2192}note"),
        "grid cell shows visible markers: {}",
        row(2)
    );
    assert!(
        row(5).contains("comment: multi\u{23ce}line\u{2192}note"),
        "status bar shows selected cell full value: {}",
        row(5)
    );
}

#[test]
fn workbook_misnamed_as_csv_still_reaches_the_sheet_viewer() {
    // #188 review: a real xlsx wearing .csv fails the CSV parse and
    // falls through; the zip retry guard must only skip the ONE
    // route that already ran (.xlsx), not every sheet extension.
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("data.csv");
    write_minimal_xlsx(&p);
    let mut e = Editor::new();
    e.open(&p).unwrap();
    let sheet = e.sheet.as_ref().expect("zip content retried as xlsx");
    assert_eq!(sheet.kind, crate::sheet::SheetKind::Xlsx);
}

#[test]
fn extensionless_pdf_and_plain_zip_never_dead_end() {
    let tmp = tempfile::tempdir().unwrap();
    // A real-enough PDF head: whether poppler is installed decides
    // pdf-vs-hex, but the open must SUCCEED either way.
    let pdf = tmp.path().join("doc");
    std::fs::write(
        &pdf,
        b"%PDF-1.4\n1 0 obj\n<<>>\nendobj\ntrailer\n<<>>\n%%EOF\n\x00",
    )
    .unwrap();
    let mut e = Editor::new();
    e.open(&pdf).unwrap();
    assert!(
        e.image.as_ref().is_some_and(|i| i.pdf.is_some()) || e.hex.is_some(),
        "a sniffed PDF opens in the reader or falls to hex, never errors"
    );
    // Its first page renders on a job (#2827): one that will not render
    // lands in hex then, saying why.
    settle_pdf_jobs(&mut e);
    assert!(
        e.pdf_page_shown() || e.hex.is_some(),
        "a sniffed PDF that would not render falls to hex; status: {}",
        e.status
    );

    // A zip that is NOT a workbook: the xlsx attempt fails, the hex
    // fallback catches it.
    let plain = tmp.path().join("bundle");
    let f = std::fs::File::create(&plain).unwrap();
    let mut z = zip::ZipWriter::new(f);
    let opts =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    use std::io::Write as _;
    z.start_file("readme.txt", opts).unwrap();
    z.write_all(b"inside").unwrap();
    z.finish().unwrap();
    let mut e = Editor::new();
    e.open(&plain).unwrap();
    assert!(
        e.archive.is_some(),
        "a non-workbook zip lands in the archive browser (#179)"
    );
    assert!(e.sheet.is_none() && e.hex.is_none());
}

/// A file sniffed as a PDF whose first page will not render goes to the hex
/// viewer saying why (#2827): the render is on a job now, and its failure
/// lands where the open's used to.
#[test]
fn a_sniffed_pdf_that_will_not_render_lands_in_hex_saying_why() {
    if crate::pdf::detect_backend().is_none() {
        eprintln!("skipping: no PDF rasteriser installed");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let pdf = tmp.path().join("notes");
    std::fs::write(&pdf, b"%PDF-1.4\nnot really a pdf\n\x00\x01").unwrap();
    let mut e = Editor::new();
    e.open(&pdf).unwrap();
    settle_pdf_jobs(&mut e);
    assert!(e.hex.is_some(), "status: {}", e.status);
    assert!(
        e.hex_routed_because()
            .is_some_and(|why| why.contains("PDF viewer could not render")),
        "{:?}",
        e.hex_routed_because()
    );
}

/// A render that ran to its end but left nothing readable is a failed
/// render, as the open that waited for it said, not a page that shows
/// nothing for good (#2829 review).
#[test]
fn a_render_that_left_nothing_readable_is_a_failed_render() {
    assert!(super::viewers::readable_page(Vec::new()).is_err());
    assert!(super::viewers::readable_page(b"not a picture".to_vec()).is_err());
    let mut png = Vec::new();
    image::RgbaImage::from_pixel(2, 2, image::Rgba([0, 0, 0, 255]))
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    assert_eq!(super::viewers::readable_page(png.clone()), Ok(png));
}

/// A `.pdf` whose first page will not render keeps its tab, which says the
/// page is not rendered, and asking for a page asks again (#2827).
#[test]
fn a_pdf_whose_first_page_will_not_render_keeps_its_tab_and_asks_again() {
    if crate::pdf::detect_backend().is_none() {
        eprintln!("skipping: no PDF rasteriser installed");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let pdf = tmp.path().join("half-written.pdf");
    std::fs::write(&pdf, b"%PDF-1.4\nnot really a pdf\n").unwrap();
    let mut e = Editor::new();
    e.open(&pdf).unwrap();
    settle_pdf_jobs(&mut e);
    assert!(e.image.as_ref().is_some_and(|i| i.pdf.is_some()));
    assert!(!e.pdf_page_shown());
    assert!(e.status.contains("failed"), "{}", e.status);
    e.set_pdf_page(1);
    assert!(
        e.pdf_jobs.rendering(),
        "page 1 is asked for again, though it is the current page"
    );
}

fn gzip_to(path: &Path, data: &[u8]) {
    use std::io::Write as _;
    let mut gz = flate2::write::GzEncoder::new(
        std::fs::File::create(path).unwrap(),
        flate2::Compression::fast(),
    );
    gz.write_all(data).unwrap();
    gz.finish().unwrap();
}

fn log_lines(e: &mut Editor, n: usize) -> Vec<String> {
    let view = e.log.as_mut().expect("the log view");
    view.ensure(0, n).unwrap();
    (0..n)
        .filter_map(|i| view.visible_text(i).map(str::to_string))
        .collect()
}

/// #1469: a rotated log, gzipped alone, opens as its text, read-only,
/// under its own name; it opened as a hex dump of the gzip bytes.
#[test]
fn a_gzipped_log_opens_as_its_text() {
    let tmp = tempfile::tempdir().unwrap();
    let gz = tmp.path().join("app.log.1.gz");
    gzip_to(&gz, b"2026-10-04 INFO request id=1\n2026-10-04 WARN slow\n");
    let mut e = Editor::new();
    e.open(&gz).unwrap();
    assert!(e.hex.is_none(), "not hex");
    assert_eq!(e.path.as_deref(), Some(gz.as_path()), "the tab is the .gz");
    assert_eq!(
        log_lines(&mut e, 2),
        ["2026-10-04 INFO request id=1", "2026-10-04 WARN slow"]
    );
    assert!(e.status.contains("read-only"), "{}", e.status);
}

/// #1469: any text compresses the same way: a `data.json.gz` opens as
/// its JSON.
#[test]
fn a_gzipped_json_file_opens_as_its_text() {
    let tmp = tempfile::tempdir().unwrap();
    let gz = tmp.path().join("data.json.gz");
    gzip_to(&gz, b"{\"a\": 1}\n");
    let mut e = Editor::new();
    e.open(&gz).unwrap();
    assert_eq!(log_lines(&mut e, 1), ["{\"a\": 1}"]);
}

/// #1469 negative: the decompressed text is never saved over the
/// archive, and the .gz on disk is unchanged.
#[test]
fn a_gunzipped_tab_is_never_saved_over_the_archive() {
    let tmp = tempfile::tempdir().unwrap();
    let gz = tmp.path().join("dump.sql.gz");
    gzip_to(&gz, b"select 1;\n");
    let before = std::fs::read(&gz).unwrap();
    let mut e = Editor::new();
    e.open(&gz).unwrap();
    assert!(
        e.save_to_disk_force().is_err(),
        "a read-only view saves nothing"
    );
    assert_eq!(std::fs::read(&gz).unwrap(), before);
}

/// #1469 negative: a gzip of binary data stays a hex dump, and a tar.gz
/// still opens the archive browser.
#[test]
fn binary_gzip_stays_hex_and_a_tar_gz_stays_an_archive() {
    let tmp = tempfile::tempdir().unwrap();
    let bin = tmp.path().join("blob.bin.gz");
    gzip_to(&bin, &[0u8, 1, 2, 3, 0, 0, 0xff, 0xfe, 0, 7]);
    let mut e = Editor::new();
    e.open(&bin).unwrap();
    assert!(e.hex.is_some() && e.log.is_none());

    let tgz = tmp.path().join("bundle.gz");
    let gz = flate2::write::GzEncoder::new(
        std::fs::File::create(&tgz).unwrap(),
        flate2::Compression::fast(),
    );
    let mut t = tar::Builder::new(gz);
    let data = b"tar payload";
    let mut hdr = tar::Header::new_gnu();
    hdr.set_size(data.len() as u64);
    hdr.set_mode(0o644);
    hdr.set_cksum();
    t.append_data(&mut hdr, "inner/file.txt", &data[..])
        .unwrap();
    t.into_inner().unwrap().finish().unwrap();
    let mut e = Editor::new();
    e.open(&tgz).unwrap();
    assert!(e.archive.is_some() && e.log.is_none());
}

/// #1469 review: a UTF-16 payload, which the UTF-8 log view would
/// render as NULs and replacement characters, stays hex.
#[test]
fn a_gzipped_utf16_file_stays_hex() {
    let tmp = tempfile::tempdir().unwrap();
    let gz = tmp.path().join("notes.txt.gz");
    let mut data = vec![0xff, 0xfe];
    for u in "hello\n".encode_utf16() {
        data.extend_from_slice(&u.to_le_bytes());
    }
    gzip_to(&gz, &data);
    let mut e = Editor::new();
    e.open(&gz).unwrap();
    assert!(e.hex.is_some() && e.log.is_none());
}

/// #1469 review: a gzip larger than the in-memory text cap still opens
/// as its text when it decompresses under the gunzip cap; the size
/// guard used to send it to hex before the gzip route ran.
#[test]
fn a_gzip_past_the_text_cap_still_opens_as_its_text() {
    use std::io::Write as _;
    let tmp = tempfile::tempdir().unwrap();
    let gz = tmp.path().join("big.log.gz");
    let mut enc = flate2::write::GzEncoder::new(
        std::fs::File::create(&gz).unwrap(),
        flate2::Compression::none(),
    );
    let line = b"2026-10-04 INFO a line of a big rotated log\n";
    let mut written = 0u64;
    while written <= MAX_FILE_BYTES {
        enc.write_all(line).unwrap();
        written += line.len() as u64;
    }
    enc.finish().unwrap();
    assert!(std::fs::metadata(&gz).unwrap().len() > MAX_FILE_BYTES);
    let mut e = Editor::new();
    e.open(&gz).unwrap();
    assert!(e.hex.is_none(), "not hex");
    assert_eq!(
        log_lines(&mut e, 1),
        ["2026-10-04 INFO a line of a big rotated log"]
    );
}

/// #1469 review: a link planted at the scratch name is replaced, never
/// followed, so opening a gzip cannot overwrite the link's target.
#[cfg(unix)]
#[test]
fn a_link_planted_at_the_gunzip_scratch_name_is_not_followed() {
    let tmp = tempfile::tempdir().unwrap();
    let gz = tmp.path().join("planted.log.gz");
    gzip_to(&gz, b"decompressed text\n");
    let victim = tmp.path().join("victim.txt");
    std::fs::write(&victim, b"keep me").unwrap();
    let key = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        gz.as_path().hash(&mut h);
        h.finish()
    };
    let scratch = gunzip_scratch_dir().unwrap().join(gunzip_copy_name(
        key,
        std::process::id(),
        0,
        "planted.log",
    ));
    let _ = std::fs::remove_file(&scratch);
    std::os::unix::fs::symlink(&victim, &scratch).unwrap();
    let mut e = Editor::new();
    e.open(&gz).unwrap();
    assert_eq!(std::fs::read(&victim).unwrap(), b"keep me");
    assert!(!std::fs::symlink_metadata(&scratch).unwrap().is_symlink());
    assert_eq!(log_lines(&mut e, 1), ["decompressed text"]);
    let _ = std::fs::remove_file(&scratch);
}

/// #2675: the decompressed copy lasts only while a tab shows it. Opening
/// something else in the tab, or closing it, deletes the copy; it used to
/// stay in the temp folder until the machine cleared it.
#[test]
fn a_gunzipped_copy_is_deleted_once_no_tab_shows_it() {
    let tmp = tempfile::tempdir().unwrap();
    let gz = tmp.path().join("app.log.1.gz");
    gzip_to(&gz, b"a rotated line\n");
    let other = tmp.path().join("notes.txt");
    std::fs::write(&other, "plain\n").unwrap();
    let mut e = Editor::new();
    e.open(&gz).unwrap();
    let copy = e.log.as_ref().expect("the log view").path.clone();
    assert!(copy.exists(), "the tab reads its decompressed copy");
    e.open(&other).unwrap();
    assert!(e.log.is_none(), "the tab now shows the text file");
    assert!(!copy.exists(), "opening another file deletes the copy");
    e.open(&gz).unwrap();
    let copy = e.log.as_ref().expect("the log view").path.clone();
    assert!(copy.exists());
    drop(e);
    assert!(!copy.exists(), "closing the tab deletes the copy");
}

/// #2675: a gzip that is cut short fails partway through decompressing
/// and opens as hex. The part already written used to stay behind.
#[test]
fn a_gzip_cut_short_leaves_no_partial_copy() {
    let tmp = tempfile::tempdir().unwrap();
    let gz = tmp.path().join("cut.log.gz");
    let text: String = (0..20_000)
        .map(|i| format!("{i:08} a line of a rotated log\n"))
        .collect();
    gzip_to(&gz, text.as_bytes());
    let whole = std::fs::read(&gz).unwrap();
    std::fs::write(&gz, &whole[..whole.len() / 2]).unwrap();
    let mut e = Editor::new();
    e.open(&gz).unwrap();
    assert!(e.log.is_none(), "a gzip cut short is not shown as text");
    let key = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        gz.as_path().hash(&mut h);
        h.finish()
    };
    let prefix = format!("{key:016x}-");
    let left: Vec<_> = std::fs::read_dir(gunzip_scratch_dir().unwrap())
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(&prefix))
        .collect();
    assert!(left.is_empty(), "partial copies left behind: {left:?}");
}

/// #2676 review (Codex): a gzip whose name is near the 255 bytes a file
/// name may have still opens as text. Its copy's name added a prefix to the
/// whole name, went past the limit, and the gzip fell back to hex.
#[test]
fn a_gzip_with_a_long_name_still_opens_as_text() {
    let tmp = tempfile::tempdir().unwrap();
    let gz = tmp.path().join(format!("{}.log.gz", "a".repeat(244)));
    gzip_to(&gz, b"a line with a long name\n");
    let mut e = Editor::new();
    e.open(&gz).unwrap();
    assert!(e.hex.is_none(), "not hex");
    assert_eq!(log_lines(&mut e, 1), ["a line with a long name"]);
    let copy = e.log.as_ref().expect("the log view").path.clone();
    let name = copy.file_name().unwrap().to_str().unwrap();
    assert!(name.len() <= 255 && name.ends_with("aaa.log"), "{name}");
}

/// #2675: two tabs on one archive read copies of their own, so closing
/// one never deletes the text the other is showing.
#[test]
fn closing_one_of_two_tabs_on_an_archive_keeps_the_others_text() {
    let tmp = tempfile::tempdir().unwrap();
    let gz = tmp.path().join("shared.log.gz");
    gzip_to(&gz, b"first line\nsecond line\n");
    let mut a = Editor::new();
    a.open(&gz).unwrap();
    let mut b = Editor::new();
    b.open(&gz).unwrap();
    let b_copy = b.log.as_ref().expect("the log view").path.clone();
    assert_ne!(a.log.as_ref().expect("the log view").path, b_copy);
    drop(a);
    assert!(b_copy.exists(), "the other tab's copy stays");
    assert_eq!(log_lines(&mut b, 2), ["first line", "second line"]);
}

/// #2675: a copy whose croft is gone, killed or cut off with its ssh
/// session, is deleted the next time an archive opens. A running croft's
/// copies stay, even one this user may not signal (#2676 review), and so
/// do files that are not copies. This process's own go only on the way out
/// that skips the tabs' clean-up.
#[cfg(unix)]
#[test]
fn copies_of_a_croft_that_is_gone_are_swept() {
    let dir = tempfile::tempdir().unwrap();
    let mut child = std::process::Command::new("true").spawn().unwrap();
    let gone = child.id();
    child.wait().unwrap();
    let running = std::os::unix::process::parent_id();
    let me = std::process::id();
    let copy = |pid| gunzip_copy_name(0xabc, pid, 0, "app.log");
    let older = format!("{:016x}-app.log", 0xabc);
    // Process 1 always runs, and a user other than root may not signal it:
    // a probe that is refused must not read as a process that is gone.
    let init = copy(1);
    for name in [
        copy(gone),
        copy(running),
        copy(me),
        init.clone(),
        "notes.txt".into(),
        older.clone(),
    ] {
        std::fs::write(dir.path().join(name), b"x").unwrap();
    }
    let kept = |name: &str| dir.path().join(name).exists();
    sweep_gunzip_copies(dir.path(), false);
    assert!(!kept(&copy(gone)), "the copy of a croft that is gone");
    assert!(kept(&copy(running)) && kept(&copy(me)));
    assert!(kept(&init), "a process this user may not signal still runs");
    assert!(
        kept("notes.txt") && kept(&older),
        "files that are not copies"
    );
    sweep_gunzip_copies(dir.path(), true);
    assert!(!kept(&copy(me)), "this process's own, on the way out");
    assert!(kept(&copy(running)));
}

#[test]
fn preview_openers_supersede_a_diff_view_and_its_arrow_rects() {
    // #187 review: only `open`'s TEXT tail cleared `diff`, and the
    // preview arms return before the render's arrow-rect clearing —
    // a diff tab reopened as a preview kept its "left ↔ right"
    // label, its caret, and clickable hunk arrows.
    let tmp = tempfile::tempdir().unwrap();
    let bin = tmp.path().join("blob.bin");
    std::fs::write(&bin, b"\x00\x01\x02").unwrap();
    let mut e = Editor::new();
    e.diff = Some(crate::widgets::diff::DiffData::build(
        std::path::PathBuf::from("left.txt"),
        std::path::PathBuf::from("right.txt"),
        vec![String::from("a")],
        vec![String::from("b")],
    ));
    e.diff_prev_arrow = Rect {
        x: 1,
        y: 1,
        width: 3,
        height: 1,
    };
    e.diff_next_arrow = e.diff_prev_arrow;
    e.open(&bin).unwrap();
    assert!(e.hex.is_some());
    assert!(e.diff.is_none(), "the diff view is superseded");
    assert_eq!(e.diff_prev_arrow, Rect::default(), "stale hit rect cleared");
    assert_eq!(e.diff_next_arrow, Rect::default());

    let png = tmp.path().join("pic.png");
    image::RgbaImage::new(2, 2).save(&png).unwrap();
    let mut e = Editor::new();
    e.diff = Some(crate::widgets::diff::DiffData::build(
        std::path::PathBuf::from("left.txt"),
        std::path::PathBuf::from("right.txt"),
        vec![String::from("a")],
        vec![String::from("b")],
    ));
    e.open(&png).unwrap();
    assert!(e.image.is_some());
    assert!(e.diff.is_none(), "image opener supersedes the diff too");
}

#[test]
fn hex_render_narrower_than_the_8_byte_layout_paints_no_half_grid() {
    // #187 review: between the old 24-col floor and the 8-byte
    // layout's real need, the per-cell clip painted offsets with no
    // bytes. The empty state is the clamped header alone.
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("blob.bin");
    std::fs::write(&p, vec![0u8; 64]).unwrap();
    let mut ed = Editor::new();
    ed.open(&p).unwrap();
    let area = Rect {
        x: 0,
        y: 0,
        width: 34, // inner 32: >= 24, < the 44 the 8-byte layout needs
        height: 10,
    };
    let mut buf = ratatui::buffer::Buffer::empty(area);
    ratatui::widgets::Widget::render(&mut ed, area, &mut buf);
    let mut all = String::new();
    for y in 0..area.height {
        for x in 0..area.width {
            all.push_str(buf[(x, y)].symbol());
        }
        all.push('\n');
    }
    assert!(all.contains("HEX"), "header still names the tab: {all}");
    assert!(
        !all.contains("00000000"),
        "no offset column without bytes to go with it: {all}"
    );
    assert!(!all.contains("00 "), "no lone byte cells: {all}");
    let view = ed.hex.as_ref().unwrap();
    assert_eq!(
        view.layout.data_rows, 0,
        "empty state publishes no hit-test rows"
    );
}

#[test]
fn pending_hex_edits_survive_a_reclick_and_die_on_revert() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("blob.bin");
    std::fs::write(&p, vec![0u8; 8]).unwrap();
    let mut e = Editor::new();
    e.open(&p).unwrap();
    e.hex.as_mut().unwrap().apply_edit(0, 0x77);
    e.dirty = true;
    // A same-path re-open (tree re-click) must not drop the edits.
    e.open(&p).unwrap();
    assert_eq!(e.hex.as_ref().unwrap().effective_byte(0), Some(0x77));
    // Revert is the explicit discard: disk truth returns.
    e.revert_to_disk().unwrap();
    assert!(!e.hex.as_ref().unwrap().has_edits());
    assert_eq!(e.hex.as_ref().unwrap().effective_byte(0), Some(0));
    assert!(!e.dirty);
}

#[test]
fn hex_render_drops_to_8_bytes_per_row_in_a_narrow_pane() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("blob.bin");
    std::fs::write(&p, vec![0x00u8; 64]).unwrap();
    let mut ed = Editor::new();
    ed.open(&p).unwrap();
    let area = Rect {
        x: 0,
        y: 0,
        width: 60,
        height: 10,
    };
    let mut buf = ratatui::buffer::Buffer::empty(area);
    ratatui::widgets::Widget::render(&mut ed, area, &mut buf);
    assert_eq!(ed.hex.as_ref().unwrap().bytes_per_row, 8);
}

#[test]
fn hex_view_swaps_away_cleanly_when_a_text_file_reopens() {
    // The same tab object is reused across opens (the sheet/image
    // precedent): a hex tab navigated away to a text file must drop
    // the hex state, and vice versa.
    let tmp = tempfile::tempdir().unwrap();
    let bin = tmp.path().join("blob.bin");
    std::fs::write(&bin, b"\x00\x01\x02").unwrap();
    let txt = tmp.path().join("notes.txt");
    std::fs::write(&txt, "hello\n").unwrap();
    let mut e = Editor::new();
    e.open(&bin).unwrap();
    assert!(e.hex.is_some());
    e.open(&txt).unwrap();
    assert!(e.hex.is_none(), "text reopen drops the hex state");
    assert_eq!(e.lines, vec!["hello".to_string()]);
    e.open(&bin).unwrap();
    assert!(e.hex.is_some(), "and back again");
    assert_eq!(e.lines, vec![String::new()]);
}

fn diag(
    start_line: u32,
    start_char: u32,
    end_line: u32,
    end_char: u32,
    severity: crate::lsp::manager::DiagnosticSeverity,
) -> crate::lsp::manager::Diagnostic {
    crate::lsp::manager::Diagnostic {
        start_line,
        start_char,
        end_line,
        end_char,
        severity,
        message: String::from("test diagnostic"),
        tags: Default::default(),
        code: None,
        origin: None,
    }
}

// --- Overview ruler ---------------------------------------------------

/// A 100-line buffer with a path, so git marks and diagnostics can attach.
fn ruler_editor() -> Editor {
    let body: String = (1..=100).map(|i| format!("line {i}\n")).collect();
    let mut e = editor_with(&body);
    e.path = Some(std::path::PathBuf::from("/tmp/ruler.rs"));
    e
}

#[test]
fn an_unmarked_file_produces_an_empty_ruler() {
    let mut e = ruler_editor();
    let rows = e.overview_ruler_rows(20);
    assert_eq!(rows.len(), 20, "one slot per track row");
    assert!(rows.iter().all(|r| r.is_none()));
}

#[test]
fn a_zero_height_track_asks_for_no_slots() {
    let mut e = ruler_editor();
    assert!(e.overview_ruler_rows(0).is_empty());
}

#[test]
fn an_empty_buffer_does_not_divide_by_its_line_count() {
    let mut e = Editor::new();
    e.lines.clear();
    assert_eq!(e.overview_ruler_rows(10).len(), 10);
}

/// #1030: a quick-fix request hands a server its diagnostic as sent, but
/// not once the buffer has changed since: the fix in its `data` would
/// land where the text used to be.
#[test]
fn a_diagnostic_loses_its_origin_once_the_buffer_changes() {
    let mut e = editor_with("import os\n");
    let wire = lsp_types::Diagnostic {
        message: "`os` imported but unused".into(),
        data: Some(serde_json::json!({ "fix": "remove" })),
        ..Default::default()
    };
    let d = crate::lsp::client::convert_diagnostic("ruff", &wire);
    e.apply_diagnostics(PathBuf::from("/w/a.py"), vec![d]);
    let sent = e.diagnostics_in_line_range(0, 0);
    assert!(sent[0].origin.is_some(), "unchanged: sent as published");
    e.insert_char('x');
    let sent = e.diagnostics_in_line_range(0, 0);
    assert_eq!(sent.len(), 1);
    assert!(sent[0].origin.is_none(), "edited: rebuilt, without `data`");
}

#[test]
fn a_diagnostic_lands_on_the_track_row_its_line_maps_to() {
    use crate::lsp::manager::DiagnosticSeverity;
    let mut e = ruler_editor();
    let p = e.path.clone().unwrap();
    // Line 51 (0-based 50) of 100 lines on a 20-row track => row 10.
    e.apply_diagnostics(p, vec![diag(50, 0, 50, 4, DiagnosticSeverity::Error)]);
    let rows = e.overview_ruler_rows(20);
    assert_eq!(rows[10], Some(OverviewMark::Error));
    assert_eq!(
        rows.iter().filter(|r| r.is_some()).count(),
        1,
        "one diagnostic must not smear across the track"
    );
}

#[test]
fn the_last_line_maps_inside_the_track_rather_than_one_past_it() {
    use crate::lsp::manager::DiagnosticSeverity;
    let mut e = ruler_editor();
    let p = e.path.clone().unwrap();
    e.apply_diagnostics(p, vec![diag(99, 0, 99, 1, DiagnosticSeverity::Error)]);
    let rows = e.overview_ruler_rows(20);
    assert_eq!(
        rows[19],
        Some(OverviewMark::Error),
        "the final line belongs on the final track row, not out of bounds"
    );
}

#[test]
fn an_error_outranks_a_warning_sharing_a_track_row() {
    use crate::lsp::manager::DiagnosticSeverity;
    let mut e = ruler_editor();
    let p = e.path.clone().unwrap();
    // Lines 0 and 1 both compress onto track row 0 (100 lines / 10 rows).
    e.apply_diagnostics(
        p,
        vec![
            diag(0, 0, 0, 1, DiagnosticSeverity::Warning),
            diag(1, 0, 1, 1, DiagnosticSeverity::Error),
        ],
    );
    assert_eq!(
        e.overview_ruler_rows(10)[0],
        Some(OverviewMark::Error),
        "a broken build must not be hidden behind a warning on the next line"
    );
}

#[test]
fn hints_and_information_stay_off_the_ruler() {
    use crate::lsp::manager::DiagnosticSeverity;
    let mut e = ruler_editor();
    let p = e.path.clone().unwrap();
    e.apply_diagnostics(
        p,
        vec![
            diag(10, 0, 10, 1, DiagnosticSeverity::Hint),
            diag(30, 0, 30, 1, DiagnosticSeverity::Information),
        ],
    );
    assert!(
        e.overview_ruler_rows(20).iter().all(|r| r.is_none()),
        "advisory diagnostics would crowd the one column real problems use"
    );
}

#[test]
fn search_matches_are_ticked_only_where_the_highlighter_agrees() {
    let mut e = ruler_editor();
    e.lines[20] = String::from("needle here");
    e.lines[60] = String::from("NEEDLE shouting");
    e.search_highlight = Some(String::from("needle"));
    // Case-insensitive by default: both lines match.
    let rows = e.overview_ruler_rows(10);
    assert_eq!(rows[2], Some(OverviewMark::SearchMatch));
    assert_eq!(rows[6], Some(OverviewMark::SearchMatch));

    e.search_highlight_opts.case_sensitive = true;
    let rows = e.overview_ruler_rows(10);
    assert_eq!(rows[2], Some(OverviewMark::SearchMatch));
    assert_eq!(
        rows[6], None,
        "the ruler must agree with the yellow runs in the text, not guess"
    );
}

#[test]
fn an_empty_needle_ticks_nothing() {
    let mut e = ruler_editor();
    e.search_highlight = Some(String::new());
    assert!(e.overview_ruler_rows(10).iter().all(|r| r.is_none()));
}

#[test]
fn a_diagnostic_outranks_a_search_hit_on_the_same_row() {
    use crate::lsp::manager::DiagnosticSeverity;
    let mut e = ruler_editor();
    let p = e.path.clone().unwrap();
    e.lines[5] = String::from("needle");
    e.search_highlight = Some(String::from("needle"));
    e.apply_diagnostics(p, vec![diag(5, 0, 5, 1, DiagnosticSeverity::Warning)]);
    assert_eq!(e.overview_ruler_rows(10)[0], Some(OverviewMark::Warning));
}

#[test]
fn the_mark_priority_order_is_the_declared_one() {
    // The render relies on `Ord`, so pin it rather than the comparison
    // silently inverting when a variant is inserted in the middle.
    assert!(OverviewMark::Error > OverviewMark::Warning);
    assert!(OverviewMark::Warning > OverviewMark::SearchMatch);
    assert!(OverviewMark::SearchMatch > OverviewMark::GitDeleted);
    assert!(OverviewMark::GitDeleted > OverviewMark::GitModified);
    assert!(OverviewMark::GitModified > OverviewMark::GitAdded);
}

#[test]
fn git_marks_reach_the_ruler_in_their_own_three_colours() {
    let mut e = ruler_editor();
    // A HEAD baseline that differs from the buffer on known lines.
    let mut head: Vec<String> = (1..=100).map(|i| format!("line {i}")).collect();
    head[10] = String::from("line 11 as committed");
    e.git_head_lines = Some(std::sync::Arc::new(PackedLines::from(head)));
    e.git_baseline_for = e.path.clone();
    let rows = e.overview_ruler_rows(100);
    assert_eq!(
        rows[10],
        Some(OverviewMark::GitModified),
        "an edited line must show as modified on the ruler; rows were {:?}",
        rows.iter()
            .enumerate()
            .filter(|(_, r)| r.is_some())
            .collect::<Vec<_>>()
    );
}

/// Render `e` into a 40x12 buffer and return it with the track-relative
/// rows that carry a ruler tick.
fn rendered_ruler_ticks(e: &mut Editor) -> (ratatui::buffer::Buffer, Vec<u16>) {
    let area = Rect {
        x: 0,
        y: 0,
        width: 40,
        height: 12,
    };
    let mut buf = ratatui::buffer::Buffer::empty(area);
    ratatui::widgets::Widget::render(&mut *e, area, &mut buf);
    let bar = e.last_scrollbar;
    let ticks = (0..bar.height)
        .filter(|&r| buf[(bar.x, bar.y + r)].symbol() == "\u{2501}")
        .collect();
    (buf, ticks)
}

#[test]
fn the_ticks_paint_over_the_track_without_erasing_the_thumb() {
    use crate::lsp::manager::DiagnosticSeverity;
    let mut e = ruler_editor();
    let p = e.path.clone().unwrap();
    // Scrolled to the top, line 0's tick sits on the thumb and line 99's
    // on the bare track: each must keep the background it was painted on.
    e.apply_diagnostics(
        p,
        vec![
            diag(0, 0, 0, 1, DiagnosticSeverity::Error),
            diag(99, 0, 99, 1, DiagnosticSeverity::Error),
        ],
    );
    let (buf, ticks) = rendered_ruler_ticks(&mut e);
    let bar = e.last_scrollbar;
    assert_eq!(ticks, vec![0, bar.height - 1], "one tick per error");
    let thumb = if e.focused {
        e.theme.scrollbar_thumb_focused()
    } else {
        e.theme.scrollbar_thumb()
    };
    assert_eq!(
        buf[(bar.x, bar.y)].style().bg,
        Some(thumb),
        "a tick on the thumb must not erase it"
    );
    assert_eq!(
        buf[(bar.x, bar.y + bar.height - 1)].style().bg,
        Some(e.theme.scrollbar_track()),
        "a tick on the track keeps the track colour"
    );
}

#[test]
fn a_wrapped_file_places_ticks_where_the_thumb_would_reveal_them() {
    use crate::lsp::manager::DiagnosticSeverity;
    let mut e = ruler_editor();
    e.wrap_override = Some(true);
    // The first half wraps to many rows each, so line 50 starts near the
    // bottom of the content the thumb travels over — not at its middle.
    for l in 0..50 {
        e.lines[l] = "x".repeat(400);
    }
    let p = e.path.clone().unwrap();
    e.apply_diagnostics(p, vec![diag(50, 0, 50, 1, DiagnosticSeverity::Error)]);
    let (_, ticks) = rendered_ruler_ticks(&mut e);
    let bar = e.last_scrollbar;
    assert_eq!(
        ticks,
        vec![bar.height - 1],
        "line 50 starts past 90% of the visual rows, so on the last track row; \
             a line-count mapping puts it halfway, at {}",
        bar.height / 2
    );
}

#[test]
fn a_zero_width_regex_match_ticks_nothing() {
    let mut e = ruler_editor();
    e.search_highlight_opts.use_regex = true;
    // Each matches every line at zero width; the text highlighter paints
    // no cell for any of them, so the ruler must not either.
    for needle in ["^", "\\b", "q*", "needle|"] {
        e.search_highlight = Some(String::from(needle));
        assert!(
            e.overview_ruler_rows(10).iter().all(|r| r.is_none()),
            "{needle} highlights no text"
        );
    }
}

#[test]
fn an_edit_after_a_search_moves_the_search_ticks() {
    let mut e = ruler_editor();
    e.search_highlight = Some(String::from("needle"));
    assert!(e.overview_ruler_rows(10).iter().all(|r| r.is_none()));
    // Through the real insert path, so a result cached per frame must
    // notice the buffer changed under it.
    e.cursor_row = 30;
    e.cursor_col = 0;
    for c in "needle ".chars() {
        e.insert_char(c);
    }
    assert_eq!(
        e.overview_ruler_rows(10)[3],
        Some(OverviewMark::SearchMatch)
    );
}

/// The search ticks are cached per `(edit, needle, options)`, so a new
/// needle or a flipped option must be a miss, not a stale answer.
#[test]
fn a_new_needle_or_option_recomputes_the_cached_search_ticks() {
    let mut e = ruler_editor();
    e.lines[30] = String::from("Needle");
    e.search_highlight = Some(String::from("needle"));
    assert_eq!(
        e.overview_ruler_rows(10)[3],
        Some(OverviewMark::SearchMatch)
    );
    e.search_highlight_opts.case_sensitive = true;
    assert!(
        e.overview_ruler_rows(10).iter().all(|r| r.is_none()),
        "case-sensitive `needle` does not match `Needle`"
    );
    e.search_highlight = Some(String::from("Needle"));
    assert_eq!(
        e.overview_ruler_rows(10)[3],
        Some(OverviewMark::SearchMatch)
    );
}

#[test]
fn toggling_the_ruler_off_leaves_a_plain_scrollbar() {
    use crate::lsp::manager::DiagnosticSeverity;
    let mut e = ruler_editor();
    let p = e.path.clone().unwrap();
    e.apply_diagnostics(p, vec![diag(99, 0, 99, 1, DiagnosticSeverity::Error)]);
    e.overview_ruler = false;
    let area = Rect {
        x: 0,
        y: 0,
        width: 40,
        height: 12,
    };
    let mut buf = ratatui::buffer::Buffer::empty(area);
    ratatui::widgets::Widget::render(&mut e, area, &mut buf);
    let bar_x = e.last_scrollbar.x;
    assert!(
        (e.last_scrollbar.y..e.last_scrollbar.y + e.last_scrollbar.height)
            .all(|y| buf[(bar_x, y)].symbol() != "\u{2501}"),
        "the toggle must actually stop the paint, not just dim it"
    );
}

#[test]
fn apply_diagnostics_decodes_into_per_line_char_spans() {
    use crate::lsp::manager::DiagnosticSeverity;
    let mut e = editor_with("const x = 1;");
    let p = std::path::PathBuf::from("/tmp/diag.ts");
    e.path = Some(p.clone());
    // Underline the `x` (chars 6..7).
    e.apply_diagnostics(p, vec![diag(0, 6, 0, 7, DiagnosticSeverity::Error)]);
    let spans = e.diagnostic_spans_for_test();
    assert_eq!(
        spans[0],
        vec![(6, 7, DiagnosticSeverity::Error)],
        "the diagnostic must decode to a single-char run over `x`"
    );
}

#[test]
fn zero_width_diagnostic_is_widened_to_one_cell() {
    use crate::lsp::manager::DiagnosticSeverity;
    let mut e = editor_with("const x = 1;");
    let p = std::path::PathBuf::from("/tmp/diag.ts");
    e.path = Some(p.clone());
    // A point diagnostic (start == end) must still show one cell.
    e.apply_diagnostics(p, vec![diag(0, 6, 0, 6, DiagnosticSeverity::Warning)]);
    assert_eq!(
        e.diagnostic_spans_for_test()[0],
        vec![(6, 7, DiagnosticSeverity::Warning)],
        "a zero-width diagnostic must widen to one cell so it stays visible"
    );
}

#[test]
fn diagnostics_for_another_file_do_not_decode() {
    use crate::lsp::manager::DiagnosticSeverity;
    let mut e = editor_with("const x = 1;");
    e.path = Some(std::path::PathBuf::from("/tmp/open.ts"));
    // Batch is for a different file than the one loaded.
    e.apply_diagnostics(
        std::path::PathBuf::from("/tmp/other.ts"),
        vec![diag(0, 0, 0, 5, DiagnosticSeverity::Error)],
    );
    assert!(
        e.diagnostic_spans_for_test().iter().all(|l| l.is_empty()),
        "a batch for a different file must not underline the loaded one"
    );
}

#[test]
fn empty_diagnostics_batch_clears_the_underlines() {
    use crate::lsp::manager::DiagnosticSeverity;
    let mut e = editor_with("const x = 1;");
    let p = std::path::PathBuf::from("/tmp/diag.ts");
    e.path = Some(p.clone());
    e.apply_diagnostics(p.clone(), vec![diag(0, 6, 0, 7, DiagnosticSeverity::Error)]);
    assert!(!e.diagnostic_spans_for_test()[0].is_empty());
    // An "all clear" republish carries an empty list.
    e.apply_diagnostics(p, Vec::new());
    assert!(
        e.diagnostic_spans_for_test().iter().all(|l| l.is_empty()),
        "an empty batch must erase the squiggles"
    );
}

#[test]
fn diagnostics_at_returns_messages_covering_the_point() {
    use crate::lsp::manager::{Diagnostic, DiagnosticSeverity};
    let mut e = editor_with("const x = 1;");
    let p = std::path::PathBuf::from("/tmp/diag.ts");
    e.path = Some(p.clone());
    // Underline the `x` (chars 6..7) with a real message.
    e.apply_diagnostics(
        p,
        vec![Diagnostic {
            start_line: 0,
            start_char: 6,
            end_line: 0,
            end_char: 7,
            severity: DiagnosticSeverity::Error,
            message: String::from("Type 'number' is not assignable to type 'string'."),
            tags: Default::default(),
            code: None,
            origin: None,
        }],
    );
    assert_eq!(
        e.diagnostics_at(0, 6, Path::new("/tmp")),
        vec![(
            DiagnosticSeverity::Error,
            String::from("Type 'number' is not assignable to type 'string'.")
        )],
        "a point inside the diagnostic range must surface its message"
    );
    assert!(
        e.diagnostics_at(0, 0, Path::new("/tmp")).is_empty(),
        "a point outside every diagnostic range must surface nothing"
    );
}

/// #1540: the hover message carries the rule as `source(code)` and its
/// link on the next line; a diagnostic without a code reads as before.
#[test]
fn diagnostics_at_adds_the_rule_code_and_its_link() {
    let mut e = editor_with("import os, json");
    e.path = Some(PathBuf::from("/tmp/app.py"));
    let diag = |start: u32, end: u32, message: &str, code| crate::lsp::manager::Diagnostic {
        start_line: 0,
        start_char: start,
        end_line: 0,
        end_char: end,
        severity: crate::lsp::manager::DiagnosticSeverity::Warning,
        message: message.into(),
        tags: Default::default(),
        code,
        origin: None,
    };
    e.apply_diagnostics(
        PathBuf::from("/tmp/app.py"),
        vec![
            diag(
                7,
                9,
                "`os` imported but unused",
                Some(crate::lsp::manager::DiagnosticCode {
                    value: String::from("F401"),
                    source: Some(String::from("Ruff")),
                    href: Some(String::from(
                        "https://docs.astral.sh/ruff/rules/unused-import",
                    )),
                }),
            ),
            diag(11, 15, "`json` is unused", None),
        ],
    );
    assert_eq!(
        e.diagnostics_at(0, 8, Path::new("/tmp")),
        vec![(
            crate::lsp::manager::DiagnosticSeverity::Warning,
            String::from(
                "`os` imported but unused  Ruff(F401)\nhttps://docs.astral.sh/ruff/rules/unused-import"
            )
        )]
    );
    assert_eq!(
        e.diagnostics_at(0, 12, Path::new("/tmp")),
        vec![(
            crate::lsp::manager::DiagnosticSeverity::Warning,
            String::from("`json` is unused")
        )]
    );
}

/// #1523: the places the server points at to explain a diagnostic
/// follow it in the hover as `file(line, col): message`, one-based, the
/// file relative to the workspace.
#[test]
fn diagnostics_at_lists_the_related_locations_under_the_message() {
    let mut e = editor_with("let first = &v[0]; v.push(2);");
    e.path = Some(PathBuf::from("/w/src/main.rs"));
    let at = |line, character, message: &str| lsp_types::DiagnosticRelatedInformation {
        location: lsp_types::Location {
            uri: lsp_types::Url::parse("file:///w/src/main.rs").unwrap(),
            range: lsp_types::Range::new(
                lsp_types::Position::new(line, character),
                lsp_types::Position::new(line, character + 1),
            ),
        },
        message: message.into(),
    };
    let wire = lsp_types::Diagnostic {
        range: lsp_types::Range::new(
            lsp_types::Position::new(0, 19),
            lsp_types::Position::new(0, 28),
        ),
        message: "cannot borrow `v` as mutable".into(),
        related_information: Some(vec![
            at(0, 13, "immutable borrow occurs here"),
            at(4, 15, "immutable borrow later used here"),
        ]),
        ..Default::default()
    };
    let d = crate::lsp::client::convert_diagnostic("rust-analyzer", &wire);
    e.apply_diagnostics(PathBuf::from("/w/src/main.rs"), vec![d]);
    assert_eq!(
        e.diagnostics_at(0, 20, Path::new("/w"))[0].1,
        "cannot borrow `v` as mutable\n\
             src/main.rs(1, 14): immutable borrow occurs here\n\
             src/main.rs(5, 16): immutable borrow later used here"
    );
}

#[test]
fn diagnostics_at_widens_a_zero_width_diagnostic_to_one_cell() {
    use crate::lsp::manager::{Diagnostic, DiagnosticSeverity};
    let mut e = editor_with("const x = 1;");
    let p = std::path::PathBuf::from("/tmp/diag.ts");
    e.path = Some(p.clone());
    e.apply_diagnostics(
        p,
        vec![Diagnostic {
            start_line: 0,
            start_char: 6,
            end_line: 0,
            end_char: 6,
            severity: DiagnosticSeverity::Warning,
            message: String::from("missing semicolon"),
            tags: Default::default(),
            code: None,
            origin: None,
        }],
    );
    assert_eq!(
        e.diagnostics_at(0, 6, Path::new("/tmp")),
        vec![(
            DiagnosticSeverity::Warning,
            String::from("missing semicolon")
        )],
        "a zero-width diagnostic must still be hoverable over its one widened cell"
    );
}

#[test]
fn hover_region_at_prefers_the_word_then_falls_back_to_the_diagnostic_span() {
    use crate::lsp::manager::{Diagnostic, DiagnosticSeverity};
    // `a.b` — the `.` at char 1 is not a word char, but a diagnostic covers it.
    let mut e = editor_with("a.b");
    let p = std::path::PathBuf::from("/tmp/dot.ts");
    e.path = Some(p.clone());
    e.apply_diagnostics(
        p,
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
    assert_eq!(
        e.hover_region_at(0, 0),
        Some((0, 0, 1)),
        "over the `a` identifier the region is the word range"
    );
    assert_eq!(
        e.hover_region_at(0, 1),
        Some((0, 1, 2)),
        "over the punctuation `.` the region falls back to the covering diagnostic span"
    );
}

#[test]
fn render_paints_severity_coloured_underline_over_the_diagnostic_span() {
    use crate::lsp::manager::DiagnosticSeverity;
    let mut e = editor_with("const x = 1;");
    let p = std::path::PathBuf::from("/tmp/diag.ts");
    e.path = Some(p.clone());
    e.apply_diagnostics(p, vec![diag(0, 6, 0, 7, DiagnosticSeverity::Error)]);
    e.focused = true;
    let area = Rect {
        x: 0,
        y: 0,
        width: 40,
        height: 5,
    };
    let mut buf = ratatui::buffer::Buffer::empty(area);
    (&mut e as &mut Editor).render(area, &mut buf);
    let red = Color::Rgb(0xf1, 0x4c, 0x4c);
    let mut underlined: Vec<(u16, u16, String)> = Vec::new();
    for y in 0..area.height {
        for x in 0..area.width {
            let cell = &buf[(x, y)];
            if cell.modifier.contains(Modifier::UNDERLINED) && cell.underline_color == red {
                underlined.push((x, y, cell.symbol().to_string()));
            }
        }
    }
    assert_eq!(
        underlined.len(),
        1,
        "exactly one cell (the `x`) must carry a red error underline; got {underlined:?}"
    );
    assert_eq!(
        underlined[0].2, "x",
        "the underline must sit under the offending `x` glyph"
    );
}

/// Render `text` with `diags` applied and report, per cell of the first
/// text row, its glyph and the modifiers the diagnostics added (#1522).
fn diagnostic_looks(
    text: &str,
    diags: Vec<crate::lsp::manager::Diagnostic>,
) -> Vec<(String, Modifier, Color)> {
    let area = Rect {
        x: 0,
        y: 0,
        width: 40,
        height: 5,
    };
    let draw = |diags: Vec<crate::lsp::manager::Diagnostic>| {
        let mut e = editor_with(text);
        let p = std::path::PathBuf::from("/tmp/diag.ts");
        e.path = Some(p.clone());
        e.apply_diagnostics(p, diags);
        e.focused = true;
        let mut buf = ratatui::buffer::Buffer::empty(area);
        (&mut e as &mut Editor).render(area, &mut buf);
        buf
    };
    let plain = draw(Vec::new());
    let marked = draw(diags);
    let row = (0..area.height)
        .find(|&y| {
            let line: String = (0..area.width).map(|x| plain[(x, y)].symbol()).collect();
            line.contains(text)
        })
        .expect("the text row is drawn");
    (0..area.width)
        .map(|x| {
            let (was, now) = (&plain[(x, row)], &marked[(x, row)]);
            (
                now.symbol().to_string(),
                now.modifier - was.modifier,
                now.underline_color,
            )
        })
        .collect()
}

fn with_tags(
    d: crate::lsp::manager::Diagnostic,
    unnecessary: bool,
    deprecated: bool,
) -> crate::lsp::manager::Diagnostic {
    crate::lsp::manager::Diagnostic {
        tags: crate::lsp::manager::DiagnosticTags {
            unnecessary,
            deprecated,
        },
        ..d
    }
}

fn glyphs_with(looks: &[(String, Modifier, Color)], m: Modifier) -> String {
    looks
        .iter()
        .filter(|(_, added, _)| added.contains(m))
        .map(|(g, _, _)| g.as_str())
        .collect()
}

#[test]
fn an_unnecessary_hint_is_faded_and_not_underlined() {
    use crate::lsp::manager::DiagnosticSeverity;
    let looks = diagnostic_looks(
        "const tmp = 42;",
        vec![with_tags(
            diag(0, 6, 0, 9, DiagnosticSeverity::Hint),
            true,
            false,
        )],
    );
    assert_eq!(glyphs_with(&looks, Modifier::DIM), "tmp", "{looks:?}");
    assert_eq!(
        glyphs_with(&looks, Modifier::UNDERLINED),
        "",
        "unused code is faded, never underlined like a problem"
    );
}

#[test]
fn a_deprecated_warning_is_struck_through_and_keeps_its_underline() {
    use crate::lsp::manager::DiagnosticSeverity;
    let looks = diagnostic_looks(
        "old(); fresh();",
        vec![with_tags(
            diag(0, 0, 0, 3, DiagnosticSeverity::Warning),
            false,
            true,
        )],
    );
    assert_eq!(glyphs_with(&looks, Modifier::CROSSED_OUT), "old");
    assert_eq!(glyphs_with(&looks, Modifier::UNDERLINED), "old");
    assert_eq!(
        glyphs_with(&looks, Modifier::DIM),
        "",
        "deprecated is not faded"
    );
}

#[test]
fn a_plain_hint_is_marked_under_its_first_two_characters_in_grey() {
    use crate::lsp::manager::DiagnosticSeverity;
    let looks = diagnostic_looks(
        "let total = add(a, b);",
        vec![diag(0, 4, 0, 9, DiagnosticSeverity::Hint)],
    );
    assert_eq!(glyphs_with(&looks, Modifier::UNDERLINED), "to");
    assert!(
        looks
            .iter()
            .filter(|(_, added, _)| added.contains(Modifier::UNDERLINED))
            .all(|(_, _, colour)| *colour
                == crate::theme::Theme::default().ui(Color::Rgb(0x80, 0x80, 0x80))),
        "a hint's marker is grey, not the information blue: {looks:?}"
    );
    assert_eq!(
        glyphs_with(&looks, Modifier::DIM),
        "",
        "an untagged hint is not faded"
    );
}

#[test]
fn errors_warnings_and_information_keep_their_full_underline_and_no_fade() {
    use crate::lsp::manager::DiagnosticSeverity;
    let looks = diagnostic_looks(
        "bad; odd; note;",
        vec![
            diag(0, 0, 0, 3, DiagnosticSeverity::Error),
            diag(0, 5, 0, 8, DiagnosticSeverity::Warning),
            diag(0, 10, 0, 14, DiagnosticSeverity::Information),
        ],
    );
    assert_eq!(glyphs_with(&looks, Modifier::UNDERLINED), "badoddnote");
    assert_eq!(glyphs_with(&looks, Modifier::DIM), "");
    assert_eq!(glyphs_with(&looks, Modifier::CROSSED_OUT), "");
}

#[test]
fn a_tagged_error_is_both_underlined_and_faded() {
    use crate::lsp::manager::DiagnosticSeverity;
    let looks = diagnostic_looks(
        "import os",
        vec![with_tags(
            diag(0, 7, 0, 9, DiagnosticSeverity::Error),
            true,
            false,
        )],
    );
    assert_eq!(glyphs_with(&looks, Modifier::UNDERLINED), "os");
    assert_eq!(glyphs_with(&looks, Modifier::DIM), "os");
}

#[test]
fn a_zero_width_tagged_hint_is_still_marked() {
    use crate::lsp::manager::DiagnosticSeverity;
    let looks = diagnostic_looks(
        "let tmp = 1;",
        vec![with_tags(
            diag(0, 4, 0, 4, DiagnosticSeverity::Hint),
            true,
            false,
        )],
    );
    assert_eq!(glyphs_with(&looks, Modifier::DIM), "t", "{looks:?}");
    assert_eq!(glyphs_with(&looks, Modifier::UNDERLINED), "");
    // At the end of the line there is nothing to fade, so the hint keeps
    // its short underline rather than vanishing.
    let mut e = editor_with("let tmp = 1;");
    let p = std::path::PathBuf::from("/tmp/diag.ts");
    e.path = Some(p.clone());
    e.apply_diagnostics(
        p,
        vec![with_tags(
            diag(0, 12, 0, 12, DiagnosticSeverity::Hint),
            false,
            true,
        )],
    );
    assert!(e.diagnostic_tag_spans.get(&0).is_none_or(Vec::is_empty));
    assert_eq!(e.diagnostic_spans_for_test()[0].len(), 1);
}

#[test]
fn a_multi_line_unnecessary_hint_fades_every_line_it_covers() {
    use crate::lsp::manager::DiagnosticSeverity;
    let mut e = editor_with("return 1;\nlog(\"never\");\ndone();");
    let p = std::path::PathBuf::from("/tmp/diag.ts");
    e.path = Some(p.clone());
    e.apply_diagnostics(
        p,
        vec![with_tags(
            diag(1, 0, 2, 7, DiagnosticSeverity::Hint),
            true,
            false,
        )],
    );
    assert!(e.diagnostic_spans_for_test().iter().all(|l| l.is_empty()));
    let tagged: Vec<_> = (0..e.lines.len())
        .map(|row| {
            e.diagnostic_tag_spans
                .get(&row)
                .map(|l| l.iter().map(|&(s, e, _)| (s, e)).collect::<Vec<_>>())
                .unwrap_or_default()
        })
        .collect();
    assert_eq!(tagged, vec![vec![], vec![(0, 13)], vec![(0, 7)]]);
}

#[test]
fn focused_editor_gradient_border_is_gated_on_focus_gradient() {
    use crate::gradient::{GRAD_TL, rgb_color};
    let mut e = editor_with("hi");
    // A boxed theme: Croft Loch marks focus with a rule instead.
    e.theme = crate::theme::Theme::BLACK;
    e.focused = true;
    let area = Rect {
        x: 0,
        y: 0,
        width: 40,
        height: 5,
    };

    // Black theme: rounded gradient corner in the gradient's TL colour.
    e.focus_gradient = true;
    let mut buf = ratatui::buffer::Buffer::empty(area);
    (&mut e as &mut Editor).render(area, &mut buf);
    assert_eq!(buf[(0, 0)].symbol(), "\u{256d}");
    assert_eq!(buf[(0, 0)].fg, rgb_color(GRAD_TL));

    // Croft Dark: square corner, solid blue (the historical highlight).
    e.focus_gradient = false;
    let mut buf = ratatui::buffer::Buffer::empty(area);
    (&mut e as &mut Editor).render(area, &mut buf);
    assert_eq!(buf[(0, 0)].symbol(), "\u{250c}");
    assert_eq!(buf[(0, 0)].fg, Color::Rgb(0x4e, 0x9a, 0xff));
}

/// #248: the cursor line wears the theme's accent wash (VS Code
/// `editor.lineHighlightBackground`), gutter through code, in the
/// focused editor only, and it follows the cursor.
#[test]
fn current_line_wash_tracks_the_cursor_and_focus() {
    let mut e = editor_with("alpha\nbeta\ngamma");
    e.focused = true;
    let area = Rect {
        x: 0,
        y: 0,
        width: 40,
        height: 6,
    };
    let wash = e.theme.current_line_bg();
    let mut buf = ratatui::buffer::Buffer::empty(area);
    (&mut e as &mut Editor).render(area, &mut buf);
    // Line 0 (rendered at y=1 inside the border) holds the cursor: its
    // row wears the wash from the gutter through the code cells, and its
    // neighbour does not.
    assert_eq!(buf[(1, 1)].bg, wash, "gutter cell wears the wash");
    assert_eq!(buf[(8, 1)].bg, wash, "code cell wears the wash");
    assert_ne!(buf[(8, 2)].bg, wash, "the next row stays unwashed");
    // The wash follows the cursor.
    e.cursor_row = 2;
    let mut buf = ratatui::buffer::Buffer::empty(area);
    (&mut e as &mut Editor).render(area, &mut buf);
    assert_ne!(buf[(8, 1)].bg, wash, "the old row is released");
    assert_eq!(buf[(8, 3)].bg, wash, "the new cursor row is washed");
    // An unfocused editor paints no wash at all.
    e.focused = false;
    let mut buf = ratatui::buffer::Buffer::empty(area);
    (&mut e as &mut Editor).render(area, &mut buf);
    assert_ne!(buf[(8, 3)].bg, wash, "no wash without focus");
}

fn inlay(line: u32, character: u32, label: &str) -> crate::lsp::manager::InlayHintItem {
    crate::lsp::manager::InlayHintItem {
        line,
        character,
        label: label.to_string(),
    }
}

/// Render `e` into a fresh 60x5 buffer and return the full text of the
/// first content row (y = 1, inside the border).
fn first_row_text(e: &mut Editor) -> String {
    let area = Rect {
        x: 0,
        y: 0,
        width: 60,
        height: 5,
    };
    let mut buf = ratatui::buffer::Buffer::empty(area);
    (e as &mut Editor).render(area, &mut buf);
    (0..area.width)
        .map(|x| buf[(x, 1)].symbol().to_string())
        .collect()
}

#[test]
fn inlay_hint_splices_dim_italic_label_into_the_row() {
    let mut e = editor_with("let x = f(y);");
    let p = std::path::PathBuf::from("/tmp/hints.rs");
    e.path = Some(p.clone());
    e.apply_inlay_hints(p, vec![inlay(0, 5, ": i32"), inlay(0, 10, "n: ")]);
    let area = Rect {
        x: 0,
        y: 0,
        width: 60,
        height: 5,
    };
    let mut buf = ratatui::buffer::Buffer::empty(area);
    (&mut e as &mut Editor).render(area, &mut buf);
    let row: String = (0..area.width)
        .map(|x| buf[(x, 1)].symbol().to_string())
        .collect();
    assert!(
        row.contains("let x: i32 = f(n: y);"),
        "hints must splice into the rendered row; got {row:?}"
    );
    // The hint cells are dim italic; the real code cells are not.
    let hint_fg = e.theme.ignored_fg();
    let hint_x = (0..area.width)
        .find(|&x| {
            buf[(x, 1)].symbol() == "i"
                && buf[(x + 1, 1)].symbol() == "3"
                && buf[(x + 2, 1)].symbol() == "2"
        })
        .expect("the i32 hint must be on the row");
    for dx in 0..3 {
        let cell = &buf[(hint_x + dx, 1)];
        assert!(
            cell.modifier.contains(Modifier::ITALIC),
            "hint cells must be italic"
        );
        assert_eq!(cell.fg, hint_fg, "hint cells must use the muted grey");
    }
    let code_x = (0..area.width)
        .find(|&x| buf[(x, 1)].symbol() == "x")
        .expect("the x binding must be on the row");
    assert!(
        !buf[(code_x, 1)].modifier.contains(Modifier::ITALIC),
        "real code cells must stay non-italic"
    );
}

#[test]
fn gutter_play_glyph_marks_test_fns_and_maps_clicks_to_the_name() {
    let mut e = editor_with("#[test]\nfn my_case() {}\nfn helper() {}");
    // Beads need a saved .rs file: an unsaved buffer has nothing a
    // runner could target.
    e.path = Some(PathBuf::from("/x/a.rs"));
    let area = Rect {
        x: 0,
        y: 0,
        width: 60,
        height: 6,
    };
    let mut buf = ratatui::buffer::Buffer::empty(area);
    (&mut e as &mut Editor).render(area, &mut buf);
    let sign_x = e.last_inner.x;
    // Buffer line 1 (`fn my_case`) paints on content row y = 2.
    assert_eq!(
        buf[(sign_x, 2)].symbol(),
        "\u{eb2c}",
        "a test fn's first row must wear the play glyph in the sign margin"
    );
    assert_ne!(
        buf[(sign_x, 3)].symbol(),
        "\u{eb2c}",
        "a plain fn must not wear the glyph"
    );
    assert_eq!(
        e.test_glyph_at(sign_x, 2).as_deref(),
        Some("my_case"),
        "clicking the glyph must resolve the test's name"
    );
    assert_eq!(
        e.test_glyph_at(sign_x, 3),
        None,
        "clicking the sign margin of a non-test line resolves nothing"
    );
    assert_eq!(
        e.test_glyph_at(sign_x + 1, 2),
        None,
        "the fold-chevron column is not the play glyph"
    );
}

/// The AI-stream stop button: while `stream_stop_line` is set, that
/// line's sign cell wears the stop square (outranking the test play
/// glyph), and `stream_stop_at` maps clicks on exactly that cell.
#[test]
fn gutter_stream_stop_glyph_renders_maps_clicks_and_outranks_the_play_glyph() {
    let mut e = editor_with("#[test]\nfn my_case() {}\nfn helper() {}");
    e.path = Some(PathBuf::from("/x/a.rs")); // beads need a saved .rs file
    e.stream_stop_line = Some(1); // 0-based: the test fn's line
    let area = Rect {
        x: 0,
        y: 0,
        width: 60,
        height: 6,
    };
    let mut buf = ratatui::buffer::Buffer::empty(area);
    (&mut e as &mut Editor).render(area, &mut buf);
    let sign_x = e.last_inner.x;
    // Buffer line 1 paints on content row y = 2 (breadcrumb row above).
    assert_eq!(
        buf[(sign_x, 2)].symbol(),
        "■",
        "the streamed row's sign cell wears the stop square, not the play glyph"
    );
    assert!(e.stream_stop_at(sign_x, 2), "the stop cell is clickable");
    assert!(
        !e.stream_stop_at(sign_x + 1, 2),
        "the fold-chevron column is not the button"
    );
    assert!(
        !e.stream_stop_at(sign_x, 3),
        "other rows are not the button"
    );

    // Stream over: the glyph clears and the play glyph returns.
    e.stream_stop_line = None;
    let mut buf = ratatui::buffer::Buffer::empty(area);
    (&mut e as &mut Editor).render(area, &mut buf);
    assert_eq!(
        buf[(sign_x, 2)].symbol(),
        "\u{eb2c}",
        "without a stream the test play glyph owns the cell again"
    );
    assert!(!e.stream_stop_at(sign_x, 2));
}

/// The sign cell answers a click with the glyph it shows (#2694): on the line an
/// AI stream writes into, a breakpoint or the debugger's stop arrow
/// outranks the stop square, so a click on it is the breakpoint lane's,
/// never a cancel that reverts the stream.
#[test]
fn a_click_on_a_glyph_over_the_stream_line_does_not_stop_the_stream() {
    let mut e = editor_with("fn a() {}\nfn b() {}\nfn c() {}");
    let path = PathBuf::from("/x/a.rs");
    e.path = Some(path.clone());
    e.stream_stop_line = Some(1); // 0-based; the gutter's line 2
    let area = Rect {
        x: 0,
        y: 0,
        width: 60,
        height: 6,
    };
    let paint = |e: &mut Editor| {
        let mut buf = ratatui::buffer::Buffer::empty(area);
        (e as &mut Editor).render(area, &mut buf);
        buf
    };
    // Buffer line 1 paints on content row y = 2 (breadcrumb row above).
    let buf = paint(&mut e);
    let sign_x = e.last_inner.x;
    assert_eq!(buf[(sign_x, 2)].symbol(), "■", "fixture: the stop square");
    assert!(e.stream_stop_at(sign_x, 2), "the square is the button");

    e.breakpoints
        .insert(path.clone(), std::collections::BTreeSet::from([2]));
    let buf = paint(&mut e);
    assert_eq!(buf[(sign_x, 2)].symbol(), "●", "the breakpoint outranks it");
    assert!(
        !e.stream_stop_at(sign_x, 2),
        "a click on the breakpoint dot must not stop the stream"
    );
    assert_eq!(e.breakpoint_lane_line_at(sign_x, 2), Some(1));

    e.breakpoints.clear();
    e.stop_line = Some((path, 2));
    let buf = paint(&mut e);
    assert_eq!(buf[(sign_x, 2)].symbol(), "▶", "the stop arrow outranks it");
    assert!(
        !e.stream_stop_at(sign_x, 2),
        "a click on the stop arrow must not stop the stream"
    );
}

/// A comment box anchored to line 0 renders as an unnumbered block
/// between line 0 and line 1: title row naming the author, body, and a
/// footer with the reply field and Ignore button. The gutter's number
/// column stays blank on box rows, and every following line paints
/// (and reports its screen row) shifted down by the box height.
#[test]
fn comment_box_renders_unnumbered_rows_between_lines() {
    let mut e = editor_with("first\nsecond\nthird");
    e.comment_boxes = vec![CommentBox {
        id: 7,
        line: 0,
        author: "navigator".into(),
        body: "tighten this".into(),
    }];
    let area = Rect {
        x: 0,
        y: 0,
        width: 60,
        height: 10,
    };
    let mut buf = ratatui::buffer::Buffer::empty(area);
    (&mut e as &mut Editor).render(area, &mut buf);

    let row_text = |y: u16| -> String {
        (0..area.width)
            .map(|x| buf[(x, y)].symbol().to_string())
            .collect()
    };
    // Breadcrumb row at y=0; line 0 at y=1 with its number.
    assert!(row_text(1).contains("first"));
    assert!(row_text(1).contains('1'), "line 0 keeps its number");
    // Box: title (author), body, footer (reply + Ignore) at y=2..=4.
    assert!(row_text(2).contains("navigator"), "title names the author");
    assert!(row_text(3).contains("tighten this"), "body renders");
    assert!(row_text(4).contains("Ignore"), "footer has the button");
    let gutter = e.last_gutter_width;
    for y in 2..=4u16 {
        let g: String = (0..gutter)
            .map(|x| buf[(x, y)].symbol().to_string())
            .collect();
        assert!(
            g.chars().all(|c| !c.is_ascii_digit()),
            "box rows are unnumbered, got gutter {g:?} at y={y}"
        );
    }
    // Line 1 shifted below the box, with its own number.
    assert!(row_text(5).contains("second"));
    assert!(row_text(5).contains('2'));
    assert_eq!(
        e.screen_row_of_line(1),
        Some(5),
        "screen row mapping shifts by the box height"
    );
}

/// Box rows belong to no buffer line: a click inside the box maps to no
/// buffer position, and a click on the line below the box maps to that
/// line at its shifted screen row.
#[test]
fn clicks_map_through_comment_box_rows() {
    let mut e = editor_with("first\nsecond\nthird");
    e.comment_boxes = vec![CommentBox {
        id: 7,
        line: 0,
        author: "navigator".into(),
        body: "tighten this".into(),
    }];
    let area = Rect {
        x: 0,
        y: 0,
        width: 60,
        height: 10,
    };
    let mut buf = ratatui::buffer::Buffer::empty(area);
    (&mut e as &mut Editor).render(area, &mut buf);
    let text_x = e.last_inner.x + e.last_gutter_width + 1;
    assert_eq!(
        e.buffer_pos_at(text_x, 3),
        None,
        "a box row is not a buffer cell"
    );
    assert_eq!(
        e.buffer_pos_at(text_x, 5),
        Some((1, 0)),
        "the line below the box maps at its shifted row"
    );
}

/// The box's mouse surface: the footer's ✕ Ignore cells hit Ignore, the
/// rest of the footer hits Reply, body rows hit Body, and buffer-text
/// rows hit nothing.
#[test]
fn comment_box_hit_finds_reply_ignore_and_body() {
    let mut e = editor_with("first\nsecond\nthird");
    e.comment_boxes = vec![CommentBox {
        id: 7,
        line: 0,
        author: "navigator".into(),
        body: "tighten this".into(),
    }];
    let area = Rect {
        x: 0,
        y: 0,
        width: 60,
        height: 10,
    };
    let mut buf = ratatui::buffer::Buffer::empty(area);
    (&mut e as &mut Editor).render(area, &mut buf);
    // Find the ✕ on the footer row rather than hard-coding geometry.
    let ignore_x = (0..area.width)
        .find(|&x| buf[(x, 4)].symbol() == "\u{2715}")
        .expect("the footer renders the ✕ Ignore button");
    assert_eq!(
        e.comment_box_hit(ignore_x, 4),
        Some((7, CommentHit::Ignore))
    );
    let text_x = e.last_inner.x + e.last_gutter_width + 1;
    assert_eq!(
        e.comment_box_hit(text_x + 2, 4),
        Some((7, CommentHit::Reply)),
        "the rest of the footer is the reply field"
    );
    assert_eq!(
        e.comment_box_hit(text_x + 2, 3),
        Some((7, CommentHit::Body))
    );
    assert_eq!(e.comment_box_hit(text_x + 2, 1), None, "text rows miss");
    assert_eq!(e.comment_box_hit(text_x + 2, 5), None);
}

/// In wrap mode (visual-row cursor motion) the caret steps over a box:
/// down from line 0 lands on line 1, never inside the block.
#[test]
fn cursor_skips_comment_box_rows_in_wrap_mode() {
    let mut e = editor_with("first\nsecond\nthird");
    e.wrap_override = Some(true);
    e.comment_boxes = vec![CommentBox {
        id: 7,
        line: 0,
        author: "navigator".into(),
        body: "tighten this".into(),
    }];
    let area = Rect {
        x: 0,
        y: 0,
        width: 60,
        height: 10,
    };
    let mut buf = ratatui::buffer::Buffer::empty(area);
    (&mut e as &mut Editor).render(area, &mut buf);
    e.cursor_row = 0;
    e.cursor_col = 0;
    e.move_down();
    assert_eq!(e.cursor_row, 1, "the caret skips the box");
    e.move_up();
    assert_eq!(e.cursor_row, 0);
}

/// A comment box on a line hidden inside a collapsed fold is never
/// painted, so it must not count toward the scroll extent either: it
/// used to inflate the content length, keeping a scrollbar alive for
/// invisible content and letting the wheel scroll into blank space.
#[test]
fn a_box_hidden_by_a_fold_does_not_extend_the_scroll_geometry() {
    let mut e = editor_with("fn a() {\n    body();\n}\nlast");
    e.comment_boxes = vec![CommentBox {
        id: 1,
        line: 1,
        author: "navigator".into(),
        body: (0..20)
            .map(|i| format!("p{i}"))
            .collect::<Vec<_>>()
            .join("\n"),
    }];
    let area = Rect {
        x: 0,
        y: 0,
        width: 60,
        height: 10,
    };
    let mut buf = ratatui::buffer::Buffer::empty(area);
    (&mut e as &mut Editor).render(area, &mut buf);
    e.toggle_fold(0);
    assert!(e.is_line_hidden(1), "the box's line folds away");
    let mut buf = ratatui::buffer::Buffer::empty(area);
    (&mut e as &mut Editor).render(area, &mut buf);
    assert_eq!(
        e.last_scrollbar.width, 0,
        "4 lines minus a fold fit the viewport; nothing left to scroll"
    );
    e.scroll_down(3);
    assert_eq!(
        (e.scroll, e.scroll_sub),
        (0, 0),
        "scrolling must not walk into folded-away box rows"
    );
}

/// A comment box taller than the viewport must be reachable in non-wrap
/// mode: scrolling used to be line-granular (a 3-line file cannot
/// scroll at all), so a tall box was truncated at the viewport edge and
/// its footer - the Reply field and ✕ Ignore - could never be seen.
#[test]
fn nonwrap_scrolling_reaches_a_tall_comment_boxes_footer() {
    let mut e = editor_with("first\nsecond\nthird");
    e.comment_boxes = vec![CommentBox {
        id: 1,
        line: 0,
        author: "navigator".into(),
        body: (0..30)
            .map(|i| format!("point {i}"))
            .collect::<Vec<_>>()
            .join("\n"),
    }];
    let area = Rect {
        x: 0,
        y: 0,
        width: 60,
        height: 10,
    };
    let mut buf = ratatui::buffer::Buffer::empty(area);
    (&mut e as &mut Editor).render(area, &mut buf);
    let screen = |buf: &ratatui::buffer::Buffer| -> String {
        (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert!(
        !screen(&buf).contains("Ignore"),
        "the tall box overflows: its footer starts off-screen"
    );
    // Scroll far enough that the footer row must be inside the viewport.
    for _ in 0..12 {
        e.scroll_down(3);
    }
    let mut buf = ratatui::buffer::Buffer::empty(area);
    (&mut e as &mut Editor).render(area, &mut buf);
    assert!(
        screen(&buf).contains("Ignore"),
        "scrolling must reach the box footer; got:\n{}",
        screen(&buf)
    );
}

/// A reply longer than the footer field must window around the caret:
/// the frozen first-N-chars rendering meant typing past the field width
/// went blind - no caret anywhere and the new text never appearing.
#[test]
fn a_long_reply_windows_so_the_caret_and_tail_stay_visible() {
    let mut e = editor_with("first\nsecond\nthird");
    e.comment_boxes = vec![CommentBox {
        id: 7,
        line: 0,
        author: "navigator".into(),
        body: "tighten this".into(),
    }];
    let reply = "abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ_TAIL";
    e.comment_focus = Some(CommentFocus {
        id: 7,
        reply: reply.into(),
        cursor: reply.chars().count(),
    });
    let area = Rect {
        x: 0,
        y: 0,
        width: 60,
        height: 10,
    };
    let mut buf = ratatui::buffer::Buffer::empty(area);
    (&mut e as &mut Editor).render(area, &mut buf);
    let footer: String = (0..area.width)
        .map(|x| buf[(x, 4)].symbol().to_string())
        .collect();
    assert!(
        footer.contains("_TAIL"),
        "the field must window to keep the tail under the caret visible: {footer:?}"
    );
    // No painted caret block: the terminal's own caret marks the position,
    // inside the field, and a second painted one would double it.
    let caret_cells = (0..area.width)
        .filter(|&x| {
            buf[(x, 4)]
                .style()
                .add_modifier
                .contains(ratatui::style::Modifier::REVERSED)
        })
        .count();
    assert_eq!(caret_cells, 0, "no painted caret cell: {footer:?}");
    let (cx, cy) = e.cursor_screen_pos().expect("terminal caret in the field");
    assert_eq!(cy, 4);
    assert!(cx < area.width, "caret stays inside the box");
}

/// The focused box renders the typed reply in its footer field.
#[test]
fn focused_comment_box_renders_the_reply_draft() {
    let mut e = editor_with("first\nsecond\nthird");
    e.comment_boxes = vec![CommentBox {
        id: 7,
        line: 0,
        author: "navigator".into(),
        body: "tighten this".into(),
    }];
    e.comment_focus = Some(CommentFocus {
        id: 7,
        reply: String::from("why here?"),
        cursor: 9,
    });
    let area = Rect {
        x: 0,
        y: 0,
        width: 60,
        height: 10,
    };
    let mut buf = ratatui::buffer::Buffer::empty(area);
    (&mut e as &mut Editor).render(area, &mut buf);
    let footer: String = (0..area.width)
        .map(|x| buf[(x, 4)].symbol().to_string())
        .collect();
    assert!(
        footer.contains("why here?"),
        "the reply draft renders in the footer: {footer:?}"
    );
}

#[test]
fn find_highlights_stay_readable_over_occurrence_tints() {
    // Cmd+F then Enter parks the caret ON a match; the idle-caret
    // documentHighlight then returns every occurrence of that word —
    // exactly the cells the find layer just painted black-on-gold. The
    // find layer must stay on top: an occurrence bg painted over it
    // keeps the BLACK foreground on a dark grey, which is unreadable,
    // and kills the orange active-match cue.
    let mut e = editor_with("config here");
    // The boxed themes' black-on-gold block; Croft Loch's twin is
    // `croft_loch_find_tints_stay_on_top_of_occurrence_tints`.
    e.theme = crate::theme::Theme::BLACK;
    e.path = Some(PathBuf::from("/x/a.rs"));
    e.set_search_highlight(Some(String::from("config")));
    e.occurrences = vec![(0, 0, 6, false)];
    let area = Rect {
        x: 0,
        y: 0,
        width: 40,
        height: 5,
    };
    let mut buf = ratatui::buffer::Buffer::empty(area);
    (&mut e as &mut Editor).render(area, &mut buf);
    let gold = Color::Rgb(0xff, 0xd7, 0x4a);
    let occ = crate::theme::Theme::BLACK.occurrence_bg();
    let mut gold_cells = 0;
    for y in 0..area.height {
        for x in 0..area.width {
            let cell = &buf[(x, y)];
            if cell.bg == gold {
                gold_cells += 1;
            }
            assert!(
                !(cell.fg == Color::Black && cell.bg == occ),
                "cell ({x},{y}) '{}' wears the find layer's black fg on the occurrence bg — unreadable",
                cell.symbol()
            );
        }
    }
    assert!(
        gold_cells >= 6,
        "the find highlight must survive the occurrence pass (got {gold_cells} gold cells)"
    );
}

#[test]
fn a_claimed_sign_cell_does_not_hit_test_as_the_play_bead() {
    // Render gives the sign cell to the stop arrow / breakpoint glyph /
    // AI-stream square before the play bead; the CLICK hit-test must
    // agree, or the natural gesture of clicking a red ● (VS Code toggles
    // a breakpoint there) silently starts a test run instead.
    let mut e = editor_with("#[test]\nfn my_case() {}");
    e.path = Some(PathBuf::from("/x/a.rs"));
    let area = Rect {
        x: 0,
        y: 0,
        width: 60,
        height: 6,
    };
    let mut buf = ratatui::buffer::Buffer::empty(area);
    (&mut e as &mut Editor).render(area, &mut buf);
    let sign_x = e.last_inner.x;
    assert_eq!(e.test_glyph_at(sign_x, 2).as_deref(), Some("my_case"));
    e.toggle_breakpoint_line(2);
    assert_eq!(
        e.test_glyph_at(sign_x, 2),
        None,
        "the breakpoint dot's cell must not run tests on click"
    );
    e.toggle_breakpoint_line(2);
    assert_eq!(
        e.test_glyph_at(sign_x, 2).as_deref(),
        Some("my_case"),
        "removing the dot hands the cell back to the bead"
    );
    e.stop_line = Some((e.path.clone().unwrap(), 2));
    assert_eq!(
        e.test_glyph_at(sign_x, 2),
        None,
        "the paused stop arrow owns its cell"
    );
    e.stop_line = None;
    e.stream_stop_line = Some(1);
    assert_eq!(
        e.test_glyph_at(sign_x, 2),
        None,
        "the AI-stream stop square owns its cell"
    );
}

#[test]
fn gutter_play_glyph_yields_to_a_breakpoint_dot() {
    let mut e = editor_with("#[test]\nfn my_case() {}");
    let p = std::path::PathBuf::from("/tmp/bp.rs");
    e.path = Some(p.clone());
    e.breakpoints.entry(p).or_default().insert(2); // 1-based: the fn line
    let area = Rect {
        x: 0,
        y: 0,
        width: 60,
        height: 5,
    };
    let mut buf = ratatui::buffer::Buffer::empty(area);
    (&mut e as &mut Editor).render(area, &mut buf);
    assert_eq!(
        buf[(e.last_inner.x, 2)].symbol(),
        "●",
        "a breakpoint on the fn line owns the shared sign cell"
    );
}

fn occ(
    start_line: u32,
    start_char: u32,
    end_line: u32,
    end_char: u32,
    write: bool,
) -> crate::lsp::manager::OccurrenceItem {
    crate::lsp::manager::OccurrenceItem {
        start_line,
        start_char,
        end_line,
        end_char,
        write,
    }
}

#[test]
fn lsp_occurrences_paint_theme_tints_with_utf16_columns_and_clear_on_edit() {
    // "a𐐀x = x;" — 𐐀 is one char but two UTF-16 code units, so the
    // server's UTF-16 columns for the second `x` (units 7..8) land on
    // char column 6, one LESS than a naive unit-as-char mapping.
    let mut e = editor_with("a𐐀x = x;");
    let p = std::path::PathBuf::from("/tmp/occ.rs");
    e.path = Some(p.clone());
    e.apply_occurrences(vec![occ(0, 0, 0, 4, true), occ(0, 7, 0, 8, false)]);
    let area = Rect {
        x: 0,
        y: 0,
        width: 60,
        height: 5,
    };
    let mut buf = ratatui::buffer::Buffer::empty(area);
    (&mut e as &mut Editor).render(area, &mut buf);
    let write_bg = e.theme.occurrence_write_bg();
    let read_bg = e.theme.occurrence_bg();
    let a_x = (0..area.width)
        .find(|&x| buf[(x, 1)].symbol() == "a")
        .expect("the identifier must be on the row");
    for dx in 0..3 {
        assert_eq!(
            buf[(a_x + dx, 1)].bg,
            write_bg,
            "the write occurrence must tint all three identifier chars (dx={dx})"
        );
    }
    let second_x = (a_x + 3..area.width)
        .find(|&x| buf[(x, 1)].symbol() == "x")
        .expect("the second x must be on the row");
    assert_eq!(
        buf[(second_x, 1)].bg,
        read_bg,
        "the read occurrence must tint exactly the second x"
    );
    assert_ne!(
        buf[(second_x - 1, 1)].bg,
        read_bg,
        "the cell before the second x must stay untinted"
    );
    // Any edit invalidates the server's columns: the tints must vanish
    // until the app's next idle-cursor request answers.
    e.mark_buffer_changed();
    let mut buf2 = ratatui::buffer::Buffer::empty(area);
    (&mut e as &mut Editor).render(area, &mut buf2);
    assert_ne!(
        buf2[(second_x, 1)].bg,
        read_bg,
        "an edit must clear the occurrence tints"
    );
}

#[test]
fn inlay_hints_for_another_file_do_not_paint() {
    let mut e = editor_with("let x = f(y);");
    e.path = Some(std::path::PathBuf::from("/tmp/current.rs"));
    e.apply_inlay_hints(
        std::path::PathBuf::from("/tmp/other.rs"),
        vec![inlay(0, 5, ": i32")],
    );
    let row = first_row_text(&mut e);
    assert!(
        row.contains("let x = f(y);") && !row.contains("i32"),
        "hints for a different file must not paint; got {row:?}"
    );
}

#[test]
fn wrap_mode_suppresses_inlay_hints() {
    let mut e = editor_with("let x = f(y);");
    let p = std::path::PathBuf::from("/tmp/hints.rs");
    e.path = Some(p.clone());
    e.apply_inlay_hints(p, vec![inlay(0, 5, ": i32")]);
    e.wrap_override = Some(true);
    let row = first_row_text(&mut e);
    assert!(
        row.contains("let x = f(y);") && !row.contains("i32"),
        "wrap mode must render the raw text unshifted; got {row:?}"
    );
}

#[test]
fn cursor_screen_pos_shifts_past_inlay_hints() {
    let mut e = editor_with("let x = f(y);");
    let p = std::path::PathBuf::from("/tmp/hints.rs");
    e.path = Some(p.clone());
    e.apply_inlay_hints(p, vec![inlay(0, 5, ": i32")]);
    e.focused = true;
    let _ = first_row_text(&mut e);
    let text_x = e.last_inner.x + e.last_gutter_width + 1;
    // Caret on the `=` (buffer col 6): five hint cells sit before it.
    e.cursor_row = 0;
    e.cursor_col = 6;
    assert_eq!(
        e.cursor_screen_pos(),
        Some((text_x + 11, e.last_inner.y)),
        "the caret must account for hint cells before it"
    );
    // Caret exactly at the hint's anchor (buffer col 5) stays LEFT of the
    // hint, like VS Code: typing there pushes the hint right.
    e.cursor_col = 5;
    assert_eq!(
        e.cursor_screen_pos(),
        Some((text_x + 5, e.last_inner.y)),
        "the caret at the anchor must sit before the hint"
    );
}

#[test]
fn secondary_and_ghost_carets_sit_left_of_an_inlay_hint_like_the_primary() {
    // Change All Occurrences puts every extra caret at a word end —
    // exactly where rust-analyzer anchors a binding's type hint. The
    // primary caret deliberately sits LEFT of such a hint (see
    // cursor_screen_pos_shifts_past_inlay_hints); the block painted for
    // a secondary caret, and a collaborator's ghost caret, must agree
    // instead of landing a hint-width to the right, outside their own
    // selection band.
    let mut e = editor_with("let x = f(y);");
    let p = std::path::PathBuf::from("/tmp/hints.rs");
    e.path = Some(p.clone());
    e.apply_inlay_hints(p, vec![inlay(0, 5, ": i32")]);
    e.focused = true;
    let area = Rect {
        x: 0,
        y: 0,
        width: 60,
        height: 5,
    };

    // Secondary caret at the hint's anchor (buffer col 5).
    e.carets = vec![EditorSelection::new(0, 5)];
    let mut buf = ratatui::buffer::Buffer::empty(area);
    (&mut e as &mut Editor).render(area, &mut buf);
    let text_x = e.last_inner.x + e.last_gutter_width + 1;
    let caret_bg = e.theme.secondary_caret_bg();
    let block_x = (0..area.width).find(|&x| buf[(x, 1)].bg == caret_bg);
    assert_eq!(
        block_x,
        Some(text_x + 5),
        "the secondary caret's block must sit where the primary would"
    );

    // Ghost caret at the same anchor, painted in the participant color.
    e.carets.clear();
    e.ghost_carets = vec![(0, 5, Color::Red)];
    let mut buf = ratatui::buffer::Buffer::empty(area);
    (&mut e as &mut Editor).render(area, &mut buf);
    let ghost_x = (0..area.width).find(|&x| buf[(x, 1)].bg == Color::Red);
    assert_eq!(
        ghost_x,
        Some(text_x + 5),
        "a collaborator's ghost caret must sit where the primary would"
    );
}

#[test]
fn click_and_word_select_map_through_inlay_hints() {
    // Repro: with a type hint spliced into the row, the caret / selection
    // landed `hint` cells right of the pointer while hover (which goes
    // through `buffer_pos_at`) resolved the symbol under it correctly.
    let mut e = editor_with("let x = f(y);");
    let p = std::path::PathBuf::from("/tmp/hints.rs");
    e.path = Some(p.clone());
    e.apply_inlay_hints(p, vec![inlay(0, 5, ": i32")]);
    let _ = first_row_text(&mut e);
    let text_x = e.last_inner.x + e.last_gutter_width + 1;
    let y = e.last_inner.y;

    // `f` displays at col 13 (buffer col 8 plus the five hint cells).
    e.click(text_x + 13, y);
    assert_eq!(
        (e.cursor_row, e.cursor_col),
        (0, 8),
        "the caret must land where the pointer is, not past the hint"
    );

    // Double-click on the shifted `y` selects `y`, not a neighbour.
    e.select_word_at(text_x + 15, y);
    assert_eq!(
        e.selection.map(|s| (s.anchor, s.head)),
        Some(((0, 10), (0, 11))),
        "word select must resolve the word under the pointer"
    );
}

#[test]
fn buffer_pos_at_maps_clicks_through_inlay_hints() {
    let mut e = editor_with("let x = f(y);");
    let p = std::path::PathBuf::from("/tmp/hints.rs");
    e.path = Some(p.clone());
    e.apply_inlay_hints(p, vec![inlay(0, 5, ": i32")]);
    let _ = first_row_text(&mut e);
    let text_x = e.last_inner.x + e.last_gutter_width + 1;
    let y = e.last_inner.y;
    // A click on the shifted `=` (display col 11) lands on buffer col 6.
    assert_eq!(e.buffer_pos_at(text_x + 11, y), Some((0, 6)));
    // A click inside the hint's cells snaps to its anchor column.
    assert_eq!(e.buffer_pos_at(text_x + 7, y), Some((0, 5)));
    // Cells before the hint are unaffected.
    assert_eq!(e.buffer_pos_at(text_x + 2, y), Some((0, 2)));
}

#[test]
fn opening_a_file_drops_the_previous_files_inlay_hints() {
    let mut e = editor_with("let x = f(y);");
    let p = std::path::PathBuf::from("/tmp/hints.rs");
    e.path = Some(p.clone());
    e.apply_inlay_hints(p, vec![inlay(0, 5, ": i32")]);
    let dir = std::env::temp_dir().join("croft_inlay_open_test");
    std::fs::create_dir_all(&dir).unwrap();
    let other = dir.join("other.rs");
    std::fs::write(&other, "fn g() {}\n").unwrap();
    e.open(&other).unwrap();
    let row = first_row_text(&mut e);
    assert!(
        !row.contains("i32"),
        "a newly opened file must not inherit stale hints; got {row:?}"
    );
}

#[test]
fn markdown_preview_toggles_renders_and_returns_to_source() {
    let mut e = editor_with("# Title\n\nSome body text.");
    e.lang = Some(LangKind::Markdown);
    assert!(e.toggle_markdown_preview(), "a Markdown tab must toggle");
    let text = first_row_screen(&mut e, 60, 8);
    assert!(
        text.contains("Title") && !text.contains("# Title"),
        "the preview must render the heading without its # marker; got:\n{text}"
    );
    assert!(text.contains("Some body text."), "got:\n{text}");
    assert!(e.toggle_markdown_preview(), "toggling again returns");
    assert!(e.markdown_preview.is_none());
    let text = first_row_screen(&mut e, 60, 8);
    assert!(
        text.contains("# Title"),
        "the source view must show the raw markdown again; got:\n{text}"
    );
}

#[test]
fn markdown_preview_opens_where_the_source_was_and_returns_there() {
    // #619: the preview scrolls to the source's top line, and toggling
    // back puts the source at the preview's top line.
    let mut body = String::from("# Top\n\n");
    for i in 0..40 {
        body.push_str(&format!("para {i}\n\n"));
    }
    body.push_str("## Deep heading\n\n");
    for i in 0..20 {
        body.push_str(&format!("after {i}\n\n"));
    }
    let mut e = editor_with(&body);
    e.lang = Some(LangKind::Markdown);
    let deep = e.lines.iter().position(|l| l == "## Deep heading").unwrap();
    e.scroll = deep;
    assert!(e.toggle_markdown_preview());
    let text = first_row_screen(&mut e, 60, 8);
    // The first painted content row, inside the pane border.
    let top = text
        .lines()
        .skip(1)
        .find(|l| {
            !l.trim_matches(|c: char| c == '\u{2502}' || c.is_whitespace())
                .is_empty()
        })
        .unwrap_or("");
    assert!(top.contains("Deep heading"), "preview top: {top:?}\n{text}");
    e.scroll = 0;
    assert!(e.toggle_markdown_preview(), "back to source");
    assert_eq!(e.scroll, deep, "the source comes back to the same place");
}

#[test]
fn markdown_preview_refuses_non_markdown_tabs() {
    let mut e = editor_with("fn main() {}");
    e.lang = Some(LangKind::Rust);
    assert!(!e.toggle_markdown_preview());
    assert!(e.markdown_preview.is_none());
}

#[test]
fn markdown_preview_rebuilds_when_the_buffer_moves() {
    let mut e = editor_with("# Old heading");
    e.lang = Some(LangKind::Markdown);
    assert!(e.toggle_markdown_preview());
    e.lines[0] = String::from("# New heading");
    e.edit_seq = e.edit_seq.wrapping_add(1);
    let text = first_row_screen(&mut e, 60, 8);
    assert!(
        text.contains("New heading") && !text.contains("Old heading"),
        "a stale preview must rebuild against the edited buffer; got:\n{text}"
    );
}

/// #1605: the same-path `open` behind every FS-sync reload (a save in
/// another pane, an agent rewriting the file) keeps the tab rendered,
/// showing the new text; another file still opens as source.
#[test]
fn markdown_preview_survives_a_same_path_reload() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("doc.md");
    std::fs::write(&path, "# Old heading\n").unwrap();
    let mut e = Editor::new();
    e.open(&path).unwrap();
    assert!(e.toggle_markdown_preview());
    std::fs::write(&path, "# Rewritten heading\n\nAnd a paragraph.\n").unwrap();
    e.open(&path).unwrap();
    assert!(
        e.markdown_preview.is_some(),
        "a reload of the same file must stay a preview"
    );
    let text = first_row_screen(&mut e, 60, 8);
    assert!(
        text.contains("Rewritten heading") && !text.contains("# Rewritten"),
        "the preview must render the reloaded text; got:\n{text}"
    );
    let other = tmp.path().join("other.md");
    std::fs::write(&other, "# Other\n").unwrap();
    e.open(&other).unwrap();
    assert!(e.markdown_preview.is_none(), "another file opens as source");
}

/// #1605 review: a preview rebuilt from another pane's text keeps its own
/// `built_seq`, so its row caches must still be rebuilt, or scroll sync,
/// link and play-glyph clicks use the first build's rows.
#[test]
fn a_preview_rebuilt_from_another_pane_refreshes_its_row_caches() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("doc.md");
    std::fs::write(&path, "# Title\n").unwrap();
    let mut e = Editor::new();
    e.open(&path).unwrap();
    assert!(e.toggle_markdown_preview());
    first_row_screen(&mut e, 60, 20);
    let typed = "# Title\n\nA new paragraph.\n\n```sh\necho hi\n```\n";
    e.rebuild_markdown_preview_from(typed, Some((7, 7)));
    first_row_screen(&mut e, 60, 20);
    let md = e.markdown_preview.as_ref().unwrap();
    assert_eq!(md.row_of_line.len(), md.lines.len(), "scroll-sync rows");
    assert_eq!(md.runnables.len(), 1);
    assert_eq!(md.run_rows.len(), 1, "the new block's play glyph has a row");
}

/// #1056: resizing a Markdown preview with a wide table refits the table to
/// the new pane width so rows stay aligned inside their columns instead of
/// soft-wrapping under column 0.
#[test]
fn markdown_preview_refits_wide_tables_on_resize() {
    let md = "\
| Requirement | Why |
| --- | --- |
| A fairly long first column cell that sets the column width | A second column with enough words to run past the right edge of the preview pane |
";
    let mut e = editor_with(md);
    e.lang = Some(LangKind::Markdown);
    assert!(e.toggle_markdown_preview());

    // Render at width 85 (inner ~83, text_area ~80) then resize narrower to 60.
    for pane_w in [85u16, 60u16] {
        let _ = first_row_screen(&mut e, pane_w, 20);
        let preview = e.markdown_preview.as_ref().unwrap();
        let text_w = preview.last_area.width as usize;
        assert_eq!(preview.built_width, Some(preview.last_area.width));
        let table_rows: Vec<String> = preview
            .rows
            .iter()
            .map(|r| r.concat())
            .filter(|r| r.contains('\u{2502}') || r.contains('\u{253c}'))
            .collect();
        assert!(
            table_rows.len() > 3,
            "table wrapped at width {text_w}: {table_rows:#?}"
        );
        let seams: Vec<usize> = table_rows
            .iter()
            .map(|r| {
                let at = r.find(['\u{2502}', '\u{253c}']).unwrap();
                r[..at].chars().count()
            })
            .collect();
        assert!(
            seams.iter().all(|&c| c == seams[0]),
            "every table seam must align at pane width {pane_w}: {table_rows:#?}"
        );
        let rule_count = table_rows.iter().filter(|r| r.contains('\u{253c}')).count();
        assert_eq!(
            rule_count, 1,
            "header rule must not wrap into two: {table_rows:#?}"
        );
    }
}

/// Render into a fresh buffer and return the whole screen as one string.
fn first_row_screen(e: &mut Editor, width: u16, height: u16) -> String {
    let area = Rect {
        x: 0,
        y: 0,
        width,
        height,
    };
    let mut buf = ratatui::buffer::Buffer::empty(area);
    (e as &mut Editor).render(area, &mut buf);
    let mut out = String::new();
    for y in 0..height {
        for x in 0..width {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

#[test]
fn semantic_tokens_move_with_an_edit_instead_of_being_decoded_against_the_new_text() {
    let mut e = editor_with("fn f() {\n    return 1;\n}\n");
    let p = std::path::PathBuf::from("/tmp/sem_edit.rs");
    e.path = Some(p.clone());
    let legend = std::sync::Arc::new(vec!["keyword".to_string()]);
    // `return` on line 1, columns 4..10.
    e.apply_semantic_tokens(p, vec![1, 4, 6, 0, 0], legend, true);
    assert_eq!(e.semantic_overlay_for_test()[1].len(), 1);
    // Comment the line out: "    // return 1;". The old batch, decoded
    // over the new text, would tint "// ret" at 4..10.
    e.lines[1] = String::from("    // return 1;");
    e.recompute_highlights();
    for span in &e.semantic_overlay_for_test()[1] {
        let text = &e.lines[1][span.start as usize..span.end as usize];
        assert_eq!(text, "return", "the token follows its word, got {text:?}");
    }
    // Any edit leaves the other lines' tokens alone.
    e.lines[0] = String::from("fn  f() {");
    e.recompute_highlights();
    assert_eq!(e.semantic_overlay_for_test().len(), e.lines.len());
}

fn editor_with_a_batch(defer_carry: bool) -> Editor {
    let mut e = editor_with("fn f() {\n    return 1;\n}\n");
    let p = std::path::PathBuf::from("/tmp/sem_defer.rs");
    e.path = Some(p.clone());
    e.semantic_path = Some(p);
    e.semantic_legend = Some(std::sync::Arc::new(vec!["keyword".to_string()]));
    e.semantic_data = vec![1, 4, 6, 0, 0];
    e.decode_semantic_overlay_deferring(defer_carry);
    e
}

#[test]
fn a_batch_decoded_in_the_first_frame_copies_the_text_only_after_it() {
    let mut e = editor_with_a_batch(true);
    assert_eq!(e.semantic_overlay_for_test()[1].len(), 1, "painted at once");
    assert_eq!(e.semantic_base.len(), 0, "no copy of the text yet");
    // The first frame is up: the copy is built, and carrying works.
    e.settle_semantic_carry();
    assert_eq!(e.semantic_base.len(), e.lines.len());
    e.lines[1] = String::from("    // return 1;");
    e.edit_seq += 1;
    e.recompute_highlights();
    for span in &e.semantic_overlay_for_test()[1] {
        assert_eq!(
            &e.lines[1][span.start as usize..span.end as usize],
            "return"
        );
    }
}

#[test]
fn an_edit_before_the_deferred_copy_drops_the_batch_instead_of_misplacing_it() {
    let mut e = editor_with_a_batch(true);
    e.lines[1] = String::from("    // return 1;");
    e.edit_seq += 1;
    e.recompute_highlights();
    assert!(e.semantic_overlay_for_test().iter().all(Vec::is_empty));
    e.settle_semantic_carry();
    assert!(e.semantic_overlay_for_test().iter().all(Vec::is_empty));
}

#[test]
fn a_theme_switch_decodes_an_untouched_batch_again_and_drops_a_moved_one() {
    // Untouched: the overlay is rebuilt from the batch (the spans a stale
    // palette baked are gone and the new ones are in).
    let mut e = editor_with_a_batch(false);
    for line in e.semantic_overlay.iter_mut() {
        line.clear();
    }
    e.rehighlight_for_theme();
    assert_eq!(e.semantic_overlay_for_test()[1].len(), 1);
    // Moved by an edit: it cannot be decoded against the new text, so it
    // goes until the server's reply to that edit.
    e.lines[1] = String::from("    // return 1;");
    e.edit_seq += 1;
    e.recompute_highlights();
    e.rehighlight_for_theme();
    assert!(e.semantic_overlay_for_test().iter().all(Vec::is_empty));
}

#[test]
fn range_batch_does_not_overwrite_a_full_batch_for_the_same_file() {
    // The viewport range request races the whole-document request on open.
    // If a range reply lands AFTER the full reply, it must be dropped so it
    // cannot blank the off-screen colour the full reply painted.
    let mut e = editor_with("def f(x):\n    return x\n");
    let p = std::path::PathBuf::from("/tmp/sem_guard.py");
    e.path = Some(p.clone());
    let legend = std::sync::Arc::new(vec!["parameter".to_string()]);
    // Full batch: signature param (line 0) AND body reference (line 1).
    let full = vec![0, 6, 1, 0, 0, 1, 11, 1, 0, 0];
    e.apply_semantic_tokens(p.clone(), full, legend.clone(), true);
    let body_spans = e.semantic_overlay_for_test()[1].len();
    assert!(body_spans > 0, "full batch must colour the body reference");

    // A late range batch covering only line 0 must be rejected.
    let range_only_line0 = vec![0, 6, 1, 0, 0];
    e.apply_semantic_tokens(p.clone(), range_only_line0, legend, false);
    assert_eq!(
        e.semantic_overlay_for_test()[1].len(),
        body_spans,
        "a range batch must not erase off-screen colour from the full batch"
    );
}

#[test]
fn range_batch_paints_first_then_full_replaces() {
    // The intended first-paint order: range colours the viewport, then the
    // full reply arrives and extends colour to off-screen lines.
    let mut e = editor_with("def f(x):\n    return x\n");
    let p = std::path::PathBuf::from("/tmp/sem_first.py");
    e.path = Some(p.clone());
    let legend = std::sync::Arc::new(vec!["parameter".to_string()]);
    // Range first: only line 0 (the viewport) is coloured.
    e.apply_semantic_tokens(p.clone(), vec![0, 6, 1, 0, 0], legend.clone(), false);
    let line1_before = e
        .semantic_overlay_for_test()
        .get(1)
        .map(|s| s.len())
        .unwrap_or(0);
    assert_eq!(
        line1_before, 0,
        "range batch leaves the off-screen line bare"
    );
    // Full reply lands and colours the body reference on line 1.
    e.apply_semantic_tokens(p.clone(), vec![0, 6, 1, 0, 0, 1, 11, 1, 0, 0], legend, true);
    assert!(
        !e.semantic_overlay_for_test()[1].is_empty(),
        "full reply must colour the previously-bare off-screen line"
    );
}

/// #1558: plain-text matching finds `oo` inside words, left to right
/// without overlapping, and nothing for an empty or longer needle.
#[test]
fn find_text_occurrences_matches_inside_words() {
    let chars: Vec<char> = "foo food oooo".chars().collect();
    let oo: Vec<char> = "oo".chars().collect();
    assert_eq!(find_text_occurrences(&chars, &oo), vec![1, 5, 9, 11]);
    assert_eq!(find_word_occurrences(&chars, &oo), Vec::<usize>::new());
    assert!(find_text_occurrences(&chars, &[]).is_empty());
    let long: Vec<char> = "foo food oooo!".chars().collect();
    assert!(find_text_occurrences(&chars, &long).is_empty());
}

#[test]
fn find_word_occurrences_matches_whole_words_only() {
    let chars: Vec<char> = "foo foobar foo_ foo".chars().collect();
    let word: Vec<char> = "foo".chars().collect();
    // Only the standalone "foo" at col 0 and the final "foo" qualify;
    // "foobar" and "foo_" are larger identifiers.
    assert_eq!(find_word_occurrences(&chars, &word), vec![0, 16]);
}

#[test]
fn select_all_occurrences_picks_cursor_match_as_primary() {
    let mut e = editor_with("foo bar foo\nfoo");
    e.cursor_row = 0;
    e.cursor_col = 8; // second "foo" on line 0
    let n = e.select_all_occurrences_of_word_at_cursor();
    assert_eq!(n, 3);
    // Primary selection covers the occurrence under the cursor.
    assert_eq!(e.selection.unwrap().normalised(), ((0, 8), (0, 11)));
    // The other two become secondary carets.
    assert_eq!(e.carets.len(), 2);
    assert!(e.has_multi_cursor());
}

#[test]
fn multi_insert_replaces_every_occurrence_in_one_undo_step() {
    let mut e = editor_with("foo bar foo\nfoo");
    e.cursor_row = 0;
    e.cursor_col = 0;
    assert_eq!(e.select_all_occurrences_of_word_at_cursor(), 3);
    e.multi_insert_char('X');
    assert_eq!(e.lines, vec!["X bar X".to_string(), "X".to_string()]);
    // One undo restores the whole batch at once.
    assert!(e.undo());
    assert_eq!(e.lines, vec!["foo bar foo".to_string(), "foo".to_string()]);
}

/// #913: a word typed at several carets undoes in one step, as one
/// caret's typing burst does, and brings the selections back.
#[test]
fn multi_caret_typing_burst_undoes_in_one_step() {
    let mut e = editor_with("total = 0\ntotal += 5\nprint(total)");
    for _ in 0..3 {
        e.select_next_occurrence();
    }
    let (selection, carets) = (e.selection, e.carets.clone());
    assert_eq!(carets.len(), 2);
    for c in "grand".chars() {
        e.multi_insert_char(c);
    }
    assert_eq!(e.lines, ["grand = 0", "grand += 5", "print(grand)"]);
    e.collapse_carets();
    assert!(e.undo());
    assert_eq!(e.lines, ["total = 0", "total += 5", "print(total)"]);
    assert_eq!(e.selection, selection);
    assert_eq!(e.carets, carets);
    assert!(!e.undo(), "the rename was the only step");
}

/// #913: the burst ends at a Backspace and when the carets change, as
/// one caret's ends at a Backspace or a move.
#[test]
fn multi_caret_typing_burst_ends_at_backspace_or_caret_change() {
    let mut e = editor_with("a\nb");
    e.cursor_col = 1;
    e.carets = vec![EditorSelection::new(1, 1)];
    e.multi_insert_char('x');
    e.multi_insert_char('y');
    e.multi_backspace();
    e.multi_insert_char('z');
    assert_eq!(e.lines, ["axz", "bxz"]);
    e.carets = vec![EditorSelection::new(1, 0)];
    e.multi_insert_char('w');
    assert_eq!(e.lines, ["axzw", "wbxz"]);
    let mut undone = Vec::new();
    while e.undo() {
        undone.push(e.lines.join("|"));
    }
    assert_eq!(undone, ["axz|bxz", "ax|bx", "axy|bxy", "a|b"]);
}

/// #913: collapsing the carets and adding them back where they were
/// (Cmd+Alt+Down does both) ends the burst like any caret command, so
/// the typing either side of it undoes in two steps.
#[test]
fn multi_caret_typing_burst_ends_when_the_carets_are_rebuilt_in_place() {
    let mut e = editor_with("a\nb");
    e.cursor_col = 1;
    e.add_cursor_below();
    e.multi_insert_char('x');
    e.collapse_carets();
    e.add_cursor_below();
    e.multi_insert_char('y');
    assert_eq!(e.lines, ["axy", "bxy"]);
    assert!(e.undo());
    assert_eq!(e.lines, ["ax", "bx"]);
    assert!(e.undo());
    assert_eq!(e.lines, ["a", "b"]);
}

#[test]
fn carets_on_one_line_keep_their_places_across_keystrokes() {
    let mut e = editor_with("abcd");
    e.cursor_row = 0;
    e.cursor_col = 1;
    e.carets = vec![EditorSelection::new(0, 3)];
    e.multi_insert_char('X');
    e.multi_insert_char('Y');
    assert_eq!(e.lines, vec!["aXYbcXYd".to_string()]);
    // A backspace that joins lines moves the carets below it up.
    let mut e = editor_with("ab\ncd\nef");
    e.cursor_row = 1;
    e.cursor_col = 0;
    e.carets = vec![EditorSelection::new(2, 1)];
    e.multi_backspace();
    e.multi_insert_char('X');
    assert_eq!(e.lines, vec!["abXcd".to_string(), "Xf".to_string()]);
}

#[test]
fn multi_cursor_paste_distinguishes_blank_rows_and_multiline_blocks() {
    let mut e = editor_with("x x x");
    e.select_all_occurrences_of_word_at_cursor();
    e.paste_str("α\n\nω", true);
    assert_eq!(e.lines, ["α  ω"]);
    assert!(e.undo());
    assert_eq!(e.lines, ["x x x"]);
    e.select_all_occurrences_of_word_at_cursor();
    e.paste_str("first\rsecond", true);
    assert_eq!(e.lines, ["first", "second first", "second first", "second"]);
    assert!(e.undo());
    assert_eq!(e.lines, ["x x x"]);

    // A copied whole line with its terminator is one line, not two.
    let mut e = editor_with("x x");
    e.select_all_occurrences_of_word_at_cursor();
    e.paste_str("row\n", false);
    assert_eq!(e.lines, ["row", " row", ""]);
}

#[test]
fn multi_cursor_indent_targets_each_row_once_and_preserves_reversed_ranges() {
    let mut e = editor_with("a\nb\nc\nd");
    e.set_indent_style(IndentStyle {
        width: 4,
        use_spaces: false,
    });
    e.set_selections(&[
        EditorSelection {
            anchor: (2, 0),
            head: (0, 0),
        },
        EditorSelection::new(3, 1),
    ]);
    e.multi_tab();
    assert_eq!(e.lines, ["\ta", "\tb", "c", "\td"]);
    let primary = e.selection.unwrap();
    assert_eq!(primary.anchor, (2, 0));
    assert_eq!(primary.head, (0, 1));
    assert_eq!(e.carets[0].head, (3, 2));
    e.dedent_lines();
    assert_eq!(e.lines, ["a", "b", "c", "d"]);
    assert_eq!(e.carets[0].head, (3, 1));

    let mut e = editor_with("界x\nxx");
    e.set_selections(&[
        EditorSelection {
            anchor: (0, 2),
            head: (0, 1),
        },
        EditorSelection {
            anchor: (1, 0),
            head: (1, 2),
        },
    ]);
    e.multi_tab();
    assert_eq!(e.lines, ["界  ", "    "]);
    assert!(e.undo());
    assert_eq!(e.lines, ["界x", "xx"]);
}

#[test]
fn multi_cursor_word_deletion_merges_overlaps_before_modifying_text() {
    let mut e = editor_with("keep value done");
    e.set_selections(&[EditorSelection::new(0, 8), EditorSelection::new(0, 10)]);
    e.multi_delete_word(false);
    assert_eq!(e.lines, ["keep  done"]);
    assert!(!e.has_multi_cursor());
    assert!(e.undo());
    assert_eq!(e.lines, ["keep value done"]);
    e.set_selections(&[EditorSelection::new(0, 5), EditorSelection::new(0, 8)]);
    e.multi_delete_word(true);
    assert_eq!(e.lines, ["keep  done"]);
    assert!(e.undo());
    assert_eq!(e.lines, ["keep value done"]);
}

#[test]
fn multi_cursor_word_deletion_includes_line_joins_and_respects_symbol_clip() {
    // Primary deletes the word on row 1 while an extra caret at (1, 0) joins
    // row 1 onto row 0: both ranges must run without indexing a removed row.
    let mut e = editor_with("keep\nword");
    e.set_selections(&[EditorSelection::new(1, 4), EditorSelection::new(1, 0)]);
    e.multi_delete_word(false);
    assert_eq!(e.lines, ["keep"]);
    assert_eq!(e.caret_places(), vec![(0, 4)]);
    assert!(!e.has_multi_cursor());
    assert!(e.undo());
    assert_eq!(e.lines, ["keep", "word"]);

    // Forward mirror: extra caret at end of row 0 joins row 1 while primary
    // deletes the word on row 0.
    let mut e = editor_with("word\nkeep");
    e.set_selections(&[EditorSelection::new(0, 0), EditorSelection::new(0, 4)]);
    e.multi_delete_word(true);
    assert_eq!(e.lines, ["keep"]);
    assert_eq!(e.caret_places(), vec![(0, 0)]);
    assert!(!e.has_multi_cursor());
    assert!(e.undo());
    assert_eq!(e.lines, ["word", "keep"]);

    // Overlapping newline selection and boundary caret merge into one join.
    let mut e = editor_with("keep\nword");
    e.set_selections(&[
        EditorSelection {
            anchor: (0, 2),
            head: (1, 0),
        },
        EditorSelection::new(1, 0),
    ]);
    e.multi_delete_word(false);
    assert_eq!(e.lines, ["keword"]);
    assert_eq!(e.caret_places(), vec![(0, 2)]);

    // A symbol tab's first line still refuses to join above its clip.
    let mut e = editor_with("outside\nword\nafter");
    e.symbol_view = Some(crate::symbol_range::SymbolView::new(
        String::from("word"),
        e.lines.join("\n"),
        1,
        1,
        e.edit_seq,
        None,
    ));
    e.set_selections(&[EditorSelection::new(1, 4), EditorSelection::new(1, 0)]);
    e.multi_delete_word(false);
    assert_eq!(e.lines, ["outside", "", "after"]);
    assert_eq!(e.caret_places(), vec![(1, 0)]);
}

#[test]
fn multi_backspace_deletes_at_every_caret() {
    let mut e = editor_with("ab ab ab");
    e.cursor_row = 0;
    e.cursor_col = 0;
    assert_eq!(e.select_all_occurrences_of_word_at_cursor(), 3);
    // Selections are active; backspace deletes each selected "ab".
    e.multi_backspace();
    assert_eq!(e.lines, vec!["  ".to_string()]);
}

/// With the persistence pref on, a Down moves every caret one row of its
/// own and clamps each to its own line's length.
#[test]
fn multi_move_down_steps_every_caret_and_clamps_to_its_own_line() {
    let mut e = editor_with("abcd\nx\npqrs\ntail");
    e.cursor_row = 0;
    e.cursor_col = 3;
    e.carets = vec![EditorSelection::new(2, 3)];
    e.multi_move(CaretMotion::Down, false);
    assert_eq!(e.caret_places(), vec![(1, 1), (3, 3)], "row 1 is one char");
}

/// Each caret keeps its own vertical goal column: moving the first caret onto
/// a short line that matches the second caret's starting cell must not hand
/// the first caret's goal column to the second caret.
#[test]
fn multi_move_down_keeps_each_carets_vertical_goal_separate() {
    let mut e = editor_with("abcdefgh\nx\nabcdefgh\nabcdefgh");
    e.cursor_row = 0;
    e.cursor_col = 6;
    e.carets = vec![EditorSelection::new(1, 1)];
    e.multi_move(CaretMotion::Down, false);
    assert_eq!(
        e.caret_places(),
        vec![(1, 1), (2, 1)],
        "second caret keeps column 1 instead of inheriting the first caret's goal 6"
    );
    e.multi_move(CaretMotion::Down, false);
    assert_eq!(
        e.caret_places(),
        vec![(2, 6), (3, 1)],
        "first caret still restores its own goal 6 while second stays at column 1"
    );
}

/// Two Downs on three carets over three lines keep all three, one row on.
#[test]
fn multi_move_down_keeps_three_carets_moving_together() {
    let mut e = editor_with("one\ntwoooo\nthree\nfour\nfive");
    e.cursor_row = 0;
    e.cursor_col = 1;
    e.carets = vec![EditorSelection::new(1, 3), EditorSelection::new(2, 4)];
    e.multi_move(CaretMotion::Down, false);
    e.multi_move(CaretMotion::Down, false);
    assert_eq!(e.caret_places(), vec![(2, 1), (3, 3), (4, 4)]);
}

/// A Right at a line's end steps onto the next line, as one caret's does,
/// while the caret below moves on its own line.
#[test]
fn multi_move_right_walks_off_a_line_end_like_one_caret_does() {
    let mut e = editor_with("ab\ncd");
    e.cursor_col = 2;
    e.carets = vec![EditorSelection::new(1, 1)];
    e.multi_move(CaretMotion::Right, false);
    assert_eq!(e.caret_places(), vec![(1, 0), (1, 2)]);
}

/// Word-wise and line-end motions run at every caret.
#[test]
fn multi_move_word_and_line_ends_apply_at_every_caret() {
    let mut e = editor_with("one two\nthree four");
    e.cursor_col = 0;
    e.carets = vec![EditorSelection::new(1, 0)];
    e.multi_move(CaretMotion::WordRight, false);
    assert_eq!(e.caret_places(), vec![(0, 3), (1, 5)]);
    e.multi_move(CaretMotion::End, false);
    assert_eq!(e.caret_places(), vec![(0, 7), (1, 10)]);
    e.multi_move(CaretMotion::Home, false);
    assert_eq!(e.caret_places(), vec![(0, 0), (1, 0)]);
}

/// `extend` grows a selection at every caret instead of moving the carets.
#[test]
fn multi_move_with_extend_selects_at_every_caret() {
    let mut e = editor_with("abcd\nwxyz");
    e.cursor_col = 0;
    e.carets = vec![EditorSelection::new(1, 0)];
    e.multi_move(CaretMotion::Right, true);
    e.multi_move(CaretMotion::Right, true);
    assert_eq!(e.selection.unwrap().normalised(), ((0, 0), (0, 2)));
    assert_eq!(e.carets[0].normalised(), ((1, 0), (1, 2)));
}

#[test]
fn enter_expands_bracket_pairs_and_indents_after_open_bracket_in_c_cpp_bash_and_unknown_langs() {
    // Pair split (`{|}`, `[|]`, `(|)`) works across C, C++, Bash, Java, and
    // files with no recognised grammar (`None`, e.g. `.zig`/`.kt`).
    for lang in [
        Some(LangKind::C),
        Some(LangKind::Cpp),
        Some(LangKind::Bash),
        Some(LangKind::Java),
        None,
    ] {
        let mut e = editor_with("  int sum() {}");
        e.lang = lang;
        e.cursor_col = 13;
        e.insert_newline();
        assert_eq!(
            e.lines,
            vec!["  int sum() {", "      ", "  }"],
            "pair split failed for {lang:?}"
        );
        assert_eq!((e.cursor_row, e.cursor_col), (1, 6));

        // Single opening bracket at EOL (no closer after caret) also indents.
        let mut open = editor_with("int main() {");
        open.lang = lang;
        open.cursor_col = open.line_char_len(0);
        open.insert_newline();
        assert_eq!(
            open.lines,
            vec!["int main() {", "    "],
            "single-brace extra indent failed for {lang:?}"
        );
        assert_eq!((open.cursor_row, open.cursor_col), (1, 4));
    }

    // Markdown prose keeps its exception: `(|)` / `[|]` / `{|}` do not open blocks.
    let mut md = editor_with("[link]()");
    md.lang = Some(LangKind::Markdown);
    md.cursor_col = 7;
    md.insert_newline();
    assert_eq!(md.lines, vec!["[link](", ")"]);
    assert_eq!((md.cursor_row, md.cursor_col), (1, 0));
}

#[test]
fn enter_splits_matching_markup_and_jsx_tag_pairs_onto_indented_lines() {
    for (lang, input, col, expected) in [
        (
            LangKind::Html,
            "  <section class=\"hero\"></section>",
            24,
            vec!["  <section class=\"hero\">", "      ", "  </section>"],
        ),
        (
            LangKind::Html,
            "  <DIV title=\"a > b\"></div>",
            21,
            vec!["  <DIV title=\"a > b\">", "      ", "  </div>"],
        ),
        (
            LangKind::Xml,
            "  <ns:item id=\"1\"></ns:item>",
            18,
            vec!["  <ns:item id=\"1\">", "      ", "  </ns:item>"],
        ),
        (
            LangKind::Tsx,
            "  <Button onClick={() => go()}></Button>",
            31,
            vec!["  <Button onClick={() => go()}>", "      ", "  </Button>"],
        ),
        (LangKind::Tsx, "  <></>", 4, vec!["  <>", "      ", "  </>"]),
        (
            LangKind::Vue,
            "<script setup></script>",
            14,
            vec!["<script setup>", "    ", "</script>"],
        ),
    ] {
        let mut e = editor_with(input);
        e.lang = Some(lang);
        e.cursor_col = col;
        e.insert_newline();
        assert_eq!(
            e.lines, expected,
            "tag pair split failed for {lang:?}: {input}"
        );
        assert_eq!(e.cursor_row, 1);
    }

    // Mismatched tags, self-closing tags, and void elements at EOL stay flat.
    let mut mismatched = editor_with("<div></span>");
    mismatched.lang = Some(LangKind::Html);
    mismatched.cursor_col = 5;
    mismatched.insert_newline();
    assert_eq!(mismatched.lines, vec!["<div>", "</span>"]);

    let mut self_closing = editor_with("<br/></div>");
    self_closing.lang = Some(LangKind::Html);
    self_closing.cursor_col = 5;
    self_closing.insert_newline();
    assert_eq!(self_closing.lines, vec!["<br/>", "</div>"]);

    let mut void_eol = editor_with("  <input type=\"text\">");
    void_eol.lang = Some(LangKind::Html);
    void_eol.cursor_col = void_eol.line_char_len(0);
    void_eol.insert_newline();
    assert_eq!(void_eol.lines, vec!["  <input type=\"text\">", "  "]);

    let mut open_eol = editor_with("  <body>");
    open_eol.lang = Some(LangKind::Html);
    open_eol.cursor_col = open_eol.line_char_len(0);
    open_eol.insert_newline();
    assert_eq!(open_eol.lines, vec!["  <body>", "      "]);
}

/// #1021 review: a tag may follow text with no space between them, in
/// markup and in JSX alike, and Enter still splits the pair (or indents
/// after a bare open tag in markup). A tag pair inside a script string
/// is still text and stays flat.
#[test]
fn enter_splits_a_tag_pair_that_follows_text_directly() {
    for lang in [
        LangKind::Html,
        LangKind::Xml,
        LangKind::Vue,
        LangKind::Svelte,
        LangKind::Tsx,
    ] {
        let mut e = editor_with("<p>Hello<strong></strong></p>");
        e.lang = Some(lang);
        e.cursor_col = 16;
        e.insert_newline();
        assert_eq!(
            e.lines,
            vec!["<p>Hello<strong>", "    ", "</strong></p>"],
            "tag pair after text failed for {lang:?}"
        );
        assert_eq!((e.cursor_row, e.cursor_col), (1, 4));
    }

    let mut open = editor_with("<p>Hello<strong>");
    open.lang = Some(LangKind::Html);
    open.cursor_col = open.line_char_len(0);
    open.insert_newline();
    assert_eq!(open.lines, vec!["<p>Hello<strong>", "    "]);

    let mut in_string = editor_with("const s = \"Hello<b></b>\";");
    in_string.lang = Some(LangKind::Tsx);
    in_string.cursor_col = 19;
    in_string.insert_newline();
    assert_eq!(in_string.lines, vec!["const s = \"Hello<b>", "</b>\";"]);
}

/// Enter splits the line under every caret in one undo step.
#[test]
fn multi_newline_splits_the_line_at_every_caret() {
    let mut e = editor_with("abc\ndef\nghi");
    e.cursor_row = 0;
    e.cursor_col = 1;
    e.carets = vec![EditorSelection::new(1, 2), EditorSelection::new(2, 3)];
    e.multi_newline();
    assert_eq!(e.lines, ["a", "bc", "de", "f", "ghi", ""]);
    assert_eq!(e.caret_places(), vec![(1, 0), (3, 0), (5, 0)]);
    assert!(e.undo());
    assert_eq!(e.lines, ["abc", "def", "ghi"], "one step");
}

/// Overlapping selections describe the same text once: Enter splits their
/// line once, not once per caret, and no caret is left misplaced.
#[test]
fn multi_newline_ignores_a_caret_inside_another_selection() {
    let mut e = editor_with("abcd");
    e.cursor_row = 0;
    e.cursor_col = 4;
    e.selection = Some(EditorSelection {
        anchor: (0, 0),
        head: (0, 4),
    });
    e.carets = vec![EditorSelection::new(0, 2)];
    e.multi_newline();
    assert_eq!(e.lines, ["", ""], "the selection is replaced once");
    assert!(!e.has_multi_cursor(), "the covered caret added no split");
}

/// Alt-clicking at the start of a selection leaves a bare caret and the
/// selection sharing one start, and the caret can come first: the selection
/// still owns the text, so Enter replaces it once instead of splitting in
/// front of it and leaving `abcd` behind.
#[test]
fn multi_newline_ignores_a_caret_at_the_start_of_a_selection() {
    let mut e = editor_with("abcd");
    e.cursor_row = 0;
    e.cursor_col = 0;
    e.selection = None;
    e.carets = vec![EditorSelection {
        anchor: (0, 0),
        head: (0, 4),
    }];
    e.multi_newline();
    assert_eq!(e.lines, ["", ""], "the selection is replaced once");
    assert!(!e.has_multi_cursor(), "the bare caret added no split");
}

fn three_foos() -> Editor {
    editor_with("foo = 1\nfoo = 2\nfoo = 3")
}

fn carets_after_foo(e: &mut Editor) {
    e.cursor_row = 0;
    e.cursor_col = 3;
    e.carets = vec![EditorSelection::new(1, 3), EditorSelection::new(2, 3)];
}

/// #1597: a quote typed over several Ctrl+D selections wraps each one
/// and keeps it selected, in one undo step, instead of replacing them.
#[test]
fn a_quote_wraps_every_selection() {
    let mut e = three_foos();
    e.cursor_col = 0;
    assert_eq!(e.select_all_occurrences_of_word_at_cursor(), 3);
    e.multi_insert_char('"');
    assert_eq!(e.lines, vec!["\"foo\" = 1", "\"foo\" = 2", "\"foo\" = 3"]);
    let selected: Vec<String> = e
        .selection
        .iter()
        .chain(e.carets.iter())
        .filter(|s| s.has_area())
        .map(|s| {
            let ((r, a), (_, b)) = s.normalised();
            e.lines[r].chars().skip(a).take(b - a).collect()
        })
        .collect();
    assert_eq!(selected, vec!["foo", "foo", "foo"], "still selected");
    e.multi_insert_char('(');
    assert_eq!(e.lines[2], "\"(foo)\" = 3", "and wrap again");
    assert!(e.undo());
    assert!(e.undo());
    assert_eq!(e.lines, vec!["foo = 1", "foo = 2", "foo = 3"]);
}

/// #1597: an opener typed at several carets closes at each, the carets
/// between the pairs.
#[test]
fn an_opener_closes_at_every_caret() {
    let mut e = three_foos();
    carets_after_foo(&mut e);
    e.multi_insert_char('[');
    assert_eq!(e.lines, vec!["foo[] = 1", "foo[] = 2", "foo[] = 3"]);
    e.multi_insert_char('0');
    assert_eq!(e.lines, vec!["foo[0] = 1", "foo[0] = 2", "foo[0] = 3"]);
}

/// #1597 / #986: a closer typed before an auto-inserted closer steps over it
/// at every caret.
#[test]
fn a_closer_types_over_at_every_caret() {
    let mut e = editor_with("print\nprint");
    e.cursor_col = 5;
    e.carets = vec![EditorSelection::new(1, 5)];
    e.multi_insert_char('(');
    e.multi_insert_char('x');
    e.multi_insert_char(')');
    assert_eq!(e.lines, vec!["print(x)", "print(x)"]);
    assert_eq!((e.cursor_row, e.cursor_col), (0, 8));
    assert_eq!(e.carets, vec![EditorSelection::new(1, 8)]);
}

/// #986: type-over applies only to closers/quotes that croft itself
/// auto-inserted, never pre-existing quotes or brackets in the file.
#[test]
fn type_over_never_swallows_preexisting_quotes_or_brackets() {
    // 1. Adding `"SUMMER", ` before `"SPRING"` in an existing list.
    let mut e = editor_with("[\"SPRING\", \"EU10\"]");
    e.lang = Some(LangKind::Python);
    e.cursor_col = 1;
    for c in "\"SUMMER\", ".chars() {
        e.insert_char(c);
    }
    assert_eq!(e.lines[0], "[\"SUMMER\", \"SPRING\", \"EU10\"]");

    // 2. Adding a missing `)` before an existing `)`.
    let mut e = editor_with("print(\"Total:\", with_tax(total)");
    e.lang = Some(LangKind::Python);
    e.cursor_col = e.lines[0].chars().count() - 1;
    e.insert_char(')');
    assert_eq!(e.lines[0], "print(\"Total:\", with_tax(total))");

    // 3. Nested auto-inserted pairs typed char-by-char still type over cleanly,
    //    even after editing/backspacing inside them.
    let e = typed_in(Some(LangKind::Python), "foo(\"a\")");
    assert_eq!(e.lines[0], "foo(\"a\")");

    let mut e = editor_with("");
    for c in "foo(\"ab".chars() {
        e.insert_char(c);
    }
    e.backspace();
    e.insert_char('"');
    e.insert_char(')');
    assert_eq!(e.lines[0], "foo(\"a\")");

    // 4. Leaving the auto-inserted pair disarms type-over when returning.
    let mut e = editor_with("");
    e.insert_char('(');
    assert_eq!(e.lines[0], "()");
    e.move_right();
    e.move_left();
    e.insert_char(')');
    assert_eq!(e.lines[0], "())");
}

/// #986: with carets inside their auto-inserted pairs on two rows, moving
/// them all (Left, then Right) keeps every pair's closer to type over. The
/// pairs are pruned once every caret has moved: pruned while each caret
/// was parked as the primary, the first row's pair was dropped and its `)`
/// doubled.
#[test]
fn moving_every_caret_inside_its_pair_keeps_each_closer_to_type_over() {
    let mut e = editor_with("print\nprint");
    e.cursor_col = 5;
    e.carets = vec![EditorSelection::new(1, 5)];
    e.multi_insert_char('(');
    e.multi_insert_char('x');
    e.multi_move(CaretMotion::Left, false);
    e.multi_move(CaretMotion::Right, false);
    e.multi_insert_char(')');
    assert_eq!(e.lines, vec!["print(x)", "print(x)"]);

    // Negative: carets that leave their pairs disarm them.
    e.multi_insert_char('(');
    e.multi_move(CaretMotion::Right, false);
    e.multi_move(CaretMotion::Left, false);
    e.multi_insert_char(')');
    assert_eq!(e.lines, vec!["print(x)())", "print(x)())"]);
}

/// #986: text pasted, or a completion accepted, inside an auto-closed pair
/// leaves its closer one to type over, as typing there does: `foo(`, paste
/// `bar`, `)` gives `foo(bar)`, not `foo(bar))`. A completion's auto-import
/// on another row moves the pair with its text.
#[test]
fn a_paste_or_completion_inside_an_auto_closed_pair_keeps_its_closer() {
    let mut e = editor_with("");
    for c in "foo(".chars() {
        e.insert_char(c);
    }
    e.paste_str("bar", true);
    e.insert_char(')');
    assert_eq!(e.lines[0], "foo(bar)");
    assert_eq!(e.cursor_col, 8);

    let mut e = editor_with("use a;");
    e.lines.push(String::new());
    (e.cursor_row, e.cursor_col) = (1, 0);
    for c in "foo(b".chars() {
        e.insert_char(c);
    }
    assert_eq!(e.lines[1], "foo(b)");
    let edit = |start, end, new_text: &str| TextSpanEdit {
        start,
        end,
        new_text: new_text.to_string(),
        utf16: false,
    };
    // The completion's text over the typed `b`, and its import above.
    e.apply_span_edits_as(
        &[
            edit((1, 4), (1, 5), "bar"),
            edit((0, 0), (0, 0), "use b;\n"),
        ],
        crate::provenance::Seat::Generated,
    );
    assert_eq!(e.lines, vec!["use b;", "use a;", "foo(bar)"]);
    assert_eq!((e.cursor_row, e.cursor_col), (2, 7));
    e.insert_char(')');
    assert_eq!(e.lines[2], "foo(bar)");
    assert_eq!(e.cursor_col, 8);

    // Negative: an edit that rewrites the closer itself drops it.
    let mut e = editor_with("");
    e.insert_char('(');
    e.apply_span_edits_as(
        &[edit((0, 1), (0, 2), ")")],
        crate::provenance::Seat::Generated,
    );
    e.insert_char(')');
    assert_eq!(e.lines[0], "())");
}

/// #986: a backslash stops a quote's type-over only where it escapes that
/// quote. In Bash single quotes and Go backticks it is text, so `'a\'` is a
/// whole string and its closing quote steps over the auto-inserted one; in
/// a C-like string `\"` is an escaped quote and goes in.
#[test]
fn a_backslash_stops_type_over_only_where_it_escapes_the_quote() {
    for (lang, open, body) in [
        (Some(LangKind::Bash), "echo '", "a\\'"),
        (Some(LangKind::Go), "s := `", "a\\`"),
    ] {
        let mut e = typed_in(lang, open);
        let quote = open.chars().last().unwrap();
        assert_eq!(e.lines[0], format!("{open}{quote}"), "{lang:?}: it pairs");
        for c in body.chars() {
            e.insert_char(c);
        }
        let text = format!("{open}{body}");
        assert_eq!(e.lines[0], text, "{lang:?}");
        assert_eq!(e.cursor_col, text.chars().count(), "{lang:?}");
    }
    let e = typed_in(Some(LangKind::Rust), "let s = \"a\\\"");
    assert_eq!(e.lines[0], "let s = \"a\\\"\"");
}

/// #1597: Backspace right after pairing at several carets takes both
/// sides of every empty pair.
#[test]
fn backspace_after_pairing_at_every_caret_takes_both_sides() {
    let mut e = three_foos();
    carets_after_foo(&mut e);
    e.multi_insert_char('(');
    e.multi_backspace();
    assert_eq!(e.lines, vec!["foo = 1", "foo = 2", "foo = 3"]);
}

/// Negative (#1597): a pair already in the file keeps its closer when
/// Backspace runs at several carets inside it.
#[test]
fn backspace_at_every_caret_keeps_a_pair_already_there() {
    let mut e = editor_with("f()\ng()");
    e.cursor_col = 2;
    e.carets = vec![EditorSelection::new(1, 2)];
    e.multi_backspace();
    assert_eq!(e.lines, vec!["f)", "g)"]);
}

/// Negative (#1597 / #986): a quote that pairs at one caret but does not pair
/// before a pre-existing quote at another arms only the caret that paired;
/// the next Backspace keeps the other's pre-existing quotes.
#[test]
fn backspace_after_mixed_pairing_keeps_the_pair_already_there() {
    let mut e = editor_with("\n\"\"");
    e.cursor_col = 0;
    e.carets = vec![EditorSelection::new(1, 0)];
    e.multi_insert_char('"');
    assert_eq!(e.lines, vec!["\"\"", "\"\"\""]);
    e.multi_backspace();
    assert_eq!(e.lines, vec!["", "\"\""]);
}

/// #1597 / #986: stepping over an auto-inserted closer at every caret records
/// no undo step, so one Undo reverts the edit before it: the typing burst
/// `(z` that put the closer there, one step as it is with one caret.
#[test]
fn type_over_at_every_caret_records_no_undo_step() {
    let mut e = editor_with("print\nprint");
    e.cursor_col = 5;
    e.carets = vec![EditorSelection::new(1, 5)];
    e.multi_insert_char('(');
    e.multi_insert_char('z');
    let steps = e.undo_stack.len();
    e.multi_insert_char(')');
    assert_eq!(e.lines, vec!["print(z)", "print(z)"]);
    assert_eq!(e.undo_stack.len(), steps, "the type-over records no step");
    assert!(e.undo());
    assert_eq!(e.lines, vec!["print", "print"]);
}

/// Negative (#1597): carets moved after the pairing disarm the pair
/// Backspace, so it deletes one character as usual.
#[test]
fn carets_moved_after_pairing_backspace_one_character() {
    let mut e = three_foos();
    carets_after_foo(&mut e);
    e.multi_insert_char('(');
    e.cursor_col = 6;
    e.carets = vec![EditorSelection::new(1, 6), EditorSelection::new(2, 6)];
    e.multi_backspace();
    assert_eq!(e.lines, vec!["foo()= 1", "foo()= 2", "foo()= 3"]);
}

/// Negative (#1597): with auto-closing pairs off, several carets type
/// the plain character.
#[test]
fn without_auto_close_every_caret_types_the_plain_character() {
    let mut e = three_foos();
    e.auto_close_pairs = false;
    carets_after_foo(&mut e);
    e.multi_insert_char('[');
    assert_eq!(e.lines, vec!["foo[ = 1", "foo[ = 2", "foo[ = 3"]);
}

/// Negative (#1597): a closer typed over several selections replaces
/// them, as it does one selection.
#[test]
fn a_closer_replaces_every_selection() {
    let mut e = three_foos();
    e.cursor_col = 0;
    e.select_all_occurrences_of_word_at_cursor();
    e.multi_insert_char(')');
    assert_eq!(e.lines, vec![") = 1", ") = 2", ") = 3"]);
}

#[test]
fn collapse_carets_drops_secondary_cursors() {
    let mut e = editor_with("x x x");
    e.cursor_col = 0;
    e.select_all_occurrences_of_word_at_cursor();
    assert!(e.has_multi_cursor());
    e.collapse_carets();
    assert!(!e.has_multi_cursor());
    assert!(e.carets.is_empty());
}

/// An insert of `text` at the end of row 0, as a remote span.
fn append_span(e: &Editor, text: &str) -> TextSpanEdit {
    let col = e.lines[0].chars().count();
    TextSpanEdit {
        start: (0, col),
        end: (0, col),
        new_text: text.to_string(),
        utf16: false,
    }
}

/// #1207: every span of one remote group (the fragments of an AI
/// stream) is one undo step.
#[test]
fn remote_spans_of_one_group_undo_as_one_step() {
    let mut e = editor_with("def add(a, b):");
    for frag in [" return", " a", " +", " b"] {
        let span = append_span(&e, frag);
        e.apply_remote_span_edits(&[span], 5);
    }
    assert_eq!(e.lines[0], "def add(a, b): return a + b");
    assert!(e.undo());
    assert_eq!(
        e.lines[0], "def add(a, b):",
        "one undo drops the whole group"
    );
    assert!(!e.undo(), "and it was the only step");
    assert!(e.redo());
    assert_eq!(e.lines[0], "def add(a, b): return a + b");
}

/// Negative (#1207): another group, a local keystroke in between, or
/// ungrouped span edits still open steps of their own.
#[test]
fn a_local_edit_or_another_group_splits_remote_steps() {
    let mut e = editor_with("x");
    let span = append_span(&e, "1");
    e.apply_remote_span_edits(&[span], 5);
    let span = append_span(&e, "2");
    e.apply_remote_span_edits(&[span], 6);
    e.cursor_col = e.lines[0].chars().count();
    e.insert_char('3');
    let span = append_span(&e, "4");
    e.apply_remote_span_edits(&[span], 6);
    for _ in 0..2 {
        let span = append_span(&e, "5");
        e.apply_span_edits(&[span]);
    }
    let mut seen = vec![e.lines[0].clone()];
    while e.undo() {
        seen.push(e.lines[0].clone());
    }
    assert_eq!(
        seen,
        ["x123455", "x12345", "x1234", "x123", "x12", "x1", "x"]
    );
}

/// #1207: a group whose edits restored the text it started from (a
/// cancelled stream's revert) leaves no undo step once it ends; one
/// that changed the text keeps its step.
#[test]
fn an_ended_group_that_restored_its_text_leaves_no_step() {
    let mut e = editor_with("return a - b");
    let span = append_span(&e, "\n    raise TypeError(");
    e.apply_remote_span_edits(&[span], 7);
    let len = e.lines[1].chars().count();
    let revert = TextSpanEdit {
        start: (0, 12),
        end: (1, len),
        new_text: String::new(),
        utf16: false,
    };
    e.apply_remote_span_edits(&[revert], 7);
    assert_eq!(e.lines, vec!["return a - b".to_string()]);
    e.end_remote_undo_group(7);
    assert!(
        !e.undo(),
        "nothing to undo: the stream left the text as it was"
    );

    let span = append_span(&e, " + c");
    e.apply_remote_span_edits(&[span], 8);
    e.end_remote_undo_group(8);
    let span = append_span(&e, " + d");
    e.apply_remote_span_edits(&[span], 8);
    assert!(e.undo());
    assert_eq!(e.lines[0], "return a - b + c", "an ended group is closed");
    assert!(e.undo());
    assert_eq!(e.lines[0], "return a - b");
}

/// #934: a delete, a new line and the typing after it, made inside an
/// undo group, undo as one step; the edit after the group is its own.
#[test]
fn an_undo_group_undoes_its_delete_newline_and_typing_at_once() {
    let mut e = editor_with("one two");
    e.begin_undo_group();
    for _ in 0..3 {
        e.delete_forward();
    }
    e.insert_char('A');
    e.insert_newline();
    e.insert_char('B');
    e.end_undo_group();
    e.insert_char('C');
    assert_eq!(e.lines, vec!["A", "BC two"]);
    assert!(e.undo());
    assert_eq!(e.lines, vec!["A", "B two"], "the edit after the group");
    assert!(e.undo());
    assert_eq!(e.lines, vec!["one two"], "the whole group at once");
    assert!(!e.undo());
}

/// Negative (#934): an undo inside a group, or a remote edit, ends the
/// step the group was filling; later edits open a new one.
#[test]
fn an_undo_or_a_peer_edit_inside_a_group_starts_a_new_step() {
    let mut e = editor_with("x");
    e.cursor_col = 1;
    e.insert_char('a');
    e.begin_undo_group();
    e.insert_char('1');
    e.insert_newline();
    assert!(e.undo());
    e.insert_char('2');
    let span = append_span(&e, "3");
    e.apply_remote_span_edits(&[span], 9);
    e.cursor_col = e.lines[0].chars().count();
    e.insert_char('4');
    e.end_undo_group();
    let mut seen = vec![e.lines.join("|")];
    while e.undo() {
        seen.push(e.lines.join("|"));
    }
    assert_eq!(seen, ["xa234", "xa23", "xa2", "xa", "x"]);
}

/// #919: a peer's edit opens no undo step. Undo reverts this user's own
/// typing and keeps the peer's lines, redo brings the typing back beside
/// them, and the restored caret sits where the typing was although the
/// peer added a line above it.
#[test]
fn undo_and_redo_keep_a_peers_edit() {
    let mut e = editor_with("def f():\n    return 1\n\ndef g():\n    return 2");
    e.cursor_row = 1;
    e.cursor_col = 12;
    e.insert_str("  # A-edit");
    assert_eq!(
        e.apply_peer_span_edit(&span((0, 0), (0, 0), "import os\n")),
        1
    );
    e.apply_peer_span_edit(&span((5, 12), (5, 12), "  # B-edit"));
    let typed = e.lines.clone();
    assert!(e.undo());
    assert_eq!(
        e.lines,
        [
            "import os",
            "def f():",
            "    return 1",
            "",
            "def g():",
            "    return 2  # B-edit"
        ],
        "only this user's typing is undone"
    );
    assert_eq!((e.cursor_row, e.cursor_col), (2, 12));
    assert!(!e.undo(), "the peer's edits are not this user's steps");
    assert!(e.redo());
    assert_eq!(e.lines, typed);
    // A peer edit while a step waits in redo lands in it too.
    assert!(e.undo());
    e.apply_peer_span_edit(&span((0, 0), (1, 0), ""));
    assert!(e.redo());
    assert_eq!(e.lines[0], "def f():");
    assert_eq!(e.lines[1], "    return 1  # A-edit");
}

/// #919: a peer's edit lands in every held state, so a large paste over
/// a deep history is trimmed back under the cap, not kept many times.
#[test]
fn a_peers_large_edit_keeps_the_history_under_its_cap() {
    let mut e = editor_with("x");
    for _ in 0..40 {
        e.insert_str("y");
        e.break_undo_coalescing();
    }
    let paste = "z".repeat(50 * 1024);
    e.apply_peer_span_edit(&span((0, 0), (0, 0), &paste));
    let (steps, bytes) = e.undo_history_size();
    assert!(
        bytes <= UNDO_BYTES_LIMIT,
        "{steps} steps hold {bytes} bytes"
    );
    assert!(e.undo_stack.len() >= UNDO_MIN_STEPS);
    assert!(e.undo());
    assert!(
        e.lines[0].starts_with(&paste),
        "the kept steps took the paste"
    );
}

fn span(start: (usize, usize), end: (usize, usize), new_text: &str) -> TextSpanEdit {
    TextSpanEdit {
        start,
        end,
        new_text: new_text.to_string(),
        utf16: false,
    }
}

/// #1603: lines added above the caret carry it down with its text.
#[test]
fn an_edit_adding_lines_above_the_caret_moves_it_down_with_its_text() {
    let mut e = editor_with("0\n1\n2\n3\n4\n\tname := strings.ToUpper()\n6");
    e.cursor_row = 5;
    e.cursor_col = 8;
    e.apply_span_edits(&[span((2, 0), (2, 0), "a\nb\nc\n")]);
    assert_eq!((e.cursor_row, e.cursor_col), (8, 8));
    e.insert_char('m');
    assert_eq!(e.lines[8], "\tname :=m strings.ToUpper()");
}

/// #1603: a longer name earlier on the caret's row moves its column,
/// once per occurrence before it.
#[test]
fn a_longer_name_earlier_on_the_caret_s_row_moves_its_column() {
    let mut e = editor_with("x = x + 1");
    e.cursor_col = 8;
    e.apply_span_edits(&[span((0, 0), (0, 1), "total"), span((0, 4), (0, 5), "total")]);
    assert_eq!(e.lines[0], "total = total + 1");
    assert_eq!((e.cursor_row, e.cursor_col), (0, 16));
}

/// #1603: columns a language server sends in UTF-16 units move the
/// caret by chars, past an emoji on its row.
#[test]
fn a_utf16_edit_before_the_caret_moves_it_by_chars() {
    let mut e = editor_with("😀x = 1");
    e.cursor_col = 5;
    let mut edit = span((0, 2), (0, 3), "total");
    edit.utf16 = true;
    e.apply_span_edits(&[edit]);
    assert_eq!(e.lines[0], "😀total = 1");
    assert_eq!(e.cursor_col, 9, "still before the 1");
}

/// #1603: a caret inside a deleted range lands where the range began.
#[test]
fn a_caret_inside_a_deleted_range_lands_at_its_start() {
    let mut e = editor_with("keep\nab-gone\ngone\ngone-cd\nlast");
    e.cursor_row = 2;
    e.cursor_col = 3;
    e.apply_span_edits(&[span((1, 2), (3, 5), "")]);
    assert_eq!(e.lines, vec!["keep", "abcd", "last"]);
    assert_eq!((e.cursor_row, e.cursor_col), (1, 2));
}

/// #1603: the selection and every extra caret follow their text too.
#[test]
fn the_selection_and_extra_carets_follow_an_edit_above_them() {
    let mut e = editor_with("top\nfoo\nbar\nbaz");
    e.cursor_row = 1;
    e.cursor_col = 3;
    e.selection = Some(EditorSelection {
        anchor: (1, 0),
        head: (1, 3),
    });
    e.carets = vec![EditorSelection::new(2, 1), EditorSelection::new(3, 2)];
    e.apply_span_edits(&[span((0, 0), (0, 0), "use x;\nuse y;\n")]);
    assert_eq!((e.cursor_row, e.cursor_col), (3, 3));
    assert_eq!(
        e.selection,
        Some(EditorSelection {
            anchor: (3, 0),
            head: (3, 3),
        })
    );
    assert_eq!(
        e.carets,
        vec![EditorSelection::new(4, 1), EditorSelection::new(5, 2)]
    );
}

/// #1603: a peer's lines arriving above the caret keep it on its text.
#[test]
fn a_remote_edit_above_the_caret_moves_it_with_its_text() {
    let mut e = editor_with("one\ntwo");
    e.cursor_row = 1;
    e.cursor_col = 2;
    e.apply_remote_span_edits(&[span((0, 0), (0, 0), "zero\n")], 3);
    assert_eq!((e.cursor_row, e.cursor_col), (2, 2));
}

/// #918: a peer's lines added or removed above the view move its top
/// line with them, so the text on screen stays where it was. Negative:
/// text inserted right at the top line, below it, or above a view at the
/// top of the file leaves the top where it is.
#[test]
fn a_remote_edit_above_the_view_keeps_the_text_on_screen() {
    let text: Vec<String> = (0..40).map(|i| format!("line {i}")).collect();
    let mut e = editor_with(&text.join("\n"));
    e.scroll = 20;
    e.cursor_row = 25;
    e.apply_remote_span_edits(&[span((3, 0), (3, 0), "a\nb\n")], 1);
    assert_eq!((e.scroll, e.cursor_row), (22, 27));
    assert_eq!(e.lines[e.scroll], "line 20");
    e.apply_remote_span_edits(&[span((2, 4), (5, 4), "")], 2);
    assert_eq!(e.scroll, 19);
    assert_eq!(e.lines[e.scroll], "line 20");
    e.apply_remote_span_edits(&[span((19, 0), (19, 0), "new\n")], 3);
    e.apply_remote_span_edits(&[span((30, 0), (30, 0), "x\ny\n")], 4);
    assert_eq!(e.scroll, 19);
    assert_eq!(e.lines[e.scroll], "new");
    e.scroll = 0;
    e.apply_remote_span_edits(&[span((0, 0), (0, 0), "import os\n")], 5);
    assert_eq!(e.scroll, 0);
}

/// Negative (#1603): edits after the caret, later on its row or on rows
/// below, leave it where it is.
#[test]
fn edits_after_the_caret_leave_it_where_it_is() {
    let mut e = editor_with("let a = b;\nlet c = d;");
    e.cursor_col = 4;
    e.apply_span_edits(&[
        span((0, 8), (0, 9), "bee\nbee"),
        span((1, 0), (1, 0), "// note\n"),
    ]);
    assert_eq!((e.cursor_row, e.cursor_col), (0, 4));
}

/// #1603: a formatter's one edit replacing the whole document leaves
/// the caret on its line, as before, not at the end of the file.
#[test]
fn a_whole_document_replacement_keeps_the_caret_on_its_line() {
    let mut e = editor_with("fn a() {\nlet x=1;\nlet y=2;\n}\nfn b() {}");
    e.cursor_row = 2;
    e.cursor_col = 4;
    e.apply_span_edits(&[span(
        (0, 0),
        (4, 9),
        "fn a() {\n    let x = 1;\n    let y = 2;\n}\nfn b() {}\n",
    )]);
    assert_eq!(e.lines.len(), 6);
    assert_eq!((e.cursor_row, e.cursor_col), (2, 4));
}

/// #1603: an out-of-range edit is skipped, so it must not move the
/// caret either; only the edit that landed does.
#[test]
fn a_skipped_out_of_range_edit_does_not_move_the_caret() {
    let mut e = editor_with("one\ntwo\nthree");
    e.cursor_row = 2;
    e.cursor_col = 1;
    let n = e.apply_span_edits(&[
        span((0, 0), (0, 0), "zero\n"),
        span((1, 0), (9, 0), "stale"),
    ]);
    assert_eq!(n, 1);
    assert_eq!(e.lines, vec!["zero", "one", "two", "three"]);
    assert_eq!((e.cursor_row, e.cursor_col), (3, 1));
}

/// Negative (#1603): a caret at the start of a replaced word stays at
/// its start, not carried to the end of the new name.
#[test]
fn a_caret_at_the_start_of_a_replaced_word_stays_there() {
    let mut e = editor_with("print(name)");
    e.cursor_col = 6;
    e.apply_span_edits(&[span((0, 6), (0, 10), "label")]);
    assert_eq!(e.lines[0], "print(label)");
    assert_eq!(e.cursor_col, 6);
}

#[test]
fn editor_apply_span_edits_marks_dirty_and_one_undo() {
    let mut e = editor_with("name = 1\nprint(name)");
    let edits = vec![
        TextSpanEdit {
            start: (0, 0),
            end: (0, 4),
            new_text: "label".to_string(),
            utf16: false,
        },
        TextSpanEdit {
            start: (1, 6),
            end: (1, 10),
            new_text: "label".to_string(),
            utf16: false,
        },
    ];
    assert_eq!(e.apply_span_edits(&edits), 2);
    assert!(e.dirty);
    assert_eq!(
        e.lines,
        vec!["label = 1".to_string(), "print(label)".to_string()]
    );
    assert!(e.undo());
    assert_eq!(
        e.lines,
        vec!["name = 1".to_string(), "print(name)".to_string()]
    );
}

#[test]
fn is_binary_detects_high_nontext_ratio() {
    let mut data = vec![0x01u8; 100];
    data.extend_from_slice(b"abc");
    assert!(is_binary(&data));
}

#[test]
fn is_binary_accepts_normal_text() {
    let txt = "fn main() { println!(\"hello\"); }\n// this is fine\n";
    assert!(!is_binary(txt.as_bytes()));
}

#[test]
fn open_loads_a_real_world_sized_log_file_above_the_old_5mb_cap() {
    // Regression for the user's "I can't open .croft/lsp.log" report:
    // the LSP log grew past 5MB during normal use (their copy was
    // 7.4MB) and the old cap silently bailed with "File too large".
    // The current cap MUST accommodate at least 8MB of ASCII text so
    // a typical LSP log session round-trips.
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("big.log");
    let line = "1778548312.915 lsp[ruff] stderr: 2026-05-12 02:11:52 INFO some workspace setting\n";
    let line_bytes = line.len();
    let target_bytes = 8 * 1024 * 1024;
    let line_count = target_bytes / line_bytes + 1;
    let mut buf = String::with_capacity(line_count * line_bytes);
    for _ in 0..line_count {
        buf.push_str(line);
    }
    std::fs::write(&path, &buf).unwrap();
    assert!(
        std::fs::metadata(&path).unwrap().len() > 5 * 1024 * 1024,
        "test setup must produce a file larger than the historical 5MB cap"
    );
    let mut e = Editor::new();
    e.open(&path)
        .expect("editor.open must accept an 8MB plain-text log; the user reported lsp.log (7.4MB) being unopenable");
    assert_eq!(e.lines.len(), line_count);
}

#[test]
fn line_char_len_counts_chars_not_bytes() {
    let mut e = editor_with("héllo");
    assert_eq!(e.line_char_len(0), 5);
    e.lines[0] = String::from("日本語");
    assert_eq!(e.line_char_len(0), 3);
}

// #1196: the caret and single-character deletes step by extended
// grapheme cluster, so a ZWJ emoji, a flag or a decomposed accent is
// never split.
const FAMILY: &str = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}";
const FLAG: &str = "\u{1F1EB}\u{1F1F7}";

#[test]
fn move_right_steps_over_a_zwj_emoji_whole() {
    let mut e = editor_with(&format!("a{FAMILY}b"));
    e.move_right();
    assert_eq!(e.cursor_col, 1);
    e.move_right();
    assert_eq!(e.cursor_col, 6, "one Right crosses all five code points");
    e.move_right();
    assert_eq!(e.cursor_col, 7);
}

#[test]
fn move_left_steps_over_a_flag_whole() {
    let mut e = editor_with(&format!("{FLAG} France"));
    e.cursor_col = 2;
    e.move_left();
    assert_eq!(e.cursor_col, 0, "one Left crosses both regional indicators");
}

/// #1041: counted steps cross whole clusters in one walk, stop at the
/// limit or the line's end, and report how many clusters they crossed.
#[test]
fn counted_grapheme_steps_cross_whole_clusters_and_stop_at_the_ends() {
    let e = editor_with(&format!("a{FAMILY}b{FLAG}"));
    // Clusters start at 0 (a), 1 (family), 6 (b), 7 (flag); the line ends at 9.
    assert_eq!(e.next_grapheme_col_n_at(0, 0, 2, usize::MAX), (6, 2));
    assert_eq!(
        e.next_grapheme_col_n_at(0, 0, 1_000_000, usize::MAX),
        (9, 4)
    );
    assert_eq!(e.next_grapheme_col_n_at(0, 0, 1_000_000, 7), (7, 3));
    assert_eq!(e.next_grapheme_col_n_at(0, 9, 3, usize::MAX), (9, 0));
    assert_eq!(e.prev_grapheme_col_n_at(0, 9, 1), 7);
    assert_eq!(e.prev_grapheme_col_n_at(0, 9, 3), 1);
    assert_eq!(e.prev_grapheme_col_n_at(0, 9, 1_000_000), 0);
    assert_eq!(e.prev_grapheme_col_n_at(0, 6, 0), 6);

    let ascii = editor_with("hello");
    assert_eq!(ascii.next_grapheme_col_n_at(0, 1, 2, usize::MAX), (3, 2));
    assert_eq!(ascii.next_grapheme_col_n_at(0, 1, 99, 4), (4, 3));
    assert_eq!(ascii.next_grapheme_col_n_at(0, 1, 99, usize::MAX), (5, 4));
    assert_eq!(ascii.prev_grapheme_col_n_at(0, 4, 99), 0);
}

#[test]
fn typing_after_two_rights_lands_after_the_emoji() {
    let mut e = editor_with(&format!("a{FAMILY}b"));
    e.move_right();
    e.move_right();
    e.insert_char('Z');
    assert_eq!(e.lines[0], format!("a{FAMILY}Zb"));
}

#[test]
fn typing_after_a_decomposed_accent_keeps_it_on_its_letter() {
    let mut e = editor_with("cafe\u{301}!");
    for _ in 0..4 {
        e.move_right();
    }
    assert_eq!(e.cursor_col, 5, "the fourth Right crosses e and its accent");
    e.insert_char('Y');
    assert_eq!(e.lines[0], "cafe\u{301}Y!");
}

#[test]
fn backspace_removes_a_whole_flag() {
    let mut e = editor_with(&format!("{FLAG} France"));
    e.cursor_col = 2;
    e.backspace();
    assert_eq!(e.lines[0], " France");
    assert_eq!(e.cursor_col, 0);
}

#[test]
fn delete_forward_removes_a_whole_zwj_emoji() {
    let mut e = editor_with(&format!("a{FAMILY}b"));
    e.cursor_col = 1;
    e.delete_forward();
    assert_eq!(e.lines[0], "ab");
    assert_eq!(e.cursor_col, 1);
}

#[test]
fn move_down_snaps_out_of_a_cluster() {
    let mut e = editor_with(&format!("abcdef\na{FAMILY}b"));
    e.cursor_col = 3;
    e.move_down();
    assert_eq!(
        (e.cursor_row, e.cursor_col),
        (1, 1),
        "col 3 is inside the emoji"
    );
    e.cursor_row = 0;
    e.cursor_col = 3;
    e.wrap_override = Some(true);
    let _ = first_row_text(&mut e);
    e.move_down();
    assert_eq!(
        (e.cursor_row, e.cursor_col),
        (1, 1),
        "wrapped lines snap the same way"
    );
}

#[test]
fn click_inside_a_cluster_snaps_to_its_start() {
    let mut e = editor_with(&format!("x{FAMILY}y\ncafe\u{301}!"));
    let _ = first_row_text(&mut e);
    let text_x = e.last_inner.x + e.last_gutter_width + 1;
    let y = e.last_inner.y;
    for dx in 0..8 {
        e.click(text_x + dx, y);
        assert!(
            [0, 1, 6, 7].contains(&e.cursor_col),
            "a click at cell {dx} left the caret at col {}, inside the emoji",
            e.cursor_col
        );
    }
}

#[test]
fn shift_right_selects_a_whole_emoji() {
    let mut e = editor_with(&format!("a{FAMILY}b"));
    e.cursor_col = 1;
    e.start_selection_at_cursor();
    e.move_right();
    e.extend_selection_to_cursor();
    assert_eq!(e.selection_text(), FAMILY);
}

#[test]
fn plain_and_cjk_text_still_step_one_char() {
    let mut e = editor_with("ab\u{65E5}\u{672C}c");
    for want in 1..=5 {
        e.move_right();
        assert_eq!(e.cursor_col, want);
    }
    for want in (0..5).rev() {
        e.move_left();
        assert_eq!(e.cursor_col, want);
    }
    e.cursor_col = 3;
    e.backspace();
    assert_eq!(e.lines[0], "ab\u{672C}c");
    e.delete_forward();
    assert_eq!(e.lines[0], "abc");
}

#[test]
fn backspace_and_delete_still_join_lines_at_the_edges() {
    let mut e = editor_with(&format!("{FLAG}\nx"));
    e.cursor_row = 1;
    e.cursor_col = 0;
    e.backspace();
    assert_eq!(e.lines, vec![format!("{FLAG}x")]);
    assert_eq!(e.cursor_col, 2);
    let mut e = editor_with(&format!("{FLAG}\nx"));
    e.cursor_col = 2;
    e.delete_forward();
    assert_eq!(e.lines, vec![format!("{FLAG}x")]);
}

#[test]
fn a_lone_combining_mark_and_a_lone_indicator_are_one_step_each() {
    let mut e = editor_with("\u{301}\u{1F1EB}x");
    e.move_right();
    assert_eq!(e.cursor_col, 1);
    e.move_right();
    assert_eq!(e.cursor_col, 2);
    e.backspace();
    assert_eq!(e.lines[0], "\u{301}x");
}

/// `byte_index`, `insert_char` (start/mid/end/multibyte), and plain
/// `insert_newline` (mid-line split, EOF blank line, indent copy).
#[test]
fn byte_index_and_basic_char_newline_edits() {
    let ascii = editor_with("abcdef");
    assert_eq!(
        (
            ascii.byte_index(0, 0),
            ascii.byte_index(0, 3),
            ascii.byte_index(0, 6),
            ascii.byte_index(0, 99)
        ),
        (0, 3, 6, 6)
    );
    let mb = editor_with("héllo");
    assert_eq!(
        (
            mb.byte_index(0, 0),
            mb.byte_index(0, 1),
            mb.byte_index(0, 2),
            mb.byte_index(0, 3)
        ),
        (0, 1, 3, 4)
    );

    for (init, col, ch, want, want_col) in [
        ("abc", 3, 'd', "abcd", 4),
        ("bc", 0, 'a', "abc", 1),
        ("ac", 1, 'b', "abc", 2),
        ("aé", 2, 'z', "aéz", 3),
    ] {
        let mut e = editor_with(init);
        e.cursor_col = col;
        e.insert_char(ch);
        assert_eq!(
            (e.lines[0].as_str(), e.cursor_col, e.dirty),
            (want, want_col, true),
            "{init}"
        );
    }

    let mut split = editor_with("hello world");
    split.cursor_col = 5;
    split.insert_newline();
    assert_eq!(
        (
            line_strs(&split.lines).as_slice(),
            split.cursor_row,
            split.cursor_col
        ),
        (["hello", " world"].as_slice(), 1, 0)
    );

    let mut eof = editor_with("abc");
    eof.cursor_col = 3;
    eof.insert_newline();
    assert_eq!(
        (line_strs(&eof.lines).as_slice(), eof.cursor_row),
        (["abc", ""].as_slice(), 1)
    );

    let mut ind = editor_with("    abc");
    ind.cursor_col = 7;
    ind.insert_newline();
    assert_eq!(
        (
            line_strs(&ind.lines).as_slice(),
            ind.cursor_row,
            ind.cursor_col
        ),
        (["    abc", "    "].as_slice(), 1, 4)
    );
}

/// `backspace` and `delete_forward` delete mid-line, join across line breaks,
/// and no-op safely at buffer origin.
#[test]
fn backspace_and_delete_forward_mid_line_edges_and_line_joins() {
    let mut bs = editor_with("abcd");
    bs.cursor_col = 3;
    bs.backspace();
    assert_eq!((bs.lines[0].as_str(), bs.cursor_col), ("abd", 2));
    bs.cursor_col = 0;
    bs.backspace();
    assert_eq!(bs.lines[0], "abd");

    let mut join_bs = editor_with("hello\nworld");
    (join_bs.cursor_row, join_bs.cursor_col) = (1, 0);
    join_bs.backspace();
    assert_eq!(
        (
            line_strs(&join_bs.lines).as_slice(),
            join_bs.cursor_row,
            join_bs.cursor_col
        ),
        (["helloworld"].as_slice(), 0, 5)
    );

    let mut df = editor_with("abcd");
    df.cursor_col = 1;
    df.delete_forward();
    assert_eq!((df.lines[0].as_str(), df.cursor_col), ("acd", 1));

    let mut join_df = editor_with("hello\nworld");
    join_df.cursor_col = 5;
    join_df.delete_forward();
    assert_eq!(
        (
            line_strs(&join_df.lines).as_slice(),
            join_df.cursor_row,
            join_df.cursor_col
        ),
        (["helloworld"].as_slice(), 0, 5)
    );
}

/// #1443: `text` with the caret at `|`, in `lang`, after one Enter.
fn enter_at(lang: LangKind, text: &str) -> (Vec<String>, (usize, usize)) {
    let (row, line) = text
        .lines()
        .enumerate()
        .find(|(_, l)| l.contains('|'))
        .unwrap();
    let mut e = editor_with(&text.replace('|', ""));
    e.lang = Some(lang);
    e.cursor_row = row;
    e.cursor_col = line.chars().position(|c| c == '|').unwrap();
    e.insert_newline();
    (e.lines.clone(), (e.cursor_row, e.cursor_col))
}

/// #1443: Enter opens/closes `/**` blocks, avoids duplicating an existing
/// closer, continues ` * `, `///`, and `//!` lines, steps back after `*/`, and
/// undoes in one step.
#[test]
fn enter_doc_comment_continuation_opens_continues_closes_and_undoes() {
    type EnterCase<'a> = (&'a str, LangKind, &'a str, &'a [&'a str], (usize, usize));
    let cases: &[EnterCase<'_>] = &[
        (
            "JS opener",
            LangKind::JavaScript,
            "/**|",
            &["/**", " * ", " */"],
            (1, 3),
        ),
        (
            "Java indented",
            LangKind::Java,
            "    /**|",
            &["    /**", "     * ", "     */"],
            (1, 7),
        ),
        (
            "Java before decl",
            LangKind::Java,
            "  /**|\n  void f();",
            &["  /**", "   * ", "   */", "  void f();"],
            (1, 5),
        ),
        (
            "TS split closer",
            LangKind::TypeScript,
            "  /**| */",
            &["  /**", "   * ", "   */"],
            (1, 5),
        ),
        (
            "C already closed",
            LangKind::C,
            "/**|\n * Adds.\n */",
            &["/**", " * ", " * Adds.", " */"],
            (1, 3),
        ),
        (
            "JS closed below plain",
            LangKind::JavaScript,
            "/**|\nDescription.\n */",
            &["/**", " * ", "Description.", " */"],
            (1, 3),
        ),
        (
            "Java blank before closer",
            LangKind::Java,
            "/**|\ndescription\n\n */",
            &["/**", " * ", "description", "", " */"],
            (1, 3),
        ),
        (
            "JS later unrelated doc",
            LangKind::JavaScript,
            "/**|\n\nf();\n/** g */",
            &["/**", " * ", " */", "", "f();", "/** g */"],
            (1, 3),
        ),
        (
            "C later unrelated doc",
            LangKind::C,
            "/**|\nint f();\n/** g */",
            &["/**", " * ", " */", "int f();", "/** g */"],
            (1, 3),
        ),
        (
            "JS star continue",
            LangKind::JavaScript,
            "/**\n * Adds two numbers.|\n */",
            &["/**", " * Adds two numbers.", " * ", " */"],
            (2, 3),
        ),
        (
            "TSX star continue",
            LangKind::Tsx,
            "/**\n * Adds two.|\n */",
            &["/**", " * Adds two.", " * ", " */"],
            (2, 3),
        ),
        (
            "Cpp star split",
            LangKind::Cpp,
            "    * a|b",
            &["    * a", "    * b"],
            (1, 6),
        ),
        (
            "Cpp plain block star",
            LangKind::Cpp,
            "/*\n * plain block|",
            &["/*", " * plain block", " * "],
            (2, 3),
        ),
        (
            "C# after closer",
            LangKind::CSharp,
            "    /**\n     * x\n     */|",
            &["    /**", "     * x", "     */", "    "],
            (3, 4),
        ),
        (
            "Rust ///",
            LangKind::Rust,
            "/// Adds two numbers.|",
            &["/// Adds two numbers.", "/// "],
            (1, 4),
        ),
        (
            "Rust //! indented",
            LangKind::Rust,
            "    //! Crate docs.|",
            &["    //! Crate docs.", "    //! "],
            (1, 8),
        ),
        (
            "Rust /// split",
            LangKind::Rust,
            "/// Adds| two",
            &["/// Adds", "///  two"],
            (1, 4),
        ),
    ];
    for &(label, lang, input, want_lines, want_caret) in cases {
        let (lines, caret) = enter_at(lang, input);
        assert_eq!(
            (line_strs(&lines).as_slice(), caret),
            (want_lines, want_caret),
            "{label}"
        );
    }

    // One undo takes back the whole doc-comment continuation.
    let mut e = editor_with("/**");
    e.lang = Some(LangKind::JavaScript);
    e.cursor_col = 3;
    e.insert_newline();
    assert_eq!(e.lines, ["/**", " * ", " */"]);
    assert!(e.undo() && e.lines == ["/**"]);
}

/// #1443 negatives: multiplication, plain `//`/`////`/`/*`, closed one-line
/// docs, carets before `*/`, and languages without these comments keep plain Enter.
#[test]
fn enter_doc_comment_leaves_code_plain_comments_and_other_langs_alone() {
    let cases: &[(&str, LangKind, &str, &[&str])] = &[
        (
            "multiply",
            LangKind::JavaScript,
            "x = a *|",
            &["x = a *", ""],
        ),
        ("Rust //", LangKind::Rust, "// a|", &["// a", ""]),
        ("Rust ////", LangKind::Rust, "//// a|", &["//// a", ""]),
        ("JS /*", LangKind::JavaScript, "/*|", &["/*", ""]),
        (
            "JS closed",
            LangKind::JavaScript,
            "/** a */|",
            &["/** a */", ""],
        ),
        ("Java /**/", LangKind::Java, "/**/|", &["/**/", ""]),
        (
            "JS before */",
            LangKind::JavaScript,
            " * text |*/",
            &[" * text ", " */"],
        ),
        (
            "C before */",
            LangKind::C,
            "/*\n * text |*/",
            &["/*", " * text ", " */"],
        ),
        ("JS lone *", LangKind::JavaScript, "*|", &["*", ""]),
        ("Python /**", LangKind::Python, "/**|", &["/**", ""]),
        ("Python star", LangKind::Python, " * a|", &[" * a", " "]),
        ("Markdown /**", LangKind::Markdown, "/**|", &["/**", ""]),
        ("Markdown ///", LangKind::Markdown, "/// a|", &["/// a", ""]),
        ("JS ///", LangKind::JavaScript, "/// a|", &["/// a", ""]),
        ("Go ///", LangKind::Go, "/// x|", &["/// x", ""]),
    ];
    for &(label, lang, input, want) in cases {
        assert_eq!(enter_at(lang, input).0, want, "{label}");
    }
}

/// Language-aware Enter auto-indentation (Python colons, Rust `{`, TS `(`,
/// YAML 2-space, non-Python/YAML colon) and bracket-pair splits (`{}`, `[]`, `()`).
#[test]
fn insert_newline_auto_indent_and_bracket_pair_splits() {
    type EnterCase<'a> = (&'a str, LangKind, &'a str, &'a [&'a str], (usize, usize));
    let cases: &[EnterCase<'_>] = &[
        (
            "Py colon",
            LangKind::Python,
            "def hello():|",
            &["def hello():", "    "],
            (1, 4),
        ),
        (
            "Py no colon",
            LangKind::Python,
            "    print(x)|",
            &["    print(x)", "    "],
            (1, 4),
        ),
        (
            "Py nested colon",
            LangKind::Python,
            "    if x:|",
            &["    if x:", "        "],
            (1, 8),
        ),
        (
            "Rust open brace",
            LangKind::Rust,
            "fn main() {|",
            &["fn main() {", "    "],
            (1, 4),
        ),
        (
            "TS open paren",
            LangKind::TypeScript,
            "foo(|",
            &["foo(", "    "],
            (1, 4),
        ),
        (
            "Rust {} split",
            LangKind::Rust,
            "fn main() {|}",
            &["fn main() {", "    ", "}"],
            (1, 4),
        ),
        (
            "Rust [] split indented",
            LangKind::Rust,
            "    let v = vec![|];",
            &["    let v = vec![", "        ", "    ];"],
            (1, 8),
        ),
        (
            "Py () split",
            LangKind::Python,
            "foo(|)",
            &["foo(", "    ", ")"],
            (1, 4),
        ),
        (
            "YAML 2-space",
            LangKind::Yaml,
            "  key:|",
            &["  key:", "    "],
            (1, 4),
        ),
        (
            "Rust colon no extra",
            LangKind::Rust,
            "key:|",
            &["key:", ""],
            (1, 0),
        ),
    ];
    for &(label, lang, input, want_lines, want_caret) in cases {
        let (lines, caret) = enter_at(lang, input);
        assert_eq!(
            (line_strs(&lines).as_slice(), caret),
            (want_lines, want_caret),
            "{label}"
        );
    }
}

/// Enter at the end of a YAML line; returns the new line's indent.
fn yaml_enter(line: &str) -> String {
    let mut e = editor_with(line);
    e.lang = Some(LangKind::Yaml);
    e.cursor_col = e.line_char_len(0);
    e.insert_newline();
    assert_eq!(e.lines.len(), 2, "one new line for {line:?}");
    assert_eq!(e.cursor_row, 1);
    assert_eq!(e.cursor_col, e.lines[1].chars().count());
    e.lines[1].clone()
}

/// #1067: Python newline auto-indent strips trailing `# …` comments, requires
/// block headers for `:`, dedents `else:` / `elif …:` / `except …:` /
/// `finally:` to their opener when `:` is typed (in the same undo step), and
/// outdents after `return`/`pass`/`raise`/`break`/`continue`.
#[test]
fn python_auto_indent_dedents_clauses_and_ignores_comment_colons() {
    let type_text = |e: &mut Editor, s: &str| {
        for ch in s.chars() {
            if ch == '\n' {
                e.insert_newline();
            } else {
                e.insert_char(ch);
            }
        }
    };

    // Exact issue repro: try / return / except OSError: / return None
    let mut e = editor_with("");
    e.lang = Some(LangKind::Python);
    type_text(
        &mut e,
        "def load(path):\ntry:\nreturn open(path).read()\nexcept OSError:\nreturn None",
    );
    assert_eq!(
        e.lines,
        vec![
            "def load(path):",
            "    try:",
            "        return open(path).read()",
            "    except OSError:",
            "        return None",
        ]
    );

    // On-type dedent when the preceding line did NOT outdent (no `return`):
    // `except`, `elif`, `else`, `finally` align with their matching openers.
    let mut e2 = editor_with("");
    e2.lang = Some(LangKind::Python);
    type_text(
        &mut e2,
        "try:\nwork()\nexcept ValueError:\nhandle()\nelse:\nok()\nfinally:\ndone()",
    );
    assert_eq!(
        e2.lines,
        vec![
            "try:",
            "    work()",
            "except ValueError:",
            "    handle()",
            "else:",
            "    ok()",
            "finally:",
            "    done()",
        ]
    );

    // Slice colon inside `elif items[1:2]:` must NOT dedent until the final `:`.
    let mut e3 = editor_with("if cond:\n    work()\n    ");
    e3.lang = Some(LangKind::Python);
    e3.cursor_row = 2;
    e3.cursor_col = 4;
    type_text(&mut e3, "elif items[1:");
    assert_eq!(
        e3.lines[2], "    elif items[1:]",
        "slice colon inside brackets must not dedent early"
    );
    type_text(&mut e3, "2]:");
    assert_eq!(
        e3.lines[2], "elif items[1:2]:",
        "closing clause colon dedents to matching if"
    );
    // One undo reverts the typing burst including the dedent.
    assert!(e3.undo());
    assert_eq!(e3.lines[2], "    ");

    // Nested `try` -> `if` -> `else` -> `finally:` aligns `finally:` with `try:`,
    // NOT with the inner `if`'s `else:`.
    let mut e4 = editor_with("try:\n    if ok:\n        a()\n    else:\n        b()\n        ");
    e4.lang = Some(LangKind::Python);
    e4.cursor_row = 5;
    e4.cursor_col = 8;
    type_text(&mut e4, "finally:");
    assert_eq!(e4.lines[5], "finally:");

    // Comment ending in `:` does NOT indent; block opener with trailing `# …` DOES.
    let mut c1 = editor_with("");
    c1.lang = Some(LangKind::Python);
    type_text(&mut c1, "# Defaults:\nTIMEOUT = 30");
    assert_eq!(c1.lines, vec!["# Defaults:", "TIMEOUT = 30"]);

    let mut c2 = editor_with("");
    c2.lang = Some(LangKind::Python);
    type_text(&mut c2, "if ok:  # check\nrun()");
    assert_eq!(c2.lines, vec!["if ok:  # check", "    run()"]);

    // Multi-line def header closing `) -> str:` still indents its body.
    let mut m = editor_with("def load(\n    path: str,\n) -> str:");
    m.lang = Some(LangKind::Python);
    m.cursor_row = 2;
    m.cursor_col = m.line_char_len(2);
    m.insert_newline();
    assert_eq!(m.lines[3], "    ");

    // Multi-line headers closing `]:` or `}:` also indent their suite (#1067 review).
    let mut m_list = editor_with("for item in [\n    1,\n]:");
    m_list.lang = Some(LangKind::Python);
    m_list.cursor_row = 2;
    m_list.cursor_col = m_list.line_char_len(2);
    m_list.insert_newline();
    assert_eq!(m_list.lines[3], "    ");

    let mut m_set = editor_with("if x in {\n    1,\n}:");
    m_set.lang = Some(LangKind::Python);
    m_set.cursor_row = 2;
    m_set.cursor_col = m_set.line_char_len(2);
    m_set.insert_newline();
    assert_eq!(m_set.lines[3], "    ");

    // Nested `if outer:` / `if inner:` / `return 1` -> Enter already outdents
    // to `if inner:`'s column; typing `else:` stays aligned with `if inner:`
    // instead of jumping out to `if outer:` (#1067 review).
    let mut nested = editor_with("");
    nested.lang = Some(LangKind::Python);
    type_text(
        &mut nested,
        "def f():\nif outer:\nif inner:\nreturn 1\nelse:\nreturn 2",
    );
    assert_eq!(
        nested.lines,
        vec![
            "def f():",
            "    if outer:",
            "        if inner:",
            "            return 1",
            "        else:",
            "            return 2",
        ]
    );

    // Inside an unclosed triple-quoted string (even without background
    // highlights computed), typing `else:` never strips indentation (#1067 review).
    let mut s = editor_with("msg = \"\"\"if ready:\n    else");
    s.lang = Some(LangKind::Python);
    s.cursor_row = 1;
    s.cursor_col = s.line_char_len(1);
    s.insert_char(':');
    assert_eq!(s.lines[1], "    else:");

    // Earlier fake `if` lines inside a closed triple-quoted string are ignored
    // when searching for the enclosing opener (#1067 review).
    let mut fake = editor_with(
        "if active:\n    if ready:\n        text = \"\"\"start\nif demo:\n        end\"\"\"\n        else",
    );
    fake.lang = Some(LangKind::Python);
    fake.cursor_row = 5;
    fake.cursor_col = fake.line_char_len(5);
    fake.insert_char(':');
    assert_eq!(fake.lines[5], "    else:");

    // A multi-line `if (\n    ready\n):` header does not hide its `if` opener
    // behind the closing `):` line when dedenting `else:` (#1067 review).
    let mut ml = editor_with("if (\n    ready\n):\n    work()\n    else");
    ml.lang = Some(LangKind::Python);
    ml.cursor_row = 4;
    ml.cursor_col = ml.line_char_len(4);
    ml.insert_char(':');
    assert_eq!(ml.lines[4], "else:");
}

/// #1067: a Python header continued with a trailing `\\` still opens its
/// suite on Enter after its colon, and a bracketed header of any length
/// resolves to its opener, both for Enter's indent and for the clause that
/// `:` dedents. The colon line alone starts with no block keyword and
/// closes no bracket, and the opener sat past a 50-line look-back.
#[test]
fn python_auto_indent_resolves_backslash_and_long_headers() {
    let enter_at_end = |text: &str| {
        let mut e = editor_with(text);
        e.lang = Some(LangKind::Python);
        e.cursor_row = e.lines.len() - 1;
        e.cursor_col = e.line_char_len(e.cursor_row);
        e.insert_newline();
        e
    };

    let e = enter_at_end("if ready and \\\nenabled:");
    assert_eq!(e.lines[2], "    ", "a `\\` continued `if` opens its suite");

    let e = enter_at_end("while (ready and\n       busy) and \\\n      enabled:");
    assert_eq!(
        e.lines[3], "          ",
        "brackets and `\\` continuations chain back to the `while`"
    );

    let e = enter_at_end("total = 1 + \\\n    other[1:");
    assert_eq!(
        e.lines[2], "    ",
        "a colon that opens no suite still keeps the line's indent"
    );

    let params: String = (0..60).map(|i| format!("    a{i},\n")).collect();
    let e = enter_at_end(&format!("def f(\n{params}):"));
    assert_eq!(
        e.lines.last().map(String::as_str),
        Some("    "),
        "a 60-line signature still indents its body"
    );

    let conds: String = (0..60).map(|i| format!("    a{i} and\n")).collect();
    let mut e = editor_with(&format!("if (\n{conds}    done\n):\n    work()\n    else"));
    e.lang = Some(LangKind::Python);
    e.cursor_row = e.lines.len() - 1;
    e.cursor_col = e.line_char_len(e.cursor_row);
    e.insert_char(':');
    assert_eq!(
        e.lines[e.cursor_row], "else:",
        "`else:` after a 60-line `if (` header aligns with the `if`"
    );
}

/// #1067: a keyword ends where Python's identifiers do, so a letter such
/// as `é`, or a combining accent, after `pass` or `elif` makes the whole
/// word a name. Enter after `passé = 1` keeps the body's indent and the
/// colon of `elifé:` leaves it inside its `if`, while a real `pass`,
/// `return` and `elif` still dedent.
#[test]
fn python_keywords_end_at_unicode_identifier_boundaries() {
    let python = |text: &str| {
        let mut e = editor_with(text);
        e.lang = Some(LangKind::Python);
        e.cursor_row = e.lines.len() - 1;
        e.cursor_col = e.line_char_len(e.cursor_row);
        e
    };

    let mut e = python("def f():\n    passé = 1");
    e.insert_newline();
    assert_eq!(e.lines[2], "    ", "`passé` is a name, not `pass`");

    let mut e = python("def f():\n    pass\u{301} = 1");
    e.insert_newline();
    assert_eq!(e.lines[2], "    ", "a combining accent continues the name");

    let mut e = python("def f():\n    pass");
    e.insert_newline();
    assert_eq!(e.lines[2], "", "a real `pass` still ends the body");

    let mut e = python("def f():\n    return 1");
    e.insert_newline();
    assert_eq!(e.lines[2], "", "a real `return` still ends the body");

    let mut e = python("if enabled:\n    elifé");
    e.insert_char(':');
    assert_eq!(e.lines[1], "    elifé:", "`elifé` is a name, not `elif`");

    let mut e = python("if enabled:\n    work()\n    elif ready");
    e.insert_char(':');
    assert_eq!(e.lines[2], "elif ready:", "a real `elif` still dedents");
}

/// #1067: a header whose triple-quoted string closes on the colon's own
/// line is read from where that string closes, and resolves back to the
/// `if` that opened it, so Enter after its colon indents the body. A caret
/// still inside the string keeps the line's indentation.
#[test]
fn python_enter_after_a_header_closing_a_multiline_string_indents() {
    let enter_at = |text: &str, col: Option<usize>| {
        let mut e = editor_with(text);
        e.lang = Some(LangKind::Python);
        e.cursor_row = e.lines.len() - 1;
        e.cursor_col = col.unwrap_or_else(|| e.line_char_len(e.cursor_row));
        e.insert_newline();
        e
    };

    let e = enter_at("if value == \"\"\"expected\ndata\"\"\":", None);
    assert_eq!(e.lines[2], "    ", "the string closed before the colon");

    let e = enter_at("if check(value, \"\"\"expected\ndata\"\"\"):", None);
    assert_eq!(e.lines[2], "    ", "a bracket after the string's close");

    let e = enter_at(
        "if check(value, \"\"\"expected\ndata\"\"\", (1,\n    2)):",
        None,
    );
    assert_eq!(
        e.lines[3], "        ",
        "brackets opened after the string's close resolve to the `if`"
    );

    let e = enter_at("if value == \"\"\"expected\n    data\"\"\":", Some(6));
    assert_eq!(
        e.lines[1..],
        ["    da", "    ta\"\"\":"],
        "a caret still inside the string keeps the indentation"
    );

    let e = enter_at("if value == \"\"\"expected\ndata\"\"\" + \"\"\"more:", None);
    assert_eq!(
        e.lines[2], "",
        "a caret inside a string opened after the close"
    );
}

/// #1309: YAML Enter indents after mapping keys, block scalars, flow openers,
/// anchored/tagged keys, and list items, while keeping indent after plain/aliased values.
#[test]
fn yaml_enter_indent_mappings_anchors_tags_lists_and_plain_values() {
    for (line, want) in [
        ("services:", "  "),
        ("  web:  # the app", "    "),
        ("run: |", "  "),
        ("  script: >-", "    "),
        ("\"quoted key\":", "  "),
        ("args: [", "  "),
        (".defaults: &defaults", "  "),
        ("x-common: &common  # shared", "  "),
        ("  data: !!map", "    "),
        ("base: &a !!map", "  "),
        ("script: &steps |", "  "),
        ("- step: &s", "    "),
        ("  - name: x", "    "),
        ("- name:", "    "),
        ("  - run: |", "      "),
        ("image: &img python:3.12", ""),
        ("  port: !!int 80", "  "),
        ("<<: *defaults", ""),
        ("name: a&b", ""),
        ("image: nginx", ""),
        ("  ports:  [80]", "  "),
        ("  - \"80:80\"", "  "),
        ("- plain item", ""),
        ("url: http://x.io/a", ""),
        ("  note: 'ends with a colon:'", "  "),
        ("# todo:", ""),
        ("cmd: echo hi # really:", ""),
    ] {
        assert_eq!(yaml_enter(line), want, "{line:?}");
    }
}

/// Enter at byte-and-char column `col` of row `row` in `text`; returns
/// the lines and the caret.
fn enter_in(lang: LangKind, text: &str, row: usize, col: usize) -> (Vec<String>, (usize, usize)) {
    let mut e = editor_with(text);
    e.lang = Some(lang);
    e.cursor_row = row;
    e.cursor_col = col;
    e.insert_newline();
    (e.lines.clone(), (e.cursor_row, e.cursor_col))
}

/// Enter at the end of a one-line Markdown buffer; returns the new line
/// and checks the caret ends it.
fn md_enter(line: &str) -> String {
    let (lines, caret) = enter_in(LangKind::Markdown, line, 0, line.chars().count());
    assert_eq!(lines.len(), 2, "one new line for {line:?}: {lines:?}");
    assert_eq!(lines[0], line);
    assert_eq!(caret, (1, lines[1].chars().count()), "{line:?}");
    lines[1].clone()
}

/// #1495: Markdown Enter continues bullets, ordered lists, tasks, and quotes,
/// splits mid-item, undoes in one step, and clears an empty marker to end the list.
#[test]
fn markdown_enter_continues_or_ends_lists_tasks_and_quotes() {
    for (line, want) in [
        ("- first", "- "),
        ("* a", "* "),
        ("  + nested", "  + "),
        ("1. one", "2. "),
        ("9) nine", "10) "),
        ("3.  wide gap", "4.  "),
        ("- [x] done", "- [ ] "),
        ("- [ ] todo", "- [ ] "),
        ("> quoted", "> "),
        ("> - in a quote", "> - "),
        ("- caf\u{e9}", "- "),
    ] {
        assert_eq!(md_enter(line), want, "{line:?}");
    }
    let (lines, caret) = enter_in(LangKind::Markdown, "- foo bar", 0, 5);
    assert_eq!(
        (line_strs(&lines).as_slice(), caret),
        (["- foo", "- bar"].as_slice(), (1, 2))
    );

    let mut e = editor_with("- first");
    e.lang = Some(LangKind::Markdown);
    e.cursor_col = 7;
    e.insert_newline();
    assert!(e.undo() && e.lines == ["- first"]);

    for empty in ["- ", "3. ", "- [ ] ", "- [ ]", "> ", ">"] {
        let (lines, caret) = enter_in(LangKind::Markdown, empty, 0, empty.len());
        assert_eq!(
            (line_strs(&lines).as_slice(), caret),
            ([""].as_slice(), (0, 0)),
            "{empty:?}"
        );
    }
    let (lines, caret) = enter_in(LangKind::Markdown, "- a\n- ", 1, 2);
    assert_eq!(
        (line_strs(&lines).as_slice(), caret),
        (["- a", ""].as_slice(), (1, 0))
    );
}

/// #1495 negatives: non-list lines, carets before markers, fenced code blocks
/// (with fence-kind and fence-length matching), and non-Markdown files keep plain Enter.
#[test]
fn markdown_enter_leaves_other_lines_fences_and_other_langs_alone() {
    for line in [
        "plain",
        "**bold**",
        "---",
        "* * *",
        "1.5 apples",
        "-dash",
        "#1 fan",
    ] {
        assert_eq!(md_enter(line), "", "{line:?}");
    }
    assert_eq!(enter_in(LangKind::Markdown, "- a", 0, 0).0, ["", "- a"]);
    assert_eq!(
        enter_in(LangKind::Markdown, "```\n- a", 1, 3).0,
        ["```", "- a", ""]
    );
    assert_eq!(
        enter_in(LangKind::Markdown, "```\nx\n```\n- a", 3, 3).0[4],
        "- "
    );
    assert_eq!(
        enter_in(LangKind::Markdown, "```\n~~~\n- a", 2, 3).0,
        ["```", "~~~", "- a", ""]
    );
    assert_eq!(
        enter_in(LangKind::Markdown, "````\n```\n- a", 2, 3).0,
        ["````", "```", "- a", ""]
    );
    assert_eq!(
        enter_in(LangKind::Markdown, "```rust\nx\n````\n- a", 3, 3).0[4],
        "- "
    );
    assert_eq!(enter_in(LangKind::Rust, "- a", 0, 3).0, ["- a", ""]);
}

/// Tab indent and Shift+Tab dedent align to tab stops, strip leading tabs,
/// skip empty lines in block indents, adjust selection endpoints, and undo atomically.
#[test]
fn indent_and_dedent_single_line_tab_stops_selections_and_undo() {
    for (init, col, want, want_col) in [
        ("        pass", 8, "    pass", 4),
        ("      x = 1", 6, "    x = 1", 4),
        ("   y", 3, "y", 0),
        ("x", 1, "x", 1),
        ("\tpass", 1, "pass", 0),
    ] {
        let mut e = editor_with(init);
        e.lang = Some(LangKind::Python);
        e.cursor_col = col;
        e.dedent_lines();
        assert_eq!(
            (e.lines[0].as_str(), e.cursor_col),
            (want, want_col),
            "{init:?}"
        );
    }

    // Dedent multi-line selection & single-step undo.
    let mut dsel = editor_with("    a\n    b\n    c");
    dsel.lang = Some(LangKind::Python);
    (dsel.cursor_row, dsel.cursor_col) = (2, 5);
    dsel.selection = Some(EditorSelection {
        anchor: (0, 4),
        head: (2, 5),
    });
    dsel.dedent_lines();
    assert_eq!(dsel.lines, ["a", "b", "c"]);
    assert_eq!(
        dsel.selection,
        Some(EditorSelection {
            anchor: (0, 0),
            head: (2, 1)
        })
    );
    assert!(dsel.undo() && dsel.lines == ["    a", "    b", "    c"]);

    // Indent multi-line selection adjusts endpoints and leaves blank lines untouched.
    let mut isel = editor_with("a\n\nb");
    isel.lang = Some(LangKind::Python);
    isel.selection = Some(EditorSelection {
        anchor: (0, 0),
        head: (2, 1),
    });
    isel.indent_lines();
    assert_eq!(isel.lines, ["    a", "", "    b"]);
    assert_eq!(
        isel.selection,
        Some(EditorSelection {
            anchor: (0, 4),
            head: (2, 5)
        })
    );

    // Tab at cursor pads to next tab stop.
    let mut tab = editor_with("ab");
    tab.lang = Some(LangKind::Python);
    tab.cursor_col = 2;
    tab.indent_at_cursor();
    assert_eq!((tab.lines[0].as_str(), tab.cursor_col), ("ab  ", 4));
}

/// #694, #1707: undo history bounds total bytes (keeping `UNDO_MIN_STEPS` newest
/// steps on huge buffers and full count on tiny buffers) and packs each snapshot
/// near its raw text byte size.
#[test]
fn undo_history_byte_budget_and_packed_step_size() {
    let big = vec!["x".repeat(255); 1024].join("\n");
    let mut e = editor_with(&big);
    for i in 0..40 {
        e.push_undo(EditKind::Paste);
        e.lines[0] = format!("edit {i}");
    }
    assert_eq!(e.undo_stack.len(), UNDO_MIN_STEPS);
    assert!(e.undo() && e.lines[0] == "edit 38");

    let mut small = editor_with("a");
    for _ in 0..40 {
        small.push_undo(EditKind::Paste);
    }
    assert_eq!(small.undo_stack.len(), 40);

    // Packed snapshot overhead stays within ~8 bytes per line.
    let text: String = (0..1000).map(|i| format!("line {i}\n")).collect();
    let mut packed = editor_with(&text);
    packed.push_undo(EditKind::Paste);
    let held = packed.undo_stack[0].bytes;
    let text_bytes: usize = packed.lines.iter().map(|l| l.len() + 1).sum();
    assert!(
        held <= text_bytes + 8 * packed.lines.len(),
        "{held} vs {text_bytes}"
    );
    packed.lines[0] = String::from("changed");
    assert!(packed.undo() && packed.lines == text.lines().collect::<Vec<_>>());
}

/// Redo reapplies undone edits, no-ops when empty, clears on a fresh edit
/// branch, and both undo and redo bump `edit_seq`.
#[test]
fn redo_stack_noop_branch_discard_and_edit_seq_bumps() {
    let mut e = editor_with("");
    assert!(!e.redo());
    e.insert_char('a');
    e.insert_char('b');
    let after_edit = e.edit_seq;
    assert!(e.undo() && e.lines == [""] && e.edit_seq > after_edit);
    let after_undo = e.edit_seq;
    assert!(e.redo() && e.lines == ["ab"] && e.cursor_col == 2 && e.edit_seq > after_undo);
    assert!(e.undo());
    e.insert_char('z');
    assert!(!e.redo() && e.lines == ["z"]);
}

/// "Reopen with Encoding" swaps the whole buffer for a re-decode of the
/// file on disk, like every other whole-buffer replacement — and like
/// them it must clear BOTH history stacks: a redo popped after the swap
/// used to reinstate the entire buffer as decoded under the OLD
/// encoding (plus its dirty flag), silently discarding the re-decode.
#[test]
fn reopening_with_an_encoding_clears_both_history_stacks() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("enc.txt");
    std::fs::write(&path, [0xC2_u8, 0xA2, b'\n']).unwrap();
    let mut e = Editor::new();
    e.open(&path).unwrap();
    assert_eq!(e.lines, ["\u{a2}"]);
    e.insert_char('x');
    assert!(e.undo());
    e.reopen_with_encoding(encoding_rs::WINDOWS_1252).unwrap();
    assert_eq!(e.lines, ["\u{c2}\u{a2}"]);
    assert!(!e.redo() && !e.undo());
    assert_eq!(e.lines, ["\u{c2}\u{a2}"]);
}

/// #909: Ctrl+Backspace / Ctrl+Delete delete words and gaps, stay on line or
/// join at edges, keep combining accents attached, undo in one step, and delete
/// only the selection when one is active.
#[test]
fn delete_word_left_right_combining_accents_line_joins_and_selection() {
    let mut e = editor_with("alpha beta.gamma  ");
    e.cursor_col = 18;
    e.delete_word_left();
    assert_eq!((e.lines[0].as_str(), e.cursor_col), ("alpha beta.", 11));
    e.delete_word_left();
    assert_eq!((e.lines[0].as_str(), e.cursor_col), ("alpha ", 6));
    e.delete_word_left();
    assert_eq!((e.lines[0].as_str(), e.cursor_col), ("", 0));
    assert!(e.undo() && e.lines[0] == "alpha ");

    // Combining accents stay attached for motion and left/right word deletes.
    let mut comb = editor_with("e\u{301}x yz");
    comb.move_word_right();
    assert_eq!(comb.cursor_col, 3);
    comb.delete_word_left();
    assert_eq!((comb.lines[0].as_str(), comb.cursor_col), (" yz", 0));
    assert!(comb.undo());
    comb.cursor_col = 0;
    comb.delete_word_right();
    assert_eq!(comb.lines[0], " yz");

    let mut comb_l = editor_with("ab e\u{301}");
    comb_l.cursor_col = 5;
    comb_l.move_word_left();
    assert_eq!(comb_l.cursor_col, 3);

    for word in ["e\u{301}x", "\u{e9}x"] {
        let mut w = editor_with(word);
        w.delete_word_right();
        assert_eq!(w.lines[0], "", "{word:?}");
    }

    // Line-edge joins and staying on line after accented word.
    let mut bol = editor_with("one two\nthree");
    (bol.cursor_row, bol.cursor_col) = (1, 0);
    bol.delete_word_left();
    assert_eq!(
        (
            line_strs(&bol.lines).as_slice(),
            bol.cursor_row,
            bol.cursor_col
        ),
        (["one twothree"].as_slice(), 0, 7)
    );

    let mut acc = editor_with("x\n  cafe\u{301}");
    (acc.cursor_row, acc.cursor_col) = (1, 7);
    acc.delete_word_left();
    assert_eq!((acc.lines[1].as_str(), acc.cursor_col), ("  ", 2));
    acc.delete_word_left();
    assert_eq!(
        (
            line_strs(&acc.lines).as_slice(),
            acc.cursor_row,
            acc.cursor_col
        ),
        (["x", ""].as_slice(), 1, 0)
    );

    let mut dr = editor_with("alpha  beta gamma\nnext");
    dr.cursor_col = 5;
    dr.delete_word_right();
    assert_eq!((dr.lines[0].as_str(), dr.cursor_col), ("alpha gamma", 5));
    dr.cursor_col = 11;
    dr.delete_word_right();
    assert_eq!(dr.lines, ["alpha gammanext"]);
    dr.cursor_col = 1;
    dr.delete_word_right();
    assert_eq!(dr.lines[0], "a gammanext");

    // With selection active, word deletes remove only the selection.
    let mut sel = editor_with("alpha beta");
    sel.selection = Some(EditorSelection {
        anchor: (0, 1),
        head: (0, 3),
    });
    sel.cursor_col = 3;
    sel.delete_word_left();
    assert_eq!((sel.lines[0].as_str(), sel.cursor_col), ("aha beta", 1));
    sel.selection = Some(EditorSelection {
        anchor: (0, 4),
        head: (0, 5),
    });
    sel.cursor_col = 5;
    sel.delete_word_right();
    assert_eq!(sel.lines[0], "aha eta");
}

/// `buffer_pos_at` maps text cells accurately across vertical/horizontal scroll,
/// non-zero pane origin, EOL clamping, and returns None for gutter or out-of-bounds.
#[test]
fn buffer_pos_at_mapping_scrolls_offset_bounds_and_clamp() {
    let mut e = editor_with("fn main() {}\nlet x = 1;");
    e.last_inner = Rect::new(0, 0, 80, 25);
    e.last_gutter_width = 2;
    assert_eq!(
        (
            e.buffer_pos_at(3, 0),
            e.buffer_pos_at(6, 0),
            e.buffer_pos_at(3, 1)
        ),
        (Some((0, 0)), Some((0, 3)), Some((1, 0)))
    );
    assert_eq!(
        (
            e.buffer_pos_at(0, 0),
            e.buffer_pos_at(2, 0),
            e.buffer_pos_at(40, 0)
        ),
        (None, None, Some((0, 12)))
    );

    let mut v = editor_with("a\nbb\nccc\ndddd\neeeee");
    v.last_inner = Rect::new(0, 0, 80, 25);
    v.last_gutter_width = 2;
    v.scroll = 2;
    assert_eq!(v.buffer_pos_at(3, 0), Some((2, 0)));

    let mut h = editor_with("abcdefghijklmnop");
    h.last_inner = Rect::new(0, 0, 80, 25);
    h.last_gutter_width = 2;
    h.scroll_col = 5;
    assert_eq!(
        (h.buffer_pos_at(3, 0), h.buffer_pos_at(5, 0)),
        (Some((0, 5)), Some((0, 7)))
    );

    let mut off = editor_with("one\ntwo");
    off.last_inner = Rect::new(10, 4, 40, 4);
    off.last_gutter_width = 3;
    assert_eq!(
        (
            off.buffer_pos_at(14, 4),
            off.buffer_pos_at(16, 4),
            off.buffer_pos_at(13, 4)
        ),
        (Some((0, 0)), Some((0, 2)), None)
    );
    assert_eq!(
        (
            off.buffer_pos_at(14, 3),
            off.buffer_pos_at(14, 8),
            off.buffer_pos_at(14, 6)
        ),
        (None, None, None)
    );
}

/// `word_at` finds identifier ranges including underscores and digits, and
/// returns None on spaces, punctuation, past EOL, or out-of-range rows.
#[test]
fn word_at_identifier_bounds_underscores_and_non_words() {
    let e = editor_with("fn main() {}\nlet foo_bar2 = 1");
    assert_eq!(e.word_at(0, 0), Some((0, 2)));
    assert_eq!(e.word_at(0, 1), Some((0, 2)));
    assert_eq!(e.word_at(0, 3), Some((3, 7)));
    assert_eq!(e.word_at(0, 6), Some((3, 7)));
    assert_eq!(
        (e.word_at(0, 2), e.word_at(0, 7), e.word_at(0, 99)),
        (None, None, None)
    );
    assert_eq!(
        (e.word_at(1, 4), e.word_at(1, 11)),
        (Some((4, 12)), Some((4, 12)))
    );
    assert_eq!(e.word_at(5, 0), None);
}

/// `page_down_one_screen` and `page_up_one_screen` step by viewport height,
/// clamp at BOF/EOF, and fall back sensibly when `last_inner` is zero-sized.
#[test]
fn page_down_and_up_viewport_steps_clamps_and_zero_rect_fallback() {
    let mut e = editor_with_lines(100);
    e.last_inner = Rect::new(0, 0, 80, 25);
    e.page_down_one_screen();
    assert_eq!((e.cursor_row, e.scroll), (25, 25));
    e.page_down_one_screen();
    assert_eq!((e.cursor_row, e.scroll), (50, 50));
    e.page_up_one_screen();
    assert_eq!((e.cursor_row, e.scroll), (25, 25));

    let mut eof = editor_with_lines(30);
    eof.last_inner = Rect::new(0, 0, 80, 25);
    (eof.scroll, eof.cursor_row) = (4, 28);
    eof.page_down_one_screen();
    assert_eq!((eof.cursor_row, eof.scroll), (29, 29));

    let mut bof = editor_with_lines(50);
    bof.last_inner = Rect::new(0, 0, 80, 25);
    (bof.scroll, bof.cursor_row) = (5, 5);
    bof.page_up_one_screen();
    assert_eq!((bof.cursor_row, bof.scroll), (0, 0));

    let mut zero = editor_with_lines(100);
    zero.page_down_one_screen();
    assert!(zero.cursor_row > 0);
}

fn editor_with_lines(n: usize) -> Editor {
    let mut e = Editor::new();
    e.lines = (0..n).map(|i| format!("line {i}")).collect();
    e
}

/// `move_word_right` and `move_word_left` step across words, whitespace,
/// punctuation, underscores, and line breaks, and no-op at BOF/EOF.
#[test]
fn move_word_right_and_left_boundaries_punctuation_underscore_and_lines() {
    let mut e = editor_with("hello   world!!!end");
    e.move_word_right();
    assert_eq!(e.cursor_col, 5);
    e.move_word_right();
    assert_eq!(e.cursor_col, 13);
    e.move_word_right();
    assert_eq!(e.cursor_col, 19);
    e.move_word_right();
    assert_eq!(e.cursor_col, 19, "EOF noop");
    e.move_word_left();
    assert_eq!(e.cursor_col, 16);
    e.move_word_left();
    assert_eq!(e.cursor_col, 8);
    e.move_word_left();
    assert_eq!(e.cursor_col, 0);
    e.move_word_left();
    assert_eq!(e.cursor_col, 0, "BOF noop");

    let mut us = editor_with("snake_case rest");
    us.move_word_right();
    assert_eq!(us.cursor_col, 10);

    let mut ml = editor_with("foo bar\n  baz");
    ml.cursor_col = 7;
    ml.move_word_right();
    assert_eq!((ml.cursor_row, ml.cursor_col), (1, 5));
    (ml.cursor_row, ml.cursor_col) = (1, 0);
    ml.move_word_left();
    assert_eq!((ml.cursor_row, ml.cursor_col), (0, 4));
}

/// `duplicate_lines_down` and `duplicate_lines_up` duplicate single lines
/// (including row 0) and multi-line selections, track cursor/selection, and undo atomically.
#[test]
fn duplicate_lines_up_and_down_single_multiline_row0_and_undo() {
    let mut e = editor_with("alpha\nbeta\ngamma");
    (e.cursor_row, e.cursor_col) = (1, 2);
    e.duplicate_lines_down();
    assert_eq!(
        (
            line_strs(&e.lines).as_slice(),
            e.cursor_row,
            e.cursor_col,
            e.dirty
        ),
        (["alpha", "beta", "beta", "gamma"].as_slice(), 2, 2, true)
    );
    assert!(
        e.undo() && e.lines == ["alpha", "beta", "gamma"] && (e.cursor_row, e.cursor_col) == (1, 2)
    );

    e.cursor_col = 3;
    e.duplicate_lines_up();
    assert_eq!(
        (line_strs(&e.lines).as_slice(), e.cursor_row, e.cursor_col),
        (["alpha", "beta", "beta", "gamma"].as_slice(), 1, 3)
    );

    let mut top = editor_with("alpha\nbeta");
    top.cursor_col = 4;
    top.duplicate_lines_up();
    assert_eq!(
        (
            line_strs(&top.lines).as_slice(),
            top.cursor_row,
            top.cursor_col
        ),
        (["alpha", "alpha", "beta"].as_slice(), 0, 4)
    );

    let mut md = editor_with("a\nb\nc\nd");
    (md.cursor_row, md.cursor_col) = (2, 1);
    md.selection = Some(EditorSelection {
        anchor: (1, 0),
        head: (2, 1),
    });
    md.duplicate_lines_down();
    assert_eq!(
        (
            line_strs(&md.lines).as_slice(),
            md.cursor_row,
            md.cursor_col
        ),
        (["a", "b", "c", "b", "c", "d"].as_slice(), 4, 1)
    );
    assert_eq!(
        md.selection,
        Some(EditorSelection {
            anchor: (3, 0),
            head: (4, 1)
        })
    );

    let mut mu = editor_with("a\nb\nc\nd");
    (mu.cursor_row, mu.cursor_col) = (2, 0);
    mu.selection = Some(EditorSelection {
        anchor: (1, 0),
        head: (2, 1),
    });
    mu.duplicate_lines_up();
    assert_eq!(
        (
            line_strs(&mu.lines).as_slice(),
            mu.cursor_row,
            mu.cursor_col
        ),
        (["a", "b", "c", "b", "c", "d"].as_slice(), 2, 0)
    );
}

/// `goto_top`, `goto_bottom`, `goto_line` (1-based clamped), and selection-preserving
/// `cursor_top` / `cursor_bottom`.
#[test]
fn goto_top_bottom_line_and_selection_preserving_cursor_jumps() {
    let mut e = editor_with("alpha\nbeta\ngamma");
    e.goto_bottom();
    assert_eq!((e.cursor_row, e.cursor_col), (2, 0));
    e.goto_top();
    assert_eq!((e.cursor_row, e.cursor_col), (0, 0));
    e.goto_line(2);
    assert_eq!((e.cursor_row, e.cursor_col), (1, 0));
    e.goto_line(999);
    assert_eq!((e.cursor_row, e.cursor_col), (2, 0));
    e.goto_line(0);
    assert_eq!((e.cursor_row, e.cursor_col), (0, 0));

    (e.cursor_row, e.cursor_col) = (1, 2);
    e.start_selection_at_cursor();
    e.cursor_bottom();
    e.extend_selection_to_cursor();
    assert_eq!(
        (e.cursor_row, e.cursor_col, e.selection_text().as_str()),
        (2, 5, "ta\ngamma")
    );
    e.cursor_top();
    e.extend_selection_to_cursor();
    assert_eq!(e.selection_text(), "alpha\nbe");
}

/// `yank_lines`, `delete_lines` (single, clamped, full-buffer empty line, undo),
/// `kill_to_bol`, and `kill_to_eol` (active and edge no-ops).
#[test]
fn yank_delete_lines_and_kill_to_bol_eol() {
    let mut y = editor_with("alpha\nbeta\ngamma\ndelta");
    y.cursor_row = 1;
    assert_eq!(y.yank_lines(1), "beta\n");
    assert_eq!(y.yank_lines(3), "beta\ngamma\ndelta\n");
    assert_eq!(y.lines.len(), 4);

    let mut d = editor_with("alpha\nbeta\ngamma");
    d.cursor_row = 1;
    assert_eq!(d.delete_lines(1), "beta\n");
    assert_eq!(
        (line_strs(&d.lines).as_slice(), d.cursor_row, d.cursor_col),
        (["alpha", "gamma"].as_slice(), 1, 0)
    );
    assert!(
        d.undo() && d.lines == ["alpha", "beta", "gamma"] && (d.cursor_row, d.cursor_col) == (1, 0)
    );
    assert_eq!(d.delete_lines(99), "beta\ngamma\n");
    assert_eq!(
        (line_strs(&d.lines).as_slice(), d.cursor_row, d.cursor_col),
        (["alpha"].as_slice(), 0, 0)
    );
    d.delete_lines(2);
    assert_eq!(
        (line_strs(&d.lines).as_slice(), d.cursor_row, d.cursor_col),
        ([""].as_slice(), 0, 0)
    );

    let mut k = editor_with("hello world\nnext");
    k.cursor_col = 0;
    assert_eq!(k.kill_to_bol(), "");
    k.cursor_col = 6;
    assert_eq!(k.kill_to_bol(), "hello ");
    assert_eq!(
        (line_strs(&k.lines).as_slice(), k.cursor_col),
        (["world", "next"].as_slice(), 0)
    );
    k.cursor_col = 5;
    assert_eq!(k.kill_to_eol(), "");
    k.cursor_col = 2;
    assert_eq!(k.kill_to_eol(), "rld");
    assert_eq!(
        (line_strs(&k.lines).as_slice(), k.cursor_col),
        (["wo", "next"].as_slice(), 2)
    );
}

/// `open_line_below` and `open_line_above` insert blank lines inheriting current indentation.
#[test]
fn open_line_below_and_above_with_indent_inheritance() {
    let mut b = editor_with("alpha\nbeta");
    b.cursor_col = 3;
    b.open_line_below();
    assert_eq!(
        (line_strs(&b.lines).as_slice(), b.cursor_row, b.cursor_col),
        (["alpha", "", "beta"].as_slice(), 1, 0)
    );

    let mut bi = editor_with("    alpha\nbeta");
    bi.cursor_col = 6;
    bi.open_line_below();
    assert_eq!(
        (
            line_strs(&bi.lines).as_slice(),
            bi.cursor_row,
            bi.cursor_col
        ),
        (["    alpha", "    ", "beta"].as_slice(), 1, 4)
    );

    let mut a = editor_with("alpha\nbeta");
    (a.cursor_row, a.cursor_col) = (1, 2);
    a.open_line_above();
    assert_eq!(
        (line_strs(&a.lines).as_slice(), a.cursor_row, a.cursor_col),
        (["alpha", "", "beta"].as_slice(), 1, 0)
    );

    let mut ai = editor_with("alpha\n        beta");
    (ai.cursor_row, ai.cursor_col) = (1, 10);
    ai.open_line_above();
    assert_eq!(
        (
            line_strs(&ai.lines).as_slice(),
            ai.cursor_row,
            ai.cursor_col
        ),
        (["alpha", "        ", "        beta"].as_slice(), 1, 8)
    );
}

/// #987: line-boundary left/right/up cursor moves, hard `home_line`/`end_line`,
/// and smart `home_key` toggling first non-whitespace vs col 0 (including Shift+Home).
#[test]
fn basic_line_boundary_moves_and_smart_home_end() {
    let mut m = editor_with("ab\nlongline");
    (m.cursor_row, m.cursor_col) = (1, 0);
    m.move_left();
    assert_eq!((m.cursor_row, m.cursor_col), (0, 2));
    m.move_right();
    assert_eq!((m.cursor_row, m.cursor_col), (1, 0));
    m.cursor_col = 7;
    m.move_up();
    assert_eq!((m.cursor_row, m.cursor_col), (0, 2));

    let mut he = editor_with("hello world");
    he.cursor_col = 5;
    he.home_line();
    assert_eq!(he.cursor_col, 0);
    he.end_line();
    assert_eq!(he.cursor_col, 11);

    let mut h = editor_with("    x = 1\ny = 2\n   \n");
    h.cursor_col = 9;
    h.home_key();
    assert_eq!(h.cursor_col, 4);
    h.home_key();
    assert_eq!(h.cursor_col, 0);
    h.home_key();
    assert_eq!(h.cursor_col, 4);
    h.cursor_col = 2;
    h.home_key();
    assert_eq!(h.cursor_col, 4);
    (h.cursor_row, h.cursor_col) = (1, 5);
    h.home_key();
    assert_eq!(h.cursor_col, 0);
    (h.cursor_row, h.cursor_col) = (2, 3);
    h.home_key();
    assert_eq!(h.cursor_col, 0);
    h.home_key();
    assert_eq!(h.cursor_col, 3);
    (h.cursor_row, h.cursor_col) = (0, 9);
    h.start_selection_at_cursor();
    h.home_key();
    h.extend_selection_to_cursor();
    assert_eq!(h.selection_text(), "x = 1");
    h.home_line();
    assert_eq!(h.cursor_col, 0);
}

/// The issue's paragraph, `Notes: word0 … word59`, wrapped in a 60-column
/// pane, with its wrap rows as `(start, end)` columns.
fn wrapped_paragraph(wrap: bool) -> (Editor, Vec<(usize, usize)>) {
    let words: Vec<String> = (0..60).map(|i| format!("word{i}")).collect();
    let mut e = editor_with(&format!("Notes: {}", words.join(" ")));
    e.wrap_override = Some(wrap);
    render_at(&mut e, 60, 20);
    let segs = e.line_segments(0, e.visible_text_width().max(1));
    assert!(segs.len() >= 4, "the paragraph wraps: {segs:?}");
    (e, segs)
}

/// #1569: with wrap on, End/Home stop at visual row boundaries first then line
/// ends; `home_walks_rows` walks back row-by-row ending at indentation stops;
/// outer rows and wrap-off go directly to line ends.
#[test]
fn wrapped_home_and_end_stop_at_row_edges_walk_rows_and_respect_indent() {
    let (mut e, segs) = wrapped_paragraph(true);
    let len = e.line_char_len(0);
    // End stops at row 2 end first, then whole-line end.
    e.cursor_col = segs[1].0;
    e.end_key();
    assert_eq!(
        (e.cursor_col, e.lines[0].chars().nth(e.cursor_col)),
        (segs[1].1 - 1, Some(' '))
    );
    assert_eq!(
        e.segment_index_of_col(0, e.cursor_col, e.visible_text_width()),
        1
    );
    e.end_key();
    assert_eq!(e.cursor_col, len);
    e.end_key();
    assert_eq!(e.cursor_col, len);

    // Home stops at row 3 start first, then col 0.
    e.cursor_col = segs[2].0 + 5;
    e.home_key();
    assert_eq!(e.cursor_col, segs[2].0);
    e.home_key();
    assert_eq!(e.cursor_col, 0);

    // Outer rows reach line ends in one press.
    e.cursor_col = segs.last().unwrap().0 + 1;
    e.end_key();
    assert_eq!(e.cursor_col, len);
    e.cursor_col = 3;
    e.home_key();
    assert_eq!(e.cursor_col, 0);

    // home_walks_rows walks back one row per press; off jumps straight to 0 from row start.
    e.home_walks_rows = true;
    e.cursor_col = segs[2].0 + 5;
    for want in [segs[2].0, segs[1].0, segs[0].0, 0] {
        e.home_key();
        assert_eq!(e.cursor_col, want);
    }

    // Indented walk ends at first non-blank, then col 0, then back.
    let mut ind = editor_with(&format!("    {}", "word ".repeat(40)));
    ind.wrap_override = Some(true);
    ind.home_walks_rows = true;
    render_at(&mut ind, 60, 20);
    let isegs = ind.line_segments(0, ind.visible_text_width().max(1));
    let (rstart, rend) = isegs[1];
    let chars: Vec<char> = ind.lines[0].chars().collect();
    let word = (rstart + 1..rend)
        .rfind(|&i| !chars[i].is_whitespace() && chars[i - 1].is_whitespace())
        .unwrap();
    ind.cursor_col = word + 2;
    for want in [rstart, isegs[0].0, 4, 0, 4] {
        ind.home_key();
        assert_eq!(ind.cursor_col, want);
    }

    // Negative: with wrap off, Home/End go straight to line ends.
    let (mut nowrap, nsegs) = wrapped_paragraph(false);
    nowrap.cursor_col = nsegs[1].0;
    nowrap.end_key();
    assert_eq!(nowrap.cursor_col, nowrap.line_char_len(0));
    nowrap.cursor_col = nsegs[2].0 + 5;
    nowrap.home_key();
    assert_eq!(nowrap.cursor_col, 0);
}

/// #1569: a wrapped row can begin on a combining mark (the row before
/// broke after the space it combines with); Home must not leave the caret
/// inside that cluster.
#[test]
fn home_in_a_wrapped_line_stays_on_a_grapheme_boundary() {
    let (probe, _) = wrapped_paragraph(true);
    let width = probe.visible_text_width();
    let text = format!("{} \u{301}{}", "x".repeat(width - 1), "y".repeat(width + 5));
    let mut e = editor_with(&text);
    e.wrap_override = Some(true);
    render_at(&mut e, 60, 20);
    let segs = e.line_segments(0, e.visible_text_width().max(1));
    assert_eq!(segs[1].0, width);
    e.cursor_col = width + 3;
    e.home_key();
    assert_eq!(e.cursor_col, width - 1);
}

/// #936: `open` splits lines, detects majority LF/CRLF (ties to LF, lone CR
/// counts toward CRLF), preserves CRLF on save, and keeps an LF file LF even
/// when one stray CRLF line was pasted in.
#[test]
fn open_line_splitting_and_line_ending_majority_detection_and_save() {
    for (sample, want) in [
        ("a\r\nb\r\nc\n", LineEnding::Crlf),
        ("a\r\nb\nc\n", LineEnding::Lf),
        ("a\r\nb\n", LineEnding::Lf),
        ("a\r\n", LineEnding::Crlf),
        ("no break", LineEnding::Lf),
        ("a\n\rb\r\nc", LineEnding::Crlf),
        ("a\rb\nc\n", LineEnding::Lf),
    ] {
        assert_eq!(LineEnding::detect(sample), want, "{sample:?}");
    }

    let mut lf = NamedTempFile::new().unwrap();
    write!(lf, "alpha\nbeta\ngamma").unwrap();
    let mut e = Editor::new();
    e.open(lf.path()).unwrap();
    assert_eq!(
        (
            line_strs(&e.lines).as_slice(),
            e.eol,
            e.cursor_row,
            e.cursor_col,
            e.dirty
        ),
        (
            ["alpha", "beta", "gamma"].as_slice(),
            LineEnding::Lf,
            0,
            0,
            false
        )
    );

    let mut crlf = NamedTempFile::new().unwrap();
    crlf.write_all(b"alpha\r\nbeta\r\n").unwrap();
    let mut c = Editor::new();
    c.open(crlf.path()).unwrap();
    assert_eq!(
        (c.eol, line_strs(&c.lines).as_slice()),
        (LineEnding::Crlf, ["alpha", "beta"].as_slice())
    );
    c.save_to_disk().unwrap();
    assert_eq!(std::fs::read(crlf.path()).unwrap(), b"alpha\r\nbeta\r\n");

    // #936: 1 stray CRLF in a 200-line LF file stays LF and saves cleanly.
    let mut lines: Vec<String> = (0..200).map(|i| format!("setting_{i} = {i}\n")).collect();
    lines[57] = "pasted_from_windows = True\r\n".into();
    let mut mixed = NamedTempFile::new().unwrap();
    mixed.write_all(lines.concat().as_bytes()).unwrap();
    let mut m = Editor::new();
    m.open(mixed.path()).unwrap();
    assert_eq!(m.eol, LineEnding::Lf);
    m.cursor_col = m.lines[0].chars().count();
    m.insert_char('0');
    m.save_to_disk().unwrap();
    let saved = std::fs::read_to_string(mixed.path()).unwrap();
    assert!(!saved.contains('\r'));
    let changed: Vec<usize> = saved
        .lines()
        .zip(lines.iter())
        .enumerate()
        .filter(|(_, (now, was))| *now != was.trim_end_matches(['\r', '\n']))
        .map(|(i, _)| i)
        .collect();
    assert_eq!(changed, [0]);
}

/// The issue's bytes: windows-1252 for "Grüße aus Köln\nCafé crème\n".
const LEGACY_1432: &[u8] = b"Gr\xfc\xdfe aus K\xf6ln\nCaf\xe9 cr\xe8me\n";

fn project_1432(editorconfig: Option<&str>, bytes: &[u8]) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    if let Some(ec) = editorconfig {
        std::fs::write(dir.path().join(".editorconfig"), ec).unwrap();
    }
    let file = dir.path().join("notes.txt");
    std::fs::write(&file, bytes).unwrap();
    (dir, file)
}

/// #1432: `.editorconfig` `charset` (latin1, utf-8-bom), BOM precedence,
/// fallback to UTF-8 on unmatched/invalid/absent charset, and workspace default
/// encoding precedence below `.editorconfig`.
#[test]
fn editorconfig_and_workspace_charset_precedence_bom_and_latin1() {
    let (_d1, f1) = project_1432(Some("root = true\n[*]\ncharset = latin1\n"), LEGACY_1432);
    let mut e = Editor::new();
    e.open(&f1).unwrap();
    assert_eq!(
        (
            e.lines[0].as_str(),
            e.lines[1].as_str(),
            e.encoding,
            e.decode_lossy
        ),
        (
            "Grüße aus Köln",
            "Café crème",
            encoding_rs::WINDOWS_1252,
            false
        )
    );
    e.save_to_disk().unwrap();
    assert_eq!(std::fs::read(&f1).unwrap(), LEGACY_1432);

    let (_d2, f2) = project_1432(Some("[*]\ncharset = latin1\n"), b"\x47\x72\xFC\x44\x65");
    let mut five = Editor::new();
    five.open(&f2).unwrap();
    assert_eq!(five.lines[0], "GrüDe");

    let (_d3, f3) = project_1432(Some("[*.txt]\ncharset = utf-8-bom\n"), b"");
    let mut bom = Editor::new();
    bom.open(&f3).unwrap();
    bom.insert_str("hi");
    bom.save_to_disk().unwrap();
    assert_eq!(std::fs::read(&f3).unwrap(), b"\xEF\xBB\xBFhi");

    // BOM wins over editorconfig charset.
    let mut bom_bytes = vec![0xEF, 0xBB, 0xBF];
    bom_bytes.extend_from_slice("Grüße\n".as_bytes());
    let (_d4, f4) = project_1432(Some("[*]\ncharset = latin1\n"), &bom_bytes);
    let mut bb = Editor::new();
    bb.open(&f4).unwrap();
    assert_eq!(
        (bb.lines[0].as_str(), bb.encoding, bb.bom),
        ("Grüße", encoding_rs::UTF_8, true)
    );

    // Unmatched, unknown, or missing editorconfig stays lossy UTF-8.
    for ec in [
        Some("[*.cs]\ncharset = latin1\n"),
        Some("[*]\ncharset = latin9000\n"),
        None,
    ] {
        let (_d, f) = project_1432(ec, LEGACY_1432);
        let mut u = Editor::new();
        u.open(&f).unwrap();
        assert_eq!(
            (u.encoding, u.decode_lossy, u.bom),
            (encoding_rs::UTF_8, true, false),
            "{ec:?}"
        );
    }

    // Workspace default applies when editorconfig is silent, and editorconfig overrides it.
    let (wdir, wf) = project_1432(None, LEGACY_1432);
    crate::file_encoding::set_workspace_default(
        wdir.path(),
        crate::file_encoding::parse("windows1252"),
    );
    let mut ws = Editor::new();
    ws.open(&wf).unwrap();
    assert_eq!(ws.lines[0], "Grüße aus Köln");
    std::fs::write(wdir.path().join(".editorconfig"), "[*]\ncharset = utf-8\n").unwrap();
    let mut ov = Editor::new();
    ov.open(&wf).unwrap();
    assert_eq!(ov.encoding, encoding_rs::UTF_8);
    crate::file_encoding::set_workspace_default(wdir.path(), None);
}

/// #1432: `reopen_with_encoding` decodes legacy bytes, persists per-file across
/// reopen (without affecting neighbours), and survives same-path `reload_if_clean`.
#[test]
fn reopen_with_encoding_decodes_remembers_per_file_and_survives_reload() {
    let mut tmp = NamedTempFile::new().unwrap();
    tmp.write_all(&[b'c', b'a', b'f', 0xE9]).unwrap();
    tmp.flush().unwrap();
    let mut e = Editor::new();
    e.open(tmp.path()).unwrap();
    assert_ne!(e.lines[0], "café");
    e.reopen_with_encoding(encoding_rs::WINDOWS_1252).unwrap();
    assert_eq!(
        (e.lines[0].as_str(), e.encoding),
        ("café", encoding_rs::WINDOWS_1252)
    );

    // Same-path reload keeps the chosen encoding and decodes new bytes with it.
    std::fs::write(tmp.path(), [b't', b'h', 0xE9]).unwrap();
    e.reload_if_clean().unwrap().unwrap();
    assert_eq!(
        (e.encoding, e.lines[0].as_str()),
        (encoding_rs::WINDOWS_1252, "thé")
    );

    // Remembered per-file Shift_JIS beats .editorconfig on reopen, leaving sibling untouched.
    let sjis: &[u8] = b"\x93\xfa\x96\x7b\x8c\xea\n";
    let (dir, file) = project_1432(Some("[*]\ncharset = latin1\n"), sjis);
    let other = dir.path().join("other.txt");
    std::fs::write(&other, sjis).unwrap();
    let mut s = Editor::new();
    s.open(&file).unwrap();
    s.reopen_with_encoding(encoding_rs::SHIFT_JIS).unwrap();
    assert_eq!(s.lines[0], "日本語");
    let mut again = Editor::new();
    again.open(&file).unwrap();
    assert_eq!(
        (again.encoding, again.lines[0].as_str()),
        (encoding_rs::SHIFT_JIS, "日本語")
    );
    let mut neighbour = Editor::new();
    neighbour.open(&other).unwrap();
    assert_eq!(neighbour.encoding, encoding_rs::WINDOWS_1252);
}

/// UTF-16LE round-trips open/edit/save/open with BOM intact, saving as UTF-16BE
/// always writes its BOM, and saving preserves an existing UTF-8 BOM.
#[test]
fn utf16_roundtrip_forced_bom_and_utf8_bom_preservation() {
    let le = NamedTempFile::new().unwrap();
    let mut le_bytes = vec![0xFF, 0xFE];
    for u in "hi\nthere\n".encode_utf16() {
        le_bytes.extend_from_slice(&u.to_le_bytes());
    }
    std::fs::write(le.path(), &le_bytes).unwrap();
    let mut e = Editor::new();
    e.open(le.path()).unwrap();
    assert_eq!(
        (e.encoding, line_strs(&e.lines).as_slice()),
        (encoding_rs::UTF_16LE, ["hi", "there"].as_slice())
    );
    e.cursor_col = 2;
    e.insert_char('!');
    e.save_to_disk().unwrap();
    assert_eq!(&std::fs::read(le.path()).unwrap()[..2], [0xFF, 0xFE]);
    let mut e2 = Editor::new();
    e2.open(le.path()).unwrap();
    assert_eq!(
        (e2.encoding, line_strs(&e2.lines).as_slice()),
        (encoding_rs::UTF_16LE, ["hi!", "there"].as_slice())
    );

    // Saving a BOM-less file as UTF-16BE emits the UTF-16BE BOM so it reopens.
    let be = NamedTempFile::new().unwrap();
    std::fs::write(be.path(), "plain\n").unwrap();
    let mut b = Editor::new();
    b.open(be.path()).unwrap();
    assert!(!b.bom);
    (b.encoding, b.dirty) = (encoding_rs::UTF_16BE, true);
    b.save_to_disk().unwrap();
    assert_eq!(&std::fs::read(be.path()).unwrap()[..2], [0xFE, 0xFF]);
    let mut b2 = Editor::new();
    b2.open(be.path()).unwrap();
    assert_eq!(b2.lines[0], "plain");

    // UTF-8 BOM survives edits and save.
    let u8b = NamedTempFile::new().unwrap();
    let mut raw = vec![0xEF, 0xBB, 0xBF];
    raw.extend_from_slice(b"hi\n");
    std::fs::write(u8b.path(), &raw).unwrap();
    let mut u = Editor::new();
    u.open(u8b.path()).unwrap();
    u.cursor_col = 2;
    u.insert_char('!');
    u.save_to_disk().unwrap();
    let out = std::fs::read(u8b.path()).unwrap();
    assert_eq!(
        (&out[..3], &out[3..6]),
        ([0xEF, 0xBB, 0xBF].as_slice(), b"hi!".as_slice())
    );
}

/// #1226, #1632: Vue/Svelte components and common repository files (Dockerfile,
/// Makefile, SQL, Java, Ruby, C#) open with their language, highlights, and
/// comment markers, while unknown `.txt` stays Plain Text.
#[test]
fn repository_and_component_files_open_with_language_and_comments() {
    let tmp = tempfile::tempdir().unwrap();
    for (name, label) in [("App.vue", "Vue"), ("Counter.svelte", "Svelte")] {
        let path = tmp.path().join(name);
        std::fs::write(&path, "<script>\nlet n = 1;\n</script>\n<p>{n}</p>\n").unwrap();
        let mut e = Editor::new();
        e.open(&path).unwrap();
        assert_eq!(e.language_label(), label, "{name}");
        assert!(!e.highlights[1].is_empty(), "{name}");
        e.cursor_row = 3;
        assert!(
            e.toggle_block_comment() && e.lines[3] == "<!-- <p>{n}</p> -->",
            "{name}"
        );
    }

    for (name, text, label, commented) in [
        ("Dockerfile", "FROM alpine", "Dockerfile", "# FROM alpine"),
        ("Makefile", "all: build", "Makefile", "# all: build"),
        ("q.sql", "SELECT 1;", "SQL", "-- SELECT 1;"),
        ("A.java", "int x = 1;", "Java", "// int x = 1;"),
        ("app.rb", "puts 1", "Ruby", "# puts 1"),
        ("P.cs", "int x = 1;", "C#", "// int x = 1;"),
    ] {
        let path = tmp.path().join(name);
        std::fs::write(&path, text).unwrap();
        let mut e = Editor::new();
        e.open(&path).unwrap();
        assert_eq!(e.language_label(), label, "{name}");
        assert!(e.toggle_line_comment() && e.lines == [commented], "{name}");
    }

    let plain = tmp.path().join("notes.txt");
    std::fs::write(&plain, "hello").unwrap();
    let mut e = Editor::new();
    e.open(&plain).unwrap();
    assert_eq!(e.language_label(), "Plain Text");
    assert!(!e.toggle_line_comment());
}

/// #1532: stylesheet dialects (SCSS/Less/Sass/CSS) report their own labels,
/// and `set_language` overrides the extension-derived label or clears to Plain Text.
#[test]
fn language_labels_stylesheet_dialects_and_manual_override() {
    let tmp = tempfile::TempDir::new().unwrap();
    for (name, label) in [
        ("app.scss", "SCSS"),
        ("theme.less", "Less"),
        ("old.sass", "Sass"),
        ("plain.css", "CSS"),
    ] {
        let path = tmp.path().join(name);
        std::fs::write(&path, ".a { color: red; }\n").unwrap();
        let mut e = Editor::new();
        e.open(&path).unwrap();
        assert_eq!(e.language_label(), label, "{name}");
    }
    let path = tmp.path().join("x.scss");
    std::fs::write(&path, "x = 1\n").unwrap();
    let mut e = Editor::new();
    e.open(&path).unwrap();
    e.set_language(Some(crate::highlight::LangKind::Python));
    assert_eq!(e.language_label(), "Python");
    e.set_language(None);
    assert_eq!(e.language_label(), "Plain Text");
}

#[test]
fn open_splits_on_lone_cr_to_match_lsp_line_numbering() {
    let mut tmp = NamedTempFile::new().unwrap();
    write!(tmp, "a\n\rb\r\nc").unwrap();
    let mut e = Editor::new();
    e.open(tmp.path()).unwrap();
    assert_eq!(e.lines, ["a", "", "b", "c"]);
}

/// A 32x16 favicon: a PNG wrapped in an ICO container (#1652).
fn favicon_bytes() -> Vec<u8> {
    let img: image::RgbaImage =
        image::ImageBuffer::from_pixel(32, 16, image::Rgba([74, 144, 226, 255]));
    let mut buf: Vec<u8> = Vec::new();
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut std::io::Cursor::new(&mut buf), image::ImageFormat::Ico)
        .unwrap();
    assert!(buf.starts_with(b"\0\0\x01\0"), "setup: an ICO container");
    buf
}

/// A 24x10 TIFF, as a scanner or a print workflow writes one (#1652).
fn tiff_bytes() -> Vec<u8> {
    let img: image::RgbImage = image::ImageBuffer::from_pixel(24, 10, image::Rgb([200, 40, 90]));
    let mut buf: Vec<u8> = Vec::new();
    image::DynamicImage::ImageRgb8(img)
        .write_to(
            &mut std::io::Cursor::new(&mut buf),
            image::ImageFormat::Tiff,
        )
        .unwrap();
    assert!(buf.starts_with(b"II*\0") || buf.starts_with(b"MM\0*"));
    buf
}

/// #1652: ICO and TIFF files open in the image viewer by extension or content
/// sniffing, while truncated/corrupt files fall back cleanly to the hex viewer.
#[test]
fn open_ico_and_tiff_by_ext_content_and_broken_hex_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let ico = favicon_bytes();
    let tiff = tiff_bytes();

    for (name, bytes, dims, label) in [
        ("favicon.ico", ico.as_slice(), (32, 16), "ICO"),
        ("icon", ico.as_slice(), (32, 16), ""),
        ("scan.tif", tiff.as_slice(), (24, 10), "TIFF"),
        ("scan.tiff", tiff.as_slice(), (24, 10), "TIFF"),
        ("SCAN.TIFF", tiff.as_slice(), (24, 10), "TIFF"),
        ("scan", tiff.as_slice(), (24, 10), ""),
    ] {
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        let mut e = Editor::new();
        e.open(&path).unwrap();
        assert!(e.hex.is_none(), "{name} not hex");
        let img = e.image.as_ref().expect("image-mode tab");
        assert_eq!(
            (img.pixel_w, img.pixel_h, img.format_label.as_str()),
            (dims.0, dims.1, label),
            "{name}"
        );
    }

    for (name, bad) in [("broken.ico", &ico[..30]), ("broken.tiff", &tiff[..12])] {
        let path = dir.path().join(name);
        std::fs::write(&path, bad).unwrap();
        let mut e = Editor::new();
        e.open(&path).unwrap();
        assert!(
            e.image.is_none() && e.hex.is_some(),
            "{name} falls back to hex"
        );
    }
}

/// A TIFF whose header declares a `w`x`h` grayscale canvas with no pixels
/// behind it: a few dozen bytes a decoder would size its buffer from.
fn declared_tiff(w: u32, h: u32) -> Vec<u8> {
    let entries: [(u16, u16, u32); 8] = [
        (256, 4, w),
        (257, 4, h),
        (258, 3, 8),
        (259, 3, 1),
        (262, 3, 1),
        (273, 4, 0),
        (278, 4, h),
        (279, 4, w.saturating_mul(h)),
    ];
    let mut tiff = b"II*\0\x08\0\0\0".to_vec();
    tiff.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    for (tag, kind, value) in entries {
        tiff.extend_from_slice(&tag.to_le_bytes());
        tiff.extend_from_slice(&kind.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&value.to_le_bytes());
    }
    tiff.extend_from_slice(&0u32.to_le_bytes());
    tiff
}

/// #1652 review: on a terminal without inline images the picture is drawn
/// in half blocks, and that decode is held to the same pixel budget as
/// the inline bake (#1160). A tiny file declaring 529 megapixels is
/// refused by its header, before any decode; an ordinary TIFF still draws.
#[test]
fn halfblocks_refuse_a_canvas_over_the_decode_budget_before_decoding() {
    let bomb = declared_tiff(23_000, 23_000);
    assert!(bomb.len() < 128, "the bomb is tiny: {} bytes", bomb.len());
    assert_eq!(image_dimensions_of(&bomb), Some((23_000, 23_000)));
    let decodes = || HALFBLOCK_DECODES.with(std::cell::Cell::get);
    let before = decodes();
    assert!(halfblock_cells(&bomb, 80, 24, Color::Rgb(0, 0, 0)).is_none());
    assert_eq!(decodes(), before, "refused before any decode");
    assert!(halfblock_cells(&tiff_bytes(), 80, 24, Color::Rgb(0, 0, 0)).is_some());
    assert_eq!(decodes(), before + 1, "an ordinary picture is decoded");
}

/// Opening PNGs populates `ImageView` with inert text state and monotonic reload
/// generations, opening text clears `ImageView`, binary routes to hex, and
/// `extension_is_image` / `matches_open_path` classify paths accurately.
#[test]
fn open_png_reload_generation_clear_on_text_and_hex_routing() {
    for ext in [
        "png", "PNG", "jpg", "jpeg", "JPEG", "gif", "bmp", "webp", "ico", "ICO", "tif", "tiff",
        "TIFF",
    ] {
        assert!(extension_is_image(ext), "{ext}");
    }
    for ext in ["txt", "rs", "md", "py", ""] {
        assert!(!extension_is_image(ext), "{ext}");
    }

    let dir = tempfile::tempdir().unwrap();
    let img_path = dir.path().join("pic.png");
    std::fs::write(&img_path, png_of(1, 1, |_, _| [0, 0, 0, 0])).unwrap();
    let txt_path = dir.path().join("hi.txt");
    std::fs::write(&txt_path, "hi\n").unwrap();
    let bin_path = dir.path().join("raw.bin");
    std::fs::write(&bin_path, b"\x00\x01\x02binary garbage").unwrap();

    let mut e = Editor::new();
    e.open(&img_path).unwrap();
    let img = e.image.as_ref().expect("image-mode tab");
    assert_eq!(
        (img.pixel_w, img.pixel_h, img.format_label.as_str()),
        (1, 1, "PNG")
    );
    assert_eq!(e.lines, [String::new()]);
    assert!(e.path.is_some() && e.lang.is_none() && !e.dirty);
    let gen1 = img.generation;

    // Reload stamps a fresh generation even for identical bytes.
    e.open(&img_path).unwrap();
    assert_ne!(e.image.as_ref().unwrap().generation, gen1);

    // Opening text clears image view and restores text path; matches_open_path works.
    e.open(&txt_path).unwrap();
    assert!(e.image.is_none() && e.lines == ["hi"]);
    assert!(e.matches_open_path(&txt_path));
    assert!(!e.matches_open_path(Path::new("/definitely/not/the/same/path.txt")));

    // Binary content routes to hex viewer with inert text state.
    let mut hex_ed = Editor::new();
    hex_ed.open(&bin_path).unwrap();
    assert!(hex_ed.hex.is_some() && !hex_ed.dirty && hex_ed.lines == [String::new()]);
}

/// The scrollbar is drawn against `lines + comment-box rows`, so the
/// drag must map through the same content length. Mapping through bare
/// `lines.len()` made the bar of a short file with a tall navigator
/// comment completely dead (metrics said "no overflow"), and made a
/// long file's thumb run away from the pointer.
#[test]
fn dragging_the_scrollbar_of_a_file_with_a_comment_box_scrolls() {
    let mut e = editor_with("a\nb\nc\nd\ne");
    e.comment_boxes.push(CommentBox {
        id: 1,
        line: 1,
        author: String::from("navigator"),
        body: (0..20)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n"),
    });
    render_at(&mut e, 40, 10);
    assert!(e.last_scrollbar.width > 0);
    assert!(e.scroll_to_bar_y(e.last_scrollbar.y + e.last_scrollbar.height / 2));
}

/// End means "last page", which is unanswerable when the page count is
/// unknown (sips-only Macs where mdls reports nothing): the sentinel
/// must not be rendered literally, which sprayed
/// "PDF page 4294967295 failed" into the status bar.
#[test]
fn end_with_an_unknown_page_count_reports_instead_of_rendering_the_sentinel() {
    let mut e = Editor::new();
    e.image = Some(ImageView {
        bytes: Vec::new(),
        format_label: String::from("PDF"),
        pixel_w: 1,
        pixel_h: 1,
        natural_size: None,
        byte_size: 0,
        generation: 0,
        pdf: Some(PdfState {
            source_path: PathBuf::from("/nonexistent/doc.pdf"),
            current_page: 1,
            page_count: None,
            backend: crate::pdf::PdfBackend::SipsCli,
            source_byte_size: 0,
            links: None,
        }),
    });
    assert!(!e.set_pdf_page(u32::MAX));
    assert!(!e.status.contains("4294967295"), "{}", e.status);
    assert_eq!(e.pdf_page(), Some(1));
}

/// A PNG of `w` × `h` pixels, `pixel(x, y)` each.
fn png_of(w: u32, h: u32, pixel: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
    let img: image::RgbaImage = image::ImageBuffer::from_fn(w, h, |x, y| image::Rgba(pixel(x, y)));
    let mut buf: Vec<u8> = Vec::new();
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut std::io::Cursor::new(&mut buf), image::ImageFormat::Png)
        .unwrap();
    buf
}

const RED: [u8; 4] = [255, 0, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];

/// #1591: half-block cells pack upper/lower pixels (compositing alpha over bg),
/// downscale large images preserving aspect ratio with odd-row bg fill, never
/// enlarge small images, and return None on undecodable bytes or zero area.
#[test]
fn halfblock_cells_alpha_scaling_no_enlarge_and_invalid_inputs() {
    let bg = Color::Rgb(9, 9, 9);
    let pair = png_of(1, 2, |_, y| if y == 0 { RED } else { BLUE });
    assert_eq!(
        halfblock_cells(&pair, 1, 1, bg),
        Some((1, 1, vec![(Color::Rgb(255, 0, 0), Color::Rgb(0, 0, 255))]))
    );
    let clear = png_of(1, 2, |_, _| [200, 200, 200, 0]);
    assert_eq!(
        halfblock_cells(&clear, 1, 1, bg),
        Some((1, 1, vec![(bg, bg)]))
    );

    let grad = png_of(40, 20, |x, y| {
        if y < 10 {
            [x as u8 * 6, 0, 0, 255]
        } else {
            BLUE
        }
    });
    let sbg = Color::Rgb(1, 2, 3);
    let (cols, rows, cells) = halfblock_cells(&grad, 10, 10, sbg).unwrap();
    assert_eq!((cols, rows, cells.len()), (10, 3, 30));
    assert!(cells[20..].iter().all(|&(_, lower)| lower == sbg));
    let (Color::Rgb(r0, _, b0), Color::Rgb(r9, _, b9), Color::Rgb(r20, _, b20)) =
        (cells[0].0, cells[9].0, cells[20].0)
    else {
        panic!("RGB cells");
    };
    assert!(r0 < 60 && b0 < 40 && r9 > 150 && b9 < 40 && b20 > 200 && r20 < 40);

    // Small images do not enlarge; invalid bytes or 0-width/height return None.
    let small = png_of(2, 2, |_, _| RED);
    assert_eq!(
        halfblock_cells(&small, 50, 50, Color::Black).map(|c| (c.0, c.1)),
        Some((2, 1))
    );
    assert_eq!(halfblock_cells(b"not an image", 10, 10, Color::Black), None);
    assert_eq!(halfblock_cells(&small, 0, 10, Color::Black), None);
    assert_eq!(halfblock_cells(&small, 10, 0, Color::Black), None);
}

/// #1591: image tabs draw half blocks only when `cell_images` is set, and cache
/// failed decodes so undecodable bytes are not retried every frame.
#[test]
fn image_tab_halfblock_render_gate_and_failed_decode_cache() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pic.png");
    let png = png_of(4, 4, |_, y| if y < 2 { RED } else { BLUE });
    std::fs::write(&path, &png).unwrap();
    let area = Rect::new(0, 0, 30, 10);

    let draw = |cell_images: bool| {
        let mut e = Editor::new();
        e.open(&path).unwrap();
        e.cell_images = cell_images;
        let mut buf = Buffer::empty(area);
        Widget::render(&mut e, area, &mut buf);
        buf
    };
    let on = draw(true);
    let blocks: Vec<(u16, u16)> = (0..area.height)
        .flat_map(|y| (0..area.width).map(move |x| (x, y)))
        .filter(|&(x, y)| on[(x, y)].symbol() == "\u{2580}")
        .collect();
    assert_eq!(blocks.len(), 8);
    let &(bx, by) = blocks.first().unwrap();
    assert_eq!(
        (on[(bx, by)].fg, on[(bx, by + 1)].bg),
        (Color::Rgb(255, 0, 0), Color::Rgb(0, 0, 255))
    );

    let off = draw(false);
    assert!((0..area.height).all(|y| (0..area.width).all(|x| off[(x, y)].symbol() != "\u{2580}")));

    // Undecodable image body caches an empty cell_image under its generation key.
    let mut bad = Editor::new();
    bad.open(&path).unwrap();
    bad.cell_images = true;
    bad.image.as_mut().unwrap().bytes = png[..png.len() / 2].to_vec();
    let mut buf = Buffer::empty(area);
    Widget::render(&mut bad, area, &mut buf);
    let cached = bad.cell_image.clone().expect("failed decode cached");
    assert_eq!(cached.key.0, bad.image.as_ref().unwrap().generation);
    assert!(cached.cells.is_empty());
    assert!((0..area.height).all(|y| (0..area.width).all(|x| buf[(x, y)].symbol() != "\u{2580}")));
    Widget::render(&mut bad, area, &mut Buffer::empty(area));
    assert_eq!(bad.cell_image, Some(cached));
}

/// #911: saving preserves final newline conventions (LF/CRLF/blank/none),
/// `document_text` matches saved bytes, EOF diagnostics map onto the last row,
/// and formatter edits reaching the final newline keep or remove it cleanly.
#[test]
fn final_newline_save_document_text_eof_diagnostic_and_formatter_edit() {
    use crate::lsp::manager::DiagnosticSeverity;
    for (disk, want) in [
        ("a\nb\n", "xa\nb\n"),
        ("a\r\nb\r\n", "xa\r\nb\r\n"),
        ("a\n\n", "xa\n\n"),
        ("a", "xa"),
    ] {
        let tmp = NamedTempFile::new().unwrap();
        std::fs::write(tmp.path(), disk).unwrap();
        let mut e = Editor::new();
        e.open(tmp.path()).unwrap();
        assert_eq!(e.document_text(), disk.replace("\r\n", "\n"));
        e.insert_char('x');
        e.save_to_disk().unwrap();
        assert_eq!(
            std::fs::read_to_string(tmp.path()).unwrap(),
            want,
            "{disk:?}"
        );
    }
    let empty = NamedTempFile::new().unwrap();
    let mut ee = Editor::new();
    ee.open(empty.path()).unwrap();
    assert_eq!(ee.document_text(), "");

    // EOF diagnostic at `(lines.len(), 0)` maps to end of last row.
    let tmp = NamedTempFile::new().unwrap();
    std::fs::write(tmp.path(), "fn main() {\n").unwrap();
    let mut d = Editor::new();
    d.open(tmp.path()).unwrap();
    d.apply_diagnostics(
        tmp.path().to_path_buf(),
        vec![diag(1, 0, 1, 0, DiagnosticSeverity::Error)],
    );
    assert_eq!(
        d.diagnostic_spans_for_test()[0],
        [(11, 12, DiagnosticSeverity::Error)]
    );
    assert_eq!(d.diagnostics_at(0, 11, Path::new("/tmp")).len(), 1);

    // Formatter span edit up to EOF keeps one newline, removing it works and undoes.
    let fmt_tmp = NamedTempFile::new().unwrap();
    std::fs::write(fmt_tmp.path(), "x=1\n").unwrap();
    let mut f = Editor::new();
    f.open(fmt_tmp.path()).unwrap();
    assert_eq!(f.apply_span_edits(&[span((0, 0), (1, 0), "x = 1\n")]), 1);
    assert_eq!(f.lines, ["x = 1"]);
    f.save_to_disk().unwrap();
    assert_eq!(std::fs::read_to_string(fmt_tmp.path()).unwrap(), "x = 1\n");
    assert_eq!(f.apply_span_edits(&[span((0, 5), (1, 0), "")]), 1);
    assert_eq!(f.document_text(), "x = 1");
    assert!(f.undo() && f.document_text() == "x = 1\n");
}

/// Lossy UTF-8 bytes and unmappable legacy-encoding chars refuse silently
/// mangling disk until one-shot consent is armed, and any edit revokes consent.
#[test]
fn encoding_lossy_bytes_and_unmappable_chars_require_consent_and_edit_revokes() {
    // Lone 0xE9 lossy UTF-8 decode asks first, then saves once armed.
    let bad_utf8 = NamedTempFile::new().unwrap();
    std::fs::write(bad_utf8.path(), b"caf\xe9 ok\n").unwrap();
    let mut u = Editor::new();
    u.open(bad_utf8.path()).unwrap();
    assert!(u.decode_lossy);
    u.insert_char('x');
    assert_eq!(u.save_to_disk().unwrap(), SaveOutcome::EncodingLoss);
    assert_eq!(std::fs::read(bad_utf8.path()).unwrap(), b"caf\xe9 ok\n");
    u.lossy_save_armed = true;
    assert_eq!(u.save_to_disk().unwrap(), SaveOutcome::Saved);
    assert!(!u.decode_lossy);

    // Windows-1252 refuses unmappable CJK, latches, writes NCRs on consent, and resets one-shot consent.
    let win = NamedTempFile::new().unwrap();
    std::fs::write(win.path(), "cafe\n").unwrap();
    let mut e = Editor::new();
    e.open(win.path()).unwrap();
    e.reopen_with_encoding(encoding_rs::WINDOWS_1252).unwrap();
    e.lines = vec![String::from("日本語 costs 5€")];
    e.dirty = true;
    assert_eq!(e.save_to_disk().unwrap(), SaveOutcome::EncodingLoss);
    assert_eq!(std::fs::read_to_string(win.path()).unwrap(), "cafe\n");
    assert!(e.encoding_loss);
    assert_eq!(e.unmappable_chars(), ['日', '本', '語']);
    e.lossy_save_armed = true;
    assert_eq!(e.save_to_disk().unwrap(), SaveOutcome::Saved);
    assert_eq!(
        std::fs::read(win.path()).unwrap(),
        b"&#26085;&#26412;&#35486; costs 5\x80\n"
    );
    assert!(!e.encoding_loss && !e.lossy_save_armed);

    // An edit after arming consent revokes consent and clears the latch so the next save prompts again.
    let rev = NamedTempFile::new().unwrap();
    std::fs::write(rev.path(), "cafe\n").unwrap();
    let mut r = Editor::new();
    r.open(rev.path()).unwrap();
    r.reopen_with_encoding(encoding_rs::WINDOWS_1252).unwrap();
    r.lines = vec![String::from("日")];
    r.dirty = true;
    assert_eq!(r.save_to_disk().unwrap(), SaveOutcome::EncodingLoss);
    r.lossy_save_armed = true;
    r.insert_char('本');
    assert!(!r.lossy_save_armed && !r.encoding_loss);
    assert_eq!(r.save_to_disk().unwrap(), SaveOutcome::EncodingLoss);
    assert_eq!(std::fs::read_to_string(rev.path()).unwrap(), "cafe\n");
}

/// Representable buffers save without prompting, and reopening in a covering
/// encoding clears any prior `encoding_loss` latch.
#[test]
fn representable_encoding_saves_and_reopen_clears_encoding_loss_latch() {
    let tmp = NamedTempFile::new().unwrap();
    std::fs::write(tmp.path(), "cafe\n").unwrap();
    let mut e = Editor::new();
    e.open(tmp.path()).unwrap();
    e.reopen_with_encoding(encoding_rs::WINDOWS_1252).unwrap();
    e.lines = vec![String::from("café")];
    assert_eq!(e.save_to_disk().unwrap(), SaveOutcome::Saved);
    assert_eq!(std::fs::read(tmp.path()).unwrap(), b"caf\xE9\n");
    assert!(e.unmappable_chars().is_empty());

    let fresh = NamedTempFile::new().unwrap();
    std::fs::write(fresh.path(), "日本語").unwrap();
    let mut u = Editor::new();
    u.open(fresh.path()).unwrap();
    assert_eq!(u.encoding, encoding_rs::UTF_8);
    u.encoding = encoding_rs::WINDOWS_1252;
    assert_eq!(u.save_to_disk().unwrap(), SaveOutcome::EncodingLoss);
    assert!(u.encoding_loss);
    u.reopen_with_encoding(encoding_rs::UTF_8).unwrap();
    assert!(!u.encoding_loss && u.unmappable_chars().is_empty());
    assert_eq!(u.save_to_disk().unwrap(), SaveOutcome::Saved);
}

/// #1379: a file its owner `chmod 444`ed.
#[cfg(unix)]
fn protected_file(dir: &Path, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    let path = dir.join("nginx.conf");
    std::fs::write(&path, body).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444)).unwrap();
    path
}

#[cfg(unix)]
fn mode_of(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// #1379: `chmod 444` files open locked, prompt on save, keep 0o444 and symlinks
/// on armed save, while writable `0o644` files open unlocked and save directly.
#[cfg(unix)]
#[test]
fn write_protected_files_lock_prompt_symlink_and_writable_control() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    let path = protected_file(dir.path(), "listen 80;\n");
    let mut e = Editor::new();
    e.open(&path).unwrap();
    assert!(e.write_protected);
    assert_eq!(tab_label(&e), "nginx.conf \u{f023}");
    e.insert_char('#');
    assert_eq!(e.save_to_disk().unwrap(), SaveOutcome::WriteProtected);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "listen 80;\n");
    assert!(e.dirty);
    e.overwrite_protected_armed = true;
    assert_eq!(e.save_to_disk().unwrap(), SaveOutcome::Saved);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "#listen 80;\n");
    assert_eq!(mode_of(&path), 0o444);
    assert!(!e.overwrite_protected_armed && e.write_protected && !e.dirty);

    // Overwriting a protected target through a symlink preserves the symlink & 0o444.
    let link = dir.path().join("link.conf");
    std::os::unix::fs::symlink(&path, &link).unwrap();
    let mut sym = Editor::new();
    sym.open(&link).unwrap();
    assert!(sym.write_protected);
    sym.insert_char('b');
    sym.overwrite_protected_armed = true;
    assert_eq!(sym.save_to_disk().unwrap(), SaveOutcome::Saved);
    assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "b#listen 80;\n");
    assert_eq!(mode_of(&path), 0o444);

    // Writable 0o644 file opens unlocked and saves immediately; missing path is None.
    let rw = dir.path().join("site.conf");
    std::fs::write(&rw, "a\n").unwrap();
    std::fs::set_permissions(&rw, std::fs::Permissions::from_mode(0o644)).unwrap();
    let mut ok = Editor::new();
    ok.open(&rw).unwrap();
    assert!(!ok.write_protected && tab_label(&ok) == "site.conf");
    ok.insert_char('b');
    assert_eq!(ok.save_to_disk().unwrap(), SaveOutcome::Saved);
    assert_eq!(mode_of(&rw), 0o644);
    assert_eq!(write_protection(&dir.path().join("new.conf")), None);
}

/// Save round-trip, permission-denied error matching, and settling an external
/// elevated save only when disk matches exact prepared bytes (preserving dirty on newer edits).
#[test]
fn save_round_trip_permission_error_and_settle_save_elsewhere() {
    let denied = anyhow::Error::from(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
        .context("writing /etc/hosts");
    assert!(is_permission_denied(&denied));
    for kind in [
        std::io::ErrorKind::NotFound,
        std::io::ErrorKind::StorageFull,
        std::io::ErrorKind::Other,
    ] {
        assert!(!is_permission_denied(&anyhow::Error::from(
            std::io::Error::from(kind)
        )));
    }
    assert!(!is_permission_denied(&anyhow::anyhow!("permission denied")));

    // Round-trip save.
    let rt = NamedTempFile::new().unwrap();
    let mut e = Editor::new();
    e.open(rt.path()).unwrap();
    e.insert_str("hello\nworld");
    assert!(e.dirty);
    e.save_to_disk().unwrap();
    assert!(!e.dirty && std::fs::read_to_string(rt.path()).unwrap() == "hello\nworld");

    // Settle save made elsewhere matches exact bytes and clears armed flag.
    let tmp = NamedTempFile::new().unwrap();
    std::fs::write(tmp.path(), "old\n").unwrap();
    let mut s = Editor::new();
    s.open(tmp.path()).unwrap();
    s.insert_char('n');
    s.overwrite_protected_armed = true;
    let bytes = s.prepare_bytes_for_save().unwrap();
    assert_eq!(bytes, b"nold\n");
    std::fs::write(tmp.path(), "someone else\n").unwrap();
    assert!(!s.settle_save_made_elsewhere(&bytes) && s.dirty);
    std::fs::write(tmp.path(), &bytes).unwrap();
    assert!(s.settle_save_made_elsewhere(&bytes));
    assert!(!s.dirty && !s.disk_changed_externally() && !s.overwrite_protected_armed);

    // An edit made after preparing bytes stays dirty even after the earlier bytes settle.
    s.insert_char('a');
    let bytes2 = s.prepare_bytes_for_save().unwrap();
    s.insert_char('m');
    std::fs::write(tmp.path(), &bytes2).unwrap();
    assert!(s.settle_save_made_elsewhere(&bytes2) && s.dirty);
}

/// Run the test named `child` in a fresh copy of this test binary whose
/// files can't grow past `fsize` bytes (RLIMIT_FSIZE, with SIGXFSZ
/// ignored so a write past it fails with EFBIG instead of killing the
/// process). That is a disk that fills up mid-write, scoped to one
/// process, so it can't reach the other tests running in parallel.
#[cfg(target_os = "linux")]
fn run_with_file_size_limit(child: &str, file: &std::path::Path, fsize: u64) {
    use std::os::unix::process::CommandExt as _;
    let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
    cmd.args([child, "--exact", "--test-threads=1", "--nocapture"])
        .env("CROFT_TEST_FSIZE_FILE", file);
    // SAFETY: only async-signal-safe libc calls between fork and exec.
    unsafe {
        cmd.pre_exec(move || {
            let lim = libc::rlimit {
                rlim_cur: fsize,
                rlim_max: fsize,
            };
            if libc::setrlimit(libc::RLIMIT_FSIZE, &lim) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
            Ok(())
        });
    }
    let out = cmd.output().unwrap();
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{child} failed:\n{log}");
    assert!(log.contains("1 passed"), "{child} did not run:\n{log}");
}

/// #1124: a save that runs out of space must leave the file as it was,
/// and must not make croft's own failed write look like someone else's.
#[cfg(target_os = "linux")]
#[test]
fn a_save_that_runs_out_of_space_leaves_the_file_intact() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("notes.md");
    let original: String = (0..400).map(|i| format!("- entry {i:04}\n")).collect();
    std::fs::write(&f, &original).unwrap();
    run_with_file_size_limit(
        "widgets::editor::tests::child_saves_a_grown_buffer_under_a_file_size_limit",
        &f,
        4096,
    );
    assert_eq!(std::fs::read_to_string(&f).unwrap(), original);
    let stray: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .filter(|n| n != "notes.md")
        .collect();
    assert!(stray.is_empty(), "temp files left behind: {stray:?}");
}

/// The child half of the test above; a no-op unless run by it.
#[cfg(target_os = "linux")]
#[test]
fn child_saves_a_grown_buffer_under_a_file_size_limit() {
    let Some(f) = std::env::var_os("CROFT_TEST_FSIZE_FILE") else {
        return;
    };
    let mut e = Editor::new();
    e.open(std::path::Path::new(&f)).unwrap();
    e.insert_str("# A new entry at the top\n");
    assert!(e.save_to_disk().is_err());
    assert!(e.dirty);
    assert!(!e.disk_changed_externally());
}

/// Make the save path's copy aside fail as a full disk does, for the
/// rest of this thread.
#[cfg(target_os = "linux")]
fn fill_the_disk_for_copies() {
    crate::prefs::test_hooks::ASIDE_OUT_OF_SPACE.set(true);
}

/// #1614: with no room for a second copy of the file, a save writes the
/// file in place instead of failing with "No space left on device".
#[cfg(target_os = "linux")]
#[test]
fn a_save_with_no_room_for_a_copy_writes_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("notes.md");
    let original: String = (0..2000)
        .map(|i| format!("line {i} of the notes\n"))
        .collect();
    std::fs::write(&f, &original).unwrap();
    let mut e = Editor::new();
    e.open(&f).unwrap();
    e.insert_str("X");
    fill_the_disk_for_copies();
    let saved = e.save_to_disk();
    crate::prefs::test_hooks::ASIDE_OUT_OF_SPACE.set(false);
    assert_eq!(saved.unwrap(), SaveOutcome::Saved);
    assert_eq!(std::fs::read_to_string(&f).unwrap(), format!("X{original}"));
    assert!(!e.dirty && !e.disk_changed_externally());
    let stray: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .filter(|n| n != "notes.md")
        .collect();
    assert!(stray.is_empty(), "temp files left behind: {stray:?}");
}

/// #1614 negative: when the new contents don't fit in place either, the
/// save fails and the file is left whole (#1124).
#[cfg(target_os = "linux")]
#[test]
fn a_save_that_fits_neither_aside_nor_in_place_leaves_the_file_intact() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("notes.md");
    let original: String = (0..400).map(|i| format!("- entry {i:04}\n")).collect();
    std::fs::write(&f, &original).unwrap();
    run_with_file_size_limit(
        "widgets::editor::tests::child_saves_in_place_under_a_file_size_limit",
        &f,
        4096,
    );
    assert_eq!(std::fs::read_to_string(&f).unwrap(), original);
    let stray: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .filter(|n| n != "notes.md")
        .collect();
    assert!(stray.is_empty(), "temp files left behind: {stray:?}");
}

/// The child half of the test above; a no-op unless run by it.
#[cfg(target_os = "linux")]
#[test]
fn child_saves_in_place_under_a_file_size_limit() {
    let Some(f) = std::env::var_os("CROFT_TEST_FSIZE_FILE") else {
        return;
    };
    let mut e = Editor::new();
    e.open(std::path::Path::new(&f)).unwrap();
    e.insert_str("# A new entry at the top\n");
    fill_the_disk_for_copies();
    assert!(e.save_to_disk().is_err());
    assert!(e.dirty);
    assert!(!e.disk_changed_externally());
}

/// #1190 review: atomic save preserves mode and symlinks, creates fresh files,
/// handles near-255-byte filenames, and never clobbers a file named like a temp file.
#[test]
fn atomic_save_keeps_mode_symlink_long_name_and_spares_planted_temp_file() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("run.sh");
    std::fs::write(&real, "echo a\n").unwrap();
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o750)).unwrap();
    let link = dir.path().join("link.sh");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let mut sym = Editor::new();
    sym.open(&link).unwrap();
    sym.insert_str("# hi\n");
    assert_eq!(sym.save_to_disk().unwrap(), SaveOutcome::Saved);
    assert!(
        std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(std::fs::read_to_string(&real).unwrap(), "# hi\necho a\n");
    assert_eq!(
        std::fs::metadata(&real).unwrap().permissions().mode() & 0o777,
        0o750
    );
    assert!(!sym.disk_changed_externally());

    // Creating a fresh file by path works.
    let fresh = dir.path().join("new.txt");
    let mut nf = Editor::new();
    nf.path = Some(fresh.clone());
    nf.insert_str("x");
    nf.save_to_disk().unwrap();
    assert_eq!(std::fs::read_to_string(&fresh).unwrap(), "x");

    // 240-char filename near 255-byte filesystem limit still saves.
    let long = dir.path().join(format!("{}.md", "n".repeat(240)));
    std::fs::write(&long, "a\n").unwrap();
    let mut le = Editor::new();
    le.open(&long).unwrap();
    le.insert_str("b\n");
    assert_eq!(le.save_to_disk().unwrap(), SaveOutcome::Saved);
    assert_eq!(std::fs::read_to_string(&long).unwrap(), "b\na\n");

    // Pre-existing file named like a croft temp file is left untouched.
    let tmp_dir = tempfile::tempdir().unwrap();
    let f = tmp_dir.path().join("notes.md");
    std::fs::write(&f, "a\n").unwrap();
    let planted = tmp_dir
        .path()
        .join(format!(".notes.md.croft-save-{}", std::process::id()));
    std::fs::write(&planted, "not croft's\n").unwrap();
    let mut pe = Editor::new();
    pe.open(&f).unwrap();
    pe.insert_str("b\n");
    assert_eq!(pe.save_to_disk().unwrap(), SaveOutcome::Saved);
    assert_eq!(std::fs::read_to_string(&planted).unwrap(), "not croft's\n");
    assert_eq!(std::fs::read_dir(tmp_dir.path()).unwrap().count(), 2);
}

/// #1190 review: a save that fails before the file is touched must
/// not refresh the disk stamp: an overwrite of an outside edit that
/// fails leaves that edit on disk, and the next plain save must still
/// stop at the conflict instead of silently replacing it.
#[cfg(target_os = "linux")]
#[test]
fn a_failed_save_keeps_an_external_edit_visible() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("notes.md");
    let original: String = (0..400).map(|i| format!("- entry {i:04}\n")).collect();
    std::fs::write(&f, &original).unwrap();
    run_with_file_size_limit(
        "widgets::editor::tests::child_fails_a_save_after_an_external_edit",
        &f,
        4096,
    );
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "edited elsewhere\n");
}

/// The child half of the test above; a no-op unless run by it.
#[cfg(target_os = "linux")]
#[test]
fn child_fails_a_save_after_an_external_edit() {
    let Some(f) = std::env::var_os("CROFT_TEST_FSIZE_FILE") else {
        return;
    };
    let f = std::path::PathBuf::from(f);
    let mut e = Editor::new();
    e.open(&f).unwrap();
    std::fs::write(&f, "edited elsewhere\n").unwrap();
    e.insert_str("# A new entry at the top\n");
    assert_eq!(e.save_to_disk().unwrap(), SaveOutcome::DiskConflict);
    assert!(e.save_to_disk_force().is_err());
    assert!(e.disk_changed_externally());
}

/// #1190 review: a hard link is written in place (a rename would split
/// it from its other names); running out of space there must still
/// leave the file whole.
#[cfg(target_os = "linux")]
#[test]
fn a_hard_linked_file_that_runs_out_of_space_stays_intact() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("notes.md");
    let original: String = (0..400).map(|i| format!("- entry {i:04}\n")).collect();
    std::fs::write(&f, &original).unwrap();
    std::fs::hard_link(&f, dir.path().join("other-name.md")).unwrap();
    run_with_file_size_limit(
        "widgets::editor::tests::child_saves_a_grown_buffer_under_a_file_size_limit",
        &f,
        4096,
    );
    assert_eq!(std::fs::read_to_string(&f).unwrap(), original);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("other-name.md")).unwrap(),
        original
    );
}

#[cfg(unix)]
#[test]
fn saving_keeps_the_files_group() {
    use std::os::unix::fs::MetadataExt as _;
    let mut groups = vec![0 as libc::gid_t; 64];
    let n = unsafe { libc::getgroups(groups.len() as i32, groups.as_mut_ptr()) };
    let egid = unsafe { libc::getegid() };
    let Some(&other) = groups[..n.max(0) as usize].iter().find(|&&g| g != egid) else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("shared.txt");
    std::fs::write(&f, "a\n").unwrap();
    std::os::unix::fs::chown(&f, None, Some(other)).unwrap();
    let mut e = Editor::new();
    e.open(&f).unwrap();
    e.insert_str("b\n");
    assert_eq!(e.save_to_disk().unwrap(), SaveOutcome::Saved);
    assert_eq!(std::fs::metadata(&f).unwrap().gid(), other);
}

#[cfg(target_os = "linux")]
#[test]
fn saving_keeps_the_files_extended_attributes() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("tagged.txt");
    std::fs::write(&f, "a\n").unwrap();
    let c = std::ffi::CString::new(f.as_os_str().as_encoded_bytes()).unwrap();
    let name = c"user.croft-test";
    let set = unsafe { libc::setxattr(c.as_ptr(), name.as_ptr(), b"kept".as_ptr().cast(), 4, 0) };
    if set != 0 {
        return;
    }
    let mut e = Editor::new();
    e.open(&f).unwrap();
    e.insert_str("b\n");
    assert_eq!(e.save_to_disk().unwrap(), SaveOutcome::Saved);
    let mut buf = [0u8; 16];
    let got = unsafe {
        libc::getxattr(
            c.as_ptr(),
            name.as_ptr(),
            buf.as_mut_ptr().cast(),
            buf.len(),
        )
    };
    assert_eq!((got, &buf[..4]), (4, b"kept".as_slice()));
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "b\na\n");
}

#[test]
fn switching_a_preview_tab_to_an_image_drops_the_stale_conflict_cache() {
    let tmp = tempfile::tempdir().unwrap();
    let mut e = Editor::new();
    e.lines = vec![
        "<<<<<<< HEAD".to_string(),
        "ours".to_string(),
        "=======".to_string(),
        "theirs".to_string(),
        ">>>>>>> branch".to_string(),
    ];
    e.mark_buffer_changed();
    assert_eq!(e.conflicts().len(), 1);
    let png = tmp.path().join("p.png");
    image::RgbaImage::new(1, 1).save(&png).unwrap();
    e.open_image(&png).unwrap();
    assert!(e.conflicts().is_empty());
}

/// Saving breaks insert coalescing so undo stops at the save point, and undoing
/// past a save re-dirties the buffer.
#[test]
fn save_breaks_undo_coalescing_and_undo_past_save_re_dirties() {
    let tmp = NamedTempFile::new().unwrap();
    std::fs::write(tmp.path(), "").unwrap();
    let mut e = Editor::new();
    e.open(tmp.path()).unwrap();
    e.insert_char('x');
    assert_eq!(e.save_to_disk().unwrap(), SaveOutcome::Saved);
    assert!(!e.dirty);
    e.insert_char('y');
    assert!(e.undo() && e.lines[0] == "x", "stops at save point");
    assert!(!e.dirty);
    assert!(e.undo() && e.lines[0].is_empty());
    assert!(e.dirty, "undoing past save point re-dirties");
}

/// `replace_find_match` splices both `\n` and `\r\n` into separate lines with
/// no stray `\r` and parks the caret after the replacement.
#[test]
fn replace_find_match_splits_lf_and_crlf_without_stray_cr() {
    for rep in ["x\ny", "x\r\ny"] {
        let mut e = editor_with("abc");
        e.replace_find_match(0, 1, 1, rep);
        assert_eq!(e.lines, ["ax", "yc"]);
        assert!(e.lines.iter().all(|l| !l.contains('\r')));
        assert_eq!((e.cursor_row, e.cursor_col), (1, 1));
    }
}

/// Clean external reloads (`reload_if_clean`, `reload_or_flag_conflict`,
/// `reload_from_disk`, and background-tab sweeps) bump `edit_seq`, drop stale
/// semantic overlays, skip excluded paths, and are no-ops when unchanged.
#[test]
fn external_reload_clean_updates_seq_drops_semantic_and_reloads_background_tabs() {
    let tmp = NamedTempFile::new().unwrap();
    std::fs::write(tmp.path(), "def hello():\n    pass\n").unwrap();
    let mut e = Editor::new();
    e.open(tmp.path()).unwrap();
    assert_eq!(e.reload_or_flag_conflict(), ExternalChange::Unchanged);

    let seq0 = e.edit_seq;
    let legend = std::sync::Arc::new(vec![String::from("function")]);
    e.apply_semantic_tokens(
        tmp.path().to_path_buf(),
        vec![0, 4, 5, 0, 0],
        legend.clone(),
        true,
    );
    assert!(e.semantic_overlay_for_test().iter().any(|l| !l.is_empty()));

    std::fs::write(tmp.path(), "x = 1\n").unwrap();
    assert_eq!(e.reload_or_flag_conflict(), ExternalChange::Reloaded);
    assert_ne!(e.edit_seq, seq0);
    assert!(e.semantic_overlay_for_test().iter().all(|l| l.is_empty()) && !e.disk_conflict);
    assert_eq!(e.reload_or_flag_conflict(), ExternalChange::Unchanged);

    // Explicit reload_from_disk and reload_if_clean also bump seq & clear semantic_data.
    e.apply_semantic_tokens(tmp.path().to_path_buf(), vec![0, 0, 1, 0, 0], legend, true);
    let seq1 = e.edit_seq;
    std::fs::write(tmp.path(), "def hi():\n    print(\"hi\")\n").unwrap();
    e.reload_from_disk().unwrap();
    assert!(e.edit_seq != seq1 && e.semantic_data.is_empty());
    std::fs::write(tmp.path(), "def bye():\n    pass\n").unwrap();
    assert!(matches!(e.reload_if_clean(), Some(Ok(()))));
    assert_eq!((e.lines[0].as_str(), e.dirty), ("def bye():", false));

    // Background tab reload respects skip predicate.
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.txt");
    let b = dir.path().join("b.txt");
    std::fs::write(&a, "a old\n").unwrap();
    std::fs::write(&b, "b old\n").unwrap();
    let mut tabs = EditorTabs::new();
    tabs.open_pinned(&a).unwrap();
    tabs.open_pinned(&b).unwrap();
    let bumped = std::time::SystemTime::now() + std::time::Duration::from_secs(2);
    std::fs::write(&a, "a NEW\n").unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&a)
        .unwrap()
        .set_modified(bumped)
        .unwrap();
    let rep = tabs.reload_externally_changed_tabs(&|_| false);
    assert_eq!(
        (rep.reloaded.as_slice(), rep.conflicts.is_empty()),
        ([a.clone()].as_slice(), true)
    );

    std::fs::write(&b, "b NEW\n").unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&b)
        .unwrap()
        .set_modified(bumped)
        .unwrap();
    let skipped = tabs.reload_externally_changed_tabs(&|p| p == b.as_path());
    assert!(skipped.reloaded.is_empty());
    assert_eq!(
        tabs.editors[tabs.find_tab_with_path(&b).unwrap()].lines[0],
        "b old"
    );
    assert_eq!(
        tabs.editors[tabs.find_tab_with_path(&a).unwrap()].lines[0],
        "a NEW"
    );
}

/// Dirty buffers refuse clean reload, report disk conflicts once without
/// clobbering, guard `save_to_disk` until force-saved, and reload on `revert_paths_to_disk`.
#[test]
fn external_reload_dirty_conflicts_fire_once_revert_and_force_save() {
    let tmp = NamedTempFile::new().unwrap();
    std::fs::write(tmp.path(), "original\n").unwrap();
    let mut e = Editor::new();
    e.open(tmp.path()).unwrap();
    e.insert_str("local ");
    std::fs::write(tmp.path(), "theirs\n").unwrap();
    assert!(e.reload_if_clean().is_none());
    assert_eq!(e.reload_or_flag_conflict(), ExternalChange::Conflict);
    assert_eq!(
        e.reload_or_flag_conflict(),
        ExternalChange::Unchanged,
        "fires once"
    );
    assert!(e.disk_conflict && e.lines[0].contains("local "));

    assert_eq!(e.save_to_disk().unwrap(), SaveOutcome::DiskConflict);
    assert_eq!(std::fs::read_to_string(tmp.path()).unwrap(), "theirs\n");
    e.save_to_disk_force().unwrap();
    assert!(
        std::fs::read_to_string(tmp.path())
            .unwrap()
            .contains("local ")
            && !e.disk_conflict
    );

    // revert_paths_to_disk discards local edits and clears conflict.
    let mut tabs = EditorTabs::new();
    tabs.open_pinned(tmp.path()).unwrap();
    tabs.insert_str("unsaved");
    std::fs::write(tmp.path(), "external change\n").unwrap();
    let reverted = tabs.revert_paths_to_disk(&[tmp.path().to_path_buf()]);
    assert_eq!(reverted, [tmp.path().to_path_buf()]);
    assert_eq!(
        (tabs.lines[0].as_str(), tabs.dirty, tabs.disk_conflict),
        ("external change", false, false)
    );
}

/// Same-path external reload preserves still-valid folds and remeasures fold
/// spans when indentation shifts without changing line count.
#[test]
fn same_path_external_reload_keeps_valid_folds_and_remeasures_spans() {
    let bump = |path: &Path, body: &str, secs: u64| {
        std::fs::write(path, body).unwrap();
        let newer = std::time::SystemTime::now() + std::time::Duration::from_secs(secs);
        std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(newer)
            .unwrap();
    };
    let tmp = NamedTempFile::new().unwrap();
    std::fs::write(tmp.path(), "def f():\n    a\n    b\ntail\n").unwrap();
    let mut e = Editor::new();
    e.open(tmp.path()).unwrap();
    e.toggle_fold(0);
    assert!(e.is_line_hidden(1));

    // Same shape rewrite keeps the fold closed.
    bump(tmp.path(), "def f():\n    A\n    B\ntail\n", 2);
    assert_eq!(e.reload_or_flag_conflict(), ExternalChange::Reloaded);
    assert_eq!(e.lines[1], "    A");
    assert!(e.is_line_hidden(1));

    // Unindented rewrite of same line count drops the no-longer-valid fold span.
    bump(tmp.path(), "def f():\na    \nb    \ntail\n", 4);
    assert_eq!(e.reload_or_flag_conflict(), ExternalChange::Reloaded);
    assert_eq!(e.lines[1], "a    ");
    assert!(!e.is_line_hidden(1));
}

/// #1357: an external text reload is one undoable step preserving earlier
/// history, a no-op mtime-only reload pushes no empty undo step, and reloading
/// into a binary/hex view resets text history.
#[test]
fn external_reload_undo_history_unchanged_noop_and_view_switch_reset() {
    let tmp = NamedTempFile::new().unwrap();
    std::fs::write(tmp.path(), "def total(xs):\n").unwrap();
    let mut e = Editor::new();
    e.open(tmp.path()).unwrap();
    e.cursor_col = e.lines[0].len();
    e.insert_str(" # typed");
    assert_eq!(e.save_to_disk().unwrap(), SaveOutcome::Saved);

    // Mtime-only reload with identical bytes pushes no undo step.
    let steps = e.undo_stack.len();
    std::fs::File::options()
        .write(true)
        .open(tmp.path())
        .unwrap()
        .set_modified(SystemTime::now() + std::time::Duration::from_secs(60))
        .unwrap();
    assert_eq!(e.reload_or_flag_conflict(), ExternalChange::Reloaded);
    assert_eq!(e.undo_stack.len(), steps);

    // Real external rewrite is one undoable step preserving history before it.
    std::fs::write(tmp.path(), "def total(xs):\n    return sum(xs)\n").unwrap();
    assert_eq!(e.reload_or_flag_conflict(), ExternalChange::Reloaded);
    assert_eq!(e.lines, ["def total(xs):", "    return sum(xs)"]);
    assert!(!e.dirty);
    assert!(e.undo() && e.lines == ["def total(xs): # typed"] && e.dirty);
    assert!(e.undo() && e.lines == ["def total(xs):"] && e.dirty);
    assert!(
        e.redo() && e.redo() && e.lines == ["def total(xs):", "    return sum(xs)"] && !e.dirty
    );

    // Reloading into a binary/hex view resets text undo history.
    std::fs::write(tmp.path(), [0u8, 159, 146, 150, 0, 1, 2, 3, 4, 5]).unwrap();
    assert_eq!(e.reload_or_flag_conflict(), ExternalChange::Reloaded);
    assert!(e.hex.is_some() && !e.undo());
}

/// #37, #900: failed external reloads surface in the sweep report once per disk
/// state while keeping the last good buffer, retry quietly until readable (even
/// at identical mtime/len), and never set `(deleted)` on stat errors.
#[test]
fn external_reload_failure_surfaces_once_retries_quietly_and_avoids_deleted_mark() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("f.txt");
    std::fs::write(&path, "one\n").unwrap();
    let mut tabs = EditorTabs::new();
    tabs.open_pinned(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();

    // First sweep reports failed and keeps last good buffer; second sweep stays quiet.
    let rep = tabs.reload_externally_changed_tabs(&|_| false);
    assert_eq!(rep.failed, std::slice::from_ref(&path));
    assert!(!rep.is_empty());
    assert_eq!(tabs.editors[0].lines[0], "one");
    assert_eq!(
        tabs.editors[0].reload_or_flag_conflict(),
        ExternalChange::Unchanged
    );

    // Becoming readable again with the exact same (mtime, len) still reloads quietly.
    let meta = std::fs::metadata(&path).unwrap();
    std::fs::remove_dir(&path).unwrap();
    let body = "x".repeat(usize::try_from(meta.len()).unwrap());
    std::fs::write(&path, &body).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(meta.modified().unwrap())
        .unwrap();
    assert_eq!(
        tabs.editors[0].reload_or_flag_conflict(),
        ExternalChange::Reloaded
    );
    assert_eq!(tabs.editors[0].lines.join("\n"), body);

    // Unstatable parent (replaced by a file) reports ReloadFailed, not Deleted.
    let sub = dir.path().join("sub");
    std::fs::create_dir(&sub).unwrap();
    let nested = sub.join("f.txt");
    std::fs::write(&nested, "one\n").unwrap();
    let mut e = Editor::new();
    e.open(&nested).unwrap();
    std::fs::remove_dir_all(&sub).unwrap();
    std::fs::write(&sub, "a file now").unwrap();
    assert_eq!(e.reload_or_flag_conflict(), ExternalChange::ReloadFailed);
    assert!(!e.deleted_on_disk() && tab_label(&e) == "f.txt");
}

/// #900: deleted-on-disk reports once, marks `(deleted)`, clears on restore or
/// opening another file, and lets dirty deleted tabs recreate on explicit save
/// (not auto-save) without a disk conflict.
#[test]
fn deleted_on_disk_marks_tab_restores_reloads_and_recreates_on_explicit_save() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.txt");
    std::fs::write(&path, "alpha\n").unwrap();
    let mut e = Editor::new();
    e.open(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    assert_eq!(e.reload_or_flag_conflict(), ExternalChange::Deleted);
    assert_eq!(e.reload_or_flag_conflict(), ExternalChange::Unchanged);
    assert_eq!(
        (e.lines[0].as_str(), tab_label(&e).as_str()),
        ("alpha", "notes.txt (deleted)")
    );

    // Restoring file reloads and clears the `(deleted)` mark.
    std::fs::write(&path, "alpha, restored\n").unwrap();
    assert_eq!(e.reload_or_flag_conflict(), ExternalChange::Reloaded);
    assert_eq!(tab_label(&e), "notes.txt");

    // Reusing the editor for another file with identical (mtime, len) clears deleted mark.
    let b = dir.path().join("b.txt");
    std::fs::write(&b, "alpha, restored\n").unwrap();
    let stamp = std::fs::metadata(&path).unwrap().modified().unwrap();
    std::fs::File::options()
        .write(true)
        .open(&b)
        .unwrap()
        .set_modified(stamp)
        .unwrap();
    std::fs::remove_file(&path).unwrap();
    assert_eq!(e.reload_or_flag_conflict(), ExternalChange::Deleted);
    e.open(&b).unwrap();
    assert!(!e.deleted_on_disk() && tab_label(&e) == "b.txt");

    // Dirty deleted tab is not a conflict: auto-save skips it, explicit save recreates it.
    e.insert_str("my ");
    std::fs::remove_file(&b).unwrap();
    assert_eq!(e.reload_or_flag_conflict(), ExternalChange::Deleted);
    assert!(!e.disk_conflict && e.auto_save_to_disk().is_err() && !b.exists());
    assert_eq!(e.save_to_disk().unwrap(), SaveOutcome::Saved);
    assert_eq!(std::fs::read_to_string(&b).unwrap(), "my alpha, restored\n");
    assert!(!e.deleted_on_disk() && tab_label(&e) == "b.txt");
}

/// The field gesture behind the pdftoppm stderr fix: a PDF is open while
/// pdflatex rewrites it. Mid-write the file is truncated garbage - the
/// FS-sync sweep must fail quietly and keep the last good page, then
/// reload once the write completes.
#[test]
fn open_pdf_tab_keeps_last_good_page_through_a_mid_write_sweep() {
    if crate::pdf::detect_backend().is_none() {
        eprintln!("skipping: no PDF rasteriser installed");
        return;
    }
    let one_page_pdf = concat!(
        "%PDF-1.4\n",
        "1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n",
        "2 0 obj<</Type/Pages/Kids[3 0 R]/Count 1>>endobj\n",
        "3 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 200 200]/Contents 4 0 R>>endobj\n",
        "4 0 obj<</Length 27>>stream\n0 0 1 rg 10 10 100 100 re f\nendstream endobj\n",
        "trailer<</Root 1 0 R/Size 5>>\n%%EOF\n",
    );
    let bump_mtime = |path: &Path, secs: u64| {
        let newer = std::time::SystemTime::now() + std::time::Duration::from_secs(secs);
        std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(newer)
            .unwrap();
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("presentation.pdf");
    std::fs::write(&path, one_page_pdf).unwrap();
    let mut tabs = EditorTabs::new();
    tabs.open_pinned(&path).unwrap();
    settle_pdf_jobs(&mut tabs);
    let good_bytes = tabs
        .iter_tabs()
        .next()
        .unwrap()
        .image
        .as_ref()
        .expect("PDF page")
        .bytes
        .clone();

    std::fs::write(&path, b"%PDF-1.7\ntruncated mid-write, no xref").unwrap();
    bump_mtime(&path, 2);
    let report = tabs.reload_externally_changed_tabs(&|_| false);
    assert!(report.reloaded.is_empty() && report.conflicts.is_empty());
    settle_pdf_jobs(&mut tabs);
    assert_eq!(
        tabs.take_landed_reloads().failed,
        std::slice::from_ref(&path)
    );
    tabs.reload_externally_changed_tabs(&|_| false);
    settle_pdf_jobs(&mut tabs);
    assert!(tabs.take_landed_reloads().is_empty());
    assert_eq!(
        tabs.iter_tabs()
            .next()
            .unwrap()
            .image
            .as_ref()
            .unwrap()
            .bytes,
        good_bytes
    );

    std::fs::write(&path, one_page_pdf).unwrap();
    bump_mtime(&path, 4);
    tabs.reload_externally_changed_tabs(&|_| false);
    settle_pdf_jobs(&mut tabs);
    assert_eq!(
        tabs.take_landed_reloads().reloaded,
        std::slice::from_ref(&path)
    );
    assert!(tabs.iter_tabs().next().unwrap().image.is_some());
}

/// Let a PDF tab's work that runs off the UI thread land (#2824).
fn settle_pdf_jobs(ed: &mut Editor) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while ed.pdf_jobs.busy() {
        ed.poll_pdf_jobs();
        assert!(
            std::time::Instant::now() < deadline,
            "the PDF work must land; status: {}",
            ed.status
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// A page that lands after its tab moved on to another file is dropped
/// (#2824): it must never replace the picture now on screen.
#[test]
fn a_pdf_page_landing_after_the_tab_moved_on_is_dropped() {
    if crate::pdf::detect_backend().is_none() {
        eprintln!("skipping: no PDF rasteriser installed");
        return;
    }
    let two_page_pdf = concat!(
        "%PDF-1.4\n",
        "1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n",
        "2 0 obj<</Type/Pages/Kids[3 0 R 5 0 R]/Count 2>>endobj\n",
        "3 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 200 200]/Contents 4 0 R>>endobj\n",
        "4 0 obj<</Length 27>>stream\n0 0 1 rg 10 10 100 100 re f\nendstream endobj\n",
        "5 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 200 200]/Contents 6 0 R>>endobj\n",
        "6 0 obj<</Length 27>>stream\n1 0 0 rg 10 10 100 100 re f\nendstream endobj\n",
        "trailer<</Root 1 0 R/Size 7>>\n%%EOF\n",
    );
    let dir = tempfile::tempdir().unwrap();
    let pdf = dir.path().join("deck.pdf");
    std::fs::write(&pdf, two_page_pdf).unwrap();
    let png = dir.path().join("shot.png");
    std::fs::write(&png, png_of(4, 4, |_, _| [1, 2, 3, 255])).unwrap();
    let mut e = Editor::new();
    e.open(&pdf).unwrap();
    settle_pdf_jobs(&mut e);
    e.change_pdf_page(1);
    assert!(e.pdf_jobs.busy());
    e.open(&png).unwrap();
    let shown = e.image.as_ref().unwrap().bytes.clone();
    settle_pdf_jobs(&mut e);
    assert!(
        e.image
            .as_ref()
            .is_some_and(|i| i.pdf.is_none() && i.bytes == shown)
    );
}

/// Reading page 2 of a deck while pdflatex rebuilds the file: the
/// FS-sync reload must come back on page 2, not snap the reader to
/// page 1 and lose their place.
#[test]
fn pdf_reload_keeps_the_current_page() {
    if crate::pdf::detect_backend().is_none() {
        eprintln!("skipping: no PDF rasteriser installed");
        return;
    }
    let two_page_pdf = concat!(
        "%PDF-1.4\n",
        "1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n",
        "2 0 obj<</Type/Pages/Kids[3 0 R 5 0 R]/Count 2>>endobj\n",
        "3 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 200 200]/Contents 4 0 R>>endobj\n",
        "4 0 obj<</Length 27>>stream\n0 0 1 rg 10 10 100 100 re f\nendstream endobj\n",
        "5 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 200 200]/Contents 6 0 R>>endobj\n",
        "6 0 obj<</Length 27>>stream\n1 0 0 rg 10 10 100 100 re f\nendstream endobj\n",
        "trailer<</Root 1 0 R/Size 7>>\n%%EOF\n",
    );
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("deck.pdf");
    std::fs::write(&path, two_page_pdf).unwrap();
    let mut tabs = EditorTabs::new();
    tabs.open_pinned(&path).unwrap();
    settle_pdf_jobs(&mut tabs);
    tabs.change_pdf_page(1);
    settle_pdf_jobs(&mut tabs);
    assert_eq!(tabs.pdf_page(), Some(2));
    std::fs::write(&path, two_page_pdf).unwrap();
    let newer = std::time::SystemTime::now() + std::time::Duration::from_secs(2);
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(newer)
        .unwrap();
    let shown = tabs
        .iter_tabs()
        .next()
        .unwrap()
        .image
        .as_ref()
        .unwrap()
        .generation;
    let report = tabs.reload_externally_changed_tabs(&|_| false);
    assert!(report.reloaded.is_empty());
    assert_eq!(
        tabs.iter_tabs()
            .next()
            .unwrap()
            .image
            .as_ref()
            .unwrap()
            .generation,
        shown
    );
    settle_pdf_jobs(&mut tabs);
    assert_eq!(
        tabs.take_landed_reloads().reloaded,
        std::slice::from_ref(&path)
    );
    assert_ne!(
        tabs.iter_tabs()
            .next()
            .unwrap()
            .image
            .as_ref()
            .unwrap()
            .generation,
        shown
    );
    assert_eq!(tabs.pdf_page(), Some(2));
}

/// A PDF rebuilt again while its last rebuild still renders waits for it
/// (#2827): one reload renders at a time, and the sweep after it lands
/// renders the newer file, instead of a renderer per write piling up. A
/// rebuild that fails after the file has moved on is not said: the newer
/// one renders next.
#[test]
fn a_pdf_rebuilt_again_mid_reload_waits_for_the_reload_rendering() {
    if crate::pdf::detect_backend().is_none() {
        eprintln!("skipping: no PDF rasteriser installed");
        return;
    }
    let one_page_pdf = concat!(
        "%PDF-1.4\n",
        "1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n",
        "2 0 obj<</Type/Pages/Kids[3 0 R]/Count 1>>endobj\n",
        "3 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 200 200]/Contents 4 0 R>>endobj\n",
        "4 0 obj<</Length 27>>stream\n0 0 1 rg 10 10 100 100 re f\nendstream endobj\n",
        "trailer<</Root 1 0 R/Size 5>>\n%%EOF\n",
    );
    let rewrite = |path: &Path, secs: u64| {
        std::fs::write(path, one_page_pdf).unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(secs))
            .unwrap();
        Editor::disk_stamp_of(path)
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("deck.pdf");
    std::fs::write(&path, one_page_pdf).unwrap();
    let mut tabs = EditorTabs::new();
    tabs.open_pinned(&path).unwrap();
    settle_pdf_jobs(&mut tabs);
    let first = rewrite(&path, 2);
    *crate::pdf::FAIL_RASTERIZE_ONCE_FOR_TEST.lock().unwrap() = Some((path.clone(), 1));
    tabs.reload_externally_changed_tabs(&|_| false);
    assert!(tabs.pdf_jobs.reloading());
    let second = rewrite(&path, 4);
    assert_ne!(first, second);
    tabs.reload_externally_changed_tabs(&|_| false);
    assert_eq!(tabs.disk_stamp, first);
    settle_pdf_jobs(&mut tabs);
    assert!(tabs.take_landed_reloads().is_empty());
    tabs.reload_externally_changed_tabs(&|_| false);
    assert!(tabs.pdf_jobs.reloading() && tabs.disk_stamp == second);
    settle_pdf_jobs(&mut tabs);
    assert_eq!(
        tabs.take_landed_reloads().reloaded,
        std::slice::from_ref(&path)
    );
}

/// The transient arm of the rebuild race (#72): the reader is on page 2,
/// the file is rebuilt, and the rasterisation of THEIR page fails once
/// (a spawn refused under load). That failure must flow into the
/// failed-reload path — last good render, place kept — never leave a
/// half-restored tab sitting on page 1. The next sweep recovers.
#[test]
fn a_transient_page_render_failure_during_reload_keeps_the_readers_place() {
    if crate::pdf::detect_backend().is_none() {
        eprintln!("skipping: no PDF rasteriser installed");
        return;
    }
    let two_page_pdf = concat!(
        "%PDF-1.4\n",
        "1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n",
        "2 0 obj<</Type/Pages/Kids[3 0 R 5 0 R]/Count 2>>endobj\n",
        "3 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 200 200]/Contents 4 0 R>>endobj\n",
        "4 0 obj<</Length 27>>stream\n0 0 1 rg 10 10 100 100 re f\nendstream endobj\n",
        "5 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 200 200]/Contents 6 0 R>>endobj\n",
        "6 0 obj<</Length 27>>stream\n1 0 0 rg 10 10 100 100 re f\nendstream endobj\n",
        "trailer<</Root 1 0 R/Size 7>>\n%%EOF\n",
    );
    let bump_mtime = |path: &Path, secs: u64| {
        let newer = std::time::SystemTime::now() + std::time::Duration::from_secs(secs);
        std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(newer)
            .unwrap();
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("deck.pdf");
    std::fs::write(&path, two_page_pdf).unwrap();
    let mut tabs = EditorTabs::new();
    tabs.open_pinned(&path).unwrap();
    tabs.change_pdf_page(1);
    settle_pdf_jobs(&mut tabs);
    let good_bytes = tabs
        .iter_tabs()
        .next()
        .unwrap()
        .image
        .as_ref()
        .unwrap()
        .bytes
        .clone();
    std::fs::write(&path, two_page_pdf).unwrap();
    bump_mtime(&path, 2);
    *crate::pdf::FAIL_RASTERIZE_ONCE_FOR_TEST.lock().unwrap() = Some((path.clone(), 2));
    let report = tabs.reload_externally_changed_tabs(&|_| false);
    assert!(report.reloaded.is_empty());
    settle_pdf_jobs(&mut tabs);
    let landed = tabs.take_landed_reloads();
    assert!(landed.reloaded.is_empty() && landed.failed == [path.clone()]);
    assert_eq!(tabs.pdf_page(), Some(2));
    assert_eq!(
        tabs.iter_tabs()
            .next()
            .unwrap()
            .image
            .as_ref()
            .unwrap()
            .bytes,
        good_bytes
    );
    bump_mtime(&path, 4);
    tabs.reload_externally_changed_tabs(&|_| false);
    settle_pdf_jobs(&mut tabs);
    assert_eq!(
        tabs.take_landed_reloads().reloaded,
        std::slice::from_ref(&path)
    );
    assert_eq!(tabs.pdf_page(), Some(2));
}

/// `wrap_segments` handles short/empty/zero-width lines, space/punctuation/hard
/// breaks, wide CJK cell widths, per-row tab stops, and gapless tiling.
#[test]
fn wrap_segments_breaks_wide_chars_tab_stops_and_tiles_without_gaps() {
    set_tab_cells(4);
    type WordCase<'a> = (&'a str, &'a str, usize, &'a [(usize, usize)]);
    let cases: &[WordCase<'_>] = &[
        ("short", "hello", 20, &[(0, 5)]),
        ("empty", "", 20, &[(0, 0)]),
        ("zero width", "abc", 0, &[(0, 3)]),
        ("after space", "the quick brown", 10, &[(0, 10), (10, 15)]),
        ("hard break", "abcdefghij", 6, &[(0, 6), (6, 10)]),
        ("after slash", "abc/defgh", 6, &[(0, 4), (4, 9)]),
        ("wide progress width 1", "漢漢", 1, &[(0, 1), (1, 2)]),
        ("tab stop per row", "abcd\tef", 6, &[(0, 4), (4, 7)]),
        ("tab fits width 5", "ab\tc", 5, &[(0, 4)]),
        ("tab wraps width 4", "ab\tc", 4, &[(0, 3), (3, 4)]),
    ];
    for &(label, text, width, want) in cases {
        assert_eq!(wrap_segments(text, width), want, "{label}");
    }

    let cjk: String = std::iter::repeat_n('漢', 60).collect();
    let segs = wrap_segments(&cjk, 30);
    assert_eq!(segs.len(), 4);
    assert!(segs.iter().all(|&(s, e)| e - s == 15));

    let line = "alpha beta gamma delta epsilon zeta eta theta";
    let tiled = wrap_segments(line, 12);
    assert_eq!(
        (tiled.first().unwrap().0, tiled.last().unwrap().1),
        (0, line.chars().count())
    );
    assert!(tiled.windows(2).all(|p| p[0].1 == p[1].0));
}

/// Soft-wrap mode steps over collapsed folds on `move_down` and renders every
/// character of a wrapped CJK line.
#[test]
fn wrap_mode_skips_collapsed_fold_and_renders_all_cjk_chars() {
    let mut folded = editor_with("fn a() {\n    one\n    two\n}\nafter");
    folded.wrap_override = Some(true);
    folded.last_inner = Rect::new(0, 0, 40, 10);
    folded.toggle_fold(0);
    assert!(folded.is_line_hidden(1) && folded.is_line_hidden(2));
    folded.move_down();
    assert!(!folded.is_line_hidden(folded.cursor_row) && folded.is_line_hidden(1));

    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("a.md");
    let text: String = (0..60)
        .map(|i| char::from_u32(0x4e00 + i).unwrap())
        .collect();
    std::fs::write(&p, &text).unwrap();
    let mut e = Editor::new();
    e.open(&p).unwrap();
    e.wrap_override = Some(true);
    let buf = guide_buf(&mut e, 40, 12);
    let shown: String = (0..12)
        .flat_map(|y| (0..40).map(move |x| (x, y)))
        .map(|(x, y)| buf[(x, y)].symbol().to_string())
        .collect();
    for c in text.chars() {
        assert!(shown.contains(c), "{c} missing");
    }
}

/// `build_line_spans` emits 1 span with none or full-line highlights and 3
/// spans when a middle range is highlighted.
#[test]
fn build_line_spans_none_full_and_partial_highlights() {
    assert_eq!(build_line_spans("hello", &[], 0).len(), 1);
    assert_eq!(
        build_line_spans(
            "hello",
            &[HiSpan {
                start: 0,
                end: 5,
                style: Style::default()
            }],
            0
        )
        .len(),
        1
    );
    assert_eq!(
        build_line_spans(
            "abcde",
            &[HiSpan {
                start: 1,
                end: 3,
                style: Style::default()
            }],
            0
        )
        .len(),
        3
    );
}

/// `merge_overlay` lets semantic spans override base spans and fill gaps,
/// preserves comment tag spans under semantic `comment` tokens, still repaints
/// bold keywords, and returns base unchanged on an empty overlay.
#[test]
fn merge_overlay_precedence_gap_fill_comment_tag_and_bold_keyword() {
    // Empty overlay returns base.
    let simple = [HiSpan {
        start: 0,
        end: 4,
        style: Style::default(),
    }];
    assert_eq!(merge_overlay(&simple, &[]).len(), 1);

    // Semantic overlay wins on overlap and base fills surrounding gaps.
    let base_s = Style::default().fg(Color::Rgb(1, 1, 1));
    let over_s = Style::default().fg(Color::Rgb(2, 2, 2));
    let merged = merge_overlay(
        &[HiSpan {
            start: 0,
            end: 10,
            style: base_s,
        }],
        &[HiSpan {
            start: 3,
            end: 6,
            style: over_s,
        }],
    );
    assert_eq!(merged.len(), 3);
    assert_eq!(
        (merged[0].start, merged[0].end, merged[0].style.fg),
        (0, 3, Some(Color::Rgb(1, 1, 1)))
    );
    assert_eq!(
        (merged[1].start, merged[1].end, merged[1].style.fg),
        (3, 6, Some(Color::Rgb(2, 2, 2)))
    );
    assert_eq!(
        (merged[2].start, merged[2].end, merged[2].style.fg),
        (6, 10, Some(Color::Rgb(1, 1, 1)))
    );

    // Semantic comment covering a BOLD comment tag preserves the tag colour.
    let comment = Style::default().fg(Color::Rgb(0x65, 0x73, 0x7e));
    let tag = Style::default()
        .fg(Color::Rgb(0x4F, 0xC1, 0xFF))
        .add_modifier(Modifier::BOLD);
    let tagged = merge_overlay(
        &[
            HiSpan {
                start: 0,
                end: 3,
                style: comment,
            },
            HiSpan {
                start: 3,
                end: 7,
                style: tag,
            },
            HiSpan {
                start: 7,
                end: 9,
                style: comment,
            },
        ],
        &[HiSpan {
            start: 0,
            end: 9,
            style: comment,
        }],
    );
    assert!(
        tagged
            .iter()
            .any(|sp| sp.style.fg == Some(Color::Rgb(0x4F, 0xC1, 0xFF)))
    );

    // Semantic token still repaints a BOLD keyword (inactive-code dimming, etc.).
    let keyword = Style::default()
        .fg(Color::Rgb(0xc6, 0x78, 0xdd))
        .add_modifier(Modifier::BOLD);
    let inactive = Style::default().fg(Color::Rgb(0x5c, 0x63, 0x70));
    let dimmed = merge_overlay(
        &[HiSpan {
            start: 0,
            end: 2,
            style: keyword,
        }],
        &[HiSpan {
            start: 0,
            end: 9,
            style: inactive,
        }],
    );
    assert_eq!(
        dimmed.iter().map(|sp| sp.style).collect::<Vec<_>>(),
        [inactive]
    );
}

/// Selection endpoints, area checks, single/reversed/multiline/multibyte text,
/// multi-caret `selections_text`, `select_all`, and `mouse_down` zero-area anchor.
#[test]
fn editor_selection_normalised_area_text_multi_caret_and_select_all() {
    assert_eq!(
        EditorSelection {
            anchor: (5, 4),
            head: (2, 1)
        }
        .normalised(),
        ((2, 1), (5, 4))
    );
    assert_eq!(
        EditorSelection {
            anchor: (3, 9),
            head: (3, 2)
        }
        .normalised(),
        ((3, 2), (3, 9))
    );
    assert!(!EditorSelection::new(2, 5).has_area());
    assert!(
        EditorSelection {
            anchor: (2, 5),
            head: (2, 6)
        }
        .has_area()
    );

    let mut e = editor_with("hello world");
    e.cursor_col = 6;
    e.start_selection_at_cursor();
    assert!(!e.selection.unwrap().has_area());
    e.cursor_col = 11;
    e.extend_selection_to_cursor();
    assert_eq!(
        (
            e.selection.unwrap().anchor,
            e.selection.unwrap().head,
            e.selection_text().as_str()
        ),
        ((0, 6), (0, 11), "world")
    );
    e.clear_selection();
    assert!(e.selection.is_none());

    // Reversed, multiline, and multibyte selection_text.
    e.cursor_col = 11;
    e.start_selection_at_cursor();
    e.cursor_col = 6;
    e.extend_selection_to_cursor();
    assert_eq!(e.selection_text(), "world");

    let mut ml = editor_with("first line\nsecond line\nthird");
    ml.selection = Some(EditorSelection {
        anchor: (0, 6),
        head: (1, 6),
    });
    assert_eq!(ml.selection_text(), "line\nsecond");

    let mut mb = editor_with("héllo");
    mb.selection = Some(EditorSelection {
        anchor: (0, 1),
        head: (0, 3),
    });
    assert_eq!(mb.selection_text(), "él");

    // Multi-caret selections_text joins non-empty selections in buffer order.
    let mc = with_carets(
        &["let a = run();", "let b = run();", "let c = run();"],
        &[((2, 8), (2, 13)), ((0, 8), (0, 13)), ((1, 8), (1, 13))],
    );
    assert_eq!(mc.selections_text(), "run()\nrun()\nrun()");
    assert_eq!(
        with_carets(&["aa", "bb"], &[((0, 0), (0, 1)), ((1, 1), (1, 1))]).selections_text(),
        "a"
    );
    assert_eq!(
        with_carets(&["aa"], &[((0, 1), (0, 1))]).selections_text(),
        ""
    );

    // select_all spans entire buffer; mouse_down sets zero-area anchor.
    let mut all = editor_with("a\nbc\nd");
    all.select_all();
    assert_eq!(
        (
            all.selection.unwrap().normalised(),
            all.selection_text().as_str()
        ),
        (((0, 0), (2, 1)), "a\nbc\nd")
    );

    let mut click = editor_with("hello");
    click.last_inner = Rect::new(0, 0, 80, 25);
    click.last_gutter_width = 2;
    click.mouse_down(3, 0);
    assert_eq!(
        (
            click.cursor_col,
            click.selection.unwrap().anchor,
            click.selection.unwrap().has_area()
        ),
        (0, (0, 0), false)
    );
}

/// Deleting or replacing selections handles single-line, multi-line collapse,
/// empty/zero-area no-ops, and typing/backspace/delete-forward/paste replacement.
#[test]
fn selection_deletion_and_replacement_edits() {
    let mut one = editor_with("hello world");
    one.selection = Some(EditorSelection {
        anchor: (0, 5),
        head: (0, 11),
    });
    assert!(one.delete_selection());
    assert_eq!(
        (
            line_strs(&one.lines).as_slice(),
            one.cursor_row,
            one.cursor_col,
            one.selection,
            one.dirty
        ),
        (["hello"].as_slice(), 0, 5, None, true)
    );

    let mut multi = editor_with("first\nsecond\nthird");
    multi.selection = Some(EditorSelection {
        anchor: (0, 2),
        head: (2, 2),
    });
    assert!(multi.delete_selection());
    assert_eq!(
        (
            line_strs(&multi.lines).as_slice(),
            multi.cursor_row,
            multi.cursor_col
        ),
        (["fiird"].as_slice(), 0, 2)
    );

    let mut noop = editor_with("abc");
    assert!(!noop.delete_selection());
    noop.cursor_col = 1;
    noop.start_selection_at_cursor();
    assert!(!noop.delete_selection());

    let selected = || {
        let mut e = editor_with("hello world");
        e.selection = Some(EditorSelection {
            anchor: (0, 6),
            head: (0, 11),
        });
        e.cursor_col = 11;
        e
    };
    let mut ch = selected();
    ch.insert_char('X');
    assert_eq!(
        (line_strs(&ch.lines).as_slice(), ch.cursor_col, ch.selection),
        (["hello X"].as_slice(), 7, None)
    );

    let mut bs = selected();
    bs.backspace();
    assert_eq!(
        (line_strs(&bs.lines).as_slice(), bs.selection),
        (["hello "].as_slice(), None)
    );

    let mut del = selected();
    del.delete_forward();
    assert_eq!(
        (line_strs(&del.lines).as_slice(), del.selection),
        (["hello "].as_slice(), None)
    );

    let mut paste = selected();
    paste.insert_str("everyone");
    assert_eq!(
        (line_strs(&paste.lines).as_slice(), paste.selection),
        (["hello everyone"].as_slice(), None)
    );
}

#[test]
fn render_never_replaces_character_at_cursor() {
    let mut e = editor_with("hello");
    e.cursor_col = 2;
    e.focused = true;
    let buf = guide_buf(&mut e, 30, 5);
    let text_x = e.last_inner.x + e.last_gutter_width + 1;
    assert_eq!(buf[(text_x + 2, e.last_inner.y)].symbol(), "l");
}

/// #891: tabs render to tab stops across wrap modes, Tab Sizes (2/4/8), and
/// multi-codepoint emoji clusters, agreeing with caret screen pos, clicks, and `cursor_visual_col`.
#[test]
fn tabs_align_text_caret_clicks_across_tab_sizes_stops_and_emoji_clusters() {
    for wrap in [false, true] {
        let mut e = editor_with("x\ty\tz");
        e.wrap_override = Some(wrap);
        e.cursor_col = 4;
        let buf = guide_buf(&mut e, 30, 5);
        let tx = e.last_inner.x + e.last_gutter_width + 1;
        let y = e.last_inner.y;
        assert_eq!(row_text(&buf, y, tx, tx + 9), "x   y   z", "wrap {wrap}");
        let (cx, cy) = e.cursor_screen_pos().unwrap();
        assert_eq!(buf[(cx, cy)].symbol(), "z", "wrap {wrap}");
        assert_eq!(e.buffer_pos_at(tx + 4, y), Some((0, 2)), "wrap {wrap}");
    }

    for width in [2u32, 4, 8] {
        let mut e = editor_with("\t\tz");
        e.set_indent_style(IndentStyle {
            width,
            use_spaces: false,
        });
        e.wrap_override = Some(false);
        e.cursor_col = 2;
        let buf = guide_buf(&mut e, 40, 5);
        let tx = e.last_inner.x + e.last_gutter_width + 1;
        let y = e.last_inner.y;
        let z_cell = tx + 2 * width as u16;
        assert_eq!(buf[(z_cell, y)].symbol(), "z", "tab size {width}");
        assert_eq!(e.cursor_screen_pos(), Some((z_cell, y)));
        assert_eq!(e.buffer_pos_at(z_cell, y), Some((0, 2)));
    }

    // Tab stops align columns regardless of preceding text; visual col counts stops.
    let mut stops = editor_with(" *   bits\t\tmodifier\n *   is_text\tthe key\n\tx\nab\tc");
    stops.set_indent_style(IndentStyle {
        width: 8,
        use_spaces: false,
    });
    stops.wrap_override = Some(false);
    let buf = guide_buf(&mut stops, 60, 8);
    let tx = stops.last_inner.x + stops.last_gutter_width + 1;
    let y0 = stops.last_inner.y;
    let find = |r: u16, s: &str| (0..40).position(|dx| buf[(tx + dx, y0 + r)].symbol() == s);
    assert_eq!(
        (find(0, "m"), find(1, "k"), find(2, "x"), find(3, "c")),
        (Some(24), Some(20), Some(8), Some(8))
    );
    (stops.cursor_row, stops.cursor_col) = (3, 3);
    assert_eq!(stops.cursor_screen_pos(), Some((tx + 8, y0 + 3)));
    assert_eq!(stops.buffer_pos_at(tx + 8, y0 + 3), Some((3, 3)));
    assert_eq!(stops.buffer_pos_at(tx + 2, y0 + 3), Some((3, 2)));
    assert_eq!(stops.cursor_visual_col(), 9);
    (stops.cursor_row, stops.cursor_col) = (2, 1);
    assert_eq!(stops.cursor_visual_col(), 9);
    stops.cursor_col = 0;
    assert_eq!(stops.cursor_visual_col(), 1);

    // Tab after multi-codepoint emoji cluster (`👍🏽`, 2 cells) aligns at cell 4.
    for wrap in [false, true] {
        let mut em = editor_with("\u{1f44d}\u{1f3fd}\tX");
        em.set_indent_style(IndentStyle {
            width: 4,
            use_spaces: false,
        });
        em.wrap_override = Some(wrap);
        let buf = guide_buf(&mut em, 40, 4);
        let ex = em.last_inner.x + em.last_gutter_width + 1;
        let ey = em.last_inner.y;
        assert_eq!(buf[(ex + 4, ey)].symbol(), "X", "emoji wrap {wrap}");
        em.cursor_col = 3;
        assert_eq!(em.cursor_screen_pos(), Some((ex + 4, ey)));
        assert_eq!(em.buffer_pos_at(ex + 4, ey), Some((0, 3)));
        assert_eq!(em.cursor_visual_col(), 5);
    }
}

#[test]
fn a_line_of_tabs_wider_than_the_pane_can_scroll_to_its_tail() {
    let mut e = editor_with(&"\t".repeat(10));
    e.set_indent_style(IndentStyle {
        width: 8,
        use_spaces: false,
    });
    e.wrap_override = Some(false);
    let cols = e.content_cols(30);
    assert!(cols > 30, "got extent {cols}");
    let max_scroll = cols - 30;
    let tail: usize = 10 - max_scroll;
    assert!(tail * 8 <= 30 && (tail + 1) * 8 > 30);

    e.set_indent_style(IndentStyle {
        width: 2,
        use_spaces: false,
    });
    assert_eq!(e.content_cols(30), 10);

    e.lines = vec!["ab\tc".to_string()];
    e.set_indent_style(IndentStyle {
        width: 8,
        use_spaces: false,
    });
    assert_eq!(e.content_cols(5), 8);

    e.lines = vec!["\t\u{1f44d}\u{1f3fd}123456789".to_string()];
    e.set_indent_style(IndentStyle {
        width: 4,
        use_spaces: false,
    });
    assert_eq!(e.content_cols(10), 13);
}

#[test]
fn a_crowded_tab_strip_scrolls_and_stops_short_of_the_layout_icons() {
    let tmp = tempfile::tempdir().unwrap();
    let mut tabs = EditorTabs::new();
    for i in 0..12 {
        let f = tmp.path().join(format!("file_{i:02}.txt"));
        std::fs::write(&f, "x\n").unwrap();
        tabs.open_pinned(&f).unwrap();
    }
    let area = Rect::new(0, 0, 60, 10);
    let strip_right = 60 - 9;
    let draw = |tabs: &mut EditorTabs| {
        tabs.set_tab_reserved_right(9);
        let mut buf = Buffer::empty(area);
        ratatui::widgets::Widget::render(&mut *tabs, area, &mut buf);
    };
    let visible = |tabs: &EditorTabs| -> Vec<usize> {
        (0..12)
            .filter(|&i| tabs.tab_screen_x(i).is_some_and(|(_, w)| w > 0))
            .collect()
    };
    draw(&mut tabs);
    let vis = visible(&tabs);
    assert!(vis.contains(&11) && vis.len() < 12, "{vis:?}");
    for &i in &vis {
        let (x, w) = tabs.tab_screen_x(i).unwrap();
        assert!(x + w <= strip_right, "tab {i} runs under icons");
    }
    for _ in 0..12 {
        tabs.scroll_tabs(-1);
    }
    draw(&mut tabs);
    let vis = visible(&tabs);
    assert_eq!(
        (vis.first(), vis.contains(&11), tabs.active_index()),
        (Some(&0), false, 11)
    );
    tabs.select(0);
    draw(&mut tabs);
    assert!(visible(&tabs).contains(&0));
    tabs.select(11);
    draw(&mut tabs);
    assert!(visible(&tabs).contains(&11));
}

/// A preview tab at the end reopened on a file with a longer name keeps its
/// slot, the active index and the tab count, but its label no longer fits:
/// the strip scrolls so the active tab is still shown.
#[test]
fn a_preview_tab_reopened_on_a_longer_name_stays_in_view() {
    let tmp = tempfile::tempdir().unwrap();
    let mut tabs = EditorTabs::new();
    for i in 0..8 {
        let f = tmp.path().join(format!("file_{i:02}.txt"));
        std::fs::write(&f, "x\n").unwrap();
        tabs.open_pinned(&f).unwrap();
    }
    let short = tmp.path().join("a.txt");
    std::fs::write(&short, "x\n").unwrap();
    tabs.open_preview(&short).unwrap();
    let long = tmp.path().join("a_longer_preview_name.hpp");
    std::fs::write(&long, "x\n").unwrap();
    let area = Rect::new(0, 0, 60, 10);
    let draw = |tabs: &mut EditorTabs| {
        tabs.set_tab_reserved_right(9);
        let mut buf = Buffer::empty(area);
        ratatui::widgets::Widget::render(&mut *tabs, area, &mut buf);
    };
    draw(&mut tabs);
    let last = tabs.active_index();
    assert!(tabs.tab_screen_x(last).is_some_and(|(_, w)| w > 0));
    tabs.open_preview(&long).unwrap();
    assert_eq!(tabs.active_index(), last);
    draw(&mut tabs);
    assert!(tabs.tab_screen_x(last).is_some_and(|(_, w)| w > 0));
}

/// `cursor_screen_pos` maps inside/scrolled-off positions and handles soft-wrap
/// edge cases (blank line, EOL, wrap boundary, degenerate zero-width pane clamp).
#[test]
fn cursor_screen_pos_normal_scrolled_and_soft_wrap_edge_cases() {
    let mut normal = editor_with("hello\nworld");
    normal.last_inner = Rect::new(5, 7, 80, 25);
    normal.last_gutter_width = 2;
    (normal.cursor_row, normal.cursor_col) = (1, 3);
    assert_eq!(normal.cursor_screen_pos(), Some((11, 8)));

    let mut off = editor_with_lines(50);
    off.last_inner = Rect::new(0, 0, 40, 10);
    off.last_gutter_width = 3;
    off.scroll = 30;
    off.cursor_row = 5;
    assert_eq!(off.cursor_screen_pos(), None);

    // Soft wrap: blank line and EOL both show caret.
    let mut wrap = editor_with("hello\n\nworld");
    wrap.wrap_override = Some(true);
    render_at(&mut wrap, 30, 6);
    let tx = wrap.last_inner.x + wrap.last_gutter_width + 1;
    let y0 = wrap.last_inner.y;
    (wrap.cursor_row, wrap.cursor_col) = (1, 0);
    assert_eq!(wrap.cursor_screen_pos(), Some((tx, y0 + 1)), "blank line");
    (wrap.cursor_row, wrap.cursor_col) = (0, 5);
    assert_eq!(wrap.cursor_screen_pos(), Some((tx + 5, y0)), "EOL");

    // Wrap boundary maps to next row's first cell.
    let mut bnd = editor_with("aaaa bbbb cccc dddd eeee ffff gggg hhhh");
    bnd.wrap_override = Some(true);
    render_at(&mut bnd, 20, 6);
    let (_, start, _) = bnd.text_row(1).expect("wrapped second row");
    bnd.cursor_col = start;
    let bx = bnd.last_inner.x + bnd.last_gutter_width + 1;
    assert_eq!(bnd.cursor_screen_pos(), Some((bx, bnd.last_inner.y + 1)));

    // Degenerate zero-width column rejects out-of-pane caret cell.
    let mut narrow = editor_with("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
    narrow.wrap_override = Some(true);
    render_at(&mut narrow, 8, 5);
    let (_, s, end) = narrow.text_row(0).unwrap();
    assert_eq!((s, end), (0, 40));
    narrow.cursor_col = 20;
    assert_eq!(narrow.cursor_screen_pos(), None);
}

/// Undo restores buffer, cursor, and clean dirty flag; coalesces consecutive
/// typing; breaks coalescing across movement and backspace; and treats paste
/// and selection replacement as atomic undo steps.
#[test]
fn undo_coalescing_boundaries_paste_selection_and_dirty_restore() {
    let mut e = editor_with("abc");
    assert!(!e.undo());
    e.cursor_col = 3;
    e.insert_char('d');
    assert!(e.dirty && e.lines[0] == "abcd");
    assert!(e.undo());
    assert!(!e.dirty && e.lines[0] == "abc" && e.cursor_col == 3);

    // Consecutive typed chars coalesce into one undo step.
    let mut typed = editor_with("");
    for c in "hi!".chars() {
        typed.insert_char(c);
    }
    assert!(typed.undo() && typed.lines[0].is_empty());

    // Movement breaks coalescing.
    let mut moved = editor_with("abc");
    moved.cursor_col = 3;
    moved.insert_char('d');
    moved.move_left();
    moved.insert_char('z');
    assert!(moved.undo() && moved.lines[0] == "abcd");
    assert!(moved.undo() && moved.lines[0] == "abc");

    // Backspace breaks coalescing.
    let mut bs = editor_with("abc");
    bs.cursor_col = 3;
    bs.insert_char('d');
    bs.backspace();
    bs.insert_char('e');
    assert!(bs.undo() && bs.lines[0] == "abc");
    assert!(bs.undo() && bs.lines[0] == "abcd");
    assert!(bs.undo() && bs.lines[0] == "abc");

    // Paste and selection replacement each undo in one step.
    let mut paste = editor_with("abc");
    paste.cursor_col = 3;
    paste.insert_str("XYZ");
    assert!(paste.undo() && paste.lines[0] == "abc");

    let mut sel = editor_with("hello world");
    sel.selection = Some(EditorSelection {
        anchor: (0, 6),
        head: (0, 11),
    });
    sel.cursor_col = 11;
    sel.insert_char('X');
    assert!(sel.undo() && sel.lines[0] == "hello world");
}

/// Boxed-theme search highlight paints all case-insensitive matches yellow
/// without bleeding to adjacent cells, and paints nothing when unset.
#[test]
fn render_search_highlight_boxed_matches_case_insensitive_and_unset() {
    let yellow = Color::Rgb(0xff, 0xd7, 0x4a);

    let mut e = editor_with("alpha needle bravo needle zulu");
    e.theme = crate::theme::Theme::BLACK;
    e.set_search_highlight(Some("needle".into()));
    e.focused = true;
    let buf = guide_buf(&mut e, 60, 3);
    let tx = e.last_inner.x + e.last_gutter_width + 1;
    let y = e.last_inner.y;
    for col in (6..12u16).chain(19..25u16) {
        assert_eq!(buf[(tx + col, y)].bg, yellow, "match col {col}");
    }
    assert_ne!(buf[(tx + 5, y)].bg, yellow);
    assert_ne!(buf[(tx + 12, y)].bg, yellow);

    // Unset leaves no yellow cells.
    e.set_search_highlight(None);
    let buf = guide_buf(&mut e, 60, 3);
    for col in 0..30u16 {
        assert_ne!(buf[(tx + col, y)].bg, yellow);
    }

    // Case-insensitive matching lights both `Foo` and `FOO`.
    let mut ci = editor_with("Foo bar FOO baz");
    ci.theme = crate::theme::Theme::BLACK;
    ci.set_search_highlight(Some("foo".into()));
    ci.focused = true;
    let buf = guide_buf(&mut ci, 40, 3);
    let cix = ci.last_inner.x + ci.last_gutter_width + 1;
    let ciy = ci.last_inner.y;
    for col in (0..3u16).chain(8..11u16) {
        assert_eq!(buf[(cix + col, ciy)].bg, yellow, "ci col {col}");
    }
}

/// Selection occurrence highlighting paints sibling matches in occurrence blue
/// while keeping the selection band on the selected match, and skips whitespace
/// and multiline selections.
#[test]
fn render_selection_occurrence_highlights_and_filters() {
    let mut e = editor_with("alpha needle bravo needle zulu");
    e.selection = Some(EditorSelection {
        anchor: (0, 6),
        head: (0, 12),
    });
    e.focused = true;
    let buf = guide_buf(&mut e, 60, 3);
    let tx = e.last_inner.x + e.last_gutter_width + 1;
    let y = e.last_inner.y;
    let occ = e.theme.ui(Color::Rgb(0x37, 0x61, 0x8e));
    let sel = e.theme.ui(Color::Rgb(0x26, 0x4f, 0x78));
    for col in 6..12u16 {
        assert_eq!(buf[(tx + col, y)].bg, sel);
    }
    for col in 19..25u16 {
        assert_eq!(buf[(tx + col, y)].bg, occ);
    }
    assert_ne!(buf[(tx + 18, y)].bg, occ);

    let mut ws = editor_with("a  b  c  d");
    ws.selection = Some(EditorSelection {
        anchor: (0, 1),
        head: (0, 3),
    });
    assert_eq!(ws.selection_occurrence_needle(), None);
    let buf = guide_buf(&mut ws, 40, 3);
    let wx = ws.last_inner.x + ws.last_gutter_width + 1;
    for col in 0..10u16 {
        assert_ne!(
            buf[(wx + col, ws.last_inner.y)].bg,
            Color::Rgb(0x37, 0x61, 0x8e)
        );
    }

    let mut ml = editor_with("needle\nneedle");
    ml.selection = Some(EditorSelection {
        anchor: (0, 0),
        head: (1, 6),
    });
    assert_eq!(ml.selection_occurrence_needle(), None);
}

/// Croft Loch tints find matches amber (stronger for active match, >=4.5:1
/// contrast, no bold), paints none when unset, and layers find tints over occurrence grey.
#[test]
fn croft_loch_find_tints_amber_active_unset_and_over_occurrences() {
    use crate::widgets::surface;
    let mut e = editor_with("alpha needle bravo needle zulu");
    let t = crate::theme::tones(e.theme).expect("Croft Loch default");
    e.set_search_highlight(Some("needle".into()));
    e.active_search_match = Some((0, 19, 6));
    e.focused = true;
    let buf = guide_buf(&mut e, 60, 3);
    let tx = e.last_inner.x + e.last_gutter_width + 1;
    let y = e.last_inner.y;
    let row = buf[(tx + 5, y)].bg;
    let tint = |active: bool| {
        surface::match_style(Style::default().bg(row), t, e.theme, active)
            .bg
            .unwrap()
    };
    assert_ne!(tint(false), Color::Rgb(0xff, 0xd7, 0x4a));
    let lum = |c: Color| match c {
        Color::Rgb(r, g, b) => crate::theme::contrast_ratio((r, g, b), (0, 0, 0)),
        _ => 0.0,
    };
    assert!(lum(tint(true)) > lum(tint(false)) + 0.5);
    for (cols, active) in [(6..12u16, false), (19..25u16, true)] {
        for col in cols {
            let cell = &buf[(tx + col, y)];
            assert_eq!(cell.bg, tint(active), "col {col}");
            let (Color::Rgb(fr, fg, fb), Color::Rgb(br, bg, bb)) = (cell.fg, cell.bg) else {
                panic!("RGB inks");
            };
            assert!(crate::theme::contrast_ratio((fr, fg, fb), (br, bg, bb)) >= 4.5);
            assert!(!cell.modifier.contains(Modifier::BOLD));
        }
    }
    assert_eq!(buf[(tx + 12, y)].bg, row);

    // Unset search highlight paints no amber tint.
    e.set_search_highlight(None);
    let buf = guide_buf(&mut e, 40, 3);
    assert_eq!(glyphs_where(&e, &buf, loch_find_tint), "");

    // Find tint layers on top of occurrence grey while keeping >=4.5:1 legibility.
    let mut over = editor_with("config here");
    over.path = Some(PathBuf::from("/x/a.rs"));
    over.set_search_highlight(Some("config".into()));
    over.occurrences = vec![(0, 0, 6, false)];
    let buf = guide_buf(&mut over, 40, 5);
    assert_eq!(glyphs_where(&over, &buf, loch_find_tint), "config");
    let occ = over.theme.occurrence_bg();
    assert_eq!(glyphs_where(&over, &buf, |c| c.bg == occ), "");
    let oy = over.last_inner.y;
    let ox = over.last_inner.x + over.last_gutter_width + 1;
    let (Color::Rgb(fr, fg, fb), Color::Rgb(br, bg, bb)) = (buf[(ox, oy)].fg, buf[(ox, oy)].bg)
    else {
        panic!("RGB inks");
    };
    assert!(crate::theme::contrast_ratio((fr, fg, fb), (br, bg, bb)) >= 4.5);
}

/// Diff tabs replace a blank initial tab or insert alongside open tabs, format
/// file vs synthetic git-diff tab labels, and expose full paths in `tab_full_path`.
#[test]
fn diff_tabs_open_replace_or_insert_labels_and_full_path_tooltips() {
    let dir = tempfile::tempdir().unwrap();
    let f1 = dir.path().join("left.ts");
    let f2 = dir.path().join("right.ts");
    std::fs::write(&f1, "alpha\nbravo\ncharlie\n").unwrap();
    std::fs::write(&f2, "alpha\nBRAVO\ncharlie\n").unwrap();

    // Untitled buffer has None full path; open_diff replaces blank initial tab.
    let mut t = EditorTabs::new();
    assert_eq!(t.tab_full_path(0), None);
    t.open_diff(&f1, &f2).unwrap();
    assert_eq!(t.tab_count(), 1);
    let diff = t.editors[0].diff.as_ref().unwrap();
    assert_eq!(
        (
            line_strs(&diff.left_lines).as_slice(),
            line_strs(&diff.right_lines).as_slice(),
            diff.rows.len()
        ),
        (
            ["alpha", "bravo", "charlie"].as_slice(),
            ["alpha", "BRAVO", "charlie"].as_slice(),
            3
        )
    );
    assert_eq!(tab_label(&t.editors[0]), "left.ts \u{2194} right.ts");
    let tip = t.tab_full_path(0).unwrap();
    assert!(
        tip.contains(&*f1.to_string_lossy())
            && tip.contains(&*f2.to_string_lossy())
            && tip.contains('\u{2194}')
    );

    // With an open file, open_diff inserts a new tab; regular file tooltip is its full path.
    let mut with_file = EditorTabs::new();
    with_file.open_pinned(&f1).unwrap();
    assert_eq!(
        with_file.tab_full_path(0).as_deref(),
        Some(f1.to_string_lossy().as_ref())
    );
    with_file.open_diff(&f1, &f2).unwrap();
    assert_eq!(with_file.tab_count(), 2);
    assert!(with_file.editors[with_file.active_index()].diff.is_some());

    // Synthetic single-sided git diff omits `↔ null`.
    let mut git = EditorTabs::new();
    git.open_git_diff_side_by_side(
        Path::new("git diff master"),
        "diff --git a/x b/x\n@@ -1 +1 @@\n-old\n+new\n",
    )
    .unwrap();
    assert_eq!(
        tab_label(&git.editors[git.active_index()]),
        "git diff master"
    );
}

/// Diff header paints clickable `‹`/`›` navigation arrows at the right edge
/// and non-diff renders clear stale arrow hit rects.
#[test]
fn diff_header_arrows_populate_and_clear_on_non_diff_render() {
    let f1 = NamedTempFile::new().unwrap();
    let f2 = NamedTempFile::new().unwrap();
    std::fs::write(f1.path(), "alpha\nbravo\ncharlie\n").unwrap();
    std::fs::write(f2.path(), "alpha\nBRAVO\ncharlie\n").unwrap();
    let mut t = EditorTabs::new();
    t.open_diff(f1.path(), f2.path()).unwrap();
    let i = t.active_index();
    t.editors[i].focused = true;
    let buf = guide_buf(&mut t.editors[i], 80, 20);
    let ed = &t.editors[i];
    assert!(ed.diff_prev_arrow.width > 0 && ed.diff_next_arrow.width > 0);
    assert_eq!(
        buf[(ed.diff_prev_arrow.x, ed.diff_prev_arrow.y)].symbol(),
        "\u{2039}"
    );
    assert_eq!(
        buf[(ed.diff_next_arrow.x, ed.diff_next_arrow.y)].symbol(),
        "\u{203a}"
    );
    assert_eq!(ed.diff_prev_arrow.y, ed.diff_next_arrow.y);
    assert!(ed.diff_prev_arrow.x < ed.diff_next_arrow.x);
    assert!(ed.diff_next_arrow.x < ed.last_inner.x + ed.last_inner.width);

    // Non-diff render clears stale arrow hit rects.
    let mut plain = Editor::new();
    plain.open(f1.path()).unwrap();
    plain.diff_prev_arrow = Rect::new(30, 0, 1, 1);
    plain.diff_next_arrow = Rect::new(32, 0, 1, 1);
    render_at(&mut plain, 40, 10);
    assert_eq!(
        (plain.diff_prev_arrow, plain.diff_next_arrow),
        (Rect::default(), Rect::default())
    );
}

/// Diff hit-testing maps left/right clicks (including across tab stops),
/// `diff_caret_screen_pos` inverts hit-testing, and diff selection paints its band.
#[test]
fn diff_hit_test_caret_tabs_and_selection_band() {
    use crate::widgets::diff::DiffSide;
    let f1 = NamedTempFile::new().unwrap();
    let f2 = NamedTempFile::new().unwrap();
    std::fs::write(f1.path(), "alpha\nbravo\ncharlie\n").unwrap();
    std::fs::write(f2.path(), "alpha\nBRAVO\ncharlie\n").unwrap();
    let mut t = EditorTabs::new();
    t.open_diff(f1.path(), f2.path()).unwrap();
    let i = t.active_index();
    t.editors[i].focused = true;
    render_at(&mut t.editors[i], 80, 10);

    let inner = t.editors[i].last_inner;
    let body_top = inner.y + 1;
    let diff = t.editors[i].diff.as_ref().unwrap();
    let l_gutter = (diff.left_lines.len() + 1).to_string().len() as u16 + 1;
    let l_text_x = inner.x + l_gutter + 2;
    let r_gutter = (diff.right_lines.len() + 1).to_string().len() as u16 + 1;
    let r_text_x = inner.x + inner.width / 2 + 1 + r_gutter + 2;

    assert_eq!(
        crate::widgets::editor::diff_hit_test(diff, inner, l_text_x + 2, body_top + 1),
        Some((DiffSide::Left, 1, 2))
    );
    assert_eq!(
        crate::widgets::editor::diff_hit_test(diff, inner, r_text_x + 3, body_top + 1),
        Some((DiffSide::Right, 1, 3))
    );

    t.editors[i]
        .diff
        .as_mut()
        .unwrap()
        .start_selection(DiffSide::Right, 1, 3);
    assert_eq!(
        t.editors[i].diff_caret_screen_pos(),
        Some((r_text_x + 3, body_top + 1))
    );

    // Selection band paints across left column.
    let diff_mut = t.editors[i].diff.as_mut().unwrap();
    diff_mut.start_selection(DiffSide::Left, 1, 0);
    diff_mut.extend_selection_to(1, 5);
    let buf = guide_buf(&mut t.editors[i], 80, 10);
    let band_bg = t.editors[i].theme.ui(Color::Rgb(0x26, 0x4f, 0x78));
    for col in 0..5u16 {
        assert_eq!(
            buf[(l_text_x + col, inner.y + 2)].bg,
            band_bg,
            "sel col {col}"
        );
    }

    // Tab-indented diff maps clicks & caret through Tab Size cells.
    std::fs::write(f1.path(), "\tx\n").unwrap();
    std::fs::write(f2.path(), "\ty\n").unwrap();
    let mut tabs = EditorTabs::new();
    tabs.open_diff(f1.path(), f2.path()).unwrap();
    let j = tabs.active_index();
    tabs.editors[j].set_indent_style(IndentStyle {
        width: 4,
        use_spaces: false,
    });
    render_at(&mut tabs.editors[j], 80, 10);
    let t_inner = tabs.editors[j].last_inner;
    let t_diff = tabs.editors[j].diff.as_ref().unwrap();
    let tl_x = t_inner.x + ((t_diff.left_lines.len() + 1).to_string().len() as u16 + 1) + 2;
    let t_top = t_inner.y + 1;
    assert_eq!(
        crate::widgets::editor::diff_hit_test(t_diff, t_inner, tl_x + 4, t_top),
        Some((DiffSide::Left, 0, 1))
    );
    assert_eq!(
        crate::widgets::editor::diff_hit_test(t_diff, t_inner, tl_x + 2, t_top),
        Some((DiffSide::Left, 0, 0))
    );
    tabs.editors[j]
        .diff
        .as_mut()
        .unwrap()
        .start_selection(DiffSide::Left, 0, 1);
    assert_eq!(
        tabs.editors[j].diff_caret_screen_pos(),
        Some((tl_x + 4, t_top))
    );
}

/// Render a side-by-side diff of `left` vs `right` into an 80x10 buffer.
fn render_wide_diff(left: &str, right: &str) -> (ratatui::buffer::Buffer, Rect, u16) {
    let f1 = NamedTempFile::new().unwrap();
    let f2 = NamedTempFile::new().unwrap();
    std::fs::write(f1.path(), left).unwrap();
    std::fs::write(f2.path(), right).unwrap();
    let mut t = EditorTabs::new();
    t.open_diff(f1.path(), f2.path()).unwrap();
    let idx = t.active_index();
    let area = Rect::new(0, 0, 80, 10);
    let mut buf = Buffer::empty(area);
    ratatui::widgets::Widget::render(&mut t.editors[idx], area, &mut buf);
    let inner = t.editors[idx].last_inner;
    let r_gutter = (t.editors[idx].diff.as_ref().unwrap().right_lines.len() + 1)
        .to_string()
        .len() as u16
        + 1;
    let r_text_x = inner.x + inner.width / 2 + 1 + r_gutter + 2;
    (buf, inner, r_text_x)
}

fn row_text(buf: &ratatui::buffer::Buffer, y: u16, from: u16, to: u16) -> String {
    (from..to).map(|x| buf[(x, y)].symbol()).collect()
}

/// The x of the left text column and the row showing `left_text` in a
/// diff rendered by [`render_wide_diff`].
fn left_text_at(
    buf: &ratatui::buffer::Buffer,
    inner: Rect,
    lines: usize,
    left_text: &str,
) -> (u16, u16) {
    let l_text_x = inner.x + (lines + 1).to_string().len() as u16 + 1 + 2;
    let y = (inner.y..inner.bottom())
        .find(|&y| row_text(buf, y, l_text_x, inner.x + inner.width / 2).starts_with(left_text))
        .expect("the changed row is drawn");
    (l_text_x, y)
}

/// The inks the default theme's diff view paints with, for the
/// tests that check where a mark lands rather than what it looks like.
fn default_inks() -> DiffInks {
    diff_inks(crate::theme::Theme::default())
}

/// #1351, #1248: intraline marks highlight exact changed chars (skipping
/// wholesale rewrites), flag off-screen changes with `›`, align after wide CJK
/// chars, and clip wide side-by-side diffs cleanly at the center seam.
#[test]
fn diff_intraline_marks_rewritten_skip_offscreen_edge_and_wide_alignment() {
    let inks = default_inks();

    // 1-char edit marks only that char on each side.
    let (buf, inner, rx) = render_wide_diff("x\nbackoff=1.5\n", "x\nbackoff=2.5\n");
    let (lx, y) = left_text_at(&buf, inner, 2, "backoff=1.5");
    assert_eq!(
        (buf[(lx + 8, y)].symbol(), buf[(lx + 8, y)].bg),
        ("1", inks.intraline_removed)
    );
    assert_eq!(
        (buf[(rx + 8, y)].symbol(), buf[(rx + 8, y)].bg),
        ("2", inks.intraline_added)
    );
    for col in [0u16, 7, 9, 10] {
        assert_ne!(buf[(lx + col, y)].bg, inks.intraline_removed);
        assert_ne!(buf[(rx + col, y)].bg, inks.intraline_added);
    }

    // Wholesale rewrite emits zero intraline marks.
    let (buf, inner, _) = render_wide_diff("x\nalpha beta gamma\n", "x\nquite other words\n");
    let marked = (inner.y..inner.bottom())
        .flat_map(|y| (inner.x..inner.right()).map(move |x| (x, y)))
        .filter(|&p| buf[p].bg == inks.intraline_removed || buf[p].bg == inks.intraline_added)
        .count();
    assert_eq!(marked, 0);

    // Off-screen change past right edge shows `›` marker.
    let long = |v: &str| {
        format!("TIMEOUT_SECONDS = compute_timeout(base=30, retries=3, backoff={v}, jitter=True)")
    };
    let (buf, inner, rx) = render_wide_diff(
        &format!("x\n{}\n", long("1.5")),
        &format!("x\n{}\n", long("2.5")),
    );
    let (_, y) = left_text_at(&buf, inner, 2, "TIMEOUT_SECONDS");
    let edge = inner.right() - 1;
    assert!(rx + 64 > edge);
    assert_eq!(
        (buf[(edge, y)].symbol(), buf[(edge, y)].bg),
        ("\u{203a}", inks.intraline_added)
    );

    // Wide chars before the change keep mark on cell 6 (`日本語` = 6 cells).
    let (buf, inner, rx) = render_wide_diff("x\n日本語a\n", "x\n日本語b\n");
    let (_, y) = left_text_at(&buf, inner, 2, "日");
    assert_eq!(
        (buf[(rx + 6, y)].symbol(), buf[(rx + 6, y)].bg),
        ("b", inks.intraline_added)
    );
    for col in 0..6u16 {
        assert_ne!(buf[(rx + col, y)].bg, inks.intraline_added);
    }

    // Wide CJK lines clip at the seam without bleeding across halves.
    let left = "# 项目\n这是一个轻量级的终端编辑器，支持多种编程语言和版本控制功能。\nend\n";
    let right = "# 项目\n这是一个高性能的终端编辑器，支持多种编程语言和版本控制功能。\nend\n";
    let (buf, inner, rx) = render_wide_diff(left, right);
    let seam_x = inner.x + inner.width / 2;
    for y in inner.y + 1..inner.y + 4 {
        assert_eq!(buf[(seam_x, y)].symbol(), inks.seam.0);
    }
    let changed = (inner.y..inner.bottom())
        .find(|&y| row_text(&buf, y, rx, inner.right()).contains('高'))
        .expect("changed right line");
    assert_eq!(buf[(rx, changed)].symbol(), "这");
    assert!(!row_text(&buf, changed, inner.x, seam_x).contains('高'));
}

/// #891: `clip_pad_cells` never splits wide chars and matches narrow clipping;
/// emoji clusters size tabs and intraline marks as whole graphemes; diff syntax
/// and intraline marks follow tab stops.
#[test]
fn diff_clip_pad_emoji_clusters_and_tab_stop_alignment() {
    assert_eq!(clip_pad_cells("日本語", 0, 5), "日本 ");
    assert_eq!(clip_pad_cells("日本語", 1, 6), "本語  ");
    assert_eq!(clip_pad_cells("ab日", 0, 3), "ab ");
    assert_eq!(clip_pad_cells("abcdef", 2, 3), "cde");
    assert_eq!(clip_pad_cells("ab", 0, 4), "ab  ");
    assert_eq!(clip_pad_cells("abc", 5, 2), "  ");

    // Emoji cluster + tab stop.
    set_tab_cells(4);
    let em_line = "\u{1f44d}\u{1f3fd}\tX";
    assert_eq!(clip_pad_cells(em_line, 0, 6), "\u{1f44d}\u{1f3fd}  X ");
    assert_eq!(char_at_cell_from(em_line, 0, 4), 3);

    // Intraline edit to a skin-tone modifier marks the entire grapheme cluster.
    let mut buf = Buffer::empty(Rect::new(0, 0, 6, 1));
    paint_intraline_range(
        &mut buf,
        0,
        0,
        6,
        "a\u{1f44d}\u{1f3fd}b",
        0,
        (2, 3),
        Color::Red,
        Color::White,
        None,
    );
    let marked: Vec<bool> = (0..6).map(|x| buf[(x, 0)].bg == Color::Red).collect();
    assert_eq!(marked, [false, true, true, false, false, false]);
    assert_ne!(buf[(5, 0)].symbol(), "\u{203a}");

    // Diff syntax follows tab stops.
    let mut sbuf = Buffer::empty(Rect::new(0, 0, 8, 1));
    paint_diff_syntax(
        &mut sbuf,
        0,
        0,
        8,
        "a\tb",
        0,
        &[HiSpan::new(2, 3, Style::default().fg(Color::Red))],
        DiffInkLift::new(None, Color::Reset),
    );
    assert_eq!(clip_pad_cells("a\tb", 0, 8), "a   b   ");
    assert_eq!(
        (sbuf[(4, 0)].fg, sbuf[(5, 0)].fg),
        (Color::Red, Color::Reset)
    );

    // Side-by-side diff expands tabs at Tab Size 4 and marks the changed char at col 8.
    set_tab_cells(1);
    assert_eq!(clip_pad_cells("\tx", 0, 4), " x  ");
    let (buf, inner, _) = render_wide_diff("x\n\tn = 1\n", "x\n\tn = 2\n");
    let (lx, y) = left_text_at(&buf, inner, 2, "    n = 1");
    assert_eq!(
        (buf[(lx + 8, y)].symbol(), buf[(lx + 8, y)].bg),
        ("1", default_inks().intraline_removed)
    );
}

/// #2020: diff view paints language syntax colors over unchanged/removed/added
/// row backgrounds, while grammarless files keep red/green-leaning diff inks.
#[test]
fn diff_syntax_coloring_and_plain_fallback_inks() {
    let file = |text: &str| {
        let f = tempfile::Builder::new().suffix(".rs").tempfile().unwrap();
        std::fs::write(f.path(), text).unwrap();
        f
    };
    let f1 = file("fn main() {\n    let x = 1;\n}\n");
    let f2 = file("fn main() {\n    let x = 2;\n}\n");
    let mut t = EditorTabs::new();
    t.open_diff(f1.path(), f2.path()).unwrap();
    let idx = t.active_index();
    t.editors[idx].diff.as_mut().unwrap().colour_syntax(None);
    let buf = guide_buf(&mut t.editors[idx], 80, 10);
    let ed = &t.editors[idx];
    let inner = ed.last_inner;
    let (lx, unchanged) = left_text_at(&buf, inner, 3, "fn main() {");
    assert_ne!(buf[(lx, unchanged)].fg, buf[(lx + 3, unchanged)].fg);
    let (_, changed) = left_text_at(&buf, inner, 3, "    let x = 1;");
    let rx = inner.x + inner.width / 2 + 1 + 2 + 2;
    assert_eq!(row_text(&buf, changed, rx, rx + 14), "    let x = 2;");
    let DiffInks {
        removed_bg,
        added_bg,
        ..
    } = diff_inks(ed.theme);
    for (x, bg) in [(lx, removed_bg), (rx, added_bg)] {
        let kw = &buf[(x + 4, changed)];
        let name = &buf[(x + 8, changed)];
        assert_eq!((kw.symbol(), kw.bg, name.bg), ("l", bg, bg));
        assert_ne!(kw.fg, name.fg);
    }

    // Grammarless plain text keeps red-leaning removed and green-leaning added inks.
    let (pbuf, pinner, prx) = render_wide_diff("x\nold line\n", "x\nnew line\n");
    let (plx, py) = left_text_at(&pbuf, pinner, 2, "old line");
    let inks = default_inks();
    assert_eq!(
        (pbuf[(plx + 4, py)].fg, pbuf[(prx + 4, py)].fg),
        (inks.removed_fg, inks.added_fg)
    );
    let Color::Rgb(rr, rg, _) = pbuf[(plx, py)].fg else {
        panic!("RGB")
    };
    let Color::Rgb(ar, ag, _) = pbuf[(prx, py)].fg else {
        panic!("RGB")
    };
    assert!(rr > rg && ag > ar);
}

/// A two-file diff of a one-line change plus an inserted line, drawn
/// 80 by 10 under `theme` with the pointer at `pointer`; returns the
/// buffer, the inner rect and the arrows' hit rects.
fn render_diff_in(
    theme: crate::theme::Theme,
    pointer: Option<(u16, u16)>,
) -> (ratatui::buffer::Buffer, Rect, (Rect, Rect)) {
    let f1 = tempfile::Builder::new().suffix(".txt").tempfile().unwrap();
    let f2 = tempfile::Builder::new().suffix(".txt").tempfile().unwrap();
    std::fs::write(f1.path(), "keep\nbackoff=1.5\ntail\n").unwrap();
    std::fs::write(f2.path(), "keep\nbackoff=2.5\nnew line\ntail\n").unwrap();
    let mut t = EditorTabs::new();
    t.open_diff(f1.path(), f2.path()).unwrap();
    let idx = t.active_index();
    t.editors[idx].theme = theme;
    t.editors[idx].pointer = pointer;
    let area = Rect::new(0, 0, 80, 10);
    let mut buf = Buffer::empty(area);
    ratatui::widgets::Widget::render(&mut t.editors[idx], area, &mut buf);
    let ed = &t.editors[idx];
    (buf, ed.last_inner, (ed.diff_prev_arrow, ed.diff_next_arrow))
}

/// #964: rendering a raw commit diff paints real hunk line numbers (122, not
/// 12) in both gutters and paints commit / `diff --git` / `@@` metadata rows
/// once as unnumbered banners instead of numbered duplicated file lines.
#[test]
fn render_diff_paints_real_hunk_line_numbers_and_unnumbered_banners() {
    let raw = concat!(
        "commit 1234567\n",
        "Author: Alice\n",
        "diff --git a/handlers.py b/handlers.py\n",
        "@@ -119,4 +119,4 @@\n",
        " def f41():\n",
        "     x = 1\n",
        " \n",
        "-    return 41\n",
        "+    return 41 * 2\n",
    );
    let mut ed = Editor::new();
    ed.diff = Some(
        crate::widgets::diff::DiffData::build_side_by_side_from_git_text(
            PathBuf::from("handlers.py @ 1234567"),
            raw,
        ),
    );
    let area = Rect::new(0, 0, 100, 14);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    ratatui::widgets::Widget::render(&mut ed, area, &mut buf);
    let inner = ed.last_inner;
    let body_top = inner.y + 1;

    // Row 0 of body: `commit 1234567` — unnumbered, not duplicated on right.
    let commit_row = row_text(&buf, body_top, inner.x, inner.right());
    assert_eq!(
        commit_row.matches("commit 1234567").count(),
        1,
        "commit metadata must paint once as a banner, not twice: {commit_row:?}"
    );
    assert!(
        !commit_row.trim_start().starts_with('1'),
        "commit metadata must have no line number: {commit_row:?}"
    );

    // Row 2 of body: `diff --git` — unnumbered, not duplicated.
    let file_row = row_text(&buf, body_top + 2, inner.x, inner.right());
    assert_eq!(file_row.matches("diff --git").count(), 1, "{file_row:?}");
    assert!(!file_row.trim_start().starts_with('3'), "{file_row:?}");

    // Row 7 of body: changed line 122 (`return 41` -> `return 41 * 2`).
    let changed_row = row_text(&buf, body_top + 7, inner.x, inner.right());
    assert_eq!(
        changed_row.matches("122").count(),
        2,
        "line 122 must appear in both left and right gutters: {changed_row:?}"
    );
}

/// Croft Loch diff presentation (chrome header & hover arrows, soft row/intraline
/// tints, contrast ratios, hatched filler, footer keycaps, deleted-file view)
/// alongside boxed-theme bands and saturated rows.
#[test]
fn croft_loch_diff_header_rows_contrast_and_deleted_view() {
    use crate::theme::contrast_ratio;
    let rgb = |c: Color| match c {
        Color::Rgb(r, g, b) => (r, g, b),
        other => panic!("RGB, not {other:?}"),
    };
    let theme = crate::theme::Theme::LOCH;
    let t = crate::theme::tones(theme).unwrap();
    let inks = diff_inks(theme);

    // Contrast ratio invariants for Loch vs boxed theme.
    for (side, row, change) in [
        ("removed", inks.removed_bg, inks.intraline_removed),
        ("added", inks.added_bg, inks.intraline_added),
    ] {
        let tint_r = contrast_ratio(rgb(row), t.canvas);
        assert!((1.5..=1.7).contains(&tint_r), "{side} row {tint_r:.2}:1");
        assert!(contrast_ratio(rgb(change), rgb(row)) >= 1.5, "{side} mark");
        assert!(
            contrast_ratio(rgb(inks.changed_gutter_fg), rgb(row)) >= 3.0,
            "{side} num"
        );
        assert!(contrast_ratio(t.faint, rgb(row)) < 3.0);
    }
    let (_, hatch) = inks.hatch.expect("Loch hatch");
    assert!(contrast_ratio(rgb(hatch), t.canvas) < 1.3);
    assert_eq!(
        inks.removed_bg,
        diff_tint(t, rgb(theme.git_deleted()), DIFF_ROW_TINT.0)
    );
    assert_eq!(
        inks.added_bg,
        diff_tint(t, rgb(theme.git_added()), DIFF_ROW_TINT.1)
    );

    let boxed_inks = diff_inks(crate::theme::Theme::BLACK);
    assert!(boxed_inks.legible.is_none() && boxed_inks.changed_gutter_fg == boxed_inks.gutter_fg);

    // Loch header on chrome, hover arrows matching boxed hit cells, soft rows, hatch, footer keycaps.
    let (buf, inner, (prev, next)) = render_diff_in(theme, None);
    for x in inner.x..inner.right() {
        assert_eq!(buf[(x, inner.y)].bg, t.chrome());
        assert!(!buf[(x, inner.y)].modifier.contains(Modifier::BOLD));
    }
    assert!(!row_text(&buf, inner.y, inner.x, inner.right()).contains("diff:"));
    let seam_x = inner.x + inner.width / 2;
    assert_eq!(
        (buf[(seam_x, inner.y)].symbol(), buf[(seam_x, inner.y)].fg),
        ("\u{2194}", t.faint())
    );
    assert_eq!(
        (
            buf[(inner.x + 4, inner.y)].fg,
            buf[(seam_x + 5, inner.y)].fg
        ),
        (t.text(), t.strong())
    );
    assert_eq!(
        (
            buf[(prev.x, prev.y)].symbol(),
            buf[(prev.x, prev.y)].fg,
            buf[(next.x, next.y)].fg
        ),
        ("\u{2039}", t.muted(), t.muted())
    );
    let (hovered, _, _) = render_diff_in(theme, Some((next.x, next.y)));
    assert_eq!(
        (
            hovered[(next.x, next.y)].fg,
            hovered[(next.x, next.y)].bg,
            hovered[(prev.x, prev.y)].fg
        ),
        (t.strong(), t.hover_on(t.chrome), t.muted())
    );

    let (lx, y) = left_text_at(&buf, inner, 3, "backoff=1.5");
    let rx = seam_x + 5;
    assert_eq!(
        (buf[(lx, y)].bg, buf[(rx, y)].bg),
        (inks.removed_bg, inks.added_bg)
    );
    assert_eq!(
        (buf[(lx + 8, y)].bg, buf[(rx + 8, y)].bg),
        (inks.intraline_removed, inks.intraline_added)
    );
    assert_eq!(
        (
            buf[(lx - 2, y)].symbol(),
            buf[(lx - 2, y)].fg,
            buf[(rx - 2, y)].fg
        ),
        ("-", theme.git_deleted(), theme.git_added())
    );
    assert_eq!(
        (buf[(inner.x, y)].fg, buf[(inner.x, y - 1)].fg),
        (t.muted(), t.faint())
    );
    assert_eq!(
        (buf[(seam_x - 1, y)].bg, buf[(seam_x, y)].symbol()),
        (inks.removed_bg, "\u{258f}")
    );
    let ins = y + 1;
    assert_eq!(row_text(&buf, ins, rx, rx + 8), "new line");
    for x in inner.x..seam_x {
        assert_eq!(
            (buf[(x, ins)].symbol(), buf[(x, ins)].bg),
            ("\u{2571}", t.canvas())
        );
    }
    let foot = inner.bottom() - 1;
    let ftext = row_text(&buf, foot, inner.x, inner.right());
    assert!(ftext.contains(" F7 "), "{ftext:?}");
    assert_eq!(
        (
            buf[(inner.x + 1, foot)].fg,
            buf[(inner.right() - 1, foot)].bg
        ),
        (t.muted(), t.chrome())
    );
    let fcells: Vec<&str> = (inner.x..inner.right())
        .map(|x| buf[(x, foot)].symbol())
        .collect();
    let f7 = fcells.windows(2).position(|w| w == ["F", "7"]).unwrap() as u16;
    assert_eq!(buf[(inner.x + f7, foot)].bg, t.keycap_on(t.chrome()));

    // Deleted-file view on Loch.
    let mut del = crate::widgets::diff::DiffData::build_unified_deletion(
        PathBuf::from("gone.txt"),
        "one\ntwo\n",
    );
    let darea = Rect::new(0, 0, 60, 8);
    let mut dbuf = Buffer::empty(darea);
    render_diff(&mut del, darea, &mut dbuf, theme.editor_bg(), theme, None);
    assert_eq!(dbuf[(0, 0)].bg, t.chrome());
    assert!(row_text(&dbuf, 0, 0, 60).starts_with(" gone.txt  \u{b7}  deleted"));
    assert_eq!(
        (
            dbuf[(1, 0)].fg,
            dbuf[(14, 0)].fg,
            dbuf[(4, 1)].bg,
            dbuf[(59, 7)].bg
        ),
        (t.strong(), t.muted(), inks.removed_bg, t.chrome())
    );

    // Boxed theme keeps teal header, saturated rows, solid filler, `│` seam, and grey footer.
    let black = crate::theme::Theme::BLACK;
    let (bbuf, binner, boxed_arrows) = render_diff_in(black, None);
    assert_eq!((prev, next), boxed_arrows);
    assert_eq!(
        bbuf[(binner.x, binner.y)].bg,
        black.ui(Color::Rgb(0x09, 0x4d, 0x77))
    );
    assert!(row_text(&bbuf, binner.y, binner.x, binner.right()).starts_with(" diff: "));
    let (blx, by) = left_text_at(&bbuf, binner, 3, "backoff=1.5");
    let (ir, ig, ib) = crate::widgets::diff::INTRALINE_REMOVED_BG;
    assert_eq!(bbuf[(blx, by)].bg, black.ui(Color::Rgb(0x4a, 0x1f, 0x1f)));
    assert_eq!(bbuf[(blx + 8, by)].bg, Color::Rgb(ir, ig, ib));
    assert_eq!(
        (
            bbuf[(binner.x, by + 1)].bg,
            bbuf[(binner.x, by + 1)].symbol()
        ),
        (black.ui(Color::Rgb(0x1f, 0x42, 0x2a)), " ")
    );
    assert_eq!(bbuf[(binner.x + binner.width / 2, by)].symbol(), "\u{2502}");
    assert_eq!(
        bbuf[(binner.x, binner.bottom() - 1)].bg,
        black.ui(Color::Rgb(0x14, 0x18, 0x22))
    );
}

/// Croft Loch: code on a changed row reads at 4.5:1 or better on the
/// row's tint and on its changed characters' stronger one. A colour
/// that already does (a keyword on the row) is left as the editor
/// draws it; one that would not (a comment) is lifted only as far as
/// it must, keeping its hue rather than turning into the strong ink.
#[test]
fn croft_loch_diff_lifts_code_that_would_not_read_on_a_tint() {
    use crate::theme::contrast_ratio;
    let rgb = |c: Color| match c {
        Color::Rgb(r, g, b) => (r, g, b),
        other => panic!("an RGB colour, not {other:?}"),
    };
    let file = |text: &str| {
        let f = tempfile::Builder::new().suffix(".rs").tempfile().unwrap();
        std::fs::write(f.path(), text).unwrap();
        f
    };
    let head = "fn main() {\n    let a = 1;\n    // keep\n";
    let f1 = file(&format!("{head}    // read the text\n    let n = 8;\n}}\n"));
    let f2 = file(&format!(
        "{head}    // read the file\n    let n = 12;\n}}\n"
    ));
    let mut t = EditorTabs::new();
    t.open_diff(f1.path(), f2.path()).unwrap();
    let idx = t.active_index();
    t.editors[idx].theme = crate::theme::Theme::LOCH;
    t.editors[idx].diff.as_mut().unwrap().colour_syntax(None);
    let buf = guide_buf(&mut t.editors[idx], 80, 14);
    let ed = &t.editors[idx];
    let tones = crate::theme::tones(ed.theme).unwrap();
    let inner = ed.last_inner;
    let seam_x = inner.x + inner.width / 2;
    let r_text_x = seam_x + 5;
    let (l_text_x, kept_let) = left_text_at(&buf, inner, 6, "    let a = 1;");
    let (_, kept_comment) = left_text_at(&buf, inner, 6, "    // keep");
    let (_, comment) = left_text_at(&buf, inner, 6, "    // read the text");
    let (_, number) = left_text_at(&buf, inner, 6, "    let n = 8;");
    let inks = diff_inks(ed.theme);
    assert_eq!(buf[(l_text_x + 4, comment)].bg, inks.removed_bg);
    assert_eq!(buf[(l_text_x + 16, comment)].bg, inks.intraline_removed);
    for y in [comment, number] {
        for x in (l_text_x..seam_x - 1).chain(r_text_x..inner.right()) {
            let cell = &buf[(x, y)];
            if cell.symbol() == " " {
                continue;
            }
            let ratio = contrast_ratio(rgb(cell.fg), rgb(cell.bg));
            assert!(
                ratio >= 4.5,
                "{:?} at ({x},{y}): {ratio:.2}:1",
                cell.symbol()
            );
        }
    }
    assert_eq!(
        buf[(l_text_x + 4, number)].fg,
        buf[(l_text_x + 4, kept_let)].fg
    );
    let lifted = buf[(l_text_x + 4, comment)].fg;
    assert_ne!(lifted, buf[(l_text_x + 4, kept_comment)].fg);
    assert_ne!(lifted, tones.strong());
}

/// `EditorTabs::set_search_highlight` propagates to all open tabs, clears all
/// tabs on None, and survives closing tabs + opening new preview or pinned tabs.
#[test]
fn editor_tabs_search_highlight_propagates_and_survives_close_open() {
    let f1 = NamedTempFile::new().unwrap();
    let f2 = NamedTempFile::new().unwrap();
    let f3 = NamedTempFile::new().unwrap();
    std::fs::write(f1.path(), "alpha needle bravo\n").unwrap();
    std::fs::write(f2.path(), "second needle line\n").unwrap();
    std::fs::write(f3.path(), "third needle row\n").unwrap();

    let mut t = EditorTabs::new();
    t.open_pinned(f1.path()).unwrap();
    t.open_pinned(f2.path()).unwrap();
    t.set_search_highlight(Some("needle".into()), crate::search::SearchOpts::default());
    assert!(
        t.editors
            .iter()
            .all(|e| e.search_highlight.as_deref() == Some("needle"))
    );

    // Closing a tab and opening a new pinned tab inherits the highlight.
    let i1 = t.find_tab_with_path(f1.path()).unwrap();
    assert!(t.close_tab(i1));
    t.open_pinned(f3.path()).unwrap();
    assert_eq!(
        t.editors[t.find_tab_with_path(f3.path()).unwrap()]
            .search_highlight
            .as_deref(),
        Some("needle")
    );

    // Closing the only open tab back to blank and opening via preview still inherits.
    let mut prev = EditorTabs::new();
    prev.open_pinned(f1.path()).unwrap();
    prev.set_search_highlight(Some("needle".into()), crate::search::SearchOpts::default());
    assert!(prev.close_tab(0));
    prev.open_preview(f2.path()).unwrap();
    assert_eq!(
        prev.editors[prev.find_tab_with_path(f2.path()).unwrap()]
            .search_highlight
            .as_deref(),
        Some("needle")
    );

    // Clearing clears every tab.
    t.set_search_highlight(None, crate::search::SearchOpts::default());
    assert!(t.editors.iter().all(|e| e.search_highlight.is_none()));
}

/// Horizontal scrolling starts at 0, advances/clamps on manual scroll, cursor
/// overflow, render, and scrollbar clicks, and renders the hscrollbar only on overflow.
#[test]
fn horizontal_scroll_offsets_move_right_render_clamp_and_scrollbar() {
    let mut short = editor_with("abcdef");
    assert_eq!(short.scroll_col, 0);
    render_at(&mut short, 30, 6);
    assert_eq!(short.last_hscrollbar, Rect::default());

    let mut e = editor_with(&"a".repeat(500));
    e.scroll_right_by(40);
    e.scroll_right_by(60);
    assert_eq!(e.scroll_col, 100);
    e.scroll_left_by(30);
    assert_eq!(e.scroll_col, 70);
    e.scroll_left_by(1000);
    assert_eq!(e.scroll_col, 0);

    // Moving cursor right past visible edge scrolls horizontally; hscrollbar sits on bottom row.
    render_at(&mut e, 30, 6);
    assert!(e.last_hscrollbar.width > 0 && e.last_hscrollbar.height == 1);
    assert_eq!(
        e.last_hscrollbar.y,
        e.last_inner.y + e.last_inner.height - 1
    );
    let tw = e
        .last_inner
        .width
        .saturating_sub(e.last_gutter_width + 2 + u16::from(e.last_scrollbar.width > 0))
        as usize;
    e.cursor_col = tw;
    e.move_right();
    assert!(e.scroll_col > 0);

    // Scrollbar click jumps to far right and back to 0.
    assert!(e.scroll_to_bar_x(e.last_hscrollbar.x + e.last_hscrollbar.width - 1));
    assert!(e.scroll_col > 0);
    assert!(e.scroll_to_bar_x(e.last_hscrollbar.x));
    assert_eq!(e.scroll_col, 0);

    // Render starts from scroll_col and clamps excessive scroll_col to content width.
    let mut off = editor_with(&"ABCDEFGHIJ".repeat(10));
    off.scroll_col = 3;
    off.focused = true;
    let buf = guide_buf(&mut off, 30, 5);
    assert_eq!(
        buf[(
            off.last_inner.x + off.last_gutter_width + 1,
            off.last_inner.y
        )]
            .symbol(),
        "D"
    );

    let mut clamp = editor_with(&"a".repeat(40));
    clamp.scroll_right_by(10_000);
    render_at(&mut clamp, 30, 5);
    let ctw = clamp
        .last_inner
        .width
        .saturating_sub(clamp.last_gutter_width + 2 + u16::from(clamp.last_scrollbar.width > 0))
        as usize;
    assert_eq!(clamp.scroll_col, 40usize.saturating_sub(ctw));
}

/// #1563: the edge arrows' line-end and line-start landings scroll the
/// view sideways to keep the caret on screen in a narrow pane.
#[test]
fn edge_arrows_keep_the_caret_horizontally_visible() {
    let mut e = editor_with(&format!("short\n{}", "b".repeat(200)));
    render_at(&mut e, 30, 6);
    (e.cursor_row, e.cursor_col) = (1, 0);
    e.arrow_down();
    assert_eq!(e.cursor_col, 200);
    assert!(e.scroll_col > 0 && e.cursor_col < e.scroll_col + e.visible_text_width());
    (e.cursor_row, e.cursor_col, e.scroll_col) = (0, 3, 100);
    e.arrow_up();
    assert_eq!((e.cursor_row, e.cursor_col, e.scroll_col), (0, 0, 0));
}

fn md_editor(text: &str) -> Editor {
    let mut e = editor_with(text);
    e.lang = Some(LangKind::Markdown);
    e
}

fn render_at(e: &mut Editor, w: u16, h: u16) {
    e.focused = true;
    let area = Rect {
        x: 0,
        y: 0,
        width: w,
        height: h,
    };
    let mut buf = ratatui::buffer::Buffer::empty(area);
    (e as &mut Editor).render(area, &mut buf);
}

/// Non-iTerm2 canvases paint explicit theme bg while iTerm2 and deep-z Kitty
/// image canvases keep `Color::Reset` (with metadata pill keeping its own bg).
#[test]
fn image_and_non_iterm2_canvases_pick_protocol_appropriate_bg() {
    use crate::iterm2_inline::InlineImageProtocol;
    let themed = crate::theme::Theme::from_id("solarized-dark");
    assert_eq!(themed.id(), "solarized-dark");
    assert_eq!(canvas_bg(false, themed), themed.editor_bg());
    assert_eq!(canvas_bg(true, themed), Color::Reset);
    assert_eq!(
        image_canvas_bg(InlineImageProtocol::Kitty, themed),
        Color::Reset
    );
    assert_eq!(
        image_canvas_bg(InlineImageProtocol::ITerm2, themed),
        Color::Reset
    );
    assert_eq!(
        image_canvas_bg(InlineImageProtocol::Sixel, themed),
        themed.editor_bg()
    );
    assert_eq!(
        image_canvas_bg(InlineImageProtocol::None, themed),
        themed.editor_bg()
    );

    let image = ImageView {
        bytes: Vec::new(),
        format_label: String::from("png"),
        pixel_w: 4,
        pixel_h: 4,
        natural_size: None,
        byte_size: 1,
        generation: 0,
        pdf: None,
    };
    let area = Rect::new(0, 0, 20, 6);

    // Non-iTerm2 placeholder body paints explicit theme bg.
    let mut buf = Buffer::empty(area);
    render_image_placeholder(
        &image,
        false,
        None,
        area,
        &mut buf,
        canvas_bg(false, themed),
        crate::theme::Theme::default(),
    );
    assert_eq!(buf[(1, area.height - 1)].bg, themed.editor_bg());

    // Kitty placeholder keeps metadata pill bg on row 0 and Reset everywhere below.
    let mut kbuf = Buffer::empty(area);
    render_image_placeholder(
        &image,
        false,
        None,
        area,
        &mut kbuf,
        image_canvas_bg(InlineImageProtocol::Kitty, themed),
        crate::theme::Theme::default(),
    );
    assert_ne!(kbuf[(1, area.y)].bg, Color::Reset, "metadata pill keeps bg");
    for y in area.y + 1..area.bottom() {
        for x in area.x..area.right() {
            assert_eq!(
                kbuf[(x, y)].bg,
                Color::Reset,
                "kitty body ({x},{y}) must stay Reset"
            );
        }
    }
}

/// Cmd+K Cmd+T while a preview is open: the preview bakes its colors at
/// build time and was rebuilt only when the buffer edited, so it kept the
/// previous theme's colors (chrome and code alike) until the user touched
/// the file or toggled the preview off and on.
#[test]
fn a_theme_switch_rebuilds_an_open_markdown_preview() {
    let mut e = md_editor("```notalanguage\nplain code line\n```");
    assert!(e.toggle_markdown_preview());
    let themed = *crate::theme::Theme::all()
        .iter()
        .find(|t| t.syntax().fg != crate::theme::SyntaxPalette::BASE16.fg)
        .expect("a bundled theme with a non-Base16 code palette");
    e.theme = themed;
    e.rehighlight_for_theme();
    let (r, g, b) = themed.syntax().fg;
    let md = e.markdown_preview.as_ref().expect("preview stays open");
    let code = md
        .lines
        .iter()
        .flat_map(|l| l.spans.iter())
        .find(|s| s.content.as_ref() == "plain code line")
        .expect("the code line must render");
    assert_eq!(code.style.fg, Some(Color::Rgb(r, g, b)));
}

/// Markdown wraps long lines without a horizontal scrollbar (while code keeps
/// horizontal scroll), positions cursor on wrapped rows, steps within a
/// wrapped paragraph on `move_down`, and sub-line scrolls tall paragraphs.
#[test]
fn markdown_wraps_paragraphs_while_code_keeps_hscrollbar() {
    let mut md = md_editor(&"word ".repeat(40));
    render_at(&mut md, 30, 10);
    assert_eq!((md.last_hscrollbar, md.scroll_col), (Rect::default(), 0));
    let rows = md
        .last_wrap_rows
        .iter()
        .filter(|r| matches!(r, VisRow::Text { line: 0, .. }))
        .count();
    assert!(rows > 1, "200-char paragraph wraps onto multiple rows");

    let mut code = editor_with(&"a".repeat(200));
    code.lang = Some(LangKind::Rust);
    render_at(&mut code, 30, 10);
    assert!(
        code.last_hscrollbar.width > 0,
        "code keeps horizontal scrollbar"
    );

    // Cursor screen pos on 2nd wrapped row and move_down stepping within line 0.
    let mut wrap = md_editor(&"a".repeat(100));
    render_at(&mut wrap, 30, 10);
    let (_, seg0_start, seg0_end) = wrap.text_row(0).unwrap();
    assert_eq!(seg0_start, 0);
    wrap.cursor_col = seg0_end + 1;
    assert_eq!(wrap.cursor_screen_pos().unwrap().1, wrap.last_inner.y + 1);
    wrap.cursor_col = 0;
    wrap.move_down();
    assert_eq!(wrap.cursor_row, 0);
    assert!(wrap.cursor_col > 0, "stepped to next wrapped segment");

    // Tall single paragraph scrolls via sub-line segment offset.
    let mut tall = md_editor(&"a".repeat(400));
    render_at(&mut tall, 30, 6);
    let before = tall.text_row(0).unwrap();
    tall.scroll_down(3);
    render_at(&mut tall, 30, 6);
    let after = tall.text_row(0).unwrap();
    assert_eq!(after.0, 0);
    assert!(
        after.1 > before.1,
        "sub-line scroll advanced into paragraph"
    );
}

/// Mouse hit-testing on wrapped Markdown maps continuation rows back into line
/// 0 and clicks below wrapped lines onto the real logical line under pointer.
#[test]
fn markdown_wrap_hit_testing_maps_continuation_and_below_rows() {
    let mut e = md_editor(&"a".repeat(100));
    render_at(&mut e, 30, 10);
    let seg0_end = e.text_row(0).unwrap().2;
    let text_x = e.last_inner.x + e.last_gutter_width + 1;
    assert_eq!(
        e.buffer_pos_at(text_x, e.last_inner.y + 1),
        Some((0, seg0_end))
    );

    let mut below = md_editor(&format!("{}\nsecond\nthird\nfourth", "a".repeat(100)));
    render_at(&mut below, 30, 10);
    let vis_row = below
        .last_wrap_rows
        .iter()
        .position(|r| matches!(r, VisRow::Text { line: 1, .. }))
        .expect("line 1 visible");
    assert!(vis_row > 1);
    let bx = below.last_inner.x + below.last_gutter_width + 1;
    below.mouse_down(bx, below.last_inner.y + vis_row as u16);
    assert_eq!((below.cursor_row, below.cursor_col), (1, 0));
}

/// Rendering paints the selection background on selected cells for both single
/// and multi-line selections while leaving unselected boundary cells clear.
#[test]
fn render_paints_selection_band_single_and_multiline() {
    let mut single = editor_with("hello world");
    single.start_selection_at_cursor();
    single.cursor_col = 5;
    single.extend_selection_to_cursor();
    single.focused = true;
    let buf = guide_buf(&mut single, 30, 5);
    let tx = single.last_inner.x + single.last_gutter_width + 1;
    let y0 = single.last_inner.y;
    let bg = single.theme.ui(Color::Rgb(0x26, 0x4f, 0x78));
    for col in 0..5u16 {
        assert_eq!(buf[(tx + col, y0)].bg, bg, "single col {col}");
    }
    assert_ne!(buf[(tx + 5, y0)].bg, bg, "exclusive end not selected");

    let mut multi = editor_with("first\nsecond\nthird");
    multi.cursor_col = 2;
    multi.start_selection_at_cursor();
    (multi.cursor_row, multi.cursor_col) = (2, 2);
    multi.extend_selection_to_cursor();
    multi.focused = true;
    let buf = guide_buf(&mut multi, 30, 6);
    let mx = multi.last_inner.x + multi.last_gutter_width + 1;
    let my = multi.last_inner.y;
    assert_ne!(buf[(mx, my)].bg, bg);
    assert_eq!(buf[(mx + 2, my)].bg, bg);
    assert_eq!(buf[(mx + 4, my)].bg, bg);
    assert_eq!(buf[(mx, my + 1)].bg, bg);
    assert_eq!(buf[(mx + 5, my + 1)].bg, bg);
    assert_eq!(buf[(mx, my + 2)].bg, bg);
    assert_eq!(buf[(mx + 1, my + 2)].bg, bg);
    assert_ne!(buf[(mx + 2, my + 2)].bg, bg);
}

/// Mouse drag extends a selection, and double-click selects words at col 0,
/// mid-line, or past EOL while ignoring whitespace.
#[test]
fn mouse_drag_and_double_click_word_selection() {
    let mut drag = editor_with("hello world");
    drag.last_inner = Rect::new(0, 0, 80, 25);
    drag.last_gutter_width = 2;
    drag.mouse_down(3, 0);
    drag.mouse_drag(8, 0);
    let sel = drag.selection.unwrap();
    assert_eq!((sel.anchor, sel.head, drag.cursor_col), ((0, 0), (0, 5), 5));

    for (label, text, click_col, want) in [
        ("second word", "hello world", 7, Some(((0, 6), (0, 11)))),
        ("first word", "foo bar", 1, Some(((0, 0), (0, 3)))),
        ("whitespace", "hello world", 5, None),
        ("past EOL", "foo", 12, Some(((0, 0), (0, 3)))),
    ] {
        let mut e = editor_with(text);
        e.last_inner = Rect::new(0, 0, 80, 25);
        e.last_gutter_width = 2;
        e.select_word_at(3 + click_col, 0);
        match want {
            Some(range) => {
                assert_eq!(e.selection.expect(label).normalised(), range, "{label}");
                assert_eq!(e.cursor_col, range.1.1, "{label}");
            }
            None => assert!(
                e.selection.map(|s| !s.has_area()).unwrap_or(true),
                "{label}"
            ),
        }
    }
}

/// Tab strip hit-testing maps tab bodies and close crosses (including for a
/// single open tab), and hovering lifts inactive tabs and paints close pills.
#[test]
fn tab_strip_hit_testing_close_cross_and_hover_states() {
    let area = Rect::new(0, 0, 80, 10);

    // Single tab still exposes its close cross.
    let mut single = EditorTabs::new();
    single.editors[0].path = Some(PathBuf::from("/only.rs"));
    let mut buf = Buffer::empty(area);
    (&mut single).render(area, &mut buf);
    let cx = single.close_screen_x(0).expect("single tab shows X");
    assert_eq!(single.close_at(cx, area.y), Some(0));

    // Multi-tab body & close hit-testing + hover pills.
    let mut t = EditorTabs::new();
    t.editors[0].path = Some(PathBuf::from("/long_name.rs"));
    t.add_tab_with_path(PathBuf::from("/bar.rs"));
    let mut buf = Buffer::empty(area);
    (&mut t).render(area, &mut buf);
    let (x0, _) = t.tab_screen_x(0).unwrap();
    let (x1, _) = t.tab_screen_x(1).unwrap();
    let cx0 = t.close_screen_x(0).unwrap();
    let cx1 = t.close_screen_x(1).unwrap();
    assert_eq!(t.tab_at(x0, area.y), Some(0));
    assert_eq!(t.tab_at(x1, area.y), Some(1));
    assert_eq!(t.tab_at(area.width - 1, area.y + 5), None);
    assert_eq!(t.close_at(cx0, area.y), Some(0));
    assert_eq!(t.close_at(cx1, area.y), Some(1));
    assert_eq!(t.close_at(x0, area.y), None);
    assert_eq!(t.close_at(cx0, area.y + 2), None);

    // Hover close cross paints neutral pill with strong non-bold ink on Croft Loch.
    let theme = crate::theme::Theme::default();
    let tones = crate::theme::tones(theme).expect("Loch default");
    t.hover_pointer = Some((cx0, area.y));
    let mut buf = Buffer::empty(area);
    (&mut t).render(area, &mut buf);
    assert_eq!(buf[(cx0, area.y)].bg, theme.tab_close_pill_bg());
    assert_eq!(buf[(cx0, area.y)].fg, tones.strong());
    assert!(!buf[(cx0, area.y)].modifier.contains(Modifier::BOLD));
    assert_eq!(buf[(cx0, area.y)].symbol(), "\u{2715}");
    assert_ne!(buf[(cx1, area.y)].bg, theme.tab_close_pill_bg());

    // Hover inactive tab body lifts only the inactive tab.
    t.hover_pointer = Some((x0 + 1, area.y));
    let mut buf = Buffer::empty(area);
    (&mut t).render(area, &mut buf);
    assert_eq!(buf[(x0 + 1, area.y)].bg, theme.tab_hover_bg());
    assert_ne!(buf[(x1 + 1, area.y)].bg, theme.tab_hover_bg());
}

/// The column where `text` starts on row 0, cell by cell (a tab's icon
/// may be several bytes wide in one cell).
fn cell_of(buf: &ratatui::buffer::Buffer, width: u16, text: &str) -> u16 {
    let cells: Vec<String> = (0..width)
        .map(|x| buf[(x, 0)].symbol().to_string())
        .collect();
    (0..cells.len())
        .find(|&i| cells[i..].concat().starts_with(text))
        .unwrap_or_else(|| panic!("{text} is on the tab row: {cells:?}")) as u16
}

/// #1548: High Contrast, Light, Black, and Solarized tab strips use their
/// theme foregrounds, backgrounds, and contrasting close-pill inks.
#[test]
fn high_contrast_and_themed_tab_strip_and_close_pill_colors() {
    let area = Rect::new(0, 0, 80, 10);

    // HC Light / HC Black label foregrounds vs ordinary Light theme.
    for (id, want) in [
        ("hc-light", Color::Rgb(0, 0, 0)),
        ("hc-black", Color::Rgb(0xff, 0xff, 0xff)),
    ] {
        let theme = crate::theme::Theme::from_id(id);
        let mut t = EditorTabs::new();
        t.editors[0].path = Some(PathBuf::from("/foo.rs"));
        t.add_tab_with_path(PathBuf::from("/bar.rs"));
        for ed in &mut t.editors {
            ed.theme = theme;
        }
        let mut buf = Buffer::empty(area);
        (&mut t).render(area, &mut buf);
        assert_eq!(
            buf[(cell_of(&buf, area.width, "bar.rs"), 0)].fg,
            want,
            "{id} active"
        );
        assert_eq!(
            buf[(cell_of(&buf, area.width, "foo.rs"), 0)].fg,
            want,
            "{id} inactive"
        );
    }
    let light_theme = crate::theme::Theme::from_id("light");
    let mut light = EditorTabs::new();
    light.editors[0].path = Some(PathBuf::from("/foo.rs"));
    light.add_tab_with_path(PathBuf::from("/bar.py"));
    for ed in light.editors.iter_mut() {
        ed.theme = light_theme;
    }
    let mut buf = Buffer::empty(area);
    (&mut light).render(area, &mut buf);
    assert_eq!(
        buf[(cell_of(&buf, area.width, "bar.py"), 0)].fg,
        light_theme.ui(TAB_ACTIVE_FG),
        "Croft Light active tab label must be dark ink, not white on white"
    );
    assert_eq!(
        buf[(cell_of(&buf, area.width, "foo.rs"), 0)].fg,
        light_theme.ui(TAB_INACTIVE_FG),
        "Croft Light inactive tab label must map through theme.ui"
    );
    let mut dark = EditorTabs::new();
    dark.editors[0].path = Some(PathBuf::from("/foo.rs"));
    dark.editors[0].theme = crate::theme::Theme::from_id("dark-blue");
    let mut dark_buf = Buffer::empty(area);
    (&mut dark).render(area, &mut dark_buf);
    assert_eq!(
        dark_buf[(cell_of(&dark_buf, area.width, "foo.rs"), 0)].fg,
        TAB_ACTIVE_FG
    );

    // Close pill glyph ink contrasts with the hover pill across HC and dark-blue.
    for (id, want) in [
        ("hc-black", Color::Black),
        ("hc-light", Color::White),
        ("dark-blue", Color::White),
    ] {
        let theme = crate::theme::Theme::from_id(id);
        let mut t = EditorTabs::new();
        t.editors[0].path = Some(PathBuf::from("/foo.rs"));
        t.editors[0].theme = theme;
        let mut buf = Buffer::empty(area);
        (&mut t).render(area, &mut buf);
        let cx = t.close_screen_x(t.active).unwrap();
        t.hover_pointer = Some((cx, 0));
        let mut buf = Buffer::empty(area);
        (&mut t).render(area, &mut buf);
        assert_eq!(
            (buf[(cx, 0)].bg, buf[(cx, 0)].fg),
            (theme.tab_close_pill_bg(), want),
            "{id}"
        );
    }

    // Black theme close pill is distinct from the active chip bg.
    let mut black_tabs = EditorTabs::new();
    black_tabs.editors[0].path = Some(PathBuf::from("/foo.rs"));
    black_tabs.editors[0].theme = crate::theme::Theme::BLACK;
    black_tabs.editors[0].focus_gradient = true;
    black_tabs.add_tab_with_path(PathBuf::from("/bar.rs"));
    let mut buf = Buffer::empty(area);
    (&mut black_tabs).render(area, &mut buf);
    let cx = black_tabs.close_screen_x(black_tabs.active).unwrap();
    black_tabs.hover_pointer = Some((cx, 0));
    let mut buf = Buffer::empty(area);
    (&mut black_tabs).render(area, &mut buf);
    let black = crate::theme::Theme::from_id("black");
    assert_eq!(
        black.tab_active_bg(),
        crate::gradient::rgb_color(crate::gradient::POPUP_SEL_BG)
    );
    assert_eq!(buf[(cx, 0)].bg, black.tab_close_pill_bg());
    assert_ne!(buf[(cx, 0)].bg, black.tab_active_bg());

    // Manifest theme (solarized-dark) colors both strip gap and active tab fill.
    let solarized = crate::theme::Theme::from_id("solarized-dark");
    let mut sol = EditorTabs::new();
    sol.editors[0].path = Some(PathBuf::from("/foo.rs"));
    sol.editors[0].theme = solarized;
    let mut buf = Buffer::empty(area);
    (&mut sol).render(area, &mut buf);
    assert_eq!(buf[(area.width - 1, 0)].bg, solarized.search_bg());
    let (x0, _) = sol.tab_screen_x(0).unwrap();
    assert_eq!(buf[(x0 + 1, 0)].bg, solarized.selection());
}

/// Two tabs on Croft Loch, `foo.rs` inactive and `bar.rs` active, the
/// group focused or not, rendered on an 80x10 area.
fn loch_tab_pair(focused: bool) -> (EditorTabs, Buffer) {
    let mut t = EditorTabs::new();
    t.editors[0].path = Some(PathBuf::from("/foo.rs"));
    t.add_tab_with_path(PathBuf::from("/bar.rs"));
    t.editors[1].focused = focused;
    let mut buf = Buffer::empty(Rect::new(0, 0, 80, 10));
    let area = buf.area;
    (&mut t).render(area, &mut buf);
    (t, buf)
}

/// Croft Loch tab styling: leading file icon, non-bold strong active tab with
/// keyboard-gated accent underline, stable-width dirty dot in close slot (and
/// beside pin when pinned), and neutral hover lift.
#[test]
fn loch_tabs_icon_focus_accent_dirty_dot_pinned_and_hover() {
    let theme = crate::theme::Theme::default();
    let s = crate::theme::tones(theme).unwrap();
    let area = Rect::new(0, 0, 80, 10);

    // Focused active vs inactive layout, icon, underline, close cross ink.
    let (mut t, buf) = loch_tab_pair(true);
    let (x0, w0) = t.tab_screen_x(0).unwrap();
    let (x1, _) = t.tab_screen_x(1).unwrap();
    assert_eq!(w0, 12);
    assert_eq!(
        buf[(x0 + 1, 0)].symbol(),
        crate::icons::for_path("foo.rs", ".rs").glyph.to_string()
    );
    let (inactive, active) = (&buf[(x0 + 3, 0)], &buf[(x1 + 3, 0)]);
    assert_eq!((inactive.symbol(), active.symbol()), ("f", "b"));
    assert_eq!((inactive.fg, active.fg), (s.muted(), s.strong()));
    assert!(
        !active.modifier.contains(Modifier::BOLD) && active.modifier.contains(Modifier::UNDERLINED)
    );
    assert_eq!(active.underline_color, s.accent());
    assert!(!inactive.modifier.contains(Modifier::UNDERLINED));
    assert!(
        !buf[(x1 + 1, 0)].modifier.contains(Modifier::UNDERLINED),
        "underline only under label"
    );
    let (c0, c1) = (t.close_screen_x(0).unwrap(), t.close_screen_x(1).unwrap());
    assert_eq!(
        (buf[(c0, 0)].symbol(), buf[(c0, 0)].fg, buf[(c1, 0)].fg),
        ("\u{2715}", s.faint(), s.muted())
    );

    // Unfocused group and modal-covered focused group omit the accent underline.
    let (unfoc, ubuf) = loch_tab_pair(false);
    let ul = &ubuf[(unfoc.tab_screen_x(1).unwrap().0 + 3, 0)];
    assert_eq!(ul.fg, s.text());
    assert!(!ul.modifier.contains(Modifier::UNDERLINED));
    t.editors[1].overlay_has_keyboard = true;
    let mut obuf = Buffer::empty(area);
    (&mut t).render(area, &mut obuf);
    let ol = &obuf[(t.tab_screen_x(1).unwrap().0 + 3, 0)];
    assert_eq!(ol.fg, s.strong());
    assert!(!ol.modifier.contains(Modifier::UNDERLINED));
    t.editors[1].overlay_has_keyboard = false;

    // Neutral hover lift on inactive tab raises label & cross ink.
    assert_eq!(theme.tab_hover_bg(), s.hover_on(s.chrome));
    assert_ne!(theme.tab_close_pill_bg(), theme.tab_hover_bg());
    assert_ne!(theme.tab_close_pill_bg(), theme.tab_active_bg());
    t.hover_pointer = Some((x0 + 3, 0));
    let mut hbuf = Buffer::empty(area);
    (&mut t).render(area, &mut hbuf);
    assert_eq!(
        (hbuf[(x0 + 3, 0)].fg, hbuf[(x0 + 1, 0)].bg, hbuf[(c0, 0)].fg),
        (s.text(), theme.tab_hover_bg(), s.muted())
    );
    t.hover_pointer = None;

    // Dirty dot replaces close cross without width jump, flips back to cross on hover.
    let clean = t.tab_screen_x(0).unwrap();
    t.editors[0].dirty = true;
    let mut dbuf = Buffer::empty(area);
    (&mut t).render(area, &mut dbuf);
    assert_eq!(t.tab_screen_x(0).unwrap(), clean);
    assert_eq!(
        (dbuf[(c0, 0)].symbol(), dbuf[(clean.0 + 3, 0)].symbol()),
        ("\u{25cf}", "f")
    );
    assert!(t.tab_display_label(0).starts_with("\u{25cf} "));
    t.hover_pointer = Some((clean.0 + 3, 0));
    let mut dhbuf = Buffer::empty(area);
    (&mut t).render(area, &mut dhbuf);
    assert_eq!(dhbuf[(c0, 0)].symbol(), "\u{2715}");
    t.hover_pointer = None;

    // Dirty pinned tab keeps pin in close slot and puts dot before label.
    t.editors[0].pinned = true;
    let mut pbuf = Buffer::empty(area);
    (&mut t).render(area, &mut pbuf);
    assert_eq!(pbuf[(t.close_screen_x(0).unwrap(), 0)].symbol(), "\u{f08d}");
    assert_eq!(
        pbuf[(t.tab_screen_x(0).unwrap().0 + 3, 0)].symbol(),
        "\u{25cf}"
    );

    // Boxed theme (Black) keeps dirty dot in front of label.
    t.editors[0].pinned = false;
    for ed in &mut t.editors {
        ed.theme = crate::theme::Theme::BLACK;
    }
    let mut bbuf = Buffer::empty(area);
    (&mut t).render(area, &mut bbuf);
    assert_eq!(
        bbuf[(t.tab_screen_x(0).unwrap().0 + 1, 0)].symbol(),
        "\u{25cf}"
    );
}

/// Croft Loch's breadcrumbs are in its inks: faint separators, muted
/// crumbs, the last one in body text, and a crumb's icon drawn before
/// its label without joining the label's hit range.
#[test]
fn loch_breadcrumbs_lead_to_the_last_crumb_with_icons_outside_the_hit_range() {
    let s = crate::theme::tones(crate::theme::Theme::default()).unwrap();
    let mut tabs = EditorTabs::new();
    tabs.breadcrumbs = vec![
        Crumb {
            label: "src".into(),
            target: None,
            icon: None,
        },
        Crumb {
            label: "m.rs".into(),
            target: None,
            icon: Some(('R', Color::Rgb(0xde, 0xa5, 0x84))),
        },
        Crumb {
            label: "build".into(),
            target: Some((5, 2)),
            icon: Some(('F', Color::Rgb(0xb1, 0x80, 0xd7))),
        },
    ];
    let area = Rect::new(0, 0, 60, 10);
    let mut buf = Buffer::empty(area);
    (&mut tabs).render(area, &mut buf);
    let row = row_text(&buf, 1, 0, area.width);
    assert!(
        row.starts_with(" src \u{203a} R m.rs \u{203a} F build"),
        "{row:?}"
    );
    let sep_x = row[..row.find('\u{203a}').unwrap()].chars().count() as u16;
    assert_eq!((buf[(sep_x, 1)].fg, buf[(1, 1)].fg), (s.faint(), s.muted()));
    let (fx, fw, _) = tabs.breadcrumb_ranges[1];
    assert_eq!(
        (buf[(fx, 1)].symbol(), fw, buf[(fx - 2, 1)].symbol()),
        ("m", 4, "R")
    );
    assert_eq!(
        buf[(fx - 2, 1)].fg,
        crate::theme::Theme::default().ui(Color::Rgb(0xde, 0xa5, 0x84))
    );
    let (lx, _, target) = tabs.breadcrumb_ranges[2];
    assert_eq!((target, buf[(lx, 1)].fg), (Some((5, 2)), s.text()));

    for ed in &mut tabs.editors {
        ed.theme = crate::theme::Theme::BLACK;
    }
    let mut buf = Buffer::empty(area);
    (&mut tabs).render(area, &mut buf);
    assert!(row_text(&buf, 1, 0, area.width).starts_with(" src \u{203a} m.rs \u{203a} build"));
}

/// Croft Loch draws its top seam in hairline/accent depending on keyboard focus
/// and modal overlay, and hides expanded fold chevrons until caret or gutter hover.
#[test]
fn loch_top_seam_and_fold_chevrons_respond_to_focus_caret_and_pointer() {
    let s = crate::theme::tones(crate::theme::Theme::default()).unwrap();
    let seam_area = Rect::new(0, 0, 30, 6);
    let top = |e: &mut Editor| {
        let mut buf = Buffer::empty(seam_area);
        (&mut *e).render(seam_area, &mut buf);
        (buf[(0, 0)].symbol().to_string(), buf[(0, 0)].fg)
    };
    let mut e = editor_with("a\nb");
    e.focused = false;
    assert_eq!(top(&mut e), ("\u{2594}".to_string(), s.hairline()));
    e.focused = true;
    assert_eq!(top(&mut e), ("\u{2594}".to_string(), s.accent()));
    e.overlay_has_keyboard = true;
    assert_eq!(top(&mut e), ("\u{2594}".to_string(), s.hairline()));
    assert!(e.focused);

    // Fold chevrons: hidden when quiet, visible on caret row or gutter hover, always visible when collapsed.
    let mut fold = editor_with("fn a() {\n    x\n}\nfn b() {\n    y\n}");
    fold.cursor_row = 1;
    let fold_area = Rect::new(0, 0, 30, 10);
    let chevrons = |ed: &mut Editor| -> Vec<String> {
        let mut buf = Buffer::empty(fold_area);
        (&mut *ed).render(fold_area, &mut buf);
        let x = ed.last_inner.x + 1;
        (0..6)
            .map(|r| buf[(x, ed.last_inner.y + r)].symbol().to_string())
            .collect()
    };
    assert!(fold.is_foldable(0) && fold.is_foldable(3));
    let quiet = chevrons(&mut fold);
    assert_eq!((quiet[0].as_str(), quiet[3].as_str()), (" ", " "));
    fold.cursor_row = 0;
    let at_hdr = chevrons(&mut fold);
    assert_eq!((at_hdr[0].as_str(), at_hdr[3].as_str()), ("\u{25be}", " "));
    fold.cursor_row = 1;
    fold.pointer = Some((fold.last_inner.x, fold.last_inner.y + 4));
    let hovered = chevrons(&mut fold);
    assert_eq!(
        (hovered[0].as_str(), hovered[3].as_str()),
        ("\u{25be}", "\u{25be}")
    );
    fold.pointer = None;
    fold.toggle_fold(3);
    let mut buf = Buffer::empty(fold_area);
    (&mut fold).render(fold_area, &mut buf);
    let cell = &buf[(fold.last_inner.x + 1, fold.last_inner.y + 3)];
    assert_eq!((cell.symbol(), cell.fg), ("\u{25b8}", s.muted()));
}

/// Basic `EditorTabs` operations: empty initial tab, inserting immediately after
/// active, closing active or specific index, and resetting the last tab to blank.
#[test]
fn editor_tabs_add_insert_order_close_and_last_tab_reset() {
    let mut t = EditorTabs::new();
    assert_eq!((t.tab_count(), t.active_index()), (1, 0));
    assert!(t.path.is_none());

    t.editors[0].path = Some(PathBuf::from("/a"));
    t.add_tab_with_path(PathBuf::from("/b"));
    t.add_tab_with_path(PathBuf::from("/c"));
    assert_eq!((t.tab_count(), t.active_index()), (3, 2));

    // Selecting tab 0 and opening /d inserts immediately after active (idx 1).
    t.select(0);
    t.add_tab_with_path(PathBuf::from("/d"));
    let paths: Vec<_> = t
        .iter_tabs()
        .map(|e| e.path.as_ref().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(paths, ["/a", "/d", "/b", "/c"]);
    assert_eq!(t.active_index(), 1);

    // Closing active drops it and activates the next tab (/b); closing specific index shifts active.
    assert!(t.close_active());
    assert_eq!(t.path.as_deref(), Some(Path::new("/b")));
    t.select(2); // /c
    assert!(t.close_tab(1)); // close /b
    assert_eq!(
        (t.tab_count(), t.active_index(), t.path.as_deref()),
        (2, 1, Some(Path::new("/c")))
    );

    // Closing the last remaining tab (via close_active or close_tab) resets to a clean blank slot.
    assert!(t.close_active());
    t.editors[0].lines = vec!["something".into()];
    t.editors[0].dirty = true;
    assert!(t.close_tab(0));
    assert_eq!(t.tab_count(), 1);
    assert!(t.path.is_none() && !t.dirty);
    assert!(t.lines.is_empty() || t.lines == [String::new()]);
}

/// #1113: `find_tab_with_path`, `find_buffer_tab` (skipping diff tabs for the
/// same path), and `rename_open_path` (updating matching tab only or no-op).
#[test]
fn editor_tabs_find_buffer_tab_excludes_diff_and_rename_open_path() {
    let mut t = EditorTabs::new();
    let file = PathBuf::from("/work/a.rs");
    t.editors[0].path = Some(file.clone());
    t.editors[0].diff = Some(crate::widgets::diff::DiffData::build_unified_deletion(
        file.clone(),
        "x\n",
    ));
    assert_eq!(t.find_buffer_tab(&file), None, "diff tab is not buffer tab");
    assert_eq!(t.find_tab_with_path(&file), Some(0));

    t.add_tab_with_path(file.clone());
    t.add_tab_with_path(PathBuf::from("/work/other.rs"));
    assert_eq!(t.find_buffer_tab(&file), Some(1));
    assert_eq!(t.find_tab_with_path(Path::new("/work/other.rs")), Some(2));
    assert_eq!(t.find_tab_with_path(Path::new("/missing")), None);

    // Rename updates matching tabs and leaves others untouched; missing path is a no-op.
    let renamed = PathBuf::from("/work/renamed.rs");
    t.rename_open_path(&file, &renamed);
    let after: Vec<_> = t.iter_tabs().map(|e| e.path.clone()).collect();
    assert!(after.contains(&Some(renamed)) && !after.contains(&Some(file)));
    assert!(after.contains(&Some(PathBuf::from("/work/other.rs"))));

    t.rename_open_path(Path::new("/work/never.rs"), Path::new("/work/x.rs"));
    let unchanged: Vec<_> = t.iter_tabs().map(|e| e.path.clone()).collect();
    assert_eq!(unchanged, after);
}

/// Tab pinning keeps pinned tabs leftmost, tracks active index, clears preview,
/// paints the thumb-tack glyph, and `keep_open` / range checks handle edges cleanly.
#[test]
fn editor_tabs_pin_ordering_keep_open_bounds_and_thumb_tack() {
    let mut t = EditorTabs::new();
    t.editors[0].path = Some(PathBuf::from("/a"));
    t.add_tab_with_path(PathBuf::from("/b"));
    t.add_tab_with_path(PathBuf::from("/c"));
    t.editors[2].preview = true;

    // Pinning /c moves it to index 0, follows active, and clears preview.
    assert!(t.toggle_pin(2));
    assert!(t.is_pinned(0) && !t.is_preview(0));
    assert_eq!(t.active_index(), 0);
    assert_eq!(
        [t.tab_path(0), t.tab_path(1), t.tab_path(2)],
        [
            Some(PathBuf::from("/c")),
            Some(PathBuf::from("/a")),
            Some(PathBuf::from("/b"))
        ]
    );
    // Pinning /b places it at the end of the pinned block; unpinning /c moves it after /b.
    assert!(t.toggle_pin(2));
    assert!(t.is_pinned(0) && t.is_pinned(1) && !t.is_pinned(2));
    assert!(!t.toggle_pin(0));
    assert_eq!(t.tab_path(0).as_deref(), Some(Path::new("/b")));
    assert_eq!(t.tab_path(1).as_deref(), Some(Path::new("/c")));

    // Out-of-range queries & mutations are safe no-ops.
    assert!(!t.toggle_pin(99) && !t.is_pinned(99) && !t.is_preview(99) && !t.keep_open(99));

    // keep_open promotes only the targeted preview tab and returns false on permanent tabs.
    t.editors[1].preview = true;
    t.editors[2].preview = true;
    assert!(t.keep_open(1));
    assert!(!t.is_preview(1) && t.is_preview(2));
    assert!(!t.keep_open(1));

    // Pinned tab paints thumb-tack glyph while unpinned tab paints close cross.
    let f1 = NamedTempFile::new().unwrap();
    let f2 = NamedTempFile::new().unwrap();
    std::fs::write(f1.path(), "1\n").unwrap();
    std::fs::write(f2.path(), "2\n").unwrap();
    let mut tabs = EditorTabs::new();
    tabs.open_pinned(f1.path()).unwrap();
    tabs.open_pinned(f2.path()).unwrap();
    tabs.toggle_pin(0);
    let act = tabs.active_index();
    tabs.editors[act].focused = true;
    let area = Rect::new(0, 0, 80, 10);
    let mut buf = Buffer::empty(area);
    (&mut tabs).render(area, &mut buf);
    let strip = row_text(&buf, 0, 0, area.width);
    assert!(
        strip.contains('\u{f08d}') && strip.contains('\u{2715}'),
        "{strip:?}"
    );
}

/// `take_active_editor` and `push_editor` transfer tabs across groups, replace
/// blank groups, fall back to blank on last take, and keep pinned tabs in the pinned block.
#[test]
fn editor_tabs_take_active_and_push_editor_preserve_pinned_block() {
    let mut src = EditorTabs::new();
    src.editors[0].path = Some(PathBuf::from("/a"));
    src.add_tab_with_path(PathBuf::from("/b"));
    let ed_b = src.take_active_editor();
    assert_eq!(ed_b.path.as_deref(), Some(Path::new("/b")));
    assert_eq!(
        (src.tab_count(), src.tab_path(0).as_deref()),
        (1, Some(Path::new("/a")))
    );
    let ed_a = src.take_active_editor();
    assert_eq!(ed_a.path.as_deref(), Some(Path::new("/a")));
    assert!(src.tab_count() == 1 && src.is_blank_initial());

    let mut dst = EditorTabs::new();
    dst.push_editor(ed_a);
    assert_eq!(
        (
            dst.tab_count(),
            dst.active_index(),
            dst.tab_path(0).as_deref()
        ),
        (1, 0, Some(Path::new("/a")))
    );
    dst.push_editor(ed_b);
    assert_eq!(
        (
            dst.tab_count(),
            dst.active_index(),
            dst.tab_path(1).as_deref()
        ),
        (2, 1, Some(Path::new("/b")))
    );

    // Pinned pushed editor joins end of pinned block ahead of unpinned tabs.
    dst.toggle_pin(0);
    let mut psrc = EditorTabs::new();
    psrc.editors[0].path = Some(PathBuf::from("/moved"));
    psrc.toggle_pin(0);
    dst.push_editor(psrc.take_active_editor());
    assert_eq!(dst.tab_count(), 3);
    assert_eq!(dst.active_index(), 1);
    assert!(dst.editors[1].pinned);
    assert_eq!(dst.tab_path(1).as_deref(), Some(Path::new("/moved")));
    assert_eq!(dst.tab_path(2).as_deref(), Some(Path::new("/b")));
}

/// #862: bulk closes (`close_others`, `close_to_right`, `close_all`,
/// `close_saved`) handle clean tabs, edge no-ops, and always preserve dirty tabs.
#[test]
fn editor_tabs_bulk_closes_basic_edge_noops_and_dirty_preservation() {
    let three = || {
        let mut t = EditorTabs::new();
        t.editors[0].path = Some(PathBuf::from("/a"));
        t.add_tab_with_path(PathBuf::from("/b"));
        t.add_tab_with_path(PathBuf::from("/c"));
        t
    };
    let paths = |t: &EditorTabs| -> Vec<Option<PathBuf>> {
        t.editors.iter().map(|e| e.path.clone()).collect()
    };

    // close_others normal & single-tab noop.
    let mut t = three();
    assert_eq!(t.close_others(1), 2);
    assert_eq!((t.tab_count(), t.active_index(), t.focused), (1, 0, true));
    assert_eq!(t.path.as_deref(), Some(Path::new("/b")));
    assert_eq!(t.close_others(0), 0);

    // close_to_right normal & last-tab noop.
    let mut t = three();
    t.add_tab_with_path(PathBuf::from("/d"));
    assert_eq!(t.close_to_right(1), 2);
    assert_eq!(
        paths(&t),
        [Some(PathBuf::from("/a")), Some(PathBuf::from("/b"))]
    );
    assert_eq!(t.close_to_right(1), 0);

    // close_all & close_saved on all-clean collapse to a single blank tab.
    let mut t = three();
    assert_eq!(t.close_all(), 3);
    assert!(t.tab_count() == 1 && t.path.is_none());
    let mut t = three();
    assert_eq!(t.close_saved(), 3);
    assert!(t.tab_count() == 1 && t.path.is_none());

    // close_saved keeps dirty tabs and is a noop when all are dirty.
    let mut t = three();
    t.editors[1].dirty = true;
    assert_eq!(t.close_saved(), 2);
    assert_eq!(paths(&t), [Some(PathBuf::from("/b"))]);
    assert!(t.editors[0].focused);
    t.add_tab_with_path(PathBuf::from("/d"));
    t.editors[1].dirty = true;
    assert_eq!(t.close_saved(), 0);

    // #862: close_others, close_to_right, and close_all all keep dirty tabs.
    let dirty_c = || {
        let mut t = three();
        t.editors[2].dirty = true;
        t
    };
    let mut t = dirty_c();
    assert_eq!(t.close_others(0), 1);
    assert_eq!(
        paths(&t),
        [Some(PathBuf::from("/a")), Some(PathBuf::from("/c"))]
    );
    assert_eq!(t.active_index(), 0);

    let mut t = dirty_c();
    assert_eq!(t.close_to_right(0), 1);
    assert_eq!(
        paths(&t),
        [Some(PathBuf::from("/a")), Some(PathBuf::from("/c"))]
    );

    let mut t = dirty_c();
    assert_eq!(t.close_all(), 2);
    assert_eq!(paths(&t), [Some(PathBuf::from("/c"))]);
    assert!(t.editors[0].dirty);
}

/// #941: `close_others`, `close_to_right`, `close_all`, and `close_saved` all
/// keep pinned tabs open and maintain active/focus state.
#[test]
fn editor_tabs_bulk_closes_preserve_pinned_tabs() {
    let four = || {
        let mut t = EditorTabs::new();
        t.editors[0].path = Some(PathBuf::from("/a"));
        t.add_tab_with_path(PathBuf::from("/b"));
        t.add_tab_with_path(PathBuf::from("/c"));
        t.add_tab_with_path(PathBuf::from("/d"));
        t
    };

    let mut co = four();
    co.toggle_pin(0);
    assert_eq!(co.close_others(2), 2);
    assert_eq!(
        (
            co.tab_count(),
            co.active_index(),
            co.tab_path(0).as_deref(),
            co.tab_path(1).as_deref()
        ),
        (2, 1, Some(Path::new("/a")), Some(Path::new("/c")))
    );

    let mut cr = four();
    cr.toggle_pin(0);
    cr.toggle_pin(1);
    assert_eq!(cr.close_to_right(0), 2);
    assert_eq!(
        (
            cr.tab_count(),
            cr.active_index(),
            cr.tab_path(0).as_deref(),
            cr.tab_path(1).as_deref()
        ),
        (2, 0, Some(Path::new("/a")), Some(Path::new("/b")))
    );

    let mut ca = four();
    ca.toggle_pin(0);
    ca.toggle_pin(1);
    ca.select(1);
    assert_eq!(ca.close_all(), 2);
    assert_eq!((ca.tab_count(), ca.active_index()), (2, 1));
    assert!(ca.editors[1].focused && !ca.editors[0].focused);

    let mut cs = four();
    cs.editors[1].dirty = true;
    cs.toggle_pin(0);
    assert_eq!(cs.close_saved(), 2);
    assert_eq!(
        (
            cs.tab_count(),
            cs.active_index(),
            cs.tab_path(0).as_deref(),
            cs.tab_path(1).as_deref()
        ),
        (2, 0, Some(Path::new("/a")), Some(Path::new("/b")))
    );
}

/// Preview tab slot lifecycle: creation, reuse of blank tab and existing
/// preview slot, `pin_active`, and dropping a stale preview when switching to a pinned tab.
#[test]
fn editor_tabs_preview_slot_creation_reuse_pin_and_stale_drop() {
    // Creation, repointing without growing tab count, and pin_active.
    let mut t = EditorTabs::new();
    t.editors[0].path = Some(PathBuf::from("/a"));
    t.editors[0].preview = false;
    t.add_preview_tab_with_path(PathBuf::from("/b"));
    assert_eq!(
        (t.tab_count(), t.preview_index(), t.active_index()),
        (2, Some(1), 1)
    );
    t.repoint_preview_to(PathBuf::from("/c"));
    assert_eq!(
        (
            t.tab_count(),
            t.preview_index(),
            t.editors[1].path.as_deref()
        ),
        (2, Some(1), Some(Path::new("/c")))
    );
    t.pin_active();
    assert!(t.preview_index().is_none() && !t.editors[1].preview);

    // open_preview and open_pinned both reuse a blank initial tab; switching back drops stale preview.
    let mut f1 = NamedTempFile::new().unwrap();
    write!(f1, "a").unwrap();
    let mut f2 = NamedTempFile::new().unwrap();
    write!(f2, "b").unwrap();

    let mut pinned = EditorTabs::new();
    pinned.open_pinned(f1.path()).unwrap();
    assert_eq!((pinned.tab_count(), pinned.preview_index()), (1, None));

    let mut prev = EditorTabs::new();
    prev.open_preview(f1.path()).unwrap();
    assert_eq!((prev.tab_count(), prev.preview_index()), (1, Some(0)));
    prev.pin_active();
    prev.open_preview(f2.path()).unwrap();
    assert_eq!(prev.tab_count(), 2);
    prev.open_preview(f1.path()).unwrap();
    assert_eq!(
        (prev.tab_count(), prev.preview_index(), prev.path.as_deref()),
        (1, None, Some(f1.path()))
    );
}

/// #167, #168: colliding tab basenames disambiguate with the shortest directory
/// context (including deep shared tails and CJK dirs) and keep close glyphs inside hit ranges.
#[test]
fn tab_labels_disambiguate_colliding_deep_and_wide_paths() {
    let tmp = tempfile::tempdir().unwrap();
    for d in ["alpha", "beta", "a/x", "b/x"] {
        std::fs::create_dir_all(tmp.path().join(d)).unwrap();
    }
    let files = [
        "alpha/main.rs",
        "beta/main.rs",
        "solo.rs",
        "a/x/mod.rs",
        "b/x/mod.rs",
    ];
    for f in files {
        std::fs::write(tmp.path().join(f), "x\n").unwrap();
    }
    let mut tabs = EditorTabs::new();
    for f in files {
        tabs.open_pinned(&tmp.path().join(f)).unwrap();
    }
    assert_eq!(
        tabs.tab_display_labels(),
        [
            "main.rs — alpha",
            "main.rs — beta",
            "solo.rs",
            "mod.rs — a/x",
            "mod.rs — b/x"
        ]
    );

    // Deep shared tail and CJK directory name stay distinct and keep close glyph inside hit range.
    let deep = "d01/d02/d03/d04/d05/d06/d07/d08/d09/d10/d11/d12/d13/d14/d15/d16/d17";
    let a = tmp.path().join("alpha").join(deep);
    let b = tmp.path().join("beta").join(deep);
    let wide = tmp.path().join("日本語");
    for d in [&a, &b, &wide] {
        std::fs::create_dir_all(d).unwrap();
        std::fs::write(d.join("main.rs"), "x\n").unwrap();
    }
    let mut deep_tabs = EditorTabs::new();
    for d in [&a, &b, &wide] {
        deep_tabs.open_pinned(&d.join("main.rs")).unwrap();
    }
    let labels = deep_tabs.tab_display_labels();
    let unique: std::collections::HashSet<_> = labels.iter().collect();
    assert_eq!(unique.len(), labels.len(), "distinct labels: {labels:?}");
    assert!(labels[2].contains("日本語"), "{labels:?}");

    let area = Rect::new(0, 0, 600, 20);
    let mut buf = Buffer::empty(area);
    (&mut deep_tabs).render(area, &mut buf);
    let y = deep_tabs.tab_strip_y_for_test();
    for (i, &(x, w)) in deep_tabs.tab_screen_ranges.iter().enumerate() {
        if w > 0 {
            assert!(
                row_text(&buf, y, x, x + w).contains('✕'),
                "tab {i} missing close glyph"
            );
        }
    }
}

/// A Rust file each command in [`every_edit_command_pins_the_preview_tab`]
/// changes: unsorted lines, trailing blanks, a tab and a space indent, and
/// extra final newlines.
const PIN_TEXT: &str = "zeta() {}  \n\talpha = 1;\n    beta = 2;\n\n\n";

/// A named edit command, run on a fresh preview tab.
type EditCommand = (&'static str, fn(&mut Editor));

/// Each command changes the text of a preview tab, so it must pin it: the
/// next single-click on another file opens beside it instead of replacing it
/// and dropping the edit. Only typing, Enter, Backspace, Delete and paste
/// pinned; these did not (#2073).
#[test]
fn every_edit_command_pins_the_preview_tab() {
    let commands: [EditCommand; 15] = [
        ("Move Line Down", |e| e.move_lines_down()),
        ("Move Line Up", |e| {
            e.cursor_row = 1;
            e.move_lines_up();
        }),
        ("Copy Line Down", |e| e.duplicate_lines_down()),
        ("Copy Line Up", |e| e.duplicate_lines_up()),
        ("Toggle Line Comment", |e| {
            e.toggle_line_comment();
        }),
        ("Toggle Block Comment", |e| {
            e.toggle_block_comment();
        }),
        ("Join Lines", |e| e.join_lines()),
        ("Transform to Uppercase", |e| {
            e.select_all();
            e.transform_selection_case(CaseTransform::Upper);
        }),
        ("Sort Lines Ascending", |e| {
            e.select_all();
            e.sort_lines(true);
        }),
        ("Trim Trailing Whitespace", |e| {
            e.trim_trailing_whitespace();
        }),
        ("Trim Final Newlines", |e| {
            e.trim_final_newlines();
        }),
        ("Transpose Characters", |e| {
            e.cursor_col = 1;
            e.transpose_chars();
        }),
        ("Convert Indentation to Spaces", |e| {
            e.indentation_to_spaces()
        }),
        ("Convert Indentation to Tabs", |e| e.indentation_to_tabs()),
        ("Cut", |e| {
            e.select_all();
            e.delete_selection();
        }),
    ];
    for (name, run) in commands {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.rs");
        let b = dir.path().join("b.rs");
        std::fs::write(&a, PIN_TEXT).unwrap();
        std::fs::write(&b, "b\n").unwrap();
        let mut t = EditorTabs::new();
        t.open_preview(&a).unwrap();
        assert_eq!(t.preview_index(), Some(0), "{name}: setup");

        run(&mut t.editors[0]);
        assert!(t.editors[0].dirty, "{name}: must change text");
        assert!(!t.editors[0].preview, "{name}: must pin preview");

        let edited = t.editors[0].lines.join("\n");
        t.open_preview(&b).unwrap();
        assert_eq!(t.tab_count(), 2, "{name}: opens beside edited tab");
        assert_eq!(
            t.editors[0].lines.join("\n"),
            edited,
            "{name}: edit survives"
        );
    }
}

/// #2073: an undo leaving unsaved text pins a reopened preview tab, and any
/// dirty preview tab is never replaced or dropped and stays pinned once saved.
#[test]
fn preview_tab_undo_and_dirty_state_pin_permanently() {
    let dir = tempfile::tempdir().unwrap();
    let [a, b, c] = ["a.rs", "b.rs", "c.rs"].map(|n| dir.path().join(n));
    std::fs::write(&a, "one\ntwo\n").unwrap();
    std::fs::write(&b, "b\n").unwrap();
    std::fs::write(&c, "c\n").unwrap();

    // Undo in a reopened preview tab pins it so the next preview opens beside it.
    let mut undo_t = EditorTabs::new();
    undo_t.open_pinned(&b).unwrap();
    undo_t.open_preview(&a).unwrap();
    undo_t.move_lines_down();
    undo_t.save_to_disk().unwrap();
    assert!(undo_t.close_tab(1));
    undo_t.open_preview(&a).unwrap();
    assert_eq!(undo_t.preview_index(), Some(1));
    assert!(undo_t.undo() && undo_t.editors[1].dirty && !undo_t.editors[1].preview);
    undo_t.open_preview(&c).unwrap();
    assert_eq!(undo_t.tab_count(), 3);

    // Dirty preview tab is neither replaced by another preview nor dropped when switching to open tab.
    let mut dirty_t = EditorTabs::new();
    dirty_t.open_pinned(&c).unwrap();
    dirty_t.open_preview(&a).unwrap();
    dirty_t.editors[1].dirty = true;
    dirty_t.open_preview(&b).unwrap();
    assert_eq!(
        (dirty_t.tab_count(), dirty_t.editors[1].path.as_deref()),
        (3, Some(a.as_path()))
    );
    dirty_t.open_preview(&c).unwrap();
    assert!(
        dirty_t
            .editors
            .iter()
            .any(|e| e.path.as_deref() == Some(a.as_path()))
    );

    // Once pinned by dirty, saving does not make it replaceable again while a newer preview exists.
    let mut saved_t = EditorTabs::new();
    saved_t.open_preview(&a).unwrap();
    saved_t.editors[0].dirty = true;
    saved_t.open_preview(&b).unwrap();
    assert!(!saved_t.editors[0].preview && saved_t.preview_index() == Some(1));
    saved_t.editors[0].dirty = false;
    saved_t.open_preview(&c).unwrap();
    assert_eq!(saved_t.tab_count(), 2);
    assert_eq!(
        (
            saved_t.editors[0].path.as_deref(),
            saved_t.editors[1].path.as_deref()
        ),
        (Some(a.as_path()), Some(c.as_path()))
    );
}

// ---- Move Line Up / Down (Alt+Up / Alt+Down) ----

/// Move Line Up/Down swaps single lines and selected blocks while clamping at
/// buffer bounds and moving cursor and selection rows together.
#[test]
fn move_lines_up_down_clamps_at_bounds_and_moves_selection() {
    let mut e = editor_with("a\nb\nc");
    e.cursor_row = 0;
    e.move_lines_up();
    assert_eq!(e.lines, ["a", "b", "c"], "up at top is noop");
    e.move_lines_down();
    assert_eq!(e.lines, ["b", "a", "c"]);
    assert_eq!(e.cursor_row, 1);

    e.cursor_row = 2;
    e.move_lines_down();
    assert_eq!(e.lines, ["b", "a", "c"], "down at bottom is noop");
    e.move_lines_up();
    assert_eq!(e.lines, ["b", "c", "a"]);
    assert_eq!(e.cursor_row, 1);

    let mut sel = editor_with("a\nb\nc\nd");
    sel.selection = Some(EditorSelection {
        anchor: (0, 0),
        head: (1, 1),
    });
    sel.cursor_row = 1;
    sel.move_lines_down();
    assert_eq!(sel.lines, ["c", "a", "b", "d"]);
    assert_eq!(sel.cursor_row, 2);
    let s = sel.selection.unwrap();
    assert_eq!((s.anchor.0, s.head.0), (1, 2), "selection rows shift");
}

// ---- Toggle Line Comment (Cmd+/) ----

/// Toggle Line Comment adds/removes language tokens (Rust, Python, CodeQL),
/// aligns multiline selections at min indent, refreshes highlights, and is a
/// no-op for unknown languages.
#[test]
fn toggle_line_comment_languages_min_indent_highlights_and_noop() {
    for (label, text, lang, commented) in [
        (
            "rust",
            "    let x = 1;",
            Some(LangKind::Rust),
            "    // let x = 1;",
        ),
        ("python", "x = 1", Some(LangKind::Python), "# x = 1"),
        (
            "codeql",
            "select 1",
            crate::highlight::lang_for_extension("ql"),
            "// select 1",
        ),
    ] {
        let mut e = editor_with(text);
        e.lang = lang;
        assert!(e.toggle_line_comment(), "{label} comment");
        assert_eq!(e.lines, [commented], "{label}");
        assert!(e.toggle_line_comment(), "{label} uncomment");
        assert_eq!(e.lines, [text], "{label}");
    }
    assert_eq!(
        language_label(crate::highlight::lang_for_extension("ql")),
        "CodeQL"
    );

    // Highlight refresh matches a fresh tree-sitter pass immediately after commenting.
    let mut hi = editor_with("x = 1");
    hi.lang = Some(LangKind::Python);
    hi.recompute_highlights();
    assert!(hi.toggle_line_comment());
    let snap = |ed: &Editor| -> Vec<(usize, usize, Option<Color>)> {
        ed.highlights[0]
            .iter()
            .map(|s| (s.range().start, s.range().end, s.style.fg))
            .collect()
    };
    let after = snap(&hi);
    hi.recompute_highlights();
    assert_eq!(
        after,
        snap(&hi),
        "highlights refreshed on toggle_line_comment"
    );

    // Multiline block comments at min indent and uncomments when all lines commented.
    let mut block = editor_with("  a\n    b");
    block.lang = Some(LangKind::Python);
    block.selection = Some(EditorSelection {
        anchor: (0, 0),
        head: (1, 5),
    });
    assert!(block.toggle_line_comment());
    assert_eq!(block.lines, ["  # a", "  #   b"]);
    block.selection = Some(EditorSelection {
        anchor: (0, 0),
        head: (1, 7),
    });
    assert!(block.toggle_line_comment());
    assert_eq!(block.lines, ["  a", "    b"]);

    // Unknown language is a no-op.
    let mut unknown = editor_with("x = 1");
    assert!(!unknown.toggle_line_comment());
    assert_eq!(unknown.lines, ["x = 1"]);
}

/// The issue's component (#1623).
const APP_TSX: &str = "export function App({ name }: { name: string }) {\n  return (\n    <div className=\"app\">\n      <h1>Hello {name}</h1>\n      <p>Welcome</p>\n    </div>\n  );\n}";

fn jsx_editor(lang: LangKind) -> Editor {
    let mut e = editor_with(APP_TSX);
    e.lang = Some(lang);
    e
}

/// #1623: line and block comment toggles inside JSX children and closing tags
/// use `{/* … */}`, round-trip even across unparseable closing-tag comments,
/// and never nest on mixed selections.
#[test]
fn toggle_comments_in_jsx_children_and_closing_tags() {
    for lang in [LangKind::Tsx, LangKind::JavaScript] {
        let mut e = jsx_editor(lang);
        e.cursor_row = 4;
        assert!(e.toggle_line_comment());
        assert_eq!(e.lines[4], "      {/* <p>Welcome</p> */}", "{lang:?}");
        assert!(e.toggle_line_comment());
        assert_eq!(e.lines[4], "      <p>Welcome</p>", "{lang:?}");
    }

    // Multiline selection of JSX child lines and mixed already-commented selection.
    let mut e = jsx_editor(LangKind::Tsx);
    e.cursor_row = 3;
    assert!(e.toggle_line_comment());
    e.selection = Some(EditorSelection {
        anchor: (3, 0),
        head: (4, 3),
    });
    assert!(e.toggle_line_comment());
    assert_eq!(e.lines[3], "      {/* <h1>Hello {name}</h1> */}");
    assert_eq!(e.lines[4], "      {/* <p>Welcome</p> */}");
    assert!(e.toggle_line_comment());
    assert_eq!(e.lines[3], "      <h1>Hello {name}</h1>");
    assert_eq!(e.lines[4], "      <p>Welcome</p>");

    // Commented closing tag (making markup unparseable) still uncomments itself and sibling.
    let mut close = jsx_editor(LangKind::Tsx);
    close.cursor_row = 4;
    assert!(close.toggle_line_comment());
    close.cursor_row = 5;
    assert!(close.toggle_line_comment());
    assert_eq!(close.lines[5], "    {/* </div> */}");
    assert!(close.toggle_line_comment());
    assert_eq!(close.lines[5], "    </div>");
    assert!(close.toggle_line_comment());
    close.cursor_row = 4;
    assert!(close.toggle_line_comment());
    assert_eq!(close.lines[4], "      <p>Welcome</p>");

    // Block comment toggle wraps and unwraps JSX child and closing tag in `{/* … */}`.
    for (row, before, wrapped) in [
        (4, "      <p>Welcome</p>", "      {/* <p>Welcome</p> */}"),
        (5, "    </div>", "    {/* </div> */}"),
    ] {
        let mut b = jsx_editor(LangKind::Tsx);
        b.cursor_row = row;
        assert!(b.toggle_block_comment());
        assert_eq!(b.lines[row], wrapped);
        b.cursor_row = row;
        assert!(b.toggle_block_comment());
        assert_eq!(b.lines[row], before);
    }
}

/// #1623: outside JSX children (plain code, root tag line, JSX attributes,
/// plain `.ts`, and braced comments in JS blocks) comments keep `//` and `/* */`.
#[test]
fn toggle_comments_outside_jsx_children_keeps_js_tokens() {
    for lang in [LangKind::Tsx, LangKind::JavaScript] {
        let mut e = editor_with("function f() {\n  {/* TODO */}\n}");
        e.lang = Some(lang);
        e.cursor_row = 1;
        assert!(e.toggle_line_comment());
        assert_eq!(e.lines[1], "  // {/* TODO */}", "{lang:?}");
    }

    for (row, want) in [(1, "  // return ("), (2, "    // <div className=\"app\">")] {
        let mut e = jsx_editor(LangKind::Tsx);
        e.cursor_row = row;
        assert!(e.toggle_line_comment());
        assert_eq!(e.lines[row], want);
    }

    let mut attr = editor_with("const el = (\n  <input\n    disabled\n  />\n);");
    attr.lang = Some(LangKind::Tsx);
    attr.cursor_row = 2;
    assert!(attr.toggle_line_comment());
    assert_eq!(attr.lines[2], "    // disabled");

    let mut ts = editor_with("const x = 1;\nconst y = 2;");
    ts.lang = Some(LangKind::TypeScript);
    assert!(ts.toggle_line_comment());
    assert_eq!(ts.lines[0], "// const x = 1;");

    let mut blk = jsx_editor(LangKind::Tsx);
    blk.selection = Some(EditorSelection {
        anchor: (1, 2),
        head: (1, 8),
    });
    assert!(blk.toggle_block_comment());
    assert_eq!(blk.lines[1], "  /* return */ (");
}

/// #1161, #1181: languages with only block comments (XML, HTML, CSS, Markdown)
/// wrap/unwrap single lines and multiline selections on Toggle Line Comment
/// (leaving blank lines out), while line-comment languages keep their line token.
#[test]
fn toggle_line_comment_block_fallback_for_markup_and_css() {
    for (lang, text, commented) in [
        (LangKind::Html, "  <ul>", "  <!-- <ul> -->"),
        (LangKind::Css, "body {", "/* body { */"),
        (LangKind::Markdown, "# Title", "<!-- # Title -->"),
        (LangKind::Xml, "<a/>", "<!-- <a/> -->"),
    ] {
        let mut e = editor_with(text);
        e.lang = Some(lang);
        e.cursor_col = text.chars().count() - 1;
        assert!(e.toggle_line_comment(), "{lang:?}");
        assert_eq!(e.lines, [commented], "{lang:?}");
        assert!(e.toggle_line_comment(), "{lang:?} unwrap");
        assert_eq!(e.lines, [text], "{lang:?}");
        assert_eq!(e.cursor_col, text.chars().count() - 1, "{lang:?} caret");
    }

    // Block comment on XML line also round-trips.
    let mut xml_blk = editor_with("<root>\n  <item id=\"1\">hello</item>\n</root>");
    xml_blk.lang = Some(LangKind::Xml);
    xml_blk.cursor_row = 1;
    assert!(xml_blk.toggle_block_comment());
    assert_eq!(
        xml_blk.lines,
        [
            "<root>",
            "  <!-- <item id=\"1\">hello</item> -->",
            "</root>"
        ]
    );
    assert!(xml_blk.toggle_block_comment());
    assert_eq!(xml_blk.lines[1], "  <item id=\"1\">hello</item>");

    // Multiline selection keeps selection active across toggles; trailing blanks skipped.
    let mut html = editor_with("<ul>\n  <li>a</li>\n  <li>b</li>\n</ul>");
    html.lang = Some(LangKind::Html);
    html.selection = Some(EditorSelection {
        anchor: (1, 5),
        head: (2, 3),
    });
    assert!(html.toggle_line_comment());
    assert_eq!(
        html.lines,
        ["<ul>", "  <!-- <li>a</li>", "  <li>b</li> -->", "</ul>"]
    );
    assert!(html.selection.is_some_and(|s| s.has_area()));
    assert!(html.toggle_line_comment());
    assert_eq!(
        html.lines,
        ["<ul>", "  <li>a</li>", "  <li>b</li>", "</ul>"]
    );

    let mut trail_blank = editor_with("<ul>\n  <li>one</li>\n</ul>\n\n");
    trail_blank.lang = Some(LangKind::Html);
    trail_blank.selection = Some(EditorSelection {
        anchor: (0, 0),
        head: (3, 0),
    });
    assert!(trail_blank.toggle_line_comment());
    assert_eq!(
        trail_blank.lines,
        ["<!-- <ul>", "  <li>one</li>", "</ul> -->", ""]
    );
    assert!(trail_blank.toggle_line_comment());
    assert_eq!(trail_blank.lines, ["<ul>", "  <li>one</li>", "</ul>", ""]);

    // A selection ending at column zero leaves that line uncommented.
    let mut col0 = editor_with("<a/>\n<b/>\n<c/>");
    col0.lang = Some(LangKind::Xml);
    col0.selection = Some(EditorSelection {
        anchor: (0, 0),
        head: (2, 0),
    });
    assert!(col0.toggle_line_comment());
    assert_eq!(col0.lines, ["<!-- <a/>", "<b/> -->", "<c/>"]);

    // Blank line in HTML is untouched; YAML still uses `#`.
    let mut blank = editor_with("   ");
    blank.lang = Some(LangKind::Html);
    assert!(!blank.toggle_line_comment());
    let mut yaml = editor_with("x: 1");
    yaml.lang = Some(LangKind::Yaml);
    assert!(yaml.toggle_line_comment());
    assert_eq!(yaml.lines, ["# x: 1"]);
}

/// #1181: JSON(C), grammarless extensions, SCSS/Sass/Less vs CSS, batch `@REM`
/// word-boundary handling, and unknown extensions.
#[test]
fn toggle_line_comment_json_grammarless_stylesheets_and_batch() {
    let mut json = editor_with("  \"a\": 1,");
    json.lang = Some(LangKind::Json);
    assert!(json.toggle_line_comment());
    assert_eq!(json.lines, ["  // \"a\": 1,"]);

    for (name, lang, text, commented) in [
        ("App.kt", None, "class App {", "// class App {"),
        ("main.swift", None, "let x = 1", "// let x = 1"),
        (".gitignore", None, "target/", "# target/"),
        (".env.local", None, "KEY=1", "# KEY=1"),
        ("run.ps1", None, "Write-Host hi", "# Write-Host hi"),
        ("Main.hs", None, "main = pure ()", "-- main = pure ()"),
        ("setup.ini", None, "[core]", "; [core]"),
        ("paper.tex", None, "\\section{A}", "% \\section{A}"),
        (
            "a.scss",
            Some(LangKind::Css),
            "  color: red;",
            "  // color: red;",
        ),
        (
            "a.sass",
            Some(LangKind::Css),
            "  color: red;",
            "  // color: red;",
        ),
        ("a.less", None, "  color: red;", "  // color: red;"),
        ("a.css", Some(LangKind::Css), "body {", "/* body { */"),
    ] {
        let mut e = editor_with(text);
        e.lang = lang;
        e.path = Some(PathBuf::from("/tmp/x").join(name));
        assert!(e.toggle_line_comment(), "{name}");
        assert_eq!(e.lines, [commented], "{name}");
        assert!(e.toggle_line_comment(), "{name} uncomment");
        assert_eq!(e.lines, [text], "{name}");
    }

    // Batch files use `@REM` and uncomment `REM`/`@REM` only as whole words.
    let bat = |text: &str| {
        let mut e = editor_with(text);
        e.path = Some(PathBuf::from("/tmp/x/run.bat"));
        e
    };
    let mut b = bat("echo hi");
    assert!(b.toggle_line_comment());
    assert_eq!(b.lines, ["@REM echo hi"]);
    assert!(b.toggle_line_comment());
    assert_eq!(b.lines, ["echo hi"]);
    let mut rem = bat("REM note");
    assert!(rem.toggle_line_comment());
    assert_eq!(rem.lines, ["note"]);
    let mut bare_rem = bat("REM");
    assert!(bare_rem.toggle_line_comment());
    assert_eq!(bare_rem.lines, [""]);
    for text in ["REMOTE.EXE --sync", "@REMOTE.EXE --sync"] {
        let mut cmd = bat(text);
        assert!(cmd.toggle_line_comment());
        assert_eq!(cmd.lines, [format!("@REM {text}")], "{text}");
    }

    // Unknown extension is untouched.
    let mut unknown = editor_with("x = 1");
    unknown.path = Some(PathBuf::from("/tmp/x/notes.unknownext"));
    assert!(!unknown.toggle_line_comment());
    assert_eq!(unknown.lines, ["x = 1"]);
}

/// #1157: `open_new_file` binds a clean empty buffer created on first save,
/// detects external creation before save, preserves existing files, and refuses
/// missing parent directories.
#[test]
fn open_new_file_lifecycle_external_creation_and_missing_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let py = tmp.path().join("notes.py");
    let mut e = Editor::new();
    e.open_new_file(&py).unwrap();
    assert_eq!(e.path.as_deref(), Some(py.as_path()));
    assert_eq!(e.lines, [String::new()]);
    assert!(!e.dirty && !py.exists() && !e.disk_changed_externally());
    assert_eq!(e.language_label(), "Python");
    assert!(e.status.contains("saving creates it"), "{}", e.status);
    e.insert_str("x = 1");
    assert!(matches!(e.save_to_disk().unwrap(), SaveOutcome::Saved));
    assert_eq!(std::fs::read_to_string(&py).unwrap().trim_end(), "x = 1");
    assert!(!e.disk_changed_externally());

    // External creation before save triggers conflict when dirty, reloads when clean.
    let txt = tmp.path().join("notes.txt");
    let mut conflict = Editor::new();
    conflict.open_new_file(&txt).unwrap();
    std::fs::write(&txt, "theirs\n").unwrap();
    assert!(conflict.disk_changed_externally());
    conflict.insert_str("mine");
    assert!(matches!(
        conflict.save_to_disk().unwrap(),
        SaveOutcome::DiskConflict
    ));
    assert_eq!(std::fs::read_to_string(&txt).unwrap(), "theirs\n");

    std::fs::remove_file(&txt).unwrap();
    let mut clean = Editor::new();
    clean.open_new_file(&txt).unwrap();
    std::fs::write(&txt, "theirs\n").unwrap();
    assert!(matches!(
        clean.reload_or_flag_conflict(),
        ExternalChange::Reloaded
    ));
    assert_eq!(clean.lines[0], "theirs");
    assert!(!clean.disk_changed_externally());

    // Existing file opens with its text; missing parent directory errors cleanly.
    let mut existing = Editor::new();
    existing.open_new_file(&txt).unwrap();
    assert_eq!(existing.lines[0], "theirs");

    let mut missing = Editor::new();
    let err = missing
        .open_new_file(&tmp.path().join("gone/new.txt"))
        .unwrap_err();
    assert!(err.to_string().contains("no such directory"), "{err}");
    assert!(missing.path.is_none());
}

// ---- Toggle Block Comment (Shift+Alt+A) ----

/// Toggle Block Comment wraps and unwraps selections in Rust (`/* */`) and
/// Python (`""" """`), and preserves indent & next line on whole-line toggles.
#[test]
fn toggle_block_comment_wraps_unwraps_rust_python_and_whole_line() {
    let mut rs = editor_with("let x = 1;");
    rs.lang = Some(LangKind::Rust);
    rs.selection = Some(EditorSelection {
        anchor: (0, 4),
        head: (0, 5),
    });
    assert!(rs.toggle_block_comment());
    assert_eq!(rs.lines, ["let /* x */ = 1;"]);
    rs.selection = Some(EditorSelection {
        anchor: (0, 4),
        head: (0, 11),
    });
    assert!(rs.toggle_block_comment());
    assert_eq!(rs.lines, ["let x = 1;"]);

    let mut py = editor_with("x = 1");
    py.lang = Some(LangKind::Python);
    py.selection = Some(EditorSelection {
        anchor: (0, 0),
        head: (0, 5),
    });
    assert!(py.toggle_block_comment());
    assert_eq!(py.lines, ["\"\"\" x = 1 \"\"\""]);
    py.selection = Some(EditorSelection {
        anchor: (0, 0),
        head: (0, 13),
    });
    assert!(py.toggle_block_comment());
    assert_eq!(py.lines, ["x = 1"]);

    // Whole-line selection & cursor-line keep indent and next line.
    let mut line = editor_with("    foo\nbar");
    line.lang = Some(LangKind::Rust);
    line.selection = Some(EditorSelection {
        anchor: (0, 0),
        head: (1, 0),
    });
    assert!(line.toggle_block_comment());
    assert_eq!(line.lines, ["    /* foo */", "bar"]);
    assert_eq!((line.cursor_row, line.cursor_col), (0, 13));
    line.cursor_row = 0;
    assert!(line.toggle_block_comment());
    assert_eq!(line.lines, ["    foo", "bar"]);
}

#[test]
fn pasting_crlf_or_cr_text_splits_lines_without_stray_returns() {
    let mut e = editor_with("");
    e.insert_str_as("a\r\nb\rc", crate::provenance::Seat::Me);
    assert_eq!(e.lines, ["a", "b", "c"]);
}

// ---- Join Lines ----

/// Join Lines merges current with next, merges a multiline selection, and is a
/// no-op on the last line.
#[test]
fn join_lines_single_selection_and_last_line_noop() {
    let mut single = editor_with("hello\n    world");
    single.join_lines();
    assert_eq!(single.lines, ["hello world"]);

    let mut sel = editor_with("a\n  b\n  c\nd");
    sel.selection = Some(EditorSelection {
        anchor: (0, 0),
        head: (2, 3),
    });
    sel.cursor_row = 2;
    sel.join_lines();
    assert_eq!(sel.lines, ["a b c", "d"]);

    let mut last = editor_with("a\nb");
    last.cursor_row = 1;
    last.join_lines();
    assert_eq!(last.lines, ["a", "b"]);
}

// ---- Transform Case ----

/// #1016: Upper/Lower/Title transforms apply to selections and fallback to the
/// word at cursor, while `title_case` keeps contractions/possessives whole.
#[test]
fn transform_case_upper_lower_title_and_contractions() {
    for (text, sel, kind, want) in [
        (
            "hello world",
            Some(((0, 0), (0, 5))),
            CaseTransform::Upper,
            "HELLO world",
        ),
        (
            "HELLO world",
            Some(((0, 0), (0, 5))),
            CaseTransform::Lower,
            "hello world",
        ),
        (
            "hello there world",
            Some(((0, 0), (0, 17))),
            CaseTransform::Title,
            "Hello There World",
        ),
        ("alpha beta", None, CaseTransform::Upper, "alpha BETA"),
    ] {
        let mut e = editor_with(text);
        if let Some((anchor, head)) = sel {
            e.selection = Some(EditorSelection { anchor, head });
        } else {
            e.cursor_col = 7;
        }
        e.transform_selection_case(kind);
        assert_eq!(e.lines, [want], "{kind:?} on {text:?}");
    }

    for (src, want) in [
        (
            "## don't stop believing: it's the journey's end",
            "## Don't Stop Believing: It's The Journey's End",
        ),
        (
            "we'll be there by o'clock, won't we?",
            "We'll Be There By O'clock, Won't We?",
        ),
        ("don\u{2019}t it\u{2019}s", "Don\u{2019}t It\u{2019}s"),
        ("'tis the season", "'Tis The Season"),
        ("say 'hello' twice", "Say 'Hello' Twice"),
    ] {
        assert_eq!(title_case(src), want, "{src:?}");
    }
}

/// #956: Enter twice or moving off an auto-indented blank line trims its
/// whitespace (clamping selections), while typing on or staying on it keeps it.
#[test]
fn auto_indent_blank_line_clears_on_second_enter_or_leave() {
    let mut e = editor_with("def area(w, h):\n    return w * h");
    (e.cursor_row, e.cursor_col) = (1, 16);
    e.insert_newline();
    assert_eq!(e.lines[2], "    ");
    e.insert_newline();
    for c in "total".chars() {
        e.insert_char(c);
    }
    assert_eq!(
        e.lines,
        ["def area(w, h):", "    return w * h", "", "    total"]
    );
    e.undo();
    e.undo();
    assert_eq!(e.lines, ["def area(w, h):", "    return w * h", "    "]);

    // Moving off with nothing typed clears it; staying on it keeps it.
    let mut left = editor_with("if x:\n    a = 1\n    b = 2");
    (left.cursor_row, left.cursor_col) = (1, 9);
    left.insert_newline();
    left.trim_auto_indent(false);
    assert_eq!(
        (left.lines[2].as_str(), left.cursor_col),
        ("    ", 4),
        "staying keeps indent"
    );
    left.move_down();
    left.trim_auto_indent(false);
    assert_eq!(left.lines[2], "");
    assert!(left.dirty);

    // Typing keeps the indentation.
    let mut typed = editor_with("if x:\n    a = 1\n    b = 2");
    (typed.cursor_row, typed.cursor_col) = (1, 9);
    typed.insert_newline();
    typed.insert_char('c');
    typed.move_down();
    typed.trim_auto_indent(false);
    assert_eq!(typed.lines[2], "    c");

    // Selection anchored on cleared line clamps to col 0.
    let mut sel = editor_with("if x:\n    a = 1\n    b = 2");
    (sel.cursor_row, sel.cursor_col) = (1, 9);
    sel.insert_newline();
    sel.selection = Some(EditorSelection {
        anchor: (2, 4),
        head: (3, 4),
    });
    (sel.cursor_row, sel.cursor_col) = (3, 4);
    sel.trim_auto_indent(false);
    assert_eq!(sel.lines[2], "");
    assert_eq!(sel.selection.map(|s| s.anchor), Some((2, 0)));
}

/// #1573: identifier naming-style conversions (Camel/Pascal/Snake/Kebab),
/// non-identifier preservation, multi-caret bare words, kebab identifiers, and
/// stopping at subtraction minuses.
#[test]
fn identifier_case_naming_styles_non_identifiers_and_caret_boundaries() {
    use CaseTransform::*;
    for (from, kind, want) in [
        ("user_name", Camel, "userName"),
        ("user_name", Pascal, "UserName"),
        ("user_name", Kebab, "user-name"),
        ("userName", Snake, "user_name"),
        ("UserName", Snake, "user_name"),
        ("user-name", Snake, "user_name"),
        ("parseHTTPResponse", Snake, "parse_http_response"),
        ("parseHTTPResponse", Camel, "parseHttpResponse"),
        ("HTTPServer", Kebab, "http-server"),
        ("Base64Encoder", Snake, "base64_encoder"),
        ("utf8", Pascal, "Utf8"),
        ("_private_var", Camel, "_privateVar"),
        ("__dunder__", Pascal, "__Dunder__"),
        ("user_name total_count", Camel, "userName totalCount"),
        ("a.user_name(x_y)", Pascal, "A.UserName(XY)"),
        ("42 - 7", Camel, "42 - 7"),
        ("___", Snake, "___"),
        ("", Kebab, ""),
        ("a_b,\n  c_d;", Camel, "aB,\n  cD;"),
        ("already_snake", Snake, "already_snake"),
    ] {
        assert_eq!(identifier_case(from, kind), want, "{from:?} -> {kind:?}");
    }

    // Multi-caret bare words both transform.
    let mut multi = editor_with("a_b = c_d");
    multi.cursor_col = 1;
    multi.carets = vec![EditorSelection::new(0, 7)];
    multi.transform_selection_case(Camel);
    assert_eq!(multi.lines, ["aB = cD"]);

    // Kebab-case identifier taken whole from word or hyphen; subtraction minus is not.
    for col in [5, 8, 12] {
        let mut e = editor_with("let user-name = 1;");
        e.cursor_col = col;
        e.transform_selection_case(Snake);
        assert_eq!(e.lines, ["let user_name = 1;"], "caret at {col}");
    }
    for (text, col) in [("let x = total-5;", 9), ("let x = -count;", 10)] {
        let mut e = editor_with(text);
        e.cursor_col = col;
        e.transform_selection_case(Camel);
        assert_eq!(e.lines, [text], "minus stop at {col} in {text}");
    }
}

// ---- Line commands with several selections (#1467) ----

/// The issue's buffer with every `foo` selected by three Ctrl+D presses.
fn three_foo_selections() -> Editor {
    let mut e = editor_with("let foo = 1;\nlet bar = foo + 2;\nlet baz = foo * 3;");
    e.lang = Some(LangKind::JavaScript);
    e.cursor_row = 0;
    e.cursor_col = 5;
    for _ in 0..3 {
        e.select_next_occurrence();
    }
    assert_eq!(e.carets.len(), 2, "three selections to start from");
    e
}

/// The text under the primary selection and under every extra caret.
fn selected_texts(e: &Editor) -> Vec<String> {
    let mut out: Vec<String> = e
        .carets
        .iter()
        .chain(e.selection.iter())
        .map(|s| {
            let (a, b) = s.normalised();
            e.char_range_text(a, b)
        })
        .collect();
    out.sort();
    out
}

/// A bare caret at each `(row, col)`, the first one primary.
fn carets_at(e: &mut Editor, at: &[(usize, usize)]) {
    e.selection = None;
    e.cursor_row = at[0].0;
    e.cursor_col = at[0].1;
    e.carets = at[1..]
        .iter()
        .map(|&(r, c)| EditorSelection::new(r, c))
        .collect();
}

/// Every caret's row, the primary's included, in order.
fn caret_rows(e: &Editor) -> Vec<usize> {
    let mut rows: Vec<usize> = e.carets.iter().map(|s| s.head.0).collect();
    rows.push(e.cursor_row);
    rows.sort_unstable();
    rows
}

/// #1637: `bump_number` bumps after every caret in one undo step, deduplicates
/// carets sharing one number, handles multiple numbers on one line, leaves
/// carets with no number in place, and keeps single-caret behavior intact.
#[test]
fn multi_caret_bump_number_shared_numbers_no_match_and_undo() {
    let mut e = three_foo_selections();
    assert!(e.bump_number(1));
    assert_eq!(
        e.lines,
        ["let foo = 2;", "let bar = foo + 3;", "let baz = foo * 4;"]
    );
    assert_eq!(e.carets.len(), 2);
    let mut at: Vec<(usize, usize)> = e.carets.iter().map(|s| s.head).collect();
    at.push((e.cursor_row, e.cursor_col));
    at.sort_unstable();
    assert_eq!(at, [(0, 10), (1, 16), (2, 16)]);
    assert!(e.undo());
    assert_eq!(
        e.lines,
        ["let foo = 1;", "let bar = foo + 2;", "let baz = foo * 3;"]
    );

    let mut dec = three_foo_selections();
    assert!(dec.bump_number(-1));
    assert_eq!(
        dec.lines,
        ["let foo = 0;", "let bar = foo + 1;", "let baz = foo * 2;"]
    );

    let mut shared = editor_with("x = 19; y = 5;");
    carets_at(&mut shared, &[(0, 4), (0, 5)]);
    assert!(shared.bump_number(1));
    assert_eq!(shared.lines, ["x = 20; y = 5;"]);

    let mut same_line = editor_with("x = 19; y = 5;");
    carets_at(&mut same_line, &[(0, 0), (0, 8)]);
    assert!(same_line.bump_number(10));
    assert_eq!(same_line.lines, ["x = 29; y = 15;"]);
    assert_eq!(same_line.carets.len(), 1);

    let mut partial = editor_with("n = 1\nno number");
    carets_at(&mut partial, &[(0, 0), (1, 3)]);
    assert!(partial.bump_number(1));
    assert_eq!(partial.lines, ["n = 2", "no number"]);
    assert_eq!(partial.carets[0].head, (1, 3));

    let mut single = editor_with("x = 41");
    assert!(single.bump_number(1));
    assert_eq!(
        (
            single.lines[0].as_str(),
            single.cursor_col,
            single.carets.is_empty()
        ),
        ("x = 42", 5, true)
    );
    assert!(!editor_with("none").bump_number(1));
}

/// #1637: `transpose_chars` swaps at every caret in one undo step, avoids
/// compounding overlapping carets, handles disjoint same-line swaps, and
/// preserves single-caret mid-line and EOL behavior.
#[test]
fn multi_caret_transpose_disjoint_overlapping_and_undo() {
    let mut e = editor_with("let foo = 1;\nlet bar = foo + 2;\nlet baz = foo * 3;");
    carets_at(&mut e, &[(2, 5), (0, 5), (1, 5)]);
    e.transpose_chars();
    assert_eq!(
        e.lines,
        ["let ofo = 1;", "let abr = foo + 2;", "let abz = foo * 3;"]
    );
    assert_eq!(caret_rows(&e), [0, 1, 2]);
    assert_eq!(
        (e.cursor_row, e.cursor_col),
        (2, 6),
        "primary stays primary"
    );
    assert!(e.carets.iter().all(|s| s.head.1 == 6));
    assert!(e.undo());
    assert_eq!(
        (e.lines[0].as_str(), e.lines[2].as_str()),
        ("let foo = 1;", "let baz = foo * 3;")
    );

    // Overlapping swaps do not compound; disjoint same-line swaps both run.
    let mut overlap = editor_with("ab\nx");
    carets_at(&mut overlap, &[(0, 1), (0, 2)]);
    overlap.transpose_chars();
    assert_eq!(overlap.lines, ["a", "bx"]);

    let mut disjoint = editor_with("abcd");
    carets_at(&mut disjoint, &[(0, 1), (0, 3)]);
    disjoint.transpose_chars();
    assert_eq!(disjoint.lines, ["badc"]);
}

/// #1467, #1570: `transform_selection_case` transforms every selection or bare
/// caret word in one undo step, handles multiple selections on one line, and
/// merges nested or partly overlapping selections while preserving direction.
#[test]
fn multi_caret_transform_case_selections_bare_carets_and_overlaps() {
    let mut e = three_foo_selections();
    e.transform_selection_case(CaseTransform::Upper);
    assert_eq!(
        e.lines,
        ["let FOO = 1;", "let bar = FOO + 2;", "let baz = FOO * 3;"]
    );
    assert_eq!(selected_texts(&e), ["FOO", "FOO", "FOO"]);
    assert!(e.undo());
    assert_eq!(
        e.lines,
        ["let foo = 1;", "let bar = foo + 2;", "let baz = foo * 3;"]
    );

    let mut bare = editor_with("alpha beta\ngamma delta");
    carets_at(&mut bare, &[(1, 7), (0, 1)]);
    bare.transform_selection_case(CaseTransform::Upper);
    assert_eq!(bare.lines, ["ALPHA beta", "gamma DELTA"]);
    assert_eq!(
        (bare.cursor_row, bare.cursor_col, bare.carets.len()),
        (1, 7, 1)
    );

    let mut same_line = editor_with("foo bar foo");
    same_line.selection = Some(EditorSelection {
        anchor: (0, 8),
        head: (0, 11),
    });
    same_line.carets = vec![EditorSelection {
        anchor: (0, 0),
        head: (0, 3),
    }];
    same_line.transform_selection_case(CaseTransform::Title);
    assert_eq!(same_line.lines, ["Foo bar Foo"]);
    assert_eq!(selected_texts(&same_line), ["Foo", "Foo"]);

    // #1570: nested and partly overlapping selections merge into one.
    let mut nested = editor_with("hello world");
    nested.selection = Some(EditorSelection {
        anchor: (0, 2),
        head: (0, 3),
    });
    nested.carets = vec![EditorSelection {
        anchor: (0, 0),
        head: (0, 5),
    }];
    nested.transform_selection_case(CaseTransform::Upper);
    assert_eq!(nested.lines, ["HELLO world"]);
    assert_eq!(selected_texts(&nested), ["HELLO"]);

    let mut partial = editor_with("hello world");
    partial.selection = Some(EditorSelection {
        anchor: (0, 8),
        head: (0, 3),
    });
    partial.carets = vec![EditorSelection {
        anchor: (0, 0),
        head: (0, 5),
    }];
    partial.transform_selection_case(CaseTransform::Upper);
    assert_eq!(partial.lines, ["HELLO WOrld"]);
    assert_eq!(selected_texts(&partial), ["HELLO WO"]);
    assert_eq!(
        partial.selection.unwrap().head,
        (0, 0),
        "direction preserved"
    );
}

/// #1467: line and block comment toggles operate across all selections, shift
/// selections with their text, deduplicate same-line carets, and leave carets
/// inside leading indentation unchanged.
#[test]
fn multi_caret_line_and_block_comments_preserve_selections_and_dedup_lines() {
    let mut line = three_foo_selections();
    assert!(line.toggle_line_comment());
    assert_eq!(
        line.lines,
        [
            "// let foo = 1;",
            "// let bar = foo + 2;",
            "// let baz = foo * 3;"
        ]
    );
    assert_eq!(selected_texts(&line), ["foo", "foo", "foo"]);
    assert!(line.toggle_line_comment());
    assert_eq!(
        line.lines,
        ["let foo = 1;", "let bar = foo + 2;", "let baz = foo * 3;"]
    );
    assert_eq!(selected_texts(&line), ["foo", "foo", "foo"]);

    let mut dedup = editor_with("let a = 1;\nlet b = 2;\nlet c = 3;");
    dedup.lang = Some(LangKind::JavaScript);
    carets_at(&mut dedup, &[(0, 1), (0, 5), (2, 0)]);
    assert!(dedup.toggle_line_comment());
    assert_eq!(
        dedup.lines,
        ["// let a = 1;", "let b = 2;", "// let c = 3;"]
    );

    let mut indent = editor_with("    let x = 1;");
    indent.lang = Some(LangKind::Rust);
    carets_at(&mut indent, &[(0, 2)]);
    assert!(indent.toggle_line_comment());
    assert_eq!(
        (indent.lines[0].as_str(), indent.cursor_col),
        ("    // let x = 1;", 2)
    );

    let mut blk = three_foo_selections();
    assert!(blk.toggle_block_comment());
    assert_eq!(
        blk.lines,
        [
            "let /* foo */ = 1;",
            "let bar = /* foo */ + 2;",
            "let baz = /* foo */ * 3;"
        ]
    );
    assert_eq!(
        (blk.carets.len(), blk.cursor_row, blk.cursor_col),
        (2, 2, 19)
    );
}

/// #1467: multi-caret duplicate (down/up/adjacent block/undo) and move lines
/// (down/up, edge no-ops when a caret touches first/last line, single-caret control).
#[test]
fn multi_caret_duplicate_and_move_lines_with_edge_noops() {
    let mut dup_down = editor_with("a\nb\nc");
    carets_at(&mut dup_down, &[(2, 0), (0, 0)]);
    dup_down.duplicate_lines_down();
    assert_eq!(dup_down.lines, ["a", "a", "b", "c", "c"]);
    assert_eq!(caret_rows(&dup_down), [1, 4]);
    assert!(dup_down.undo());
    assert_eq!(dup_down.lines, ["a", "b", "c"]);

    let mut dup_up = editor_with("a\nb\nc");
    carets_at(&mut dup_up, &[(2, 0), (0, 0)]);
    dup_up.duplicate_lines_up();
    assert_eq!(dup_up.lines, ["a", "a", "b", "c", "c"]);
    assert_eq!(caret_rows(&dup_up), [0, 3]);

    let mut adj = editor_with("a\nb\nc");
    carets_at(&mut adj, &[(1, 0), (0, 0)]);
    adj.duplicate_lines_down();
    assert_eq!(adj.lines, ["a", "b", "a", "b", "c"]);
    assert_eq!(caret_rows(&adj), [2, 3]);

    let mut md = editor_with("a\nb\nc\nd");
    carets_at(&mut md, &[(2, 0), (0, 0)]);
    md.move_lines_down();
    assert_eq!(md.lines, ["b", "a", "d", "c"]);
    assert_eq!(caret_rows(&md), [1, 3]);

    let mut mu = editor_with("a\nb\nc\nd");
    carets_at(&mut mu, &[(3, 0), (1, 0)]);
    mu.move_lines_up();
    assert_eq!(mu.lines, ["b", "a", "d", "c"]);
    assert_eq!(caret_rows(&mu), [0, 2]);

    // Edge no-ops when any caret sits on the boundary row.
    let mut edge = editor_with("a\nb\nc");
    carets_at(&mut edge, &[(2, 0), (0, 0)]);
    edge.move_lines_down();
    edge.move_lines_up();
    assert_eq!(edge.lines, ["a", "b", "c"]);
    assert_eq!(caret_rows(&edge), [0, 2]);

    let mut one = editor_with("a\nb\nc");
    carets_at(&mut one, &[(0, 0)]);
    one.move_lines_down();
    assert_eq!(
        (
            line_strs(&one.lines).as_slice(),
            caret_rows(&one).as_slice()
        ),
        (["b", "a", "c"].as_slice(), [1].as_slice())
    );
}

/// #1467: multi-caret join lines (including a caret on the last line),
/// independent multi-selection sort, and merging carets that collide on backspace.
#[test]
fn multi_caret_join_sort_and_caret_merge_on_backspace() {
    let mut join = editor_with("a\n  b\nc\n  d");
    carets_at(&mut join, &[(2, 0), (0, 0)]);
    join.join_lines();
    assert_eq!(join.lines, ["a b", "c d"]);
    assert_eq!(
        (join.cursor_row, join.cursor_col, join.carets[0].head),
        (1, 1, (0, 1))
    );

    let mut join_last = editor_with("a\nb\nc");
    carets_at(&mut join_last, &[(2, 0), (0, 0)]);
    join_last.join_lines();
    assert_eq!(join_last.lines, ["a b", "c"]);
    assert_eq!(caret_rows(&join_last), [0, 1]);

    let mut sort = editor_with("c\nb\na\nz\ny\nx\n0");
    sort.selection = Some(EditorSelection {
        anchor: (0, 0),
        head: (2, 1),
    });
    sort.carets = vec![EditorSelection {
        anchor: (3, 0),
        head: (5, 1),
    }];
    sort.sort_lines(true);
    assert_eq!(sort.lines, ["a", "b", "c", "x", "y", "z", "0"]);
    assert_eq!(sort.carets.len(), 1);

    let mut merge = editor_with("ab\ncd\nef");
    (merge.cursor_row, merge.cursor_col) = (2, 2);
    merge.carets = vec![EditorSelection::new(2, 1)];
    merge.multi_backspace();
    assert_eq!(merge.lines, ["ab", "cd", ""]);
    assert!(merge.carets.is_empty());
    merge.multi_backspace();
    assert_eq!(merge.lines, ["ab", "cd"]);
}

// ---- Folds follow line inserts and deletes (#1509) ----

const FOLDS_PY: &str = "import os\n\n\ndef alpha():\n    a = 1\n    b = 2\n    return a + b\n\n\ndef beta():\n    return 3\n\n\ndef gamma():\n    x = 1\n    y = 2\n    z = 3\n    return x + y + z\n";

/// The issue's file open from disk, with `alpha` (row 3) and `beta`
/// (row 9) folded.
fn folded_alpha_and_beta() -> (tempfile::TempDir, Editor) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("m.py");
    std::fs::write(&path, FOLDS_PY).unwrap();
    let mut e = Editor::new();
    e.open(&path).unwrap();
    e.toggle_fold(3);
    e.toggle_fold(9);
    assert_eq!(e.folded, std::collections::BTreeSet::from([3, 9]));
    (dir, e)
}

/// Paint a frame: the render pass is where folds used to be dropped.
fn paint(e: &mut Editor) {
    let area = Rect::new(0, 0, 80, 30);
    let mut buf = Buffer::empty(area);
    (&mut *e).render(area, &mut buf);
}

fn folded_rows(e: &Editor) -> Vec<usize> {
    e.folded.iter().copied().collect()
}

/// #1509: folded headers follow inserts below/above, deletes between folds,
/// multi-line paste + undo, net-zero `replace_all_lines`, and untitled buffers.
#[test]
fn folds_follow_inserts_deletes_paste_undo_net_zero_and_untitled() {
    // New line below keeps folds intact.
    let (_d, mut below) = folded_alpha_and_beta();
    below.cursor_row = 17;
    below.cursor_col = below.lines[17].chars().count();
    below.insert_newline();
    for c in "w = 4".chars() {
        below.insert_char(c);
    }
    paint(&mut below);
    assert_eq!(folded_rows(&below), [3, 9]);
    assert!(below.is_line_hidden(4) && below.is_line_hidden(10));

    // New line above shifts both folds down.
    let (_d, mut above) = folded_alpha_and_beta();
    above.cursor_row = 0;
    above.cursor_col = above.lines[0].chars().count();
    above.insert_newline();
    paint(&mut above);
    assert_eq!(folded_rows(&above), [4, 10]);
    assert_eq!(above.lines[4], "def alpha():");
    assert!(above.is_line_hidden(5) && !above.is_line_hidden(4));

    // Line deleted between folds shifts only the lower fold.
    let (_d, mut between) = folded_alpha_and_beta();
    (between.cursor_row, between.cursor_col) = (8, 0);
    between.backspace();
    paint(&mut between);
    assert_eq!(folded_rows(&between), [3, 8]);
    assert_eq!(between.lines[8], "def beta():");

    // Multi-line paste shifts folds down and undo moves them back.
    let (_d, mut paste) = folded_alpha_and_beta();
    (paste.cursor_row, paste.cursor_col) = (0, 0);
    paste.insert_str("# one\n# two\n");
    paint(&mut paste);
    assert_eq!(folded_rows(&paste), [5, 11]);
    assert!(paste.undo());
    paint(&mut paste);
    assert_eq!(folded_rows(&paste), [3, 9]);

    // Net-zero line-count replace_all_lines still shifts folded headers.
    let (_d, mut net0) = folded_alpha_and_beta();
    let mut lines = net0.lines[1..].to_vec();
    lines.push("# tail".to_string());
    net0.replace_all_lines(lines);
    paint(&mut net0);
    assert_eq!(folded_rows(&net0), [2, 8]);
    assert_eq!(net0.lines[2], "def alpha():");
    assert!(net0.is_line_hidden(3) && !net0.is_line_hidden(2));

    // Untitled buffer without a path tracks folds across edits too.
    let mut untitled = Editor::new();
    untitled.insert_str(FOLDS_PY);
    untitled.toggle_fold(3);
    untitled.toggle_fold(9);
    untitled.cursor_row = 0;
    untitled.cursor_col = untitled.lines[0].chars().count();
    untitled.insert_newline();
    paint(&mut untitled);
    assert_eq!(folded_rows(&untitled), [4, 10]);
    assert_eq!(untitled.lines[4], "def alpha():");
}

/// #1509: deleting a folded header drops only that fold, editing inside a fold
/// opens only that fold, and moving/sorting over a fold drops it.
#[test]
fn folds_drop_on_header_delete_interior_edit_and_unfolded_move_or_sort() {
    let (_d, mut del) = folded_alpha_and_beta();
    del.unfold_all();
    del.toggle_fold(3);
    del.toggle_fold(13);
    del.selection = Some(EditorSelection {
        anchor: (9, 0),
        head: (11, 0),
    });
    (del.cursor_row, del.cursor_col) = (11, 0);
    del.delete_selection();
    paint(&mut del);
    assert_eq!(folded_rows(&del), [3, 11]);
    assert_eq!(del.lines[11], "def gamma():");

    let (_d, mut inner) = folded_alpha_and_beta();
    (inner.cursor_row, inner.cursor_col) = (5, 9);
    inner.insert_newline();
    paint(&mut inner);
    assert_eq!(folded_rows(&inner), [10]);

    // Move or sort lines drops folds whose body would scramble.
    let mut mv = editor_with("let y = 1;\nfn a() {\n    body\n}\ntail");
    mv.toggle_fold(1);
    assert!(mv.is_line_hidden(2));
    mv.cursor_row = 0;
    mv.move_lines_down();
    assert_eq!(mv.lines[0], "fn a() {");
    assert!(!mv.is_line_hidden(2));

    let mut srt = editor_with("b\n  b1\n  b2\na");
    srt.toggle_fold(0);
    assert!(srt.is_line_hidden(1));
    srt.sort_lines(true);
    assert!((0..4).all(|r| !srt.is_line_hidden(r)));
}

/// A whole-buffer swap drops the selection and every extra caret with the
/// old text (#2074): left on rows the shorter new text no longer has, they
/// indexed past its end on the next frame or keystroke.
#[test]
fn replacing_every_line_drops_the_selection_and_extra_carets() {
    let mut e = editor_with("one\ntwo\nthree\nfour\nfive");
    e.cursor_row = 4;
    e.selection = Some(EditorSelection {
        anchor: (3, 0),
        head: (4, 2),
    });
    e.carets = vec![EditorSelection::new(2, 1), EditorSelection::new(4, 3)];
    e.replace_all_lines(vec![String::from("only")]);
    assert!(e.selection.is_none());
    assert!(e.carets.is_empty());
    assert_eq!(e.cursor_row, 0, "the caret clamps into the new text");
}

/// The #1611 file, with `def b()` (row 4, body rows 5-6) folded.
fn folded_b() -> Editor {
    let mut e =
        editor_with("def a():\n    return 1\n\n\ndef b():\n    x = 1\n    return x\nlast = 3");
    e.toggle_fold(4);
    assert_eq!(folded_rows(&e), [4]);
    assert!(e.is_line_hidden(5) && e.is_line_hidden(6));
    e
}

/// #1611: Move Line Up/Down and Copy Line Down treat a closed fold as an
/// atomic block while keeping single-line movement when the fold is open.
#[test]
fn move_and_copy_lines_move_or_duplicate_closed_folds_whole() {
    // Move Line Up below folded function moves it above the whole fold; undo restores.
    let mut up = folded_b();
    (up.cursor_row, up.cursor_col) = (7, 0);
    up.move_lines_up();
    assert_eq!(
        up.lines[3..],
        ["", "last = 3", "def b():", "    x = 1", "    return x"]
    );
    assert_eq!(up.cursor_row, 4);
    paint(&mut up);
    assert_eq!(folded_rows(&up), [5]);
    assert!(up.is_line_hidden(6) && up.is_line_hidden(7));
    assert!(up.undo());
    assert_eq!(up.lines[7], "last = 3");

    // Move Line Down on folded header moves header+body together.
    let mut down_hdr = folded_b();
    (down_hdr.cursor_row, down_hdr.cursor_col) = (4, 0);
    down_hdr.move_lines_down();
    assert_eq!(
        down_hdr.lines[3..],
        ["", "last = 3", "def b():", "    x = 1", "    return x"]
    );
    assert_eq!(down_hdr.cursor_row, 5);
    paint(&mut down_hdr);
    assert_eq!(folded_rows(&down_hdr), [5]);

    // Move Line Down on line above fold jumps below the whole fold.
    let mut down_above = folded_b();
    (down_above.cursor_row, down_above.cursor_col) = (3, 0);
    down_above.move_lines_down();
    assert_eq!(
        down_above.lines[3..],
        ["def b():", "    x = 1", "    return x", "", "last = 3"]
    );
    assert_eq!(down_above.cursor_row, 6);
    paint(&mut down_above);
    assert_eq!(folded_rows(&down_above), [3]);
    assert!(down_above.is_line_hidden(4) && down_above.is_line_hidden(5));

    // Copy Line Down on folded header copies its body too.
    let mut dup = folded_b();
    (dup.cursor_row, dup.cursor_col) = (4, 0);
    dup.duplicate_lines_down();
    assert_eq!(
        dup.lines[4..],
        [
            "def b():",
            "    x = 1",
            "    return x",
            "def b():",
            "    x = 1",
            "    return x",
            "last = 3"
        ]
    );
    assert_eq!(dup.cursor_row, 7);

    // Negative: with no fold or after unfolding, move/copy act on one line.
    let mut open = folded_b();
    open.toggle_fold(4);
    assert!(open.folded.is_empty());
    (open.cursor_row, open.cursor_col) = (4, 0);
    open.move_lines_down();
    assert_eq!(open.lines[4..6], ["    x = 1", "def b():"]);
    open.duplicate_lines_down();
    assert_eq!(open.lines[5..7], ["def b():", "def b():"]);
}

/// #1611: a fold from the language server stays closed over its text
/// through a Move Line and its undo: the undo brings back the spans that
/// described the restored text, not the ones the move rewrote.
#[test]
fn undoing_a_move_keeps_a_server_fold_closed() {
    use crate::lsp::manager::{FoldRangeKind, FoldingRangeItem};
    let mut e = editor_with("a\nb {\nc\nd\n}\ne");
    e.set_lsp_folds(vec![FoldingRangeItem {
        start_line: 1,
        end_line: 3,
        kind: FoldRangeKind::Other,
    }]);
    e.toggle_fold(1);
    assert!(e.is_line_hidden(2) && e.is_line_hidden(3));
    (e.cursor_row, e.cursor_col) = (1, 0);
    e.move_lines_down();
    paint(&mut e);
    assert_eq!(folded_rows(&e), [2], "{:?}", e.lines);
    assert!(e.undo());
    paint(&mut e);
    assert_eq!(e.lines[1], "b {");
    assert_eq!(folded_rows(&e), [1]);
    assert!(e.is_line_hidden(2) && e.is_line_hidden(3));
}

// ---- Sort Lines ----

/// #1018: Sort Lines sorts selections or whole buffers ascending/descending
/// using locale-style case/diacritic collation, and clamps cursor columns safely.
#[test]
fn sort_lines_asc_desc_whole_buffer_collation_and_cursor_clamp() {
    let mut sel = editor_with("banana\napple\ncherry");
    sel.selection = Some(EditorSelection {
        anchor: (0, 0),
        head: (2, 6),
    });
    sel.sort_lines(true);
    assert_eq!(sel.lines, ["apple", "banana", "cherry"]);
    sel.sort_lines(false);
    assert_eq!(sel.lines, ["cherry", "banana", "apple"]);

    let mut whole = editor_with("c\na\nb");
    whole.sort_lines(true);
    assert_eq!(whole.lines, ["a", "b", "c"]);

    // #1018: case/diacritic collation order and exact reverse on descending.
    let mut col = editor_with("banana\nzebra\nApple\n\u{00c9}clair\ncherry\napple\neclair\nBanana");
    col.sort_lines(true);
    let mut expected = [
        "apple",
        "Apple",
        "banana",
        "Banana",
        "cherry",
        "eclair",
        "\u{00c9}clair",
        "zebra",
    ];
    assert_eq!(col.lines, expected);
    col.sort_lines(false);
    expected.reverse();
    assert_eq!(col.lines, expected);

    let mut ties = editor_with("\u{00c9}clair\nEclair\n\u{00e9}clair\neclair");
    ties.sort_lines(true);
    assert_eq!(
        ties.lines,
        ["eclair", "Eclair", "\u{00e9}clair", "\u{00c9}clair"]
    );

    let mut pos = editor_with("c\u{00e1}f\u{00e9}\ncaf\u{00e9}\ncafe");
    pos.sort_lines(true);
    assert_eq!(pos.lines, ["cafe", "caf\u{00e9}", "c\u{00e1}f\u{00e9}"]);

    // Cursor column clamps after sort so subsequent word motion cannot panic.
    let mut clamp = editor_with("zzzzzzzzzz\nb\na");
    (clamp.cursor_row, clamp.cursor_col) = (0, 10);
    clamp.selection = Some(EditorSelection {
        anchor: (0, 0),
        head: (2, 1),
    });
    clamp.sort_lines(true);
    assert_eq!(clamp.lines, ["a", "b", "zzzzzzzzzz"]);
    assert!(clamp.cursor_col <= 1);
    clamp.selection = None;
    clamp.move_word_left();
}

// ---- Trim Trailing Whitespace ----

/// `trim_trailing_whitespace` strips trailing spaces/tabs, clamps the cursor,
/// and returns false on clean buffers.
#[test]
fn trim_trailing_whitespace_strips_clamps_and_noop() {
    let mut e = editor_with("a   \nb\t\n  c  ");
    assert!(e.trim_trailing_whitespace());
    assert_eq!(e.lines, ["a", "b", "  c"]);
    assert!(!e.trim_trailing_whitespace());

    let mut clamp = editor_with("abc    ");
    clamp.cursor_col = 7;
    assert!(clamp.trim_trailing_whitespace());
    assert_eq!(clamp.cursor_col, 3);
}

// ---- Insert Cursor Above / Below ----

/// Inserting cursors above/below clamps to short lines and buffer edges, and
/// Alt+clicking on screen adds then toggles off a secondary caret.
#[test]
fn add_cursor_above_below_and_screen_toggle() {
    let mut below = editor_with("aaaa\nbbbb\ncccc");
    below.cursor_col = 2;
    below.add_cursor_below();
    assert_eq!(
        (
            below.carets.len(),
            below.carets[0].anchor,
            below.carets[0].head
        ),
        (1, (1, 2), (1, 2))
    );

    let mut above = editor_with("aaaa\nbbbb\ncccc");
    (above.cursor_row, above.cursor_col) = (2, 3);
    above.add_cursor_above();
    assert_eq!((above.carets.len(), above.carets[0].head), (1, (1, 3)));

    let mut clamp = editor_with("aaaa\nbb");
    clamp.cursor_col = 4;
    clamp.add_cursor_below();
    assert_eq!(clamp.carets[0].head, (1, 2));

    let mut edge = editor_with("aaaa\nbbbb");
    (edge.cursor_row, edge.cursor_col) = (1, 1);
    edge.add_cursor_below();
    assert!(edge.carets.is_empty());

    // Alt+click adds a caret and clicking the same position toggles it back off.
    let mut click = editor_with("fn main() {}\nlet x = 1;");
    click.last_inner = Rect::new(0, 0, 80, 25);
    click.last_gutter_width = 2;
    assert!(click.add_caret_at_screen(6, 1));
    assert_eq!(
        (click.cursor_row, click.cursor_col, click.carets[0].head),
        (1, 3, (0, 0))
    );
    assert!(click.add_caret_at_screen(3, 0));
    assert!(click.carets.is_empty());
}

/// `select_next_occurrence` selects the word under cursor, adds subsequent
/// matches up to saturation, and returns 0 when off a word.
#[test]
fn select_next_occurrence_grows_wraps_and_noop_off_word() {
    let mut e = editor_with("foo bar foo baz foo");
    e.cursor_col = 1;
    assert_eq!(e.select_next_occurrence(), 1);
    assert!(!e.has_multi_cursor());
    assert_eq!(e.selection.unwrap().normalised(), ((0, 0), (0, 3)));
    assert_eq!(e.select_next_occurrence(), 2);
    assert!(e.has_multi_cursor());
    assert_eq!(e.select_next_occurrence(), 3);
    assert_eq!(
        e.select_next_occurrence(),
        3,
        "wraps without adding duplicates"
    );

    let mut off = editor_with("   foo");
    assert_eq!(off.select_next_occurrence(), 0);
    assert!(off.selection.is_none());
}

#[test]
fn document_link_at_answers_inside_the_range_for_the_stamped_file_only() {
    use crate::lsp::manager::DocumentLinkItem;
    let mut e = editor_with("// see https://example.com/docs for more");
    e.path = Some(std::path::PathBuf::from("/tmp/a.rs"));
    e.apply_document_links(
        std::path::PathBuf::from("/tmp/a.rs"),
        vec![DocumentLinkItem {
            line: 0,
            character: 7,
            end_line: 0,
            end_character: 31,
            target: String::from("https://example.com/docs"),
        }],
    );
    assert_eq!(e.document_link_at(0, 7), Some("https://example.com/docs"));
    assert_eq!(e.document_link_at(0, 30), Some("https://example.com/docs"));
    assert_eq!(e.document_link_at(0, 31), None, "range end is exclusive");
    assert_eq!(e.document_link_at(0, 6), None);
    e.path = Some(std::path::PathBuf::from("/tmp/b.rs"));
    assert_eq!(e.document_link_at(0, 10), None);
}

/// Linked editing mirrors multi-row and same-row typing/backspace across paired
/// tags, resyncs shifting same-row offsets, and reverts both sides on undo.
#[test]
fn linked_editing_mirrors_multi_row_same_row_backspace_and_undo() {
    let mut e = editor_with("<title>\n  text\n</title>");
    e.set_linked_ranges(&[(0, 1, 0, 6), (2, 2, 2, 7)]);
    assert!(e.has_linked_ranges());
    (e.cursor_row, e.cursor_col) = (0, 6);
    e.insert_char('s');
    assert!(e.mirror_linked_edit());
    assert_eq!(
        (e.lines[0].as_str(), e.lines[2].as_str()),
        ("<titles>", "</titles>")
    );
    e.insert_char('x');
    assert!(e.mirror_linked_edit());
    assert_eq!(e.lines[2], "</titlesx>");
    e.backspace();
    assert!(e.mirror_linked_edit());
    assert_eq!(
        (e.lines[0].as_str(), e.lines[2].as_str()),
        ("<titles>", "</titles>")
    );
    assert!(e.undo());
    assert!(!e.mirror_linked_edit() && !e.has_linked_ranges());

    let mut same = editor_with("<b>hi</b>");
    same.set_linked_ranges(&[(0, 1, 0, 2), (0, 7, 0, 8)]);
    same.cursor_col = 2;
    same.insert_char('r');
    assert!(same.mirror_linked_edit());
    assert_eq!(same.lines[0], "<br>hi</br>");
    same.insert_char('x');
    assert!(same.mirror_linked_edit());
    assert_eq!(same.lines[0], "<brx>hi</brx>");
}

/// Linked editing drops the set on delimiters, newlines, boundary deletes of
/// surrounding `<`/`>`, edits outside every range, and rejects multiline or singleton sets.
#[test]
fn linked_editing_rejects_delimiters_boundaries_outside_edits_and_invalid_sets() {
    // Space delimiter clears set without touching sibling.
    let mut space = editor_with("<div>\n</div>");
    space.set_linked_ranges(&[(0, 1, 0, 4), (1, 2, 1, 5)]);
    space.cursor_col = 4;
    space.insert_char(' ');
    assert!(!space.mirror_linked_edit() && !space.has_linked_ranges());
    assert_eq!(space.lines[1], "</div>");

    // Newline inside range clears set.
    let mut nl = editor_with("<div>\n</div>");
    nl.set_linked_ranges(&[(0, 1, 0, 4), (1, 2, 1, 5)]);
    nl.cursor_col = 3;
    nl.insert_newline();
    assert!(!nl.mirror_linked_edit() && !nl.has_linked_ranges());

    // Boundary backspace on `<` and delete-forward on `>` leave sibling untouched.
    let mut bs = editor_with("<div>\n</div>");
    bs.set_linked_ranges(&[(0, 1, 0, 4), (1, 2, 1, 5)]);
    bs.cursor_col = 1;
    bs.backspace();
    assert!(!bs.mirror_linked_edit() && !bs.has_linked_ranges());
    assert_eq!(
        (bs.lines[0].as_str(), bs.lines[1].as_str()),
        ("div>", "</div>")
    );

    let mut del = editor_with("<div>\n</div>");
    del.set_linked_ranges(&[(0, 1, 0, 4), (1, 2, 1, 5)]);
    del.cursor_col = 4;
    del.delete_forward();
    assert!(!del.mirror_linked_edit() && !del.has_linked_ranges());
    assert_eq!(
        (del.lines[0].as_str(), del.lines[1].as_str()),
        ("<div", "</div>")
    );

    // Edit outside every range clears set.
    let mut out = editor_with("<div>body</div>");
    out.set_linked_ranges(&[(0, 1, 0, 4), (0, 11, 0, 14)]);
    out.cursor_col = 7;
    out.insert_char('!');
    assert!(!out.mirror_linked_edit() && !out.has_linked_ranges());
    assert_eq!(out.lines[0], "<div>bo!dy</div>");

    // Multiline and singleton sets are rejected on install.
    let mut bad = editor_with("<a>\n</a>");
    bad.set_linked_ranges(&[(0, 1, 1, 2)]);
    assert!(!bad.has_linked_ranges());
    bad.set_linked_ranges(&[(0, 1, 0, 2)]);
    assert!(!bad.has_linked_ranges());
}

/// #1077: selecting a tag name (double-click / Ctrl+D) and typing the new name
/// must mirror across the closing tag instead of dropping the link on the
/// first keystroke, while selections that cross outside the linked range must
/// still be rejected.
#[test]
fn linked_editing_mirrors_typing_over_selected_tag_name() {
    let mut e = editor_with("<div class=\"card\">\n  <p>Hello</p>\n</div>");
    e.set_linked_ranges(&[(0, 1, 0, 4), (2, 2, 2, 5)]);
    (e.cursor_row, e.cursor_col) = (0, 4);
    e.selection = Some(EditorSelection {
        anchor: (0, 1),
        head: (0, 4),
    });
    for ch in "section".chars() {
        e.insert_char(ch);
        assert!(e.mirror_linked_edit(), "char '{ch}' must mirror");
    }
    assert_eq!(
        (e.lines[0].as_str(), e.lines[2].as_str()),
        ("<section class=\"card\">", "</section>")
    );

    // Same-row pair with reverse selection.
    let mut same = editor_with("<div>hi</div>");
    same.set_linked_ranges(&[(0, 1, 0, 4), (0, 9, 0, 12)]);
    same.cursor_col = 1;
    same.selection = Some(EditorSelection {
        anchor: (0, 4),
        head: (0, 1),
    });
    for ch in "span".chars() {
        same.insert_char(ch);
        assert!(same.mirror_linked_edit());
    }
    assert_eq!(same.lines[0], "<span>hi</span>");

    // Same-row pair replacing closing tag rebases cursor_col as opening tag shrinks/grows.
    let mut closing = editor_with("<div>hi</div>");
    closing.set_linked_ranges(&[(0, 1, 0, 4), (0, 9, 0, 12)]);
    closing.cursor_col = 12;
    closing.selection = Some(EditorSelection {
        anchor: (0, 9),
        head: (0, 12),
    });
    for ch in "span".chars() {
        closing.insert_char(ch);
        assert!(closing.mirror_linked_edit());
        assert!(closing.linked_ranges_contain(closing.cursor_row, closing.cursor_col));
    }
    assert_eq!(
        (closing.lines[0].as_str(), closing.cursor_col),
        ("<span>hi</span>", 14)
    );

    // Partial selection inside tag name (`iv` -> `l`).
    let mut partial = editor_with("<div>\n</div>");
    partial.set_linked_ranges(&[(0, 1, 0, 4), (1, 2, 1, 5)]);
    partial.cursor_col = 4;
    partial.selection = Some(EditorSelection {
        anchor: (0, 2),
        head: (0, 4),
    });
    partial.insert_char('l');
    assert!(partial.mirror_linked_edit());
    assert_eq!(
        (partial.lines[0].as_str(), partial.lines[1].as_str()),
        ("<dl>", "</dl>")
    );

    // Selections crossing outside left (`<d`) or right (`div `) clear the linked set.
    for (src, anchor, head) in [
        ("<div>\n</div>", (0, 0), (0, 2)),
        ("<div class=\"c\">\n</div>", (0, 5), (0, 1)),
    ] {
        let mut out = editor_with(src);
        out.set_linked_ranges(&[(0, 1, 0, 4), (1, 2, 1, 5)]);
        (out.cursor_row, out.cursor_col) = head;
        out.selection = Some(EditorSelection { anchor, head });
        out.insert_char('x');
        assert!(!out.mirror_linked_edit() && !out.has_linked_ranges());
        assert_eq!(out.lines[1], "</div>");
    }

    // Snippet placeholder + linked ranges rebases later snippet tab stops on the same row.
    let mut snip = editor_with("");
    snip.expand_snippet("<${1:div}></div>${2:hello}$0", 0);
    assert_eq!(
        (snip.lines[0].as_str(), snip.selection_text().as_str()),
        ("<div></div>hello", "div")
    );
    snip.set_linked_ranges(&[(0, 1, 0, 4), (0, 7, 0, 10)]);
    for ch in "section".chars() {
        snip.insert_char(ch);
        assert!(snip.mirror_linked_edit());
    }
    assert_eq!(snip.lines[0], "<section></section>hello");
    assert!(snip.snippet_next());
    assert_eq!(snip.selection_text(), "hello");
    assert!(snip.snippet_next());
    assert_eq!(snip.cursor_col, "<section></section>hello".len());
}

/// Syntax expand/shrink selection walks Rust AST ancestry and retraces steps,
/// invalidates after manual cursor moves, and grows every cursor in multi-cursor mode.
#[test]
fn expand_and_shrink_selection_rust_syntax_multi_cursor_and_invalidation() {
    let mut e = editor_with("fn main() {\n    let value = compute(1, 2);\n}");
    e.set_language(Some(crate::highlight::LangKind::Rust));
    (e.cursor_row, e.cursor_col) = (1, 9);
    e.validate_expand_stacks();
    assert!(e.expand_selection_syntax());
    let first = e.selection.expect("first grow").normalised();
    assert!(first.0 <= (1, 8) && first.1 >= (1, 13), "{first:?}");
    assert!(e.expand_selection_syntax());
    let second = e.selection.unwrap().normalised();
    assert!(second.0 <= first.0 && second.1 >= first.1 && second != first);
    assert!(e.shrink_selection_step());
    assert_eq!(e.selection.unwrap().normalised(), first);
    assert!(e.shrink_selection_step());
    assert!(e.selection.is_none());
    assert!(!e.shrink_selection_step());

    // Moving cursor away invalidates stack so shrink does nothing.
    assert!(e.expand_selection_syntax());
    e.clear_selection();
    (e.cursor_row, e.cursor_col) = (0, 0);
    assert!(!e.shrink_selection_step());

    // Multi-cursor grows each caret independently on its own row.
    let mut multi = editor_with("let alpha = 1;\nlet beta = 2;");
    multi.set_language(Some(crate::highlight::LangKind::Rust));
    (multi.cursor_row, multi.cursor_col) = (0, 5);
    multi.carets = vec![EditorSelection::new(1, 5)];
    multi.validate_expand_stacks();
    assert!(multi.expand_selection_syntax());
    assert_eq!(multi.selection.unwrap().normalised().0.0, 0);
    let sec = multi.carets[0].normalised();
    assert!(sec.0.0 == 1 && sec.1.1 > sec.0.1, "{sec:?}");
}

/// Installed LSP selection chains filter non-containing/duplicate spans, and
/// grammarless buffers fall back to line then whole-buffer expansion.
#[test]
fn expand_selection_lsp_chains_and_textual_fallback() {
    let mut e = editor_with("alpha beta\ngamma");
    e.cursor_col = 7;
    e.validate_expand_stacks();
    e.install_selection_chains(vec![vec![
        (0, 6, 0, 10),
        (0, 0, 0, 5),
        (0, 0, 0, 10),
        (0, 0, 0, 10),
        (0, 0, 1, 5),
    ]]);
    for want in [((0, 6), (0, 10)), ((0, 0), (0, 10)), ((0, 0), (1, 5))] {
        assert!(e.expand_selection_from_stack());
        assert_eq!(e.selection.unwrap().normalised(), want);
    }
    assert!(!e.expand_selection_from_stack());

    let mut plain = editor_with("first line here\nsecond");
    plain.cursor_col = 6;
    plain.validate_expand_stacks();
    assert!(plain.expand_selection_syntax());
    assert_eq!(plain.selection.unwrap().normalised(), ((0, 0), (0, 15)));
    assert!(plain.expand_selection_syntax());
    assert_eq!(plain.selection.unwrap().normalised(), ((0, 0), (1, 6)));
    assert!(!plain.expand_selection_syntax());
}

/// Ranges in bytes (#3095) become steps in characters, whatever their order,
/// and the ones that fit no character are left out.
#[test]
fn expand_selection_by_ranges_in_bytes() {
    let mut e = editor_with("é alpha βeta\ngamma");
    e.cursor_col = 9;
    assert_eq!(e.selections_in_bytes(), [(11, 11)]);
    e.validate_expand_stacks();
    e.install_selection_ranges(&[vec![
        (9, 14),
        (10, 14),
        (3, 14),
        (1, 14),
        (0, 14),
        (0, 99),
        (0, 20),
    ]]);
    for want in [
        ((0, 8), (0, 12)),
        ((0, 2), (0, 12)),
        ((0, 0), (0, 12)),
        ((0, 0), (1, 5)),
    ] {
        assert!(e.expand_selection_from_stack());
        assert_eq!(e.selection.unwrap().normalised(), want);
    }
    assert!(!e.expand_selection_from_stack());
    assert_eq!(e.selections_in_bytes(), [(0, 20)]);

    // As deep as a long line can nest.
    let deep = 20_000;
    let mut e = editor_with(&"é".repeat(2 * deep));
    e.cursor_col = deep;
    e.validate_expand_stacks();
    let ranges = (1..=deep).map(|n| (2 * (deep - n), 2 * (deep + n)));
    e.install_selection_ranges(&[ranges.collect()]);
    assert!(e.expand_selection_from_stack());
    let around = ((0, deep - 1), (0, deep + 1));
    assert_eq!(e.selection.unwrap().normalised(), around);
}

#[test]
fn document_colors_splice_a_swatch_cell_and_answer_color_at() {
    use crate::lsp::manager::ColorItem;
    let mut e = editor_with("a { color: #ff0000; }");
    e.path = Some(std::path::PathBuf::from("/tmp/x.css"));
    let item = ColorItem {
        line: 0,
        character: 11,
        end_line: 0,
        end_character: 18,
        red: 255,
        green: 0,
        blue: 0,
        raw: (1.0, 0.0, 0.0, 1.0),
    };
    e.apply_document_colors(std::path::PathBuf::from("/tmp/x.css"), vec![item]);
    let spans = e.row_inlay_spans(0);
    assert_eq!(spans.len(), 1);
    assert_eq!(
        (spans[0].0, spans[0].1.as_str(), spans[0].2),
        (11, "\u{25a0}", Some(Color::Rgb(255, 0, 0)))
    );
    assert!(e.color_at(0, 11).is_some() && e.color_at(0, 18).is_some());
    assert!(e.color_at(0, 10).is_none() && e.color_at(0, 19).is_none());
    e.apply_document_colors(std::path::PathBuf::from("/tmp/x.css"), Vec::new());
    assert!(e.row_inlay_spans(0).is_empty());
    let stale = ColorItem {
        line: 0,
        character: 0,
        end_line: 0,
        end_character: 1,
        red: 1,
        green: 2,
        blue: 3,
        raw: (0.0, 0.0, 0.0, 1.0),
    };
    e.apply_document_colors(std::path::PathBuf::from("/tmp/other.css"), vec![stale]);
    assert!(e.row_inlay_spans(0).is_empty() && e.color_at(0, 0).is_none());
}

/// #1118: column (box) selection uses screen columns, not char indexes, so
/// dragging down before `value` across ASCII, CJK, emoji, and tab-indented
/// lines places every caret right before `v` and keeps typing aligned.
#[test]
fn box_select_aligns_by_screen_column_across_wide_chars_and_tabs() {
    let mut e = editor_with("key1      value\n鍵3       value\nab🎉cd    value\nkey4      value");
    e.last_inner = Rect {
        x: 0,
        y: 0,
        width: 80,
        height: 25,
    };
    e.last_gutter_width = 2; // text_x = 3
    // `value` starts at display cell 10 on all four lines (screen col 13).
    assert!(e.begin_box_select(13, 0));
    e.box_drag_to_screen(13, 3);
    e.end_box_select();
    e.multi_insert_char('|');
    assert_eq!(
        e.lines,
        vec![
            "key1      |value",
            "鍵3       |value",
            "ab🎉cd    |value",
            "key4      |value",
        ]
    );

    // Tab-indented vs space-indented lines also line up on the same screen column.
    let mut tab_ed = editor_with("    value\n\tvalue\n鍵  value");
    tab_ed.set_indent_style(IndentStyle {
        width: 4,
        use_spaces: false,
    });
    tab_ed.last_inner = Rect {
        x: 0,
        y: 0,
        width: 80,
        height: 25,
    };
    tab_ed.last_gutter_width = 2; // text_x = 3; display col 4 is screen col 7
    assert!(tab_ed.begin_box_select(7, 0));
    tab_ed.box_drag_to_screen(7, 2);
    tab_ed.end_box_select();
    tab_ed.multi_insert_char('|');
    assert_eq!(tab_ed.lines, vec!["    |value", "\t|value", "鍵  |value"]);

    // Non-zero-width box selection over a 2-cell wide char includes it whole
    // alongside two ASCII chars on the next row, and keyboard column_select
    // stays aligned by screen column too.
    let mut wide_box = editor_with("鍵abc\nxyabc");
    wide_box.cursor_row = 0;
    wide_box.cursor_col = 0;
    wide_box.column_select(1, 2);
    wide_box.multi_insert_char('Z');
    assert_eq!(wide_box.lines, vec!["Zabc", "Zabc"]);

    // Dragging vertically through a short middle line keeps the dragged screen
    // column intact on the lines above and below.
    let mut short_mid = editor_with("key1      value\n鍵3\nab🎉cd    value");
    short_mid.last_inner = Rect {
        x: 0,
        y: 0,
        width: 80,
        height: 25,
    };
    short_mid.last_gutter_width = 2; // text_x = 3; cell 10 is screen col 13
    assert!(short_mid.begin_box_select(13, 0));
    short_mid.box_drag_to_screen(13, 1);
    short_mid.box_drag_to_screen(13, 2);
    short_mid.end_box_select();
    short_mid.multi_insert_char('|');
    assert_eq!(
        short_mid.lines,
        vec!["key1      |value", "鍵3|", "ab🎉cd    |value"]
    );
}

#[test]
fn column_selection_keeps_graphemes_whole_and_rounds_tabs_to_the_nearer_edge() {
    let mut e = editor_with("👍🏽ok\ne\u{301} ok\nabok\n\tok");
    e.set_indent_style(IndentStyle {
        width: 4,
        use_spaces: false,
    });
    e.column_select(3, 1);
    // One cell crosses the midpoint of the emoji but not the tab.
    assert_eq!(e.carets[0].head, (0, 2));
    assert_eq!(e.carets[1].head, (1, 2));
    assert_eq!(e.carets[2].head, (2, 1));
    assert_eq!(e.cursor_col, 0);
    e.column_select(0, 1);
    assert_eq!(e.cursor_col, 1);
    e.multi_insert_char('!');
    assert_eq!(e.lines, ["!ok", "!ok", "!ok", "!ok"]);
}

#[test]
fn box_edges_follow_visible_cells_after_horizontal_scroll_and_inlay_hints() {
    let mut e = editor_with("鍵a=x\nba=x\nz=x");
    e.last_inner = Rect::new(0, 0, 80, 25);
    e.last_gutter_width = 2;
    e.scroll_col = 1;
    let path = std::path::PathBuf::from("/tmp/box.rs");
    e.path = Some(path.clone());
    e.apply_inlay_hints(path, vec![inlay(2, 1, "a")]);
    // All three visible rows read a=x after their first character scrolls off.
    assert!(e.begin_box_select(5, 2));
    e.box_drag_to_screen(5, 0);
    e.end_box_select();
    e.multi_insert_char('|');
    assert_eq!(e.lines, ["鍵a=|x", "ba=|x", "z=|x"]);
}

#[test]
fn box_anchor_can_start_beyond_eol_and_on_a_wrapped_continuation() {
    let mut e = editor_with("x\n鍵  value\n    value");
    e.last_inner = Rect::new(0, 0, 80, 25);
    e.last_gutter_width = 2;
    assert!(e.begin_box_select(7, 0));
    assert_eq!(e.cursor_col, 1);
    e.box_drag_to_screen(7, 2);
    e.end_box_select();
    e.multi_insert_char('|');
    assert_eq!(e.lines, ["x|", "鍵  |value", "    |value"]);

    let (mut wrapped, segments) = wrapped_paragraph(true);
    let x = wrapped.last_inner.x + wrapped.last_gutter_width + 1;
    let y = wrapped.last_inner.y + 1;
    assert!(wrapped.begin_box_select(x + 2, y));
    assert_eq!(
        (wrapped.cursor_row, wrapped.cursor_col),
        (0, segments[1].0 + 2)
    );
    wrapped.box_drag_to_screen(x + 5, y);
    wrapped.end_box_select();
    let selection = wrapped.selection.unwrap().normalised();
    assert_eq!(selection, ((0, segments[1].0 + 2), (0, segments[1].0 + 5)));
}

#[test]
fn box_select_preserves_horizontal_origin_across_short_rows_and_scroll_changes() {
    let mut e = editor_with("0123456789abcdefghij\nx\n0123456789ABCDEFGHIJ");
    e.last_inner = Rect::new(0, 0, 80, 25);
    e.last_gutter_width = 2;
    e.scroll_col = 10;
    let text_x = e.last_inner.x + e.last_gutter_width + 1;
    // Start at visible cell 5 -> buffer col 15 on row 0.
    assert!(e.begin_box_select(text_x + 5, 0));
    assert_eq!((e.cursor_row, e.cursor_col), (0, 15));
    // Drag across a short middle line: horizontal scroll must not snap left.
    e.box_drag_to_screen(text_x + 5, 1);
    assert_eq!(e.scroll_col, 10);
    // Continue onto another long line at visible cell 5 -> col 15 on both rows.
    e.box_drag_to_screen(text_x + 5, 2);
    assert_eq!((e.cursor_row, e.cursor_col), (2, 15));
    assert_eq!(
        e.carets
            .iter()
            .map(EditorSelection::normalised)
            .collect::<Vec<_>>(),
        [((0, 15), (0, 15)), ((1, 1), (1, 1))]
    );
    // Even if horizontal scroll changes mid-drag, anchor stays pinned to col 15.
    e.scroll_col = 2;
    e.box_drag_to_screen(text_x + 5, 2);
    assert_eq!(e.selection.unwrap().normalised(), ((2, 7), (2, 15)));
    assert_eq!(
        e.carets
            .iter()
            .map(EditorSelection::normalised)
            .collect::<Vec<_>>(),
        [((0, 7), (0, 15)), ((1, 1), (1, 1))]
    );
    e.end_box_select();
}

/// #1560: mouse box select and keyboard column select handle short lines,
/// widest-line/last-row clamping, growing from a one-line selection, and
/// resetting the box after cursor movement or typing over it.
#[test]
fn box_select_and_column_select_short_lines_bounds_and_reset() {
    // Mouse drag box select.
    let mut mouse = editor_with("aaaa\nbbbb\ncccc");
    mouse.last_inner = Rect::new(0, 0, 80, 25);
    mouse.last_gutter_width = 2;
    assert!(mouse.begin_box_select(4, 0));
    mouse.box_drag_to_screen(6, 2);
    assert!(mouse.box_selecting());
    assert_eq!(mouse.selection.unwrap().normalised(), ((2, 1), (2, 3)));
    assert_eq!(
        mouse
            .carets
            .iter()
            .map(EditorSelection::normalised)
            .collect::<Vec<_>>(),
        [((0, 1), (0, 3)), ((1, 1), (1, 3))]
    );
    mouse.end_box_select();
    assert!(!mouse.box_selecting());

    // Runs past a short line (bare caret at short line end, full span past it).
    let mut short = editor_with("abcdef\nab\nabcdef");
    short.cursor_col = 3;
    short.column_select(0, 2);
    short.column_select(2, 0);
    assert_eq!(short.selection.unwrap().normalised(), ((2, 3), (2, 5)));
    assert_eq!(
        short
            .carets
            .iter()
            .map(EditorSelection::normalised)
            .collect::<Vec<_>>(),
        [((0, 3), (0, 5)), ((1, 2), (1, 2))]
    );

    // Stops at widest line and last row.
    let mut bound = editor_with("abc\nab");
    for _ in 0..5 {
        bound.column_select(1, 1);
    }
    assert_eq!((bound.cursor_row, bound.cursor_col), (1, 2));
    assert_eq!(bound.carets[0].normalised(), ((0, 0), (0, 3)));

    // Growing from an existing one-line selection anchors at its start.
    let mut from_sel = editor_with("aaaa\nbbbb");
    from_sel.selection = Some(EditorSelection {
        anchor: (0, 1),
        head: (0, 3),
    });
    from_sel.cursor_col = 3;
    from_sel.column_select(1, 0);
    assert_eq!(from_sel.selection.unwrap().normalised(), ((1, 1), (1, 3)));
    assert_eq!(from_sel.carets[0].normalised(), ((0, 1), (0, 3)));

    // Moving caret or typing over a box starts a fresh box on next column_select.
    let mut moved = editor_with("aaaa\nbbbb\ncccc\ndddd");
    moved.column_select(1, 0);
    moved.carets.clear();
    moved.selection = None;
    (moved.cursor_row, moved.cursor_col) = (2, 2);
    moved.column_select(1, 0);
    assert_eq!(
        (
            moved.cursor_row,
            moved.cursor_col,
            moved.carets[0].normalised()
        ),
        (3, 2, ((2, 2), (2, 2)))
    );

    let mut typed = editor_with("abcd\nabcd\nabcd");
    typed.column_select(0, 1);
    typed.column_select(2, 0);
    typed.multi_insert_char('x');
    assert_eq!(
        (typed.cursor_row, typed.cursor_col, typed.carets.len()),
        (2, 1, 2)
    );
    typed.column_select(0, 1);
    assert_eq!(
        (typed.selection.unwrap().normalised(), typed.carets.len()),
        (((2, 1), (2, 2)), 0)
    );
}

/// #1560: column-select PageDown moves one screen and excludes the horizontal
/// scrollbar row when one is visible.
#[test]
fn column_select_page_moves_one_screen_and_skips_hscrollbar() {
    let mut text: Vec<String> = (0..40).map(|i| format!("line {i}")).collect();
    let mut plain = editor_with(&text.join("\n"));
    plain.last_inner = Rect::new(0, 0, 80, 10);
    plain.column_select(plain.column_select_page(), 0);
    assert_eq!((plain.cursor_row, plain.carets.len()), (10, 10));

    text[0] = "a".repeat(500);
    let mut hscroll = editor_with(&text.join("\n"));
    hscroll.focused = true;
    render_at(&mut hscroll, 30, 10);
    assert_eq!(hscroll.last_hscrollbar.height, 1);
    let rows = hscroll.text_rows();
    assert_eq!(rows, hscroll.last_inner.height as usize - 1);
    hscroll.column_select(hscroll.column_select_page(), 0);
    assert_eq!(hscroll.cursor_row, rows);
}

// ---- Toggle Word Wrap (Alt+Z) ----

/// `toggle_wrap` flips wrap on for code files and off for Markdown.
#[test]
fn toggle_wrap_flips_code_and_markdown_defaults() {
    let mut rs = editor_with("fn main() {}");
    rs.lang = Some(LangKind::Rust);
    assert!(!rs.wrap_enabled(), "code files default to no wrap");
    rs.toggle_wrap();
    assert!(rs.wrap_enabled());

    let mut md = editor_with("# title");
    md.lang = Some(LangKind::Markdown);
    assert!(md.wrap_enabled(), "markdown defaults to wrap on");
    md.toggle_wrap();
    assert!(!md.wrap_enabled());
}

// ---- Go to Bracket (editor.action.jumpToBracket) ----

/// Go to Bracket jumps from open/close/inside positions, respects nesting and
/// multi-line blocks, and is a no-op when no bracket encloses the caret.
#[test]
fn jump_to_bracket_positions_nesting_multiline_and_noop() {
    let cases = [
        ("from open", "foo(bar)baz", 3, true, (0, 7)),
        ("from close", "foo(bar)baz", 8, true, (0, 3)),
        ("from inside", "foo(bar)baz", 5, true, (0, 7)),
        ("nested outer", "(a(b)c)", 0, true, (0, 6)),
        ("across lines", "fn f() {\n    x\n}", 7, true, (2, 0)),
        ("no bracket", "hello world", 2, false, (0, 2)),
    ];
    for (label, text, col, moved, want) in cases {
        let mut e = editor_with(text);
        e.cursor_col = col;
        assert_eq!(e.jump_to_matching_bracket(), moved, "{label}");
        assert_eq!((e.cursor_row, e.cursor_col), want, "{label}");
    }
}

/// #1634's `br.rs`, highlighted as Rust so strings and comments are
/// known.
fn bracket_sample() -> Editor {
    let mut e = editor_with(
        "fn main() {\n    let re = Regex::new(\"\\\\(\").unwrap();\n    let n = count(\")\", s) + 1;\n    // closes the block: }\n    println!(\"{}\", n);\n}\n",
    );
    e.set_language(Some(LangKind::Rust));
    e
}

#[test]
fn windowed_brackets_keep_offscreen_protection_and_nesting_on_scroll() {
    let text = format!(
        "fn main() {{\n{}    let text = \"}}\"; // }}\n{}    if true {{}}\n}}",
        "\n".repeat(600),
        "\n".repeat(600)
    );
    let mut e = editor_with(&text);
    e.lang = Some(LangKind::Rust);
    let last = e.lines.len() - 1;
    let pass = run_highlight_pass_incremental(LangKind::Rust, text, None, None, Some((0, 20)));
    assert!(e.land_highlight_pass(pass, 0));
    assert!(e.highlights[last - 1].is_empty());
    let pair = Some(((0, 10), (last, 0)));
    (e.cursor_row, e.cursor_col) = (0, 10);
    assert_eq!(e.bracket_match_pair(), pair);
    e.scroll = last - 10;
    e.ensure_highlight_window(10);
    assert!(e.highlight_pending());
    assert_eq!(e.highlight_window, Some((0, 20)));
    e.await_highlight_pass(None);
    assert!(e.highlight_window.unwrap().0 > 601);
    e.highlight_budget = Some(std::time::Duration::ZERO);
    e.rehighlight_for_theme();
    assert!(e.highlight_pending());
    e.await_highlight_pass(None);
    assert_eq!(e.bracket_colors[last], vec![(0, 0)]);
    assert_eq!(e.bracket_colors[last - 1], vec![(12, 1), (13, 1)]);
    (e.cursor_row, e.cursor_col) = (last, 0);
    assert_eq!(e.bracket_match_pair(), pair);
}

/// An extension's program (#3095) that reads its language as croft reads Rust.
struct RustReader(std::sync::Mutex<Vec<Option<(usize, usize)>>>);

impl crate::highlight::CodeReader for RustReader {
    fn key(&self) -> String {
        String::from("rust")
    }

    fn color(
        &self,
        _language: &str,
        text: &str,
        within: Option<(usize, usize)>,
    ) -> Option<crate::ext_proto::Highlights> {
        self.0.lock().unwrap().push(within);
        let (spans, _) = crate::highlight::capture_names(LangKind::Rust, text, within, None)?;
        Some(crate::ext_proto::Highlights { spans })
    }
}

/// A program is asked about the part of a long file that is in view, and what it
/// says about it looks the same as croft's own reading.
#[test]
fn a_program_colors_the_part_in_view() {
    let blank = "\n".repeat(600);
    let text = format!(
        "fn main() {{ /* {{ */\n{blank}    let text = \"}}\"; // }} TODO\n{blank}    if true {{}}\n}}"
    );
    let kind = LangKind::Custom("rusty");
    let program = std::sync::Arc::new(RustReader(Default::default()));
    let run = |kind, program, window| {
        run_highlight_pass_cancel(kind, text.clone(), None, None, program, window, None).unwrap()
    };
    for window in [None, Some((0, 20)), Some((590, 610)), Some((1190, 9999))] {
        let own = run(LangKind::Rust, None, window);
        let by_program = run(kind, Some(&*program), window);
        assert_eq!(by_program.window, own.window);
        assert_eq!(by_program.spans, own.spans, "{window:?}");
        assert_eq!(by_program.brackets, own.brackets, "{window:?}");
        assert_eq!(by_program.protected, own.protected, "{window:?}");
    }

    let mut e = editor_with(&text);
    let programs = [("rusty", program.clone() as std::sync::Arc<_>)];
    crate::highlight::color_with_programs(programs.into());
    e.lang = Some(kind);
    assert!(e.land_highlight_pass(run(kind, Some(&*program), Some((0, 200))), 0));
    program.0.lock().unwrap().clear();
    e.ensure_highlight_window(10);
    assert!(!e.highlight_pending(), "still in view");
    e.scroll = e.lines.len() - 10;
    e.ensure_highlight_window(10);
    e.await_highlight_pass(None);
    assert_eq!(program.0.lock().unwrap().len(), 1, "asked once more");
    assert!(!e.highlights[e.lines.len() - 2].is_empty());
    crate::highlight::color_with_programs(Default::default());
}

/// #1634: bracket matching, Go to Bracket, and Select to Bracket ignore
/// brackets inside strings/comments in highlighted code, jump from inside a
/// string to the enclosing code pair, and match plain-text brackets as before.
#[test]
fn bracket_matching_skips_strings_and_comments_in_code() {
    let mut e = bracket_sample();
    // `Regex::new("\\(")`: string's `(` is skipped.
    (e.cursor_row, e.cursor_col) = (1, 23);
    assert_eq!(e.bracket_match_pair(), Some(((1, 23), (1, 29))));
    assert!(e.jump_to_matching_bracket());
    assert_eq!((e.cursor_row, e.cursor_col), (1, 29));
    // `count(")", s)`: string's `)` is skipped.
    (e.cursor_row, e.cursor_col) = (2, 17);
    assert_eq!(e.bracket_match_pair(), Some(((2, 17), (2, 24))));
    // `fn main() {` pairs with line 5's `}`, skipping comment's `}`, and selects it.
    (e.cursor_row, e.cursor_col) = (0, 10);
    assert_eq!(e.bracket_match_pair(), Some(((0, 10), (5, 0))));
    assert!(e.select_to_matching_bracket());
    assert_eq!(
        e.selection,
        Some(EditorSelection {
            anchor: (0, 10),
            head: (5, 1)
        })
    );
    (e.cursor_row, e.cursor_col) = (5, 1);
    assert_eq!(e.bracket_match_pair(), Some(((0, 10), (5, 0))));

    // Inside a string jumps to enclosing code bracket; string brackets pair with None.
    (e.cursor_row, e.cursor_col) = (2, 19);
    assert!(e.jump_to_matching_bracket());
    assert_eq!((e.cursor_row, e.cursor_col), (2, 24));
    (e.cursor_row, e.cursor_col) = (2, 20);
    assert_eq!(e.bracket_match_pair(), None, "string's `)` is text");
    assert_eq!(&e.lines[4][13..17], "\"{}\"");
    (e.cursor_row, e.cursor_col) = (4, 15);
    assert_eq!(e.bracket_match_pair(), None, "string's `{{}}` is text");

    // Ordinary code brackets and grammar-less plain text still match.
    (e.cursor_row, e.cursor_col) = (0, 7);
    assert_eq!(e.bracket_match_pair(), Some(((0, 7), (0, 8))));
    (e.cursor_row, e.cursor_col) = (4, 12);
    assert_eq!(e.bracket_match_pair(), Some(((4, 12), (4, 20))));
    let mut plain = editor_with("f(\")\")\n");
    plain.cursor_col = 1;
    assert_eq!(plain.bracket_match_pair(), Some(((0, 1), (0, 3))));
}

// ---- Breadcrumbs bar ----

/// #1169: accept buttons switch to their short labels instead of being
/// dropped when a row cannot fit every full label, and never run past
/// the row's end.
#[test]
fn accept_buttons_shorten_before_they_drop() {
    let chips = [
        AcceptChip::new("Accept Current", "Current", ACCEPT_CURRENT_FILL),
        AcceptChip::new("Accept Incoming", "Incoming", ACCEPT_INCOMING_FILL),
        AcceptChip::new("Accept Both", "Both", ACCEPT_BOTH_FILL),
    ];
    let texts = |limit: u16| -> Vec<String> {
        lay_out_accept_chips(&chips, 10, limit)
            .into_iter()
            .map(|(x, t)| {
                assert!(x + t.chars().count() as u16 <= limit, "{t:?} overruns");
                t
            })
            .collect()
    };
    assert_eq!(
        texts(100),
        [" Accept Current ", " Accept Incoming ", " Accept Both "]
    );
    assert_eq!(texts(40), [" Current ", " Incoming ", " Both "]);
    assert_eq!(texts(30), [" Current ", " Incoming "]);
    assert!(texts(12).is_empty());
    let ticked = AcceptChip::new("Accept Both", "Both", ACCEPT_BOTH_FILL).ticked(true);
    assert_eq!(ticked.label, "\u{2713} Accept Both");
    assert_eq!(
        ticked.short, "\u{2713} Both",
        "a narrow pane still shows which side was taken"
    );
}

/// Breadcrumbs render below the tab strip, map symbol clicks (not tab-strip or
/// empty-bar clicks), and measure wide CJK labels in display cells.
#[test]
fn breadcrumbs_render_click_mapping_wide_glyphs_and_empty() {
    let area = Rect::new(0, 0, 60, 10);
    let mut tabs = EditorTabs::new();
    tabs.breadcrumbs = vec![
        Crumb {
            label: "src".into(),
            target: None,
            icon: None,
        },
        Crumb {
            label: "m.rs".into(),
            target: None,
            icon: None,
        },
        Crumb {
            label: "build".into(),
            target: Some((5, 2)),
            icon: None,
        },
    ];
    let mut buf = Buffer::empty(area);
    (&mut tabs).render(area, &mut buf);
    let by = area.y + 1;
    let hit = (0..area.width).find_map(|x| tabs.breadcrumb_target_at(x, by));
    assert_eq!(hit, Some((5, 2)), "clicking symbol crumb jumps");
    assert_eq!(
        tabs.breadcrumb_target_at(10, area.y),
        None,
        "tab strip row misses"
    );

    // Wide CJK crumb occupies 8 display cells without overwriting the next crumb.
    tabs.breadcrumbs = vec![
        Crumb {
            label: "文档文档".into(),
            target: None,
            icon: None,
        },
        Crumb {
            label: "build".into(),
            target: Some((5, 2)),
            icon: None,
        },
    ];
    let mut buf = Buffer::empty(area);
    (&mut tabs).render(area, &mut buf);
    let row = row_text(&buf, by, 0, area.width);
    assert_eq!(
        (row.matches('文').count(), row.matches('档').count()),
        (2, 2)
    );
    assert!(row.contains("build"), "next crumb survives: {row:?}");
    let (x, w, _) = tabs.breadcrumb_ranges[0];
    assert_eq!(w, 8, "4-char CJK label occupies 8 cells");
    let (next_x, _, _) = tabs.breadcrumb_ranges[1];
    assert!(next_x >= x + w, "next crumb starts past wide label");

    // Empty breadcrumbs render no hit targets.
    tabs.breadcrumbs.clear();
    let mut buf = Buffer::empty(area);
    (&mut tabs).render(area, &mut buf);
    assert_eq!(tabs.breadcrumb_target_at(10, by), None);
}

// ---- Sticky scroll ----

/// Sticky scroll pins headers with click mapping, survives wheel scrolls by
/// parking the caret below the band, and hides when no lines are pinned.
#[test]
fn sticky_scroll_pins_clicks_wheel_scroll_and_empty_state() {
    let text = (0..80)
        .map(|i| format!("line{i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut e = editor_with(&text);
    e.focused = true;
    e.scroll = 20;
    e.cursor_row = 25;
    e.sticky_lines = vec![0, 10];
    render_at(&mut e, 40, 15);
    let top = e.last_inner.y;
    assert_eq!(e.sticky_line_at(5, top), Some(0));
    assert_eq!(e.sticky_line_at(5, top + 1), Some(10));
    assert_eq!(e.sticky_line_at(5, top + 5), None);

    // Wheel scroll from line 0 keeps the two-row band and drags caret below it.
    let mut wheel = editor_with(&text);
    wheel.focused = true;
    wheel.sticky_lines = vec![0, 10];
    render_at(&mut wheel, 40, 15);
    assert_eq!(wheel.cursor_row, 0);
    wheel.scroll_down(20);
    render_at(&mut wheel, 40, 15);
    let top = wheel.last_inner.y;
    assert_eq!(wheel.sticky_line_at(5, top), Some(0));
    assert_eq!(wheel.sticky_line_at(5, top + 1), Some(10));
    assert!(
        wheel.cursor_row >= wheel.scroll + 2,
        "caret below two-row band"
    );

    // Empty sticky_lines renders no sticky band.
    let mut none = editor_with("a\nb\nc\n");
    none.focused = true;
    render_at(&mut none, 40, 10);
    assert_eq!(none.sticky_line_at(5, none.last_inner.y), None);
}

/// Sticky scroll never paints over the caret row (even with a collapsed fold
/// between viewport top and caret) and erases merge accept spans it covers.
#[test]
fn sticky_scroll_clears_caret_row_across_folds_and_erases_covered_merge_spans() {
    // Caret at top of viewport keeps its row clear of sticky band.
    let mut top_caret = editor_with(&format!("fn a() {{\n{}}}\n", "    x\n".repeat(60)));
    top_caret.scroll = 3;
    top_caret.cursor_row = 3;
    top_caret.sticky_lines = vec![0];
    render_at(&mut top_caret, 60, 20);
    let caret = top_caret.cursor_screen_pos().expect("caret on screen");
    assert!(
        !top_caret
            .sticky_click_rows
            .iter()
            .any(|&(y, _)| y == caret.1)
    );

    // Folded lines shorten painted distance: band stops above caret's painted row.
    let mut lines: Vec<String> = (0..10).map(|i| format!("head{i}")).collect();
    lines.push(String::from("def f():"));
    lines.extend((0..3).map(|i| format!("    body{i}")));
    lines.extend((0..10).map(|i| format!("tail{i}")));
    let mut folded = editor_with(&lines.join("\n"));
    folded.focused = true;
    folded.scroll = 10;
    folded.toggle_fold(10);
    assert!(folded.is_line_hidden(12));
    folded.cursor_row = 14;
    folded.sticky_lines = vec![0, 5];
    render_at(&mut folded, 40, 15);
    let top = folded.last_inner.y;
    assert_eq!(folded.sticky_line_at(5, top), Some(0));
    assert_eq!(
        folded.sticky_line_at(5, top + 1),
        None,
        "caret row stays clear"
    );

    // Sticky band drops merge accept spans on the rows it overpaints.
    let mut merge = editor_with(
        "fn outer() {\n    a();\n<<<<<<< HEAD\n    ours();\n=======\n    theirs();\n>>>>>>> feature\n    b();\n}",
    );
    merge.scroll = 2;
    merge.cursor_row = 7;
    merge.sticky_lines = vec![0];
    render_at(&mut merge, 120, 12);
    assert!(!merge.sticky_click_rows.is_empty());
    let band_rows: Vec<u16> = merge.sticky_click_rows.iter().map(|&(y, _)| y).collect();
    assert!(
        !merge
            .merge_action_spans
            .iter()
            .any(|(y, _, _, _)| band_rows.contains(y))
    );
    assert!(
        merge
            .merge_action_spans
            .iter()
            .all(|(_, _, row, _)| *row == 2)
    );
}

// ---- Bracket match highlight (editorBracketMatch) ----

/// Bracket match pair resolves open/close adjacency, returns None away from
/// brackets, counts char columns across multibyte text, and paints both cells.
#[test]
fn bracket_match_pair_adjacency_multibyte_and_render() {
    let mut e = editor_with("foo(bar)baz");
    e.cursor_col = 3;
    assert_eq!(e.bracket_match_pair(), Some(((0, 3), (0, 7))));
    e.cursor_col = 8;
    assert_eq!(e.bracket_match_pair(), Some(((0, 3), (0, 7))));
    e.cursor_col = 5;
    assert_eq!(e.bracket_match_pair(), None);

    // Render paints bracket_match_bg on both brackets and not inner text.
    e.focused = true;
    e.cursor_col = 3;
    let buf = guide_buf(&mut e, 40, 6);
    let text_x = e.last_inner.x + e.last_gutter_width + 1;
    let y = e.last_inner.y;
    let bm = e.theme.bracket_match_bg();
    assert_eq!(buf[(text_x + 3, y)].bg, bm);
    assert_eq!(buf[(text_x + 7, y)].bg, bm);
    assert_ne!(buf[(text_x + 5, y)].bg, bm);

    // Multibyte forward/backward scans and jump count chars, not bytes.
    let mut mb = editor_with("é(ü\n日本)x");
    mb.cursor_col = 1;
    assert_eq!(mb.bracket_match_pair(), Some(((0, 1), (1, 2))));
    (mb.cursor_row, mb.cursor_col) = (1, 3);
    assert_eq!(mb.bracket_match_pair(), Some(((0, 1), (1, 2))));
    (mb.cursor_row, mb.cursor_col) = (1, 1);
    assert!(mb.jump_to_matching_bracket());
    assert_eq!((mb.cursor_row, mb.cursor_col), (1, 2));
}

/// #959: a minified line's opening bracket, its partner a whole line
/// away. Each step of the scan used to walk the line from its start, so
/// this took hours; one pass takes milliseconds.
#[test]
fn a_bracket_far_along_a_long_line_matches_in_one_pass() {
    let body = "{\"id\":1,\"tags\":[\"a\",\"b\"]}, ".repeat(15_000);
    let mut e = editor_with(&format!("[{body}]"));
    let close = (0, e.lines[0].chars().count() - 1);
    let started = std::time::Instant::now();
    assert_eq!(e.bracket_match_pair(), Some(((0, 0), close)));
    e.cursor_col = close.1 + 1;
    assert_eq!(e.bracket_match_pair(), Some(((0, 0), close)));
    e.cursor_col = close.1 - 1;
    assert!(e.jump_to_matching_bracket(), "the enclosing `[`");
    assert_eq!((e.cursor_row, e.cursor_col), close);
    assert!(
        started.elapsed() < crate::test_budget::spawn_budget(std::time::Duration::from_secs(2)),
        "{:?}",
        started.elapsed()
    );
}

/// #959: cached bracket highlight updates on caret moves, in-place edits, and
/// language switches that move brackets into or out of comments.
#[test]
fn cached_bracket_highlight_tracks_caret_edits_and_language_switch() {
    let mut e = editor_with("f(x) g[y]");
    e.cursor_col = 1;
    assert_eq!(e.cached_bracket_match_pair(), Some(((0, 1), (0, 3))));
    assert_eq!(e.cached_bracket_match_pair(), Some(((0, 1), (0, 3))));
    e.cursor_col = 6;
    assert_eq!(e.cached_bracket_match_pair(), Some(((0, 6), (0, 8))));
    e.cursor_col = 2;
    e.insert_char('(');
    e.cursor_col = 1;
    let pair = e.cached_bracket_match_pair();
    assert_ne!(pair, Some(((0, 1), (0, 3))), "{:?}", e.lines);
    assert_eq!(pair, e.bracket_match_pair());

    let mut lang = editor_with("// (x)");
    lang.set_language(Some(LangKind::Python));
    lang.cursor_col = 3;
    assert_eq!(lang.cached_bracket_match_pair(), Some(((0, 3), (0, 5))));
    lang.set_language(Some(LangKind::Rust));
    assert_eq!(lang.cached_bracket_match_pair(), None, "a Rust comment");
    lang.set_language(Some(LangKind::Python));
    assert_eq!(lang.cached_bracket_match_pair(), Some(((0, 3), (0, 5))));
}

// ---- Indentation guides (editor.guides.indentation) ----

fn guide_buf(e: &mut Editor, w: u16, h: u16) -> Buffer {
    let area = Rect {
        x: 0,
        y: 0,
        width: w,
        height: h,
    };
    let mut buf = Buffer::empty(area);
    (e as &mut Editor).render(area, &mut buf);
    buf
}

/// Indentation guides paint at each level, bridge interior blank lines (for
/// spaces and tabs) without bridging between blocks, honour horizontal scroll,
/// and respect `show_indent_guides = false`.
#[test]
fn indent_guides_render_levels_blank_lines_tabs_toggle_and_scroll() {
    let mut e = editor_with("fn main() {\n    if x {\n        y();\n    }\n}");
    let buf = guide_buf(&mut e, 40, 8);
    let text_x = e.last_inner.x + e.last_gutter_width + 1;
    let y0 = e.last_inner.y;
    let g = e.theme.indent_guide();
    assert_eq!(
        (buf[(text_x, y0 + 1)].symbol(), buf[(text_x, y0 + 1)].fg),
        ("\u{2502}", g)
    );
    assert_eq!(buf[(text_x, y0 + 2)].symbol(), "\u{2502}");
    assert_eq!(
        (
            buf[(text_x + 4, y0 + 2)].symbol(),
            buf[(text_x + 4, y0 + 2)].fg
        ),
        ("\u{2502}", g)
    );
    assert_eq!(buf[(text_x, y0)].symbol(), "f", "top-level text untouched");
    assert_eq!(
        buf[(text_x + 4, y0 + 1)].symbol(),
        "i",
        "guides never overwrite text"
    );

    // Toggle off paints plain whitespace.
    e.show_indent_guides = false;
    let buf = guide_buf(&mut e, 40, 8);
    assert_eq!(buf[(text_x, y0 + 1)].symbol(), " ");
    assert_eq!(buf[(text_x + 4, y0 + 2)].symbol(), " ");

    // Blank lines continue guides inside a block only, not between top-level blocks.
    let mut blanks = editor_with("def f():\n    a = 1\n\n    b = 2\n\ndef g():\n    pass");
    assert_eq!(blanks.guide_indent_width(2), 4);
    assert_eq!(blanks.guide_indent_width(4), 0);
    let buf = guide_buf(&mut blanks, 40, 9);
    let bx = blanks.last_inner.x + blanks.last_gutter_width + 1;
    let by = blanks.last_inner.y;
    assert_eq!(buf[(bx, by + 2)].symbol(), "\u{2502}");
    assert_eq!(buf[(bx, by + 4)].symbol(), " ");

    // Tab-indented blank lines follow neighbours' tab stops.
    let mut tabs = editor_with("\t\tfoo\n\n\t\tbar");
    tabs.set_indent_style(IndentStyle {
        width: 4,
        use_spaces: false,
    });
    tabs.show_indent_guides = true;
    let buf = guide_buf(&mut tabs, 40, 6);
    let tx = tabs.last_inner.x + tabs.last_gutter_width + 1;
    let ty = tabs.last_inner.y + 1;
    assert_eq!(buf[(tx, ty)].symbol(), "\u{2502}");
    assert_eq!(buf[(tx + 4, ty)].symbol(), "\u{2502}");
    assert_eq!(buf[(tx + 1, ty)].symbol(), " ");

    // Horizontal scroll shifts level-2 guide left without overwriting scrolled text.
    let mut scrolled = editor_with(
        "fn main() {\n    if x {\n        y(); // padding so the pane really scrolls\n    }\n}",
    );
    scrolled.scroll_col = 4;
    let buf = guide_buf(&mut scrolled, 40, 8);
    let sx = scrolled.last_inner.x + scrolled.last_gutter_width + 1;
    let sy = scrolled.last_inner.y;
    assert_eq!(buf[(sx, sy + 2)].symbol(), "\u{2502}");
    assert_eq!(buf[(sx, sy + 1)].symbol(), "i");
}

/// Active indentation guide spans and highlights only the cursor's enclosing
/// block (or the block opened by a header line), and is None on top-level closers.
#[test]
fn active_indent_guide_tracks_cursor_and_header_blocks() {
    let mut e = editor_with("fn a() {\n    x();\n}\nfn b() {\n    y();\n    z();\n}");
    e.focused = true;
    e.cursor_row = 4;
    e.cursor_col = 4;
    assert_eq!(e.active_indent_guide(), Some((0, 4, 5)));
    let buf = guide_buf(&mut e, 40, 9);
    let text_x = e.last_inner.x + e.last_gutter_width + 1;
    let y0 = e.last_inner.y;
    assert_eq!(buf[(text_x, y0 + 4)].fg, e.theme.indent_guide_active());
    assert_eq!(buf[(text_x, y0 + 1)].fg, e.theme.indent_guide());

    // Header line activates the body it opens; closing brace has no active guide.
    e.cursor_row = 0;
    e.cursor_col = 0;
    assert_eq!(e.active_indent_guide(), Some((0, 1, 1)));
    let buf = guide_buf(&mut e, 40, 9);
    assert_eq!(buf[(text_x, y0 + 1)].fg, e.theme.indent_guide_active());

    e.cursor_row = 2;
    assert_eq!(e.active_indent_guide(), None);
}

// ---- Rulers (editor.rulers, #1524) ----

/// #1524: ruler lists normalize (sort, dedup, cap), draw through blank cells
/// and past EOF without overwriting text, follow horizontal scroll, and hide
/// when empty or off-screen.
#[test]
fn rulers_normalize_render_scroll_and_clip() {
    assert_eq!(normalize_rulers(&[100, 80, 100, 80]), [80, 100]);
    let huge: Vec<u16> = (0..50_000u32).map(|i| (i % 4000) as u16).collect();
    let kept = normalize_rulers(&huge);
    assert_eq!(kept.len(), MAX_RULERS);
    assert!(kept.windows(2).all(|w| w[0] < w[1]));

    // Draw on blank cells and past EOF, yielding to text on long lines.
    let mut e = editor_with("xxxxxxxxxxxxxxxxxxxx\n\nshort");
    e.rulers = vec![10, 15];
    let buf = guide_buf(&mut e, 50, 8);
    let text_x = e.last_inner.x + e.last_gutter_width + 1;
    let y0 = e.last_inner.y;
    let r = e.theme.ruler();
    assert_eq!(buf[(text_x + 10, y0)].symbol(), "x", "text wins over ruler");
    for row in [1, 2, 4] {
        for col in [10, 15] {
            assert_eq!(
                (
                    buf[(text_x + col, y0 + row)].symbol(),
                    buf[(text_x + col, y0 + row)].fg
                ),
                ("\u{2502}", r)
            );
        }
    }
    assert_eq!(buf[(text_x + 9, y0 + 1)].symbol(), " ");

    // Follow horizontal scroll and vanish once scrolled past.
    let mut sc = editor_with(&format!("{}\n\nb", "w".repeat(90)));
    sc.rulers = vec![10];
    sc.scroll_col = 4;
    let buf = guide_buf(&mut sc, 40, 6);
    let sx = sc.last_inner.x + sc.last_gutter_width + 1;
    let sy = sc.last_inner.y;
    assert_eq!(buf[(sx + 6, sy + 1)].symbol(), "\u{2502}");
    assert_eq!(buf[(sx + 10, sy + 1)].symbol(), " ");
    sc.scroll_col = 12;
    let buf = guide_buf(&mut sc, 40, 6);
    assert!(!row_text(&buf, sy + 1, sx, sx + 30).contains('\u{2502}'));

    // Empty rulers or off-pane rulers draw nothing.
    for rulers in [Vec::new(), vec![500]] {
        let mut off = editor_with("a\n\nb");
        off.rulers = rulers;
        let buf = guide_buf(&mut off, 40, 6);
        let ox = off.last_inner.x + off.last_gutter_width + 1;
        let oy = off.last_inner.y;
        for row in 0..4 {
            assert!(!row_text(&buf, oy + row, ox, ox + 30).contains('\u{2502}'));
        }
    }
}

// ---- Bracket-pair colorization (#131) ----

/// #131: bracket color scanner assigns depth colors (cycling past palette),
/// marks unmatched/mismatched closers, skips protected byte ranges, and gates
/// plain-text scans by `BRACKET_SCAN_MAX_BYTES`.
#[test]
fn bracket_color_scan_depth_mismatches_protected_ranges_and_size_gate() {
    let nested = scan_bracket_colors(&[String::from("a(b[c{d}e]f)g")], &[]);
    assert_eq!(nested[0], [(1, 0), (3, 1), (5, 2), (7, 2), (9, 1), (11, 0)]);

    let cycled = scan_bracket_colors(&[String::from("([{(x)}])")], &[]);
    assert_eq!(cycled[0][3], (3, 0), "depth 3 wraps back to 0");

    let bad = scan_bracket_colors(&[String::from("x)"), String::from("(]y)")], &[]);
    assert_eq!(bad[0], [(1, UNEXPECTED_BRACKET)]);
    assert_eq!(bad[1], [(0, 0), (1, UNEXPECTED_BRACKET), (3, 0)]);

    let protected = scan_bracket_colors(&[String::from("s("), String::from("f()")], &[(1, 2)]);
    assert!(protected[0].is_empty());
    assert_eq!(protected[1], [(1, 0), (2, 0)]);

    // Oversized plain-text buffer skips bracket scan; small buffer scans normally.
    let big_line = "x".repeat(64 * 1024);
    let mut big = editor_with("");
    big.lines = vec![big_line; (BRACKET_SCAN_MAX_BYTES / (64 * 1024)) + 2];
    big.lines.push(String::from("f()"));
    big.recompute_highlights();
    assert!(big.bracket_colors.iter().all(Vec::is_empty));
    let mut small = editor_with("f()");
    small.recompute_highlights();
    assert_eq!(small.bracket_colors[0], [(1, 0), (2, 0)]);
}

/// #131, #1510: bracket colorization skips strings, comments, and char literals
/// in Rust, C, and C++, while still flagging real unmatched braces in code.
#[test]
fn bracket_color_languages_skip_strings_comments_and_chars() {
    let mut rs = editor_with("let s = \"(prose)\";\nf(1); // (note)\n");
    rs.set_language(Some(LangKind::Rust));
    assert!(rs.bracket_colors[0].is_empty());
    assert_eq!(rs.bracket_colors[1], [(1, 0), (3, 0)]);

    let cpp = "// greet the user (politely\n#include <string>\nint main() {\n    std::string s = \"smile :)\";\n    char c = '(';\n    return s.size() + c;\n}\n";
    let c = "int main() {\n    char c = '(';\n    int v[] = {1};\n    return c;\n}\n";
    for (kind, src) in [(LangKind::Cpp, cpp), (LangKind::C, c)] {
        let pass = run_highlight_pass(kind, src.to_string(), None);
        let red: Vec<(usize, usize)> = pass
            .brackets
            .iter()
            .enumerate()
            .flat_map(|(row, bs)| {
                bs.iter()
                    .filter(|b| b.1 == UNEXPECTED_BRACKET)
                    .map(move |b| (row, b.0 as usize))
            })
            .collect();
        assert!(red.is_empty(), "{kind:?}: false unmatched at {red:?}");
    }

    let unmatched = run_highlight_pass(
        LangKind::Cpp,
        String::from("int f() {\n    return 0;\n}}\n"),
        None,
    );
    assert_eq!(unmatched.brackets[2], [(0, 0), (1, UNEXPECTED_BRACKET)]);
}

/// #131: rendering colors brackets by nesting depth, paints unmatched closers
/// with unexpected fg, and keeps syntax color when `show_bracket_colors` is off.
#[test]
fn bracket_color_render_depth_unmatched_and_toggle() {
    let mut e = editor_with("a(b[c{d}e]f)g");
    e.recompute_highlights();
    let buf = guide_buf(&mut e, 40, 6);
    let text_x = e.last_inner.x + e.last_gutter_width + 1;
    let y0 = e.last_inner.y;
    for (col, depth) in [(1u16, 0), (3, 1), (5, 2), (7, 2), (9, 1), (11, 0)] {
        assert_eq!(
            buf[(text_x + col, y0)].fg,
            e.theme.bracket_pair_color(depth)
        );
    }
    assert_ne!(buf[(text_x + 2, y0)].fg, e.theme.bracket_pair_color(0));

    e.show_bracket_colors = false;
    let buf = guide_buf(&mut e, 40, 6);
    assert_ne!(buf[(text_x + 1, y0)].fg, e.theme.bracket_pair_color(0));

    let mut bad = editor_with("x)");
    bad.recompute_highlights();
    let buf = guide_buf(&mut bad, 40, 6);
    let bx = bad.last_inner.x + bad.last_gutter_width + 1;
    assert_eq!(
        buf[(bx + 1, bad.last_inner.y)].fg,
        bad.theme.bracket_unexpected_fg()
    );
}

fn span_tuples(spans: &[Vec<HiSpan>]) -> Vec<Vec<(usize, usize, Style)>> {
    spans
        .iter()
        .map(|line| {
            line.iter()
                .map(|s| (s.range().start, s.range().end, s.style))
                .collect()
        })
        .collect()
}

/// Highlight carry stretches spans across interior/trailing edits, drops colors
/// on wholesale replacement, preserves untouched lines between two edits, splits
/// spans at new line breaks, and resets cleanly when base mismatches.
#[test]
fn carry_highlights_stretches_splits_shifts_and_resets_spans() {
    let (kw, id, num) = (
        Style::default().fg(Color::Red),
        Style::default().fg(Color::Green),
        Style::default().fg(Color::Blue),
    );
    let span = |start, end, style| HiSpan { start, end, style };

    // Stretch inside span, shift trailing span, leave untouched line & idempotent repeat.
    let mut base = PackedLines::from(vec![String::from("let name = 1;"), String::from("f(x)")]);
    let mut spans = vec![
        vec![span(0, 3, kw), span(4, 8, id), span(11, 12, num)],
        Vec::new(),
    ];
    let mut brackets = vec![Vec::new(), vec![(1, 0), (3, 0)]];
    let lines = [String::from("let naXme = 1;"), String::from("f(x)")];
    assert!(carry_highlights(
        &mut base,
        &mut spans,
        &mut brackets,
        &lines
    ));
    assert_eq!(
        span_tuples(&spans),
        [vec![(0, 3, kw), (4, 9, id), (12, 13, num)], Vec::new()]
    );
    assert_eq!(brackets[1], [(1, 0), (3, 0)]);
    assert_eq!(base, PackedLines::from(&lines[..]));
    assert!(!carry_highlights(
        &mut base,
        &mut spans,
        &mut brackets,
        &lines
    ));

    // Typing onto end of span grows it; typing in gap before next span takes no color.
    for (typed, want) in [
        ("abX cd", [(0, 3, kw), (4, 6, id)]),
        ("ab Xcd", [(0, 2, kw), (4, 6, id)]),
    ] {
        let mut base = PackedLines::from(vec![String::from("ab cd")]);
        let mut spans = vec![vec![span(0, 2, kw), span(3, 5, id)]];
        let mut brackets = vec![Vec::new()];
        carry_highlights(&mut base, &mut spans, &mut brackets, &[String::from(typed)]);
        assert_eq!(span_tuples(&spans)[0], want, "typed: {typed}");
    }

    // Wholesale replacement never carries old colors onto unrelated new text.
    let mut base = PackedLines::from(vec![
        String::from("// a comment"),
        String::from("fn x() {}"),
    ]);
    let mut spans = vec![vec![span(0, 12, kw)], vec![span(0, 2, num)]];
    let mut brackets = vec![Vec::new(), vec![(4, 0), (5, 0), (7, 0), (8, 0)]];
    let replaced = [String::from("let y = 2;"), String::from("fn x() {}")];
    carry_highlights(&mut base, &mut spans, &mut brackets, &replaced);
    assert!(spans[0].is_empty());
    assert_eq!(span_tuples(&spans)[1], [(0, 2, num)]);
    assert_eq!(brackets[1], [(4, 0), (5, 0), (7, 0), (8, 0)]);

    // Two distant edits preserve every untouched line in between.
    let mut lines: Vec<String> = (0..6).map(|i| format!("word{i} tail")).collect();
    let mut base = PackedLines::from(&lines[..]);
    let mut spans: Vec<Vec<HiSpan>> = (0..6).map(|_| vec![span(6, 10, num)]).collect();
    let mut brackets = vec![Vec::new(); 6];
    lines[0].insert(0, 'X');
    lines[5].insert(0, 'X');
    carry_highlights(&mut base, &mut spans, &mut brackets, &lines);
    let want: Vec<Vec<(usize, usize, Style)>> = (0..6)
        .map(|i| {
            let at = if i == 0 || i == 5 { 7 } else { 6 };
            vec![(at, at + 4, num)]
        })
        .collect();
    assert_eq!(span_tuples(&spans), want);

    // Splitting a line splits the span across both halves and shifts lines below.
    let mut base = PackedLines::from(vec![
        String::from("a"),
        String::from("\"hello\""),
        String::from("z"),
    ]);
    let mut spans = vec![Vec::new(), vec![span(0, 7, kw)], vec![span(0, 1, id)]];
    let mut brackets = vec![Vec::new(); 3];
    let split = [
        String::from("a"),
        String::from("\"hel"),
        String::from("lo\""),
        String::from("z"),
    ];
    carry_highlights(&mut base, &mut spans, &mut brackets, &split);
    assert_eq!(
        span_tuples(&spans),
        [
            Vec::new(),
            vec![(0, 4, kw)],
            vec![(0, 3, kw)],
            vec![(0, 1, id)]
        ]
    );
    assert_eq!(brackets.len(), split.len());

    // Mismatched base/span lengths reset cleanly instead of misplacing spans.
    let mut base = PackedLines::from(vec![String::from("a"), String::from("b")]);
    let mut spans = vec![Vec::new()];
    let mut brackets = Vec::new();
    let reset = [String::from("x()")];
    assert!(carry_highlights(
        &mut base,
        &mut spans,
        &mut brackets,
        &reset
    ));
    assert_eq!((spans.len(), brackets.len()), (1, 1));
    assert!(spans[0].is_empty() && brackets[0].is_empty());
    assert_eq!(base, PackedLines::from(&reset[..]));
}

/// One minified line, as a bundler writes it: a bracket every few chars.
fn minified_line(functions: usize) -> String {
    (0..functions)
        .map(|i| format!("function f{i}(a,b){{return a*{i}+b}}"))
        .collect::<Vec<_>>()
        .join(";")
}

/// Each bracket of `line` at its char column, the way a pass colors them.
fn bracket_columns(line: &str) -> Vec<(u32, u8)> {
    line.chars()
        .enumerate()
        .filter(|(_, c)| "(){}[]".contains(*c))
        .map(|(col, _)| (col as u32, (col % 3) as u8))
        .collect()
}

#[test]
fn carry_moves_the_brackets_of_a_long_minified_line_in_one_pass() {
    // #1214: each bracket's new column was counted from the start of
    // its line, so a keystroke on a 914 KB line (96,000 brackets) cost
    // about 3 s before the key was drawn.
    let before = minified_line(24_000);
    let brackets = bracket_columns(&before);
    assert!(brackets.len() > 90_000, "{}", brackets.len());
    let after = format!("x{before}");
    let style = Style::default().fg(Color::Blue);
    let tokens: Vec<HiSpan> = (0..before.len() / 4)
        .map(|k| HiSpan::new(4 * k, 4 * k + 3, style))
        .collect();
    let mut base = PackedLines::from(vec![before]);
    let mut spans = vec![tokens.clone()];
    let mut carried = vec![brackets.clone()];
    let started = std::time::Instant::now();
    carry_highlights(&mut base, &mut spans, &mut carried, &[after]);
    let took = started.elapsed();
    let budget = crate::test_budget::spawn_budget(std::time::Duration::from_millis(250));
    assert!(
        took < budget,
        "one keystroke's carry took {took:?}, over its {budget:?} budget"
    );
    let shifted: Vec<(u32, u8)> = brackets.iter().map(|&(c, d)| (c + 1, d)).collect();
    assert_eq!(carried[0], shifted, "every bracket moved one column right");
    assert_eq!(spans[0].len(), tokens.len());
    assert_eq!((spans[0][1].start, spans[0][1].end), (5, 8));
}

/// Single-pass bracket carry matches counting columns from line starts across
/// insertions, deletions, line splits, and multibyte prefixes.
#[test]
fn carry_highlights_moves_and_drops_brackets_matching_reference_count() {
    fn counted(old: &str, brackets: &[(u32, u8)], new: &str) -> Vec<Vec<(u32, u8)>> {
        let (head, tail) = common_affixes(old, new);
        let (old_end, new_end) = (old.len() - tail, new.len() - tail);
        let new_lines: Vec<&str> = new.split('\n').collect();
        let mut out = vec![Vec::new(); new_lines.len()];
        for &(col, depth) in brackets {
            let at = old.char_indices().nth(col as usize).unwrap().0;
            if at >= head && at < old_end {
                continue;
            }
            let moved = if at < head {
                at
            } else {
                at - old_end + new_end
            };
            let li = new[..moved].matches('\n').count();
            let start = new[..moved].rfind('\n').map_or(0, |n| n + 1);
            out[li].push((new[start..moved].chars().count() as u32, depth));
        }
        out
    }
    let old = "é(a, [b]) → {c}";
    let brackets = bracket_columns(old);
    for new in [
        "é(a, [b]) → {c}",
        "Xé(a, [b]) → {c}",
        "é(a,\n [b]) → {c}",
        "é(a, [b])\n→\n{c}",
        "é(a, b]) → {c}",
        "é() → {c}",
        "é(a, [b]) → {ç}",
        "日本(a, [b]) → {c}",
        "é(a, [b]) → {c}✓",
        "",
    ] {
        let mut base = PackedLines::from(vec![String::from(old)]);
        let mut spans = vec![Vec::new()];
        let mut carried = vec![brackets.clone()];
        let lines: Vec<String> = new.split('\n').map(String::from).collect();
        carry_highlights(&mut base, &mut spans, &mut carried, &lines);
        assert_eq!(carried, counted(old, &brackets, new), "edit: {new:?}");
    }
}

/// #1707: landed syntax highlights, bracket lists, and decoded semantic
/// overlays shrink to exact capacity so long-lived tabs hold no spare memory.
#[test]
fn landed_syntax_and_semantic_passes_hold_no_spare_capacity() {
    let src: String = (0..200)
        .map(|i| format!("fn f{i}(a: u8, b: [u8; 4]) -> u8 {{ a + b[0] * {i} }}\n"))
        .collect();
    let mut e = editor_with(&src);
    e.lang = Some(LangKind::Rust);
    e.recompute_highlights();
    assert!(e.highlights.iter().any(|line| line.len() > 4));
    for (i, line) in e.highlights.iter().enumerate() {
        assert_eq!(line.capacity(), line.len(), "line {i}'s spans");
    }
    for (i, line) in e.bracket_colors.iter().enumerate() {
        assert_eq!(line.capacity(), line.len(), "line {i}'s brackets");
    }

    let mut sem = editor_with("def f(x, y, z):\n    return x + y + z + x + y\n");
    let p = std::path::PathBuf::from("/tmp/sem_fit.py");
    sem.path = Some(p.clone());
    let legend = std::sync::Arc::new(vec!["parameter".to_string()]);
    let data = vec![
        0, 6, 1, 0, 0, 0, 3, 1, 0, 0, 0, 3, 1, 0, 0, 1, 11, 1, 0, 0, 0, 4, 1, 0, 0, 0, 4, 1, 0, 0,
        0, 4, 1, 0, 0, 0, 4, 1, 0, 0,
    ];
    sem.apply_semantic_tokens(p, data, legend, true);
    let overlay = sem.semantic_overlay_for_test();
    assert_eq!((overlay[0].len(), overlay[1].len()), (3, 5));
    for (i, line) in overlay.iter().enumerate() {
        assert_eq!(line.capacity(), line.len(), "semantic line {i}");
    }
}

/// #850: crossing the size boundary skips the wait even if the previous
/// pass was fast. Check the handoff itself, independent of machine speed.
#[test]
fn large_edits_leave_highlighting_to_the_worker_after_a_fast_pass() {
    let mut text = String::from("fn main() { let s = \"(x)\"; }\n// [ignored] ");
    text.push_str(&"a".repeat(HIGHLIGHT_ASYNC_MIN_BYTES - 1 - text.len()));
    let mut e = editor_with(&text);
    e.set_language(Some(LangKind::Rust));
    let before = e.highlight_generation();
    e.highlight_budget = Some(std::time::Duration::from_secs(10));
    e.highlight_cost = std::time::Duration::ZERO;
    e.cursor_col = 3;
    e.insert_char('x');
    assert!(e.highlight_pending());
    assert_eq!(e.highlight_generation(), before);
    e.insert_char('y');
    assert_eq!(e.highlight_generation(), before);
    e.await_highlight_pass(None);
    assert!(!e.highlight_pending());
    assert!(e.protected_current);

    let mut fresh = editor_with(&e.lines.join("\n"));
    fresh.set_language(Some(LangKind::Rust));
    assert_eq!(span_tuples(&e.highlights), span_tuples(&fresh.highlights));
    assert_eq!(e.bracket_colors, fresh.bracket_colors);
    assert_eq!(e.protected_ranges, fresh.protected_ranges);
}

/// Async highlight passes coalesce edits made mid-pass into one follow-up pass,
/// carry spans in the interim, and drop passes for a language the buffer left.
#[test]
fn async_highlight_passes_coalesce_follow_ups_and_drop_stale_language() {
    let mut e = editor_with("fn main() {\n    let value = compute(1, \"two\");\n}");
    e.set_language(Some(LangKind::Rust));
    let settled = e.highlight_generation();
    e.defer_highlights_for_test();
    e.cursor_row = 1;
    e.cursor_col = 10;
    for c in "xyz".chars() {
        e.insert_char(c);
    }
    assert_eq!(e.lines[1], "    let vaxyzlue = compute(1, \"two\");");
    assert!(e.highlight_pending());
    assert_eq!(e.highlight_generation(), settled);
    let covering = |at: usize| {
        e.highlights[1]
            .iter()
            .find(|s| s.range().contains(&at))
            .map(|s| s.range())
    };
    assert_eq!(covering(8), covering(12), "span stretched over typed text");
    e.await_highlight_pass(None);
    assert_eq!(e.highlight_generation(), settled + 2);
    assert!(!e.highlight_pending());
    let mut fresh = editor_with(&e.lines.join("\n"));
    fresh.set_language(Some(LangKind::Rust));
    assert_eq!(span_tuples(&e.highlights), span_tuples(&fresh.highlights));
    assert_eq!(e.bracket_colors, fresh.bracket_colors);

    // Leaving a language (e.g. switching tab to non-text viewer) drops its pass.
    let mut left = editor_with("fn a() {}");
    left.set_language(Some(LangKind::Rust));
    left.defer_highlights_for_test();
    left.insert_char('x');
    assert!(left.highlight_pending());
    left.lang = None;
    left.highlights = vec![Vec::new()];
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while left.highlight_pending() {
        assert!(
            !left.poll_highlights(),
            "Rust pass never lands on None lang"
        );
        assert!(std::time::Instant::now() < deadline, "pass never ended");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(left.highlights[0].is_empty());
}

/// Every carried span sits inside its line on char boundaries, and every
/// carried bracket color still sits on a bracket.
fn assert_highlights_sound(e: &Editor, after: &str) {
    assert_eq!(e.highlights.len(), e.lines.len(), "{after}");
    assert_eq!(e.bracket_colors.len(), e.lines.len(), "{after}");
    for (i, line) in e.lines.iter().enumerate() {
        for s in &e.highlights[i] {
            let r = s.range();
            assert!(
                r.start < r.end
                    && r.end <= line.len()
                    && line.is_char_boundary(r.start)
                    && line.is_char_boundary(r.end),
                "{after}: span {}..{} on line {i} {line:?}",
                s.start,
                s.end
            );
        }
        let chars: Vec<char> = line.chars().collect();
        for &(col, _) in &e.bracket_colors[i] {
            assert!(
                matches!(
                    chars.get(col as usize),
                    Some('(' | ')' | '[' | ']' | '{' | '}')
                ),
                "{after}: bracket color at {col} on line {i} {line:?}"
            );
        }
    }
}

#[test]
fn random_edits_keep_carried_colors_sound_and_settle_on_a_fresh_pass() {
    let docs = [
        (
            LangKind::Rust,
            "// head (note)\nfn main() {\n    let s = \"a (b) é\";\n    if x[0] { call(1, [2, 3]); }\n}\n/* block\n   { comment */\nstruct P { x: i32 }",
        ),
        (
            LangKind::Markdown,
            "# Title (one)\n\nSome *em* and `code (x)` → [link](http://x).\n\n```rust\nfn f() { g(1) }\n```\n\n- item **bold** [2]",
        ),
    ];
    let pool: Vec<char> = "a(]{}\"/*é→ `#\n".chars().collect();
    let mut state: u64 = 0x2545_f491_4f6c_dd1d;
    let mut next = |n: usize| {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((state >> 33) as usize) % n
    };
    for (kind, text) in docs {
        let mut e = editor_with(text);
        e.set_language(Some(kind));
        e.defer_highlights_for_test();
        for step in 0..300 {
            e.cursor_row = next(e.lines.len());
            e.cursor_col = next(e.lines[e.cursor_row].chars().count() + 1);
            match next(6) {
                0..=2 => e.insert_char(pool[next(pool.len())]),
                3 => e.backspace(),
                4 => e.delete_forward(),
                _ => e.insert_newline(),
            }
            let after = format!("{kind:?} step {step}");
            assert_highlights_sound(&e, &after);
            if next(5) == 0 {
                e.poll_highlights();
                assert_highlights_sound(&e, &after);
            }
        }
        e.await_highlight_pass(None);
        let mut fresh = editor_with(&e.lines.join("\n"));
        fresh.lines = e.lines.clone();
        fresh.set_language(Some(kind));
        assert_eq!(
            span_tuples(&e.highlights),
            span_tuples(&fresh.highlights),
            "{kind:?}: settled colors are a whole-buffer pass's"
        );
        assert_eq!(e.bracket_colors, fresh.bracket_colors, "{kind:?}");
        assert_eq!(e.protected_ranges, fresh.protected_ranges, "{kind:?}");
    }
}

/// Color swatch scanning recognizes hex/rgb/hsl forms, ignores invalid hex runs,
/// issue refs/fragments/entities (except 3-digit hex in CSS), counts char
/// columns past multibyte text, picks contrasting fg, and scans comments.
#[test]
fn scan_color_swatches_hex_css_filters_multibyte_fg_and_comments() {
    let hex = scan_color_swatches(
        &[String::from("bg: #f00; border: #00ff0080; a: #abcabcabc")],
        false,
    );
    assert_eq!(hex[0].len(), 2);
    assert_eq!(
        (hex[0][0].2, hex[0][1].2),
        (Color::Rgb(255, 0, 0), Color::Rgb(0, 255, 0))
    );

    let css_fn = scan_color_swatches(
        &[String::from(
            "color: rgb(255, 0, 0); fill: hsl(0, 100%, 50%);",
        )],
        false,
    );
    assert_eq!(css_fn[0].len(), 2);
    assert_eq!(
        (css_fn[0][0].2, css_fn[0][1].2),
        (Color::Rgb(255, 0, 0), Color::Rgb(255, 0, 0))
    );

    assert!(scan_color_swatches(&[String::from("let x = #abcdefabcdefg;")], false)[0].is_empty());

    let refs = scan_color_swatches(
        &[String::from(
            "fixes #555 and #1234; see page#fade; &#123; but #fade and #000000",
        )],
        false,
    );
    let cols: Vec<_> = refs[0].iter().map(|h| h.0).collect();
    assert_eq!(cols, [48, 58]);
    let css = scan_color_swatches(&[String::from("color: #555;")], true);
    assert_eq!(css[0].len(), 1);
    assert_eq!(css[0][0].2, Color::Rgb(0x55, 0x55, 0x55));

    let mb = scan_color_swatches(&[String::from("é → #ff0000")], false);
    assert_eq!((mb[0][0].0, mb[0][0].1), (4, 11));

    let fg = scan_color_swatches(&[String::from("#ffffff #000000")], false);
    assert_eq!((fg[0][0].3, fg[0][1].3), (Color::Black, Color::White));

    let mut comment = editor_with("// legacy brand color: #336699\nfn f() {}");
    comment.set_language(Some(LangKind::Rust));
    assert_eq!(comment.color_swatches[0].len(), 1);
    assert_eq!(comment.color_swatches[0][0].2, Color::Rgb(0x33, 0x66, 0x99));
}

#[test]
fn scan_color_swatches_recognizes_code_level_rgb_constructors() {
    let line = "const C: Color = Color::Rgb(0xeb, 0xcb, 0x8b);";
    let out = scan_color_swatches(&[String::from(line)], false);
    assert_eq!(out[0].len(), 1, "found: {:?}", out[0]);
    let (from, to, bg, fg) = out[0][0];
    let start = line.find("Color::Rgb").unwrap();
    assert_eq!((from, to), (start, line.find(')').unwrap() + 1));
    assert_eq!(bg, Color::Rgb(0xeb, 0xcb, 0x8b));
    assert_eq!(fg, Color::Black, "dark ink on a light colour");
    for (text, rgb) in [
        ("Rgb(235, 203, 139)", (235, 203, 139)),
        ("Color::Rgb(0x1E, 0xFF_u8, 7,)", (0x1e, 0xff, 7)),
        ("Color::from_rgb(1, 2, 3)", (1, 2, 3)),
        ("x = from_rgb(0, 0, 0x80)", (0, 0, 0x80)),
    ] {
        let out = scan_color_swatches(&[String::from(text)], false);
        assert_eq!(out[0].len(), 1, "{text}: {:?}", out[0]);
        assert_eq!(out[0][0].2, Color::Rgb(rgb.0, rgb.1, rgb.2), "{text}");
    }
    for (text, rgb) in [
        ("Rgba([0xe9, 0x7c, 0x41, 0xff])", (0xe9, 0x7c, 0x41)),
        ("Rgba([0xff, 0xff, 0xff, 0xff]));", (255, 255, 255)),
        ("Color::Rgba(1, 2, 3, 128)", (1, 2, 3)),
        ("Rgb([1, 2, 3])", (1, 2, 3)),
    ] {
        let out = scan_color_swatches(&[String::from(text)], false);
        assert_eq!(out[0].len(), 1, "{text}: {:?}", out[0]);
        assert_eq!(out[0][0].2, Color::Rgb(rgb.0, rgb.1, rgb.2), "{text}");
        assert_eq!(out[0][0].0, 0, "{text}: from the constructor's name");
        assert_eq!(out[0][0].1, text.find(')').unwrap() + 1, "{text}");
    }
    for text in [
        "Color::Rgb(256, 0, 0)",
        "Color::Rgb(r, g, b)",
        "Color::Rgb(1, 2)",
    ] {
        let out = scan_color_swatches(&[String::from(text)], false);
        assert!(out[0].is_empty(), "{text}: {:?}", out[0]);
    }
}

/// Color swatch rendering tints literals (leaving prior text untouched), skips
/// whole-buffer scanning above `COLOR_SWATCH_SCAN_MAX_BYTES`, and still tints
/// visible literals on huge lines including split wrapped rows.
#[test]
fn color_swatch_render_size_gate_and_big_wrapped_line() {
    let mut small = editor_with("bg: #ff0000;");
    small.recompute_highlights();
    let buf = guide_buf(&mut small, 40, 6);
    let text_x = small.last_inner.x + small.last_gutter_width + 1;
    let y0 = small.last_inner.y;
    assert_eq!(
        (buf[(text_x + 4, y0)].bg, buf[(text_x + 4, y0)].fg),
        (Color::Rgb(255, 0, 0), Color::White)
    );
    assert_ne!(buf[(text_x, y0)].bg, Color::Rgb(255, 0, 0));

    // Oversized buffer skips whole-buffer table but still tints visible row 0 on render.
    let mut big = editor_with("");
    big.lines = vec![String::from("x = Color::Rgb(0xff, 0, 0);")];
    big.lines.extend(vec![
        "y".repeat(64 * 1024);
        COLOR_SWATCH_SCAN_MAX_BYTES / (64 * 1024) + 2
    ]);
    big.recompute_highlights();
    assert!(
        big.color_swatches.iter().all(Vec::is_empty),
        "no whole-buffer table"
    );
    let buf = guide_buf(&mut big, 60, 6);
    let bx = big.last_inner.x + big.last_gutter_width + 1;
    assert_eq!(buf[(bx + 4, big.last_inner.y)].bg, Color::Rgb(255, 0, 0));
    assert_ne!(buf[(bx, big.last_inner.y)].bg, Color::Rgb(255, 0, 0));

    // Huge wrapped single line tints a split swatch across both wrapped rows.
    let mut wrapped = editor_with("");
    let tail = "z".repeat(COLOR_SWATCH_SCAN_MAX_BYTES + 1024);
    wrapped.lines = vec![format!("Color::Rgb(0xff, 0, 0) {tail}")];
    wrapped.wrap_override = Some(true);
    wrapped.recompute_highlights();
    assert!(wrapped.color_swatches.is_empty());
    let buf = guide_buf(&mut wrapped, 24, 8);
    let wx = wrapped.last_inner.x + wrapped.last_gutter_width + 1;
    let wy = wrapped.last_inner.y;
    let tinted = |y: u16| {
        (wx..wrapped.last_inner.x + wrapped.last_inner.width)
            .filter(|&x| buf[(x, y)].bg == Color::Rgb(255, 0, 0))
            .count()
    };
    let (r0, r1) = (tinted(wy), tinted(wy + 1));
    assert!(r0 > 0 && r1 > 0, "split across rows (r0={r0}, r1={r1})");
    assert_eq!(r0 + r1, "Color::Rgb(0xff, 0, 0)".len());
}

#[test]
fn scan_color_swatches_in_window_bounds_scan_and_handles_split_utf8_and_boundaries() {
    let prefix = "é".repeat(200);
    let visible = "x = Color::Rgb(0xff, 0x00, 0x00); Color::Rgb(";
    let line = format!(
        "{prefix}{visible}{} #00ff00",
        "z".repeat(COLOR_SWATCH_SCAN_MAX_BYTES)
    );
    let prefix_bytes = prefix.len();
    let prefix_chars = 200;
    let split = prefix_bytes + "x = Color::Rgb(".len();
    let first_half = scan_color_swatches_in_window(&line, prefix_bytes, split, prefix_chars, false);
    assert_eq!(first_half.len(), 1, "first half sees the split literal");
    assert_eq!(first_half[0].0, prefix_chars + 4);
    assert_eq!(
        first_half[0].1,
        prefix_chars + "x = Color::Rgb(0xff, 0x00, 0x00)".len()
    );
    assert_eq!(first_half[0].2, Color::Rgb(255, 0, 0));

    let second_half = scan_color_swatches_in_window(
        &line,
        split,
        prefix_bytes + visible.len(),
        prefix_chars + "x = Color::Rgb(".len(),
        false,
    );
    assert_eq!(second_half, first_half);
    assert!(scan_color_swatches_in_window(&line, split, split, prefix_chars, false).is_empty());

    let glued = format!("{}x::Rgb(1, 2, 3) foo#aabbcc", "a".repeat(200));
    let glued_start = 200 + 3;
    assert!(
        scan_color_swatches_in_window(&glued, glued_start, glued.len(), glued_start, false)
            .is_empty(),
        "left-glued constructors and hex fragments stay rejected across window boundary"
    );
}

// ---- Overlays after wide characters (#873) ----

/// A cell Croft Loch has tinted as a find match: an amber fill, red
/// well above blue, which no other Loch editor fill (canvas, current
/// line, selection, occurrence grey) is.
fn loch_find_tint(c: &ratatui::buffer::Cell) -> bool {
    matches!(c.bg, Color::Rgb(r, _, b) if r > b.saturating_add(24))
}

/// The glyphs on the first text row whose cells `pick` selects, left to
/// right: what an overlay covers on screen.
fn glyphs_where(e: &Editor, buf: &Buffer, pick: impl Fn(&ratatui::buffer::Cell) -> bool) -> String {
    let y = e.last_inner.y;
    let text_x = e.last_inner.x + e.last_gutter_width + 1;
    (text_x..e.last_inner.x + e.last_inner.width)
        .filter(|&x| pick(&buf[(x, y)]))
        .map(|x| buf[(x, y)].symbol())
        .collect()
}

/// #873: `RowCells` sizes wide chars, spliced inlay hints, scrolled lines, and
/// multi-codepoint grapheme clusters to agree with `CellMap`.
#[test]
fn row_cells_handles_wide_chars_hints_scroll_and_grapheme_clusters() {
    let mut row = RowCells::default();
    row.fill("a\u{8cbb}b", 0, 0, [(2, 3)]);
    assert_eq!((row.cell(1), row.width(1)), (1, 2), "費 takes two cells");
    assert_eq!(row.cell(2), 6, "b sits past 費 and the hint anchored at it");
    assert_eq!(row.caret(2), 3, "a caret at the anchor is left of it");
    assert_eq!(row.end(2), 3, "a range ending there leaves it out");
    assert_eq!(row.end(4), 8, "the newline cell follows the text");
    row.fill("\u{8cbb}b", 1, 0, []);
    assert_eq!((row.cell(0), row.cell(2)), (0, 2), "scrolled to 費");

    let line = "a\u{8cbb} \u{1f44d}\u{1f3fd} \u{2764}\u{fe0f} \u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467} e\u{301} z";
    let row = RowCells::of_line(line, 0);
    let painted = crate::cell_map::CellMap::new(line);
    for col in 0..=line.chars().count() {
        assert_eq!(
            row.text_before(col),
            usize::from(painted.cell_of_char(col)),
            "column {col}"
        );
    }
}

/// #873: find highlights, occurrence tints, selection bands, whitespace dots,
/// bracket colours, and diagnostic squiggles align after emoji and CJK glyphs.
#[test]
fn wide_char_and_emoji_overlays_align_find_occurrence_selection_brackets_and_squiggles() {
    use crate::lsp::manager::DiagnosticSeverity;

    let mut emoji = editor_with("x = \"\u{1f44d}\u{1f3fd}\u{2764}\u{fe0f}\"  # food");
    emoji.set_search_highlight(Some("food".into()));
    let buf = guide_buf(&mut emoji, 60, 5);
    assert_eq!(glyphs_where(&emoji, &buf, loch_find_tint), "food");

    let mut wide = editor_with("label = \"\u{98df}\u{8cbb}\"  # food (groceries)");
    wide.set_search_highlight(Some("food".into()));
    wide.occurrences = vec![(0, 22, 31, false)];
    let buf = guide_buf(&mut wide, 60, 5);
    assert_eq!(glyphs_where(&wide, &buf, loch_find_tint), "food");
    let occ_bg = wide.theme.occurrence_bg();
    assert_eq!(glyphs_where(&wide, &buf, |c| c.bg == occ_bg), "groceries");

    let mut sel = editor_with("label = \"\u{98df}\u{8cbb}\"  # food");
    sel.selection = Some(EditorSelection {
        anchor: (0, 14),
        head: (0, 18),
    });
    let buf = guide_buf(&mut sel, 60, 5);
    let band = sel.theme.ui(Color::Rgb(0x26, 0x4f, 0x78));
    assert_eq!(glyphs_where(&sel, &buf, |c| c.bg == band), "#\u{b7}fo");

    let mut diag_ed = editor_with("items = {\"\u{8cbb}\": (1, x)}");
    diag_ed.recompute_highlights();
    let p = std::path::PathBuf::from("/tmp/diag.ts");
    diag_ed.path = Some(p.clone());
    diag_ed.apply_diagnostics(p, vec![diag(0, 18, 0, 19, DiagnosticSeverity::Error)]);
    let buf = guide_buf(&mut diag_ed, 60, 5);
    let pair = [
        diag_ed.theme.bracket_pair_color(0),
        diag_ed.theme.bracket_pair_color(1),
    ];
    assert_eq!(
        glyphs_where(&diag_ed, &buf, |c| pair.contains(&c.fg)),
        "{()}"
    );
    let squiggle = |c: &ratatui::buffer::Cell| c.modifier.contains(Modifier::UNDERLINED);
    assert_eq!(glyphs_where(&diag_ed, &buf, squiggle), "x");
}

// ---- Render whitespace (#133) ----

/// #133: `WhitespaceMode::Selection` paints dots only inside single/multiline
/// selections, while `WhitespaceMode::None` paints none even when selected.
#[test]
fn render_whitespace_selection_and_none_modes() {
    let mut e = editor_with("a b c d");
    e.selection = Some(EditorSelection {
        anchor: (0, 3),
        head: (0, 6),
    });
    let buf = guide_buf(&mut e, 40, 6);
    let text_x = e.last_inner.x + e.last_gutter_width + 1;
    let y0 = e.last_inner.y;
    assert_eq!(buf[(text_x + 3, y0)].symbol(), "\u{b7}", "selected space");
    assert_eq!(buf[(text_x + 3, y0)].fg, e.theme.whitespace_fg());
    assert_eq!(buf[(text_x + 5, y0)].symbol(), "\u{b7}");
    assert_eq!(
        buf[(text_x + 1, y0)].symbol(),
        " ",
        "unselected space stays blank"
    );
    assert_eq!(buf[(text_x + 4, y0)].symbol(), "c", "text untouched");

    // Multiline selection covers spaces on every selected line.
    let mut multi = editor_with("a b\nc d");
    multi.selection = Some(EditorSelection {
        anchor: (0, 0),
        head: (1, 3),
    });
    let buf = guide_buf(&mut multi, 40, 6);
    let text_x = multi.last_inner.x + multi.last_gutter_width + 1;
    let y0 = multi.last_inner.y;
    assert_eq!(buf[(text_x + 1, y0)].symbol(), "\u{b7}");
    assert_eq!(buf[(text_x + 1, y0 + 1)].symbol(), "\u{b7}");

    // None mode suppresses whitespace glyphs even inside a selection.
    let mut none = editor_with("a b");
    none.whitespace_mode = WhitespaceMode::None;
    none.selection = Some(EditorSelection {
        anchor: (0, 0),
        head: (0, 3),
    });
    let buf = guide_buf(&mut none, 40, 6);
    let text_x = none.last_inner.x + none.last_gutter_width + 1;
    assert_eq!(buf[(text_x + 1, none.last_inner.y)].symbol(), " ");
}

/// #133, #891: `WhitespaceMode::All` renders spaces as dots and tabs as arrows
/// on their own tab-stop cells without overwriting following text.
#[test]
fn render_whitespace_all_mode_spaces_and_tabs_after_tab_stops() {
    let mut e = editor_with("\treturn 1\n  x = 2\t# tab");
    e.whitespace_mode = WhitespaceMode::All;
    let buf = guide_buf(&mut e, 40, 6);
    let text_x = e.last_inner.x + e.last_gutter_width + 1;
    let y0 = e.last_inner.y;
    assert_eq!(
        row_text(&buf, y0, text_x, text_x + 12),
        "\u{2192}   return\u{b7}1"
    );
    assert_eq!(
        row_text(&buf, y0 + 1, text_x, text_x + 13),
        "\u{b7}\u{b7}x\u{b7}=\u{b7}2\u{2192}#\u{b7}tab"
    );
}

// ---- Debugger inline values (#135) ----

fn locals(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(n, v)| ((*n).to_string(), (*v).to_string()))
        .collect()
}

fn live_view(lines: &[&str], notes: &[(usize, &str)]) -> crate::live_run::View {
    let mut report = crate::live_run::Report::default();
    for &(line, text) in notes {
        report
            .notes
            .insert(line, vec![(text.to_string(), crate::live_run::Kind::Value)]);
        report.coverage.insert(line, crate::live_run::Coverage::Ran);
    }
    crate::live_run::View {
        lines: lines.iter().map(|l| l.to_string()).collect(),
        report,
    }
}

/// #135, #136: inline values annotate up to the stop line across nested blocks,
/// match whole identifiers only, elide long values, and clear on empty locals or file switch.
#[test]
fn inline_values_scope_matching_elision_and_clearing() {
    assert_eq!(
        identifier_tokens("print(x, _y2) + max"),
        ["print", "x", "_y2", "max"]
    );

    // Annotates lines up to stop line in first-mention order; leaves lines past stop/outside fn bare.
    let mut e = editor_with("def f():\n    x = 1\n    y = x + 1\n    print(x, y)\n\nz = 9");
    e.set_inline_values_from_locals(3, &locals(&[("x", "1"), ("y", "2")]));
    assert_eq!(e.inline_values.get(&1).map(String::as_str), Some("x = 1"));
    assert_eq!(
        e.inline_values.get(&2).map(String::as_str),
        Some("y = 2, x = 1")
    );
    assert!(!e.inline_values.contains_key(&3), "past execution point");
    assert!(!e.inline_values.contains_key(&5), "outside function");

    // #136: climbs out of nested blocks to annotate earlier lines in the enclosing fn.
    let mut nested =
        editor_with("def f():\n    x = 1\n    if True:\n        y = 2\n        print(x, y)");
    nested.set_inline_values_from_locals(5, &locals(&[("x", "1"), ("y", "2")]));
    assert_eq!(
        nested.inline_values.get(&1).map(String::as_str),
        Some("x = 1")
    );
    assert_eq!(
        nested.inline_values.get(&4).map(String::as_str),
        Some("x = 1, y = 2")
    );

    // Whole-identifier matching only (`x` must not match inside `max`).
    let mut ident = editor_with("def f():\n    max = 9\n    q = max");
    ident.set_inline_values_from_locals(3, &locals(&[("x", "1"), ("q", "7")]));
    assert!(!ident.inline_values.contains_key(&1));
    assert_eq!(
        ident.inline_values.get(&2).map(String::as_str),
        Some("q = 7")
    );

    // Middle ellipsis for long values, and clearing on empty locals.
    let mut long_ed = editor_with("def f():\n    x = 1");
    let long = "a".repeat(60);
    long_ed.set_inline_values_from_locals(2, &locals(&[("x", &long)]));
    let note = long_ed.inline_values.get(&1).unwrap();
    assert!(
        note.contains('\u{2026}') && note.chars().count() < 60,
        "elided: {note}"
    );
    long_ed.set_inline_values_from_locals(2, &[]);
    assert!(long_ed.inline_values.is_empty(), "cleared on empty locals");

    // Reusing a tab for a different file drops stale inline values.
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.py");
    let b = dir.path().join("b.py");
    std::fs::write(&a, "x = 1\n").unwrap();
    std::fs::write(&b, "y = 2\n").unwrap();
    let mut reused = Editor::new();
    reused.open(&a).unwrap();
    reused.inline_values.insert(0, String::from("x = 1"));
    reused.open(&b).unwrap();
    assert!(
        reused.inline_values.is_empty(),
        "cleared when opening another file"
    );
}

/// #135: debugger inline values and live-run trailers paint after line ends,
/// tint covered line numbers, hide on edited lines, and let debugger values win.
#[test]
fn inline_values_and_live_run_trailers_render_and_precedence() {
    // Debugger inline value trailer renders 2 cells past EOL; unannotated lines stay blank.
    let mut dbg = editor_with("x = 1\ny = 2");
    dbg.inline_values.insert(0, String::from("x = 1"));
    let buf = guide_buf(&mut dbg, 40, 6);
    let text_x = dbg.last_inner.x + dbg.last_gutter_width + 1;
    let y0 = dbg.last_inner.y;
    let start = text_x + 5 + 2;
    assert_eq!(buf[(start, y0)].symbol(), "x");
    assert_eq!(buf[(start, y0)].fg, dbg.theme.ignored_fg());
    assert_eq!(buf[(start + 2, y0)].symbol(), "=");
    assert_eq!(
        buf[(start, y0 + 1)].symbol(),
        " ",
        "unannotated line has no trailer"
    );

    // Live-run trailer paints and tints the ran line number green.
    let mut live = editor_with("x = f()\ny = 2");
    live.live_run = Some(live_view(&["x = f()", "y = 2"], &[(0, "x = 7")]));
    let buf = guide_buf(&mut live, 40, 6);
    let text_x = live.last_inner.x + live.last_gutter_width + 1;
    let y0 = live.last_inner.y;
    let start = text_x + 7 + 2;
    assert_eq!(buf[(start, y0)].symbol(), "x");
    assert_eq!(buf[(start + 4, y0)].symbol(), "7");
    let number_x = (live.last_inner.x..text_x)
        .find(|&x| buf[(x, y0)].symbol() == "1")
        .expect("line number painted");
    assert_eq!(
        buf[(number_x, y0)].fg,
        live.theme.git_added(),
        "ran line is green"
    );

    // Debugger inline values outrank a live-run trailer on the same line.
    live.inline_values.insert(0, String::from("x = 9"));
    let buf = guide_buf(&mut live, 40, 6);
    let text_x = live.last_inner.x + live.last_gutter_width + 1;
    assert_eq!(buf[(text_x + 7 + 2 + 4, live.last_inner.y)].symbol(), "9");

    // Edited line hides its stale live-run trailer.
    let mut edited = editor_with("x = f() + 1");
    edited.live_run = Some(live_view(&["x = f()"], &[(0, "x = 7")]));
    let buf = guide_buf(&mut edited, 40, 6);
    let text_x = edited.last_inner.x + edited.last_gutter_width + 1;
    assert_eq!(buf[(text_x + 11 + 2, edited.last_inner.y)].symbol(), " ");
}

// ---- Select to Bracket (editor.action.selectToBracket) ----

/// Select to Bracket covers both brackets when invoked on a bracket, from
/// inside an enclosing pair, and across multiple lines.
#[test]
fn select_to_bracket_on_pair_inside_and_multiline() {
    for (label, text, col, want) in [
        ("on opener", "foo(bar)baz", 3, "(bar)"),
        ("from inside", "foo(bar)baz", 5, "(bar)"),
        ("multiline", "fn f() {\n    x\n}", 7, "{\n    x\n}"),
    ] {
        let mut e = editor_with(text);
        e.cursor_col = col;
        assert!(e.select_to_matching_bracket(), "{label}");
        assert_eq!(e.selection_text(), want, "{label}");
    }
}

/// The selection covers all of what a case change wrote, longer or not, so the
/// next change takes all of it (#3318).
#[test]
fn a_case_change_keeps_the_whole_text_selected() {
    let mut e = editor_with("straße café");
    e.selection = Some(EditorSelection {
        anchor: (0, 0),
        head: (0, 11),
    });
    e.cursor_col = 11;
    e.transform_selection_case(CaseTransform::Upper);
    assert_eq!(e.lines, ["STRASSE CAFÉ"]);
    assert_eq!(e.selection.unwrap().normalised(), ((0, 0), (0, 12)));
    e.transform_selection_case(CaseTransform::Lower);
    assert_eq!(e.lines, ["strasse café"]);

    // A caret in the word stays before the letter it was before.
    let mut e = editor_with("große");
    e.cursor_col = 4;
    e.transform_selection_case(CaseTransform::Upper);
    assert_eq!((e.lines[0].as_str(), e.cursor_col), ("GROSSE", 5));
}

// ---- Transpose Characters (editor.action.transpose) ----

/// Transpose swaps characters mid-line, advances at line start, crosses a line
/// break at EOL, and is a no-op at end of the final line.
#[test]
fn transpose_chars_mid_line_start_line_break_and_eof() {
    type EditCase<'a> = (&'a str, &'a str, usize, &'a [&'a str], (usize, usize));
    let cases: &[EditCase<'_>] = &[
        ("mid-line", "abcd", 2, &["acbd"], (0, 3)),
        ("line start", "abcd", 0, &["abcd"], (0, 1)),
        ("across line break", "ab\ncd", 2, &["a", "bcd"], (1, 1)),
        // A joined emoji and a letter with its own accent move whole (#3320).
        (
            "joined emoji",
            "A👩\u{200d}💻B",
            4,
            &["AB👩\u{200d}💻"],
            (0, 5),
        ),
        (
            "before the emoji",
            "A👩\u{200d}💻B",
            1,
            &["👩\u{200d}💻AB"],
            (0, 4),
        ),
        (
            "over an emoji",
            "👩\u{200d}💻B",
            0,
            &["👩\u{200d}💻B"],
            (0, 3),
        ),
        ("accent", "ae\u{301}b", 3, &["abe\u{301}"], (0, 4)),
        (
            "emoji across",
            "a👩\u{200d}💻\ncd",
            4,
            &["a", "👩\u{200d}💻cd"],
            (1, 3),
        ),
        ("end of final line", "abc", 3, &["abc"], (0, 3)),
    ];
    for &(label, text, col, want_lines, want_pos) in cases {
        let mut e = editor_with(text);
        e.cursor_col = col;
        e.transpose_chars();
        assert_eq!(e.lines, want_lines, "{label}");
        assert_eq!((e.cursor_row, e.cursor_col), want_pos, "{label}");
    }
}

// ---- Increment / Decrement Number (vim Ctrl-A / Ctrl-X) ----

fn num_editor(text: &str, col: usize) -> Editor {
    let mut e = editor_with(text);
    e.cursor_row = 0;
    e.cursor_col = col;
    e
}

/// Increment/decrement number search, bases (decimal/hex/binary), zero-padding,
/// clamping, sign vs subtraction rules (including non-ASCII & multibyte), and no-match cases.
#[test]
fn bump_number_decimal_bases_padding_signs_and_search_rules() {
    let cases = [
        ("in number inc", "port = 8080", 8, 1, true, "port = 8081"),
        ("in number dec", "retries = 3", 10, -1, true, "retries = 2"),
        (
            "caret left of number",
            "port = 8080",
            0,
            1,
            true,
            "port = 8081",
        ),
        ("nearest right wins", "a 1 b 2", 0, 1, true, "a 2 b 2"),
        ("zero pad keeps width", "v1.0.007", 6, 1, true, "v1.0.008"),
        ("zero pad widens", "099", 0, 1, true, "100"),
        ("no pad gains none", "count = 10", 10, -1, true, "count = 9"),
        ("nor does a negative", "x = -10", 5, 1, true, "x = -9"),
        ("hex lower", "mask = 0xff", 9, 1, true, "mask = 0x100"),
        ("hex upper", "mask = 0xFF", 9, 1, true, "mask = 0x100"),
        (
            "hex keeps prefix case",
            "mask = 0X00FF",
            9,
            1,
            true,
            "mask = 0X0100",
        ),
        ("binary", "flags = 0b0111", 10, 1, true, "flags = 0b1000"),
        ("hex clamps at zero", "0x00", 3, -1, true, "0x00"),
        (
            "minus before hex ignored",
            "x = -0x10",
            0,
            1,
            true,
            "x = -0x11",
        ),
        (
            "minus after digit (date)",
            "2026-09-21",
            5,
            1,
            true,
            "2026-10-21",
        ),
        ("minus after greek ident", "λ-5", 0, 1, true, "λ-6"),
        ("minus after cjk ident", "变量-5", 0, 1, true, "变量-6"),
        ("minus after em-dash is sign", "x—-5", 0, 1, true, "x—-4"),
        (
            "minus after space is sign",
            "offset = -5",
            10,
            1,
            true,
            "offset = -4",
        ),
        (
            "digit inside identifier",
            "let sha256 = 1;",
            0,
            1,
            true,
            "let sha257 = 1;",
        ),
        (
            "multibyte char cols",
            "héllo — count 41",
            0,
            1,
            true,
            "héllo — count 42",
        ),
        (
            "no number on line",
            "let value = name;",
            4,
            1,
            false,
            "let value = name;",
        ),
        (
            "number behind caret",
            "x = 5; y = name",
            10,
            1,
            false,
            "x = 5; y = name",
        ),
    ];
    for (label, text, col, delta, found, want) in cases {
        let mut e = num_editor(text, col);
        assert_eq!(e.bump_number(delta), found, "{label}");
        assert_eq!(e.lines, [want], "{label}");
    }
}

/// Repeated number bumps stay on the same literal across width changes, cross
/// zero into negative values, and record one undo step per bump.
#[test]
fn bump_number_repeated_width_change_crossing_zero_and_undo() {
    let mut e = num_editor("x = 9", 4);
    for want in ["x = 10", "x = 11", "x = 12"] {
        assert!(e.bump_number(1));
        assert_eq!(e.lines, [want]);
    }
    e.undo();
    assert_eq!(e.lines, ["x = 11"], "one bump undone, not all");
    e.undo();
    assert_eq!(e.lines, ["x = 10"]);

    let mut neg = num_editor("delta = 0", 8);
    assert!(neg.bump_number(-1));
    assert_eq!(neg.lines, ["delta = -1"]);
    assert!(neg.bump_number(-1));
    assert_eq!(neg.lines, ["delta = -2"]);
    assert!(neg.bump_number(1));
    assert_eq!(neg.lines, ["delta = -1"]);
}

/// Number bumps pin preview tabs only when a number exists, and clamped
/// unsigned bumps return true without dirtying the buffer or pushing undo.
#[test]
fn bump_number_preview_pinning_and_clamped_noop_cleanliness() {
    let mut hit = num_editor("port = 8080", 8);
    hit.preview = true;
    assert!(hit.bump_number(1));
    assert!(!hit.preview);

    let mut miss = num_editor("no digits", 0);
    miss.preview = true;
    assert!(!miss.bump_number(1));
    assert!(miss.preview);

    let mut clamped = num_editor("mask = 0x00", 0);
    assert!(!clamped.dirty);
    assert!(clamped.bump_number(-1));
    assert_eq!(clamped.lines, ["mask = 0x00"]);
    assert!(!clamped.dirty, "unchanged literal must not dirty buffer");
    assert!(
        clamped.undo_stack.is_empty(),
        "no undo step for clamped no-op"
    );
    assert!(clamped.bump_number(1));
    assert_eq!(clamped.lines, ["mask = 0x01"]);
    assert!(clamped.dirty && clamped.undo_stack.len() == 1);
}

// ---- Emmet: Expand Abbreviation ----

fn html_editor(text: &str, col: usize) -> Editor {
    let mut e = editor_with(text);
    e.lang = Some(LangKind::Html);
    e.cursor_row = e.lines.len() - 1;
    e.cursor_col = col;
    e
}

/// #1550: Emmet expands abbreviations and `!` page skeletons, honours buffer
/// indent style and existing line indent, preserves surrounding text, and
/// places the caret in the first empty element or at expansion end.
#[test]
fn emmet_expansion_markup_indentation_surrounding_text_and_caret() {
    let cases: &[(&str, &str, usize, &[&str])] = &[
        (
            "list",
            "ul>li*2",
            7,
            &["<ul>", "    <li></li>", "    <li></li>", "</ul>"],
        ),
        (
            "keeps indent",
            "        ul>li",
            13,
            &["        <ul>", "            <li></li>", "        </ul>"],
        ),
        ("keeps trailing text", "br</div>", 2, &["<br></div>"]),
        (
            "keeps leading text",
            "<p>strong",
            9,
            &["<p><strong></strong>"],
        ),
    ];
    for &(label, src, col, want) in cases {
        let mut e = html_editor(src, col);
        assert!(e.expand_emmet_abbreviation(), "{label}");
        assert_eq!(e.lines, want, "{label}");
    }

    // #1550: `!` becomes an HTML5 skeleton with caret indented inside `<body>`.
    let mut bang = html_editor("!", 1);
    assert!(bang.expand_emmet_abbreviation());
    assert_eq!(
        bang.lines.first().map(String::as_str),
        Some("<!DOCTYPE html>")
    );
    assert_eq!(bang.lines.last().map(String::as_str), Some("</html>"));
    assert_eq!(bang.lines[bang.cursor_row - 1], "<body>");
    assert_eq!(bang.lines[bang.cursor_row], "    ");
    assert_eq!(bang.cursor_col, 4);

    // Caret lands inside the first empty element; or after the expansion if none.
    let mut hole = html_editor("div>span", 8);
    assert!(hole.expand_emmet_abbreviation());
    assert_eq!(hole.cursor_row, 1);
    let byte = byte_index_of_char(&hole.lines[1], hole.cursor_col);
    assert_eq!(&hole.lines[1][byte..], "</span>");

    let mut filled = html_editor("p{Hello}</div>", 8);
    assert!(filled.expand_emmet_abbreviation());
    assert_eq!(filled.lines, ["<p>Hello</p></div>"]);
    assert_eq!((filled.cursor_row, filled.cursor_col), (0, 12));

    // Buffer indent width is respected.
    let mut two = html_editor("div>p", 5);
    two.set_indent_style(IndentStyle {
        width: 2,
        use_spaces: true,
    });
    assert!(two.expand_emmet_abbreviation());
    assert_eq!(two.lines[1], "  <p></p>");
}

/// #1550: Emmet language/extension gating (HTML/XML/TSX/JSX vs plain JS/Rust),
/// inert inputs (prose, unparseable, col 0), single-step undo, dirty/preview/selection updates.
#[test]
fn emmet_language_gating_inert_cases_undo_dirty_preview_and_selection() {
    // Active markup languages & `.jsx` vs plain `.js` / Rust.
    for (label, src, col, lang, path, want) in [
        (
            "jsx file",
            "img",
            3,
            LangKind::JavaScript,
            Some("App.jsx"),
            Some("<img />"),
        ),
        (
            "plain js",
            "img",
            3,
            LangKind::JavaScript,
            Some("app.js"),
            None,
        ),
        ("tsx void", "br", 2, LangKind::Tsx, None, Some("<br />")),
        ("xml", "div", 3, LangKind::Xml, None, Some("<div></div>")),
        (
            "tsx elem",
            "div",
            3,
            LangKind::Tsx,
            None,
            Some("<div></div>"),
        ),
        ("rust inert", "ul>li*2", 7, LangKind::Rust, None, None),
    ] {
        let mut e = html_editor(src, col);
        e.lang = Some(lang);
        e.path = path.map(PathBuf::from);
        assert_eq!(e.expand_emmet_abbreviation(), want.is_some(), "{label}");
        assert_eq!(e.lines, [want.unwrap_or(src)], "{label}");
    }

    // Inert inputs in HTML: prose, trailing `!`, unparseable, start of line.
    for (label, src, col) in [
        ("exclamation in prose", "Hello!", 6),
        ("prose", "the quick brown fox", 19),
        ("unparseable", "div>(span", 9),
        ("col zero", "div", 0),
    ] {
        let mut e = html_editor(src, col);
        assert!(!e.expand_emmet_abbreviation(), "{label}");
        assert_eq!(e.lines, [src], "{label}");
    }

    // Marks dirty, pins preview, drops active selection, and undoes in one step.
    let mut e = html_editor("ul>li*3", 7);
    e.dirty = false;
    e.preview = true;
    e.selection = Some(EditorSelection {
        anchor: (0, 0),
        head: (0, 7),
    });
    assert!(e.expand_emmet_abbreviation());
    assert!(e.dirty && !e.preview && e.selection.is_none());
    assert_eq!(e.lines.len(), 5);
    e.undo();
    assert_eq!(e.lines, ["ul>li*3"]);
}

/// #1557: a wrap or tag removal that changes the line count moves the
/// provenance of the rows below with them, and leaves none past the end.
#[test]
fn emmet_rewrites_keep_provenance_on_the_rows_below() {
    use crate::provenance::Seat;
    let mut e = html_editor("Home\nAbout\ntail", 0);
    e.cursor_row = 0;
    e.provenance.record(2..3, Seat::Peer(String::from("ada")));
    e.selection = Some(EditorSelection {
        anchor: (0, 0),
        head: (1, 5),
    });
    assert!(e.emmet_wrap("ul>li*"));
    assert_eq!(e.lines.len(), 5);
    assert_eq!(e.provenance.seat(4), Some(&Seat::Peer(String::from("ada"))));
    assert_eq!(e.provenance.seat(0), Some(&Seat::Generated));
    e.cursor_row = 0;
    e.cursor_col = 1;
    assert!(e.emmet_remove_tag());
    assert_eq!(e.lines.len(), 3);
    assert_eq!(e.provenance.seat(2), Some(&Seat::Peer(String::from("ada"))));
    assert!(e.provenance.seat(3).is_none() && e.provenance.seat(4).is_none());
}

// ---- Convert Indentation to Spaces / Tabs ----

/// #1087: converting leading indentation between spaces and tabs updates the
/// buffer style (even on flat buffers), leaves interior whitespace untouched,
/// and makes Tab pad from the caret's visual column across tabs and emoji.
#[test]
fn convert_indentation_spaces_tabs_and_visual_tab_padding() {
    let mut to_spaces = editor_with("\tfoo\n\t\tbar\nbaz\ta");
    to_spaces.set_indent_style(IndentStyle {
        use_spaces: false,
        width: 4,
    });
    to_spaces.indentation_to_spaces();
    assert_eq!(to_spaces.lines, ["    foo", "        bar", "baz\ta"]);
    assert_eq!(
        to_spaces.indent_style(),
        IndentStyle {
            use_spaces: true,
            width: 4,
        }
    );

    let mut to_tabs = editor_with("    foo\n      bar\nb  c");
    to_tabs.indentation_to_tabs();
    assert_eq!(to_tabs.lines, ["\tfoo", "\t  bar", "b  c"]);
    assert_eq!(
        to_tabs.indent_style(),
        IndentStyle {
            use_spaces: false,
            width: 4,
        }
    );

    // Pressing Tab after converting to tabs inserts a literal tab.
    to_tabs.cursor_row = 0;
    to_tabs.cursor_col = 0;
    to_tabs.indent_at_cursor();
    assert_eq!(to_tabs.lines[0], "\t\tfoo");

    // Flat buffers still switch indent style on convert.
    let mut flat = editor_with("plain");
    flat.indentation_to_tabs();
    assert!(!flat.indent_style().use_spaces);
    flat.indentation_to_spaces();
    assert!(flat.indent_style().use_spaces);

    // Tab in Spaces mode pads by visual column across leading tabs and emoji clusters.
    for (label, line, col, want) in [
        ("after tab", "\tb = 2", 1, "\t    b = 2"),
        ("after space+tab", " \tx", 2, " \t    x"),
        ("after emoji cluster", "👍🏽x", 2, "👍🏽  x"),
    ] {
        let mut e = editor_with(line);
        e.set_indent_style(IndentStyle {
            use_spaces: true,
            width: 4,
        });
        e.cursor_col = col;
        e.indent_at_cursor();
        assert_eq!(e.lines[0], want, "{label}");
    }
}

/// Manual indent overrides control Tab insertion, LSP indent preferences,
/// status-bar labels, and indent units.
#[test]
fn indent_style_overrides_tab_insertion_label_unit_and_preference() {
    let mut e = editor_with("foo");
    e.indent_at_cursor();
    assert_eq!(e.lines[0], "    foo");
    assert_eq!(e.indent_preference(), (4, true));

    let mut t = editor_with("foo");
    t.set_indent_style(IndentStyle {
        width: 4,
        use_spaces: false,
    });
    t.indent_at_cursor();
    assert_eq!(t.lines[0], "\tfoo");
    assert_eq!(t.indent_preference(), (4, false));
    assert_eq!(t.indent_style().label(), "Tab Size: 4");
    assert_eq!(t.indent_style().unit(), "\t");

    t.set_indent_style(IndentStyle {
        width: 2,
        use_spaces: true,
    });
    assert_eq!(t.indent_style().label(), "Spaces: 2");
    assert_eq!(t.indent_style().unit(), "  ");
}

/// #211: `detect_indentation` picks majority style and step (ignoring
/// whitespace-only lines), and `open()` applies it while letting manual overrides win.
#[test]
fn detect_indentation_from_lines_and_opened_files() {
    let lines = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert_eq!(
        detect_indentation(&lines(&["a {", "    b;", "        c;", "    d;", "}"])),
        Some(IndentStyle {
            width: 4,
            use_spaces: true
        })
    );
    assert_eq!(
        detect_indentation(&lines(&["a {", "\tb;", "\t\tc;", "}"])),
        Some(IndentStyle {
            width: 4,
            use_spaces: false
        })
    );
    assert_eq!(detect_indentation(&lines(&["a", "b", "c"])), None);
    assert_eq!(
        detect_indentation(&lines(&["a {", "\tb;", "\tc;", "\td;", "  e;", "}"])),
        Some(IndentStyle {
            width: 4,
            use_spaces: false
        })
    );
    assert_eq!(
        detect_indentation(&lines(&["a {", "  b;", "  c;", "\t", "\t\t", "\t \t", "}"])),
        Some(IndentStyle {
            width: 2,
            use_spaces: true
        })
    );

    let tmp = tempfile::tempdir().unwrap();
    let two = tmp.path().join("two.rs");
    std::fs::write(
        &two,
        "fn main() {\n  let a = 1;\n  if a > 0 {\n    println!();\n  }\n}\n",
    )
    .unwrap();
    let mut e = Editor::new();
    e.open(&two).unwrap();
    assert_eq!(
        e.indent_style(),
        IndentStyle {
            width: 2,
            use_spaces: true
        }
    );
    e.set_indent_style(IndentStyle {
        width: 8,
        use_spaces: true,
    });
    assert_eq!(e.indent_style().width, 8, "override beats detection");

    let tabs = tmp.path().join("tabs.rs");
    std::fs::write(
        &tabs,
        "fn main() {\n\tlet a = 1;\n\tif a > 0 {\n\t\tprintln!();\n\t}\n}\n",
    )
    .unwrap();
    let mut t = Editor::new();
    t.open(&tabs).unwrap();
    assert!(!t.indent_style().use_spaces);

    let flat = tmp.path().join("flat.rs");
    std::fs::write(&flat, "fn main() {}\nfn other() {}\n").unwrap();
    let mut f = Editor::new();
    f.open(&flat).unwrap();
    assert_eq!(
        f.indent_style(),
        IndentStyle {
            width: 4,
            use_spaces: true
        }
    );
}

/// `.editorconfig` indent style/width (including partial overrides and per-glob
/// sections) and `end_of_line` beat detection/sniffing, while manual overrides win.
#[test]
fn editorconfig_indent_globs_and_eol_overrides() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join(".editorconfig"),
        concat!(
            "root = true\n\n",
            "[*]\nindent_style = space\nindent_size = 2\n\n",
            "[*.py]\nindent_size = 8\n\n",
            "[*.txt]\nend_of_line = crlf\n",
        ),
    )
    .unwrap();

    // Beats 4-space content detection; manual override beats .editorconfig.
    let rs = tmp.path().join("a.rs");
    std::fs::write(&rs, "fn main() {\n    let a = 1;\n    let b = 2;\n}\n").unwrap();
    let mut e = Editor::new();
    e.open(&rs).unwrap();
    assert_eq!(
        e.indent_style(),
        IndentStyle {
            width: 2,
            use_spaces: true
        }
    );
    assert_eq!(e.indent_style().unit(), "  ");
    e.set_indent_style(IndentStyle {
        width: 8,
        use_spaces: true,
    });
    assert_eq!(
        e.indent_style().width,
        8,
        "manual override beats .editorconfig"
    );

    // Per-glob section applies to matching files only.
    let py = tmp.path().join("a.py");
    std::fs::write(&py, "def f():\n    pass\n").unwrap();
    let mut p = Editor::new();
    p.open(&py).unwrap();
    assert_eq!(p.indent_style().label(), "Spaces: 8");

    // `end_of_line` overrides LF sniff and saves as CRLF.
    let txt = tmp.path().join("a.txt");
    std::fs::write(&txt, "one\ntwo\n").unwrap();
    let mut t = Editor::new();
    t.open(&txt).unwrap();
    assert_eq!(t.eol, LineEnding::Crlf);
    t.insert_char('!');
    t.save_to_disk().unwrap();
    assert!(std::fs::read_to_string(&txt).unwrap().contains("\r\n"));

    // Setting only `indent_style` leaves width to content detection.
    let partial = tempfile::tempdir().unwrap();
    std::fs::write(
        partial.path().join(".editorconfig"),
        "root = true\n\n[*]\nindent_style = tab\n",
    )
    .unwrap();
    let pf = partial.path().join("a.rs");
    std::fs::write(&pf, "fn main() {\n  let a = 1;\n  let b = 2;\n}\n").unwrap();
    let mut pe = Editor::new();
    pe.open(&pf).unwrap();
    assert_eq!(
        pe.indent_style(),
        IndentStyle {
            width: 2,
            use_spaces: false
        }
    );
}

/// #1455: `.editorconfig` save-time trimming is off by default, spares primary
/// and extra caret lines on auto-save (even after an explicit save), and trims
/// & clamps caret lines in one undo step on explicit save.
#[test]
fn editorconfig_save_trim_spares_carets_on_auto_save_only() {
    // Off by default when .editorconfig sets no properties.
    let bare = tempfile::tempdir().unwrap();
    std::fs::write(bare.path().join(".editorconfig"), "root = true\n").unwrap();
    let bf = bare.path().join("a.txt");
    std::fs::write(&bf, "one   \ntwo").unwrap();
    let mut be = Editor::new();
    be.open(&bf).unwrap();
    be.insert_char('!');
    be.save_to_disk().unwrap();
    assert_eq!(std::fs::read_to_string(&bf).unwrap(), "!one   \ntwo");

    // Configured trim_trailing_whitespace.
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join(".editorconfig"),
        "root = true\n\n[*]\ntrim_trailing_whitespace = true\n",
    )
    .unwrap();
    let f = tmp.path().join("a.txt");
    std::fs::write(&f, "foo \nbar  \nbaz\t").unwrap();
    let mut e = Editor::new();
    e.open(&f).unwrap();
    e.cursor_row = 0;
    e.cursor_col = 4;
    e.carets.push(EditorSelection::new(2, 4));
    e.auto_save_to_disk().unwrap();
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "foo \nbar\nbaz\t");
    assert_eq!(
        (e.cursor_row, e.cursor_col),
        (0, 4),
        "auto-save spares carets"
    );

    // Explicit save trims caret lines too, clamps carets, and undoes in one step.
    e.save_to_disk().unwrap();
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "foo\nbar\nbaz");
    assert_eq!((e.cursor_row, e.cursor_col), (0, 3));
    assert_eq!(e.carets.len(), 1);
    assert_eq!(e.carets[0].head, (2, 3));
    assert!(e.undo(), "trim is one undo step");
    assert_eq!(e.lines[0], "foo ");

    // Auto-save after an explicit save still spares the caret line.
    let f2 = tmp.path().join("b.txt");
    std::fs::write(&f2, "foo\n").unwrap();
    let mut e2 = Editor::new();
    e2.open(&f2).unwrap();
    e2.save_to_disk().unwrap();
    e2.cursor_col = 3;
    e2.insert_char(' ');
    e2.auto_save_to_disk().unwrap();
    assert_eq!(std::fs::read_to_string(&f2).unwrap(), "foo \n");
}

/// `.editorconfig` `insert_final_newline` works alongside trimming, leaves
/// empty files empty, is idempotent, and records its own undo step.
#[test]
fn editorconfig_save_final_newline_empty_idempotent_and_undo() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join(".editorconfig"),
        "root = true\n\n[*]\ntrim_trailing_whitespace = true\ninsert_final_newline = true\n",
    )
    .unwrap();

    // Combined trim + final newline.
    let f = tmp.path().join("a.txt");
    std::fs::write(&f, "one   \ntwo\t\nthree").unwrap();
    let mut e = Editor::new();
    e.open(&f).unwrap();
    e.cursor_row = 2;
    e.save_to_disk().unwrap();
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "one\ntwo\nthree\n");

    // Empty file stays zero-byte.
    let empty = tmp.path().join("empty.txt");
    std::fs::write(&empty, "").unwrap();
    let mut ee = Editor::new();
    ee.open(&empty).unwrap();
    ee.save_to_disk().unwrap();
    assert_eq!(std::fs::read_to_string(&empty).unwrap(), "");

    // Already terminated file does not accumulate extra newlines.
    let idem = tmp.path().join("idem.txt");
    std::fs::write(&idem, "one\n").unwrap();
    let mut ie = Editor::new();
    ie.open(&idem).unwrap();
    ie.save_to_disk().unwrap();
    ie.save_to_disk().unwrap();
    assert_eq!(std::fs::read_to_string(&idem).unwrap(), "one\n");

    // Final newline does not coalesce into the preceding typing burst.
    let undo_f = tmp.path().join("undo.txt");
    std::fs::write(&undo_f, "one").unwrap();
    let mut ue = Editor::new();
    ue.open(&undo_f).unwrap();
    ue.insert_char('!');
    ue.save_to_disk().unwrap();
    assert_eq!(ue.lines, ["!one", ""]);
    assert!(ue.undo());
    assert_eq!(ue.lines, ["!one"], "first undo removes only the newline");
    assert!(ue.undo());
    assert_eq!(ue.lines, ["one"], "second undo removes the typing");
}

/// #992: adding, editing, or deleting `.editorconfig` after a file is already
/// open reaches that buffer on refresh and on save, while explicit status-bar
/// overrides (`set_indent_style`, `set_line_ending`) remain above it.
#[test]
fn editorconfig_refreshes_for_already_open_buffers_on_refresh_and_save() {
    let tmp = tempfile::tempdir().unwrap();
    let shop = tmp.path().join("shop");
    std::fs::create_dir_all(&shop).unwrap();
    let cart = shop.join("cart.py");
    std::fs::write(&cart, "def total():\n    return 1\n").unwrap();

    let mut e = Editor::new();
    e.open(&cart).unwrap();
    assert_eq!(e.indent_style().label(), "Spaces: 4");
    assert_eq!(e.eol, LineEnding::Lf);

    // Add `.editorconfig` after the file is already open.
    let ec = tmp.path().join(".editorconfig");
    std::fs::write(
        &ec,
        "root = true\n[*]\ntrim_trailing_whitespace = true\ninsert_final_newline = true\nend_of_line = crlf\n[*.py]\nindent_style = space\nindent_size = 2\n",
    )
    .unwrap();

    // Refresh updates indent and EOL without reopening.
    assert!(e.refresh_editorconfig());
    assert_eq!(e.indent_style().label(), "Spaces: 2");
    assert_eq!(e.eol, LineEnding::Crlf);
    assert!(
        !e.refresh_editorconfig(),
        "second refresh with no disk change is a no-op"
    );

    // Save re-resolves even without a prior manual refresh call.
    let mut e2 = Editor::new();
    e2.open(&cart).unwrap();
    std::fs::write(
        &ec,
        "root = true\n[*]\ntrim_trailing_whitespace = true\ninsert_final_newline = true\nend_of_line = crlf\n[*.py]\nindent_style = space\nindent_size = 3\n",
    )
    .unwrap();
    e2.lines = vec!["sku = 1   ".to_string(), "next = 2".to_string()];
    e2.final_newline = false;
    e2.cursor_row = 1;
    e2.cursor_col = 0;
    e2.save_to_disk().unwrap();
    assert_eq!(e2.indent_style().label(), "Spaces: 3");
    assert_eq!(e2.eol, LineEnding::Crlf);
    assert_eq!(
        std::fs::read(&cart).unwrap(),
        b"sku = 1\r\nnext = 2\r\n",
        "save must apply freshly edited trim, final newline, and end_of_line"
    );

    // Until the file is saved, removing the rule restores the original EOL.
    std::fs::remove_file(&ec).unwrap();
    assert!(e.refresh_editorconfig());
    assert_eq!(e.eol, LineEnding::Lf);

    // Explicit status-bar overrides outrank `.editorconfig` across refreshes.
    e.set_indent_style(IndentStyle {
        width: 8,
        use_spaces: false,
    });
    e.set_line_ending(LineEnding::Lf);
    std::fs::write(
        &ec,
        "root = true\n[*.py]\nindent_size = 2\nend_of_line = crlf\n",
    )
    .unwrap();
    e.refresh_editorconfig();
    assert_eq!(e.indent_style().label(), "Tab Size: 8");
    assert_eq!(e.eol, LineEnding::Lf);

    // Deleting `.editorconfig` restores detected indent and detected EOL on tabs without overrides.
    std::fs::remove_file(&ec).unwrap();
    assert!(e2.refresh_editorconfig());
    assert_eq!(e2.indent_style().label(), "Spaces: 4");
    assert_eq!(e2.eol, LineEnding::Crlf, "honor the last successful save");
}

// ---- Trim Final Newlines (files.trimFinalNewlines) ----

/// `trim_final_newlines` strips trailing blank lines, keeps at least one line
/// for all-blank buffers, and is a no-op when clean.
#[test]
fn trim_final_newlines_cases() {
    let mut e = editor_with("");
    e.lines = vec!["a".into(), "b".into(), String::new(), String::new()];
    assert!(e.trim_final_newlines());
    assert_eq!(e.lines, ["a", "b"]);

    let mut blanks = editor_with("");
    blanks.lines = vec![String::new(), String::new(), String::new()];
    assert!(blanks.trim_final_newlines());
    assert_eq!(blanks.lines, [""]);

    let mut clean = editor_with("a\nb");
    assert!(!clean.trim_final_newlines());
    assert_eq!(clean.lines, ["a", "b"]);
}

/// Fallback fold scanning: indented blocks (with interior blank lines), nested
/// region markers, comment runs (excluding Rust attributes), and kind-filtered folding.
#[test]
fn fold_range_indentation_regions_and_comment_runs() {
    use crate::lsp::manager::FoldRangeKind;

    let indent = editor_with("fn a() {\n    let x = 1;\n    let y = 2;\n}\nfn b() {}");
    assert_eq!(indent.fold_range(0), Some((0, 2)));
    assert_eq!(indent.fold_range(1), None);
    assert_eq!(indent.fold_range(4), None);

    let blank = editor_with("fn a() {\n    x\n\n    y\n}\n");
    assert_eq!(
        blank.fold_range(0),
        Some((0, 3)),
        "absorbs interior blank line"
    );

    let mut reg =
        editor_with("top\n#region outer\na\n// region inner\nb\n// endregion\nc\n#endregion\ntail");
    reg.refresh_fold_tables();
    assert_eq!(reg.fold_range(1), Some((1, 7)), "outer #region pair");
    assert_eq!(reg.fold_range(3), Some((3, 5)), "nested // region pair");
    assert_eq!(reg.fold_kind_at(1), Some(FoldRangeKind::Region));
    assert_eq!(reg.fold_kind_at(0), None);
    let mut not_reg = editor_with("let region = 1;\nregional stuff\n#endregion");
    not_reg.refresh_fold_tables();
    assert_eq!(not_reg.fold_range(0), None);
    assert_eq!(not_reg.fold_range(1), None);

    let mut comments = editor_with(
        "// docs line one\n// docs line two\n// docs line three\nfn a() {}\n#[derive(Debug)]\n#[cfg(test)]\nstruct S;",
    );
    comments.refresh_fold_tables();
    assert_eq!(comments.fold_range(0), Some((0, 2)));
    assert_eq!(comments.fold_kind_at(0), Some(FoldRangeKind::Comment));
    assert_eq!(
        comments.fold_kind_at(4),
        None,
        "attributes are not comments"
    );
    let mut single_comment = editor_with("// alone\nfn a() {}");
    single_comment.refresh_fold_tables();
    assert_eq!(single_comment.fold_kind_at(0), None);

    // Kind-filtered fold/unfold round-trip.
    let mut kinds = editor_with("#region a\nx\n#endregion\n// one\n// two\nfn f() {\n    body\n}");
    kinds.fold_all_of_kind(FoldRangeKind::Region);
    assert!(kinds.is_line_hidden(1) && !kinds.is_line_hidden(4) && !kinds.is_line_hidden(6));
    kinds.fold_all_of_kind(FoldRangeKind::Comment);
    assert!(kinds.is_line_hidden(4));
    kinds.unfold_all_of_kind(FoldRangeKind::Region);
    assert!(!kinds.is_line_hidden(1) && kinds.is_line_hidden(4));
}

#[test]
fn server_fold_spans_replace_the_heuristics_until_the_buffer_moves() {
    use crate::lsp::manager::{FoldRangeKind, FoldingRangeItem};
    let mut e = editor_with("fn a() {\n    x\n    y\n}\nfn b() {}");
    e.set_lsp_folds(vec![FoldingRangeItem {
        start_line: 0,
        end_line: 3,
        kind: FoldRangeKind::Other,
    }]);
    assert_eq!(e.fold_range(0), Some((0, 3)), "server span wins");
    assert_eq!(e.fold_range(4), None, "no indentation fallthrough");
    e.lines.push(String::from("tail"));
    assert_eq!(e.fold_range(0), Some((0, 2)), "stale spans ignored");
}

/// Moving adjacent collapsed LSP fold regions down and back up keeps `lsp_folds`
/// sorted so binary-search lookups (`fold_range`, `is_foldable`, `fold_kind_at`)
/// and `hidden_ranges` continue to find both regions.
#[test]
fn moving_collapsed_lsp_fold_regions_preserves_sorted_lookup_and_collapse() {
    use crate::lsp::manager::{FoldRangeKind, FoldingRangeItem};
    let mut e = editor_with("a0\n  a1\n  a2\nb0\n  b1\n  b2");
    e.set_lsp_folds(vec![
        FoldingRangeItem {
            start_line: 0,
            end_line: 2,
            kind: FoldRangeKind::Region,
        },
        FoldingRangeItem {
            start_line: 3,
            end_line: 5,
            kind: FoldRangeKind::Imports,
        },
    ]);
    e.toggle_fold(0);
    e.toggle_fold(3);
    assert!(e.is_line_hidden(1) && e.is_line_hidden(2));
    assert!(e.is_line_hidden(4) && e.is_line_hidden(5));

    // Move collapsed region (0..=2) down past collapsed region (3..=5).
    e.cursor_row = 0;
    e.move_lines_down();
    assert_eq!(e.lines[0], "b0");
    assert_eq!(e.lines[3], "a0");
    assert_eq!(e.fold_range(0), Some((0, 2)));
    assert_eq!(e.fold_range(3), Some((3, 5)));
    assert!(e.is_foldable(0) && e.is_foldable(3));
    assert_eq!(e.fold_kind_at(0), Some(FoldRangeKind::Imports));
    assert_eq!(e.fold_kind_at(3), Some(FoldRangeKind::Region));
    assert!(e.is_line_hidden(1) && e.is_line_hidden(2));
    assert!(e.is_line_hidden(4) && e.is_line_hidden(5));

    // Moving back up takes the whole collapsed `a0..a2` region, not just `a0`.
    e.move_lines_up();
    assert_eq!(e.lines, vec!["a0", "  a1", "  a2", "b0", "  b1", "  b2"]);
    assert_eq!(e.fold_range(0), Some((0, 2)));
    assert_eq!(e.fold_range(3), Some((3, 5)));
    assert!(e.is_line_hidden(1) && e.is_line_hidden(4));

    // Also verify bounded ASCII prefix in `char_at` on mixed ASCII + Unicode line.
    let mixed = editor_with("fn f() { /* café 🚀 */ }");
    assert_eq!(mixed.char_at(0, 0), Some('f'));
    assert_eq!(mixed.char_at(0, 7), Some('{'));
    assert_eq!(mixed.char_at(0, 15), Some('é'));
    assert_eq!(mixed.char_at(0, 17), Some('🚀'));
    assert_eq!(mixed.char_at(0, 99), None);
}

/// Fold toggling (header & interior body snap), fold_all/unfold_all, rendered
/// row omission, and clearing fold state when opening another file.
#[test]
fn fold_toggle_body_snap_fold_all_render_and_file_reset() {
    let mut e = editor_with("fn a() {\n    x\n    y\n}\nfn b() {}");
    e.toggle_fold(0);
    assert!(!e.is_line_hidden(0) && e.is_line_hidden(1) && e.is_line_hidden(2));
    assert!(!e.is_line_hidden(3) && !e.is_line_hidden(4));

    render_at(&mut e, 40, 10);
    let shown: Vec<usize> = (0..e.last_wrap_rows.len())
        .filter_map(|i| e.text_row(i).map(|t| t.0))
        .collect();
    assert!(shown.contains(&0) && shown.contains(&3) && shown.contains(&4));
    assert!(!shown.contains(&1) && !shown.contains(&2));

    e.toggle_fold(0);
    assert!(!e.is_line_hidden(1), "second toggle unfolds");

    // Folding from inside body folds enclosing block and snaps cursor up.
    e.cursor_row = 1;
    e.toggle_fold(e.cursor_row);
    assert!(e.is_line_hidden(1));
    assert_eq!(e.cursor_row, 0);

    // fold_all / unfold_all round-trip across multiple blocks.
    let mut multi = editor_with("fn a() {\n    x\n}\nfn b() {\n    y\n}");
    multi.fold_all();
    assert!(multi.is_line_hidden(1) && multi.is_line_hidden(4));
    multi.unfold_all();
    assert!(!multi.is_line_hidden(1) && !multi.is_line_hidden(4));

    // Opening another file clears prior fold state.
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.rs");
    let b = dir.path().join("b.rs");
    std::fs::write(&a, "fn a() {\n    x\n}\n").unwrap();
    std::fs::write(&b, "fn b() {\n    y\n}\n").unwrap();
    let mut f = Editor::new();
    f.open(&a).unwrap();
    f.toggle_fold(0);
    assert!(f.is_line_hidden(1));
    f.open(&b).unwrap();
    assert!(!f.is_line_hidden(1), "next file must not inherit folds");
}

/// Vertical motion skips over collapsed folds, while editing or jumping into a
/// collapsed block opens it so the caret stays visible.
#[test]
fn fold_navigation_skips_collapsed_blocks_and_edit_or_jump_reveals() {
    let mut e = editor_with("fn a() {\n    x\n    y\n}\nafter");
    e.toggle_fold(0);
    assert_eq!(e.cursor_row, 0);
    e.move_down();
    assert_eq!(e.cursor_row, 3, "Down skips collapsed body");
    assert!(!e.is_line_hidden(e.cursor_row));
    e.move_up();
    assert_eq!(e.cursor_row, 0, "Up skips collapsed body");

    // Editing inside a collapsed block reveals it.
    e.cursor_row = 1;
    e.cursor_col = 5;
    assert!(e.is_line_hidden(1));
    e.insert_char('Z');
    assert!(!e.is_line_hidden(1) && e.lines[1].contains('Z'));

    // Jumping into a collapsed block via goto_line reveals it so caret paints.
    let mut jump = editor_with("fn a() {\n    x\n    y\n}\nafter");
    jump.focused = true;
    jump.toggle_fold(0);
    assert!(jump.is_line_hidden(1));
    jump.goto_line(2);
    assert_eq!(jump.cursor_row, 1);
    render_at(&mut jump, 40, 10);
    assert!(!jump.is_line_hidden(1));
    assert!(jump.cursor_screen_pos().is_some());
}

/// The edit helper's steps, each in its place: the tab is pinned and the
/// caret's fold opened before the change, the undo step holds the text from
/// before it, and the buffer is marked changed (with the caret the change
/// left) and coloured again after it.
#[test]
fn an_undoable_edit_takes_its_steps_in_order() {
    let mut e = editor_with("fn a() {\n    x\n    y\n}\nafter");
    e.preview = true;
    e.toggle_fold(0);
    e.cursor_row = 1;
    e.cursor_col = 5;
    let (seq, requests) = (e.edit_seq, e.highlight_requests);
    e.undoable_edit(EditKind::Replace, |this| {
        assert!(!this.preview, "the tab is pinned before the change");
        assert!(!this.is_line_hidden(1), "and the caret's fold is open");
        assert!(!this.dirty, "the buffer is marked changed only after it");
        this.lines[1].push('Z');
        this.cursor_col = 6;
    });
    assert!(e.dirty);
    assert_eq!(e.edit_seq, seq.wrapping_add(1));
    assert_eq!(e.last_edit_pos, Some((1, 6)));
    assert_eq!(e.highlight_requests, requests.wrapping_add(1));
    assert!(e.undo());
    assert_eq!(e.lines[1], "    x");
}

#[test]
fn the_fold_lookup_is_derived_once_per_fold_change_not_per_query() {
    let text = (0..400)
        .map(|i| format!("fn f{i}() {{\n    body\n}}"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut e = editor_with(&text);
    e.fold_all();
    assert!(
        !e.folded.is_empty(),
        "Fold All must actually fold something"
    );

    FOLD_RANGE_REBUILDS.with(|c| c.set(0));
    for line in 0..e.lines.len() {
        std::hint::black_box(e.is_line_hidden(line));
    }
    assert_eq!(
        FOLD_RANGE_REBUILDS.with(|c| c.get()),
        0,
        "querying never rebuilds"
    );

    e.toggle_fold(0);
    assert_eq!(
        FOLD_RANGE_REBUILDS.with(|c| c.get()),
        1,
        "toggle rebuilds once"
    );
}

/// #1544: gutter chevron clicks toggle folds only on the chevron column, and
/// `breakpoint_lane_line_at` hits only the sign cell of rendered source lines.
#[test]
fn gutter_fold_chevron_and_breakpoint_lane_hit_testing() {
    let mut e = editor_with("fn a() {\n    x\n}\nfn b() {}");
    render_at(&mut e, 40, 10);
    let x = e.last_inner.x;
    let y = e.last_inner.y;
    let text_x = x + e.last_gutter_width + 1;

    // Chevron column toggles fold; text column does not.
    assert!(!e.fold_chevron_at(text_x, y));
    assert!(!e.is_line_hidden(1));
    assert!(e.fold_chevron_at(x + 1, y));
    assert!(e.is_line_hidden(1));
    assert!(e.fold_chevron_at(x + 1, y));
    assert!(!e.is_line_hidden(1));

    // Breakpoint lane hits sign cell only, never chevron/number/body/past-EOF/preview.
    render_at(&mut e, 40, 10);
    assert_eq!(e.breakpoint_lane_line_at(x, y), Some(0));
    assert_eq!(e.breakpoint_lane_line_at(x, y + 3), Some(3));
    assert_eq!(e.breakpoint_lane_line_at(x + 1, y), None, "chevron");
    assert_eq!(e.breakpoint_lane_line_at(x + 2, y), None, "number");
    assert_eq!(e.breakpoint_lane_line_at(text_x, y), None, "body");
    assert_eq!(e.breakpoint_lane_line_at(x, y + 6), None, "past end");
    e.lang = Some(LangKind::Markdown);
    assert!(e.toggle_markdown_preview());
    assert_eq!(
        e.breakpoint_lane_line_at(x, y),
        None,
        "preview has no source lines"
    );
}

/// Ghost carets paint participant-colored cells (ignoring out-of-range rows),
/// and their name tags paint above the caret or fall back below on the top row.
#[test]
fn ghost_carets_and_name_labels_paint_with_fallback() {
    let f = NamedTempFile::new().unwrap();
    std::fs::write(f.path(), "hello world\nsecond line\nthird line\n").unwrap();
    let mut ed = Editor::new();
    ed.open(f.path()).unwrap();
    let area = Rect::new(0, 0, 30, 10);

    // Ghost caret paints at (0, 6) and ignores row 99.
    let color = Color::Rgb(1, 2, 3);
    ed.ghost_carets = vec![(0, 6, color), (99, 0, color)];
    let mut buf = Buffer::empty(area);
    ratatui::widgets::Widget::render(&mut ed, area, &mut buf);
    let hits: Vec<(u16, u16)> = (area.y..area.bottom())
        .flat_map(|y| (area.x..area.right()).map(move |x| (x, y)))
        .filter(|&(x, y)| buf[(x, y)].style().bg == Some(color))
        .collect();
    let text_x = ed.last_inner.x + ed.last_gutter_width + 1;
    assert_eq!(hits, [(text_x + 6, ed.last_inner.y)]);

    // Name tag paints above caret on row 1, and falls back below on row 0.
    ed.ghost_carets.clear();
    let label_color = Color::Rgb(9, 8, 7);
    ed.ghost_caret_labels = vec![(1, 2, "alice".into(), label_color)];
    let mut buf = Buffer::empty(area);
    ratatui::widgets::Widget::render(&mut ed, area, &mut buf);
    let x0 = text_x + 2;
    let y0 = ed.last_inner.y;
    assert_eq!(row_text(&buf, y0, x0, x0 + 5), "alice");
    assert_eq!(buf[(x0, y0)].style().bg, Some(label_color));

    ed.ghost_caret_labels = vec![(0, 0, "bob".into(), label_color)];
    let mut buf = Buffer::empty(area);
    ratatui::widgets::Widget::render(&mut ed, area, &mut buf);
    assert_eq!(row_text(&buf, y0 + 1, text_x, text_x + 3), "bob");
}
// ---- Auto-closing pairs (#121) ----

fn typed(text: &str) -> String {
    let mut e = editor_with("");
    for c in text.chars() {
        e.insert_char(c);
    }
    e.lines[0].clone()
}

/// An editor in `lang` with `text` typed into it one key at a time.
fn typed_in(lang: Option<LangKind>, text: &str) -> Editor {
    let mut e = editor_with("");
    e.lang = lang;
    for c in text.chars() {
        e.insert_char(c);
    }
    e
}

/// `text` in `lang` with the caret at its `|` (which is not kept), and
/// the text either side of the caret.
fn with_caret(lang: Option<LangKind>, text: &str) -> (Editor, &str, &str) {
    let (head, tail) = text.split_once('|').expect("a caret marker");
    let mut e = editor_with(&format!("{head}{tail}"));
    e.lang = lang;
    e.cursor_col = head.chars().count();
    (e, head, tail)
}

fn tag_editor(text: &str, lang: LangKind) -> Editor {
    let mut e = editor_with(text);
    e.lang = Some(lang);
    e.cursor_row = 0;
    e.cursor_col = e.lines[0].chars().count();
    e
}

/// #121, #122, #1183: opener auto-close, context guards, type-over, empty
/// buffer safety, brackets inside strings, and the auto_close_pairs toggle.
#[test]
fn auto_close_pairs_opener_closer_context_and_toggle() {
    // Opener auto-closes with caret between and undoes both chars in one step.
    let mut e = editor_with("fn main() ");
    e.cursor_col = 10;
    e.insert_char('{');
    assert_eq!(e.lines[0], "fn main() {}");
    assert_eq!(e.cursor_col, 11, "caret sits between the pair");
    e.undo();
    assert_eq!(e.lines[0], "fn main() ", "one undo removes both chars");

    // #122: typing an opener into a fresh empty Editor::new() never panics.
    let mut fresh = Editor::new();
    fresh.auto_close_pairs = true;
    fresh.insert_char('(');
    assert_eq!(fresh.lines[0], "()");

    // Type-over closer steps over instead of doubling.
    let mut over = editor_with("");
    over.insert_char('(');
    over.insert_char(')');
    assert_eq!(over.lines[0], "()", "closer types over, never doubles");
    assert_eq!(over.cursor_col, 2);

    // Before spaces, closers, and punctuation -> auto-close.
    for next in [")", "]", "}", ";", ",", ".", ":", "=", ">", " ", "\t"] {
        let mut e = editor_with(next);
        e.insert_char('(');
        assert_eq!(e.lines[0], format!("(){next}"), "close before {next:?}");
    }
    // Before word chars, quotes, or other symbols -> do not auto-close.
    for (open, next) in [
        ('(', "foo"),
        ('[', "\""),
        ('[', "'"),
        ('[', "`"),
        ('[', "-"),
        ('[', "+"),
        ('[', "$"),
        ('[', "#"),
    ] {
        let mut e = editor_with(next);
        e.insert_char(open);
        assert_eq!(
            e.lines[0],
            format!("{open}{next}"),
            "no auto-close before {next:?}"
        );
    }

    // Apostrophe after a word character stays single.
    let mut apost = editor_with("don");
    apost.cursor_col = 3;
    apost.insert_char('\'');
    assert_eq!(apost.lines[0], "don'", "no auto-pair after word char");

    // #1183: a bracket typed alone inside a string does not auto-close.
    for text in [
        "print(\"(\")",
        "x = \"[a\"",
        "parts = line.split(\"[\")",
        "smiley = ':-('",
    ] {
        assert_eq!(typed(text), text, "bracket inside string: {text:?}");
    }

    // Toggle off disables pair insertion, type-over, and paired backspace.
    let mut off = editor_with("");
    off.auto_close_pairs = false;
    off.insert_char('(');
    assert_eq!(off.lines[0], "(", "off means plain inserts");
    off.insert_char(')');
    assert_eq!(off.lines[0], "()");
    off.cursor_col = 1;
    off.backspace();
    assert_eq!(off.lines[0], ")", "off means plain backspace");
}

/// #121, #122, #844: surrounding a selection with a bracket or quote (even
/// inside a string), one-step undo, and paired vs pre-existing backspace.
#[test]
fn auto_close_pairs_selection_surround_and_backspace() {
    // Bracket surrounds selection, preserves inner selection, undoes in one step.
    let mut e = editor_with("abc def");
    e.selection = Some(EditorSelection {
        anchor: (0, 0),
        head: (0, 3),
    });
    e.insert_char('(');
    assert_eq!(e.lines[0], "(abc) def");
    let sel = e.selection.expect("selection survives on inner text");
    let ((sr, sc), (er, ec)) = sel.normalised();
    assert_eq!((sr, sc, er, ec), (0, 1, 0, 4));
    e.undo();
    assert_eq!(e.lines[0], "abc def", "surround is one undo step");

    // #844: wrapping a selection with a quote still works inside a string.
    let mut in_str = editor_with("s = \"a word here\"");
    in_str.set_language(Some(LangKind::Python));
    in_str.selection = Some(EditorSelection {
        anchor: (0, 7),
        head: (0, 11),
    });
    in_str.cursor_col = 11;
    in_str.insert_char('\'');
    assert_eq!(in_str.lines[0], "s = \"a 'word' here\"");

    // Backspace deletes both sides of a newly auto-closed empty pair.
    let mut paired = editor_with("");
    paired.insert_char('(');
    paired.backspace();
    assert_eq!(paired.lines[0], "", "newly paired empty pair dies together");

    // #122: backspace keeps the closer of a pre-existing pair.
    let mut manual = editor_with("()");
    manual.cursor_col = 1;
    manual.backspace();
    assert_eq!(
        manual.lines[0], ")",
        "pre-existing pair loses only one side"
    );
}

/// #844: quotes do not pair inside strings/comments, pair outside them and
/// after valid Python string prefixes, and still type over closing quotes.
#[test]
fn auto_close_quotes_respect_strings_comments_and_python_prefixes() {
    // Python f/r/b string prefixes typed key by key.
    for text in [
        "print(f\"{category:<12} {total:>10}\")",
        "print(f\"{x}\")",
        "r'\\d'",
        "x = Rb'\\x00' + fr\"{y}\"",
    ] {
        let e = typed_in(Some(LangKind::Python), text);
        assert_eq!(e.lines, [text], "typing {text:?}");
    }
    let mut e = typed_in(Some(LangKind::Python), "print(f");
    e.insert_char('"');
    assert_eq!(e.lines[0], "print(f\"\")", "string prefix opens pair");
    let mut e = typed_in(Some(LangKind::Python), "x = U");
    e.insert_char('\'');
    assert_eq!(e.lines[0], "x = U''", "uppercase prefix pairs");
    for word in ["elif", "ub", "fu", "bb", "rbf", "print"] {
        let mut e = typed_in(Some(LangKind::Python), word);
        e.insert_char('\'');
        assert_eq!(e.lines[0], format!("{word}'"), "{word:?} is not a prefix");
    }
    for lang in [None, Some(LangKind::Rust), Some(LangKind::JavaScript)] {
        let mut e = typed_in(lang, "f");
        e.insert_char('"');
        assert_eq!(e.lines[0], "f\"", "f is only a prefix in Python ({lang:?})");
    }

    // Quotes inside strings or comments never pair.
    for (lang, text) in [
        (Some(LangKind::Python), "print(f\"{x}|)"),
        (Some(LangKind::Python), "s = 'it is |"),
        (Some(LangKind::Python), "doc = \"\"\"say \"hi\" |"),
        (Some(LangKind::Python), "x = 1  # see |"),
        (Some(LangKind::Rust), "let s = \"a \\\" b |"),
        (Some(LangKind::Rust), "f(x); // see |"),
        (Some(LangKind::JavaScript), "/* see |"),
        (Some(LangKind::Bash), "echo 'a\\' \"b |"),
        (None, "He said \"hi, |"),
    ] {
        let (mut e, head, tail) = with_caret(lang, text);
        e.insert_char('"');
        assert_eq!(
            e.lines[0],
            format!("{head}\"{tail}"),
            "no pair inside string/comment ({lang:?}: {text:?})"
        );
    }

    // Quotes outside strings and comments still pair.
    for (lang, text) in [
        (None, "x = |"),
        (Some(LangKind::Python), "d = {'a': 1, |}"),
        (Some(LangKind::Python), "doc = \"\"\"a\"\"\" + |"),
        (Some(LangKind::Rust), "fn f<'a>(s: &'a str) { g(|"),
        (Some(LangKind::Rust), "let c = '\"'; h(|"),
        (Some(LangKind::Cpp), "int n = 1'000; f(|"),
        (Some(LangKind::Bash), "echo ${#a[@]} |"),
        (Some(LangKind::JavaScript), "/* a */ f(|"),
        (None, "don't say |"),
    ] {
        let (mut e, head, tail) = with_caret(lang, text);
        e.insert_char('"');
        assert_eq!(
            e.lines[0],
            format!("{head}\"\"{tail}"),
            "pair outside string/comment ({lang:?}: {text:?})"
        );
    }

    // #844 / #986 guard: refusing to pair inside a string comes after
    // type-over, so closing a freshly auto-paired string steps over its
    // auto-inserted quote instead of adding a second.
    for (lang, text) in [
        (Some(LangKind::Python), "s = \"abc\""),
        (Some(LangKind::Rust), "let s = \"a \\\" b\""),
        (None, "say \"hi\""),
    ] {
        let e = typed_in(lang, text);
        assert_eq!(e.lines[0], text, "{lang:?}: {text:?}");
        assert_eq!(e.cursor_col, text.chars().count(), "{lang:?}: {text:?}");
    }
}

/// #1163: in Rust, a `'` starting a lifetime or loop label does not pair,
/// while Rust char literals and `'` after `<` in other languages still pair.
#[test]
fn auto_close_rust_lifetimes_and_char_literals() {
    for text in [
        "fn foo<|",
        "impl<|",
        "fn f(s: &|",
        "fn f<'a, |",
        "struct S<T: Clone + |",
        "        break |",
        "    continue |",
        "fn f<'a, 'b>() where |",
    ] {
        let (mut e, head, tail) = with_caret(Some(LangKind::Rust), text);
        e.insert_char('\'');
        assert_eq!(e.lines[0], format!("{head}'{tail}"), "lifetime: {text:?}");
    }
    let (mut e, _, _) = with_caret(Some(LangKind::Rust), "fn foo|");
    for c in "<'a>".chars() {
        e.insert_char(c);
    }
    assert_eq!(e.lines[0], "fn foo<'a>");

    for (lang, text) in [
        (Some(LangKind::Rust), "s.push(|"),
        (Some(LangKind::Rust), "let v = vec!['a', |"),
        (Some(LangKind::Rust), "let c = |"),
        (Some(LangKind::Rust), "match c { 'a' => |"),
        (Some(LangKind::Rust), "let t = (Vec::<u8>::new(), |"),
        (Some(LangKind::Rust), "if a < b { f(x, |"),
        (Some(LangKind::Rust), "if c < |"),
        (Some(LangKind::Python), "x = a < |"),
        (Some(LangKind::JavaScript), "f(a & |"),
    ] {
        let (mut e, head, tail) = with_caret(lang, text);
        e.insert_char('\'');
        assert_eq!(
            e.lines[0],
            format!("{head}''{tail}"),
            "char literal/other lang ({lang:?}: {text:?})"
        );
    }
}

/// #844: multi-line strings, template literals, and block comments suppress
/// quote pairing until closed or until an edit removes the opener.
#[test]
fn auto_close_multiline_string_and_docstring_edits() {
    let typed_at_caret = |lang: LangKind, text: &str| {
        let (head, tail) = text.split_once('|').expect("a caret marker");
        let mut e = editor_with(&format!("{head}{tail}"));
        e.lang = Some(lang);
        e.recompute_highlights();
        e.cursor_row = head.matches('\n').count();
        e.cursor_col = head.rsplit('\n').next().unwrap_or("").chars().count();
        e.insert_char('"');
        (e.lines.join("\n"), head.to_string(), tail.to_string())
    };
    for (lang, text) in [
        (
            LangKind::Python,
            "def f():\n    \"\"\"Doc\n    said | here\n    \"\"\"",
        ),
        (LangKind::JavaScript, "const s = `a\nb | c`;"),
        (LangKind::Rust, "/* start\n   see | */"),
    ] {
        let (got, head, tail) = typed_at_caret(lang, text);
        assert_eq!(got, format!("{head}\"{tail}"), "{lang:?}: {text:?}");
    }
    for (lang, text) in [
        (LangKind::Python, "doc = \"\"\"a\nb\"\"\" + |"),
        (LangKind::Rust, "/* a\n b */ f(|"),
    ] {
        let (got, head, tail) = typed_at_caret(lang, text);
        assert_eq!(got, format!("{head}\"\"{tail}"), "{lang:?}: {text:?}");
    }

    // Deleting a docstring opener immediately allows quotes on the body line to pair.
    let mut e = editor_with("doc = \"\"\"\nx = \n\"\"\"");
    e.set_language(Some(LangKind::Python));
    e.cursor_row = 1;
    e.cursor_col = 4;
    e.insert_char('"');
    assert_eq!(e.lines[1], "x = \"", "inside the docstring: no pair");
    e.backspace();
    e.cursor_row = 0;
    e.cursor_col = 9;
    for _ in 0..3 {
        e.backspace();
    }
    assert_eq!(e.lines[0], "doc = ");
    e.cursor_row = 1;
    e.cursor_col = 4;
    e.insert_char('"');
    assert_eq!(e.lines[1], "x = \"\"", "no docstring left: quote pairs");
}

/// #844 x #850: stale string ranges are ignored while a highlight pass is
/// pending or was overtaken by newer edits, and apply again once settled.
#[test]
fn auto_close_string_ranges_ignore_pending_or_overtaken_highlight_passes() {
    // Pending pass: deleted docstring does not hold back pairing.
    let mut pending = editor_with("doc = \"\"\"\nx = \n\"\"\"");
    pending.set_language(Some(LangKind::Python));
    pending.defer_highlights_for_test();
    pending.cursor_row = 0;
    pending.cursor_col = 9;
    for _ in 0..3 {
        pending.backspace();
    }
    assert!(
        pending.highlight_pending(),
        "the edit's pass has not landed"
    );
    pending.cursor_row = 1;
    pending.cursor_col = 4;
    pending.insert_char('"');
    assert_eq!(pending.lines[1], "x = \"\"", "stale docstring is not read");

    // Overtaken pass: a pass over older text lands while newer edits exist.
    let mut overtaken = editor_with("doc = \"\"\"\nx = \n\"\"\"");
    overtaken.set_language(Some(LangKind::Python));
    overtaken.defer_highlights_for_test();
    let settled = overtaken.highlight_generation();
    overtaken.insert_char('a');
    overtaken.cursor_row = 0;
    overtaken.cursor_col = 10;
    for _ in 0..3 {
        overtaken.backspace();
    }
    assert_eq!(overtaken.lines[0], "adoc = ");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !overtaken.poll_highlights() {
        assert!(
            std::time::Instant::now() < deadline,
            "the pass never landed"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert_eq!(
        overtaken.highlight_generation(),
        settled + 1,
        "first pass landed"
    );
    assert!(
        overtaken.highlight_pending(),
        "later edits started another pass"
    );
    overtaken.cursor_row = 1;
    overtaken.cursor_col = 4;
    overtaken.insert_char('"');
    assert_eq!(
        overtaken.lines[1], "x = \"\"",
        "older text's docstring not read"
    );

    // Landed pass: once settled on the edited text, docstring suppresses pairing again.
    let mut landed = editor_with("doc = \"\"\"\nx = \n\"\"\"");
    landed.set_language(Some(LangKind::Python));
    landed.defer_highlights_for_test();
    landed.cursor_row = 1;
    landed.cursor_col = 4;
    landed.insert_char(' ');
    landed.await_highlight_pass(None);
    assert!(!landed.highlight_pending());
    landed.insert_char('"');
    assert_eq!(
        landed.lines[1], "x =  \"",
        "inside settled docstring: no pair"
    );
}

/// HTML/JSX/XML tag auto-close: tag names, attributes, void elements, JSX
/// components, closing/self-closed/comment/PI forms, language gating, undo,
/// selection replacement, and toggle off.
#[test]
fn auto_close_tags_html_jsx_void_undo_and_toggle() {
    // Caret placement and single-step undo on standard tag close.
    let mut e = tag_editor("<div", LangKind::Html);
    e.insert_char('>');
    assert_eq!(e.lines[0], "<div></div>");
    assert_eq!(e.cursor_col, 5, "caret sits between the two tags");
    e.undo();
    assert_eq!(e.lines[0], "<div", "undo restores pre-keystroke text");

    // Table of opening, closing, void, JSX, XML, and non-markup cases.
    let cases = [
        (
            "attrs",
            "<a href=\"/x\" class=\"link\"",
            LangKind::Html,
            "<a href=\"/x\" class=\"link\"></a>",
        ),
        ("void br", "<br", LangKind::Html, "<br>"),
        (
            "void img",
            "<img src=\"a.png\"",
            LangKind::Html,
            "<img src=\"a.png\">",
        ),
        ("void input", "<input", LangKind::Html, "<input>"),
        ("void hr", "<hr", LangKind::Html, "<hr>"),
        ("void meta", "<meta", LangKind::Html, "<meta>"),
        ("closing tag", "<div></div", LangKind::Html, "<div></div>"),
        ("self-closed", "<Foo /", LangKind::Tsx, "<Foo />"),
        (
            "jsx member",
            "<Foo.Bar",
            LangKind::Tsx,
            "<Foo.Bar></Foo.Bar>",
        ),
        (
            "jsx input not void",
            "<input",
            LangKind::Tsx,
            "<input></input>",
        ),
        (
            "xml comment",
            "<!-- note --",
            LangKind::Xml,
            "<!-- note -->",
        ),
        (
            "xml doctype",
            "<!DOCTYPE html",
            LangKind::Xml,
            "<!DOCTYPE html>",
        ),
        (
            "xml pi",
            "<?xml version=\"1.0\"?",
            LangKind::Xml,
            "<?xml version=\"1.0\"?>",
        ),
        ("rust non-markup", "<div", LangKind::Rust, "<div>"),
        ("ts non-markup", "<div", LangKind::TypeScript, "<div>"),
        ("python non-markup", "<div", LangKind::Python, "<div>"),
    ];
    for (label, src, lang, want) in cases {
        let mut e = tag_editor(src, lang);
        e.insert_char('>');
        assert_eq!(e.lines[0], want, "{label}");
    }

    // Retyping `>` before an already-closed tag adds no second close.
    for (text, want) in [("<div</div>", "<div></div>"), ("<div>", "<div>>")] {
        let mut e = tag_editor(text, LangKind::Html);
        e.cursor_col = 4;
        e.insert_char('>');
        assert_eq!(e.lines[0], want, "retype > in {text:?}");
    }

    // Toggle off and selection replacement do not auto-close.
    let mut off = tag_editor("<div", LangKind::Html);
    off.auto_close_tags = false;
    off.insert_char('>');
    assert_eq!(off.lines[0], "<div>", "toggle off");

    let mut sel = tag_editor("<div>old</div>", LangKind::Html);
    sel.selection = Some(EditorSelection {
        anchor: (0, 5),
        head: (0, 8),
    });
    sel.insert_char('>');
    assert_eq!(
        sel.lines[0], "<div>></div>",
        "selection replaced without closing"
    );
}

/// Tag auto-close ignores generics, comparisons, expressions, quoted attribute
/// values, script strings, and comments while still closing real tags after them.
#[test]
fn auto_close_tags_skips_generics_expressions_strings_and_comments() {
    for (src, lang) in [
        ("const a = b<c", LangKind::Tsx),
        ("let x: Array<string", LangKind::Tsx),
        ("foo<Bar", LangKind::Tsx),
        ("const f = <T,", LangKind::Tsx),
        ("const f = <T extends unknown", LangKind::Tsx),
        ("const f = <T = unknown", LangKind::Tsx),
        ("return <Foo onClick={() =", LangKind::Tsx),
        ("<div hidden={a ", LangKind::Tsx),
        ("<a title=\"1", LangKind::Html),
        ("<a title='x", LangKind::Html),
        ("return <Foo label={`a", LangKind::Tsx),
        ("// render <div", LangKind::Tsx),
    ] {
        let mut e = tag_editor(src, lang);
        e.insert_char('>');
        assert_eq!(e.lines[0], format!("{src}>"), "{src} must not auto-close");
    }

    // Inside a script string (caret before closing quote).
    for (src, lang) in [
        ("const s = \"<div\"", LangKind::JavaScript),
        ("const s = '<div'", LangKind::Tsx),
        ("const s = `<div`", LangKind::Tsx),
        ("const s = \"a\\\"<div\"", LangKind::Tsx),
    ] {
        let mut e = tag_editor(src, lang);
        e.cursor_col -= 1;
        e.insert_char('>');
        let want = format!("{}>{}", &src[..src.len() - 1], &src[src.len() - 1..]);
        assert_eq!(e.lines[0], want, "{src} is a string, not markup");
    }

    // Controls: closed attribute/expression and balanced strings still close.
    for (src, lang, want) in [
        ("<a title=\"1\"", LangKind::Html, "<a title=\"1\"></a>"),
        (
            "return <Foo bar={1}",
            LangKind::Tsx,
            "return <Foo bar={1}></Foo>",
        ),
        (
            "f(\"x\", 'y', <div",
            LangKind::Tsx,
            "f(\"x\", 'y', <div></div>",
        ),
    ] {
        let mut e = tag_editor(src, lang);
        e.insert_char('>');
        assert_eq!(e.lines[0], want, "control {src}");
    }
}

/// The TypeScript between an Astro component's `---` fences is not markup.
#[test]
fn astro_frontmatter_never_auto_closes_tags() {
    let typed = |text: &str, row: usize| {
        let mut e = editor_with(text);
        e.lang = Some(LangKind::Astro);
        e.cursor_row = row;
        e.cursor_col = e.lines[row].chars().count();
        e.insert_char('>');
        e.lines[row].clone()
    };
    assert_eq!(typed("---\nconst id = <T\n---\n", 1), "const id = <T>");
    assert_eq!(typed("---\nconst id = <T", 1), "const id = <T>");
    assert_eq!(typed("---\nlet n = 1;\n---\n<div", 3), "<div></div>");
    assert_eq!(typed("<div", 0), "<div></div>");
}

/// #1632: a Vue or Svelte component's template closes tags like HTML,
/// but its `<script>` and `<style>` blocks are code, where a `>` after
/// a generic or inside a string must stay a single `>`.
#[test]
fn sfc_script_and_style_blocks_never_auto_close_tags() {
    for lang in [LangKind::Vue, LangKind::Svelte] {
        for (open, line) in [
            ("<script lang=\"ts\">", "const f = <T extends unknown"),
            ("<script>", "const s = \"<div"),
            ("<style>", "a <b"),
        ] {
            let mut e = editor_with(&format!("{open}\n{line}"));
            e.lang = Some(lang);
            e.cursor_row = 1;
            e.cursor_col = e.lines[1].chars().count();
            e.insert_char('>');
            assert_eq!(e.lines[1], format!("{line}>"), "{lang:?} {open} {line}");
        }
        // After the block ends, the template closes tags again.
        let mut e = editor_with("<script>\nlet n = 1;\n</script>\n<div");
        e.lang = Some(lang);
        e.cursor_row = 3;
        e.cursor_col = 4;
        e.insert_char('>');
        assert_eq!(e.lines[3], "<div></div>", "{lang:?}");
        // Typing the `<script>` tag itself still closes it.
        let mut e = tag_editor("<script lang=\"ts\"", lang);
        e.insert_char('>');
        assert_eq!(e.lines[0], "<script lang=\"ts\"></script>", "{lang:?}");
    }
}

/// A file `bytes` long whose head is `head`: the rest reads as zeros and
/// costs no disk, which is all a size check looks at.
fn sized_file(p: &Path, head: &[u8], bytes: u64) {
    std::fs::write(p, head).unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(p)
        .unwrap()
        .set_len(bytes)
        .unwrap();
}

/// A zip of one member `name` holding `body`, stored uncompressed.
fn zip_of(p: &Path, name: &str, body: &[u8]) {
    use std::io::Write as _;
    let mut z = zip::ZipWriter::new(std::fs::File::create(p).unwrap());
    let o =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    z.start_file(name, o).unwrap();
    z.write_all(body).unwrap();
    z.finish().unwrap();
}

/// Where each kind of file opens (#2062): the view it fills and the status
/// line it leaves, or the error it fails with, for every route whose choice
/// turns on why an earlier viewer refused (an image that does not decode, a
/// sheet past its size cap, an archive past its listing cap, a gzip past
/// its decompressed cap) and the routes around them. The table pins today's
/// routing, message text included, before the refusals become typed.
#[test]
fn every_route_opens_the_view_it_opens_today() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let png = png_of(2, 2, |_, _| RED);
    type Build = Box<dyn Fn(&Path)>;
    let rows: Vec<(&str, Build)> = vec![
        (
            "pic.png",
            Box::new(move |p| std::fs::write(p, &png).unwrap()),
        ),
        (
            "notes.png",
            Box::new(|p| std::fs::write(p, "just words\n").unwrap()),
        ),
        (
            "junk.png",
            Box::new(|p| std::fs::write(p, (0..=255u8).collect::<Vec<_>>()).unwrap()),
        ),
        (
            "logo",
            Box::new(|p| std::fs::write(p, png_of(2, 2, |_, _| BLUE)).unwrap()),
        ),
        (
            "pic.svg",
            Box::new(|p| std::fs::write(p, "this is not xml").unwrap()),
        ),
        (
            "data.csv",
            Box::new(|p| std::fs::write(p, "a,b\n1,2\n").unwrap()),
        ),
        (
            "data.xlsx",
            Box::new(|p| std::fs::write(p, "a,b\n").unwrap()),
        ),
        (
            "big.csv",
            Box::new(|p| sized_file(p, b"a,b\n", crate::sheet::CSV_BYTES_CAP + 1)),
        ),
        ("book", Box::new(write_minimal_xlsx)),
        (
            "big.zip",
            Box::new(|p| sized_file(p, b"", crate::archive::ZIP_LIST_CAP + 1)),
        ),
        (
            "bundle",
            Box::new(|p| {
                zip_of(p, "readme.txt", b"inside");
                let len = crate::archive::ZIP_LIST_CAP + 1;
                std::fs::OpenOptions::new()
                    .write(true)
                    .open(p)
                    .unwrap()
                    .set_len(len)
                    .unwrap();
            }),
        ),
        (
            "big.tar",
            Box::new(|p| sized_file(p, b"", crate::archive::TAR_LIST_CAP + 1)),
        ),
        (
            "doc.docx",
            Box::new(|p| std::fs::write(p, "not a zip\n").unwrap()),
        ),
        (
            "huge.docx",
            Box::new(|p| {
                zip_of(p, "word/document.xml", b"<w:document/>");
                std::fs::OpenOptions::new()
                    .write(true)
                    .open(p)
                    .unwrap()
                    .set_len(crate::docx::MAX_DOC_LISTING_BYTES + 1)
                    .unwrap();
            }),
        ),
        (
            "app.log.gz",
            Box::new(|p| gzip_to(p, b"started\nstopped\n")),
        ),
        (
            "bomb.log.gz",
            Box::new(|p| {
                use std::io::Write as _;
                let mut gz = flate2::write::GzEncoder::new(
                    std::fs::File::create(p).unwrap(),
                    flate2::Compression::fast(),
                );
                let chunk = vec![b'a'; 1024 * 1024];
                for _ in 0..=(MAX_GUNZIP_BYTES / chunk.len() as u64) {
                    gz.write_all(&chunk).unwrap();
                }
                gz.finish().unwrap();
            }),
        ),
        (
            "r.sarif",
            Box::new(|p| std::fs::write(p, "{not json").unwrap()),
        ),
        (
            "damaged.xlsx",
            Box::new(crate::sheet::tests::overflowing_zip),
        ),
    ];
    let shown = |p: &Path| p.display().to_string();
    let outcomes: Vec<String> = rows
        .iter()
        .map(|(name, build)| {
            let p = dir.join(name);
            build(&p);
            let mut e = Editor::new();
            let what = match e.open(&p) {
                Ok(()) => format!("{:?} {}", e.views_filled(), e.status),
                Err(err) => format!("error: {err}"),
            };
            format!("{name}: {}", what.replace(&shown(dir), "<dir>"))
        })
        .collect();
    let expected = [
        r#"pic.png: ["image"] Opened image <dir>/pic.png"#,
        r#"notes.png: [] Opened <dir>/notes.png"#,
        r#"junk.png: ["hex"] Opened <dir>/junk.png in the hex viewer"#,
        r#"logo: ["image"] Opened image <dir>/logo"#,
        r#"pic.svg: [] Opened <dir>/pic.svg"#,
        r#"data.csv: ["sheet"] Opened <dir>/data.csv (CSV)"#,
        r#"data.xlsx: [] Opened <dir>/data.xlsx"#,
        r#"big.csv: ["hex"] Opened <dir>/big.csv in the hex viewer: Spreadsheet open failed: CSV/TSV too large (26214401 bytes)"#,
        r#"book: ["sheet"] Opened <dir>/book (XLSX)"#,
        r#"big.zip: ["hex"] Opened <dir>/big.zip in the hex viewer: Archive open failed: zip too large to list (8388609 bytes)"#,
        r#"bundle: ["hex"] Opened <dir>/bundle in the hex viewer: Archive open failed: zip too large to list (8388609 bytes)"#,
        r#"big.tar: ["hex"] Opened <dir>/big.tar in the hex viewer: Archive open failed: tar archive too large to list (104857601 bytes)"#,
        r#"doc.docx: [] Opened <dir>/doc.docx"#,
        r#"huge.docx: ["hex"] Opened <dir>/huge.docx in the hex viewer: Archive open failed: zip too large to list (8388609 bytes)"#,
        r#"app.log.gz: ["log"] Opened <dir>/app.log.gz decompressed, read-only"#,
        r#"bomb.log.gz: ["hex"] Opened <dir>/bomb.log.gz in the hex viewer: Decompressed file too large to show (over 256 MiB)"#,
        r#"r.sarif: [] Opened <dir>/r.sarif as text: invalid JSON at 1:2: key must be a string at line 1 column 2"#,
        r#"damaged.xlsx: ["hex"] Opened <dir>/damaged.xlsx in the hex viewer"#,
    ];
    pretty_assertions::assert_eq!(outcomes, expected);
}

/// Every viewer starts from the same reset (#2062): a text tab with edits,
/// history, selection, language, scroll, or `disk_expect_absent` keeps none of
/// them once it switches to an image, sheet, archive, log, or hex viewer.
#[test]
fn a_tab_turned_viewer_keeps_nothing_of_its_text() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let png = dir.join("pic.png");
    std::fs::write(&png, png_of(2, 2, |_, _| RED)).unwrap();
    let csv = dir.join("data.csv");
    std::fs::write(&csv, "a,b\n1,2\n").unwrap();
    let zip = dir.join("bundle.zip");
    zip_of(&zip, "readme.txt", b"inside");
    let log = dir.join("run.log");
    std::fs::write(&log, "\x1b[31mred\x1b[0m\n").unwrap();
    let bin = dir.join("blob.bin");
    std::fs::write(&bin, [0u8, 159, 146, 150, 0, 1]).unwrap();
    let viewers: [(&Path, &str); 5] = [
        (&png, "image"),
        (&csv, "sheet"),
        (&zip, "archive"),
        (&log, "log"),
        (&bin, "hex"),
    ];
    for (target, view) in viewers {
        let src = dir.join("main.rs");
        std::fs::write(&src, "fn main() {\n    let x = 1;\n}\n").unwrap();
        let mut e = Editor::new();
        e.open(&src).unwrap();
        e.cursor_row = 1;
        e.cursor_col = 4;
        e.insert_char('y');
        e.select_all();
        e.scroll = 1;
        assert!(e.lang.is_some() && !e.undo_stack.is_empty(), "staging");

        e.open(target).unwrap();
        assert_eq!(e.views_filled(), [view], "{view}");
        assert_eq!(e.lines, [""], "{view}: the text side is a stub");
        assert!(e.undo_stack.is_empty() && e.redo_stack.is_empty(), "{view}");
        assert!(
            !e.dirty && e.selection.is_none() && e.lang.is_none(),
            "{view}"
        );
        assert_eq!((e.cursor_row, e.cursor_col, e.scroll), (0, 0, 0), "{view}");
        assert_eq!(e.path.as_deref(), Some(target), "{view}");
    }

    // A viewer also forgets `disk_expect_absent` from an unsaved new-file tab.
    for (target, view) in [(&zip, "archive"), (&log, "log")] {
        let mut e = Editor::new();
        e.open_new_file(&dir.join("draft.md")).unwrap();
        assert!(e.disk_expect_absent, "staging: new file expected absent");
        e.open(target).unwrap();
        assert_eq!(e.views_filled(), [view]);
        assert!(!e.disk_expect_absent, "{view} must forget the new file");
    }
}

// ---- Align Cursors (Alt+A, Alt+F, Ctrl+Alt+A, Ctrl+Alt+L) ----

/// One caret, as the `(anchor, head)` pair `with_carets` takes.
type CaretPair = ((usize, usize), (usize, usize));

/// An editor over `lines` with a selection at each `(anchor, head)` pair, the
/// first of them the primary.
fn with_carets(lines: &[&str], sels: &[CaretPair]) -> Editor {
    let mut e = editor_with(&lines.join("\n"));
    let all: Vec<EditorSelection> = sels
        .iter()
        .map(|&(anchor, head)| EditorSelection { anchor, head })
        .collect();
    e.set_selections(&all);
    e
}

/// Align cursors space padding, front padding (right-align), line-last padding
/// (including col-0 tab insertion), no-op cases, and single-step undo across
/// all four align commands.
#[test]
fn align_cursors_space_pad_front_and_line_last_modes() {
    let base = ["abcdefghijklm", "abcdefghijklm", "abcdefghijklm"];
    let sels = [((0, 3), (0, 5)), ((1, 5), (1, 9)), ((2, 9), (2, 10))];

    // Space pad back: aligns starts in col 9, ends in col 13, keeps multi-cursor.
    let mut e = with_carets(&base, &sels);
    e.align_cursors();
    assert_eq!(
        e.lines,
        [
            "abc      de  fghijklm",
            "abcde    fghijklm",
            "abcdefghij   klm"
        ]
    );
    assert_eq!(e.caret_places(), [(0, 13), (1, 13), (2, 13)]);
    assert_eq!(e.caret_selections().len(), 3);

    // Pad front right-aligns selection text so each ends at col 13.
    let mut e = with_carets(&base, &sels);
    e.align_cursors_pad_front();
    assert_eq!(
        e.lines,
        [
            "abc        defghijklm",
            "abcde    fghijklm",
            "abcdefghi   jklm"
        ]
    );

    // Line-last aligns selection ends by inserting spaces at col 0 (including before tabs).
    let mut e = with_carets(
        &["abcdefg", "abcdefghi", "abc"],
        &[((0, 3), (0, 5)), ((1, 0), (1, 9)), ((2, 0), (2, 2))],
    );
    e.align_line_last_cursors();
    assert_eq!(e.lines, ["    abcdefg", "abcdefghi", "       abc"]);

    let mut tab_last = with_carets(&["\tx", "\txy"], &[((0, 2), (0, 2)), ((1, 3), (1, 3))]);
    tab_last.align_line_last_cursors();
    assert_eq!(
        tab_last.lines,
        [" \tx", "\txy"],
        "inserts at col 0 before tab"
    );

    // Already aligned selections and single-caret buffers are no-ops with no undo step.
    let aligned = ["ab   cd", "ef   gh"];
    let mut noop = with_carets(&aligned, &[((0, 5), (0, 7)), ((1, 5), (1, 7))]);
    let steps = noop.undo_history_size().0;
    noop.align_cursors();
    assert_eq!(noop.lines, aligned);
    assert_eq!(
        noop.undo_history_size().0,
        steps,
        "already aligned: no undo step"
    );

    let mut single = editor_with("abcdef\nghijkl");
    single.selection = Some(EditorSelection {
        anchor: (0, 2),
        head: (0, 4),
    });
    single.cursor_col = 4;
    let steps = single.undo_history_size().0;
    single.align_cursors();
    single.align_cursors_pad_front();
    single.align_cursors_using_tabs(4);
    single.align_line_last_cursors();
    assert_eq!(single.lines, ["abcdef", "ghijkl"]);
    assert_eq!(
        single.undo_history_size().0,
        steps,
        "single caret: no undo step"
    );
    assert!(single.carets.is_empty());

    // Every align command is one undo step.
    for command in 0..4 {
        let mut e = with_carets(&base, &sels);
        let steps = e.undo_history_size().0;
        let applied = match command {
            0 => e.align_cursors(),
            1 => e.align_cursors_pad_front(),
            2 => e.align_cursors_using_tabs(4),
            _ => e.align_line_last_cursors(),
        };
        assert!(applied, "command {command} applied");
        assert_eq!(
            e.undo_history_size().0,
            steps + 1,
            "command {command} one step"
        );
        assert!(e.undo());
        assert_eq!(e.lines, base, "command {command} undoes cleanly");
    }
}

/// Align cursors using tabs snaps starts and ends onto the buffer's tab stops
/// for both 4-column and 8-column tab widths.
#[test]
fn align_cursors_using_tabs_stops_and_tab_width() {
    let base = ["abcdefghijklm", "abcdefghijklm", "abcdefghijklm"];
    let sels = [((0, 3), (0, 5)), ((1, 5), (1, 9)), ((2, 9), (2, 10))];

    let mut e4 = with_carets(&base, &sels);
    e4.align_cursors_using_tabs(4);
    assert_eq!(
        e4.lines,
        [
            "abc\t\t\tde\tfghijklm",
            "abcde\t\tfghijklm",
            "abcdefghi\tj\tklm"
        ]
    );

    let mut e8 = with_carets(&base, &sels);
    e8.align_cursors_using_tabs(8);
    assert_eq!(
        e8.lines,
        [
            "abc\t\tde\tfghijklm",
            "abcde\t\tfghi\tjklm",
            "abcdefghi\tj\tklm"
        ]
    );

    // Every selection ends on the same tab stop rather than running past it.
    let mut end_stop = with_carets(&["abcdef", "abcdef"], &[((0, 1), (0, 3)), ((1, 2), (1, 3))]);
    end_stop.align_cursors_using_tabs(4);
    assert_eq!(end_stop.lines, ["a\tbc\tdef", "ab\tc\tdef"]);
}

/// Align cursors measures existing tabs and wide glyphs in display cells and
/// groups selections by display column rather than char index.
#[test]
fn align_cursors_measures_tabs_and_wide_glyphs_in_display_cells() {
    let cell_of_pos = |lines: &[String], (row, col): (usize, usize)| -> usize {
        lines[row].chars().take(col).fold(0, |c, ch| {
            c + if ch == '\t' {
                4 - c % 4
            } else {
                unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0)
            }
        })
    };

    // Existing tab: cells 4 and 5 need only one space.
    let mut tabs = with_carets(&["\tfoo", "\t foo"], &[((0, 1), (0, 4)), ((1, 2), (1, 5))]);
    tabs.align_cursors();
    assert_eq!(tabs.lines, ["\t foo", "\t foo"]);

    // Wide glyph (`界` = 2 cells): already in the same column, no padding added.
    let mut wide = with_carets(
        &["界  foo", "ab  foo"],
        &[((0, 3), (0, 6)), ((1, 4), (1, 7))],
    );
    wide.align_cursors();
    assert_eq!(wide.lines, ["界  foo", "ab  foo"]);
    let p = wide.caret_places();
    assert_eq!(
        cell_of_pos(&wide.lines, p[0]),
        cell_of_pos(&wide.lines, p[1])
    );

    // Grouping by display cells: `\txx!` (cell 4..6) and `abcdey?` (cell 5..6) are one group.
    let mut grouped = with_carets(&["\txx!", "abcdey?"], &[((0, 1), (0, 3)), ((1, 5), (1, 6))]);
    grouped.align_cursors();
    assert_eq!(grouped.lines, ["\t xx!", "abcdey ?"]);
    let p = grouped.caret_places();
    assert_eq!(
        cell_of_pos(&grouped.lines, p[0]),
        cell_of_pos(&grouped.lines, p[1])
    );
}

/// Multi-column cursor alignment: independent columns per row, cumulative
/// earlier-group padding, end-caret stability before next column, and bare carets.
#[test]
fn align_cursors_multi_column_groups_end_carets_and_bare_carets() {
    // Two selections on one line form two independent columns.
    let mut two = with_carets(
        &["aaa  bbb", "aa  bb"],
        &[
            ((0, 0), (0, 3)),
            ((0, 5), (0, 8)),
            ((1, 0), (1, 2)),
            ((1, 4), (1, 6)),
        ],
    );
    two.align_cursors();
    assert_eq!(two.lines, ["aaa  bbb", "aa   bb "]);

    // Later group aligns against post-padding columns of the first group.
    let mut shifted = with_carets(
        &["a----b", "abc--d"],
        &[
            ((0, 0), (0, 1)),
            ((0, 5), (0, 6)),
            ((1, 0), (1, 3)),
            ((1, 5), (1, 6)),
        ],
    );
    shifted.align_cursors();
    assert_eq!(shifted.lines, ["a  ----b", "abc--  d"]);

    // End caret stays before the next column's front padding.
    let mut end_caret = with_carets(
        &["ab", "x---y"],
        &[
            ((0, 0), (0, 1)),
            ((0, 1), (0, 2)),
            ((1, 0), (1, 1)),
            ((1, 4), (1, 5)),
        ],
    );
    end_caret.align_cursors();
    assert_eq!(end_caret.lines, ["a   b", "x---y"]);
    assert_eq!(end_caret.caret_places(), [(0, 1), (0, 5), (1, 1), (1, 5)]);

    // Bare caret is carried into the aligned column by its own front padding.
    let mut bare = with_carets(&["ab", "abcd"], &[((0, 1), (0, 1)), ((1, 4), (1, 4))]);
    bare.align_cursors();
    assert_eq!(bare.lines, ["a   b", "abcd"]);
    assert_eq!(bare.caret_places(), [(0, 4), (1, 4)]);
}

/// Caret at end of longest line stays on screen with one extra scroll column,
/// wheel scrolling stays clamped to text end, and pane widening recomputes allowance.
#[test]
fn horizontal_caret_scroll_allowance_and_pane_resize() {
    let mut e = editor_with(&"a".repeat(100));
    render_at(&mut e, 30, 6);
    e.goto_visual_col(101);
    let buf = guide_buf(&mut e, 30, 6);
    let text_x = e.last_inner.x + e.last_gutter_width + 1;
    let (cx, cy) = e.cursor_screen_pos().expect("caret is on screen");
    assert!(
        cx >= text_x && cx < e.last_inner.x + e.last_inner.width,
        "{cx}"
    );
    assert_eq!(buf[(cx, cy)].symbol(), " ", "past the last 'a'");
    assert_eq!(buf[(cx - 1, cy)].symbol(), "a", "right after the last 'a'");
    let narrow_w = (e.last_inner.width - e.last_gutter_width - 2) as usize;
    assert_eq!(
        e.scroll_col,
        100 - narrow_w + 1,
        "one extra col for EOL caret"
    );

    // Widen past the line length -> scroll_col clamps back to 0.
    render_at(&mut e, 140, 6);
    assert_eq!(e.scroll_col, 0, "widening drops stale caret scroll offset");

    // Partial widen recomputes the allowance for the new width.
    render_at(&mut e, 30, 6);
    e.goto_visual_col(101);
    render_at(&mut e, 30, 6);
    render_at(&mut e, 70, 6);
    let mid_w = (e.last_inner.width - e.last_gutter_width - 2) as usize;
    assert_eq!(
        e.scroll_col,
        100 - mid_w + 1,
        "partial widen recomputes allowance"
    );

    // Wheel scrolling stops at the text's own end.
    e.scroll_right_by(500);
    render_at(&mut e, 30, 6);
    assert_eq!(e.scroll_col, 100 - narrow_w, "wheel cannot go past text");
}

/// Vertical motion carries the target column across empty and short lines
/// (wrapped or not), forgets it on horizontal movement or returning to the same
/// spot, and never sticks on wrapped non-final rows.
#[test]
fn vertical_motion_carries_column_and_resets_on_horizontal_move() {
    let long = "abcdefghijklmnopqrstuvwxyz";
    for wrap in [false, true] {
        let mut e = editor_with(&format!("{long}\n\nab\n{long}\n"));
        e.wrap_override = Some(wrap);
        render_at(&mut e, 60, 10);
        e.cursor_col = 20;
        e.move_down();
        assert_eq!((e.cursor_row, e.cursor_col), (1, 0), "wrap {wrap}");
        e.move_down();
        assert_eq!((e.cursor_row, e.cursor_col), (2, 2), "wrap {wrap}");
        e.move_down();
        assert_eq!((e.cursor_row, e.cursor_col), (3, 20), "wrap {wrap}");
        e.move_up();
        e.move_up();
        e.move_up();
        assert_eq!(
            (e.cursor_row, e.cursor_col),
            (0, 20),
            "wrap {wrap}: back up"
        );
    }

    // Horizontal move forgets the carried column.
    let mut h = editor_with(&format!("{long}\nabc\n{long}\n"));
    render_at(&mut h, 60, 10);
    h.cursor_col = 20;
    h.move_down();
    assert_eq!(h.cursor_col, 3);
    h.move_left();
    h.move_down();
    assert_eq!((h.cursor_row, h.cursor_col), (2, 2), "from col 2, not 20");

    // Moving left then back right to the same spot still forgets the carried column.
    let mut same = editor_with(&format!("{long}\nabc\n{long}\n"));
    same.wrap_override = Some(false);
    render_at(&mut same, 60, 10);
    same.cursor_col = 20;
    same.move_down();
    same.move_left();
    same.move_right();
    same.move_down();
    assert_eq!((same.cursor_row, same.cursor_col), (2, 3));

    // Wrapped up is not stuck after landing in a non-final screen row.
    let mut w = editor_with("abcdefghi\nab abcdefghij\n");
    w.wrap_override = Some(true);
    render_at(&mut w, 40, 10);
    let gutter = 40 - w.visible_text_width() as u16;
    render_at(&mut w, gutter + 10, 10);
    assert_eq!(w.visible_text_width(), 10);
    w.cursor_col = 7;
    w.move_down();
    assert_eq!(w.cursor_row, 1);
    assert!(w.cursor_col < 3, "stays on first screen row of line 1");
    w.move_up();
    assert_eq!((w.cursor_row, w.cursor_col), (0, 7));
}

/// Wrapped Page Down/Up carry the column across short lines, wheel scrolling
/// clears it, and Page keys on an empty buffer do not panic.
#[test]
fn wrapped_page_keys_carry_column_and_handle_empty_buffer() {
    let long = "abcdefghijklmnopqrstuvwxyz";
    let mut e = editor_with(&format!(
        "{long}\na\na\n{long}\nab\na\na\na\n{long}\na\na\na\n"
    ));
    e.wrap_override = Some(true);
    render_at(&mut e, 40, 6);
    assert_eq!(e.page_size(), 4);
    e.cursor_col = 15;

    e.page_down_one_screen();
    assert_eq!((e.cursor_row, e.cursor_col), (4, 2));
    e.page_down_one_screen();
    assert_eq!(
        (e.cursor_row, e.cursor_col),
        (8, 15),
        "Page Down carries col"
    );
    e.page_up_one_screen();
    assert_eq!((e.cursor_row, e.cursor_col), (7, 1));
    e.page_up_one_screen();
    assert_eq!((e.cursor_row, e.cursor_col), (3, 15), "Page Up carries col");

    // Wheel scrolling drops the carried column.
    let mut e2 = editor_with(&format!("{long}\na\n{long}\na\na\na\n"));
    e2.wrap_override = Some(true);
    render_at(&mut e2, 40, 6);
    e2.cursor_col = 15;
    e2.move_down();
    assert_eq!((e2.cursor_row, e2.cursor_col), (1, 1));
    e2.scroll_down(1);
    e2.move_down();
    assert_eq!(
        (e2.cursor_row, e2.cursor_col),
        (2, 1),
        "wheel clears carried col"
    );

    // Empty buffer page keys do not panic.
    let mut empty = editor_with("");
    empty.lines.clear();
    render_at(&mut empty, 60, 10);
    empty.wrap_override = Some(false);
    empty.page_down_one_screen();
    empty.page_up_one_screen();
    assert_eq!((empty.cursor_row, empty.cursor_col), (0, 0));
}

#[test]
fn rendering_highlighted_rust_lines_avoids_per_line_heap_allocations() {
    use ratatui::widgets::Widget;
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("sample.rs");
    let mut text = String::new();
    for i in 0..40 {
        if i == 3 {
            text.push_str("#[test]\n");
        }
        text.push_str(&format!(
            "fn f{i}(x: u32) -> u32 {{ x + {i} }} // line {i}\n"
        ));
    }
    std::fs::write(&path, &text).unwrap();
    let mut ed = Editor::new();
    ed.open(&path).unwrap();
    let area = Rect::new(0, 0, 100, 30);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    // Warm up caches and scratch buffers once.
    (&mut ed).render(area, &mut buf);

    let ((), made) = crate::alloc_count::allocations_in(|| {
        (&mut ed).render(area, &mut buf);
    });
    assert!(
        made <= 5,
        "steady-state editor redraw should not allocate per visible line, made {made}"
    );
    // Positive: the #[test] function on line 4 still gets its play glyph and
    // line numbers stay right-aligned.
    let sign_x = ed.last_inner.x;
    assert_eq!(
        buf[(sign_x, ed.last_inner.y + 4)].symbol(),
        "\u{eb2c}",
        "#[test] line must keep its gutter play glyph"
    );
    // Negative: non-test `fn` lines must not get a play glyph.
    assert_eq!(
        buf[(sign_x, ed.last_inner.y)].symbol(),
        " ",
        "non-test fn line must not get a play glyph"
    );
    let gutter: String = (0..ed.last_gutter_width)
        .map(|dx| buf[(ed.last_inner.x + dx, ed.last_inner.y)].symbol())
        .collect();
    assert!(
        gutter.ends_with("1 "),
        "first line number must stay right-aligned with trailing space: {gutter:?}"
    );
}

#[test]
fn narrow_viewport_clips_gutter_and_wrapped_continuation_without_panicking() {
    use ratatui::widgets::Widget;
    let mut ed = editor_with("abcdefghijklmnop\nsecond\n");
    ed.wrap_override = Some(true);
    for width in 1..=6 {
        let area = Rect::new(0, 0, width, 6);
        let mut buf = ratatui::buffer::Buffer::empty(area);
        (&mut ed).render(area, &mut buf);
    }
    ed.sticky_lines = vec![0];
    let area = Rect::new(0, 0, 3, 6);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    (&mut ed).render(area, &mut buf);
}

fn render_once(e: &mut Editor, area: Rect) {
    let mut buf = ratatui::buffer::Buffer::empty(area);
    (e as &mut Editor).render(area, &mut buf);
}

/// A tall comment box can be wheeled into view from below: the caret the
/// wheel drags along must be clamped by rows (box rows included), or the
/// render scrolls the view back down to fetch it and the box never shows.
#[test]
fn wheeling_up_reaches_a_tall_comment_box_above_the_caret() {
    let text: String = (0..60).map(|i| format!("line {i}\n")).collect();
    let mut e = editor_with(&text);
    e.wrap_override = Some(false);
    e.comment_boxes = vec![CommentBox {
        id: 1,
        line: 20,
        author: "navigator".into(),
        body: (0..30)
            .map(|i| format!("point {i}"))
            .collect::<Vec<_>>()
            .join("\n"),
    }];
    let area = Rect {
        x: 0,
        y: 0,
        width: 60,
        height: 12,
    };
    render_once(&mut e, area);
    e.scroll = 40;
    e.cursor_row = 45;
    render_once(&mut e, area);
    for _ in 0..80 {
        e.scroll_up(1);
        render_once(&mut e, area);
    }
    assert!(
        e.scroll <= 20,
        "the view reached the box: scroll {} sub {}",
        e.scroll,
        e.scroll_sub
    );
}

/// Ignore is red, and the `you:` label of an echoed reply gets its own colour.
#[test]
fn comment_box_colours_ignore_and_you_label() {
    use ratatui::style::Color;
    let mut e = editor_with("first\nsecond");
    e.comment_boxes = vec![CommentBox {
        id: 7,
        line: 0,
        author: "navigator".into(),
        body: "answer\nyou: thanks".into(),
    }];
    let area = Rect {
        x: 0,
        y: 0,
        width: 60,
        height: 10,
    };
    let mut buf = ratatui::buffer::Buffer::empty(area);
    (&mut e as &mut Editor).render(area, &mut buf);
    let find = |needle: char, y: u16| {
        (0..area.width).find(|&x| buf[(x, y)].symbol() == needle.to_string())
    };
    // Rows: 2 title, 3 "answer", 4 "you: thanks", 5 footer.
    let x = find('y', 4).expect("you: label");
    assert_eq!(buf[(x, 4)].style().fg, Some(Color::Cyan));
    let x = find('I', 5).expect("Ignore");
    assert_eq!(buf[(x, 5)].style().fg, Some(Color::Red));
}

/// An answer that lands below the viewport is scrolled into view without
/// moving the caret off its line.
#[test]
fn reveal_comment_box_scrolls_a_hidden_box_into_view() {
    let text: String = (0..40).map(|i| format!("l{i}\n")).collect();
    let mut e = editor_with(&text);
    let area = Rect {
        x: 0,
        y: 0,
        width: 60,
        height: 10,
    };
    let mut buf = ratatui::buffer::Buffer::empty(area);
    e.comment_boxes = vec![CommentBox {
        id: 9,
        line: 6,
        author: "navigator".into(),
        body: "one\ntwo\nthree".into(),
    }];
    (&mut e as &mut Editor).render(area, &mut buf);
    e.cursor_row = 6; // the turn's origin: the caret sits on the anchor
    e.reveal_comment_box(9);
    (&mut e as &mut Editor).render(area, &mut buf);
    let screen: String = (0..area.height)
        .flat_map(|y| (0..area.width).map(move |x| (x, y)))
        .map(|(x, y)| buf[(x, y)].symbol().to_string())
        .collect();
    assert!(screen.contains("three"), "the box body is on screen");
    assert!(e.scroll > 0);
}

/// An answer arriving while the user is editing elsewhere must not move the
/// caret: the view stays and the caret keeps its line.
#[test]
fn an_arriving_answer_leaves_a_caret_elsewhere_alone() {
    let text: String = (0..40).map(|i| format!("l{i}\n")).collect();
    let mut e = editor_with(&text);
    let area = Rect {
        x: 0,
        y: 0,
        width: 60,
        height: 10,
    };
    let mut buf = ratatui::buffer::Buffer::empty(area);
    e.comment_boxes = vec![CommentBox {
        id: 9,
        line: 6,
        author: "navigator".into(),
        body: "one\ntwo\nthree\nfour\nfive".into(),
    }];
    (&mut e as &mut Editor).render(area, &mut buf);
    e.cursor_row = 0;
    let before = (e.scroll, e.scroll_sub);
    e.reveal_comment_box(9);
    assert_eq!(e.cursor_row, 0, "the caret stays on its line");
    assert_eq!((e.scroll, e.scroll_sub), before, "the view stays put");
}

/// Typing while a tall box fills the viewport (the caret's own row is above
/// the top) brings the edit into view instead of editing out of sight.
#[test]
fn an_edit_under_a_box_only_viewport_reveals_the_caret() {
    let text: String = (0..60).map(|i| format!("line {i}\n")).collect();
    let mut e = editor_with(&text);
    e.wrap_override = Some(false);
    e.comment_boxes = vec![CommentBox {
        id: 1,
        line: 20,
        author: "navigator".into(),
        body: (0..30)
            .map(|i| format!("point {i}"))
            .collect::<Vec<_>>()
            .join("\n"),
    }];
    let area = Rect {
        x: 0,
        y: 0,
        width: 60,
        height: 12,
    };
    render_once(&mut e, area);
    e.scroll = 20;
    e.scroll_sub = 22;
    e.cursor_row = 20;
    e.cursor_col = 0;
    render_once(&mut e, area);
    assert!(e.scroll_sub > 0, "the box-only view is kept while idle");
    e.insert_char('Z');
    render_once(&mut e, area);
    assert_eq!(e.scroll_sub, 0, "the edited line is on screen again");
}

/// A reply field whose box was wheeled out of sight no longer holds the
/// keyboard.
#[test]
fn wheeling_a_focused_box_out_of_sight_releases_its_reply_field() {
    let text: String = (0..60).map(|i| format!("line {i}\n")).collect();
    let mut e = editor_with(&text);
    e.wrap_override = Some(false);
    e.comment_boxes = vec![CommentBox {
        id: 1,
        line: 5,
        author: "navigator".into(),
        body: "a\nb\nc".into(),
    }];
    let area = Rect {
        x: 0,
        y: 0,
        width: 60,
        height: 12,
    };
    render_once(&mut e, area);
    e.cursor_row = 5;
    e.comment_focus = Some(CommentFocus {
        id: 1,
        reply: String::new(),
        cursor: 0,
    });
    for _ in 0..40 {
        e.scroll_down(1);
        render_once(&mut e, area);
    }
    assert!(e.scroll > 5);
    assert!(e.comment_focus.is_none(), "focus released once off screen");
}

/// Wheeling the box away releases the field but keeps what was typed: the
/// draft comes back when the box is focused again.
#[test]
fn wheeling_a_box_out_of_sight_keeps_the_unsent_draft() {
    let text: String = (0..60).map(|i| format!("line {i}\n")).collect();
    let mut e = editor_with(&text);
    e.wrap_override = Some(false);
    e.comment_boxes = vec![CommentBox {
        id: 1,
        line: 5,
        author: "navigator".into(),
        body: "a\nb\nc".into(),
    }];
    let area = Rect {
        x: 0,
        y: 0,
        width: 60,
        height: 12,
    };
    render_once(&mut e, area);
    e.cursor_row = 5;
    e.comment_focus = Some(CommentFocus {
        id: 1,
        reply: "half a thought".into(),
        cursor: 14,
    });
    for _ in 0..40 {
        e.scroll_down(1);
        render_once(&mut e, area);
    }
    assert!(e.comment_focus.is_none());
    assert_eq!(e.focus_for_comment(1).reply, "half a thought");
}

/// With a reply field focused, the terminal caret sits in the field (after
/// the typed text), not in the buffer text.
#[test]
fn focused_reply_field_owns_the_caret() {
    let mut e = editor_with("first\nsecond");
    e.comment_boxes = vec![CommentBox {
        id: 7,
        line: 0,
        author: "navigator".into(),
        body: "note".into(),
    }];
    e.comment_focus = Some(CommentFocus {
        id: 7,
        reply: "abc".into(),
        cursor: 2,
    });
    let area = Rect {
        x: 0,
        y: 0,
        width: 60,
        height: 10,
    };
    let mut buf = ratatui::buffer::Buffer::empty(area);
    (&mut e as &mut Editor).render(area, &mut buf);
    let (x, y) = e.cursor_screen_pos().expect("caret in the field");
    // Footer is the 4th row of the box: breadcrumb, line 0, title, body, footer.
    assert_eq!(y, 4);
    let text_x = e.last_inner.x + e.last_gutter_width + 1;
    assert_eq!(x, text_x + 4 + 2);
    e.comment_focus = None;
    (&mut e as &mut Editor).render(area, &mut buf);
    assert_ne!(e.cursor_screen_pos().map(|p| p.1), Some(4));
}

/// #1038: sheet grid (CSV/TSV/xlsx) and SQLite viewer text, headers, title
/// bar, zebra rows, and edit-mode caret must stay readable (>= 4.5:1 WCAG
/// contrast) across every bundled light and dark theme.
#[test]
fn sheet_grid_keeps_readable_contrast_across_all_bundled_themes() {
    use crate::theme::{Theme, contrast_ratio};
    let to_rgb = |c: Color, fallback: Color| -> (u8, u8, u8) {
        let resolved = match c {
            Color::Reset => fallback,
            other => other,
        };
        match resolved {
            Color::Rgb(r, g, b) => (r, g, b),
            Color::White => (0xff, 0xff, 0xff),
            Color::Black => (0, 0, 0),
            Color::Gray => (0xaa, 0xaa, 0xaa),
            Color::DarkGray => (0x55, 0x55, 0x55),
            other => panic!("unexpected named color {other:?}"),
        }
    };
    let tmp = tempfile::tempdir().unwrap();
    let csv = tmp.path().join("sales.csv");
    std::fs::write(&csv, "region,q1,q2\nnorth,100,200\nsouth,300,400\n").unwrap();
    let area = Rect::new(0, 0, 60, 10);

    for &theme in Theme::all() {
        let mut ed = Editor::new();
        ed.open(&csv).unwrap();
        ed.theme = theme;
        let fallback_bg = theme.editor_bg();

        // Normal viewing mode: title bar, column header, even row, odd zebra row.
        let mut buf = ratatui::buffer::Buffer::empty(area);
        (&mut ed).render(area, &mut buf);
        let inner = ed.last_inner;
        let grid = ed.sheet.as_ref().expect("sheet view").grid;
        let checks = [
            ("title bar", inner.x + 1, inner.y),
            ("column header", grid.body_x, inner.y + 1),
            ("selected cell", grid.body_x, grid.data_top),
            // Second column on row 0 (unselected even row) and row 1 (odd zebra row).
            ("even row cell", grid.body_x + 8, grid.data_top),
            ("odd zebra cell", grid.body_x + 8, grid.data_top + 1),
        ];
        for (label, x, y) in checks {
            let cell = &buf[(x, y)];
            let fg = to_rgb(cell.fg, fallback_bg);
            let bg = to_rgb(cell.bg, fallback_bg);
            let ratio = contrast_ratio(fg, bg);
            assert!(
                ratio >= 4.5,
                "{:?} {label} contrast {ratio:.2}:1 < 4.5 (fg={:?}, bg={:?}, sym={:?})",
                theme.label(),
                cell.fg,
                cell.bg,
                cell.symbol()
            );
        }

        // In-grid edit mode caret cell must also maintain >= 4.5:1 contrast.
        if let Some(view) = ed.sheet.as_mut() {
            view.editing = Some(crate::sheet::CellEdit {
                value: String::from("north"),
                cursor: 5,
            });
        }
        let mut edit_buf = ratatui::buffer::Buffer::empty(area);
        (&mut ed).render(area, &mut edit_buf);
        let caret = &edit_buf[(grid.body_x + 5, grid.data_top)];
        let fg = to_rgb(caret.fg, fallback_bg);
        let bg = to_rgb(caret.bg, fallback_bg);
        let ratio = contrast_ratio(fg, bg);
        assert!(
            ratio >= 4.5,
            "{:?} edit caret contrast {ratio:.2}:1 < 4.5 (fg={:?}, bg={:?})",
            theme.label(),
            caret.fg,
            caret.bg,
        );
    }
}

#[test]
fn text_hit_stops_at_the_horizontal_scrollbar() {
    let mut e = editor_with("a".repeat(500).as_str());
    render_at(&mut e, 30, 6);
    let bar = e.last_hscrollbar;
    assert!(bar.width > 0 && bar.height > 0, "a long line shows the bar");
    let col = e.last_inner.x + e.last_gutter_width + 2;
    assert!(
        e.over_text(col, e.last_inner.y),
        "the first text row is text"
    );
    assert!(!e.over_text(col, bar.y), "the bar row keeps the arrow");
    assert!(!e.over_text(bar.x + 1, bar.y));
}

/// Closing the active tab goes back to the tab that was active before it (as
/// VS Code does), not to the neighbour that slides into its place; closing a
/// tab that is not active leaves the active one alone.
#[test]
fn closing_the_active_tab_activates_the_previously_active_one() {
    let tmp = tempfile::tempdir().unwrap();
    let mut tabs = EditorTabs::new();
    for name in ["a.txt", "b.txt", "c.txt", "d.txt"] {
        let p = tmp.path().join(name);
        std::fs::write(&p, "x\n").unwrap();
        tabs.open_in_new_tab(&p).unwrap();
        tabs.sync_recent();
    }
    let name = |t: &EditorTabs| {
        t.editors[t.active]
            .path
            .as_ref()
            .unwrap()
            .file_name()
            .unwrap()
            .to_owned()
    };
    // Tabs: [blank?]a b c d; active d. Visit b, then c.
    let at = |t: &EditorTabs, n: &str| {
        t.editors
            .iter()
            .position(|e| e.path.as_ref().is_some_and(|p| p.ends_with(n)))
            .unwrap()
    };
    tabs.active = at(&tabs, "b.txt");
    tabs.sync_recent();
    tabs.active = at(&tabs, "c.txt");
    tabs.sync_recent();
    // Closing c returns to b (not to d, which slid into c's slot).
    let c = tabs.active;
    tabs.close_tab(c);
    assert_eq!(name(&tabs), "b.txt");
    // Closing b returns to d (the one active before b was visited).
    let b = tabs.active;
    tabs.close_tab(b);
    assert_eq!(name(&tabs), "d.txt");
    // Closing a tab that is not active leaves the active tab alone.
    let a = at(&tabs, "a.txt");
    tabs.close_tab(a);
    assert_eq!(name(&tabs), "d.txt");
}

/// #1017: when a multi-line selection ends at column 0 of the next line (as
/// Shift+Down produces), every line command excludes that trailing line and
/// keeps the selection attached to the moved/duplicated lines.
#[test]
fn line_commands_exclude_trailing_row_when_selection_ends_at_col_zero() {
    let sample = "def total(items):\n    s = 0\n    for i in items:\n        s += i\n    return s";
    let with_sel = |text: &str| {
        let mut e = editor_with(text);
        e.lang = Some(LangKind::Python);
        e.selection = Some(EditorSelection {
            anchor: (2, 0),
            head: (4, 0),
        });
        (e.cursor_row, e.cursor_col) = (4, 0);
        e
    };

    // Toggle Line Comment: rows 2..=3 commented, row 4 untouched.
    let mut e = with_sel(sample);
    assert!(e.toggle_line_comment());
    assert_eq!(e.lines[2], "    # for i in items:");
    assert_eq!(e.lines[3], "    #     s += i");
    assert_eq!(e.lines[4], "    return s");

    // Indent / Dedent: rows 2..=3 shifted, row 4 untouched.
    let mut e = with_sel(sample);
    e.indent_lines();
    assert_eq!(e.lines[2], "        for i in items:");
    assert_eq!(e.lines[3], "            s += i");
    assert_eq!(e.lines[4], "    return s");
    e.dedent_lines();
    assert_eq!(e.lines[2], "    for i in items:");
    assert_eq!(e.lines[3], "        s += i");
    assert_eq!(e.lines[4], "    return s");

    // Move Line Up: rows 2..=3 move above row 1, row 4 untouched, selection stays on rows 1..=2.
    let mut e = with_sel(sample);
    e.move_lines_up();
    assert_eq!(
        e.lines,
        vec![
            "def total(items):",
            "    for i in items:",
            "        s += i",
            "    s = 0",
            "    return s",
        ]
    );
    assert_eq!(
        e.selection,
        Some(EditorSelection {
            anchor: (1, 0),
            head: (3, 0),
        })
    );
    assert_eq!((e.cursor_row, e.cursor_col), (3, 0));

    // Move Line Down: rows 2..=3 swap below row 4, selection stays on the moved rows (3..=4).
    let mut e = with_sel(sample);
    e.move_lines_down();
    assert_eq!(
        e.lines,
        vec![
            "def total(items):",
            "    s = 0",
            "    return s",
            "    for i in items:",
            "        s += i",
        ]
    );
    assert_eq!(
        e.selection,
        Some(EditorSelection {
            anchor: (3, 0),
            head: (4, "        s += i".len()),
        })
    );

    // Duplicate Lines Down: only rows 2..=3 copied, row 4 stays once, selection tracks lower copy.
    let mut e = with_sel(sample);
    e.duplicate_lines_down();
    assert_eq!(
        e.lines,
        vec![
            "def total(items):",
            "    s = 0",
            "    for i in items:",
            "        s += i",
            "    for i in items:",
            "        s += i",
            "    return s",
        ]
    );
    assert_eq!(
        e.selection,
        Some(EditorSelection {
            anchor: (4, 0),
            head: (6, 0),
        })
    );

    // Duplicate Lines Up: only rows 2..=3 copied, selection stays on upper copy (2..=3).
    let mut e = with_sel(sample);
    e.duplicate_lines_up();
    assert_eq!(e.lines.len(), 7);
    assert_eq!(e.lines[6], "    return s");
    assert_eq!(
        e.selection,
        Some(EditorSelection {
            anchor: (2, 0),
            head: (4, 0),
        })
    );

    // Sort Lines: only rows 2..=3 sorted, row 4 untouched.
    let mut e = with_sel("h0\nh1\nz\nb\na");
    e.sort_lines(true);
    assert_eq!(e.lines, vec!["h0", "h1", "b", "z", "a"]);

    // Join Lines: only rows 2..=3 joined, row 4 untouched.
    let mut e = with_sel("h0\nh1\nfoo\n  bar\nbaz");
    e.join_lines();
    assert_eq!(e.lines, vec!["h0", "h1", "foo bar", "baz"]);

    // Delete Line: only rows 2..=3 deleted, row 4 survives.
    let mut e = with_sel("h0\nh1\ndrop1\ndrop2\nkeep");
    e.delete_caret_lines();
    assert_eq!(e.lines, vec!["h0", "h1", "keep"]);
}

/// Partial-range inlay hint updates merge without wiping off-range hints,
/// `cached_syntax_tree` yields identical outline symbols to a fresh parse, and
/// `rehighlight_for_theme` restyles spans from the cached tree.
#[test]
fn wave2_inlay_range_merge_shared_ast_outline_and_theme_restyle() {
    use crate::lsp::manager::InlayHintItem;

    let mut e = Editor::new();
    let path = PathBuf::from("/tmp/wave2_test.rs");
    e.path = Some(path.clone());
    e.lang = Some(crate::highlight::LangKind::Rust);
    e.lines = vec![
        "struct Alpha { x: i32 }".into(),
        "fn first(a: i32) -> i32 {".into(),
        "    let v = a + 1;".into(),
        "    v".into(),
        "}".into(),
        "fn second(b: i32) -> i32 {".into(),
        "    let w = b * 2;".into(),
        "    w".into(),
        "}".into(),
    ];
    e.edit_seq = 1;

    // 1. Partial-range inlay hint merge preserves hints outside the window.
    let hint = |line: u32, label: &str| InlayHintItem {
        line,
        character: 8,
        label: label.to_string(),
    };
    e.apply_inlay_hints_range(
        path.clone(),
        None,
        vec![hint(1, ": old1"), hint(4, ": old4"), hint(7, ": old7")],
    );
    e.apply_inlay_hints_range(path.clone(), Some((3, 5)), vec![hint(4, ": new4")]);
    let labels: Vec<(u32, &str)> = {
        let mut v: Vec<(u32, &str)> = e
            .inlay_hints
            .iter()
            .map(|h| (h.line, h.label.as_str()))
            .collect();
        v.sort_by_key(|(l, _)| *l);
        v
    };
    assert_eq!(
        labels,
        vec![(1, ": old1"), (4, ": new4"), (7, ": old7")],
        "off-range hints must survive partial viewport merge"
    );

    // 2. Cached syntax tree produces identical outline symbols to fresh parse.
    e.recompute_highlights();
    let (kind, tree, packed) = e
        .cached_syntax_tree()
        .expect("rehighlight retains syntax tree");
    assert_eq!(kind, crate::highlight::LangKind::Rust);
    let src_bytes = packed.as_str().as_bytes();
    let from_tree = crate::outline_syntax::symbols_for_tree(kind, &tree, src_bytes);
    let from_fresh = crate::outline_syntax::symbols_for(kind, src_bytes);
    assert_eq!(format!("{from_tree:?}"), format!("{from_fresh:?}"));
    assert!(
        from_tree.iter().any(|s| s.name == "Alpha")
            && from_tree.iter().any(|s| s.name == "first")
            && from_tree.iter().any(|s| s.name == "second")
    );

    // 3. Theme restyle updates span colors directly from cached syntax tree.
    let tree_ptr = std::sync::Arc::as_ptr(&tree);
    crate::highlight::set_thread_syntax_palette(Some(crate::theme::SyntaxPalette::BASE16));
    e.rehighlight_for_theme();
    let base16_kw = e.highlights[0][0].style.fg;
    crate::highlight::set_thread_syntax_palette(Some(crate::theme::SyntaxPalette::LOCH));
    e.rehighlight_for_theme();
    let loch_kw = e.highlights[0][0].style.fg;
    crate::highlight::set_thread_syntax_palette(None);
    assert_ne!(base16_kw, loch_kw, "theme restyle must recolor spans");
    let (_, after_tree, _) = e
        .cached_syntax_tree()
        .expect("cached syntax tree survives theme restyle");
    assert_eq!(
        std::sync::Arc::as_ptr(&after_tree),
        tree_ptr,
        "theme restyle must reuse cached AST without reparsing"
    );
}

#[test]
fn editor_single_line_patch_tracks_same_row_edits_and_invalidates_on_structural_changes() {
    let mut ed = Editor::new();
    ed.lines = vec!["fn main() {".into(), "    let x = 1;".into(), "}".into()];
    let seq0 = ed.edit_seq;
    ed.cursor_row = 1;
    ed.cursor_col = 13;

    // Typing two characters on row 1 stays eligible from seq0.
    ed.insert_char('2');
    let seq1 = ed.edit_seq;
    assert_eq!(
        ed.lsp_single_line_patch(seq0),
        Some((1, String::from("    let x = 12;")))
    );
    ed.insert_char('3');
    assert_eq!(
        ed.lsp_single_line_patch(seq0),
        Some((1, String::from("    let x = 123;")))
    );
    assert_eq!(
        ed.lsp_single_line_patch(seq1),
        Some((1, String::from("    let x = 123;")))
    );
    // Unknown/stale baseline (e.g. u64::MAX after approval hold) forces full sync.
    assert_eq!(ed.lsp_single_line_patch(u64::MAX), None);

    // Moving to another row and typing invalidates seq0/seq1, only valid from seq_before_row0.
    let seq_before_row0 = ed.edit_seq;
    ed.cursor_row = 0;
    ed.cursor_col = 0;
    ed.insert_char(' ');
    assert_eq!(ed.lsp_single_line_patch(seq0), None);
    assert_eq!(
        ed.lsp_single_line_patch(seq_before_row0),
        Some((0, String::from(" fn main() {")))
    );

    // Structural edit (newline) invalidates single-line fast path.
    let seq_before_nl = ed.edit_seq;
    ed.multi_newline();
    assert_eq!(ed.lsp_single_line_patch(seq_before_nl), None);

    // Undo invalidates single-line fast path.
    let seq_before_undo = ed.edit_seq;
    assert!(ed.undo());
    assert_eq!(ed.lsp_single_line_patch(seq_before_undo), None);

    // Single-row selection replacement stays eligible for single-line patch.
    ed.lines = vec!["alpha".into(), "bravo".into(), "charlie".into()];
    let seq_single_sel = ed.edit_seq;
    ed.selection = Some(EditorSelection {
        anchor: (0, 1),
        head: (0, 4),
    });
    ed.insert_char('X');
    assert_eq!(
        ed.lsp_single_line_patch(seq_single_sel),
        Some((0, String::from("aXa")))
    );

    // Multiline selection replacement MUST invalidate single-line patch even
    // when more than one line remains in the buffer.
    let seq_multi_sel = ed.edit_seq;
    ed.selection = Some(EditorSelection {
        anchor: (0, 1),
        head: (1, 2),
    });
    ed.insert_char('Y');
    assert_eq!(ed.lines, vec!["aYavo", "charlie"]);
    assert_eq!(ed.lsp_single_line_patch(seq_multi_sel), None);
}

/// #1066: a Language Mode picked by hand outlasts a reload of the file and a
/// Save As; Auto Detect or another file in the tab ends it.
#[test]
fn a_picked_language_outlasts_a_reload_and_save_as() {
    let tmp = tempfile::tempdir().unwrap();
    let (main, copy, other) = (
        tmp.path().join("main.py"),
        tmp.path().join("copy.py"),
        tmp.path().join("other.py"),
    );
    for file in [&main, &other] {
        std::fs::write(file, "x = 1\n").unwrap();
    }
    let mut e = Editor::new();
    e.open(&main).unwrap();
    assert_eq!(e.language(), Some(LangKind::Python));
    e.pick_language(None);
    e.open(&main).unwrap();
    assert!(e.language().is_none() && e.language_picked_by_hand());
    assert_eq!(e.save_as(&copy).unwrap(), SaveOutcome::Saved);
    assert!(e.language().is_none() && e.language_picked_by_hand());
    e.open(&other).unwrap();
    assert_eq!(e.language(), Some(LangKind::Python));
    assert!(!e.language_picked_by_hand());
}

/// #1049: unsaved text goes to disk line numbers, but never onto code the
/// breakpoint was not set on.
#[test]
fn breakpoints_go_onto_the_disk_only_where_their_code_is() {
    let lines = |text: &str| text.split(' ').map(String::from).collect::<Vec<_>>();
    let bp = |line| crate::session_state::SavedBreakpoint {
        line,
        ..Default::default()
    };
    let onto = |line: usize, buffer: &str, disk: &str| {
        breakpoints_onto_disk(&[bp(line)], &lines(buffer), &lines(disk))
            .first()
            .map(|bp| bp.line)
    };
    assert_eq!(onto(2, "a edited c", "a b c"), Some(2), "edited in place");
    assert_eq!(onto(3, "new a b c", "a b c"), Some(2), "moved");
    assert_eq!(onto(1, "edited", "a"), Some(1), "the only line");
    assert_eq!(onto(2, "x y z", "a b c"), None, "all of it is other code");
    assert_eq!(onto(1, "x y z", "a b c"), None, "nor at an end of the file");
}

/// #3312: turning word wrap off with the caret far along a long line scrolls
/// to it, by the toggle and by the setting alike.
#[test]
fn turning_wrap_off_keeps_the_caret_in_view() {
    let long = "word ".repeat(80);
    let mut e = editor_with_lines(1);
    e.lines = vec![long];
    e.last_inner = Rect::new(0, 0, 40, 10);
    let shown = |e: &Editor| {
        let w = e.visible_text_width();
        assert!(w > 0 && w < 100, "the line does not fit: {w}");
        (e.scroll_col..=e.scroll_col + w).contains(&e.cursor_col)
    };
    e.toggle_wrap();
    assert!(e.wrap_enabled());
    e.cursor_col = 300;
    e.toggle_wrap();
    assert!(!e.wrap_enabled());
    assert!(shown(&e), "scrolled to {}", e.scroll_col);

    e.scroll_col = 0;
    e.set_wrap_default(crate::prefs::WordWrap::On);
    e.set_wrap_default(crate::prefs::WordWrap::Off);
    assert!(shown(&e), "scrolled to {}", e.scroll_col);
}

/// #3314, #3315: a line-ending switch is an undo step of its own, and going
/// back to the saved text and line ending, by undo or by hand, leaves the
/// file unmodified.
#[test]
fn a_line_ending_switch_undoes_and_clears_the_unsaved_mark() {
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("a.txt");
    std::fs::write(&f, "one\n").unwrap();
    let mut e = Editor::new();
    e.open(&f).unwrap();
    e.cursor_row = 0;
    e.cursor_col = 3;
    e.insert_str("!");
    e.save_to_disk().unwrap();

    e.set_line_ending(LineEnding::Crlf);
    assert!(e.dirty);
    assert!(e.undo());
    assert_eq!((e.eol, e.dirty), (LineEnding::Lf, false));
    assert_eq!(e.lines, ["one!"], "the text before it stays");
    assert!(e.redo());
    assert_eq!((e.eol, e.dirty), (LineEnding::Crlf, true));

    // By hand instead, and past an undo and redo of the text (#3315).
    assert!(e.undo() && e.undo());
    assert_eq!(e.lines, ["one"]);
    assert!(e.redo() && e.redo());
    e.set_line_ending(LineEnding::Lf);
    assert!(!e.dirty, "as saved again");
    e.insert_str("?");
    e.set_line_ending(LineEnding::Crlf);
    e.set_line_ending(LineEnding::Lf);
    assert!(e.dirty, "the text still differs");

    // Undone after a save, the switch is a change to save again, and holds
    // when the file's own line ending is worked out anew.
    e.set_line_ending(LineEnding::Crlf);
    e.save_to_disk().unwrap();
    assert!(e.undo());
    assert_eq!((e.eol, e.dirty), (LineEnding::Lf, true));
    e.refresh_editorconfig();
    assert_eq!(e.eol, LineEnding::Lf);
    e.save_to_disk().unwrap();
    assert_eq!(std::fs::read(&f).unwrap(), b"one!?\n");
}

/// #3316: a side-by-side diff names the side with no newline at its end,
/// where the two last lines read the same, and neither when both lack one.
#[test]
fn a_diff_says_which_side_has_no_final_newline() {
    let theme = crate::theme::Theme::BLACK;
    let screen = |left: &str, right: &str| {
        let lines = |t: &str| t.lines().map(str::to_string).collect::<Vec<_>>();
        let mut d = crate::widgets::diff::DiffData::build_with_byte_check(
            PathBuf::from("l"),
            PathBuf::from("r"),
            lines(left),
            lines(right),
            Some(left),
            Some(right),
        );
        let area = Rect::new(0, 0, 120, 8);
        let mut buf = Buffer::empty(area);
        render_diff(&mut d, area, &mut buf, theme.editor_bg(), theme, None);
        (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
    };
    const NOTE: &str = "no newline at end of file";
    let rows = screen("a\nend\n", "a\nend");
    let row = rows.iter().find(|r| r.contains(NOTE)).expect("marked");
    assert_eq!(row.matches(NOTE).count(), 1);
    assert!(row.find(NOTE).unwrap() > row.rfind("end \u{2205}").unwrap());
    let half: String = row.chars().take(60).collect();
    assert!(!half.contains(NOTE), "the right side: {row}");
    let long = "x".repeat(200);
    let rows = screen(&long, &format!("{long}\n"));
    assert!(rows.iter().any(|r| r.contains(NOTE)), "{rows:?}");
    assert!(!screen("a\nb", "a\nc").concat().contains(NOTE));
}

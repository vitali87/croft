//! The Source Control panel's own tests, moved out of source_control.rs (#2062).

use super::*;

fn buffer_to_string(buf: &Buffer) -> String {
    let mut out = String::new();
    for y in buf.area.y..buf.area.y + buf.area.height {
        for x in buf.area.x..buf.area.x + buf.area.width {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

fn dummy_status_with_branch(name: &str) -> GitStatus {
    GitStatus {
        in_repo: true,
        branch: Some(name.to_string()),
        detached_hash: None,
        ahead: 0,
        behind: 0,
        head_oid: None,
        ignored: std::sync::Arc::default(),
        decorations: std::sync::Arc::default(),
        dirty: false,
        repo_root: None,
        changed_count: 0,
        prepared_message: None,
        operation: None,
        rebasing_branch: None,
        upstream: None,
    }
}

fn merging(message: Option<&str>) -> GitStatus {
    GitStatus {
        prepared_message: message.map(String::from),
        ..dummy_status_with_branch("main")
    }
}

fn change(path: &str, kind: ChangeKind) -> ChangeEntry {
    ChangeEntry {
        path: path.into(),
        kind,
        ..Default::default()
    }
}

fn render_panel(p: &mut SourceControlPanel, cx: &ViewCx, width: u16, height: u16) -> Buffer {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    p.draw(cx, area, &mut buf);
    buf
}

fn render_rows(p: &mut SourceControlPanel, cx: &ViewCx) -> Vec<String> {
    render_rows_in(p, cx, 30)
}

fn render_rows_in(p: &mut SourceControlPanel, cx: &ViewCx, height: u16) -> Vec<String> {
    let buf = render_panel(p, cx, 40, height);
    (0..height)
        .map(|y| (0..40).map(|x| buf[(x, y)].symbol()).collect())
        .collect()
}

fn find_row_y(buf: &Buffer, pred: impl Fn(&str) -> bool) -> u16 {
    (buf.area.y..buf.area.bottom())
        .find(|&y| {
            let row: String = (buf.area.x..buf.area.right())
                .map(|x| buf[(x, y)].symbol())
                .collect();
            pred(&row)
        })
        .expect("matching row must render")
}

fn long_message_panel(lines: usize) -> SourceControlPanel {
    let mut p = SourceControlPanel::new();
    p.set_status(dummy_status_with_branch("main"), Vec::new());
    let text: Vec<String> = (1..=lines).map(|n| format!("line{n}")).collect();
    p.insert_str(&text.join("\n"));
    p
}

/// A change row too long for the panel ends in `…` and reports its full path
/// for the hover popup; a row that fits does neither.
#[test]
fn a_clipped_change_row_ends_in_an_ellipsis_and_reports_its_path() {
    let mut p = SourceControlPanel::new();
    let long = "docs/architecture/a_really_long_file_name_that_cannot_fit.md";
    p.set_status(
        dummy_status_with_branch("main"),
        vec![
            change(long, ChangeKind::Modified),
            change("b.py", ChangeKind::Modified),
        ],
    );
    let buf = render_panel(&mut p, &ViewCx::default(), 40, 30);
    let y_long = find_row_y(&buf, |r| r.contains('\u{2026}'));
    let y_short = find_row_y(&buf, |r| r.contains("b.py"));
    assert_eq!(p.clipped_path_at_y(y_long).as_deref(), Some(long));
    assert_eq!(p.clipped_path_at_y(y_short), None);
}

/// #1241: commit-message editing appends chars, handles backspace (including
/// no-op at start) and forward delete, and normalizes pasted CRLF/CR to LF.
#[test]
fn commit_message_insert_delete_and_paste_normalization() {
    let mut p = SourceControlPanel::new();
    p.backspace();
    assert_eq!((p.message.as_str(), p.message_cursor), ("", 0));

    p.insert_char('h');
    p.insert_char('i');
    assert_eq!((p.message.as_str(), p.message_cursor), ("hi", 2));

    let mut p = SourceControlPanel::new();
    p.insert_str("abc");
    p.backspace();
    assert_eq!((p.message.as_str(), p.message_cursor), ("ab", 2));

    let mut p = SourceControlPanel::new();
    p.insert_str("abc");
    p.home();
    p.delete_char();
    assert_eq!((p.message.as_str(), p.message_cursor), ("bc", 0));

    let mut p = SourceControlPanel::new();
    p.insert_str("a\r\n\r\nb\rc\nd");
    assert_eq!(p.message, "a\n\nb\nc\nd");
    assert_eq!(p.message_cursor, p.message.chars().count());
}

/// #1334: Home/End move within the caret's line (including on an empty line
/// and on single-line messages), whole-message moves jump to ends, and
/// Up/Down navigate across lines clamping the column and stopping at bounds.
#[test]
fn commit_message_cursor_navigation_single_and_multiline() {
    let mut p = SourceControlPanel::new();
    p.insert_str("one line");
    p.home();
    assert_eq!(p.message_cursor, 0);
    p.end();
    assert_eq!(p.message_cursor, 8);

    let mut p = SourceControlPanel::new();
    p.insert_str("Add rounding\n\nRounds to cents.\nFixes 42");
    assert!(p.move_cursor_up());
    p.home();
    p.insert_char('[');
    p.end();
    p.insert_char(']');
    assert_eq!(p.message, "Add rounding\n\n[Rounds to cents.]\nFixes 42");

    // Empty line between subject and body: Home and End both stay on it.
    let mut p = SourceControlPanel::new();
    p.insert_str("a\n\nbody");
    assert!(p.move_cursor_up());
    p.end();
    assert_eq!(p.message_cursor, 2);
    p.home();
    assert_eq!(p.message_cursor, 2);

    // Whole-message start/end still reach index 0 and the end from any line.
    let mut p = SourceControlPanel::new();
    p.insert_str("subject\n\nbody\nlast");
    assert!(p.move_cursor_up());
    p.message_start();
    assert_eq!(p.message_cursor, 0);
    assert!(p.move_cursor_down());
    p.message_end();
    assert_eq!(p.message_cursor, p.message.chars().count());

    // Up/Down clamp column to shorter lines and report false at first/last line.
    let mut p = SourceControlPanel::new();
    p.insert_str("abcdef\nxy\nlonger");
    assert!(p.move_cursor_up(), "from the last line up");
    assert_eq!(
        p.message_cursor,
        7 + 2,
        "column 6 clamps to the end of 'xy'"
    );
    assert!(p.move_cursor_up());
    assert_eq!(p.message_cursor, 2);
    assert!(!p.move_cursor_up(), "the first line has nothing above");
    assert!(p.move_cursor_down());
    assert!(p.move_cursor_down());
    assert_eq!(p.message_cursor, 10 + 2);
    assert!(!p.move_cursor_down(), "the last line has nothing below");
}

/// #1282, #1336: prepared merge/revert messages seed an empty box whole
/// (caret at end), stay idempotent across refreshes, clear when the
/// operation ends, and never overwrite user-typed text or edited seeds.
#[test]
fn prepared_message_seeds_empty_box_and_preserves_user_edits() {
    let mut p = SourceControlPanel::new();
    p.set_status(merging(None), Vec::new());
    assert_eq!(p.message, "");

    p.set_status(merging(Some("Merge branch 'other'")), Vec::new());
    assert_eq!(p.message, "Merge branch 'other'");
    assert_eq!(p.message_cursor, p.message.chars().count());
    p.set_status(merging(None), Vec::new());
    assert_eq!(p.message, "", "the merge was committed or aborted");

    let prepared = "Revert \"x\"\n\nThis reverts commit abc.";
    p.set_status(merging(Some(prepared)), Vec::new());
    assert_eq!(p.message, prepared);
    assert_eq!(p.message_cursor, p.message.chars().count());
    p.set_status(merging(Some(prepared)), Vec::new());
    assert_eq!(p.message, prepared, "a refresh doesn't seed it twice");
    p.set_status(merging(None), Vec::new());
    assert_eq!(p.message, "", "the revert was committed or aborted");

    // Pre-existing user text survives during and after a merge.
    let mut p = SourceControlPanel::new();
    p.insert_str("my own words");
    p.set_status(merging(Some("Merge branch 'other'")), Vec::new());
    assert_eq!(p.message, "my own words");
    p.set_status(merging(None), Vec::new());
    assert_eq!(p.message, "my own words");

    // An edited single-line or multi-line seed becomes the user's text.
    let mut p = SourceControlPanel::new();
    p.set_status(merging(Some("Merge branch 'other'")), Vec::new());
    p.insert_str(" into main");
    p.set_status(merging(None), Vec::new());
    assert_eq!(p.message, "Merge branch 'other' into main");

    let mut p = SourceControlPanel::new();
    p.set_status(merging(Some(prepared)), Vec::new());
    p.insert_str(" It broke checkout.");
    p.set_status(merging(None), Vec::new());
    assert_eq!(
        p.message,
        "Revert \"x\"\n\nThis reverts commit abc. It broke checkout."
    );
}

/// #1620: commit templates re-seed after a commit, track repository/template
/// switches while untouched, never clobber user-typed or edited text, and
/// stay cleared when the user explicitly clears the box.
#[test]
fn commit_template_seeding_across_commits_repo_switches_and_clears() {
    let mut p = SourceControlPanel::new();
    p.set_status(merging(Some("PROJ-:\n\nWhy:")), Vec::new());
    assert_eq!(p.message, "PROJ-:\n\nWhy:");
    p.insert_str(" because");
    p.clear_after_commit();
    assert_eq!(p.message, "");
    p.set_status(merging(Some("PROJ-:\n\nWhy:")), Vec::new());
    assert_eq!(p.message, "PROJ-:\n\nWhy:", "seeded for the next commit");

    // Untouched seed follows repo switch; edited seed is kept.
    let mut p = SourceControlPanel::new();
    p.set_status(merging(Some("A-:")), Vec::new());
    p.set_status(merging(Some("B-:")), Vec::new());
    assert_eq!(p.message, "B-:");
    p.insert_str(" edited");
    p.set_status(merging(Some("A-:")), Vec::new());
    assert_eq!(p.message, "B-: edited");

    // Typed text survives template changes.
    let mut p = SourceControlPanel::new();
    p.insert_str("fix: my words");
    p.set_status(merging(Some("PROJ-:")), Vec::new());
    p.set_status(merging(Some("TEAM-:")), Vec::new());
    assert_eq!(p.message, "fix: my words");

    // Manually cleared seeds (template or merge) are not refilled on refresh.
    for seed in ["PROJ-:", "Merge branch 'other'"] {
        let mut p = SourceControlPanel::new();
        p.set_status(merging(Some(seed)), Vec::new());
        p.clear_message();
        p.set_status(merging(Some(seed)), Vec::new());
        assert_eq!(p.message, "", "cleared seed {seed:?} must stay empty");
    }
}

/// `wrap_feedback` splits long words, caps rows with an ellipsis, and handles
/// zero width/rows; `paragraph_line_count` counts exact-fit words once.
#[test]
fn feedback_and_paragraph_line_wrapping_edges() {
    assert_eq!(
        wrap_feedback("abcdefghij kl", 4, 4),
        ["abcd", "efgh", "ij", "kl"]
    );
    let rows = wrap_feedback(&"word ".repeat(40), 10, 2);
    assert_eq!(rows.len(), 2);
    assert!(
        rows[1].ends_with('…') && rows[1].chars().count() <= 10,
        "{rows:?}"
    );
    assert!(wrap_feedback("anything", 0, 3).is_empty());
    assert!(wrap_feedback("one two three four", 5, 0).is_empty());

    assert_eq!(empty_state::paragraph_line_count("abcdefghij", 5), 2);
    assert_eq!(empty_state::paragraph_line_count("ab abcdefghij", 5), 3);
    assert_eq!(empty_state::paragraph_line_count("abcdefghij x", 5), 3);
    assert_eq!(empty_state::paragraph_line_count("abcdefghijk", 5), 3);
}

/// #858: commit feedback never spills past the panel edge — success shows its
/// first line on one row without shifting the list, short errors render whole,
/// and long errors wrap cleanly inside the panel.
#[test]
fn commit_feedback_wraps_errors_clips_success_and_stays_inside_panel() {
    let draw_wide = |width: u16, feedback: &str, is_error: bool| -> (Buffer, Rect) {
        let mut p = SourceControlPanel::new();
        p.set_status(dummy_status_with_branch("main"), Vec::new());
        p.commit_feedback = Some(feedback.to_string());
        p.commit_feedback_is_error = is_error;
        let panel_area = Rect::new(0, 0, width, 30);
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, 30));
        p.draw(&ViewCx::default(), panel_area, &mut buf);
        (buf, panel_area)
    };
    let assert_no_spill = |buf: &Buffer, area: Rect| {
        for y in area.top()..area.bottom() {
            for x in area.right()..80 {
                let sym = buf[(x, y)].symbol();
                assert!(
                    sym == " " || sym.is_empty(),
                    "cell ({x}, {y}) past the panel carries {sym:?}"
                );
            }
        }
    };
    let panel_text = |buf: &Buffer, area: Rect| -> String {
        (area.top()..area.bottom())
            .map(|y| {
                (area.left()..area.right())
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    };

    // Multi-line success feedback shows only its first line and stays clipped.
    let (buf, area) = draw_wide(
        28,
        "[main 5a6cd5c] Add per-category report with a subject longer than the panel\n \
         3 files changed, 38 insertions(+)\n create mode 100644 report.py",
        false,
    );
    assert_no_spill(&buf, area);
    let text = panel_text(&buf, area);
    assert!(text.contains("[main 5a6cd5c] Add"), "{text:?}");
    assert!(
        !text.contains("changed") && !text.contains("create mode"),
        "only git's first line belongs in the panel: {text:?}"
    );

    // Short one-line success feedback keeps the change list at the same y.
    let list_top = |feedback: &str| {
        let mut p = SourceControlPanel::new();
        p.status.in_repo = true;
        p.commit_feedback = Some(feedback.to_string());
        render_panel(&mut p, &ViewCx::default(), 40, 24);
        p.last_list_area.y
    };
    assert_eq!(list_top("[main 548c72d] Merge"), list_top("x"));

    // Short error is drawn whole; long errors wrap without spilling past the panel.
    let (buf, area) = draw_wide(28, "Empty commit message", true);
    assert!(panel_text(&buf, area).contains("Empty commit message"));

    let (buf, area) = draw_wide(
        28,
        "error: pathspec 'a-very-long-file-name-that-runs-on.rs' did not match",
        true,
    );
    assert_no_spill(&buf, area);
    assert!(panel_text(&buf, area).contains("error: pathspec"));

    let msg = "Resolve 1 merge conflict (README.md) and stage it before committing";
    let (buf, area) = draw_wide(32, msg, true);
    assert_no_spill(&buf, area);
    let words: Vec<String> = (0..area.height)
        .flat_map(|y| {
            let row: String = (1..31).map(|x| buf[(x, y)].symbol()).collect();
            row.split_whitespace().map(String::from).collect::<Vec<_>>()
        })
        .collect();
    let joined = words.join(" ");
    assert!(
        joined.contains(msg),
        "the whole error is on screen: {joined}"
    );
}

/// Neither the commit placeholder nor a long typed message overflows past the
/// input box's right border, and long messages scroll horizontally to keep
/// the caret and tail visible.
#[test]
fn input_box_clips_placeholder_and_long_text_and_scrolls_horizontally() {
    let assert_row_clean = |buf: &Buffer, panel: Rect, row: u16, label: &str| {
        for x in panel.right()..buf.area.right() {
            let sym = buf[(x, row)].symbol();
            assert!(
                sym == " " || sym.is_empty(),
                "{label}: column {x} past right edge {} carries {sym:?}",
                panel.right()
            );
        }
    };

    let panel_area = Rect::new(0, 0, 28, 30);
    let buf_area = Rect::new(0, 0, 80, 30);

    let mut p = SourceControlPanel::new();
    p.set_status(dummy_status_with_branch("main"), Vec::new());
    let mut buf = Buffer::empty(buf_area);
    p.draw(&ViewCx::default(), panel_area, &mut buf);
    assert_row_clean(&buf, panel_area, p.last_input_area.y + 1, "placeholder");

    p.message = "this is a very long commit message that should not overflow the input box at all"
        .to_string();
    let mut buf = Buffer::empty(buf_area);
    p.draw(&ViewCx::default(), panel_area, &mut buf);
    assert_row_clean(&buf, panel_area, p.last_input_area.y + 1, "typed message");

    let mut p = SourceControlPanel::new();
    p.set_status(dummy_status_with_branch("main"), Vec::new());
    p.insert_str("/var/folders/8r/rz52gwd56wz0yw3sqc7xprgm0000gn/T/croft");
    let cx = ViewCx {
        focused: true,
        ..ViewCx::default()
    };
    let buf = render_panel(&mut p, &cx, 28, 30);
    assert!(
        p.cursor_screen_pos(cx.focused).is_some(),
        "the caret must stay visible when the message exceeds the box width"
    );
    let row = p.last_input_area.y + 1;
    let rendered: String = (p.last_input_area.x..p.last_input_area.right())
        .map(|x| buf[(x, row)].symbol())
        .collect();
    assert!(
        rendered.contains("croft"),
        "the box must scroll horizontally to reveal the tail; got {rendered:?}"
    );
}

/// `cursor_screen_pos` hides before first render, when unfocused, and outside
/// a repo; when focused in a repo it lands at the first inner text cell and
/// advances one column per inserted character.
#[test]
fn cursor_screen_pos_visibility_and_position() {
    let focused = ViewCx {
        focused: true,
        ..ViewCx::default()
    };

    let mut p = SourceControlPanel::new();
    p.status = dummy_status_with_branch("main");
    assert_eq!(
        p.cursor_screen_pos(true),
        None,
        "hidden before first render"
    );

    render_panel(&mut p, &ViewCx::default(), 40, 16);
    assert_eq!(p.cursor_screen_pos(false), None, "hidden when unfocused");

    let mut no_repo = SourceControlPanel::new();
    render_panel(&mut no_repo, &focused, 40, 30);
    assert_eq!(
        no_repo.cursor_screen_pos(true),
        None,
        "hidden in no-repo empty state"
    );

    render_panel(&mut p, &focused, 40, 16);
    let r = p.last_input_area;
    assert!(r.width >= 3 && r.height == 3, "input must be laid out");
    assert_eq!(
        p.cursor_screen_pos(true),
        Some((r.x + 2, r.y + 1)),
        "empty message caret sits at first inner text cell"
    );
    p.insert_str("fix");
    assert_eq!(
        p.cursor_screen_pos(true),
        Some((r.x + 2 + 3, r.y + 1)),
        "caret advances one cell per char"
    );
}

/// Single-line messages stay in a 3-row box alongside the Commit button;
/// multi-line messages grow per line, scroll past `MESSAGE_MAX_ROWS`, and
/// shrink in short panels to preserve room for the Commit button and list.
#[test]
fn multiline_message_box_grows_scrolls_and_preserves_button_and_list_room() {
    let focused = ViewCx {
        focused: true,
        ..ViewCx::default()
    };

    // Compact 16-row panel still paints 3-row input and Commit button.
    let mut p = SourceControlPanel::new();
    p.set_status(dummy_status_with_branch("main"), Vec::new());
    render_panel(&mut p, &focused, 40, 16);
    assert_eq!(p.last_input_area.height, 3);
    assert!(p.last_input_area.width >= 20);
    assert!(p.last_button_area.height > 0);

    // One-line typed message keeps the 3-row box.
    p.insert_str("just a subject");
    render_rows(&mut p, &ViewCx::default());
    assert_eq!(p.last_input_area.height, 3);

    // Three-line message grows to 5 rows and places caret on line 3.
    let mut p = SourceControlPanel::new();
    p.set_status(dummy_status_with_branch("main"), Vec::new());
    p.insert_str("subject\n\nbody");
    let rows = render_rows(&mut p, &focused);
    let input = p.last_input_area;
    assert_eq!(input.height, 5, "three lines plus the border");
    assert!(
        rows[(input.y + 1) as usize].contains("subject"),
        "{rows:#?}"
    );
    assert!(
        !rows[(input.y + 2) as usize].contains("body")
            && !rows[(input.y + 2) as usize].contains("subject")
    );
    assert!(rows[(input.y + 3) as usize].contains("body"), "{rows:#?}");
    assert_eq!(
        p.cursor_screen_pos(true),
        Some((input.x + 2 + 4, input.y + 3))
    );

    // Past MESSAGE_MAX_ROWS the box caps and scrolls to keep the caret visible.
    let mut p = long_message_panel(12);
    let rows = render_rows(&mut p, &focused);
    let input = p.last_input_area;
    assert_eq!(input.height, 2 + MESSAGE_MAX_ROWS as u16);
    let last = &rows[(input.y + input.height - 2) as usize];
    assert!(last.contains("line12"), "{rows:#?}");
    assert!(!rows.iter().any(|r| r.contains("line1 ")), "{rows:#?}");
    assert_eq!(
        p.cursor_screen_pos(true).unwrap().1,
        input.y + input.height - 2
    );

    // Short panel shrinks the input so Commit button stays visible below it.
    let mut p = long_message_panel(5);
    let rows = render_rows_in(&mut p, &focused, 16);
    let button = p.last_button_area;
    assert_eq!(button.height, 3, "{rows:#?}");
    assert!(button.y + button.height <= 16, "{button:?}");
    assert!(
        rows[(button.y + 1) as usize].contains("Commit"),
        "{rows:#?}"
    );
    assert!(p.last_input_area.y + p.last_input_area.height < button.y);
    let (_, caret_y) = p.cursor_screen_pos(true).unwrap();
    assert!(rows[caret_y as usize].contains("line5"), "{rows:#?}");

    // Medium panel still leaves rows for the change list.
    let mut p = long_message_panel(6);
    let rows = render_rows_in(&mut p, &focused, 20);
    assert!(
        p.last_list_area.height >= 2,
        "{:?} {rows:#?}",
        p.last_list_area
    );
    assert!(p.last_list_area.y + p.last_list_area.height <= 20);
}

/// Header paints `SOURCE CONTROL` on the first inner row (not the outer
/// border), shows the cyan `U+EA68` branch codicon on boxed themes, renders
/// and hit-tests the refresh pill only inside a repo, and keeps pills clear
/// of long translated titles.
#[test]
fn header_row_title_branch_glyph_and_refresh_pill() {
    let cx = ViewCx {
        theme: crate::theme::Theme::BLACK,
        ..ViewCx::default()
    };
    let mut p = SourceControlPanel::new();
    p.set_status(dummy_status_with_branch("main"), Vec::new());
    let buf = render_panel(&mut p, &cx, 60, 20);
    let dump = buffer_to_string(&buf);
    assert!(
        dump.lines().nth(1).unwrap().contains("SOURCE CONTROL"),
        "first inner row must carry SOURCE CONTROL"
    );
    assert!(
        !dump.lines().next().unwrap().contains("SOURCE CONTROL"),
        "outer border must not carry the title chip"
    );

    // Branch row carries cod-source-control (U+EA68) in cyan, never U+EB14/U+EA84.
    let inner = p.last_inner;
    let branch_y = inner.y + 2;
    let glyph_x = (inner.x..inner.right())
        .find(|&x| buf[(x, branch_y)].symbol() == "\u{ea68}")
        .expect("branch row must carry U+EA68");
    assert_eq!(
        buf[(glyph_x, branch_y)].style().fg,
        Some(cx.theme.ui(Color::Rgb(0x88, 0xc0, 0xd0)))
    );
    for x in inner.x..inner.right() {
        let s = buf[(x, branch_y)].symbol();
        assert_ne!(s, "\u{eb14}", "must not carry cod-link-external");
        assert_ne!(s, "\u{ea84}", "must not carry cod-github");
    }

    // Refresh pill renders and hit-tests inside a repo, absent outside a repo.
    let btn = p.header_refresh_btn;
    assert!(btn.width > 0, "refresh pill must render inside a repo");
    let header_row: String = (0..60)
        .map(|x| buf[(x, btn.y)].symbol().chars().next().unwrap_or(' '))
        .collect();
    assert!(header_row.contains(crate::widgets::header_pill::REFRESH_GLYPH));
    assert!(p.click_header_refresh(btn.x, btn.y));
    assert!(!p.click_header_refresh(btn.x.saturating_sub(2), btn.y));

    let mut no_repo = SourceControlPanel::new();
    render_panel(&mut no_repo, &ViewCx::default(), 40, 24);
    assert_eq!(no_repo.header_refresh_btn.width, 0);

    // Translated title is never overlapped by header pills across widths.
    let title = "QUELLCODEVERWALTUNG";
    for width in 21..40u16 {
        let mut p = SourceControlPanel::new();
        p.status.in_repo = true;
        let area = Rect::new(0, 0, width, 24);
        let mut buf = Buffer::empty(area);
        crate::i18n::with_test_catalog(&format!(r#"{{"SOURCE CONTROL": "{title}"}}"#), || {
            p.draw(&ViewCx::default(), area, &mut buf);
        });
        let inner = p.last_inner;
        let header: String = (inner.x..inner.right())
            .map(|x| buf[(x, inner.y)].symbol())
            .collect();
        assert!(
            header.contains(title),
            "width {width}: header pills painted over the title: {header:?}"
        );
        for pill in [p.header_refresh_btn, p.header_more_btn] {
            assert!(
                pill.width == 0 || pill.x > inner.x + title.len() as u16,
                "width {width}: pill {pill:?} overlaps the title"
            );
        }
    }
}

/// On boxed themes the Commit button is a 3-row rounded-corner block paired
/// with a separate split-caret target 1 cell to its right with distinct
/// click hit-testing.
#[test]
fn commit_button_layout_rounded_corners_and_split_caret() {
    let cx = ViewCx {
        theme: crate::theme::Theme::BLACK,
        ..ViewCx::default()
    };
    let mut p = SourceControlPanel::new();
    p.set_status(dummy_status_with_branch("main"), Vec::new());
    let buf = render_panel(&mut p, &cx, 60, 20);
    let b = p.last_button_area;
    assert_eq!(b.height, 3, "Commit button must be 3 rows tall");
    assert!(b.width >= 20, "Commit button must be near-full-width");

    assert_eq!(buf[(b.x, b.y)].symbol(), "╭");
    assert_eq!(buf[(b.right() - 1, b.y)].symbol(), "╮");
    assert_eq!(buf[(b.x, b.bottom() - 1)].symbol(), "╰");
    assert_eq!(buf[(b.right() - 1, b.bottom() - 1)].symbol(), "╯");

    let c = p.last_commit_caret_area;
    assert!(c.width > 0, "split caret must paint alongside Commit");
    assert_eq!(c.x, b.x + b.width + 1, "1-cell gap before split caret");
    let caret_mid = (c.x + c.width / 2, c.y + 1);
    assert!(!p.click_button(caret_mid.0, caret_mid.1));
    assert!(p.click_commit_caret(caret_mid.0, caret_mid.1));
}

/// `CommitMenuItem` labels inline the default branch where needed and every
/// item maps to its verified Nerd Fonts codicon glyph.
#[test]
fn commit_menu_items_labels_and_codicons() {
    for (item, branch, label, icon) in [
        (
            CommitMenuItem::CommitAndPush,
            "anything",
            "Commit & Push",
            '\u{eac3}',
        ),
        (CommitMenuItem::Push, "anything", "Push", '\u{eaa1}'),
        (
            CommitMenuItem::ViewStagedDiff,
            "anything",
            "View Staged Changes",
            '\u{eae1}',
        ),
        (
            CommitMenuItem::ViewPreviousCommitDiff,
            "anything",
            "View Changes vs previous",
            '\u{eafd}',
        ),
        (
            CommitMenuItem::ViewDefaultBranchDiff,
            "trunk",
            "View Changes vs trunk",
            '\u{eafd}',
        ),
    ] {
        assert_eq!(item.label(branch), label);
        assert_eq!(item.icon(), icon);
    }
}

/// Croft Loch renders the commit box as a raised hairline well (rim at rest,
/// accent when focused, no line-box glyphs) and fits "Message" plus the
/// longest whole key hint across every sidebar width.
#[test]
fn croft_loch_commit_field_and_placeholder_tiers() {
    let t = crate::theme::tones(crate::theme::Theme::LOCH).unwrap();
    let mut cx = ViewCx {
        theme: crate::theme::Theme::LOCH,
        ..ViewCx::default()
    };
    let mut p = SourceControlPanel::new();
    p.set_status(dummy_status_with_branch("main"), Vec::new());
    let buf = render_panel(&mut p, &cx, 40, 30);
    let r = p.last_input_area;
    assert_eq!(r.height, 3);
    assert_eq!(buf[(r.x + 3, r.y)].symbol(), "\u{2581}", "top edge");
    assert_eq!(buf[(r.x + 3, r.y)].fg, t.rim(), "the rim at rest");
    assert_eq!(buf[(r.x, r.y + 1)].symbol(), "\u{2595}", "left edge");
    assert_eq!(buf[(r.right() - 1, r.y + 1)].symbol(), "\u{258f}");
    assert_eq!(buf[(r.x + 3, r.bottom() - 1)].symbol(), "\u{2594}");
    assert_eq!(buf[(r.x + 3, r.y + 1)].bg, t.raised(), "a raised well");
    let row: String = (r.x..r.right())
        .map(|x| buf[(x, r.y + 1)].symbol())
        .collect();
    assert!(
        row.contains("Message") && row.contains("\u{23ce} commit"),
        "{row:?}"
    );
    assert_eq!(buf[(r.x + 2, r.y + 1)].fg, t.muted());
    let hint_x = r.x + row.chars().position(|c| c == '\u{23ce}').unwrap() as u16;
    assert_eq!(buf[(hint_x, r.y + 1)].fg, t.faint(), "the hint is faint");
    for y in r.top()..r.bottom() {
        for x in r.left()..r.right() {
            assert!(
                !"\u{256d}\u{256e}\u{2570}\u{256f}\u{2500}\u{2502}".contains(buf[(x, y)].symbol()),
                "a line-box glyph at ({x},{y})"
            );
        }
    }
    cx.focused = true;
    let buf = render_panel(&mut p, &cx, 40, 30);
    assert_eq!(buf[(r.x + 3, r.y)].fg, t.accent(), "the accent with focus");
    assert_eq!(p.cursor_screen_pos(true), Some((r.x + 2, r.y + 1)));

    // Width sweep: every placeholder tier renders whole with a 3-cell gap.
    let hints = [
        "\u{23ce} commit \u{b7} \u{21e7}\u{23ce} newline",
        "\u{23ce} commit",
    ];
    let mut seen = [false; 3];
    let unfocused = ViewCx {
        theme: crate::theme::Theme::LOCH,
        ..ViewCx::default()
    };
    for width in 16u16..=64 {
        let mut p = SourceControlPanel::new();
        p.set_status(dummy_status_with_branch("main"), Vec::new());
        let buf = render_panel(&mut p, &unfocused, width, 30);
        let r = p.last_input_area;
        let text: String = (r.x + 2..r.right() - 2)
            .map(|x| buf[(x, r.y + 1)].symbol())
            .collect();
        let rest = text
            .strip_prefix("Message")
            .unwrap_or_else(|| panic!("\"Message\" whole at width {width}: {text:?}"));
        let hint = rest.trim_start();
        match hints.iter().position(|h| *h == hint) {
            Some(i) => {
                seen[i] = true;
                assert!(
                    rest.len() - hint.len() >= 3,
                    "hint stands clear at width {width}: {text:?}"
                );
            }
            None => {
                assert!(hint.is_empty(), "a cut hint at width {width}: {text:?}");
                seen[2] = true;
            }
        }
        if width == 30 {
            assert!(text.contains("\u{23ce} commit"), "30-col sidebar: {text:?}");
        }
    }
    assert!(seen.iter().all(|s| *s), "every tier is exercised: {seen:?}");
}

/// Croft Loch draws both the split Commit button (on chrome) and the empty-state
/// Initialize Repository button (on the raised card) as one-row half-block-capped
/// teal pills whose face lifts on hover while keeping the 3-row click targets.
#[test]
fn croft_loch_split_commit_and_initialize_pills() {
    let t = crate::theme::tones(crate::theme::Theme::LOCH).unwrap();
    let teal = crate::gradient::rgb_color(crate::gradient::PRIMARY_BTN_BG);

    let mut cx = ViewCx {
        theme: crate::theme::Theme::LOCH,
        ..ViewCx::default()
    };
    let mut p = SourceControlPanel::new();
    p.set_status(dummy_status_with_branch("main"), Vec::new());
    let buf = render_panel(&mut p, &cx, 40, 30);
    let (m, c) = (p.last_button_area, p.last_commit_caret_area);
    assert_eq!((m.height, c.x), (3, m.x + m.width + 1));
    let face_y = m.y + 1;
    for y in [m.y, m.bottom() - 1] {
        for x in m.x..c.right() {
            assert_eq!(buf[(x, y)].symbol(), " ");
            assert_eq!(buf[(x, y)].bg, t.chrome());
        }
    }
    assert_eq!(
        (
            buf[(m.x, face_y)].symbol(),
            buf[(m.x, face_y)].fg,
            buf[(m.x, face_y)].bg
        ),
        ("\u{2590}", teal, t.chrome())
    );
    assert_eq!(
        (
            buf[(c.right() - 1, face_y)].symbol(),
            buf[(c.right() - 1, face_y)].fg,
            buf[(c.right() - 1, face_y)].bg
        ),
        ("\u{258c}", teal, t.chrome())
    );
    for x in m.x + 1..c.right() - 1 {
        assert_eq!(buf[(x, face_y)].bg, teal, "face at {x}");
    }
    assert_eq!(buf[(m.right(), face_y)].symbol(), "\u{258f}");
    assert_ne!(buf[(m.right(), face_y)].fg, teal, "darker seam");
    let label: String = (m.x..m.right())
        .map(|x| buf[(x, face_y)].symbol())
        .collect();
    assert!(label.contains("Commit"), "{label:?}");
    assert_eq!(
        buf[(c.x, face_y)].symbol(),
        crate::widgets::surface::CHEVRON_UNFOLDED.to_string()
    );

    cx.pointer = Some((m.x + 1, m.y));
    let buf = render_panel(&mut p, &cx, 40, 30);
    assert_ne!(buf[(m.x + 1, face_y)].bg, teal, "hovered half lifts");
    assert_eq!(buf[(c.x + 1, face_y)].bg, teal, "other half stays");
    assert_eq!(buf[(m.x + 1, m.y)].bg, t.chrome(), "only face lifts");

    cx.pointer = Some((c.x + 1, c.bottom() - 1));
    let buf = render_panel(&mut p, &cx, 40, 30);
    assert_eq!(buf[(m.x + 1, face_y)].bg, teal);
    assert_ne!(buf[(c.x, face_y)].bg, teal, "caret half lifts");
    assert_eq!(buf[(m.right(), face_y)].bg, buf[(c.x, face_y)].bg);

    // Empty-state Initialize Repository pill on the raised card.
    cx.pointer = None;
    let mut init = SourceControlPanel::new();
    let buf = render_panel(&mut init, &cx, 40, 40);
    let b = init.last_init_repo_button_area;
    assert_eq!(b.height, 3);
    let face_y = b.y + 1;
    assert_eq!(buf[(b.x, face_y)].symbol(), "\u{2590}");
    assert_eq!(buf[(b.x, face_y)].bg, t.raised());
    assert_eq!(buf[(b.right() - 1, face_y)].symbol(), "\u{258c}");
    assert_eq!(buf[(b.x + 1, face_y)].bg, teal);
    let label: String = (b.x..b.right())
        .map(|x| buf[(x, face_y)].symbol())
        .collect();
    assert!(label.contains("Initialize"), "{label:?}");
    for y in [b.y, b.bottom() - 1] {
        for x in b.x..b.right() {
            assert_eq!(buf[(x, y)].symbol(), " ");
            assert_eq!(buf[(x, y)].bg, t.raised());
        }
    }
    assert!(init.click_init_repo_button(b.x, b.y));
    cx.pointer = Some((b.x + 2, b.bottom() - 1));
    let buf = render_panel(&mut init, &cx, 40, 40);
    assert_ne!(buf[(b.x + 1, face_y)].bg, teal, "face lifts on hover");
    assert_eq!(buf[(b.x + 1, b.y)].bg, t.raised(), "only the face lifts");
}

/// Croft Loch renders change rows filename-first with muted parent folder,
/// accent bar and band on selection, a hairline above the list, muted branch
/// glyph, and repository rows staying on the sidebar chrome.
#[test]
fn croft_loch_change_list_and_repository_rows() {
    use crate::widgets::surface::ROW_BAR;

    let t = crate::theme::tones(crate::theme::Theme::LOCH).unwrap();
    let cx = ViewCx {
        theme: crate::theme::Theme::LOCH,
        focused: true,
        ..ViewCx::default()
    };
    let mut p = SourceControlPanel::new();
    p.set_status(
        dummy_status_with_branch("main"),
        vec![
            change("src/deep/a.py", ChangeKind::Modified),
            change("b.py", ChangeKind::Modified),
        ],
    );
    assert!(p.focus_list());
    let buf = render_panel(&mut p, &cx, 40, 30);
    let rows: Vec<String> = (0..30)
        .map(|y| (0..40).map(|x| buf[(x, y)].symbol()).collect())
        .collect();
    let y = rows
        .iter()
        .position(|r| r.contains("a.py src/deep"))
        .expect("the name, then its folder") as u16;
    let byte_x = rows[y as usize].find("a.py").unwrap();
    let x = rows[y as usize][..byte_x].chars().count() as u16;
    assert_eq!(buf[(x, y)].fg, t.text());
    assert_eq!(buf[(x + 5, y)].fg, t.muted(), "the folder is muted");

    let selected = p.selected_change.expect("a row is selected");
    let sel_y = rows
        .iter()
        .position(|r| r.contains(if selected == 0 { "a.py" } else { "b.py" }))
        .unwrap() as u16;
    assert_eq!(buf[(0, sel_y)].symbol(), ROW_BAR);
    assert_eq!(buf[(3, sel_y)].bg, t.band_on(t.chrome));

    let list = p.last_list_area;
    assert_eq!(buf[(list.x + 2, list.y - 1)].symbol(), "\u{2581}");
    assert_eq!(buf[(list.x + 2, list.y - 1)].fg, t.hairline());

    let branch_y = p.last_inner.y + 2;
    let glyph = (0..40)
        .find(|&x| buf[(x, branch_y)].symbol() == "\u{ea68}")
        .unwrap();
    assert_eq!(buf[(glyph, branch_y)].fg, t.muted(), "a muted branch glyph");

    // REPOSITORIES rows stay on the chrome background.
    let mut repos = SourceControlPanel::new();
    repos.status = dummy_status_with_branch("trunk");
    repos.repositories = ["gitb", "gitc"]
        .iter()
        .enumerate()
        .map(|(i, label)| RepoRow {
            label: String::from(*label),
            branch: Some(String::from("trunk")),
            changes: 0,
            active: i == 0,
            workspace_root: std::path::PathBuf::from(format!("/w/{label}")),
        })
        .collect();
    let area = Rect::new(0, 0, 34, 20);
    let mut buf = Buffer::empty(area);
    buf.set_style(area, Style::default().bg(t.chrome()));
    repos.draw(
        &ViewCx {
            theme: crate::theme::Theme::LOCH,
            ..ViewCx::default()
        },
        area,
        &mut buf,
    );
    let rect = repos.repo_row_areas[1].0;
    for x in rect.left()..rect.right() {
        assert_eq!(buf[(x, rect.y)].bg, t.chrome(), "({x},{})", rect.y);
    }
    let active = repos.repo_row_areas[0].0;
    assert_eq!(buf[(active.x + 2, active.y)].fg, t.text());
}

/// Outside a git repo the panel hides input/button/list, renders the
/// empty-state card with `●` illustration (never `U+EAA1`), word-wraps its
/// description and keeps a visible Initialize label at narrow widths, and
/// hit-tests clicks strictly inside the Initialize button rect.
#[test]
fn empty_state_card_layout_wrapping_illustration_and_init_hit_test() {
    let mut p = SourceControlPanel::new();
    let buf = render_panel(&mut p, &ViewCx::default(), 60, 30);
    assert_eq!(p.last_input_area, Rect::default());
    assert_eq!(p.last_button_area, Rect::default());
    assert_eq!(p.last_list_area, Rect::default());

    let dump = buffer_to_string(&buf);
    for expected in [
        "No repository detected",
        "Initialize Repository",
        "Open a folder under Git",
        "tracking changes",
    ] {
        assert!(dump.contains(expected), "missing {expected:?}:\n{dump}");
    }
    assert!(!dump.contains("Open Folder") && !dump.contains("Learn more about Git"));
    assert!(
        !dump.contains('\u{eaa1}'),
        "must not carry U+EAA1 (cod-arrow-up)"
    );
    assert!(
        dump.contains('\u{25cf}'),
        "rich illustration paints ● nodes"
    );

    let btn = p.last_init_repo_button_area;
    assert!(btn.width > 0 && btn.height > 0);
    assert!(p.click_init_repo_button(btn.x + btn.width / 2, btn.y + 1));
    assert!(!p.click_init_repo_button(btn.right(), btn.y + 1));
    assert!(!p.click_init_repo_button(btn.x + 1, btn.bottom()));

    // Narrow 30x40 panel: button keeps an alphabetic label and description wraps whole words.
    let mut narrow = SourceControlPanel::new();
    let buf = render_panel(&mut narrow, &ViewCx::default(), 30, 40);
    let btn = narrow.last_init_repo_button_area;
    assert!(btn.width > 0 && btn.height > 0);
    let label_y = btn.y + btn.height / 2;
    let row: String = (btn.x..btn.right())
        .map(|x| buf[(x, label_y)].symbol())
        .collect();
    assert!(
        row.trim().chars().any(|c| c.is_alphabetic()),
        "narrow init button must carry a visible label, got {row:?}"
    );
    let dump = buffer_to_string(&buf);
    assert!(
        !dump.contains("Open a folder under G\n") && !dump.contains("repository to start t\n"),
        "description must not hard-truncate mid-word:\n{dump}"
    );
}

/// #1227: when subfolder repos exist above a non-repo workspace, the empty
/// state lists one Open button per repo instead of Initialize, clears stale
/// buttons once `nested_repos` empties, and never shows them inside a repo.
#[test]
fn empty_state_subfolder_repos_offer_open_buttons_instead_of_initialize() {
    let mut p = SourceControlPanel::new();
    p.nested_repos = vec![(String::from("sub/"), std::path::PathBuf::from("/w/sub"))];
    let buf = render_panel(&mut p, &ViewCx::default(), 60, 30);
    let dump = buffer_to_string(&buf);
    assert!(dump.contains("Repositories found in subfolders"), "{dump}");
    assert!(dump.contains("Open sub/"), "{dump}");
    assert!(!dump.contains("Initialize") && !dump.contains("No repository detected"));
    assert_eq!(p.last_init_repo_button_area, Rect::default());
    assert_eq!(p.nested_repo_button_areas.len(), 1);
    let (btn, _) = p.nested_repo_button_areas[0].clone();
    assert_eq!(
        p.click_nested_repo(btn.x + 1, btn.y + 1),
        Some(std::path::PathBuf::from("/w/sub"))
    );
    assert_eq!(p.click_nested_repo(btn.x + 1, btn.y + btn.height), None);

    // Multiple subfolder repos each get their own Open button.
    p.nested_repos = vec![
        (String::from("api/"), std::path::PathBuf::from("/w/api")),
        (String::from("web/"), std::path::PathBuf::from("/w/web")),
    ];
    let buf = render_panel(&mut p, &ViewCx::default(), 60, 40);
    let dump = buffer_to_string(&buf);
    assert!(dump.contains("Open api/") && dump.contains("Open web/"));
    let paths: Vec<_> = p
        .nested_repo_button_areas
        .iter()
        .map(|(_, path)| path.clone())
        .collect();
    assert_eq!(
        paths,
        [
            std::path::PathBuf::from("/w/api"),
            std::path::PathBuf::from("/w/web")
        ]
    );

    // Clearing nested_repos restores Initialize and clears stale hit rects.
    p.nested_repos.clear();
    render_panel(&mut p, &ViewCx::default(), 60, 30);
    assert!(p.last_init_repo_button_area.width > 0);
    assert!(p.nested_repo_button_areas.is_empty());
    assert_eq!(p.click_nested_repo(btn.x + 1, btn.y + 1), None);

    // Inside a repo, subfolder open buttons never render.
    let mut in_repo = SourceControlPanel::new();
    in_repo.status = GitStatus {
        in_repo: true,
        ..GitStatus::default()
    };
    in_repo.nested_repos = vec![(String::from("sub/"), std::path::PathBuf::from("/w/sub"))];
    let buf = render_panel(&mut in_repo, &ViewCx::default(), 60, 30);
    assert!(in_repo.nested_repo_button_areas.is_empty());
    assert!(!buffer_to_string(&buf).contains("Open sub/"));
}

/// `changes_count` tracks total entries, `list_layout` orders Conflicts →
/// Staged → Changes → Untracked, and section headers render count pill,
/// chevron, and green `+N` / red `-M` diffstat totals.
#[test]
fn change_list_section_ordering_headers_and_diffstats() {
    let mut p = SourceControlPanel::new();
    assert_eq!(p.changes_count(), 0);
    p.entries = vec![
        change("u.txt", ChangeKind::Untracked),
        change("m.txt", ChangeKind::Modified),
        change("s.txt", ChangeKind::StagedAdded),
        change("c.txt", ChangeKind::Conflicted),
    ];
    assert_eq!(p.changes_count(), 4);
    let lines = p.list_layout();
    assert!(matches!(
        lines[0],
        ListLine::Header(ChangeSection::Conflicts)
    ));
    assert!(matches!(lines[2], ListLine::Header(ChangeSection::Staged)));
    assert!(matches!(lines[4], ListLine::Header(ChangeSection::Changes)));
    assert!(matches!(
        lines[6],
        ListLine::Header(ChangeSection::Untracked)
    ));

    let mut p = SourceControlPanel::new();
    p.set_status(
        dummy_status_with_branch("main"),
        vec![
            ChangeEntry {
                path: "a.py".into(),
                kind: ChangeKind::Modified,
                additions: 12,
                deletions: 3,
            },
            ChangeEntry {
                path: "b.py".into(),
                kind: ChangeKind::Modified,
                additions: 5,
                deletions: 7,
            },
            change("c.py", ChangeKind::Modified),
        ],
    );
    let buf = render_panel(&mut p, &ViewCx::default(), 60, 40);
    let dump = buffer_to_string(&buf);
    assert!(dump.contains("CHANGES"), "section header missing:\n{dump}");
    assert!(dump.contains('3'), "count badge 3 missing:\n{dump}");
    assert!(
        dump.contains('▾')
            || dump.contains('▿')
            || dump.contains(crate::widgets::surface::CHEVRON_UNFOLDED),
        "down chevron missing:\n{dump}"
    );
    assert!(dump.contains("+17") && dump.contains("-10"), "{dump}");

    let (mut plus_green, mut minus_red) = (false, false);
    for y in 0..40 {
        for x in 0..60 {
            let cell = &buf[(x, y)];
            let Some(Color::Rgb(r, g, b)) = cell.style().fg else {
                continue;
            };
            if cell.symbol() == "+" && g > r && g > b {
                plus_green = true;
            }
            if cell.symbol() == "-" && r > g && r > b {
                minus_red = true;
            }
        }
    }
    assert!(plus_green, "'+' glyph must be green");
    assert!(minus_red, "'-' glyph must be red");
}

/// Unselected change rows avoid the darker-than-panel tint, lift under the
/// pointer on Croft Dark, and gain a visible background highlight when clicked.
#[test]
fn change_row_tints_hover_lift_and_click_selection_highlight() {
    let mut p = SourceControlPanel::new();
    p.set_status(
        dummy_status_with_branch("main"),
        vec![
            change("a.py", ChangeKind::Modified),
            change("b.py", ChangeKind::Modified),
        ],
    );
    let buf = render_panel(&mut p, &ViewCx::default(), 60, 30);
    let bad = Color::Rgb(0x16, 0x1b, 0x25);
    for y in 0..30 {
        for x in 0..60 {
            assert_ne!(
                buf[(x, y)].style().bg,
                Some(bad),
                "no cell may carry darker-than-panel bg at ({x},{y})"
            );
        }
    }

    // Hovering an unselected row on DARK_BLUE lifts it.
    let mut cx = ViewCx {
        theme: crate::theme::Theme::DARK_BLUE,
        ..ViewCx::default()
    };
    render_panel(&mut p, &cx, 40, 24);
    let hover_y = p.last_list_area.y + 2;
    cx.pointer = Some((p.last_list_area.x, hover_y));
    let buf = render_panel(&mut p, &cx, 40, 24);
    assert_eq!(
        buf[(p.last_list_area.x, hover_y)].bg,
        Color::Rgb(0x2b, 0x31, 0x42),
        "hovered unselected row wears Croft Dark hover lift"
    );

    // Clicking a row selects it with a visible non-Reset bg highlight.
    let buf = render_panel(&mut p, &ViewCx::default(), 60, 30);
    let target_y = find_row_y(&buf, |r| r.contains("b.py"));
    p.select_change_at(target_y);
    let buf = render_panel(&mut p, &ViewCx::default(), 60, 30);
    let has_bg =
        (0..60).any(|x| matches!(buf[(x, target_y)].style().bg, Some(bg) if bg != Color::Reset));
    assert!(
        has_bg,
        "clicked entry row must carry a visible bg highlight"
    );
}

/// Rendering the panel across every small width and height (`1..40` × `1..30`)
/// never panics.
#[test]
fn rendering_at_narrow_widths_does_not_panic() {
    for width in 1u16..40 {
        for height in 1u16..30 {
            let mut p = SourceControlPanel::new();
            p.set_status(
                dummy_status_with_branch("main"),
                vec![
                    change("a.py", ChangeKind::Modified),
                    change(".idea/", ChangeKind::Untracked),
                ],
            );
            render_panel(&mut p, &ViewCx::default(), width, height);
        }
    }
}

/// Action icons stay hidden on unselected rows and at narrow widths, paint
/// discard + stage on a selected unstaged row, and paint only unstage on a
/// selected staged row.
#[test]
fn row_action_icons_render_by_selection_state_and_hide_when_narrow() {
    let mut p = SourceControlPanel::new();
    p.set_status(
        dummy_status_with_branch("main"),
        vec![
            change("ch.py", ChangeKind::Modified),
            change("s.py", ChangeKind::StagedModified),
        ],
    );
    let buf = render_panel(&mut p, &ViewCx::default(), 60, 24);
    assert!(
        p.last_row_actions.is_none(),
        "no selection ⇒ no action icons"
    );
    assert!(!buffer_to_string(&buf).contains(DISCARD_GLYPH));

    // Select unstaged row: discard and stage icons render before badge.
    let unstaged_y = find_row_y(&buf, |r| r.contains("ch.py"));
    p.select_change_at(unstaged_y);
    let buf = render_panel(&mut p, &ViewCx::default(), 60, 24);
    let actions = p
        .last_row_actions
        .expect("selected unstaged row records action hit rects");
    assert_eq!(actions.entry_idx, 0);
    assert_eq!(
        buf[(actions.discard.x, actions.discard.y)].symbol(),
        DISCARD_GLYPH.to_string()
    );
    assert_eq!(
        buf[(actions.stage.x, actions.stage.y)].symbol(),
        STAGE_GLYPH.to_string()
    );
    assert!(actions.discard.x < actions.stage.x);

    // Select staged row: only unstage action renders.
    let staged_y = find_row_y(&buf, |r| r.contains("s.py"));
    p.select_change_at(staged_y);
    let buf = render_panel(&mut p, &ViewCx::default(), 60, 24);
    let actions = p
        .last_row_actions
        .expect("selected staged row exposes unstage action");
    assert!(actions.unstage.width > 0);
    assert_eq!(actions.stage, Rect::default());
    assert_eq!(actions.discard, Rect::default());
    assert_eq!(
        buf[(actions.unstage.x, actions.unstage.y)].symbol(),
        UNSTAGE_GLYPH.to_string()
    );

    // Narrow panel suppresses action icons rather than clobbering the path.
    let mut narrow = SourceControlPanel::new();
    narrow.set_status(
        dummy_status_with_branch("main"),
        vec![change("a.py", ChangeKind::Modified)],
    );
    narrow.selected_change = Some(0);
    render_panel(&mut narrow, &ViewCx::default(), 10, 60);
    assert!(
        narrow.last_row_actions.is_none(),
        "narrow rows must skip action icons rather than overlap the path"
    );
}

/// Discard, stage, and unstage click hit-tests return the entry index only
/// for coordinates inside their own recorded cell.
#[test]
fn row_action_click_hit_testing() {
    let mut p = SourceControlPanel::new();
    p.last_row_actions = Some(RowActionAreas {
        entry_idx: 7,
        discard: Rect::new(10, 5, 1, 1),
        stage: Rect::new(12, 5, 1, 1),
        unstage: Rect::default(),
    });
    assert_eq!(p.click_discard_action(10, 5), Some(7));
    assert_eq!(p.click_discard_action(12, 5), None);
    assert_eq!(p.click_discard_action(11, 5), None);
    assert_eq!(p.click_discard_action(10, 6), None);

    assert_eq!(p.click_stage_action(12, 5), Some(7));
    assert_eq!(p.click_stage_action(10, 5), None);
    assert_eq!(p.click_stage_action(13, 5), None);

    p.last_row_actions = Some(RowActionAreas {
        entry_idx: 4,
        discard: Rect::default(),
        stage: Rect::default(),
        unstage: Rect::new(12, 5, 1, 1),
    });
    assert_eq!(p.click_unstage_action(12, 5), Some(4));
    assert_eq!(p.click_unstage_action(11, 5), None);
    assert_eq!(p.click_unstage_action(12, 6), None);
}

/// `select_all_changes` selects every row, secondary multi-selected rows
/// render a visible background highlight, and a plain click resets
/// multi-selection to that single row.
#[test]
fn multi_selection_select_all_highlight_and_single_click_reset() {
    let mut p = SourceControlPanel::new();
    p.set_status(
        dummy_status_with_branch("main"),
        vec![
            change("a.rs", ChangeKind::Modified),
            change("b.rs", ChangeKind::Modified),
            change("c.rs", ChangeKind::Untracked),
        ],
    );
    assert_eq!(p.select_all_changes(), 3);
    assert_eq!(p.multi_selection, [0, 1, 2].into_iter().collect());

    p.selected_change = Some(0);
    let buf = render_panel(&mut p, &ViewCx::default(), 60, 24);
    let row_b_y = find_row_y(&buf, |r| r.contains("b.rs"));
    let secondary_has_bg =
        (0..60).any(|x| matches!(buf[(x, row_b_y)].style().bg, Some(bg) if bg != Color::Reset));
    assert!(
        secondary_has_bg,
        "secondary multi-selected rows must paint a visible row bg"
    );

    p.select_change_at(row_b_y);
    assert_eq!(
        p.multi_selection.len(),
        1,
        "single click narrows to one row"
    );
}

/// #871: Up/Down walk the rows as drawn (Staged, Changes, Untracked,
/// not `entries` order) and keep the selection in view; Up from the
/// first row reports the end so the App hands back the message box.
#[test]
fn arrows_walk_the_change_list_in_drawn_order_and_keep_it_in_view() {
    let mut p = SourceControlPanel::new();
    p.set_status(
        dummy_status_with_branch("main"),
        vec![
            change("new.txt", ChangeKind::Untracked),
            change("edit.txt", ChangeKind::Modified),
            change("added.txt", ChangeKind::StagedAdded),
        ],
    );
    p.last_input_area = Rect::new(0, 0, 20, 3);
    p.last_list_area = Rect::new(0, 10, 20, 2);
    assert!(p.cursor_screen_pos(true).is_some());
    assert!(p.focus_list());
    assert!(
        p.cursor_screen_pos(true).is_none(),
        "the list hides the caret"
    );
    assert_eq!(p.selected_change, Some(2), "the staged row is drawn first");
    let mut walked = Vec::new();
    for _ in 0..3 {
        assert!(p.move_selection(false));
        walked.push((p.selected_change, p.scroll));
    }
    // Six lines (a header above each row) in a two-row viewport.
    assert_eq!(walked, [(Some(1), 2), (Some(0), 4), (Some(0), 4)]);
    assert!(p.move_selection(true) && p.move_selection(true));
    assert_eq!((p.selected_change, p.scroll), (Some(2), 0));
    assert!(!p.move_selection(true), "Up from the first row leaves");
}

/// #871: refreshing the change list tracks both `selected_change` (preserving
/// section on partially staged files) and `multi_selection` across re-orders,
/// dropping vanished files and returning keys to `Message` when empty.
#[test]
fn refresh_preserves_selection_and_multi_selection_across_reorders() {
    let mut p = SourceControlPanel::new();
    let main = || dummy_status_with_branch("main");
    p.set_status(
        main(),
        vec![
            change("seed.txt", ChangeKind::Modified),
            change("scratch.txt", ChangeKind::Untracked),
            change("gone.txt", ChangeKind::Untracked),
        ],
    );
    p.selected_change = Some(1);
    p.multi_selection = [1, 2].into_iter().collect();
    p.keys = KeyStop::List;
    p.set_status(
        main(),
        vec![
            change("scratch.txt", ChangeKind::StagedAdded),
            change("seed.txt", ChangeKind::Modified),
        ],
    );
    assert_eq!(p.selected_change, Some(0));
    assert_eq!(p.multi_selection, [0].into_iter().collect());

    // A partly staged file stays on the row in the same section.
    let rows = vec![
        change("seed.txt", ChangeKind::StagedModified),
        change("seed.txt", ChangeKind::Modified),
    ];
    p.set_status(main(), rows.clone());
    p.selected_change = Some(1);
    let mut shifted = vec![change("a", ChangeKind::Untracked)];
    shifted.extend(rows);
    p.set_status(main(), shifted);
    assert_eq!(p.selected_change, Some(2));

    p.set_status(main(), Vec::new());
    assert_eq!(
        p.keys,
        KeyStop::Message,
        "an empty list gives the keyboard back"
    );
}

/// #871: the REPOSITORIES overview renders rows, maps clicks to workspace
/// roots, and clamps keyboard navigation to the rows actually drawn in a
/// short panel.
#[test]
fn repositories_overview_renders_clicks_and_bounds_keyboard_navigation() {
    let mut p = SourceControlPanel::new();
    p.status = dummy_status_with_branch("trunk");
    p.repositories = vec![
        RepoRow {
            label: String::from("gitb"),
            branch: Some(String::from("trunk")),
            changes: 1,
            active: true,
            workspace_root: std::path::PathBuf::from("/w/gitb"),
        },
        RepoRow {
            label: String::from("gitc"),
            branch: Some(String::from("dev")),
            changes: 1,
            active: false,
            workspace_root: std::path::PathBuf::from("/w/gitc"),
        },
    ];
    let buf = render_panel(&mut p, &ViewCx::default(), 34, 20);
    let dump = buffer_to_string(&buf);
    assert!(dump.contains("REPOSITORIES"), "{dump}");
    assert!(dump.contains("gitb") && dump.contains("gitc"), "{dump}");
    let (rect, root) = p.repo_row_areas[1].clone();
    assert_eq!(root, std::path::PathBuf::from("/w/gitc"));
    assert_eq!(
        p.click_repository(rect.x + 2, rect.y),
        Some(std::path::PathBuf::from("/w/gitc"))
    );
    assert_eq!(p.click_repository(rect.x + 2, rect.y + 10), None);

    // Short panel draws fewer than 4 rows: keyboard clamps to drawn rows.
    let mut short = SourceControlPanel::new();
    short.status = dummy_status_with_branch("trunk");
    short.status_known = true;
    short.repositories = ["a", "b", "c", "d"]
        .iter()
        .enumerate()
        .map(|(i, label)| RepoRow {
            label: String::from(*label),
            branch: Some(String::from("trunk")),
            changes: 0,
            active: i == 3,
            workspace_root: std::path::PathBuf::from(format!("/w/{label}")),
        })
        .collect();
    render_panel(&mut short, &ViewCx::default(), 34, 6);
    let drawn = short.repo_row_areas.len();
    assert!(drawn > 0 && drawn < 4, "{drawn} of 4 rows drawn");
    short.focus_repositories();
    assert_eq!(short.repo_cursor, drawn - 1, "the shown row is not drawn");
    short.move_repo_cursor(isize::MAX);
    assert_eq!(short.repo_cursor, drawn - 1);
    assert_eq!(
        short.repo_under_cursor().map(|r| r.label.as_str()),
        Some(["a", "b", "c"][drawn - 1])
    );
}

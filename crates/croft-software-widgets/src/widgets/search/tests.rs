//! The search panel's own tests, moved out of search.rs (#2062).

use super::*;

use std::fs;
use tempfile::TempDir;

fn write(p: &Path, s: &str) {
    fs::write(p, s).unwrap();
}

/// Layout x-offset for the typed-content cell, relative to `inner.x`:
/// chevron (1) + gap (1) + field bar (1) + 2-cell magnifier glyph
/// (codicon + 1 cell gap) = 5.
const INPUT_TYPED_COL: u16 = 5;
/// Layout y-offset for the input content row, relative to `inner.y`:
/// header + blank + content = 2. The single filled field has no top
/// border row, so the query sits one row higher than the old 3-row box.
const INPUT_CONTENT_ROW: u16 = 2;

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

fn draw_rect(panel: &mut SearchPanel, cx: &ViewCx, width: u16, height: u16) -> Buffer {
    let area = Rect {
        x: 0,
        y: 0,
        width,
        height,
    };
    let mut buf = Buffer::empty(area);
    panel.draw(cx, area, &mut buf);
    buf
}

fn render_panel(panel: &mut SearchPanel, cx: &ViewCx, width: u16) -> Buffer {
    draw_rect(panel, cx, width, 14)
}

fn hit(path: &Path, line_no: usize) -> SearchHit {
    SearchHit {
        multiline: None,
        path: path.to_path_buf(),
        line_no,
        line_text: format!("line {line_no}"),
        matches: 1,
    }
}

fn listed(panel: &SearchPanel) -> Vec<(String, usize)> {
    panel
        .hits
        .iter()
        .map(|h| {
            let root = panel
                .roots
                .iter()
                .find(|r| h.path.starts_with(r))
                .unwrap_or(&panel.root);
            let rel = h.path.strip_prefix(root).unwrap_or(&h.path);
            (rel.display().to_string(), h.line_no)
        })
        .collect()
}

fn make_panel_with_hits(tmp: &TempDir, n: usize) -> SearchPanel {
    let mut panel = SearchPanel::new(tmp.path().to_path_buf());
    panel.query = "needle".into();
    panel.hits = (0..n)
        .map(|i| SearchHit {
            multiline: None,
            path: tmp.path().join("a.txt"),
            line_no: i + 1,
            line_text: format!("line {i}"),
            matches: 1,
        })
        .collect();
    panel
}

/// #1175: the `srch` repro, a query with a trailing space.
fn srch_workspace() -> TempDir {
    let tmp = TempDir::new().unwrap();
    write(
        &tmp.path().join("app.py"),
        "def run(value):\n    returned = value\n    return value\n",
    );
    write(&tmp.path().join("calc.py"), "total = price  * qty\n");
    tmp
}

/// The rendered text of the row for `path_line` (e.g. "a.txt:1:"), with
/// the side bar's borders stripped.
fn result_row(buf: &Buffer, path_line: &str) -> String {
    buffer_to_string(buf)
        .lines()
        .find(|l| l.contains(path_line))
        .unwrap_or_else(|| panic!("no row for {path_line}"))
        .trim_matches(|c| c == '│' || c == ' ')
        .to_string()
}

/// A panel with two results for `needle` in `a.rs`, the first one
/// selected, on the default theme (Croft Loch).
fn loch_results_panel(tmp: &TempDir) -> SearchPanel {
    let mut panel = SearchPanel::new(tmp.path().to_path_buf());
    assert!(
        crate::theme::tones(crate::theme::Theme::default()).is_some(),
        "the default theme is Croft Loch"
    );
    panel.query = "needle".into();
    panel.hits = (1..=2)
        .map(|line_no| SearchHit {
            multiline: None,
            path: tmp.path().join("a.rs"),
            line_no,
            line_text: String::from("let needle = 1;"),
            matches: 1,
        })
        .collect();
    panel.selected = 0;
    panel
}

/// The column and row where `label` starts on screen.
fn cell_of(buf: &Buffer, label: &str) -> (u16, u16) {
    for y in buf.area.top()..buf.area.bottom() {
        let row: String = (buf.area.left()..buf.area.right())
            .map(|x| buf[(x, y)].symbol())
            .collect();
        if let Some(i) = row.find(label) {
            return (row[..i].chars().count() as u16, y);
        }
    }
    panic!("{label} not on screen:\n{}", buffer_to_string(buf));
}

/// The default panel puts uppercase `SEARCH` inside the inner area (never on
/// the outer border), keeps breathing room right of `.*`, omits any paste
/// button, starts collapsed results at offset 5 (and shifts down by 8 rows when
/// replace and details are expanded).
#[test]
fn header_layout_offsets_and_no_paste_button() {
    let tmp = TempDir::new().unwrap();
    write(&tmp.path().join("a.txt"), "needle\n");
    let mut panel = SearchPanel::new(tmp.path().to_path_buf());

    let buf = draw_rect(&mut panel, &ViewCx::default(), 60, 12);
    let inner = panel.last_inner;
    let header: String = (inner.x..inner.x + 8)
        .map(|x| buf[(x, inner.y)].symbol())
        .collect();
    assert!(header.starts_with("SEARCH"), "inner header: {header:?}");
    let top_border: String = (0..60).map(|x| buf[(x, 0)].symbol()).collect();
    assert!(
        !top_border.contains("SEARCH"),
        "outer border must not carry a SEARCH chip: {top_border:?}"
    );
    let right_gap = (inner.x + inner.width - 1).saturating_sub(panel.toggle_regex_x + 1);
    assert!(
        right_gap >= 1,
        "asterisk must not sit flush against the right border (right_gap={right_gap})"
    );
    assert_eq!(
        panel.results_start_offset, 5,
        "collapsed layout starts results at row offset 5"
    );

    // Focused input row has no Paste button and never hit-tests one.
    let focused = ViewCx {
        focused: true,
        ..ViewCx::default()
    };
    let buf = draw_rect(&mut panel, &focused, 60, 5);
    assert_eq!(panel.paste_button_w, 0);
    assert!(!panel.paste_button_at(0, 1) && !panel.paste_button_at(40, 1));
    let row1: String = (0..60).map(|x| buf[(x, 1)].symbol()).collect();
    assert!(
        !row1.to_lowercase().contains("paste"),
        "input row must not render a Paste button: {row1:?}"
    );

    // Results render below the input box; expanding replace + details adds 8 rows.
    panel.query = String::from("needle");
    panel.run_query();
    assert_eq!(panel.hits.len(), 1);
    let dump = buffer_to_string(&render_panel(&mut panel, &ViewCx::default(), 60));
    let row_with_needle = dump
        .lines()
        .position(|l| l.contains("needle") && l.contains("a.txt"))
        .expect("result row with needle must render");
    assert!(
        row_with_needle >= 5,
        "result row must sit below the input box (got {row_with_needle}):\n{dump}"
    );

    let collapsed_offset = panel.results_start_offset;
    panel.replace_open = true;
    panel.details_open = true;
    draw_rect(&mut panel, &ViewCx::default(), 60, 30);
    assert_eq!(panel.results_start_offset, collapsed_offset + 8);
}

/// Boxed themes (`Theme::BLACK`) draw a 3-row bordered input box, a collapse/
/// expand chevron (`▸` -> `▾`), and pipe-separated `Aa │ ab │ .*` toggles.
#[test]
fn boxed_theme_input_border_chevron_and_toggles() {
    let tmp = TempDir::new().unwrap();
    let mut panel = SearchPanel::new(tmp.path().to_path_buf());
    let cx = ViewCx {
        theme: crate::theme::Theme::BLACK,
        focused: true,
        ..ViewCx::default()
    };
    let dump = buffer_to_string(&draw_rect(&mut panel, &cx, 60, 12));
    assert!(
        dump.contains('┌') || dump.contains('╭'),
        "missing top-left input corner:\n{dump}"
    );
    assert!(
        dump.contains('└') || dump.contains('╰'),
        "missing bottom-left input corner:\n{dump}"
    );
    assert!(dump.contains('▸'), "collapsed chevron missing:\n{dump}");
    assert!(
        dump.contains("Aa") && dump.contains("ab") && dump.contains(".*"),
        "all three toggle glyphs must render:\n{dump}"
    );
    assert!(
        dump.matches('│').count() >= 2,
        "expected >= 2 pipe separators between toggles:\n{dump}"
    );

    panel.toggle_replace();
    let dump2 = buffer_to_string(&draw_rect(&mut panel, &cx, 60, 10));
    assert!(dump2.contains('▾'), "expanded chevron missing:\n{dump2}");
}

/// Rendering across narrow widths and short heights never panics.
#[test]
fn rendering_at_narrow_widths_does_not_panic() {
    let tmp = TempDir::new().unwrap();
    for width in 1u16..40 {
        for height in 1u16..20 {
            let mut panel = SearchPanel::new(tmp.path().to_path_buf());
            draw_rect(&mut panel, &ViewCx::default(), width, height);
        }
    }
}

/// #1612: toggles, tooltips, chevron/ellipsis/replace-all/field hit-tests, and
/// the Replace row's `AB` (Preserve Case) toggle map accurately after draw.
#[test]
fn control_hit_testing_toggles_and_tooltips() {
    let tmp = TempDir::new().unwrap();
    let mut panel = SearchPanel::new(tmp.path().to_path_buf());
    let cx = ViewCx {
        focused: true,
        ..ViewCx::default()
    };

    draw_rect(&mut panel, &cx, 60, 12);
    let y = panel.toggle_y;
    assert_eq!(
        panel.toggle_at(panel.toggle_case_x, y),
        Some(SearchToggle::CaseSensitive)
    );
    assert_eq!(
        panel.toggle_at(panel.toggle_case_x + 1, y),
        Some(SearchToggle::CaseSensitive)
    );
    assert_eq!(
        panel.toggle_at(panel.toggle_word_x, y),
        Some(SearchToggle::WholeWord)
    );
    assert_eq!(
        panel.toggle_at(panel.toggle_regex_x + 1, y),
        Some(SearchToggle::UseRegex)
    );
    assert_eq!(panel.toggle_at(panel.toggle_case_x, y + 1), None);
    assert_eq!(panel.toggle_at(0, y), None);

    assert_eq!(
        panel.tooltip_at(panel.toggle_case_x, y),
        Some("Match Case (Alt+C)")
    );
    assert_eq!(
        panel.tooltip_at(panel.toggle_word_x, y),
        Some("Match Whole Word (Alt+W)")
    );
    assert_eq!(
        panel.tooltip_at(panel.toggle_regex_x, y),
        Some("Use Regular Expression (Alt+R)")
    );
    assert_eq!(
        panel.tooltip_at(panel.refresh_x, panel.refresh_y),
        Some("Refresh")
    );
    assert_eq!(
        panel.tooltip_at(panel.clear_x, panel.clear_y),
        Some("Clear Search Results")
    );
    assert_eq!(
        panel.tooltip_at(panel.chevron_x, panel.chevron_y),
        Some("Toggle Replace")
    );
    assert_eq!(panel.tooltip_at(panel.toggle_case_x, y + 5), None);
    assert_eq!(panel.toggle_preserve_x, 0, "no replace row, no AB chip");

    // Open replace + details: Preserve Case chip and action/field hit-tests appear.
    panel.open_replace();
    panel.details_open = true;
    let buf = draw_rect(&mut panel, &cx, 60, 24);
    let (px, py) = (panel.toggle_preserve_x, panel.toggle_preserve_y);
    assert_ne!(px, 0);
    assert_eq!(buf[(px, py)].symbol(), "A");
    assert_eq!(buf[(px + 1, py)].symbol(), "B");
    assert_eq!(
        panel.toggle_at(px + 1, py),
        Some(SearchToggle::PreserveCase)
    );
    assert_eq!(panel.tooltip_at(px, py), Some("Preserve Case (Alt+P)"));
    assert_eq!(panel.toggle_at(px - 1, py), None);
    assert!(panel.toggle_opt(SearchToggle::PreserveCase));
    assert!(panel.opts.preserve_case);

    assert!(panel.chevron_at(panel.chevron_x, panel.chevron_y));
    assert!(panel.ellipsis_at(panel.ellipsis_x, panel.ellipsis_y));
    assert!(panel.replace_all_at(panel.replace_all_x, panel.replace_all_y));
    let q = panel.query_input_rect;
    let r = panel.replace_input_rect;
    assert_eq!(panel.field_at(q.x, q.y), Some(SearchField::Query));
    assert_eq!(panel.field_at(r.x, r.y), Some(SearchField::Replace));
}

/// #1729: hardware caret tracks empty/typed queries (without painting a static
/// full-block cursor), disappears when unfocused, responds to `move_caret` and
/// `click_caret`, and scrolls long queries to keep the caret in view.
#[test]
fn hardware_caret_position_scrolling_click_and_focus() {
    let tmp = TempDir::new().unwrap();
    let mut panel = SearchPanel::new(tmp.path().to_path_buf());
    let focused = ViewCx {
        focused: true,
        ..ViewCx::default()
    };

    draw_rect(&mut panel, &focused, 60, 12);
    let (ix, iy) = (panel.last_inner.x, panel.last_inner.y);
    assert_eq!(
        panel.cursor_screen_pos(true),
        Some((ix + INPUT_TYPED_COL, iy + INPUT_CONTENT_ROW)),
        "empty focused query caret"
    );

    panel.query = String::from("foo");
    let buf = draw_rect(&mut panel, &focused, 60, 12);
    let (caret_x, caret_y) = panel.cursor_screen_pos(true).unwrap();
    assert_eq!(
        (caret_x, caret_y),
        (ix + INPUT_TYPED_COL + 3, iy + INPUT_CONTENT_ROW),
        "caret immediately after typed text"
    );
    let qr = panel.query_input_rect;
    assert_eq!(caret_y, qr.y);
    assert!(caret_x > qr.x);
    let row: String = (qr.x..qr.right())
        .map(|x| buf[(x, qr.y)].symbol())
        .collect();
    assert!(
        !row.contains('\u{2588}'),
        "static full-block cursor must not be painted: {row:?}"
    );

    // Unfocused panel exposes no caret.
    draw_rect(&mut panel, &ViewCx::default(), 40, 20);
    assert!(panel.cursor_screen_pos(false).is_none());

    // Caret movement, click positioning, and horizontal scrolling at narrow width.
    let mut panel = SearchPanel::new(tmp.path().to_path_buf());
    for c in "abcdef".chars() {
        panel.type_char(c);
    }
    draw_rect(&mut panel, &focused, 30, 20);
    let (end_x, _) = panel.cursor_screen_pos(true).unwrap();
    panel.move_caret(|_, _| 3);
    draw_rect(&mut panel, &focused, 30, 20);
    let (mid_x, mid_y) = panel.cursor_screen_pos(true).unwrap();
    assert_eq!(end_x - mid_x, 3, "three chars left of the end");
    assert_eq!(mid_y, panel.query_input_rect.y);

    panel.click_caret(end_x - 4);
    assert_eq!(panel.caret(), 2);
    panel.click_caret(end_x + 5);
    assert_eq!(panel.caret(), 6, "clicking past text clamps to end");

    panel.seed("0123456789".repeat(6), String::new(), String::new());
    let buf = draw_rect(&mut panel, &focused, 30, 20);
    let r = panel.query_input_rect;
    let (sx, sy) = panel.cursor_screen_pos(true).unwrap();
    assert!(sx >= r.x && sx < r.right(), "caret {sx} inside {r:?}");
    let tail: String = (r.x..r.right()).map(|x| buf[(x, sy)].symbol()).collect();
    assert!(tail.contains("789"), "tail visible: {tail:?}");

    panel.move_caret(|_, _| 0);
    let buf = draw_rect(&mut panel, &focused, 30, 20);
    let head: String = (r.x..r.right()).map(|x| buf[(x, sy)].symbol()).collect();
    assert!(head.contains("0123"), "Home brings head back: {head:?}");
}

/// Toggling Replace expands and focuses it (and restores Query on collapse),
/// Tab cycles only through visible fields, and editing targets the focused field.
#[test]
fn field_focus_replace_toggle_and_text_editing() {
    let tmp = TempDir::new().unwrap();
    let mut panel = SearchPanel::new(tmp.path().to_path_buf());

    assert!(!panel.replace_open);
    assert_eq!(panel.field, SearchField::Query);
    panel.focus_next_field();
    assert_eq!(panel.field, SearchField::Query, "only Query is visible");

    panel.toggle_replace();
    assert!(panel.replace_open);
    assert_eq!(panel.field, SearchField::Replace);
    panel.toggle_replace();
    assert!(!panel.replace_open);
    assert_eq!(panel.field, SearchField::Query);

    panel.replace_open = true;
    panel.details_open = true;
    for want in [
        SearchField::Replace,
        SearchField::Include,
        SearchField::Exclude,
        SearchField::Query,
    ] {
        panel.focus_next_field();
        assert_eq!(panel.field, want);
    }

    panel.type_char('a');
    panel.focus_field(SearchField::Replace);
    panel.type_char('b');
    panel.focus_field(SearchField::Include);
    panel.insert_str("*.rs");
    assert!(panel.backspace());
    assert_eq!(panel.query, "a");
    assert_eq!(panel.replace, "b");
    assert_eq!(panel.include, "*.r");
}

/// #1496, #1552: regex errors render in place of the result count, wrap cleanly
/// in a narrow sidebar above the result list, and clear once the pattern is valid.
#[test]
fn regex_errors_replace_result_count_and_wrap_in_narrow_sidebar() {
    let tmp = TempDir::new().unwrap();
    write(&tmp.path().join("a.py"), "def foo(x):\n    return foo(1)\n");
    let mut panel = SearchPanel::new(tmp.path().to_path_buf());
    panel.opts.use_regex = true;
    panel.query = "foo(".into();
    panel.run_query();

    let text = buffer_to_string(&render_panel(&mut panel, &ViewCx::default(), 60));
    assert!(text.contains("Invalid regex: unclosed group"), "{text}");
    assert!(!text.contains("0 results"), "{text}");

    // Long look-around error wraps across >= 2 rows in a 32-column sidebar (#1552).
    panel.query = r"foo(?=\()(".into();
    panel.run_query();
    let narrow = buffer_to_string(&render_panel(&mut panel, &ViewCx::default(), 32));
    let flat: String = narrow
        .lines()
        .map(|l| l.trim_matches(|c: char| c == '│' || c.is_whitespace()))
        .collect::<Vec<_>>()
        .join(" ");
    assert!(flat.contains("is not supported"), "{narrow}");
    let error_rows = narrow
        .lines()
        .filter(|l| l.contains("look-") || l.contains("supported"))
        .count();
    assert!(error_rows >= 2, "{narrow}");
    let results_y = panel.last_inner.y + panel.results_start_offset;
    let last_error_row = narrow
        .lines()
        .position(|l| l.contains("supported"))
        .unwrap() as u16;
    assert!(
        results_y > last_error_row,
        "results start under the error:\n{narrow}"
    );

    // Fixing the pattern restores the result count.
    panel.query = r"foo\(".into();
    panel.run_query();
    let text = buffer_to_string(&render_panel(&mut panel, &ViewCx::default(), 60));
    assert!(text.contains("2 results in 1 file"), "{text}");
    assert!(!text.contains("Invalid regex"), "{text}");
}

/// #1345: invalid include globs are flagged above the box, and project
/// exclusions render as a clickable checkbox without polluting `panel.exclude`.
#[test]
fn glob_errors_and_project_exclude_checkbox_rendering() {
    let tmp = TempDir::new().unwrap();
    let mut panel = SearchPanel::new(tmp.path().to_path_buf());
    panel.details_open = true;
    panel.include = String::from("*.md, *.{ts");

    let text = buffer_to_string(&draw_rect(&mut panel, &ViewCx::default(), 70, 16));
    assert!(text.contains("invalid glob: *.{ts"), "{text}");
    assert!(text.contains("files to exclude "), "{text}");
    assert!(!text.contains("project excludes"));
    assert_eq!(panel.project_exclude_rect, Rect::default());

    panel.include.clear();
    panel.project_exclude = vec![
        String::from("**/generated"),
        String::from("**/tests/fixtures"),
    ];
    let text = buffer_to_string(&draw_rect(&mut panel, &ViewCx::default(), 70, 16));
    assert!(
        text.contains("[x] project excludes: **/generated, **/tests/fixtures"),
        "{text}"
    );
    let r = panel.project_exclude_rect;
    assert!(panel.project_exclude_toggle_at(r.x + 1, r.y));
    assert!(!panel.project_exclude_toggle_at(r.x + 1, r.y + 1));
    assert_eq!(panel.exclude, "", "box keeps only typed patterns");
    assert_eq!(panel.effective_exclude(), "**/generated, **/tests/fixtures");

    panel.use_exclude_settings = false;
    let text = buffer_to_string(&draw_rect(&mut panel, &ViewCx::default(), 70, 16));
    assert!(text.contains("[ ] project excludes"), "{text}");
    assert_eq!(panel.effective_exclude(), "");
}

/// #1340: streamed batches sort deterministically by root order, then path and
/// line number, while keeping the selected hit anchored as earlier files arrive.
#[test]
fn streamed_batches_sort_by_root_and_path_preserving_selection() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();

    let mut panel = SearchPanel::new(root.to_path_buf());
    panel.add_hits(vec![hit(&root.join("b.rs"), 2), hit(&root.join("b.rs"), 9)]);
    panel.add_hits(vec![hit(&root.join("src/z.rs"), 1)]);
    panel.add_hits(vec![hit(&root.join("a.rs"), 7)]);
    panel.add_hits(vec![hit(&root.join("c.rs"), 4)]);
    panel.add_hits(vec![hit(&root.join("src/m.rs"), 3)]);
    assert_eq!(
        listed(&panel),
        [
            ("a.rs".into(), 7),
            ("b.rs".into(), 2),
            ("b.rs".into(), 9),
            ("c.rs".into(), 4),
            ("src/m.rs".into(), 3),
            ("src/z.rs".into(), 1),
        ]
    );

    // Multi-root ordering follows workspace root order (`zeta` before `alpha`).
    let first = root.join("zeta");
    let second = root.join("alpha");
    let mut multi = SearchPanel::new(first.clone());
    multi.roots = vec![first.clone(), second.clone()];
    multi.add_hits(vec![hit(&second.join("a.rs"), 1)]);
    multi.add_hits(vec![hit(&first.join("y.rs"), 1)]);
    multi.add_hits(vec![hit(&second.join("b.rs"), 1)]);
    multi.add_hits(vec![hit(&first.join("x.rs"), 1)]);
    let paths: Vec<PathBuf> = multi.hits.iter().map(|h| h.path.clone()).collect();
    assert_eq!(
        paths,
        [
            first.join("x.rs"),
            first.join("y.rs"),
            second.join("a.rs"),
            second.join("b.rs"),
        ]
    );

    // Selection stays pinned to its hit as earlier and later files stream in.
    let mut anchored = SearchPanel::new(root.to_path_buf());
    anchored.add_hits(vec![hit(&root.join("m.rs"), 1), hit(&root.join("m.rs"), 5)]);
    anchored.move_down();
    assert_eq!(anchored.selected_hit().map(|h| h.line_no), Some(5));
    anchored.add_hits(vec![hit(&root.join("a.rs"), 3)]);
    anchored.add_hits(vec![hit(&root.join("z.rs"), 3)]);
    let sel = anchored.selected_hit().unwrap();
    assert_eq!((sel.path.clone(), sel.line_no), (root.join("m.rs"), 5));
}

/// #3282: while the user aims at a row, by pointer or arrow keys, later hits
/// wait below the listed ones; they sort in once the aiming is over, with the
/// selection and the top row where they were. A pointer that only rests
/// there from before the run holds nothing.
#[test]
fn rows_hold_still_while_aimed_at_and_sort_in_afterwards() {
    let tmp = TempDir::new().unwrap();
    let at = |name: &str| hit(&tmp.path().join(name), 1);
    let names =
        |p: &SearchPanel| -> Vec<String> { listed(p).into_iter().map(|(n, _)| n).collect() };
    let mut panel = SearchPanel::new(tmp.path().to_path_buf());
    panel.query = "x".into();
    draw_rect(&mut panel, &ViewCx::default(), 40, 12);
    let row = panel.last_inner.y + panel.results_start_offset;
    let col = panel.last_inner.x + 2;

    panel.add_hits(vec![at("m"), at("p")]);
    panel.pointer_moved(Some((col, row)));
    panel.add_hits(vec![at("c")]);
    panel.add_hits(vec![at("a"), at("z")]);
    assert_eq!(names(&panel), ["m", "p", "c", "a", "z"]);
    panel.selected = 3;
    panel.progress = SearchProgress::Finished;
    assert!(panel.aiming(), "the end of the scan moves nothing either");
    panel.pointer_moved(Some((col, row - 1)));
    assert!(!panel.aiming());
    assert!(panel.settle_hits());
    assert_eq!(names(&panel), ["a", "c", "m", "p", "z"]);
    assert_eq!(panel.selected, 0, "the selection followed its hit");
    assert!(!panel.settle_hits());

    // Two matches of one line that waited: the second stays chosen.
    let on_one_line = |column: usize| {
        let mut h = at("z");
        h.multiline = Some(Box::new(crate::search::MultilineSpan {
            column,
            end_line: 1,
            preview: 0..1,
            clipped: false,
        }));
        h
    };
    panel.begin_run();
    panel.add_hits(vec![at("m")]);
    panel.pointer_moved(Some((col, row)));
    panel.add_hits(vec![on_one_line(0), on_one_line(2)]);
    panel.selected = 2;
    panel.pointer_moved(None);
    assert!(panel.settle_hits());
    let chosen = panel.hits[panel.selected].multiline.as_ref().unwrap();
    assert_eq!(chosen.column, 2);

    // The arrow keys hold the rows until the scan ends.
    panel.begin_run();
    panel.add_hits(vec![at("m"), at("p")]);
    panel.move_down();
    panel.add_hits(vec![at("a")]);
    assert_eq!(names(&panel), ["m", "p", "a"]);
    panel.progress = SearchProgress::Finished;
    assert!(panel.settle_hits());
    assert_eq!(names(&panel), ["a", "m", "p"]);
    assert_eq!(panel.selected, 2);

    // A pointer left over the list while a new query is typed.
    panel.pointer_moved(Some((col, row)));
    panel.begin_run();
    panel.add_hits(vec![at("m")]);
    panel.add_hits(vec![at("a")]);
    assert_eq!(names(&panel), ["a", "m"]);

    // A scrolled list keeps its top row as earlier files arrive.
    panel.begin_run();
    panel.add_hits((10..40).map(|i| at(&format!("f{i}"))).collect());
    panel.scroll = 5;
    panel.add_hits(vec![at("a"), at("b"), at("f12x")]);
    assert_eq!(names(&panel)[panel.scroll], "f15");
}

/// #3282: "0 results" is only said once every file was looked at.
#[test]
fn a_scan_in_progress_is_not_reported_as_zero_results() {
    let tmp = TempDir::new().unwrap();
    let mut panel = SearchPanel::new(tmp.path().to_path_buf());
    panel.query = "x".into();
    let mut caption = |progress, hits: Vec<SearchHit>| {
        panel.begin_run();
        panel.add_hits(hits);
        panel.progress = progress;
        buffer_to_string(&draw_rect(&mut panel, &ViewCx::default(), 40, 12))
    };
    let text = caption(SearchProgress::Running, vec![]);
    assert!(
        text.contains("Searching\u{2026}") && !text.contains("0 results"),
        "{text}"
    );
    let one = || vec![hit(&tmp.path().join("a"), 1)];
    let text = caption(SearchProgress::Running, one());
    assert!(text.contains("1 result in 1 file\u{2026}"), "{text}");
    let text = caption(SearchProgress::Finished, one());
    assert!(!text.contains("1 file\u{2026}"), "{text}");
    assert!(caption(SearchProgress::Finished, vec![]).contains("0 results in 0 files"));
    assert!(caption(SearchProgress::Crashed, vec![]).contains("Search did not finish"));
}

/// #2007: hits now find their place by binary search instead of being
/// compared against every listed hit, so the list must still come out as
/// one full sort would put it, whatever the arrival order, with the
/// selection on its hit. One file's hits arriving in two drains, and two
/// roots that both hold a file, are the cases the shortcut must not skip.
#[test]
fn hits_arriving_in_any_order_and_drain_size_list_as_one_sort_would() {
    let tmp = TempDir::new().unwrap();
    let outer = tmp.path().to_path_buf();
    let inner = outer.join("pkg");
    let mut all: Vec<SearchHit> = Vec::new();
    for f in 0..60 {
        let dir = if f % 3 == 0 { &inner } else { &outer };
        let path = dir.join(format!("d{}/f{f}.rs", f % 7));
        all.extend((0..f % 5 + 1).map(|l| hit(&path, l * 4 + 1)));
    }
    let mut want = SearchPanel::new(outer.clone());
    want.roots = vec![outer.clone(), inner.clone()];
    want.add_hits(all.clone());
    let mut x = 0x9e37_79b9u64;
    let mut next = move |n: usize| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        (x as usize) % n.max(1)
    };
    for _round in 0..20 {
        let mut shuffled = all.clone();
        for i in (1..shuffled.len()).rev() {
            shuffled.swap(i, next(i + 1));
        }
        let mut panel = SearchPanel::new(outer.clone());
        panel.roots = vec![outer.clone(), inner.clone()];
        let mut picked: Option<SearchHit> = None;
        let mut rest = shuffled.as_slice();
        while !rest.is_empty() {
            let (drain, after) = rest.split_at(next(8).min(rest.len() - 1) + 1);
            // A drain holds files in walk order, each file's hits by line.
            let mut drain = drain.to_vec();
            drain.sort_by_key(|h| (h.path.clone(), h.line_no));
            panel.add_hits(drain);
            rest = after;
            if let Some(p) = &picked {
                assert_eq!(panel.selected_hit(), Some(p), "the selection moved");
            } else if panel.hits.len() > 3 {
                panel.selected = panel.hits.len() / 2;
                picked = panel.selected_hit().cloned();
            }
        }
        assert_eq!(panel.hits, want.hits);
    }
}

/// #860: header and `result_counts` count individual occurrences (matching
/// Replace All and in-memory whole-word search), deduplicate non-contiguous
/// file hits, and pluralise singular vs plural counts accurately.
#[test]
fn result_counts_and_header_pluralisation() {
    let tmp = TempDir::new().unwrap();
    write(&tmp.path().join("a.txt"), "foo foo\nfoo\n");
    write(&tmp.path().join("b.txt"), "foo\n");
    let mut panel = SearchPanel::new(tmp.path().to_path_buf());
    panel.query = "foo".into();
    panel.run_query();
    assert_eq!(panel.hits.len(), 3, "one hit per matching line");
    assert_eq!(panel.result_counts(), (4, 2));
    assert_eq!(panel.count_replacements(&HashSet::new()), (4, 2));
    let text = buffer_to_string(&render_panel(&mut panel, &ViewCx::default(), 60));
    assert!(text.contains("4 results in 2 files"), "{text}");

    // In-memory whole-word counting skips partial matches (`foobar`).
    let mut out = Vec::new();
    let whole_word = SearchOpts {
        whole_word: true,
        ..SearchOpts::default()
    };
    collect_matches_in_text(
        Path::new("c.txt"),
        "foo foobar foo",
        "foo",
        whole_word,
        &mut out,
    );
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].matches, 2);

    // Non-contiguous hits for the same file still count that file once; empty -> (0, 0).
    let make_hit = |path: &str, line_no: usize, matches: usize| SearchHit {
        multiline: None,
        path: PathBuf::from(path),
        line_no,
        line_text: String::from("foo"),
        matches,
    };
    panel.hits = vec![
        make_hit("/w/a.txt", 1, 2),
        make_hit("/w/a.txt", 2, 1),
        make_hit("/w/b.txt", 1, 1),
        make_hit("/w/a.txt", 9, 1),
        make_hit("/w/c.txt", 3, 3),
    ];
    assert_eq!(panel.result_counts(), (8, 3));
    panel.hits.clear();
    assert_eq!(panel.result_counts(), (0, 0));

    // Singular count ("1 result in 1 file") and multiple matches on one line.
    fs::remove_file(tmp.path().join("b.txt")).unwrap();
    write(&tmp.path().join("a.txt"), "foo\nbar\n");
    panel.run_query();
    assert_eq!(panel.result_counts(), (1, 1));
    let text = buffer_to_string(&render_panel(&mut panel, &ViewCx::default(), 60));
    assert!(text.contains("1 result in 1 file"), "{text}");
    assert!(!text.contains("1 results"), "{text}");

    write(&tmp.path().join("a.txt"), "foo foo foo\n");
    panel.run_query();
    assert_eq!(panel.result_counts(), (3, 1));
}

/// #1075: search results disambiguate same-named files with their shortest
/// unique parent directory suffix, and prefix hits with the owning root name
/// in multi-root workspaces (disambiguating collisions inside a root too).
#[test]
fn search_results_disambiguate_same_named_files_and_multi_root_paths() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();

    // Single-root colliding basenames (`src/lsp/mod.rs`, `src/dap/mod.rs`) plus
    // a unique basename (`src/main.rs`) and deeper shared parent (`a/sub/lib.rs`
    // vs `b/sub/lib.rs`).
    let mut panel = SearchPanel::new(root.to_path_buf());
    panel.query = String::from("mod");
    panel.hits = vec![
        SearchHit {
            multiline: None,
            path: root.join("src/lsp/mod.rs"),
            line_no: 10,
            line_text: String::from("pub mod registry;"),
            matches: 1,
        },
        SearchHit {
            multiline: None,
            path: root.join("src/dap/mod.rs"),
            line_no: 20,
            line_text: String::from("pub mod registry;"),
            matches: 1,
        },
        SearchHit {
            multiline: None,
            path: root.join("src/main.rs"),
            line_no: 1,
            line_text: String::from("mod app;"),
            matches: 1,
        },
        SearchHit {
            multiline: None,
            path: root.join("a/sub/lib.rs"),
            line_no: 2,
            line_text: String::from("mod x;"),
            matches: 1,
        },
        SearchHit {
            multiline: None,
            path: root.join("b/sub/lib.rs"),
            line_no: 3,
            line_text: String::from("mod y;"),
            matches: 1,
        },
    ];
    let rendered = buffer_to_string(&render_panel(&mut panel, &ViewCx::default(), 60));
    assert!(rendered.contains("lsp/mod.rs:10:"), "{rendered}");
    assert!(rendered.contains("dap/mod.rs:20:"), "{rendered}");
    assert!(rendered.contains(" main.rs:1:"), "{rendered}");
    assert!(rendered.contains("a/sub/lib.rs:2:"), "{rendered}");
    assert!(rendered.contains("b/sub/lib.rs:3:"), "{rendered}");

    // Multi-root workspace (`api` and `web`, both containing `config.py`, plus
    // two `mod.rs` inside `api`).
    let api = root.join("api");
    let web = root.join("web");
    let mut multi = SearchPanel::new(api.clone());
    multi.roots = vec![api.clone(), web.clone()];
    multi.query = String::from("PORT");
    multi.hits = vec![
        SearchHit {
            multiline: None,
            path: api.join("config.py"),
            line_no: 1,
            line_text: String::from("PORT = 8000"),
            matches: 1,
        },
        SearchHit {
            multiline: None,
            path: web.join("config.py"),
            line_no: 1,
            line_text: String::from("PORT = 3000"),
            matches: 1,
        },
        SearchHit {
            multiline: None,
            path: api.join("src/v1/mod.rs"),
            line_no: 5,
            line_text: String::from("const PORT: u16 = 8001;"),
            matches: 1,
        },
        SearchHit {
            multiline: None,
            path: api.join("src/v2/mod.rs"),
            line_no: 6,
            line_text: String::from("const PORT: u16 = 8002;"),
            matches: 1,
        },
    ];
    let rendered = buffer_to_string(&render_panel(&mut multi, &ViewCx::default(), 60));
    assert!(rendered.contains("api/config.py:1:"), "{rendered}");
    assert!(rendered.contains("web/config.py:1:"), "{rendered}");
    assert!(rendered.contains("api/v1/mod.rs:5:"), "{rendered}");
    assert!(rendered.contains("api/v2/mod.rs:6:"), "{rendered}");

    // Narrow default 32-column sidebar with a long multi-root folder name must
    // still leave visible room for the line number and matched text (#1075).
    let long_root = root.join("my-backend-service");
    let other_root = root.join("my-frontend-service");
    let mut narrow = SearchPanel::new(long_root.clone());
    narrow.roots = vec![long_root.clone(), other_root];
    narrow.query = String::from("PORT");
    narrow.hits = vec![SearchHit {
        multiline: None,
        path: long_root.join("config.py"),
        line_no: 1,
        line_text: String::from("PORT = 8000"),
        matches: 1,
    }];
    let rendered32 = buffer_to_string(&render_panel(&mut narrow, &ViewCx::default(), 32));
    assert!(
        rendered32.contains("config.py:1:") && rendered32.contains("PORT"),
        "narrow sidebar must preserve line number and match preview:\n{rendered32}"
    );
}

/// `run_query` resets selection, arrow navigation clamps and scrolls to follow
/// selection, while wheel scrolling and renders/streamed hits leave the user's
/// scroll offset untouched.
#[test]
fn navigation_clamps_and_scroll_follows_keys_but_not_wheel_or_renders() {
    let tmp = TempDir::new().unwrap();
    write(&tmp.path().join("x.txt"), "a needle\nb needle\nc needle\n");
    let mut panel = SearchPanel::new(tmp.path().to_path_buf());
    panel.selected = 2;
    panel.query = "needle".into();
    panel.run_query();
    assert_eq!(panel.hits.len(), 3);
    assert_eq!(panel.selected, 0);
    panel.move_up();
    assert_eq!(panel.selected, 0);
    panel.move_down();
    panel.move_down();
    panel.move_down();
    assert_eq!(panel.selected, 2, "clamped at last hit");

    // Keyboard navigation past viewport edges advances/retreats scroll.
    let mut panel = make_panel_with_hits(&tmp, 100);
    panel.last_inner = Rect {
        x: 0,
        y: 0,
        width: 60,
        height: 30,
    };
    panel.selected = 24;
    panel.scroll = 0;
    panel.move_down();
    assert_eq!((panel.selected, panel.scroll), (25, 1));

    panel.selected = 50;
    panel.scroll = 50;
    panel.move_up();
    assert_eq!((panel.selected, panel.scroll), (49, 49));

    // Wheel scrolling leaves selection unchanged.
    panel.selected = 0;
    panel.scroll = 0;
    panel.scroll_down(20);
    assert_eq!((panel.selected, panel.scroll), (0, 20));

    // Renders and streamed hit appends never yank user scroll back to `selected`.
    panel.selected = 0;
    panel.scroll = 30;
    draw_rect(&mut panel, &ViewCx::default(), 60, 30);
    assert_eq!(panel.scroll, 30);
    panel.hits.extend((100..150).map(|i| SearchHit {
        multiline: None,
        path: tmp.path().join("a.txt"),
        line_no: i + 1,
        line_text: format!("line {i}"),
        matches: 1,
    }));
    draw_rect(&mut panel, &ViewCx::default(), 60, 30);
    assert_eq!(panel.scroll, 30);
}

/// #2008: the right column becomes the scrollbar once the list
/// overflows, and a hit that streams in can do that before the next
/// render draws the bar: that column then has no path hint.
#[test]
fn the_column_the_scrollbar_takes_has_no_path_hint() {
    let tmp = TempDir::new().unwrap();
    let mut panel = make_panel_with_hits(&tmp, 1);
    render_panel(&mut panel, &ViewCx::default(), 40);
    let fits = panel.results_viewport_height();
    panel.hits.clear();
    panel.add_hits(
        (0..fits)
            .map(|i| hit(&tmp.path().join("a.txt"), i + 1))
            .collect(),
    );
    render_panel(&mut panel, &ViewCx::default(), 40);
    let inner = panel.last_inner;
    let (row, right) = (
        inner.y + panel.results_start_offset,
        inner.x + inner.width - 1,
    );
    assert_eq!(
        panel.last_scrollbar,
        Rect::default(),
        "precondition: no overflow yet"
    );
    assert!(panel.result_path_at(right, row).is_some());
    panel.add_hits(vec![hit(&tmp.path().join("b.txt"), 1)]);
    assert_eq!(panel.result_path_at(right, row), None);
    assert!(panel.result_path_at(right - 1, row).is_some());
}

/// #2751: a wheel step and a click read in the same burst: the click meets
/// the rows the last frame drew, not the ones the wheel has moved there
/// before the next frame.
#[test]
fn a_click_after_a_wheel_step_meets_the_drawn_rows() {
    let tmp = TempDir::new().unwrap();
    let mut panel = make_panel_with_hits(&tmp, 100);
    draw_rect(&mut panel, &ViewCx::default(), 60, 30);
    let y = panel.last_inner.y + panel.results_start_offset + 1;
    let drawn = panel.hit_at_y(y);
    assert!(drawn.is_some(), "a row is drawn there");
    let before = panel.scroll;
    panel.scroll_down(3);
    assert!(panel.scroll > before, "the wheel scrolled the rows");
    assert_eq!(panel.hit_at_y(y), drawn, "the row drawn there");
}

/// #1175 / #1005: empty queries match nothing, ordinary pasted newlines are
/// dropped at the input boundary, deliberate Ctrl+Enter newlines and trailing
/// spaces in a query are honoured during search and Replace All, and multi-file
/// replacement rewrites every distinct hit file.
#[test]
fn replace_all_and_query_whitespace_handling() {
    let tmp = srch_workspace();
    assert!(search_workspace(tmp.path(), "", SearchOpts::default()).is_empty());

    let mut panel = SearchPanel::new(tmp.path().to_path_buf());
    panel.insert_str("returned\n");
    assert_eq!(panel.query, "returned");
    panel.run_query();
    assert_eq!(panel.hits.len(), 1);
    panel.clear_all();
    panel.replace = "x".into();
    assert_eq!(panel.replace_all_on_disk(), 0);

    // Deliberate trailing newline via Ctrl+Enter matches only at line end.
    let boundary_tmp = TempDir::new().unwrap();
    write(&boundary_tmp.path().join("f.txt"), "foo\nfoobar\n");
    let mut boundary_panel = SearchPanel::new(boundary_tmp.path().to_path_buf());
    boundary_panel.insert_str("foo");
    boundary_panel.insert_query_break();
    assert_eq!(boundary_panel.query, "foo\n");
    boundary_panel.replace = "baz\n".into();
    boundary_panel.run_query();
    assert_eq!(boundary_panel.hits.len(), 1);
    assert_eq!(boundary_panel.count_replacements(&HashSet::new()), (1, 1));
    assert_eq!(boundary_panel.replace_all_on_disk(), 1);
    assert_eq!(
        fs::read_to_string(boundary_tmp.path().join("f.txt")).unwrap(),
        "baz\nfoobar\n"
    );

    panel.query = "return ".into();
    panel.replace = "yield ".into();
    panel.run_query();
    assert_eq!(panel.count_replacements(&HashSet::new()), (1, 1));
    assert_eq!(panel.replace_all_on_disk(), 1);
    assert_eq!(
        fs::read_to_string(tmp.path().join("app.py")).unwrap(),
        "def run(value):\n    returned = value\n    yield value\n"
    );
    assert_eq!(
        replace_in_text(
            "returned\nreturn x\n",
            "return ",
            "yield ",
            SearchOpts::default()
        ),
        Some((String::from("returned\nyield x\n"), 1))
    );

    // Multi-file replacement across distinct files.
    let multi = TempDir::new().unwrap();
    write(&multi.path().join("a.txt"), "foo foo\n");
    write(&multi.path().join("b.txt"), "foo\n");
    let mut panel = SearchPanel::new(multi.path().to_path_buf());
    panel.query = "foo".into();
    panel.replace = "bar".into();
    panel.run_query();
    assert_eq!(panel.replace_all_on_disk(), 3);
    assert_eq!(
        fs::read_to_string(multi.path().join("a.txt")).unwrap(),
        "bar bar\n"
    );
    assert_eq!(
        fs::read_to_string(multi.path().join("b.txt")).unwrap(),
        "bar\n"
    );
}

#[test]
fn replace_all_refuses_a_failed_snapshot_or_a_save_during_the_checkpoint() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("data.txt");
    write(&file, "before\n");
    let mut panel = SearchPanel::new(dir.path().to_path_buf());
    panel.query = "before".into();
    panel.replace = "after".into();
    panel.run_query();
    let skip = HashSet::new();
    let report = panel.replace_all_skipping_with_snapshot(&skip, |_, _| None);
    assert_eq!(report.no_snapshot, std::slice::from_ref(&file));
    assert_eq!(report.replaced, 0);
    assert_eq!(fs::read(&file).unwrap(), b"before\n");
    let report = panel.replace_all_skipping_with_snapshot(&skip, |path, _| {
        write(path, "edited\n");
        Some(5)
    });
    assert_eq!(report.failed, std::slice::from_ref(&file));
    assert!(report.undo_files.is_empty());
    assert_eq!(fs::read(&file).unwrap(), b"edited\n");
}

#[cfg(unix)]
#[test]
fn replace_all_deduplicates_aliases_respects_dirty_targets_and_skips_escaping_links() {
    use std::os::unix::fs::symlink;
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("ws");
    fs::create_dir(&root).unwrap();
    let target = root.join("real.txt");
    let alias = root.join("alias.txt");
    let outside = dir.path().join("outside.txt");
    write(&target, "red\n");
    write(&outside, "red\n");
    symlink(&target, &alias).unwrap();
    symlink(&outside, root.join("external.txt")).unwrap();
    let mut panel = SearchPanel::new(root.clone());
    panel.query = "red".into();
    panel.replace = "redder".into();
    panel.run_query();
    assert_eq!(panel.hits.len(), 3);
    assert_eq!(panel.count_replacements(&HashSet::new()), (1, 1));
    let dirty = HashSet::from([alias.clone()]);
    let skipped = panel.replace_all_skipping(&dirty);
    assert_eq!(skipped.skipped, std::slice::from_ref(&alias));
    assert_eq!(skipped.outside, [root.join("external.txt")]);
    assert_eq!(fs::read_to_string(&target).unwrap(), "red\n");
    let report = panel.replace_all_skipping(&HashSet::new());
    assert_eq!(report.replaced, 1);
    assert_eq!(fs::read_to_string(&target).unwrap(), "redder\n");
    assert_eq!(fs::read_to_string(&outside).unwrap(), "red\n");
    assert!(alias.is_symlink());

    // Retargeting a previously searched alias into `.git/` before confirmation
    // must be rejected so Replace All never rewrites VCS metadata.
    write(&target, "blue\n");
    let git_dir = root.join(".git");
    fs::create_dir(&git_dir).unwrap();
    let git_cfg = git_dir.join("config");
    write(&git_cfg, "red\n");
    fs::remove_file(&alias).unwrap();
    symlink(&git_cfg, &alias).unwrap();
    let vcs_report = panel.replace_all_skipping(&HashSet::new());
    assert_eq!(vcs_report.replaced, 0);
    assert_eq!(vcs_report.failed, std::slice::from_ref(&alias));
    assert_eq!(fs::read_to_string(&git_cfg).unwrap(), "red\n");
}

/// #860: result rows drop leading context (plainly, without `…`, and whole
/// glyphs for wide CJK characters) only when the match sits past the sidebar
/// width, keeping in-bounds and exact-edge matches intact and showing replace
/// previews beside distant matches.
#[test]
fn result_row_trims_leading_context_only_when_match_overflows() {
    let tmp = TempDir::new().unwrap();
    // 40 wide: 38 inside the border, " a.txt:1: " takes 10, 28 remain.
    let near = "note,date,category,amount,description,payee";
    let edge = "date,category,amount,xxxnote,payee,description";
    assert_eq!(edge.find("note").unwrap() + 4, 28, "ends on edge");
    write(&tmp.path().join("a.txt"), &format!("{near}\n"));
    write(&tmp.path().join("b.txt"), &format!("{edge}\n"));
    write(
        &tmp.path().join("c.txt"),
        "date,category,amount,description,payee,note\n",
    );
    write(
        &tmp.path().join("d.txt"),
        "日本語のテキストが長く続いた後にnoteがある\n",
    );

    let mut panel = SearchPanel::new(tmp.path().to_path_buf());
    panel.query = "note".into();
    panel.run_query();
    let buf = render_panel(&mut panel, &ViewCx::default(), 40);

    assert_eq!(
        result_row(&buf, "a.txt:1:"),
        format!("a.txt:1: {}", &near[..28])
    );
    assert_eq!(
        result_row(&buf, "b.txt:1:"),
        format!("b.txt:1: {}", &edge[..28])
    );
    for file in ["c.txt:1:", "d.txt:1:"] {
        let row = result_row(&buf, file);
        assert!(row.contains("note"), "{file}: {row:?}");
        assert!(row.starts_with(&format!("{file} ")), "{file}: {row:?}");
        assert!(!row.contains('…'), "{file}: no ellipsis in {row:?}");
    }

    // Replace preview stays visible beside an overflowed match.
    panel.replace_open = true;
    panel.replace = "memo".into();
    let buf = draw_rect(&mut panel, &ViewCx::default(), 40, 16);
    let row = result_row(&buf, "c.txt:1:");
    assert!(
        row.contains("notememo"),
        "match and replacement both show: {row:?}"
    );
}

#[test]
fn multiline_preview_uses_the_recorded_span_and_keeps_crlf_on_one_row() {
    let tmp = TempDir::new().unwrap();
    write(
        &tmp.path().join("a.txt"),
        "unrelated long prefix before foo\r\nbar\r\n",
    );
    let mut panel = SearchPanel::new(tmp.path().to_path_buf());
    panel.opts.use_regex = true;
    panel.query = r"(foo)\r?\n(bar)".into();
    panel.run_query();
    panel.replace_open = true;
    panel.replace = "$2-$1".into();
    let buf = draw_rect(&mut panel, &ViewCx::default(), 40, 16);
    let row = result_row(&buf, "a.txt:1-2:");
    assert!(row.contains("foo↵barbar-foo"), "{row:?}");

    let span = panel.hits[0].multiline.as_mut().unwrap();
    span.clipped = true;
    let buf = draw_rect(&mut panel, &ViewCx::default(), 40, 16);
    let row = result_row(&buf, "a.txt:1-2:");
    assert!(
        row.contains("foo↵bar") && !row.contains("bar-foo"),
        "{row:?}"
    );
}

/// Croft Loch: result rows follow the ink ramp and full-width selected band
/// (with `ROW_BAR` when focused, greyed without focus), line numbers stay
/// readable (>= 3:1 contrast), and hovering an unselected row applies the
/// neutral hover lift (including under its match tint).
#[test]
fn croft_loch_result_rows_band_hover_and_line_number_contrast() {
    use crate::theme::{contrast_ratio, tones};
    use crate::widgets::surface::{ROW_BAR, match_style, selected_row_fill};

    let rgb = |c: Color| match c {
        Color::Rgb(r, g, b) => (r, g, b),
        other => panic!("an RGB colour, not {other:?}"),
    };
    let tmp = TempDir::new().unwrap();
    let mut panel = loch_results_panel(&tmp);
    let t = tones(crate::theme::Theme::default()).unwrap();

    let focused_cx = ViewCx {
        focused: true,
        ..ViewCx::default()
    };
    let buf = render_panel(&mut panel, &focused_cx, 40);
    let band = crate::gradient::rgb_color(selected_row_fill(t, t.chrome, true));

    let (x, y) = cell_of(&buf, "a.rs:1:");
    let area = panel.last_area;
    assert_eq!(buf[(area.x, y)].symbol(), ROW_BAR);
    assert_eq!(buf[(area.x, y)].fg, t.accent());
    let right = panel.last_inner.x + panel.last_inner.width - 1;
    for col in area.x..=right {
        if (x + 12..x + 18).contains(&col) {
            continue;
        }
        assert_eq!(buf[(col, y)].bg, band, "band spans row ({col})");
    }
    assert_eq!(buf[(x, y)].fg, t.text());
    assert!(!buf[(x, y)].modifier.contains(Modifier::BOLD));
    assert_eq!(buf[(x + 5, y)].fg, t.muted());
    assert_eq!(buf[(x + 8, y)].fg, t.text());

    let (x2, y2) = cell_of(&buf, "a.rs:2:");
    assert_eq!(buf[(x2, y2)].fg, t.text());
    assert_eq!(buf[(x2, y2)].bg, t.chrome());
    assert_eq!(buf[(x2 + 5, y2)].fg, t.muted());
    assert_eq!(buf[(x2 + 8, y2)].fg, t.muted());
    assert_ne!(buf[(area.x, y2)].symbol(), ROW_BAR);

    // Line numbers maintain >= 3:1 contrast focused and unfocused.
    for focused in [true, false] {
        let cx = ViewCx {
            focused,
            ..ViewCx::default()
        };
        let buf = render_panel(&mut panel, &cx, 40);
        if !focused {
            let (_, sy) = cell_of(&buf, "a.rs:1:");
            assert_ne!(buf[(area.x, sy)].symbol(), ROW_BAR, "no bar unfocused");
            assert_eq!(
                buf[(area.x + 3, sy)].bg,
                crate::gradient::rgb_color(selected_row_fill(t, t.chrome, false))
            );
        }
        for label in ["a.rs:1:", "a.rs:2:"] {
            let (lx, ly) = cell_of(&buf, label);
            let digit = &buf[(lx + 5, ly)];
            assert_eq!(digit.symbol(), &label[5..6]);
            assert_ne!(digit.fg, t.faint(), "{label} focused={focused}");
            let ratio = contrast_ratio(rgb(digit.fg), rgb(digit.bg));
            assert!(ratio >= 3.0, "{label} focused={focused}: {ratio:.2}:1");
        }
    }

    // Hovered unselected row takes neutral lift and tints its match over it.
    let hover_cx = ViewCx {
        pointer: Some((x2, y2)),
        ..ViewCx::default()
    };
    let buf = render_panel(&mut panel, &hover_cx, 40);
    let lift = t.hover_on(t.chrome);
    assert_eq!(buf[(x2, y2)].bg, lift);
    assert_eq!(buf[(x2, y2)].fg, t.text());
    assert_eq!(
        buf[(x2 + 12, y2)].bg,
        match_style(Style::default().bg(lift), t, hover_cx.theme, false)
            .bg
            .unwrap()
    );
}

/// Croft Loch: matches wear the amber tint over their row fill (>= 4.5:1
/// contrast, never solid yellow or bold), and summary/title/query/placeholder
/// inks follow the ink ramp.
#[test]
fn croft_loch_matches_summary_and_title_styling() {
    use crate::theme::{contrast_ratio, tones};
    use crate::widgets::surface::{match_style, selected_row_fill};

    let tmp = TempDir::new().unwrap();
    let mut panel = loch_results_panel(&tmp);
    let focused_cx = ViewCx {
        focused: true,
        ..ViewCx::default()
    };
    let t = tones(focused_cx.theme).unwrap();
    let buf = render_panel(&mut panel, &focused_cx, 40);
    let band = crate::gradient::rgb_color(selected_row_fill(t, t.chrome, true));
    let tint = |row: Color, active: bool| {
        match_style(Style::default().bg(row), t, focused_cx.theme, active)
            .bg
            .unwrap()
    };

    for (label, row, active) in [("a.rs:1:", band, true), ("a.rs:2:", t.chrome(), false)] {
        let (x, y) = cell_of(&buf, label);
        let first = x + 12; // past "a.rs:N: let "
        for col in first..first + 6 {
            let cell = &buf[(col, y)];
            assert_eq!(cell.symbol(), &"needle"[usize::from(col - first)..][..1]);
            assert_eq!(cell.bg, tint(row, active), "{label} match cell {col}");
            assert_ne!(cell.bg, Color::Rgb(0xff, 0xd7, 0x4a));
            assert!(!cell.modifier.contains(Modifier::BOLD));
            let (Color::Rgb(fr, fg, fb), Color::Rgb(br, bg, bb)) = (cell.fg, cell.bg) else {
                panic!("RGB inks: {cell:?}");
            };
            assert!(contrast_ratio((fr, fg, fb), (br, bg, bb)) >= 4.5);
        }
        assert_eq!(buf[(first + 6, y)].bg, row, "tint stops at match end");
    }

    // Summary, title, query text, and empty placeholder inks.
    let (sx, sy) = cell_of(&buf, "2 results in 1 file");
    assert_eq!(buf[(sx, sy)].fg, t.text());
    assert_eq!(buf[(sx + 2, sy)].fg, t.muted());
    assert_eq!(buf[(sx + 13, sy)].fg, t.text());
    assert!(!buf[(sx + 2, sy)].modifier.contains(Modifier::ITALIC));

    let (tx, ty) = cell_of(&buf, "SEARCH");
    assert_eq!(buf[(tx, ty)].fg, t.strong());
    assert!(!buf[(tx, ty)].modifier.contains(Modifier::BOLD));

    let (qx, qy) = cell_of(&buf, "needle");
    assert!(qy < sy, "query field sits above summary");
    assert_eq!(buf[(qx, qy)].fg, t.text());

    let buf = render_panel(&mut panel, &ViewCx::default(), 40);
    assert_eq!(buf[(tx, ty)].fg, t.muted());

    panel.query.clear();
    let buf = render_panel(&mut panel, &ViewCx::default(), 40);
    let (px, py) = cell_of(&buf, "Search");
    assert_eq!(buf[(px, py)].fg, t.muted());
}

/// Legacy themes retain their distinct styling: Croft Black keeps the bold
/// white teal chip and gold match block (no `ROW_BAR`), and Croft Dark Blue
/// lifts hovered unselected rows with its hover fill.
#[test]
fn legacy_theme_result_rows_hover_and_match_styling() {
    let tmp = TempDir::new().unwrap();

    // Croft Black selected file chip + gold match highlight.
    let mut panel = loch_results_panel(&tmp);
    let black = ViewCx {
        theme: crate::theme::Theme::BLACK,
        focused: true,
        ..ViewCx::default()
    };
    let buf = render_panel(&mut panel, &black, 40);
    let (x, y) = cell_of(&buf, "a.rs:1:");
    let chip = crate::gradient::rgb_color(crate::gradient::POPUP_SEL_BG);
    assert_eq!(buf[(x, y)].bg, chip);
    assert_eq!(buf[(x, y)].fg, Color::White);
    assert!(buf[(x, y)].modifier.contains(Modifier::BOLD));
    assert_ne!(buf[(x + 5, y)].bg, chip, "only filename wears the chip");
    assert_eq!(buf[(x + 12, y)].bg, Color::Rgb(0xff, 0xd7, 0x4a));
    assert_eq!(buf[(x + 12, y)].fg, Color::Black);
    assert_ne!(
        buf[(panel.last_area.x, y)].symbol(),
        crate::widgets::surface::ROW_BAR
    );

    // Croft Dark Blue hover lift on unselected result row.
    let mut panel = make_panel_with_hits(&tmp, 20);
    panel.selected = 0;
    panel.scroll = 0;
    let row_y = 1 + 7 + 1;
    let dark_blue = ViewCx {
        theme: crate::theme::Theme::DARK_BLUE,
        pointer: Some((1, row_y)),
        ..ViewCx::default()
    };
    let buf = draw_rect(&mut panel, &dark_blue, 60, 30);
    assert_eq!(
        buf[(1, row_y)].bg,
        Color::Rgb(0x2b, 0x31, 0x42),
        "hovered unselected result row wears Croft Dark hover lift"
    );
}

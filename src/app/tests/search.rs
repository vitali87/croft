//! Workspace search, find and replace, and the editor's find overlay.

use super::*;

/// Opening a global-search hit focuses the editor, marks the active match for
/// orange highlighting, and scrolls a fresh (never-drawn) file to the hit line.
#[test]
fn opening_a_search_hit_focuses_editor_marks_active_match_and_scrolls_into_view() {
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("long.rs");
    let body: String = (0..220)
        .map(|i| {
            if i == 199 {
                String::from("let alpha = alpha + 1;\n")
            } else {
                format!("let filler_{i} = 0;\n")
            }
        })
        .collect();
    std::fs::write(&f, body).unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.set_sidebar_view(SidebarView::Search);
    app.search.query = String::from("alpha");
    app.search.run_query();
    assert!(
        matches!(app.focus, Pane::Tree),
        "precondition: search holds focus"
    );
    let hit = app.search.selected_hit().cloned().expect("a hit");
    app.open_search_hit(&hit);
    assert!(
        matches!(app.focus, Pane::Editor),
        "opening a search result must hand keyboard focus to the editor"
    );
    assert!(!side_view_has_keys(&app, SidebarView::Search));
    assert_eq!(
        app.editor.active_search_match,
        Some((199, 4, 5)),
        "opening a global-search hit must mark the first match on the line as active"
    );
    assert_eq!(app.editor.cursor_row, 199);
    assert!(
        app.editor.scroll > 150 && app.editor.scroll <= 199,
        "a hit on line 200 of an undrawn file must scroll into view, got scroll {}",
        app.editor.scroll
    );
}

#[test]
fn ctrl_enter_in_search_matches_across_lines_and_jumps_to_the_exact_occurrence() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("repeat.txt");
    std::fs::write(&path, "header\né cat cat\ndog\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.set_sidebar_view(SidebarView::Search);
    app.search.insert_str("cat");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::CONTROL))
        .unwrap();
    app.search.insert_str("dog");
    assert_eq!(app.search.query, "cat\ndog");
    app.search.run_query();
    let hit = app.search.selected_hit().cloned().unwrap();
    app.open_search_hit(&hit);
    assert_eq!(app.editor.active_search_match, Some((1, 6, 3)));
    assert_eq!(app.editor.cursor_col, 6);
}

/// Key predicates for jumping to Search (`Ctrl/Cmd+Shift+F`) and pasting into
/// Search (`Cmd+V`, `Ctrl+V`, `^V`).
#[test]
fn search_jump_and_paste_key_predicates() {
    for (label, code, mods, want) in [
        (
            "Ctrl+Shift+F",
            KeyCode::Char('F'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
            true,
        ),
        (
            "Cmd+Shift+F",
            KeyCode::Char('F'),
            KeyModifiers::SUPER | KeyModifiers::SHIFT,
            true,
        ),
        ("plain f", KeyCode::Char('f'), KeyModifiers::NONE, false),
    ] {
        assert_eq!(is_search_jump_key(key(code, mods)), want, "{label}");
    }
    for (label, code, mods, want) in [
        ("Cmd+V", KeyCode::Char('v'), KeyModifiers::SUPER, true),
        ("Ctrl+V", KeyCode::Char('v'), KeyModifiers::CONTROL, true),
        (
            "Ctrl+V raw byte",
            KeyCode::Char('\u{16}'),
            KeyModifiers::NONE,
            true,
        ),
        ("plain v", KeyCode::Char('v'), KeyModifiers::NONE, false),
        ("Cmd+A", KeyCode::Char('a'), KeyModifiers::SUPER, false),
    ] {
        assert_eq!(is_search_paste_key(key(code, mods)), want, "{label}");
    }
}

/// Activating Search focuses the search input (leaving Terminal/Explorer
/// unfocused), cycling focus clears the search focus flag, and reactivating
/// Search selects the previous query so typing replaces it.
#[test]
fn activating_and_cycling_search_focus_and_replacing_previous_query() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.show_terminal = true;
    app.focus_pane(Pane::Terminal);
    app.handle_key(key(
        KeyCode::Char('F'),
        KeyModifiers::SUPER | KeyModifiers::SHIFT,
    ))
    .unwrap();
    assert!(app.focus == Pane::Tree);
    assert!(side_view_has_keys(&app, SidebarView::Search));
    assert!(!side_view_has_keys(&app, SidebarView::Explorer));
    assert!(!app.terminal().focused);

    app.search.query = String::from("oldterm");
    app.search.clear_selection();
    app.cycle_focus();
    assert!(!side_view_has_keys(&app, SidebarView::Search));

    app.focus_pane(Pane::Editor);
    app.handle_key(key(
        KeyCode::Char('F'),
        KeyModifiers::SUPER | KeyModifiers::SHIFT,
    ))
    .unwrap();
    app.handle_key(key(KeyCode::Char('x'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(
        app.search.query, "x",
        "the previous query was selected, so the first keystroke replaces it"
    );
}

/// Editing shortcuts (`Cmd+A`, `Cmd+V`) route to Search only while the search
/// input holds focus, never stealing them from a focused Terminal.
#[test]
fn search_shortcuts_route_to_search_only_when_focused_and_not_from_terminal() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.clipboard_reader = || Some(String::from("needle"));
    app.set_sidebar_view(SidebarView::Search);
    assert!(
        app.focus == Pane::Tree,
        "Search view focuses the side panel"
    );
    app.search.query = String::from("alpha");
    app.handle_key(key(KeyCode::Char('a'), KeyModifiers::SUPER))
        .unwrap();
    assert_eq!(app.search.selection_range(), Some((0, 5)));

    app.search.query.clear();
    app.search.clear_selection();
    app.handle_key(key(KeyCode::Char('v'), KeyModifiers::SUPER))
        .unwrap();
    assert_eq!(app.search.query, "needle");

    app.show_terminal = true;
    app.focus_pane(Pane::Terminal);
    app.search.query = String::from("alpha");
    app.search.clear_selection();
    app.handle_key(key(KeyCode::Char('a'), KeyModifiers::SUPER))
        .unwrap();
    assert_eq!(
        app.search.selection_range(),
        None,
        "Cmd+A must act on the focused terminal, not the search query"
    );
    app.search.query.clear();
    app.handle_key(key(KeyCode::Char('v'), KeyModifiers::SUPER))
        .unwrap();
    assert_eq!(
        app.search.query, "",
        "Cmd+V must paste into the focused terminal, not leak into the search query"
    );
}

/// A visible Search sidebar does not steal `Cmd+X`, `Cmd+V`, or bracketed paste
/// from a focused editor.
#[test]
fn search_visible_does_not_steal_cut_or_paste_from_focused_editor() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.clipboard_reader = || Some(String::from(" gamma"));
    app.set_sidebar_view(SidebarView::Search);
    app.focus_pane(Pane::Editor);
    app.search.query = String::from("needle");
    app.editor.lines = vec![String::from("alpha")];
    app.editor.cursor_row = 0;
    app.editor.cursor_col = 5;

    app.handle_paste(" beta");
    assert_eq!(app.editor.lines, [String::from("alpha beta")]);
    assert_eq!(app.search.query, "needle");

    app.handle_key(key(KeyCode::Char('v'), KeyModifiers::SUPER))
        .unwrap();
    assert_eq!(app.editor.lines, [String::from("alpha beta gamma")]);
    assert_eq!(app.search.query, "needle");

    app.editor.select_all();
    app.handle_key(key(KeyCode::Char('x'), KeyModifiers::SUPER))
        .unwrap();
    assert_eq!(app.editor.lines, [String::new()]);
    assert_eq!(app.search.query, "needle");
}

/// Global Search inputs support caret navigation, word editing, `Cmd+A/C/X`,
/// per-field carets, caret-aware paste, and arrow editing in Include (#1729, #2009).
#[test]
fn search_input_caret_selection_and_editing_shortcuts() {
    use crate::widgets::search::SearchField;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.set_sidebar_view(SidebarView::Search);
    app.search.query = String::from("helo world");
    for _ in 0..7 {
        app.handle_search_key(key(KeyCode::Left, KeyModifiers::NONE));
    }
    app.handle_search_key(key(KeyCode::Char('l'), KeyModifiers::NONE));
    assert_eq!(app.search.query, "hello world");
    assert_eq!(app.search.caret(), 4);
    app.handle_search_key(key(KeyCode::Delete, KeyModifiers::NONE));
    assert_eq!(app.search.query, "hell world");
    app.handle_search_key(key(KeyCode::Backspace, KeyModifiers::NONE));
    assert_eq!(app.search.query, "hel world");
    app.handle_search_key(key(KeyCode::Home, KeyModifiers::NONE));
    app.handle_search_key(key(KeyCode::Char('>'), KeyModifiers::NONE));
    assert_eq!(app.search.query, ">hel world");
    app.handle_search_key(key(KeyCode::End, KeyModifiers::NONE));
    app.handle_search_key(key(KeyCode::Char('!'), KeyModifiers::NONE));
    assert_eq!(app.search.query, ">hel world!");
    app.handle_search_key(key(KeyCode::Left, KeyModifiers::CONTROL));
    assert_eq!(app.search.caret(), 5, "before `world`");
    app.handle_search_key(key(KeyCode::Backspace, KeyModifiers::CONTROL));
    assert_eq!(app.search.query, ">world!");
    assert_eq!(app.search.caret(), 1);

    // Cmd+A selects all, Cmd+C keeps text, Cmd+X cuts it, typing replaces it,
    // and Left drops the selection.
    app.search.query = String::from("alpha");
    app.handle_search_key(key(KeyCode::Char('a'), KeyModifiers::SUPER));
    assert_eq!(app.search.selection_range(), Some((0, 5)));
    app.handle_search_key(key(KeyCode::Char('c'), KeyModifiers::SUPER));
    assert_eq!(app.search.query, "alpha", "copy is non-destructive");
    app.handle_search_key(key(KeyCode::Char('x'), KeyModifiers::SUPER));
    assert_eq!(app.search.query, "");
    assert_eq!(app.search.selection_range(), None);

    app.search.query = String::from("alpha");
    app.handle_search_key(key(KeyCode::Char('a'), KeyModifiers::SUPER));
    app.handle_search_key(key(KeyCode::Char('b'), KeyModifiers::NONE));
    assert_eq!(app.search.query, "b");
    assert_eq!(app.search.caret(), 1);
    app.handle_search_key(key(KeyCode::Char('a'), KeyModifiers::SUPER));
    app.handle_search_key(key(KeyCode::Left, KeyModifiers::NONE));
    assert_eq!(app.search.selection_range(), None);

    // Per-field carets and caret-aware paste across Query and Replace.
    app.search.query = String::from("ac");
    app.handle_search_key(key(KeyCode::End, KeyModifiers::NONE));
    app.handle_search_key(key(KeyCode::Left, KeyModifiers::NONE));
    app.paste_clipboard_into_search(Some("b"));
    assert_eq!(app.search.query, "abc");
    assert_eq!(app.search.caret(), 2);
    app.search.open_replace();
    app.search.focus_field(SearchField::Replace);
    app.handle_search_key(key(KeyCode::Char('x'), KeyModifiers::NONE));
    app.handle_search_key(key(KeyCode::Char('z'), KeyModifiers::NONE));
    app.handle_search_key(key(KeyCode::Left, KeyModifiers::NONE));
    app.handle_search_key(key(KeyCode::Char('y'), KeyModifiers::NONE));
    assert_eq!(app.search.replace, "xyz");
    app.search.focus_field(SearchField::Query);
    assert_eq!(app.search.caret(), 2, "the query's caret did not move");

    // End-to-end arrow editing inside "files to include" through `handle_key`.
    app.focus_pane(Pane::Tree);
    app.search.toggle_details();
    app.search.focus_field(SearchField::Include);
    type_keys(&mut app, "src/.rs");
    for _ in 0..3 {
        app.handle_key(key(KeyCode::Left, KeyModifiers::NONE))
            .unwrap();
    }
    type_char(&mut app, '*');
    assert_eq!(app.search.include, "src/*.rs");
    app.handle_key(key(KeyCode::Home, KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Delete, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.search.include, "rc/*.rs");
    app.handle_key(key(KeyCode::End, KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Backspace, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.search.include, "rc/*.r");
}

/// Bracketed paste (including newline stripping and focused-field caret
/// insertion), clipboard paste diagnostics, and unmatched-Cmd breadcrumbs in
/// Search.
#[test]
fn search_paste_bracketed_clipboard_and_diagnostics() {
    use crate::widgets::search::SearchField;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.set_sidebar_view(SidebarView::Search);
    app.search.query = String::from("foo");
    app.handle_paste("bar");
    assert_eq!(app.search.query, "foobar");

    app.search.query.clear();
    app.handle_paste("hello\nworld\r\n");
    assert_eq!(app.search.query, "helloworld");

    app.search.query = String::from("query");
    app.search.replace = String::from("ac");
    app.search.focus_field(SearchField::Replace);
    app.search.move_caret(|_, _| 1);
    app.handle_paste("b");
    assert_eq!(
        app.search.replace, "abc",
        "the paste lands in Replace, at its caret"
    );
    assert_eq!(app.search.query, "query", "and never in the Query field");

    app.search.focus_field(SearchField::Query);
    app.search.query = String::from("foo");
    app.paste_clipboard_into_search(Some("BAR"));
    assert_eq!(app.search.query, "fooBAR");

    app.status.clear();
    app.paste_clipboard_into_search(None);
    assert_eq!(app.search.query, "fooBAR");
    assert!(
        app.status.to_lowercase().contains("clipboard"),
        "expected clipboard diagnostic on None, got: {:?}",
        app.status
    );

    app.status.clear();
    app.paste_clipboard_into_search(Some(""));
    assert!(
        app.status.to_lowercase().contains("clipboard"),
        "expected clipboard diagnostic on empty text, got: {:?}",
        app.status
    );

    app.handle_search_key(key(KeyCode::Char('q'), KeyModifiers::SUPER));
    assert!(
        app.status.contains("Cmd+"),
        "expected unhandled-cmd diagnostic, got: {:?}",
        app.status
    );
}

/// Overflowing search results paint a scrollbar, respond to wheel scroll up and
/// down, and clicking the Paste button invokes the clipboard paste path.
#[test]
fn search_panel_scrollbar_wheel_and_paste_button_click() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.set_sidebar_view(SidebarView::Search);
    app.show_tree = true;
    app.search.hits = (0..500)
        .map(|i| crate::search::SearchHit {
            multiline: None,
            path: tmp.path().join("a.txt"),
            line_no: i + 1,
            line_text: format!("line {i}"),
            matches: 1,
        })
        .collect();
    let area = Rect {
        x: 0,
        y: 0,
        width: 60,
        height: 30,
    };
    let mut buf = ratatui::buffer::Buffer::empty(area);
    app.search
        .draw(&crate::widgets::view_cx::ViewCx::default(), area, &mut buf);
    assert!(
        app.search.last_scrollbar.width > 0 && app.search.last_scrollbar.height > 0,
        "scrollbar rect must be tracked when results overflow the viewport"
    );

    app.search.scroll = 0;
    app.search.selected = 0;
    app.handle_mouse(crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::ScrollDown,
        column: 30,
        row: 15,
        modifiers: KeyModifiers::NONE,
    });
    assert!(
        app.search.scroll > 0,
        "wheel-down on the search panel must advance the result list scroll"
    );
    let after_down = app.search.scroll;
    app.handle_mouse(crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::ScrollUp,
        column: 30,
        row: 15,
        modifiers: KeyModifiers::NONE,
    });
    assert!(
        app.search.scroll < after_down,
        "wheel-up must reduce the scroll back toward the top"
    );

    app.tree.last_area = area;
    app.search.paste_button_x = 40;
    app.search.paste_button_y = 1;
    app.search.paste_button_w = 5;
    let original_status = app.status.clone();
    app.handle_mouse(mouse(
        crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
        42,
        1,
    ));
    assert_ne!(
        app.status, original_status,
        "click on Paste button must invoke the clipboard paste path"
    );
}

#[test]
fn double_clicking_a_search_hit_pins_the_tab_so_the_next_hit_opens_beside_it() {
    // Search results must mirror the Explorer's preview/pin gesture: a
    // single click opens the hit in the replaceable preview slot, a
    // double-click pins it so navigating to the next result opens a NEW
    // preview tab beside it instead of replacing the file under review.
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("a.txt"), "needle a\n").unwrap();
    std::fs::write(tmp.path().join("b.txt"), "needle b\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.set_sidebar_view(SidebarView::Search);
    app.search.query = String::from("needle");
    app.search.run_query();
    assert_eq!(app.search.hits.len(), 2, "precondition: one hit per file");
    app.search.last_area = Rect {
        x: 0,
        y: 0,
        width: 60,
        height: 20,
    };
    app.search.last_inner = Rect {
        x: 1,
        y: 1,
        width: 58,
        height: 18,
    };
    // Result rows start 5 rows below the inner top (header + blank + single-row
    // query field + separator + caption), matching SearchPanel::hit_at_y.
    let first_hit_row = app.search.last_inner.y + 5;
    let click = |row: u16| crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
        column: 5,
        row,
        modifiers: KeyModifiers::NONE,
    };
    let first_path = app.search.hits[0].path.clone();
    let second_path = app.search.hits[1].path.clone();

    app.handle_mouse(click(first_hit_row));
    assert!(
        app.editor.editors[app.editor.active_index()].preview,
        "a single click on a search hit opens it as a preview tab"
    );
    app.handle_mouse(click(first_hit_row));
    assert!(
        !app.editor.editors[app.editor.active_index()].preview,
        "a second click on the same hit within the double-click window must pin the tab"
    );

    app.handle_mouse(click(first_hit_row + 1));
    let paths: Vec<_> = app
        .editor
        .editors
        .iter()
        .filter_map(|e| e.path.clone())
        .collect();
    assert!(
        paths.contains(&first_path) && paths.contains(&second_path),
        "after pinning the first hit, opening the second must keep both files open (got {paths:?})"
    );
    assert!(
        app.editor.editors[app.editor.active_index()].preview,
        "the second hit lands in a fresh preview tab beside the pinned one"
    );
}

fn point_at(app: &mut App, (column, row): (u16, u16)) {
    app.handle_mouse(crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::Moved,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    });
}

/// #2008: hovering a search result arms a tooltip with its full path (clearing
/// when hidden) and follows the row under a resting pointer across scrolling,
/// streaming hits, clearing, and refilling.
#[test]
fn search_result_tooltip_shows_full_path_and_follows_moving_rows() {
    use crate::search::{SearchEvent, SearchHit};
    let tmp = tempfile::tempdir().unwrap();
    for dir in ["one", "two"] {
        std::fs::create_dir_all(tmp.path().join(dir)).unwrap();
        std::fs::write(tmp.path().join(dir).join("mod.rs"), "needle\n").unwrap();
    }
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.set_sidebar_view(SidebarView::Search);
    app.search.query = String::from("needle");
    app.search.run_query();
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let rows: Vec<(u16, u16)> = {
        let buf = term.backend().buffer();
        (0..buf.area.height)
            .filter_map(|y| {
                let line: String = (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect();
                line.find("mod.rs:1:")
                    .map(|at| (line[..at].chars().count() as u16 + 1, y))
            })
            .collect()
    };
    assert_eq!(rows.len(), 2, "precondition: one row per mod.rs");
    let canon = |dir: &str| {
        let path = &app.search.hits[usize::from(dir == "two")].path;
        assert!(path.ends_with(format!("{dir}/mod.rs")));
        path.display().to_string()
    };
    let (one, two) = (canon("one"), canon("two"));
    point_at(&mut app, rows[0]);
    assert_eq!(app.ui_tooltip_label.as_deref(), Some(one.as_str()));
    point_at(&mut app, rows[1]);
    assert_eq!(app.ui_tooltip_label.as_deref(), Some(two.as_str()));
    app.show_tree = false;
    point_at(&mut app, rows[0]);
    assert_eq!(app.ui_tooltip_label, None);

    // Now test moving rows under a resting pointer: wheel scroll, streamed hit,
    // clear, and refill.
    let hit = |name: &str| SearchHit {
        multiline: None,
        path: tmp.path().join(name).join("mod.rs"),
        line_no: 1,
        line_text: String::from("needle"),
        matches: 1,
    };
    app.show_tree = true;
    app.search.hits.clear();
    app.search.scroll = 0;
    app.search
        .add_hits((0..60).map(|i| hit(&format!("f{i:02}"))).collect());
    term.draw(|f| app.render(f)).unwrap();
    let inner = app.search.last_inner;
    let cell = (inner.x + 3, inner.y + app.search.results_start_offset + 2);
    let row_path = |app: &App| {
        app.search.hits[app.search.scroll + 2]
            .path
            .display()
            .to_string()
    };
    point_at(&mut app, cell);
    assert_eq!(
        app.ui_tooltip_label.as_deref(),
        Some(row_path(&app).as_str())
    );

    app.handle_mouse(crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::ScrollDown,
        column: cell.0,
        row: cell.1,
        modifiers: KeyModifiers::NONE,
    });
    assert!(app.search.scroll > 0, "precondition: the list scrolled");
    app.poll_ui_tooltip();
    assert_eq!(
        app.ui_tooltip_label.as_deref(),
        Some(row_path(&app).as_str())
    );

    let before = row_path(&app);
    let (tx, rx) = std::sync::mpsc::channel();
    app.search_results_rx = rx;
    tx.send(SearchEvent::Hits(app.search.run, vec![hit("a")]))
        .unwrap();
    assert!(app.drain_search_results());
    app.poll_ui_tooltip();
    // #3282: the row the pointer rests on does not move under it...
    assert_eq!(row_path(&app), before);
    assert!(app.search.hits.last().unwrap().path.ends_with("a/mod.rs"));
    // ...and the late hit takes its place once the pointer leaves the rows.
    point_at(&mut app, (inner.x + 3, inner.y));
    assert!(app.drain_search_results());
    assert!(app.search.hits[0].path.ends_with("a/mod.rs"));
    assert!(!app.drain_search_results());
    point_at(&mut app, cell);
    app.poll_ui_tooltip();
    assert_eq!(
        app.ui_tooltip_label.as_deref(),
        Some(row_path(&app).as_str())
    );

    app.search.hits.clear();
    app.search.scroll = 0;
    app.poll_ui_tooltip();
    assert_eq!(app.ui_tooltip_label, None);

    app.search
        .add_hits((0..5).map(|i| hit(&format!("g{i}"))).collect());
    app.poll_ui_tooltip();
    assert_eq!(
        app.ui_tooltip_label.as_deref(),
        Some(row_path(&app).as_str())
    );
}

/// #1295: Search a11y snapshots announce total match count (counting multiple
/// matches per line), file count, and the selected match text.
#[test]
fn search_a11y_announces_match_count_file_count_and_selected_item() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.focus = Pane::Tree;
    app.sidebar_view = SidebarView::Search;
    assert_eq!(app.a11y_snapshot().focus, "Search");
    assert_eq!(
        app.a11y_snapshot().item,
        None,
        "no results, nothing selected"
    );
    let hit = |file: &str, line_no: usize, text: &str, matches: usize| crate::search::SearchHit {
        multiline: None,
        path: tmp.path().join(file),
        line_no,
        line_text: text.into(),
        matches,
    };
    app.search.hits = vec![
        hit("app.py", 1, "def total(xs):", 1),
        hit("b.py", 1, "total = 0", 1),
        hit("b.py", 3, "total += i", 1),
    ];
    app.search.selected = 2;
    let snap = app.a11y_snapshot();
    assert_eq!(snap.focus, "Search, 3 matches in 2 files");
    assert_eq!(snap.item.as_deref(), Some("b.py line 3: total += i"));

    app.search.hits = vec![hit("b.py", 3, "total += total", 2)];
    app.search.selected = 0;
    assert_eq!(app.a11y_snapshot().focus, "Search, 2 matches in 1 file");
}

/// A background history refresh must not replace a lane diff (#348).
///
/// The reply tag carries the revspec as well as the root, because both
/// views are for the SAME root and the root alone cannot tell them apart.
/// Pinned against a positive value: the panel starts holding the lane
/// diff's own row, so a dropped reply and an accepted one differ in what
/// is on screen, not merely in timing.
#[test]
fn a_history_reply_does_not_replace_the_lane_diff() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while app.graph_fetch.is_some() {
        app.sync_explorer_panels();
        assert!(
            std::time::Instant::now() < deadline,
            "startup graph fetch must settle"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    let row = |hash: &str, summary: &str| crate::git::GraphCommit {
        hash: String::from(hash),
        short_hash: hash[..7.min(hash.len())].to_string(),
        parents: Vec::new(),
        refs: Vec::new(),
        summary: String::from(summary),
        author: String::from("t"),
        age_secs: 0,
    };
    app.sidebar_view = SidebarView::SourceControl;
    app.show_tree = true;
    app.source_control.status.in_repo = true;

    app.graph_revspec = Some(String::from("main..lane"));
    app.commit_graph.set_rows(crate::git::layout_graph(vec![row(
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "the lane commit",
    )]));

    let backend = ratatui::backend::TestBackend::new(100, 40);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    let shown = |app: &mut App, term: &mut ratatui::Terminal<ratatui::backend::TestBackend>| {
        term.draw(|frame| app.render(frame)).unwrap();
        let area = app.commit_graph.last_area;
        app.commit_graph
            .commit_at(area.y + 2)
            .map(|c| c.hash.clone())
    };
    let lane_hash = shown(&mut app, &mut term);
    assert_eq!(
        lane_hash,
        Some(String::from("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")),
        "the lane diff must be on screen first"
    );

    app.graph_fetch = Some(crate::jobs::Job::finished((
        app.active_scm_root.clone(),
        None,
        crate::git::layout_graph(vec![row(
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            "a background history refresh",
        )]),
    )));
    app.sync_explorer_panels();
    assert_eq!(
        shown(&mut app, &mut term),
        lane_hash,
        "a history reply must not replace the lane diff the user asked for"
    );

    app.graph_fetch = Some(crate::jobs::Job::finished((
        app.active_scm_root.clone(),
        Some(String::from("main..lane")),
        crate::git::layout_graph(vec![row(
            "cccccccccccccccccccccccccccccccccccccccc",
            "the refreshed lane diff",
        )]),
    )));
    app.sync_explorer_panels();
    assert_eq!(
        shown(&mut app, &mut term),
        Some(String::from("cccccccccccccccccccccccccccccccccccccccc")),
        "a reply for the view that IS up must land"
    );
}

// --- Seeding Search from terminal grep/rg commands (#922, #1201) ----------

/// Seed Search as if the terminal ran `input` at the workspace root.
fn seed_at_root(app: &mut App, input: &str) -> bool {
    let root = app.workspace_root().to_path_buf();
    app.seed_search_from_command_in(input, &root)
}

/// The workspace of #1201: one `color` in src/, one in docs/ and one in a
/// vendored file that must never be rewritten.
fn grep_scope_app() -> (tempfile::TempDir, App) {
    let tmp = tempfile::tempdir().unwrap();
    for (rel, body) in [
        ("src/style.py", "color = \"red\"\n"),
        ("docs/guide.md", "Set the color in style.py.\n"),
        (
            "vendor/lib.py",
            "color = \"keep\"  # third-party, do not touch\n",
        ),
    ] {
        let f = tmp.path().join(rel);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, body).unwrap();
    }
    let app = App::new(tmp.path().to_path_buf()).unwrap();
    (tmp, app)
}

/// The files of [`grep_scope_app`] the seeded Search (and so Replace All)
/// would cover.
fn seeded_scope(app: &App, root: &std::path::Path) -> Vec<&'static str> {
    let filter = crate::search::PathFilter::new(&app.search.include, &app.search.exclude);
    ["docs/guide.md", "src/style.py", "vendor/lib.py"]
        .into_iter()
        .filter(|rel| filter.allows(root, &root.join(rel)))
        .collect()
}

/// The `file:line` of each hit of the Search seeded from `cmd`, run at the
/// workspace root, once it finishes.
fn seeded_lines(app: &mut App, cmd: &str) -> Vec<String> {
    assert!(seed_at_root(app, cmd), "{cmd}");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.search.progress != SearchProgress::Finished && std::time::Instant::now() < deadline {
        app.drain_search_results();
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(
        app.search.progress,
        SearchProgress::Finished,
        "{cmd}: the search must finish"
    );
    let mut lines: Vec<String> = app
        .search
        .hits
        .iter()
        .map(|h| {
            let name = h.path.file_name().unwrap_or_default().to_string_lossy();
            format!("{name}:{}", h.line_no)
        })
        .collect();
    lines.sort();
    lines
}

/// #1201: seeding Search replaces stale include/exclude globs and field
/// selections, and reproduces path scopes, rg `-t`/`--type-not` filters,
/// terminal pane cwd, and whole-workspace commands.
#[test]
fn seeded_search_scope_paths_types_cwd_and_globs() {
    use crate::widgets::search::SearchField;
    let (tmp, mut app) = grep_scope_app();
    let root = tmp.path();

    // Stale include/exclude filters and an active Include selection are cleared.
    app.search.include = String::from("**/*.rs,**/*.toml");
    app.search.exclude = String::from("vendor");
    app.search.focus_field(SearchField::Include);
    app.search.select_all_active();
    assert!(seed_at_root(&mut app, "rg -g '*.md' TODO"));
    assert_eq!(app.search.field, SearchField::Query);
    assert_eq!(app.search.include, "*.md");
    assert_eq!(app.search.exclude, "");
    app.search.type_char('x');
    assert_eq!(app.search.include, "*.md", "the seeded include is intact");

    assert!(seed_at_root(&mut app, "rg TODO"));
    assert_eq!(app.search.include, "");
    assert_eq!(app.search.exclude, "");
    assert!(seed_at_root(&mut app, "rg -g '*.rs' -g '!target' TODO"));
    assert_eq!(app.search.include, "*.rs");
    assert_eq!(app.search.exclude, "target");

    let all = ["docs/guide.md", "src/style.py", "vendor/lib.py"];
    let src_dir = root.join("src");
    let cases: &[(&str, &std::path::Path, &[&str])] = &[
        ("rg -n color src/", root, &["src/style.py"]),
        (
            "grep -rn color src/style.py docs",
            root,
            &["docs/guide.md", "src/style.py"],
        ),
        ("rg -t py color", root, &["src/style.py", "vendor/lib.py"]),
        ("rg --type-not py color", root, &["docs/guide.md"]),
        ("rg -t py color src", root, &["src/style.py"]),
        ("rg color", &src_dir, &["src/style.py"]),
        ("rg color ../vendor", &src_dir, &["vendor/lib.py"]),
        ("rg color", root, &all),
        ("grep -rn color .", root, &all),
        ("rg -L color", root, &all),
        ("git grep color -- .", root, &all),
    ];
    for &(cmd, cwd, expected) in cases {
        assert!(app.seed_search_from_command_in(cmd, cwd), "{cmd}");
        assert_eq!(app.search.query, "color", "{cmd}");
        assert_eq!(
            seeded_scope(&app, root),
            expected,
            "{cmd}: include {:?}",
            app.search.include
        );
    }
    assert!(app.seed_search_from_command_in("rg -g '*.md' color", root));
    assert_eq!(app.search.include, "*.md");
}

/// #1201 negative: seeding refuses when no terminal directory is known or when
/// the grep scope cannot be reproduced (`-v`, `-L`, unknown type, outside/missing
/// path), leaving the panel untouched, and ignores non-search commands.
#[test]
fn seeded_search_refuses_unknown_cwd_and_unreproducible_scopes() {
    let (tmp, mut app) = grep_scope_app();
    let root = tmp.path();

    app.active_terminal = app.terminals.len();
    app.search.query = String::from("untouched");
    assert!(app.seed_search_from_command("rg color"), "still a search");
    assert_eq!(app.search.query, "untouched");
    assert!(app.status.contains("Search not seeded"), "{}", app.status);
    assert!(!app.seed_search_from_command("ls -la"), "not a search");

    app.search.query.clear();
    for cmd in [
        "rg -v color src/",
        "grep -rL color .",
        "rg -t nosuchtype color",
        "rg color ../",
        "rg color missing/",
    ] {
        app.status.clear();
        assert!(
            app.seed_search_from_command_in(cmd, root),
            "{cmd} is a search"
        );
        assert!(
            app.status.starts_with("Search not seeded: "),
            "{cmd}: status {:?}",
            app.status
        );
        assert_eq!(app.search.query, "", "{cmd} must not seed the panel");
    }
}

/// #922 & #1201: seeded Search matches case sensitivity (`rg`/`grep` vs `-i`),
/// whole lines (`-x`), multiple `-e` patterns, piped/chained invocations, and
/// refuses `-f FILE`.
#[test]
fn seeded_search_matches_case_whole_line_multi_pattern_and_pipelines() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::write(
        root.join("style.py"),
        "color = \"red\"\nborder_color = \"blue\"\n",
    )
    .unwrap();
    std::fs::write(
        root.join("notes.py"),
        "# pick a color\nCOLOR_DEFAULT = \"colour\"\n",
    )
    .unwrap();
    std::fs::create_dir(root.join("src")).unwrap();
    std::fs::write(
        root.join("src/a.cfg"),
        "timeout\nretry_timeout = 30\ntimeout\n",
    )
    .unwrap();
    std::fs::write(root.join("src/b.cfg"), "connect_timeout = 5\n").unwrap();
    std::fs::write(root.join("words.txt"), "timeout\n").unwrap();

    let mut app = App::new(root.to_path_buf()).unwrap();
    assert_eq!(
        seeded_lines(&mut app, "rg -n color"),
        ["notes.py:1", "style.py:1", "style.py:2"]
    );
    assert_eq!(
        seeded_lines(&mut app, "grep -rn color ."),
        ["notes.py:1", "style.py:1", "style.py:2"]
    );
    assert_eq!(
        seeded_lines(&mut app, "rg -i color"),
        ["notes.py:1", "notes.py:2", "style.py:1", "style.py:2"]
    );
    assert_eq!(
        seeded_lines(&mut app, "grep -rnx timeout src"),
        ["a.cfg:1", "a.cfg:3"]
    );
    assert_eq!(
        seeded_lines(&mut app, "grep -rn -e connect_timeout -e retry_timeout src"),
        ["a.cfg:2", "b.cfg:1"]
    );
    assert_eq!(
        seeded_lines(&mut app, "grep -rn retry_timeout src | head -5"),
        ["a.cfg:2"]
    );
    assert_eq!(
        seeded_lines(&mut app, "clear; grep -rn connect_timeout src"),
        ["b.cfg:1"]
    );
    assert!(seed_at_root(&mut app, "grep -rn -f words.txt src"));
    assert!(app.status.contains("from a file"), "{}", app.status);
    assert_eq!(
        app.search.query, "connect_timeout",
        "the panel is left alone"
    );
}

/// #1345: Search honours `.vscode/settings.json` exclusions, combines them with
/// the exclude box, and searches everything when project exclusions are toggled off.
#[test]
fn search_honours_combines_and_toggles_vscode_project_excludes() {
    let (mut app, t) = app_with_vscode_excludes();
    assert_eq!(
        search_hit_paths(&mut app, t.path(), "parse_order"),
        [String::from("src/orders.py")]
    );

    app.search.exclude = String::from("src");
    assert!(
        search_hit_paths(&mut app, t.path(), "parse_order").is_empty(),
        "src is excluded by the box and the rest by the project"
    );

    app.search.exclude.clear();
    app.toggle_project_excludes();
    assert!(!app.search.use_exclude_settings);
    assert_eq!(search_hit_paths(&mut app, t.path(), "parse_order").len(), 8);
}

/// #1558: a hand-made selection matches as plain text, so `oo` is found in
/// every `foo` and in `food`, where whole-word matching finds none.
#[test]
fn cmd_shift_l_matches_a_hand_made_selection_as_text() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = occurrences_app(tmp.path());
    select(&mut app, (0, 1), (0, 3));
    cmd_shift_l(&mut app);
    assert_eq!(app.editor.carets.len() + 1, 4);
    let primary = app.editor.selection.unwrap();
    assert_eq!(
        primary.normalised(),
        ((0, 1), (0, 3)),
        "the user's stays primary"
    );
    type_char(&mut app, 'Q');
    assert_eq!(
        app.editor.lines,
        ["fQ = 1", "bar = fQ", "fQ += 2", "fQd = 3"]
    );
}

// --- Inline editor Find & Replace -----------------------------------------

/// `Cmd+F` opens the inline Find bar (not the new-file prompt), typing jumps to
/// matches, Enter / Shift+Enter step forward and back while updating
/// `active_search_match`, `Esc` clears highlights, and `Cmd+Shift+F` dismisses it.
#[test]
fn editor_find_open_navigation_active_match_and_dismiss() {
    let mut app = editor_app_with_lines(&["alpha beta alpha", "beta alpha", "alpha"]);
    app.handle_key(key(KeyCode::Char('f'), KeyModifiers::SUPER))
        .unwrap();
    assert!(
        app.editor_find.is_some(),
        "Cmd+F in editor must open the inline Find bar"
    );
    assert!(
        app.prompt.is_none(),
        "Cmd+F in editor must NOT open the new-file Prompt"
    );

    type_keys(&mut app, "beta");
    assert_eq!(
        (app.editor.cursor_row, app.editor.cursor_col),
        (0, 6),
        "typing 'beta' must jump the cursor to the first 'beta' occurrence"
    );

    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(app.editor_find.is_none(), "Esc must close the find bar");
    assert!(app.editor.search_highlight.is_none());
    assert!(app.editor.active_search_match.is_none());

    app.editor.cursor_row = 0;
    app.editor.cursor_col = 0;
    app.handle_key(key(KeyCode::Char('f'), KeyModifiers::SUPER))
        .unwrap();
    type_keys(&mut app, "alpha");
    assert_eq!(
        app.editor.active_search_match,
        Some((0, 0, 5)),
        "typing 'alpha' marks the first match as active"
    );
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(
        app.editor.active_search_match,
        Some((0, 11, 5)),
        "Enter advances active_search_match to the second 'alpha' on row 0"
    );
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.cursor_row, 1, "Enter jumps to row 1 match");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.cursor_row, 2, "Enter jumps to row 2 match");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::SHIFT))
        .unwrap();
    assert_eq!(app.editor.cursor_row, 1, "Shift+Enter walks back to row 1");
    assert!(app.editor.search_highlight.is_some());
    assert!(app.editor.active_search_match.is_some());

    app.handle_key(key(
        KeyCode::Char('f'),
        KeyModifiers::SUPER | KeyModifiers::SHIFT,
    ))
    .unwrap();
    assert_eq!(app.sidebar_view, SidebarView::Search);
    assert!(
        app.editor_find.is_none(),
        "Cmd+Shift+F must dismiss the local editor Find bar"
    );
}

/// #1278: Find seeds and selects the word under or immediately before the caret,
/// re-selects on repeated `Ctrl+F`, appends when unseeded or deselected, and
/// pastes from clipboard via `Cmd+V`.
#[test]
fn editor_find_seeding_reselection_and_paste() {
    // Mid-word caret: seeds whole word selected; typing replaces it; Ctrl+F re-selects.
    let (mut app, _tmp) = find_seed_app(0, 10);
    app.handle_key(ctrl('f')).unwrap();
    assert_eq!(find_query(&app), "loadOrders");
    assert!(app.editor_find.as_ref().unwrap().query_selected);
    type_keys(&mut app, "save");
    assert_eq!(find_query(&app), "save");
    assert!(app.editor_find.as_ref().unwrap().match_count >= 1);
    app.handle_key(ctrl('f')).unwrap();
    type_keys(&mut app, "write");
    assert_eq!(find_query(&app), "write");

    // Caret right after word: seeds it, and Backspace clears the selected seed.
    let (mut app, _tmp) = find_seed_app(0, 14);
    app.handle_key(ctrl('f')).unwrap();
    assert_eq!(find_query(&app), "loadOrders");
    app.handle_key(key(KeyCode::Backspace, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(find_query(&app), "", "Backspace clears a selected seed");

    // Unseeded blank line appends, and End deselects a seed so typing extends it.
    let (mut app, _tmp) = find_seed_app(2, 0);
    app.handle_key(ctrl('f')).unwrap();
    assert_eq!(find_query(&app), "");
    type_keys(&mut app, "sa");
    type_keys(&mut app, "ve");
    assert_eq!(find_query(&app), "save");

    let (mut app, _tmp) = find_seed_app(0, 10);
    app.handle_key(ctrl('f')).unwrap();
    app.handle_key(key(KeyCode::End, KeyModifiers::NONE))
        .unwrap();
    type_keys(&mut app, "X");
    assert_eq!(find_query(&app), "loadOrdersX");

    // Cmd+V pastes clipboard text into the find bar.
    let mut app = editor_app_with_lines(&["alpha needle beta"]);
    app.clipboard_reader = || Some(String::from("needle"));
    app.handle_key(key(KeyCode::Char('f'), KeyModifiers::SUPER))
        .unwrap();
    app.handle_key(key(KeyCode::Char('v'), KeyModifiers::SUPER))
        .unwrap();
    assert_eq!(find_query(&app), "needle");
}

/// #947: the in-file Find/Replace bar owns its own Aa / ab / .* / AB toggles,
/// flips them with Alt+C / Alt+W / Alt+R / Alt+P (or clicks) without typing
/// letters into the active field, stays independent of the Search sidebar's
/// regex toggle, and surfaces invalid regex errors instead of "No results".
#[test]
fn editor_find_bar_mode_toggles_chips_shortcuts_and_regex_error() {
    use crate::widgets::editor_find::render_editor_find;
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;

    let tmp = tempfile::tempdir().unwrap();
    let src = "\
def get_user_name(uid): pass
def get_user_email(uid): pass
def report(uid):
    print(get_user_name(uid), get_user_email(uid))
";
    let mut app = app_with_open_file(tmp.path(), "users.py", src);
    // Sidebar regex mode must NOT bleed into Ctrl+F / Ctrl+Alt+F.
    app.search.opts.use_regex = true;
    app.focus_pane(Pane::Editor);
    (app.editor.cursor_row, app.editor.cursor_col) = (0, 0);

    // Literal `print(` works even though the Search sidebar has regex on.
    app.open_editor_find();
    app.editor_find_set_query(String::from("print("));
    assert!(
        !app.editor_find.as_ref().unwrap().opts.use_regex,
        "editor find must not silently inherit the Search sidebar's regex flag"
    );
    assert_eq!(app.editor_find.as_ref().unwrap().match_count, 1);

    // Turning regex on with Alt+R turns `print(` into an invalid regex and the
    // bar renders the regex error in its title instead of "No results".
    app.handle_editor_find_key(key(KeyCode::Char('r'), KeyModifiers::ALT));
    {
        let st = app.editor_find.as_mut().unwrap();
        assert!(st.opts.use_regex);
        assert_eq!(st.query, "print(", "Alt+R must not type 'r' into query");
        assert_eq!(st.match_count, 0);
        let area = Rect::new(0, 0, 60, 10);
        let mut buf = Buffer::empty(area);
        render_editor_find(st, area, &mut buf, crate::theme::Theme::BLACK);
        let r = st.last_rect;
        let title_row: String = (r.x..r.x + r.width)
            .map(|x| buf[(x, r.y)].symbol().to_string())
            .collect();
        assert!(
            title_row.contains("Invalid regex:"),
            "invalid regex should show an error title, got: {title_row:?}"
        );
        assert!(
            !title_row.contains("No results"),
            "invalid regex must not be reported as No results: {title_row:?}"
        );
        let query_row: String = (r.x..r.x + r.width)
            .map(|x| buf[(x, r.y + 1)].symbol().to_string())
            .collect();
        assert!(
            query_row.contains("Aa") && query_row.contains("ab") && query_row.contains(".*"),
            "query row must render Aa / ab / .* mode chips, got: {query_row:?}"
        );
    }

    // Repro: open Replace, enter regex query + `$1` replacement, press Alt+R
    // from the Replace field without typing 'r', and Replace All expands `$1`.
    app.close_editor_find();
    // Reset editor find regex to off to start from literal mode as in repro.
    app.editor_find_opts.use_regex = false;
    (app.editor.cursor_row, app.editor.cursor_col) = (0, 3); // on space -> empty seed
    app.open_editor_replace();
    for c in r"get_(user_\w+)".chars() {
        app.handle_editor_find_key(key(KeyCode::Char(c), KeyModifiers::NONE));
    }
    app.handle_editor_find_key(key(KeyCode::Tab, KeyModifiers::NONE));
    for c in "fetch_$1".chars() {
        app.handle_editor_find_key(key(KeyCode::Char(c), KeyModifiers::NONE));
    }
    assert_eq!(app.editor_find.as_ref().unwrap().match_count, 0);
    app.handle_editor_find_key(key(KeyCode::Char('r'), KeyModifiers::ALT));
    {
        let st = app.editor_find.as_ref().unwrap();
        assert!(st.opts.use_regex);
        assert_eq!(
            st.replace, "fetch_$1",
            "Alt+R in Replace must not insert 'r'"
        );
        assert_eq!(st.match_count, 4);
    }
    app.editor_find_replace_all();
    assert_eq!(app.editor.lines[0], "def fetch_user_name(uid): pass");
    assert_eq!(
        app.editor.lines[3],
        "    print(fetch_user_name(uid), fetch_user_email(uid))"
    );

    // Clicking the rendered Aa / ab / .* / AB chips flips each flag and
    // tooltips match, without clobbering a selected query.
    let area = Rect::new(0, 0, 60, 10);
    let mut buf = Buffer::empty(area);
    {
        let st = app.editor_find.as_mut().unwrap();
        st.query = String::from("FETCH");
        st.query_selected = true;
        render_editor_find(st, area, &mut buf, crate::theme::Theme::BLACK);
    }
    let chips = app.editor_find.as_ref().unwrap().chip_layout();
    let case_x = chips.case_x.expect("Aa chip");
    let word_x = chips.word_x.expect("ab chip");
    let regex_x = chips.regex_x.expect(".* chip");
    let preserve_x = chips.preserve_x.expect("AB chip");
    let replace_y = chips.replace_y.expect("replace row");
    assert_eq!(
        app.ui_tooltip_at(case_x, chips.query_y),
        Some("Match Case (Alt+C)")
    );
    assert_eq!(
        app.ui_tooltip_at(word_x, chips.query_y),
        Some("Match Whole Word (Alt+W)")
    );
    assert_eq!(
        app.ui_tooltip_at(regex_x, chips.query_y),
        Some("Use Regular Expression (Alt+R)")
    );
    assert_eq!(
        app.ui_tooltip_at(preserve_x, replace_y),
        Some("Preserve Case (Alt+P)")
    );
    // Click Aa, ab, .*, and AB.
    for (x, y) in [
        (case_x, chips.query_y),
        (word_x, chips.query_y),
        (regex_x, chips.query_y),
        (preserve_x, replace_y),
    ] {
        app.handle_mouse(mouse(
            crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            x,
            y,
        ));
    }
    let st = app.editor_find.as_ref().unwrap();
    assert!(st.opts.case_sensitive);
    assert!(st.opts.whole_word);
    assert!(!st.opts.use_regex, "clicking .* toggled regex back off");
    assert!(st.opts.preserve_case);
    assert_eq!(st.query, "FETCH", "chip clicks must not clear the query");
    assert!(
        st.query_selected,
        "chip clicks must not drop query selection"
    );
    // Alt+C / Alt+W / Alt+P work from keyboard too without wiping selection.
    app.handle_editor_find_key(key(KeyCode::Char('c'), KeyModifiers::ALT));
    app.handle_editor_find_key(key(KeyCode::Char('w'), KeyModifiers::ALT));
    app.handle_editor_find_key(key(KeyCode::Char('p'), KeyModifiers::ALT));
    let st = app.editor_find.as_ref().unwrap();
    assert!(!st.opts.case_sensitive);
    assert!(!st.opts.whole_word);
    assert!(!st.opts.preserve_case);
    assert_eq!(st.query, "FETCH");
    assert!(st.query_selected);
}

/// #1729: the Find bar's Replace field keeps its own caret, setting a longer
/// whole query places the caret at its end, and clicking the bar sets the caret
/// and focuses the editor when clicked from another pane.
#[test]
fn editor_find_caret_clicks_replace_field_and_whole_query_caret() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("a.txt");
    std::fs::write(&file, "foo\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&file).unwrap();
    app.focus_pane(Pane::Editor);
    app.open_editor_replace();
    app.handle_editor_find_key(key(KeyCode::Char('f'), KeyModifiers::NONE));
    app.handle_editor_find_key(key(KeyCode::Tab, KeyModifiers::NONE));
    for c in "ac".chars() {
        app.handle_editor_find_key(key(KeyCode::Char(c), KeyModifiers::NONE));
    }
    app.handle_editor_find_key(key(KeyCode::Left, KeyModifiers::NONE));
    app.handle_editor_find_key(key(KeyCode::Char('b'), KeyModifiers::NONE));
    let st = app.editor_find.as_ref().unwrap();
    assert_eq!(st.replace, "abc");
    assert_eq!(st.replace_caret(), 2);
    assert_eq!(st.query, "f", "the query row was left alone");

    app.editor_find = Some(crate::widgets::editor_find::EditorFind::new(
        String::from("ab"),
        crate::search::SearchOpts::default(),
    ));
    app.editor_find_set_query(String::from("abcdef"));
    let st = app.editor_find.as_ref().unwrap();
    assert_eq!(st.query, "abcdef");
    assert_eq!(st.caret(), 6);

    let mut find = crate::widgets::editor_find::EditorFind::new(
        String::from("needle"),
        crate::search::SearchOpts::default(),
    );
    find.last_rect = ratatui::layout::Rect {
        x: 10,
        y: 2,
        width: 48,
        height: 3,
    };
    app.editor_find = Some(find);
    app.handle_mouse(mouse(
        crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
        15,
        3,
    ));
    assert_eq!(app.editor_find.as_ref().unwrap().caret(), 2);

    app.focus = Pane::Tree;
    app.handle_mouse(mouse(
        crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
        15,
        3,
    ));
    assert!(
        app.focus == Pane::Editor,
        "clicking the find bar from another pane moves focus to the editor"
    );
    assert_eq!(app.editor_find.as_ref().unwrap().caret(), 2);
}

/// Replace chord opens or toggles the replace row; Enter replaces one match and
/// advances; Replace All rewrites all matches in one undo step and recounts
/// remaining matches (e.g. `a` -> `aa`).
#[test]
fn editor_replace_chord_toggles_and_replaces_single_or_all_with_undo() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "a.txt", "- alpha beta\ngamma alpha");
    app.handle_key(key(KeyCode::Char('f'), KeyModifiers::SUPER))
        .unwrap();
    assert!(!app.editor_find.as_ref().unwrap().replace_visible);
    app.handle_key(replace_chord()).unwrap();
    assert!(app.editor_find.as_ref().unwrap().replace_visible);
    app.handle_key(replace_chord()).unwrap();
    assert!(!app.editor_find.as_ref().unwrap().replace_visible);
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();

    // Open directly with replace row (caret at (0,0) on '-', off any word).
    app.handle_key(replace_chord()).unwrap();
    assert!(
        app.editor_find
            .as_ref()
            .expect("Cmd+Opt+F opens the find bar")
            .replace_visible
    );
    type_keys(&mut app, "alpha");
    app.handle_key(key(KeyCode::Tab, KeyModifiers::NONE))
        .unwrap();
    type_char(&mut app, 'x');
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.lines[0], "- x beta");
    assert_eq!(app.editor.lines[1], "gamma alpha");
    assert_eq!(app.editor.cursor_row, 1, "advances to the next match");
    assert!(app.editor.dirty, "a replace dirties the buffer");
    assert!(app.editor.undo(), "single replace is undoable");
    assert_eq!(app.editor.lines[0], "- alpha beta");

    // Replace All in one undo step.
    app.handle_key(key(KeyCode::Enter, KeyModifiers::ALT | KeyModifiers::SUPER))
        .unwrap();
    assert_eq!(app.editor.lines, ["- x beta", "gamma x"]);
    assert!(app.editor.dirty, "replace all dirties the buffer");
    assert!(app.editor.undo(), "replace all is one undo step");
    assert_eq!(app.editor.lines, ["- alpha beta", "gamma alpha"]);

    // Replacing `a` with `aa` must recount the 2 new matches instead of 0.
    let mut app2 = app_with_open_file(tmp.path(), "b.txt", "a");
    app2.open_editor_replace();
    if let Some(s) = app2.editor_find.as_mut() {
        s.query = String::from("a");
        s.replace = String::from("aa");
    }
    app2.editor_find_replace_all();
    assert_eq!(
        app2.editor_find.as_ref().unwrap().match_count,
        2,
        "the count reflects the buffer after the replace"
    );
}

/// A regex that matches between characters is found and replaced (#3319):
/// `$` with `!` adds it to each line, one at a time or all at once.
#[test]
fn a_regex_anchor_is_found_and_replaced_on_each_line() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "a.txt", "alpha\nbeta\ngamma");
    app.open_editor_replace();
    let state = app.editor_find.as_mut().unwrap();
    state.opts.use_regex = true;
    state.replace = String::from("!");
    app.editor_find_set_query(String::from("^"));
    assert_eq!(app.editor_find.as_ref().unwrap().match_count, 3);
    app.editor_find_set_query(String::from("$"));
    let state = app.editor_find.as_ref().unwrap();
    assert_eq!((state.match_count, state.match_index), (3, Some(1)));
    assert_eq!(app.editor.active_search_match, Some((0, 5, 0)));
    draw(&mut app, 80, 20);

    app.editor_find_replace_current();
    assert_eq!(app.editor.lines, ["alpha!", "beta", "gamma"]);
    assert_eq!(app.editor.active_search_match, Some((1, 4, 0)));
    app.editor_find_replace_current();
    app.editor_find_replace_current();
    assert_eq!(app.editor.lines, ["alpha!", "beta!", "gamma!"]);

    app.editor_find_replace_all();
    assert_eq!(app.editor.lines, ["alpha!!", "beta!!", "gamma!!"]);
    assert_eq!(app.status, "Replaced 3 occurrences");
}

/// #1577: Find in Selection limits counts, stepping, and Replace All to the
/// selection, stays scoped to its tab, and resets cleanly when toggled off or
/// dismissed.
#[test]
fn find_in_selection_steps_replaces_toggles_off_and_scopes_to_tab() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = find_in_selection_app(tmp.path());
    assert_eq!(find_count(&app), 6, "the whole file before the toggle");
    alt_l(&mut app);
    assert_eq!(find_count(&app), 2);
    assert_eq!(app.editor.find_range, Some(((3, 0), (5, 0))));

    // Enter wraps strictly through the two matches inside the selection.
    let mut seen = Vec::new();
    for _ in 0..4 {
        app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
            .unwrap();
        seen.push(app.editor.active_search_match);
        let index = app.editor_find.as_ref().unwrap().match_index;
        assert!(matches!(index, Some(1 | 2)), "{index:?}");
    }
    assert_eq!(
        seen,
        [
            Some((4, 11, 1)),
            Some((3, 6, 1)),
            Some((4, 11, 1)),
            Some((3, 6, 1)),
        ]
    );

    // Toggling off restores the whole file; toggling back on keeps the range
    // scoped to the first tab when a second tab is opened.
    alt_l(&mut app);
    assert_eq!(find_count(&app), 6);
    assert_eq!(app.editor.find_range, None);
    alt_l(&mut app);
    assert_eq!(find_count(&app), 2);

    let g = tmp.path().join("g.py");
    std::fs::write(&g, FIND_IN_SELECTION_SRC).unwrap();
    app.editor.open_pinned(&g).unwrap();
    assert_eq!(app.editor.find_range, None);
    app.handle_key(key(KeyCode::Tab, KeyModifiers::NONE))
        .unwrap();
    type_char(&mut app, 'n');
    app.handle_key(key(KeyCode::Enter, KeyModifiers::ALT | KeyModifiers::SUPER))
        .unwrap();
    assert_eq!(app.status, "Replaced 6 occurrences");
    assert!(app.editor.lines.iter().all(|l| !l.contains('x')));
    assert_eq!(app.editor.editors[0].find_range, Some(((3, 0), (5, 0))));

    // Closing the bar drops every tab's range; reopening starts without it, and
    // a bare `l` types text rather than toggling.
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(app.editor_find.is_none());
    assert_eq!(app.editor.editors[0].find_range, None);
    app.handle_key(replace_chord()).unwrap();
    assert_eq!(app.editor_find.as_ref().unwrap().in_selection, None);
    type_char(&mut app, 'l');
    let state = app.editor_find.as_ref().unwrap();
    assert!(state.query.ends_with('l') || state.replace.ends_with('l'));
    assert_eq!(state.in_selection, None);

    // Replace All with Find in Selection active rewrites only the selected block.
    let mut app = find_in_selection_app(tmp.path());
    alt_l(&mut app);
    app.handle_key(key(KeyCode::Tab, KeyModifiers::NONE))
        .unwrap();
    type_char(&mut app, 'n');
    app.handle_key(key(KeyCode::Enter, KeyModifiers::ALT | KeyModifiers::SUPER))
        .unwrap();
    assert_eq!(
        app.editor.lines,
        [
            "def a(x):",
            "    return x + 1",
            "",
            "def b(n):",
            "    return n * 2",
            "",
            "def c(x):",
            "    return x - 3",
        ]
    );
    assert_eq!(app.status, "Replaced 2 occurrences");
}

/// #1577: Find in Selection takes the caret line via the palette when nothing
/// is selected, and `Alt+L` keeps a query seeded from a one-line selection.
#[test]
fn find_in_selection_without_selection_and_with_seeded_query() {
    use crate::widgets::command_palette::Command;
    assert_eq!(
        Command::from_id("toggle_find_in_selection"),
        Some(Command::ToggleFindInSelection)
    );
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "f.py", FIND_IN_SELECTION_SRC);
    (app.editor.cursor_row, app.editor.cursor_col) = (7, 0);
    assert!(run_palette_row_titled(
        &mut app,
        "Find: Toggle Find in Selection"
    ));
    let state = app.editor_find.as_ref().expect("the bar opened");
    assert_eq!(state.in_selection, Some(((7, 0), (7, 16))));
    type_char(&mut app, 'x');
    assert_eq!(find_count(&app), 1);

    let mut app = app_with_open_file(tmp.path(), "f2.py", FIND_IN_SELECTION_SRC);
    app.editor.selection = Some(crate::widgets::editor::EditorSelection {
        anchor: (1, 4),
        head: (1, 10),
    });
    (app.editor.cursor_row, app.editor.cursor_col) = (1, 10);
    app.handle_key(key(KeyCode::Char('f'), KeyModifiers::SUPER))
        .unwrap();
    assert!(app.editor_find.as_ref().unwrap().query_selected);
    alt_l(&mut app);
    let state = app.editor_find.as_ref().unwrap();
    assert_eq!(state.query, "return");
    assert_eq!(state.in_selection, Some(((1, 4), (1, 10))));
    assert_eq!(find_count(&app), 1);
}

#[test]
fn replace_all_requires_confirmation_and_esc_cancels() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("a.txt"), "beta one\nbeta two\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.search.root = tmp.path().to_path_buf();
    app.search.query = String::from("beta");
    app.search.replace = String::from("delta");
    app.search.run_query();
    assert_eq!(app.search.hits.len(), 2, "precondition: two hits");

    // A still-streaming search refuses: hits arriving after confirmation
    // would be silently missed.
    app.search.progress = SearchProgress::Running;
    app.run_search_replace_all();
    assert!(app.pending_replace_all.is_none());
    assert!(app.status.contains("still running"));

    app.search.progress = SearchProgress::Finished;
    app.run_search_replace_all();
    assert_eq!(
        app.pending_replace_all,
        Some((2, 1, 0)),
        "Enter must raise the modal with counts, not write"
    );
    let disk = std::fs::read_to_string(tmp.path().join("a.txt")).unwrap();
    assert!(
        disk.contains("beta"),
        "nothing is written before confirmation"
    );

    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(app.pending_replace_all.is_none());
    assert!(app.status.contains("cancelled"));
    let disk = std::fs::read_to_string(tmp.path().join("a.txt")).unwrap();
    assert!(disk.contains("beta"), "Esc leaves the files alone");

    app.run_search_replace_all();
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    let disk = std::fs::read_to_string(tmp.path().join("a.txt")).unwrap();
    assert_eq!(disk, "delta one\ndelta two\n", "Enter commits the rewrite");
    assert!(app.status.contains("replaced 2 occurrence"));
}

/// Search can read links to another project, but bulk writes only reach
/// targets in explicit workspace roots. Open aliases refresh together.
#[cfg(unix)]
#[test]
fn replace_all_names_external_links_and_rechecks_targets_on_confirmation() {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("project");
    let other = tmp.path().join("shared");
    std::fs::create_dir(&root).unwrap();
    std::fs::create_dir(&other).unwrap();
    let local = root.join("local.txt");
    let alias = root.join("alias.txt");
    let remote = other.join("original.txt");
    std::fs::write(&local, "red\n").unwrap();
    std::fs::write(&remote, "red\n").unwrap();
    symlink(&local, &alias).unwrap();
    symlink(&remote, root.join("external.txt")).unwrap();
    let mut app = App::new(root.clone()).unwrap();
    app.editor.open_pinned(&alias).unwrap();
    app.search.query = "red".into();
    app.search.replace = "redder".into();
    app.search.run_query();
    app.search.progress = SearchProgress::Finished;
    app.run_search_replace_all();
    assert_eq!(app.pending_replace_all, Some((1, 1, 1)));
    let notice = app.replace_all_skip_notice(1);
    assert!(
        notice.contains("external.txt") && notice.contains("outside"),
        "{notice}"
    );
    app.confirm_pending_replace_all();
    assert_eq!(app.editor.lines[0], "redder");
    assert_eq!(std::fs::read_to_string(&remote).unwrap(), "red\n");
    assert!(
        app.status.contains("outside the workspace"),
        "{}",
        app.status
    );

    // Explicitly add the second root, then change a target after the count.
    app.search.roots.push(other.clone());
    app.search.run_query();
    app.search.progress = SearchProgress::Finished;
    app.run_search_replace_all();
    assert_eq!(app.pending_replace_all, Some((2, 2, 0)));
    let new_target = tmp.path().join("not-in-either.txt");
    std::fs::write(&new_target, "red\n").unwrap();
    std::fs::remove_file(root.join("external.txt")).unwrap();
    symlink(&new_target, root.join("external.txt")).unwrap();
    app.confirm_pending_replace_all();
    assert_eq!(std::fs::read_to_string(&new_target).unwrap(), "red\n");
    assert!(app.status.contains("outside the workspace"));
}

/// #983: Search Replace All must leave every rewritten file recoverable:
/// 1) a labelled kept snapshot is written to local history (TIMELINE) before
///    each file is rewritten on disk, even when an older unlabelled save held
///    identical bytes;
/// 2) open clean tabs reloaded after Replace All keep an undo step for Ctrl+Z;
/// 3) one-shot `Search: Undo Replace All` (palette + Search header action)
///    restores open and closed files that still hold the replaced text while
///    skipping files modified since or carrying unsaved edits.
#[test]
fn search_replace_all_snapshots_local_history_preserves_undo_and_supports_one_shot_undo() {
    let tmp = tempfile::tempdir().unwrap();
    let hist = tempfile::tempdir().unwrap();
    let open_file = tmp.path().join("open.py");
    let closed_file = tmp.path().join("closed.py");
    let modified_file = tmp.path().join("later.py");
    std::fs::write(&open_file, "def greet(name):\n    return name\n").unwrap();
    std::fs::write(&closed_file, "def calc(val):\n    return val\n").unwrap();
    std::fs::write(&modified_file, "def keep(arg):\n    return arg\n").unwrap();

    // Seed an older unlabelled snapshot with the exact pre-replace text so we
    // prove Replace All still records a fresh labelled TIMELINE checkpoint.
    crate::history::record_in(
        hist.path(),
        &open_file,
        b"def greet(name):\n    return name\n",
        1_000,
    )
    .unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.history_root = hist.path().to_path_buf();
    app.editor.open_pinned(&open_file).unwrap();

    // Before Replace All, Undo Replace All is hidden from Command Palette so
    // the empty-state command list is unchanged.
    app.open_command_palette();
    assert!(
        !app.command_palette
            .as_ref()
            .unwrap()
            .results
            .iter()
            .any(|i| i.title() == "Search: Undo Replace All"),
        "Undo Replace All should be hidden until a Replace All has run"
    );
    app.close_command_palette();

    // Run regex Replace All: `def (\w+)\((\w+)` -> `def ${1}_v2($2`
    app.search.root = tmp.path().to_path_buf();
    app.search.opts.use_regex = true;
    app.search.query = String::from(r"def (\w+)\((\w+)");
    app.search.replace = String::from("def ${1}_v2($2");
    app.search.run_query();
    app.search.progress = SearchProgress::Finished;
    app.run_search_replace_all();
    assert_eq!(app.pending_replace_all, Some((3, 3, 0)));
    app.confirm_pending_replace_all();

    // 1. All three files were rewritten on disk, and each got a labelled kept
    //    local-history snapshot of its exact pre-replace bytes.
    assert_eq!(
        std::fs::read_to_string(&open_file).unwrap(),
        "def greet_v2(name):\n    return name\n"
    );
    assert_eq!(
        std::fs::read_to_string(&closed_file).unwrap(),
        "def calc_v2(val):\n    return val\n"
    );
    for (path, expected_before) in [
        (
            &open_file,
            b"def greet(name):\n    return name\n".as_slice(),
        ),
        (&closed_file, b"def calc(val):\n    return val\n".as_slice()),
        (
            &modified_file,
            b"def keep(arg):\n    return arg\n".as_slice(),
        ),
    ] {
        let snaps = crate::history::entries_in(hist.path(), path);
        assert!(
            !snaps.is_empty(),
            "expected pre-replace local-history snapshot for {}",
            path.display()
        );
        assert_eq!(std::fs::read(&snaps[0].file).unwrap(), expected_before);
        let rows = crate::history::to_timeline_entries(&snaps, super::now_millis());
        // Neither text typed is kept with the snapshot.
        assert_eq!(rows[0].summary, "Before Replace All");
    }

    // 2. Ctrl+Z in the reloaded open tab restores the old text, and redo puts
    //    the replaced text back (leaving the tab clean again for batch undo).
    assert_eq!(app.editor.lines[0], "def greet_v2(name):");
    assert!(
        app.editor.undo(),
        "open tab should carry an undo step across Replace All"
    );
    assert_eq!(app.editor.lines[0], "def greet(name):");
    assert!(app.editor.redo());
    app.editor.dirty = false;

    // 3. Command Palette now exposes `Search: Undo Replace All`, and Search
    //    header renders the clickable Undo Replace All icon with tooltip.
    app.open_command_palette();
    assert!(
        app.command_palette
            .as_ref()
            .unwrap()
            .results
            .iter()
            .any(|i| i.title() == "Search: Undo Replace All"),
        "Undo Replace All should appear in Command Palette after Replace All"
    );
    app.close_command_palette();

    app.set_sidebar_view(SidebarView::Search);
    let mut buf = ratatui::buffer::Buffer::empty(ratatui::layout::Rect::new(0, 0, 32, 16));
    app.search.draw(
        &crate::widgets::view_cx::ViewCx {
            focused: true,
            theme: app.theme,
            pointer: None,
        },
        ratatui::layout::Rect::new(0, 0, 32, 16),
        &mut buf,
    );
    assert_ne!(app.search.undo_replace_all_x, 0);
    assert_eq!(
        app.search
            .tooltip_at(app.search.undo_replace_all_x, app.search.undo_replace_all_y),
        Some("Undo Replace All")
    );

    // Edit `later.py` on disk after Replace All — Undo Replace All must NOT
    // clobber that newer edit, while still restoring open.py and closed.py.
    std::fs::write(&modified_file, "def keep_v2(arg):\n    return arg + 1\n").unwrap();

    app.run_command(crate::widgets::command_palette::Command::SearchUndoReplaceAll);
    assert_eq!(
        std::fs::read_to_string(&open_file).unwrap(),
        "def greet(name):\n    return name\n"
    );
    assert_eq!(
        std::fs::read_to_string(&closed_file).unwrap(),
        "def calc(val):\n    return val\n"
    );
    assert_eq!(
        std::fs::read_to_string(&modified_file).unwrap(),
        "def keep_v2(arg):\n    return arg + 1\n",
        "Undo Replace All must never overwrite files changed since Replace All"
    );
    assert_eq!(app.editor.lines[0], "def greet(name):");
    assert!(
        app.status.contains("restored 2 file(s)") && app.status.contains("later.py"),
        "status should summarize restored and skipped files; got {:?}",
        app.status
    );
    assert!(
        app.search.last_replace_all.is_none(),
        "Undo Replace All is one-shot and clears after running"
    );
}

#[cfg(unix)]
#[test]
fn undo_replace_all_checks_dirty_aliases_redirects_and_snapshot_contents() {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir().unwrap();
    let hist = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("project");
    std::fs::create_dir(&dir).unwrap();
    let files = ["good", "dirty", "moved", "damaged", "changed"].map(|s| dir.join(s));
    for file in &files {
        std::fs::write(file, b"start\nend\n").unwrap();
    }
    let alias = dir.join("alias");
    symlink(&files[1], &alias).unwrap();
    let mut app = App::new(dir.clone()).unwrap();
    app.history_root = hist.path().to_owned();
    app.search.opts.use_regex = true;
    app.search.query = r"start\nend".into();
    app.search.replace = "done".into();
    app.search.run_query();
    app.search.progress = SearchProgress::Finished;
    app.run_search_replace_all();
    assert_eq!(app.pending_replace_all, Some((5, 5, 0)));
    app.confirm_pending_replace_all();
    app.editor.open_pinned(&alias).unwrap();
    app.editor.dirty = true;
    let outside = tmp.path().join("external");
    std::fs::write(&outside, b"done\n").unwrap();
    std::fs::remove_file(&files[2]).unwrap();
    symlink(&outside, &files[2]).unwrap();
    let snap = &crate::history::entries_in(hist.path(), &files[3])[0].file;
    std::fs::write(snap, b"bad").unwrap();
    std::fs::write(&files[4], b"edit\n").unwrap();

    app.undo_last_replace_all();
    assert_eq!(std::fs::read(&files[0]).unwrap(), b"start\nend\n");
    assert_eq!(std::fs::read(&files[1]).unwrap(), b"done\n");
    assert!(files[2].is_symlink());
    assert_eq!(std::fs::read(outside).unwrap(), b"done\n");
    assert_eq!(std::fs::read(&files[3]).unwrap(), b"done\n");
    assert_eq!(std::fs::read(&files[4]).unwrap(), b"edit\n");
    assert!(app.status.contains("restored 1 file"), "{}", app.status);
}

/// #983: when a file is opened through a symlink alias, Replace All checkpoints
/// the canonical target, invalidates the active aliased tab's TIMELINE cache,
/// and surfaces the labelled checkpoint through `entries_in` and
/// `open_timeline_diff` using the editor's aliased path.
#[cfg(unix)]
#[test]
fn replace_all_checkpoint_is_visible_and_openable_in_timeline_for_aliased_tab() {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir().unwrap();
    let hist = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("project");
    std::fs::create_dir(&dir).unwrap();
    let real = dir.join("real.py");
    let alias = dir.join("alias.py");
    std::fs::write(&real, "def alpha():\n    return 1\n").unwrap();
    symlink(&real, &alias).unwrap();

    let mut app = App::new(dir.clone()).unwrap();
    app.history_root = hist.path().to_owned();
    app.editor.open_pinned(&alias).unwrap();
    assert_eq!(app.editor.path.as_deref(), Some(alias.as_path()));
    app.timeline_fetched = Some(alias.clone());

    app.search.query = String::from("alpha");
    app.search.replace = String::from("beta");
    app.search.run_query();
    app.search.progress = SearchProgress::Finished;
    app.run_search_replace_all();
    app.confirm_pending_replace_all();

    assert!(
        app.timeline_fetched.is_none(),
        "TIMELINE cache for an aliased active tab must invalidate after Replace All"
    );
    let snaps = crate::history::entries_in(hist.path(), &alias);
    assert_eq!(snaps.len(), 1, "aliased tab must see canonical checkpoint");
    let rows = crate::history::to_timeline_entries(&snaps, super::now_millis());
    assert_eq!(rows[0].summary, "Before Replace All");

    app.open_timeline_diff(alias.clone(), rows[0].short_hash.clone());
    assert!(
        app.history_restore.is_some(),
        "opening the checkpoint from TIMELINE via the aliased path must load the snapshot; status={:?}",
        app.status
    );
    assert_eq!(
        app.history_restore.as_ref().unwrap().2,
        b"def alpha():\n    return 1\n"
    );

    // Retargeting the symlink after TIMELINE loaded must refuse to open or
    // restore another target's snapshot that happens to share the timestamp.
    let other = dir.join("other.py");
    std::fs::write(&other, "def other():\n    return 2\n").unwrap();
    let other_canon = other.canonicalize().unwrap();
    let snap_ms = snaps[0].millis;
    crate::history::record_kept_labeled_in(
        hist.path(),
        &other_canon,
        b"other snapshot\n",
        snap_ms,
        "Before Replace All",
    )
    .unwrap();
    app.timeline_fetched = Some(alias.clone());
    app.timeline_target = Some(real.canonicalize().unwrap());
    std::fs::remove_file(&alias).unwrap();
    symlink(&other, &alias).unwrap();

    // Armed restore for the old target must refuse once the link retargets.
    app.restore_history_snapshot();
    assert!(
        app.status.contains("target changed"),
        "restore must refuse retargeted symlink; status={:?}",
        app.status
    );
    assert_eq!(
        std::fs::read(&other).unwrap(),
        b"def other():\n    return 2\n"
    );

    // Reopening the stale TIMELINE row must also refuse instead of loading `other`'s snapshot,
    // and clear stale rows so an in-flight refresh for `other` cannot accept a click before
    // the replacement rows land.
    app.timeline_fetched = Some(alias.clone());
    app.timeline_target = Some(real.canonicalize().unwrap());
    app.open_timeline_diff(alias.clone(), format!("local:{snap_ms}"));
    assert!(app.history_restore.is_none());
    assert!(app.timeline_target.is_none());
    assert!(
        app.status.contains("target changed"),
        "stale TIMELINE row must refuse retargeted symlink; status={:?}",
        app.status
    );
    app.timeline_fetched = Some(alias.clone());
    app.timeline_fetch = Some(
        crate::jobs::Job::spawn("test-timeline-pending", crate::jobs::Start::Now, || {
            std::thread::sleep(std::time::Duration::from_millis(50));
            (PathBuf::new(), None, Vec::new())
        })
        .unwrap(),
    );
    app.open_timeline_diff(alias.clone(), format!("local:{snap_ms}"));
    assert!(
        app.history_restore.is_none(),
        "click while new target's TIMELINE fetch is still in flight must be rejected"
    );
    app.timeline_fetch = None;
}

/// #983: hard-linked files in one Replace All batch are treated as a single
/// subject, an out-of-workspace hard link never suppresses an eligible
/// workspace hard link, and neither Replace All nor Undo writes a hard-linked
/// file (no safe swap reaches every name). Undo leaves external saves alone,
/// skips busy-locked files without blocking, and keeps busy and failed ones
/// for a retry.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn replace_all_deduplicates_hard_links_and_guarded_undo_preserves_external_saves() {
    let tmp = tempfile::tempdir().unwrap();
    let hist = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("project");
    std::fs::create_dir(&dir).unwrap();
    let link_a = dir.join("a.txt");
    let link_b = dir.join("b.txt");
    let race_file = dir.join("race.txt");
    let outside_link = tmp.path().join("outside_hard.txt");
    let inside_link = dir.join("inside_hard.txt");
    std::fs::write(&link_a, "foo_1 foo_2\n").unwrap();
    std::fs::hard_link(&link_a, &link_b).unwrap();
    std::fs::write(&race_file, "foo_3\n").unwrap();
    std::fs::write(&outside_link, "foo_4\n").unwrap();
    std::fs::hard_link(&outside_link, &inside_link).unwrap();

    let mut app = App::new(dir.clone()).unwrap();
    app.history_root = hist.path().to_owned();
    app.search.query = String::from("foo");
    app.search.replace = String::from("foo_next");
    app.search.run_query();
    // Prepend an out-of-workspace hit sharing inside_link's inode: the outside
    // hit must be skipped without suppressing the eligible workspace hit.
    let mut outside_hit = app
        .search
        .hits
        .iter()
        .find(|h| h.path == inside_link)
        .expect("inside_link hit")
        .clone();
    outside_hit.path = outside_link.clone();
    app.search.hits.insert(0, outside_hit);
    app.search.progress = SearchProgress::Finished;
    app.run_search_replace_all();
    // Both workspace hard links share one inode: counted once alongside
    // race.txt and inside_link (3 eligible files), while outside_link counts as 1 skipped.
    assert_eq!(app.pending_replace_all, Some((4, 3, 1)));
    app.confirm_pending_replace_all();
    for link in [&link_a, &link_b] {
        assert_eq!(std::fs::read_to_string(link).unwrap(), "foo_1 foo_2\n");
    }
    assert_eq!(std::fs::read_to_string(&inside_link).unwrap(), "foo_4\n");
    assert_eq!(std::fs::read_to_string(&race_file).unwrap(), "foo_next_3\n");
    assert!(app.status.contains("other hard links"), "{}", app.status);

    // With their other names gone they are ordinary files, until one gets
    // another name before Undo.
    std::fs::remove_file(&link_b).unwrap();
    std::fs::remove_file(&outside_link).unwrap();
    std::fs::write(&race_file, "foo_3\n").unwrap();
    app.search.run_query();
    app.search.progress = SearchProgress::Finished;
    app.run_search_replace_all();
    app.confirm_pending_replace_all();
    assert_eq!(
        std::fs::read_to_string(&inside_link).unwrap(),
        "foo_next_4\n"
    );
    std::fs::hard_link(&link_a, &link_b).unwrap();

    // An external atomic-rename save on race.txt before Undo runs, and a lock
    // on inside_link.
    let tmp_ext = dir.join(".ext-save");
    std::fs::write(&tmp_ext, "external save\n").unwrap();
    std::fs::rename(&tmp_ext, &race_file).unwrap();
    let locker = std::fs::File::open(&inside_link).unwrap();
    locker.lock().unwrap();

    app.undo_last_replace_all();
    for link in [&link_a, &link_b] {
        assert_eq!(
            std::fs::read_to_string(link).unwrap(),
            "foo_next_1 foo_next_2\n"
        );
    }
    assert_eq!(
        std::fs::read_to_string(&race_file).unwrap(),
        "external save\n",
        "guarded undo must never overwrite an externally saved file"
    );
    assert_eq!(
        std::fs::read_to_string(&inside_link).unwrap(),
        "foo_next_4\n",
        "busy locked file must be skipped without blocking"
    );
    assert!(
        app.status.contains("restored 0 file")
            && app.status.contains("race.txt")
            && app.status.contains("other hard links")
            && app.status.contains("busy/locked"),
        "status={:?}",
        app.status
    );
    // A process another test forks can hold a copy of the handle a moment
    // longer, so closing this one may not release the lock at once.
    locker.unlock().unwrap();

    // A restore that fails changes nothing and can be retried too.
    crate::guarded_replace::test_hooks::with_before_swap(
        |_| Err(std::io::Error::other("disk trouble")),
        || app.undo_last_replace_all(),
    );
    assert!(app.status.contains("could not restore"), "{}", app.status);
    assert_eq!(
        std::fs::read_to_string(&inside_link).unwrap(),
        "foo_next_4\n"
    );

    app.undo_last_replace_all();
    assert_eq!(std::fs::read_to_string(&inside_link).unwrap(), "foo_4\n");
    assert!(app.search.last_replace_all.is_none());
}

/// #983: a save landing after the last check of Replace All, or of its Undo,
/// stays on disk and is not reported as replaced or restored.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn replace_all_and_undo_keep_a_save_that_lands_after_their_last_check() {
    let tmp = tempfile::tempdir().unwrap();
    let hist = tempfile::tempdir().unwrap();
    let file = tmp.path().join("a.txt");
    std::fs::write(&file, "foo\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.history_root = hist.path().to_owned();
    app.search.query = String::from("foo");
    app.search.replace = String::from("bar");
    app.search.run_query();
    app.search.progress = SearchProgress::Finished;
    let save_first = |text: &'static str| {
        let mut saved = false;
        move |target: &Path| {
            if !std::mem::replace(&mut saved, true) {
                std::fs::write(target, text)?;
            }
            Ok(())
        }
    };
    app.run_search_replace_all();
    crate::guarded_replace::test_hooks::with_before_swap(save_first("foo two\n"), || {
        app.confirm_pending_replace_all()
    });
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "foo two\n");
    assert!(app.status.contains("could not rewrite"), "{}", app.status);
    assert!(app.search.last_replace_all.is_none());

    app.search.run_query();
    app.search.progress = SearchProgress::Finished;
    app.run_search_replace_all();
    app.confirm_pending_replace_all();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "bar two\n");
    crate::guarded_replace::test_hooks::with_before_swap(save_first("new\n"), || {
        app.undo_last_replace_all()
    });
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "new\n");
    assert!(
        app.status.contains("restored 0 file") && app.status.contains("a.txt"),
        "{}",
        app.status
    );
}

/// #1052: when Replace All rewrites an open clean tab alongside a skipped dirty
/// tab (or non-UTF-8 file), the dirty file stays untouched on disk, the open
/// clean tab reloads immediately as part of Replace All, a subsequent
/// external-change sweep does NOT overwrite the summary, and unrelated open
/// files are still detected by polling.
#[test]
fn replace_all_reloads_open_clean_tabs_without_overwriting_summary() {
    let tmp = tempfile::tempdir().unwrap();
    let clean = tmp.path().join("crlf.txt");
    let dirty = tmp.path().join("case.py");
    let latin1 = tmp.path().join("latin1.txt");
    std::fs::write(&clean, "beta one\r\n").unwrap();
    std::fs::write(&dirty, "beta two\n").unwrap();
    std::fs::write(&latin1, b"caf\xe9 beta three\n").unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&clean).unwrap();
    app.editor.open_pinned(&dirty).unwrap();
    app.editor.insert_char('#'); // dirty tab
    assert!(app.editor.dirty);

    app.search.root = tmp.path().to_path_buf();
    app.search.query = String::from("beta");
    app.search.replace = String::from("delta");
    app.search.run_query();
    app.search.progress = SearchProgress::Finished;
    app.run_search_replace_all();

    assert_eq!(app.pending_replace_all, Some((1, 1, 1)));
    assert_eq!(
        app.pending_replace_all_skipped,
        std::slice::from_ref(&dirty)
    );
    assert!(
        app.replace_all_skip_notice(1).contains("case.py"),
        "modal skip notice should name the skipped file: {}",
        app.replace_all_skip_notice(1)
    );

    app.confirm_pending_replace_all();
    assert!(
        app.status.contains("skipped case.py")
            && app.status.contains("unsaved")
            && app.status.contains("latin1.txt"),
        "summary should name skipped unsaved and unrewritable files; was {:?}",
        app.status
    );
    assert_eq!(
        std::fs::read_to_string(&clean).unwrap(),
        "delta one\r\n",
        "the clean file is rewritten on disk"
    );
    assert_eq!(
        std::fs::read_to_string(&dirty).unwrap(),
        "beta two\n",
        "the dirty-open file is untouched on disk"
    );
    let summary = app.status.clone();

    let clean_tab = app
        .editor
        .editors
        .iter()
        .find(|e| e.path.as_deref() == Some(clean.as_path()))
        .expect("clean tab still open");
    assert_eq!(clean_tab.lines, [String::from("delta one")]);

    assert!(
        !app.reload_open_file_after_external_change(),
        "rewritten clean tab should already match disk"
    );
    assert_eq!(
        app.status, summary,
        "watcher sweep must not overwrite the Replace All summary"
    );

    let unrelated = tmp.path().join("other.txt");
    std::fs::write(&unrelated, "untouched\n").unwrap();
    app.editor.open_pinned(&unrelated).unwrap();
    app.sync_open_file_poll_mtime();
    std::fs::write(&unrelated, "external edit from outside\n").unwrap();
    app.search.query = String::from("delta");
    app.search.replace = String::from("gamma");
    app.search.run_query();
    app.search.progress = SearchProgress::Finished;
    app.run_search_replace_all();
    app.confirm_pending_replace_all();
    let polled_paths = app.polled_open_file_paths();
    assert!(
        app.fs_watch.poll_open_file_change(&polled_paths),
        "polling fallback must still detect the unrelated open file's external edit"
    );
    assert!(
        app.reload_open_file_after_external_change(),
        "unrelated open file's external edit must still be picked up"
    );
    let other_tab = app
        .editor
        .editors
        .iter()
        .find(|e| e.path.as_deref() == Some(unrelated.as_path()))
        .expect("other tab open");
    assert_eq!(
        other_tab.lines,
        [String::from("external edit from outside")]
    );
}

/// Find in a side-by-side diff counts matches across both columns, highlights
/// an added-side match on `DiffSide::Right`, and steps next/prev through them.
#[test]
fn editor_find_in_diff_counts_highlights_and_cycles_columns() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let f1 = tmp.path().join("a.txt");
    let f2 = tmp.path().join("b.txt");
    std::fs::write(&f1, "needle one\nplain\n").unwrap();
    std::fs::write(&f2, "needle one\nplain\nneedle two\nlogger.info here\n").unwrap();
    app.editor.open_diff(&f1, &f2).unwrap();
    app.focus = Pane::Editor;
    let backend = ratatui::backend::TestBackend::new(120, 30);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    term.draw(|f| app.render(f)).unwrap();

    app.open_editor_find();
    app.editor_find_set_query(String::from("logger"));
    let count = app.editor_find.as_ref().map(|s| s.match_count).unwrap_or(0);
    assert!(
        count >= 1,
        "Find must search diff content: match_count={count}"
    );
    let active = app
        .editor
        .diff
        .as_ref()
        .and_then(|d| d.find.active)
        .expect("a match in a diff must set an active find position");
    assert_eq!(active.side, crate::widgets::diff::DiffSide::Right);

    app.editor_find_set_query(String::from("needle"));
    let count = app.editor_find.as_ref().map(|s| s.match_count).unwrap_or(0);
    assert!(
        count >= 2,
        "expected >=2 matches across columns, got {count}"
    );
    assert_eq!(
        app.editor_find.as_ref().and_then(|s| s.match_index),
        Some(1)
    );
    app.editor_find_jump_next();
    assert_eq!(
        app.editor_find.as_ref().and_then(|s| s.match_index),
        Some(2)
    );
    app.editor_find_jump_prev();
    assert_eq!(
        app.editor_find.as_ref().and_then(|s| s.match_index),
        Some(1)
    );
}

#[test]
fn diff_find_keeps_active_match_and_bar_index_in_sync_across_whitespace_toggle() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let f1 = tmp.path().join("a.txt");
    let f2 = tmp.path().join("b.txt");
    // Wrapping the body in an `if` shifts indentation so Ignore Whitespace
    // realigns display rows and changes where occurrences land.
    std::fs::write(&f1, "needle top\nwork()\nneedle bottom\n").unwrap();
    std::fs::write(
        &f2,
        "needle top\nif ready {\n    work()\n    needle bottom\n}\n",
    )
    .unwrap();
    app.editor.open_diff(&f1, &f2).unwrap();
    app.focus = Pane::Editor;
    let backend = ratatui::backend::TestBackend::new(120, 30);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    term.draw(|f| app.render(f)).unwrap();

    app.open_editor_find();
    app.editor_find_set_query(String::from("needle"));
    // Advance to the last occurrence ("needle bottom" on the right side).
    let total = app.editor_find.as_ref().unwrap().match_count;
    assert!(total >= 4, "expected >=4 matches, got {total}");
    for _ in 1..total {
        app.editor_find_jump_next();
    }
    let before = app.editor.diff.as_ref().unwrap().find.active.unwrap();
    assert_eq!(before.side, crate::widgets::diff::DiffSide::Right);
    assert_eq!(app.editor_find.as_ref().unwrap().match_index, Some(total));

    // Toggle Ignore Whitespace (Off -> Leading): active highlight and find bar
    // match_index must agree on the same realigned occurrence.
    app.diff_cycle_whitespace_mode();
    let diff = app.editor.diff.as_ref().unwrap();
    let after = diff.find.active.expect("active match preserved");
    let hits = diff.find_matches("needle", diff.find.opts);
    let expected_pos = hits.iter().position(|&m| m == after).unwrap();
    assert_eq!(after.side, before.side);
    assert_eq!(
        app.editor_find.as_ref().unwrap().match_index,
        Some(expected_pos + 1),
        "find bar match_index must agree with active highlight after realignment"
    );
    assert_eq!(app.diff_find_current_pos(), expected_pos);

    // Find Next wraps cleanly from the synchronized position to match 1.
    app.editor_find_jump_next();
    assert_eq!(app.editor_find.as_ref().unwrap().match_index, Some(1));
}

#[test]
fn a_rebuild_recomputes_the_find_match_against_the_new_rows() {
    // The active find match names a row of the OLD rows. After a rebuild it
    // is dropped and, with the find bar open, recomputed: gone when the new
    // rows no longer hold the needle, back when they do again.
    let (tmp, f) = repo_with_seed("alpha\n");
    let root = tmp.path().to_path_buf();
    let mut app = App::new(root.clone()).unwrap();
    std::fs::write(&f, "alpha\nneedle here\n").unwrap();
    app.editor
        .open_head_diff_with_text(
            std::path::PathBuf::from("seed.txt (HEAD)"),
            "alpha\n",
            &f,
            true,
        )
        .unwrap();
    app.tag_open_diff(crate::widgets::diff::DiffSource::HeadVsWorking {
        root: root.clone(),
        rel: String::from("seed.txt"),
    });
    app.open_editor_find();
    app.diff_find_set_query(String::from("needle"));
    assert!(
        app.editor.diff.as_ref().unwrap().find.active.is_some(),
        "precondition: the needle is found"
    );

    rewrite_later(&f, "alpha\nnothing to see\n");
    assert!(app.refresh_open_diff_views(false, &[], &no_paths()));
    let d = app.editor.diff.as_ref().unwrap();
    assert!(d.find.active.is_none(), "no row holds the needle now");
    assert_eq!(
        d.find.needle.as_deref(),
        Some("needle"),
        "the query itself survives"
    );
    assert_eq!(
        app.editor_find.as_ref().and_then(|s| s.match_index),
        None,
        "the find bar agrees: no current match"
    );

    rewrite_later(&f, "alpha\nthe needle is back\nneedle twice\n");
    assert!(app.refresh_open_diff_views(false, &[], &no_paths()));
    let d = app.editor.diff.as_ref().unwrap();
    assert!(
        d.find.active.is_some(),
        "the match is recomputed on the new rows"
    );
    assert_eq!(
        app.editor_find.as_ref().and_then(|s| s.match_index),
        Some(1),
        "and the find bar counts from the first"
    );
}

// --- Find in rendered colour logs (#257, #1538) ---------------------------

/// #257: Cmd+F in a rendered colour log searches ANSI-stripped visible text and
/// scrolls to the match, and a budgeted log's `N+` truncated flag does not leak
/// onto a subsequent exhaustive text search through the same open find bar.
#[test]
fn find_in_rendered_color_log_matches_visible_text_and_resets_truncated_count() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("build.log");
    let mut body = String::new();
    for i in 0..200 {
        body.push_str(&format!("\u{1b}[32mINFO\u{1b}[0m step {i} ok\n"));
    }
    body.push_str("\u{1b}[31mERROR\u{1b}[0m disk full\n");
    std::fs::write(&p, &body).unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.focus_pane(Pane::Editor);
    app.editor.open(&p).unwrap();
    assert!(app.editor.log.is_some(), "fixture opens as rendered log");

    app.handle_key(key(KeyCode::Char('f'), KeyModifiers::SUPER))
        .unwrap();
    type_keys(&mut app, "disk");
    let state = app.editor_find.as_ref().expect("find bar open");
    assert_eq!(state.match_count, 1);
    assert_eq!(app.editor.active_search_match.map(|(r, _, _)| r), Some(200));
    assert!(
        app.editor.scroll > 0,
        "view must scroll to reveal the match"
    );

    // Past FIND_SCAN_BYTES: count becomes truncated, then switching to a plain
    // text tab with the SAME find bar open must clear the truncated flag.
    let huge = tmp.path().join("huge.log");
    let line = "\u{1b}[31mERROR\u{1b}[0m ".to_string() + &"pad ".repeat(40) + "\n";
    let huge_body = line.repeat((crate::log_view::FIND_SCAN_BYTES / line.len()) + 2000);
    std::fs::write(&huge, &huge_body).unwrap();
    app.editor.open(&huge).unwrap();
    assert!(app.editor.log.is_some());
    app.editor_find.as_mut().unwrap().query.clear();
    type_keys(&mut app, "ERROR");
    assert!(
        app.editor_find
            .as_ref()
            .is_some_and(|s| s.count_truncated()),
        "a log too large to search whole must report its count as partial"
    );

    let text = tmp.path().join("small.txt");
    std::fs::write(&text, "ERROR one\nplain\nERROR two\n").unwrap();
    app.editor.open(&text).unwrap();
    assert!(app.editor.log.is_none());
    assert!(app.editor_find.is_some(), "same find bar stays open");
    app.editor_find.as_mut().unwrap().query.clear();
    type_keys(&mut app, "ERROR");
    let state = app.editor_find.as_ref().expect("find bar is open");
    assert_eq!(state.match_count, 2);
    assert!(
        !state.count_truncated(),
        "an exhaustive count must not inherit the log's N+"
    );
}

/// #257 follow-up: the find bar's title must FIT the bar.
///
/// The truncated-count arm shipped at 51 characters in a bar capped at 48
/// and painted as "...in the part that could be searc". This renders every arm
/// at the real width and asserts the whole painted title and right corner.
#[test]
fn every_find_bar_title_fits_the_bar_it_is_painted_in() {
    use crate::widgets::editor_find::{EditorFind, render_editor_find};
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;

    let area = Rect {
        x: 0,
        y: 0,
        width: 60,
        height: 12,
    };
    let opts = crate::search::SearchOpts::default();

    /// A title arm: the whole title it must paint, and how to reach it.
    type TitleCase = (&'static str, Box<dyn Fn(&mut EditorFind)>);

    let cases: [TitleCase; 7] = [
        (" Find ", Box::new(|s: &mut EditorFind| s.query.clear())),
        (
            " Find — No results ",
            Box::new(|s: &mut EditorFind| s.set_match_count(0, false)),
        ),
        (
            " Find: no match in the part searched ",
            Box::new(|s: &mut EditorFind| s.set_match_count(0, true)),
        ),
        (
            " Find — 1234 matches ",
            Box::new(|s: &mut EditorFind| s.set_match_count(1234, false)),
        ),
        (
            " Find — 1234+ matches ",
            Box::new(|s: &mut EditorFind| s.set_match_count(1234, true)),
        ),
        (
            " Find — 7 of 1234 ",
            Box::new(|s: &mut EditorFind| {
                s.set_match_count(1234, false);
                s.match_index = Some(7);
            }),
        ),
        (
            " Find — 9876543 of 9876543+ ",
            Box::new(|s: &mut EditorFind| {
                s.set_match_count(9_876_543, true);
                s.match_index = Some(9_876_543);
            }),
        ),
    ];

    for (expected, prepare) in cases {
        let mut state = EditorFind::new(String::from("needle"), opts);
        prepare(&mut state);
        let mut buf = Buffer::empty(area);
        render_editor_find(&mut state, area, &mut buf, crate::theme::Theme::BLACK);

        let rect = state.last_rect;
        assert!(rect.width > 0, "the bar must have been painted");
        let row: String = (rect.x..rect.x + rect.width)
            .map(|x| buf[(x, rect.y)].symbol().to_string())
            .collect();
        assert!(
            expected.chars().count() <= (rect.width as usize).saturating_sub(2),
            "the {}-cell title does not fit a {}-cell bar's title area",
            expected.chars().count(),
            rect.width
        );
        let painted: String = row.chars().skip(1).take(expected.chars().count()).collect();
        assert_eq!(
            painted, expected,
            "the title did not fit whole in a {}-cell bar, the row painted {row:?}",
            rect.width
        );
        assert_eq!(
            buf[(rect.x + rect.width - 1, rect.y)].symbol(),
            "\u{256e}",
            "the title overran the bar and ate its top-right corner: {row:?}"
        );
    }
}

/// #257 follow-up: the count and the highlight must agree at every step of
/// a search over a budgeted log.
///
/// Walks the full gesture sequence: type, step forward to a second match, step
/// forward into out-of-reach (keeping the highlight), step backward, retype
/// into an unmatchable query (clearing the old highlight), and backspace back
/// into a matching query.
#[test]
fn the_count_and_the_highlight_agree_at_every_step_of_a_log_search() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("budgeted.log");
    let mut body = String::from("\u{1b}[31mERROR\u{1b}[0m first\n");
    body.push_str("no \u{1b}[31mERROR\u{1b}[0m second\n");
    let filler = "quiet line with nothing of interest ".repeat(4);
    for _ in 0..(crate::log_view::FIND_SCAN_BYTES / filler.len() + 3000) {
        body.push_str(&filler);
        body.push('\n');
    }
    std::fs::write(&p, &body).unwrap();
    assert!(
        body.len() > crate::log_view::FIND_SCAN_BYTES,
        "the fixture must outrun the sweep budget"
    );

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.focus_pane(Pane::Editor);
    app.editor.open(&p).unwrap();
    assert!(app.editor.log.is_some(), "the fixture opens rendered");

    app.handle_key(key(KeyCode::Char('f'), KeyModifiers::SUPER))
        .unwrap();
    type_keys(&mut app, "ERROR");
    assert_eq!(
        app.editor.active_search_match,
        Some((0, 0, 5)),
        "typing lands on the first match, at its own column"
    );
    assert_eq!(app.editor_find.as_ref().unwrap().match_count, 2);

    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(
        app.editor.active_search_match,
        Some((1, 3, 5)),
        "the next match is row 1 at column 3, past the \"no \" prefix"
    );

    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(
        app.editor.active_search_match,
        Some((1, 3, 5)),
        "a step that cannot reach further keeps the match it had"
    );
    assert!(
        app.editor_find.as_ref().unwrap().count_truncated(),
        "and the bar reports that the search did not cover the file"
    );

    app.handle_key(key(KeyCode::Enter, KeyModifiers::SHIFT))
        .unwrap();
    assert_eq!(
        app.editor.active_search_match,
        Some((0, 0, 5)),
        "stepping back lands on the previous match"
    );

    type_keys(&mut app, "ZZQX");
    assert_eq!(app.editor_find.as_ref().unwrap().match_count, 0);
    assert_eq!(
        app.editor.active_search_match, None,
        "a changed query with no reachable match must clear the previous highlight"
    );

    for _ in 0..4 {
        app.handle_key(key(KeyCode::Backspace, KeyModifiers::NONE))
            .unwrap();
    }
    assert_eq!(
        app.editor.active_search_match,
        Some((0, 0, 5)),
        "a query that matches again must paint its match, whole"
    );
}

/// #1538: a find-bar jump while a reloaded large log is still indexing is
/// the reader's place; the next index batch does not snap the view back to
/// the place the reload was settling.
#[test]
fn a_log_search_jump_during_a_reload_index_is_not_undone() {
    use ratatui::widgets::Widget as _;
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("huge.log");
    let mut body = Vec::new();
    body.extend_from_slice(b"\x1b[32mINFO\x1b[0m head\n");
    let mut lines = 1usize;
    while (body.len() as u64) < crate::log_view::HEAD_INDEX_BYTES + 1024 * 1024 {
        body.extend_from_slice(format!("line{lines} some padding text\n").as_bytes());
        lines += 1;
    }
    std::fs::write(&p, &body).unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.focus_pane(Pane::Editor);
    app.editor.open(&p).unwrap();
    let area = Rect::new(0, 0, 80, 12);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    (&mut *app.editor).render(area, &mut buf);
    app.editor.log.as_mut().unwrap().finish_index();
    app.editor.scroll_down(5);
    {
        use std::io::Write as _;
        let mut f = std::fs::OpenOptions::new().append(true).open(&p).unwrap();
        writeln!(f, "\x1b[31mERROR\x1b[0m disk full").unwrap();
    }
    app.editor.reload_or_flag_conflict();
    assert!(app.editor.log.as_ref().unwrap().indexing());

    app.handle_key(key(KeyCode::Char('f'), KeyModifiers::SUPER))
        .unwrap();
    type_keys(&mut app, "line400 ");
    assert_eq!(
        app.editor.active_search_match.map(|(row, ..)| row),
        Some(400),
        "the search lands on its match"
    );
    let scroll = app.editor.scroll;
    assert!(scroll > 5 && scroll <= 400, "and the view moved to it");
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(10),
        "the background log index",
        || {
            app.poll_log_index();
            !app.editor.log.as_ref().unwrap().indexing()
        },
    );
    assert_eq!(app.editor.scroll, scroll, "the index did not move the view");
}

/// #369: Join Lines, a counted line delete, find and Replace All stay
/// inside the symbol.
#[test]
fn line_joins_counted_deletes_and_find_stay_in_the_symbol() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("two.rs");
    std::fs::write(&file, "fn a() {\n    1\n}\nfn b() {\n    2\n}").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&file).unwrap();
    app.editor.cursor_row = 1;
    app.run_command(crate::widgets::command_palette::Command::OpenAsSymbolTab);
    assert_eq!(app.editor.symbol_clip(), Some((0, 3)));
    let before = app.editor.lines.clone();

    app.editor.cursor_row = 2;
    app.editor.join_lines();
    assert_eq!(app.editor.lines, before, "the last line joins nothing");

    let opts = crate::search::SearchOpts::default();
    let m = app.editor_find_step(true, "}", opts, 2, 0, true).unwrap();
    assert_eq!(m.row, 2);

    let mut find = crate::widgets::editor_find::EditorFind::new("fn".into(), opts);
    find.replace_visible = true;
    find.replace = "FN".into();
    app.editor_find = Some(find);
    app.editor_find_replace_all();
    assert_eq!(app.editor.lines[0], "FN a() {");
    assert_eq!(app.editor.lines[3], "fn b() {", "outside the symbol");

    app.editor.cursor_row = 1;
    app.editor.delete_lines(10);
    assert_eq!(
        app.editor.lines,
        ["FN a() {", "fn b() {", "    2", "}"],
        "the count stops at the symbol's end"
    );
}

// ---- Search Editor (#615, #2074) ----

/// Re-run the active Search Editor and wait for its results to land.
fn rerun_search_editor_and_wait(app: &mut App) {
    assert!(app.handle_cmd_k_chord(key(KeyCode::Char('R'), KeyModifiers::SHIFT)));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !app.drain_search_editor() {
        assert!(
            std::time::Instant::now() < deadline,
            "the rerun never landed"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// #615 & #2074: a Search Editor reruns its edited header, stays a scratch tab
/// excluded from unsaved-file lists and search overlays, and opens the hit line
/// on Enter.
#[test]
fn search_editor_reruns_opens_result_and_stays_scratch() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    std::fs::write(root.join("a.txt"), "one\nthe needle is here\nthree\n").unwrap();
    std::fs::write(root.join("b.txt"), "no match\n").unwrap();
    let mut app = App::new(root.clone()).unwrap();
    app.editor.open_pinned(&root.join("a.txt")).unwrap();
    app.editor.mark_dirty();

    app.run_command(crate::widgets::command_palette::Command::OpenSearchEditor);
    assert!(crate::search_editor::is_search_editor(&app.editor.lines));
    app.focus_pane(Pane::Editor);
    app.editor.lines[0] = String::from("# Query: needle");
    rerun_search_editor_and_wait(&mut app);

    let text = app.editor.lines.join("\n");
    assert!(text.contains("1 result - 1 file"), "{text}");
    assert!(text.contains("a.txt:"), "{text}");
    assert!(
        app.editor.dirty && app.editor.scratch,
        "rerun leaves Search Editor edited but scratch"
    );
    let searched: Vec<PathBuf> = app
        .unsaved_buffers_for_search()
        .into_iter()
        .map(|(path, _)| path)
        .collect();
    assert_eq!(searched, [root.join("a.txt")], "only the real file");
    assert_eq!(app.unsaved_editor_names(), ["a.txt"]);

    let row = app
        .editor
        .lines
        .iter()
        .position(|l| l.contains("the needle is here"))
        .expect("result row");
    app.editor.cursor_row = row;
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(
        app.editor.path.as_deref(),
        Some(root.join("a.txt").as_path())
    );
    assert_eq!(app.editor.cursor_row, 1, "the match's line, 0-based");
}

/// A rerun lands like Replace All (#2074). A word selected and an extra
/// caret on rows the shorter new results no longer have go with the old
/// text, so the next frame and a copy work instead of indexing past the
/// end; and one undo takes back the rerun alone.
#[test]
fn a_search_editor_rerun_drops_a_selection_its_results_no_longer_have() {
    use crate::widgets::editor::EditorSelection;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let many: String = (0..60).map(|i| format!("common line {i}\n")).collect();
    std::fs::write(root.join("many.txt"), many).unwrap();
    std::fs::write(root.join("one.txt"), "a rare word\n").unwrap();
    let mut app = App::new(root.clone()).unwrap();
    app.run_command(crate::widgets::command_palette::Command::OpenSearchEditor);
    app.focus_pane(Pane::Editor);
    app.editor.lines[0] = String::from("# Query: common");
    rerun_search_editor_and_wait(&mut app);
    let many_rows = app.editor.lines.len();
    assert!(many_rows > 50, "setup: one row per hit, got {many_rows}");

    app.editor.lines[0] = String::from("# Query: rare");
    let row = many_rows - 5;
    app.editor.cursor_row = row;
    app.editor.cursor_col = 4;
    app.editor.selection = Some(EditorSelection {
        anchor: (row, 0),
        head: (row, 4),
    });
    app.editor.carets = vec![EditorSelection::new(row + 2, 1)];
    let before_rerun = app.editor.lines.join("\n");
    rerun_search_editor_and_wait(&mut app);

    let rare_rows = app.editor.lines.len();
    assert!(rare_rows < row, "setup: the new results are shorter");
    assert!(app.editor.selection.is_none(), "the old selection must go");
    assert!(app.editor.carets.is_empty(), "the extra carets must go");
    draw(&mut app, 120, 40);
    app.handle_key(key(KeyCode::Char('c'), KeyModifiers::SUPER))
        .unwrap();

    assert!(app.editor.undo(), "the rerun must leave an undo step");
    assert_eq!(
        app.editor.lines.join("\n"),
        before_rerun,
        "the rerun must be its own undo step"
    );
}

// --- Search sidebar toggles, Replace in Files & async lifecycle -----------

/// #860 & #1612: `Alt+C/W/R/D/P` flip Search toggles and details from any
/// Search input without typing text, ignore `Ctrl+Alt+C`, and stay inactive
/// while the editor holds focus.
#[test]
fn search_sidebar_alt_toggles_details_and_scope_guards() {
    use crate::search::SearchOpts;
    use crate::widgets::search::SearchField;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "a.txt", "foo");
    app.set_sidebar_view(SidebarView::Search);
    app.focus_pane(Pane::Editor);
    for c in ['c', 'w', 'r', 'd'] {
        app.handle_key(key(KeyCode::Char(c), KeyModifiers::ALT))
            .unwrap();
    }
    assert_eq!(app.search.opts, SearchOpts::default());
    assert!(!app.search.details_open);

    app.set_sidebar_view(SidebarView::Search);
    assert!(app.focus == Pane::Tree, "fixture: Search input has focus");
    app.handle_key(key(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL | KeyModifiers::ALT,
    ))
    .unwrap();
    assert!(!app.search.opts.case_sensitive, "only bare Alt toggles");

    let alt = |c| key(KeyCode::Char(c), KeyModifiers::ALT);
    app.handle_key(alt('c')).unwrap();
    assert!(app.search.opts.case_sensitive);
    assert_eq!(app.status, "Search: Match Case on");
    app.handle_key(alt('w')).unwrap();
    assert!(app.search.opts.whole_word);
    app.handle_key(alt('r')).unwrap();
    assert!(app.search.opts.use_regex);
    assert!(app.search.query.is_empty(), "toggles do not type");

    app.handle_key(alt('d')).unwrap();
    assert!(app.search.details_open);
    app.search.focus_field(SearchField::Include);
    app.handle_key(alt('c')).unwrap();
    assert!(!app.search.opts.case_sensitive);
    assert_eq!(app.status, "Search: Match Case off");
    assert!(app.search.include.is_empty());
    app.handle_key(alt('d')).unwrap();
    assert!(!app.search.details_open);
    assert_eq!(app.search.field, SearchField::Query);
    type_char(&mut app, 'c');
    assert_eq!(app.search.query, "c");

    app.search.opts = SearchOpts::default();
    app.search.open_replace();
    app.handle_key(alt('p')).unwrap();
    assert!(app.search.opts.preserve_case);
    assert_eq!(app.status, "Search: Preserve Case on");
    assert!(app.search.replace.is_empty());
    assert!(!app.search.opts.case_sensitive && !app.search.opts.use_regex);
    app.handle_key(alt('p')).unwrap();
    assert!(!app.search.opts.preserve_case);
    assert_eq!(app.status, "Search: Preserve Case off");
}

/// #860 & #1612: `Ctrl/Cmd+Shift+H` opens Replace in Files without collapsing
/// or clearing existing search state, yields to terminal history inside the
/// shell, and all Search toggle/replace palette commands reveal a hidden sidebar.
#[test]
fn replace_in_files_and_search_palette_commands() {
    use crate::widgets::command_palette::{ALL_COMMANDS, Command};
    use crate::widgets::search::SearchField;
    for cmd in [
        Command::ReplaceInFiles,
        Command::SearchToggleMatchCase,
        Command::SearchToggleWholeWord,
        Command::SearchToggleRegex,
        Command::SearchToggleDetails,
        Command::SearchTogglePreserveCase,
    ] {
        assert!(ALL_COMMANDS.contains(&cmd), "{cmd:?} missing from palette");
    }

    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "a.txt", "foo");
    let ctrl_shift_h = key(
        KeyCode::Char('H'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    );
    app.handle_key(ctrl_shift_h).unwrap();
    assert!(app.sidebar_view == SidebarView::Search);
    assert!(app.focus == Pane::Tree);
    assert!(app.search.replace_open);
    assert_eq!(app.search.field, SearchField::Replace);
    type_char(&mut app, 'x');
    assert_eq!(app.search.replace, "x", "typing lands in Replace");
    assert!(app.search.query.is_empty());

    // Pressing again never collapses the row and preserves existing state.
    app.search.query = String::from("foo");
    app.search.replace = String::from("bar");
    app.search.opts.whole_word = true;
    app.search.focus_field(SearchField::Query);
    app.handle_key(key(
        KeyCode::Char('h'),
        KeyModifiers::SUPER | KeyModifiers::SHIFT,
    ))
    .unwrap();
    assert!(app.search.replace_open);
    assert_eq!(app.search.field, SearchField::Replace);
    assert_eq!(app.search.query, "foo");
    assert_eq!(app.search.replace, "bar");
    assert!(app.search.opts.whole_word);

    // Live shell keeps command history on Ctrl+Shift+H.
    app.search.replace_open = false;
    app.set_bottom_panel_tab(BottomPanelTab::Terminal);
    app.handle_key(ctrl_shift_h).unwrap();
    assert!(app.command_history_popup.is_some());
    assert!(!app.search.replace_open);
    app.command_history_popup = None;

    // Palette commands reveal a hidden sidebar and apply toggles.
    app.show_tree = false;
    app.search.opts.whole_word = false;
    app.run_command(Command::SearchToggleWholeWord);
    assert!(app.show_tree);
    assert!(app.sidebar_view == SidebarView::Search);
    assert!(app.search.opts.whole_word);
    app.run_command(Command::SearchToggleDetails);
    assert!(app.search.details_open);
    app.show_tree = false;
    app.run_command(Command::SearchTogglePreserveCase);
    assert!(app.show_tree);
    assert!(app.search.opts.preserve_case);
    app.run_command(Command::ReplaceInFiles);
    assert!(app.search.replace_open);
    assert_eq!(app.search.field, SearchField::Replace);
}

/// #1612 & #2608: flipping Preserve Case keeps an active search run live, while
/// matching toggles and re-submissions bump the run generation and drop all
/// stale events from earlier runs.
#[test]
fn search_run_generation_drops_stale_events_and_respects_preserve_case() {
    use crate::search::{SearchEvent, SearchHit};
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.set_sidebar_view(SidebarView::Search);
    app.search.query = String::from("user");
    app.submit_search_query();
    let run = app.search.run;

    app.toggle_search_opt(crate::widgets::search::SearchToggle::PreserveCase);
    assert!(app.search.opts.preserve_case);
    assert_eq!(app.search.run, run, "Preserve Case keeps the run going");
    app.drain_search_results();
    app.search.progress = SearchProgress::Running;
    let (tx, rx) = std::sync::mpsc::channel();
    app.search_results_rx = rx;
    tx.send(SearchEvent::Done(run)).unwrap();
    assert!(app.drain_search_results());
    assert_eq!(app.search.progress, SearchProgress::Finished);

    app.toggle_search_opt(crate::widgets::search::SearchToggle::CaseSensitive);
    assert_ne!(app.search.run, run);
    app.drain_search_results();
    tx.send(SearchEvent::Done(run)).unwrap();
    assert!(!app.drain_search_results());
    assert_eq!(app.search.progress, SearchProgress::Running);

    // Re-running drops stale Hits/Cancelled/Done and blocks Replace All until
    // the current run completes.
    let first = app.search.run;
    app.submit_search_query();
    let (tx, rx) = std::sync::mpsc::channel();
    app.search_results_rx = rx;
    let hit = SearchHit {
        multiline: None,
        path: tmp.path().join("a.txt"),
        line_no: 1,
        line_text: String::from("user"),
        matches: 1,
    };
    tx.send(SearchEvent::Hits(first, vec![hit.clone()]))
        .unwrap();
    tx.send(SearchEvent::Cancelled(first)).unwrap();
    tx.send(SearchEvent::Done(first)).unwrap();
    assert!(!app.drain_search_results(), "stale run events are dropped");
    assert!(app.search.hits.is_empty());
    assert_eq!(app.search.progress, SearchProgress::Running);
    app.run_search_replace_all();
    assert!(app.status.contains("still running"), "{}", app.status);

    tx.send(SearchEvent::Hits(app.search.run, vec![hit]))
        .unwrap();
    tx.send(SearchEvent::Done(app.search.run)).unwrap();
    assert!(app.drain_search_results());
    assert_eq!(app.search.hits.len(), 1);
    assert_eq!(app.search.progress, SearchProgress::Finished);
}

/// #2608, #2611 & #2612: leaving Search cancels in-flight scans and restarts
/// them on return (even if reopened before `Cancelled` lands, while a `Done`
/// beating cancel stays finished), and a crashed scan stops Replace All until
/// explicitly refreshed.
#[test]
fn search_cancel_on_leave_reopen_race_and_crash_recovery() {
    use crate::search::{SearchEvent, SearchRequest};
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("a.txt"), "needle\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.set_sidebar_view(SidebarView::Search);
    let (req_tx, req_rx) = std::sync::mpsc::channel();
    app.search_query_tx = req_tx;
    let (tx, rx) = std::sync::mpsc::channel();
    app.search_results_rx = rx;
    app.search.query = String::from("needle");
    app.search.replace = String::from("pin");
    app.submit_search_query();
    let run = app.search.run;
    let requests: Vec<SearchRequest> = req_rx.try_iter().collect();
    assert!(
        matches!(requests.last(), Some(SearchRequest::Query { run: r, .. }) if *r == run),
        "{requests:?}"
    );

    // Leave Search: cancels immediately, blocks Replace All, reruns on return.
    app.set_sidebar_view(SidebarView::Explorer);
    assert!(matches!(req_rx.try_recv(), Ok(SearchRequest::Cancel)));
    assert_eq!(app.search.progress, SearchProgress::Cancelled);
    tx.send(SearchEvent::Cancelled(run)).unwrap();
    assert!(app.drain_search_results());
    assert_eq!(app.search.progress, SearchProgress::Cancelled);
    app.run_search_replace_all();
    assert!(app.pending_replace_all.is_none());
    assert!(app.status.contains("was stopped"), "{}", app.status);

    app.set_sidebar_view(SidebarView::Search);
    let run2 = app.search.run;
    assert!(run2 > run, "coming back starts a new run");
    let requests: Vec<SearchRequest> = req_rx.try_iter().collect();
    assert!(
        matches!(requests.last(), Some(SearchRequest::Query { run: r, query, .. }) if *r == run2 && query == "needle"),
        "{requests:?}"
    );

    // Leave and reopen BEFORE the worker's Cancelled lands: new run starts,
    // late Cancelled is dropped, and a Done beating cancel keeps it Finished.
    app.set_sidebar_view(SidebarView::Explorer);
    app.set_sidebar_view(SidebarView::Search);
    let run3 = app.search.run;
    assert!(run3 > run2);
    assert_eq!(app.search.progress, SearchProgress::Running);
    let requests: Vec<SearchRequest> = req_rx.try_iter().collect();
    assert!(
        matches!(requests.last(), Some(SearchRequest::Query { run: r, .. }) if *r == run3),
        "{requests:?}"
    );
    tx.send(SearchEvent::Cancelled(run2)).unwrap();
    assert!(!app.drain_search_results());
    assert_eq!(app.search.progress, SearchProgress::Running);

    app.set_sidebar_view(SidebarView::Explorer);
    tx.send(SearchEvent::Done(run3)).unwrap();
    assert!(app.drain_search_results());
    assert_eq!(app.search.progress, SearchProgress::Finished);

    // Crashed scan stops cleanly, refuses Replace All, does not auto-rerun on
    // sidebar revisit, and restarts on explicit submit.
    app.set_sidebar_view(SidebarView::Search);
    app.submit_search_query();
    let run4 = app.search.run;
    tx.send(SearchEvent::Crashed(run4)).unwrap();
    assert!(app.drain_search_results());
    assert_eq!(app.search.progress, SearchProgress::Crashed);
    app.run_search_replace_all();
    assert!(app.pending_replace_all.is_none());
    assert!(
        app.status.contains("stopped when its scan crashed"),
        "{}",
        app.status
    );
    app.set_sidebar_view(SidebarView::Explorer);
    app.set_sidebar_view(SidebarView::Search);
    assert_eq!(app.search.run, run4);
    app.submit_search_query();
    assert!(app.search.run > run4);
    assert_eq!(app.search.progress, SearchProgress::Running);

    // Truncated scan keeps partial hits visible, refuses Replace All, and does
    // not auto-rerun on sidebar revisit.
    let run5 = app.search.run;
    tx.send(SearchEvent::Truncated(run5)).unwrap();
    assert!(app.drain_search_results());
    assert_eq!(app.search.progress, SearchProgress::Truncated);
    app.run_search_replace_all();
    assert!(app.pending_replace_all.is_none());
    assert!(app.status.contains("too many matches"), "{}", app.status);
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 30)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let screen = screen_text(&term);
    assert!(
        screen.contains("0+ results"),
        "truncated caption missing:\n{screen}"
    );
}

/// #2608 & #2612: changing the workspace root retargets Search, clears prior
/// hits, and drops late events from either an active or a leave-stopped run.
#[test]
fn workspace_root_change_retargets_search_and_drops_in_flight_or_stopped_events() {
    use crate::search::{SearchEvent, SearchHit};
    let tmp = tempfile::tempdir().unwrap();
    let sub1 = tmp.path().join("sub1");
    let sub2 = tmp.path().join("sub2");
    let sub3 = tmp.path().join("sub3");
    for dir in [&sub1, &sub2, &sub3] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let stale_hit = SearchHit {
        multiline: None,
        path: tmp.path().join("stale.txt"),
        line_no: 1,
        line_text: String::from("stale"),
        matches: 1,
    };
    app.search.hits.push(stale_hit.clone());
    app.change_workspace_root(sub1.clone());
    app.settle_workspace_load();
    assert_eq!(app.search.root, sub1);
    assert!(app.search.hits.is_empty());

    // Root changes while a search is active on Search view.
    app.set_sidebar_view(SidebarView::Search);
    app.search.query = String::from("needle");
    app.submit_search_query();
    let run1 = app.search.run;
    let (tx, rx) = std::sync::mpsc::channel();
    app.search_results_rx = rx;
    app.change_workspace_root(sub2);
    app.settle_workspace_load();
    tx.send(SearchEvent::Hits(run1, vec![stale_hit.clone()]))
        .unwrap();
    tx.send(SearchEvent::Cancelled(run1)).unwrap();
    app.drain_search_results();
    assert!(app.search.hits.is_empty(), "old root hits are dropped");
    assert_eq!(app.search.progress, SearchProgress::Cancelled);

    // Root changes after leaving Search, before the stopped run's events land.
    app.submit_search_query();
    let run2 = app.search.run;
    let (tx, rx) = std::sync::mpsc::channel();
    app.search_results_rx = rx;
    app.set_sidebar_view(SidebarView::Explorer);
    app.change_workspace_root(sub3);
    app.settle_workspace_load();
    tx.send(SearchEvent::Hits(run2, vec![stale_hit])).unwrap();
    tx.send(SearchEvent::Done(run2)).unwrap();
    app.drain_search_results();
    assert!(app.search.hits.is_empty(), "old root hits are dropped");
    assert_eq!(app.search.progress, SearchProgress::Cancelled);
}

/// #2612 review: a finished search whose workspace then gains or loses a
/// folder is not the whole answer for the new folders, so Replace All asks
/// for the search to run again instead of replacing only what the old
/// folders held (or editing a folder no longer in the workspace), and
/// coming back to Search runs it again.
#[test]
fn a_finished_search_is_not_replaced_after_the_folders_change() {
    use crate::search::{SearchEvent, SearchHit};
    let tmp = tempfile::tempdir().unwrap();
    let added = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("a.txt"), "needle\n").unwrap();
    std::fs::write(added.path().join("b.txt"), "needle\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.set_sidebar_view(SidebarView::Search);
    let (tx, rx) = std::sync::mpsc::channel();
    app.search_results_rx = rx;
    app.search.query = String::from("needle");
    app.search.replace = String::from("pin");
    app.submit_search_query();
    let run = app.search.run;
    tx.send(SearchEvent::Hits(
        run,
        vec![SearchHit {
            multiline: None,
            path: tmp.path().join("a.txt"),
            line_no: 1,
            line_text: String::from("needle"),
            matches: 1,
        }],
    ))
    .unwrap();
    tx.send(SearchEvent::Done(run)).unwrap();
    app.drain_search_results();
    assert_eq!(app.search.progress, SearchProgress::Finished);

    app.set_sidebar_view(SidebarView::Explorer);
    app.add_workspace_folder(added.path().to_path_buf());
    app.settle_workspace_load();
    app.run_search_replace_all();
    assert!(app.pending_replace_all.is_none(), "nothing is replaced");
    assert!(
        app.status.contains("refresh to search again"),
        "{}",
        app.status
    );
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("a.txt")).unwrap(),
        "needle\n"
    );
    app.set_sidebar_view(SidebarView::Search);
    assert_eq!(
        app.search.progress,
        SearchProgress::Running,
        "coming back to Search runs it again, over every folder"
    );
}

// --- Caret navigation in modal and panel filter boxes (#2009) -------------

/// #2009: Settings editor search box (preserving empty-query styling and Delete
/// reset), Shortcuts modal filter (with rendered caret glyph), and SSH Connect
/// dialog plain/masked inputs all navigate and edit with arrow keys and paste.
#[test]
fn modal_filter_and_dialog_inputs_navigate_with_arrows() {
    use crate::remote_connect::PromptKind;
    use crate::widgets::connect_dialog::ConnectDialog;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();

    // 1. Settings editor query box.
    app.open_settings_editor();
    term.draw(|f| app.render(f)).unwrap();
    let rect = app.settings_editor.as_ref().unwrap().last_rect;
    assert!(
        !term.backend().buffer()[(rect.x + 4, rect.y + 1)]
            .modifier
            .contains(ratatui::style::Modifier::REVERSED),
        "empty settings query keeps its unhighlighted cell"
    );
    type_keys(&mut app, "ato");
    app.handle_key(key(KeyCode::Left, KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Left, KeyModifiers::NONE))
        .unwrap();
    type_char(&mut app, 'u');
    assert_eq!(app.settings_editor.as_ref().unwrap().query, "auto");
    assert_eq!(app.settings_editor.as_ref().unwrap().query_caret(), 2);
    app.handle_paste("_save");
    assert_eq!(app.settings_editor.as_ref().unwrap().query, "au_saveto");
    for _ in 0..5 {
        app.handle_key(key(KeyCode::Backspace, KeyModifiers::NONE))
            .unwrap();
    }
    assert_eq!(app.settings_editor.as_ref().unwrap().query, "auto");
    app.handle_key(key(KeyCode::Home, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.settings_editor.as_ref().unwrap().query_caret(), 0);
    app.handle_key(key(KeyCode::End, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.settings_editor.as_ref().unwrap().query_caret(), 4);
    app.handle_key(key(KeyCode::Home, KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Delete, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(
        app.settings_editor.as_ref().unwrap().query,
        "auto",
        "Delete keeps its documented 'Del reset' role in Settings"
    );
    term.draw(|f| app.render(f)).unwrap();
    let rect = app.settings_editor.as_ref().unwrap().last_rect;
    assert!(
        term.backend().buffer()[(rect.x + 4, rect.y + 1)]
            .modifier
            .contains(ratatui::style::Modifier::REVERSED),
        "caret at index 0 highlights the first query cell"
    );
    app.settings_editor = None;

    // 2. Shortcuts modal filter box.
    app.open_shortcuts_modal();
    type_keys(&mut app, "/ac");
    app.handle_key(key(KeyCode::Left, KeyModifiers::NONE))
        .unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let screen = screen_text(&term);
    assert!(
        screen.contains("filter: a\u{258f}c"),
        "caret glyph renders at the moved caret:\n{screen}"
    );
    type_char(&mut app, 'b');
    assert_eq!(app.shortcuts_modal.as_ref().unwrap().filter, "abc");
    app.handle_key(key(KeyCode::Delete, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.shortcuts_modal.as_ref().unwrap().filter, "ab");
    app.handle_key(key(KeyCode::Left, KeyModifiers::NONE))
        .unwrap();
    app.handle_paste("XY");
    assert_eq!(app.shortcuts_modal.as_ref().unwrap().filter, "aXYb");
    app.shortcuts_modal = None;

    // 3. SSH Connect dialog plain and masked inputs.
    let mut dialog = ConnectDialog::new(String::from("box"));
    dialog.set_prompt(PromptKind::VerificationCode, String::from("2FA code:"));
    app.connect_dialog = Some(dialog);
    type_keys(&mut app, "134");
    app.handle_key(key(KeyCode::Left, KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Left, KeyModifiers::NONE))
        .unwrap();
    type_char(&mut app, '2');
    assert_eq!(app.connect_dialog.as_ref().unwrap().input, "1234");
    app.handle_key(key(KeyCode::Delete, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.connect_dialog.as_ref().unwrap().input, "124");
    app.handle_key(key(KeyCode::Home, KeyModifiers::NONE))
        .unwrap();
    type_char(&mut app, '0');
    assert_eq!(app.connect_dialog.as_ref().unwrap().input, "0124");

    app.connect_dialog
        .as_mut()
        .unwrap()
        .set_prompt(PromptKind::Password, String::from("Password:"));
    type_keys(&mut app, "ac");
    term.draw(|f| app.render(f)).unwrap();
    let end_pos = app.connect_dialog.as_ref().unwrap().cursor_screen_pos();
    app.handle_key(key(KeyCode::Left, KeyModifiers::NONE))
        .unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let mid_pos = app.connect_dialog.as_ref().unwrap().cursor_screen_pos();
    assert_eq!(mid_pos.unwrap().0 + 1, end_pos.unwrap().0);
    type_char(&mut app, 'b');
    assert_eq!(app.connect_dialog.as_ref().unwrap().input, "abc");
    app.handle_key(key(KeyCode::Left, KeyModifiers::NONE))
        .unwrap();
    app.handle_paste("12");
    assert_eq!(app.connect_dialog.as_ref().unwrap().input, "a12bc");
}

/// #2009: Extensions, Remote, Problems, Debug REPL, SARIF query and Approval
/// deny-reason inputs all support Left/Right/Home/End caret editing.
#[test]
fn remaining_panel_and_modal_boxes_navigate_with_arrows() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.set_sidebar_view(SidebarView::Extensions);
    app.focus_pane(Pane::Tree);
    type_keys(&mut app, "pf");
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let end_x = app.extensions.cursor_screen_pos(true).unwrap().0;
    app.handle_key(key(KeyCode::Left, KeyModifiers::NONE))
        .unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let mid_x = app.extensions.cursor_screen_pos(true).unwrap().0;
    assert_eq!(mid_x + 1, end_x, "Extensions hardware caret moved left");
    type_char(&mut app, 'd');
    assert_eq!(app.extensions.filter_text(), "pdf");
    app.handle_key(key(KeyCode::Home, KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Delete, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(
        app.extensions.filter_text(),
        "pdf",
        "Delete stays uninstall in Extensions"
    );

    app.set_sidebar_view(SidebarView::Remote);
    app.focus_pane(Pane::Tree);
    type_keys(&mut app, "prd");
    app.handle_key(key(KeyCode::Left, KeyModifiers::NONE))
        .unwrap();
    type_char(&mut app, 'o');
    assert_eq!(app.remote.filter, "prod");
    app.handle_key(key(KeyCode::Home, KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Delete, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.remote.filter, "rod");

    app.set_bottom_panel_tab(BottomPanelTab::Problems);
    app.focus_pane(Pane::Terminal);
    type_keys(&mut app, "wrn");
    app.handle_key(key(KeyCode::Left, KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Left, KeyModifiers::NONE))
        .unwrap();
    type_char(&mut app, 'a');
    assert_eq!(app.problems.text_filter, "warn");
    app.handle_key(key(KeyCode::Delete, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.problems.text_filter, "wan");

    app.set_sidebar_view(SidebarView::RunDebug);
    app.focus_pane(Pane::Tree);
    app.run_debug.debug_active = true;
    app.run_debug.row_cursor = None;
    type_keys(&mut app, "x+1");
    app.handle_key(key(KeyCode::Left, KeyModifiers::NONE))
        .unwrap();
    type_char(&mut app, ' ');
    app.handle_key(key(KeyCode::Home, KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Delete, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.run_debug.repl_input, "+ 1");

    let (sarif_tmp, log) = sarif_fixture();
    let mut sarif_app = App::new(sarif_tmp.path().to_path_buf()).unwrap();
    sarif_app.editor.open(&log).unwrap();
    sarif_app.focus_pane(Pane::Editor);
    type_keys(&mut sarif_app, "/ac");
    sarif_app
        .handle_key(key(KeyCode::Left, KeyModifiers::NONE))
        .unwrap();
    let mut sarif_term =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 30)).unwrap();
    sarif_term.draw(|f| sarif_app.render(f)).unwrap();
    assert!(
        screen_text(&sarif_term).contains("/ a▏c"),
        "SARIF query renders caret at moved position"
    );
    type_char(&mut sarif_app, 'b');
    assert_eq!(sarif_app.editor.sarif.as_ref().unwrap().query_text, "abc");
    sarif_app
        .handle_key(key(KeyCode::Delete, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(sarif_app.editor.sarif.as_ref().unwrap().query_text, "ab");

    let now = std::time::Instant::now();
    let mut ui = crate::agent_approval::ApprovalUi::new(now - crate::agent_approval::ARM_DELAY);
    assert!(
        ui.key(key(KeyCode::Char('r'), KeyModifiers::NONE), now, 5)
            .is_none()
    );
    for c in "ac".chars() {
        assert!(
            ui.key(key(KeyCode::Char(c), KeyModifiers::NONE), now, 5)
                .is_none()
        );
    }
    assert!(
        ui.key(key(KeyCode::Left, KeyModifiers::NONE), now, 5)
            .is_none()
    );
    assert!(
        ui.key(key(KeyCode::Char('b'), KeyModifiers::NONE), now, 5)
            .is_none()
    );
    assert_eq!(ui.reason.as_deref(), Some("abc"));
    assert_eq!(ui.reason_caret(), 2);
    ui.paste_reason("!");
    assert_eq!(ui.reason.as_deref(), Some("ab!c"));
    assert!(
        ui.key(key(KeyCode::Delete, KeyModifiers::NONE), now, 5)
            .is_none()
    );
    assert_eq!(ui.reason.as_deref(), Some("ab!"));
}

/// #3305: the results of a search that ended follow the files: an edit not yet
/// saved, its undo, a file made, changed and removed on disk. Ignored files
/// stay out, and the selection stays on its hit.
#[test]
fn search_results_follow_edits_and_files_on_disk() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    std::fs::create_dir(root.join(".git")).unwrap();
    std::fs::create_dir(root.join("sub")).unwrap();
    std::fs::write(root.join(".gitignore"), "*.log\n").unwrap();
    std::fs::write(root.join("b.txt"), "needle one\nneedle two\n").unwrap();
    std::fs::write(root.join("sub/c.txt"), "needle three\n").unwrap();
    let mut app = App::new(root.clone()).unwrap();
    app.set_sidebar_view(SidebarView::Search);
    app.search.query = String::from("needle");
    app.submit_search_query();
    let lists = |app: &mut App, want: &[&str]| {
        let shown = |app: &App| -> Vec<String> {
            let name = |h: &crate::search::SearchHit| {
                let file = h.path.strip_prefix(&root).unwrap().display().to_string();
                format!("{file}:{} {}", h.line_no, h.line_text)
            };
            app.search.hits.iter().map(name).collect()
        };
        crate::test_budget::await_spawned(
            std::time::Duration::from_secs(10),
            &format!("the results to be {want:?}"),
            || {
                app.drain_fs_events();
                app.drain_search_results();
                app.poll_search_refresh();
                shown(app) == want
            },
        );
    };
    let first = [
        "b.txt:1 needle one",
        "b.txt:2 needle two",
        "sub/c.txt:1 needle three",
    ];
    lists(&mut app, &first);
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(10),
        "the run to end and the watcher to start",
        || {
            app.drain_fs_events();
            app.drain_search_results();
            app.search.progress == crate::widgets::search::SearchProgress::Finished
                && app.fs_watch.watcher_installed()
        },
    );
    app.search.selected = 2;

    app.editor.open(&root.join("b.txt")).unwrap();
    app.focus_pane(Pane::Editor);
    for c in "needle zero".chars() {
        app.editor.insert_char(c);
    }
    app.editor.insert_newline();
    let edited = [
        "b.txt:1 needle zero",
        "b.txt:2 needle one",
        "b.txt:3 needle two",
        "sub/c.txt:1 needle three",
    ];
    lists(&mut app, &edited);
    assert_eq!(app.search.selected, 3, "still on needle three");

    while app.editor.dirty {
        app.editor.undo();
    }
    lists(&mut app, &first);
    assert_eq!(app.search.selected, 2);

    std::fs::write(root.join("noise.log"), "needle\n").unwrap();
    std::fs::write(root.join("a.txt"), "needle new\n").unwrap();
    std::fs::write(root.join("sub/c.txt"), "nothing\nneedle three\n").unwrap();
    let on_disk = [
        "a.txt:1 needle new",
        "b.txt:1 needle one",
        "b.txt:2 needle two",
        "sub/c.txt:2 needle three",
    ];
    lists(&mut app, &on_disk);
    assert_eq!(app.search.selected, 3, "still on needle three");

    // A folder goes with everything in it.
    std::fs::rename(root.join("sub"), tmp.path().join(".git/away")).unwrap();
    std::fs::remove_file(root.join("a.txt")).unwrap();
    lists(&mut app, &first[..2]);
    assert_eq!(app.search.selected, 1);
}

/// #3305: unsaved text in a split without the focus counts as much as in the
/// one with it, for a run and for keeping its hits up to date.
#[test]
fn search_results_keep_unsaved_hits_of_another_split() {
    let tmp = tempfile::tempdir().unwrap();
    let (a, b) = (tmp.path().join("a.txt"), tmp.path().join("b.txt"));
    std::fs::write(&a, "old\n").unwrap();
    std::fs::write(&b, "other\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&a).unwrap();
    app.focus_pane(Pane::Editor);
    "needle ".chars().for_each(|c| app.editor.insert_char(c));
    app.split_editor();
    app.editor.open(&b).unwrap();
    assert!(!app.editor.dirty, "the split with b.txt has the focus");
    let unsaved = app.unsaved_buffers_for_search();
    assert_eq!(unsaved, [(a.clone(), String::from("needle old"))]);

    app.set_sidebar_view(SidebarView::Search);
    app.search.query = String::from("needle");
    app.restart_search_refresh();
    app.focus_editor_group(true);
    assert!(app.editor.dirty, "the split with a.txt has it");
    app.poll_search_refresh();
    assert_eq!(app.next_search_refresh(), None, "nothing was edited");
    app.focus_editor_group(false);

    app.search.progress = crate::widgets::search::SearchProgress::Finished;
    app.search_files_changed([a.clone()].iter());
    crate::test_budget::await_spawned(std::time::Duration::from_secs(10), "the hit", || {
        app.poll_search_refresh() && app.search.hits.len() == 1
    });
}

/// #3305: a folder that goes away is reported by its own name; the unsaved text
/// of a file that was in it is still found.
#[test]
fn search_results_keep_unsaved_hits_of_a_folder_that_went_away() {
    let tmp = tempfile::tempdir().unwrap();
    let sub = tmp.path().join("sub");
    std::fs::create_dir(&sub).unwrap();
    let file = sub.join("a.txt");
    std::fs::write(&file, "old\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&file).unwrap();
    "needle ".chars().for_each(|c| app.editor.insert_char(c));
    app.set_sidebar_view(SidebarView::Search);
    app.search.query = String::from("needle");
    app.restart_search_refresh();
    app.search.progress = crate::widgets::search::SearchProgress::Finished;

    std::fs::remove_dir_all(&sub).unwrap();
    app.search_files_changed([sub].iter());
    crate::test_budget::await_spawned(std::time::Duration::from_secs(10), "the hit", || {
        app.poll_search_refresh() && app.search.hits.len() == 1
    });
}

/// #3305: files that change while another side bar is shown are searched on
/// coming back, and a hit about to be clicked does not move.
#[test]
fn search_results_wait_for_the_panel_and_the_pointer() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("a.txt");
    std::fs::write(&file, "needle\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.set_sidebar_view(SidebarView::Search);
    app.search.query = String::from("needle");
    app.search.run_query();
    app.set_sidebar_view(SidebarView::Explorer);
    std::fs::write(&file, "needle\nneedle\n").unwrap();
    app.search_files_changed([file.clone()].iter());
    app.poll_search_refresh();
    assert_eq!(app.next_search_refresh(), None, "the panel is hidden");

    app.set_sidebar_view(SidebarView::Search);
    let due = app.next_search_refresh().expect("it is searched again");
    app.search.last_inner = Rect::new(0, 0, 30, 20);
    app.search.pointer_moved(Some((3, 10)));
    assert!(
        app.next_search_refresh().unwrap() > due,
        "the pointer moved"
    );
    app.search.pointer_moved(None);
    assert_eq!(app.next_search_refresh(), Some(due));
    crate::test_budget::await_spawned(std::time::Duration::from_secs(10), "the second hit", || {
        app.poll_search_refresh() && app.search.hits.len() == 2
    });
}

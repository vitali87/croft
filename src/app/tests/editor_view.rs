//! How the editor draws a buffer: minimap, folding, wrap, gutter, scrolling
//! and inline decorations.

use super::*;

/// #682, #1231: minimap RGBA raster skips indentation and does not stretch
/// short files; viewport/selection compositing lightens visible rows and tints
/// selected rows; braille folding maps 2x4 dot blocks; PNG encoding roundtrips
/// and compresses typical strips compactly.
#[test]
fn minimap_raster_overlay_braille_and_png_encoding() {
    let bg = (0u8, 0, 0);
    let fg = (200u8, 200, 200);

    // Indentation reads as bg, glyph reads as fg.
    let mut e = crate::widgets::editor::Editor::new();
    e.lines = vec![String::from("  x"), String::new()];
    let buf = e.minimap_rgba(4, 2, 2, bg, fg);
    let px = |x: u32, y: u32| {
        let i = ((y * 4 + x) * 4) as usize;
        (buf[i], buf[i + 1], buf[i + 2])
    };
    assert_eq!(px(0, 0), bg, "indentation stays background");
    assert_eq!(px(1, 0), bg, "indentation stays background");
    assert_eq!(px(2, 0), fg, "the glyph is painted in the default fg");

    // Short file occupies top content_h rows rather than stretching down canvas.
    e.lines = vec![String::from("x"), String::from("y")];
    let short = e.minimap_rgba(1, 10, 4, bg, fg);
    let py = |y: u32| {
        let i = (y * 4) as usize;
        (short[i], short[i + 1], short[i + 2])
    };
    assert_eq!(py(0), fg, "first line sits at the top");
    assert_eq!(
        py(8),
        bg,
        "rows past the content stay background, not stretched"
    );

    // Viewport box lightens only visible rows; selection band tints selected rows.
    let base = vec![0u8; 4 * 4];
    let vp = composite_minimap_viewport(
        &base,
        1,
        4,
        MinimapOverlay {
            top: 0,
            rows: 2,
            total: 4,
            light: false,
            selection: None,
            sel_rgb: (0, 0, 0),
            content_h: 4,
        },
    );
    assert!(vp[0] > 0 && vp[4] > 0, "visible rows lightened");
    assert_eq!(vp[12], 0, "off-screen row untouched");

    let sel = composite_minimap_viewport(
        &base,
        1,
        4,
        MinimapOverlay {
            top: 0,
            rows: 1,
            total: 4,
            light: false,
            selection: Some((2, 3)),
            sel_rgb: (255, 0, 0),
            content_h: 4,
        },
    );
    assert!(sel[8] > 0 && sel[12] > 0, "selected rows tinted");

    // Braille folding maps blank, single dot, and full 2x4 dot blocks.
    let ink = (200, 100, 50);
    let (bw, bh) = (2 * MINIMAP_TEXT_CHARS_PER_DOT, 4);
    let mut rgba = vec![0u8; (bw * bh * 4) as usize];
    for px in rgba.chunks_exact_mut(4) {
        px[3] = 0xff;
    }
    assert_eq!(
        braille_minimap(&rgba, bw, bh, bg, 1, 1),
        [None],
        "a blank block is a blank cell"
    );
    rgba[4..7].copy_from_slice(&[ink.0, ink.1, ink.2]);
    assert_eq!(
        braille_minimap(&rgba, bw, bh, bg, 1, 1),
        [Some(('\u{2801}', ink))]
    );
    for px in rgba.chunks_exact_mut(4) {
        px[..3].copy_from_slice(&[ink.0, ink.1, ink.2]);
    }
    assert_eq!(
        braille_minimap(&rgba, bw, bh, bg, 1, 1),
        [Some(('\u{28ff}', ink))]
    );

    // PNG roundtrip and compact compression on a 400-line strip.
    let tiny = rgba_to_png(vec![1u8; 2 * 2 * 4], 2, 2).expect("encode");
    assert_eq!(&tiny[1..4], b"PNG");
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.lines = (0..400)
        .map(|i| format!("    let value_{i} = compute(a, b, {i}); // note"))
        .collect();
    let (w, h) = (6 * 9, 45 * 18);
    let strip = app
        .editor
        .minimap_rgba(w, h, h, (30, 30, 30), (200, 200, 200));
    let png = super::rgba_to_png(strip, w, h).unwrap();
    assert!(png.len() < 1500, "{} bytes", png.len());
    assert!(image::load_from_memory(&png).is_ok());
}

/// Centring a line before the first render moves the cursor and leaves five
/// lines of context above it, saturating at row 0 near the top.
#[test]
fn centring_a_line_before_the_first_render_leaves_context_above() {
    let mut e = crate::widgets::editor::Editor::new();
    e.lines = (0..200).map(|i| format!("line {i}")).collect();
    assert_eq!(e.text_rows(), 0, "precondition: not rendered yet");
    e.goto_line_centered(100);
    assert_eq!(e.cursor_row, 100, "caret jumps to target line");
    assert_eq!(e.scroll, 95, "five lines of context above the target");
    e.goto_line_centered(2);
    assert_eq!(e.scroll, 0, "near the top it saturates at 0");
}

/// An app with a 300-line Rust file open, in a terminal that cannot draw
/// inline images (tmux, Alacritty, GNOME Terminal, plain xterm).
fn text_minimap_app() -> (tempfile::TempDir, App) {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("long.rs");
    let body: String = (0..300)
        .map(|i| format!("fn f{i}() {{ let value = {i}; }}\n"))
        .collect();
    std::fs::write(&path, body).unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.inline_protocol = crate::iterm2_inline::InlineImageProtocol::None;
    app.cell_pixel = None;
    app.editor.open(&path).unwrap();
    (tmp, app)
}

/// Whether `s` starts with a non-empty braille pattern glyph.
fn is_braille(s: &str) -> bool {
    s.chars()
        .next()
        .is_some_and(|c| ('\u{2801}'..='\u{28ff}').contains(&c))
}

/// The braille cells drawn inside `r`.
fn braille_in(term: &ratatui::Terminal<ratatui::backend::TestBackend>, r: Rect) -> usize {
    let buf = term.backend().buffer();
    let mut n = 0;
    for y in r.y..r.y + r.height {
        for x in r.x..r.x + r.width {
            if is_braille(buf[(x, y)].symbol()) {
                n += 1;
            }
        }
    }
    n
}

/// #1231: without inline images the minimap draws as a braille strip right of
/// the text, jumps on click, hides cleanly when toggled off, explains when an
/// editor is too narrow, and tracks the active group in a split.
#[test]
fn text_minimap_draws_braille_clicks_splits_and_toggles() {
    let (_tmp, mut app) = text_minimap_app();
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(160, 40)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let strip = app.minimap.img_rect;
    assert_eq!(strip.width, 6, "the strip is carved: {strip:?}");
    assert!(
        braille_in(&term, strip) > 0,
        "the strip shows the file's shape:\n{}",
        screen_text(&term)
    );
    let text = app.editor.last_full_area;
    assert_eq!(
        strip.x,
        text.x + text.width,
        "the strip sits right of the text"
    );

    // Clicking the bottom of the strip jumps near the end of the file.
    assert_eq!(app.editor.scroll, 0);
    left_click(&mut app, strip.x + 2, strip.y + strip.height - 1);
    assert!(
        app.editor.cursor_row > 250,
        "bottom of the strip jumps near the end: row {}",
        app.editor.cursor_row
    );

    // Toggling off clears the strip and braille glyphs.
    app.toggle_minimap();
    assert_eq!(app.status, "Minimap off");
    term.draw(|f| app.render(f)).unwrap();
    assert_eq!(app.minimap.img_rect, Rect::default());
    let screen = screen_text(&term);
    assert!(
        !screen.chars().any(|c| is_braille(&c.to_string())),
        "{screen}"
    );

    // Toggling on in a narrow editor explains why it stays hidden; with room it just says on.
    draw(&mut app, 70, 30);
    app.toggle_minimap();
    assert!(
        app.status.starts_with("Minimap on") && app.status.contains("wide"),
        "{}",
        app.status
    );
    app.toggle_minimap();
    draw(&mut app, 160, 40);
    app.toggle_minimap();
    assert_eq!(app.status, "Minimap on");

    // In a split, the minimap stays beside the active group.
    app.split_editor();
    assert!(app.editor_layout.is_split());
    let mut wide = ratatui::Terminal::new(ratatui::backend::TestBackend::new(200, 40)).unwrap();
    wide.draw(|f| app.render(f)).unwrap();
    let strip = app.minimap.img_rect;
    let active = app.editor.last_full_area;
    assert_eq!(strip.width, 6, "a split keeps the minimap: {strip:?}");
    assert!(braille_in(&wide, strip) > 0, "{}", screen_text(&wide));
    assert!(
        strip.x == active.x + active.width || strip.x + strip.width == active.x,
        "the strip is beside the active group: strip {strip:?}, group {active:?}"
    );
}

/// #682: typing throttles minimap rebakes to `MINIMAP_EDIT_REBAKE` and fires
/// one deferred tick; content rebakes replace the image in place without
/// arming a full-screen clear, scrolling rebakes immediately, and moving the
/// strip arms the eviction clear.
#[test]
fn minimap_overlay_rebakes_in_place_throttles_typing_and_clears_on_move() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.cell_pixel = Some((8, 16));
    app.inline_protocol = crate::iterm2_inline::InlineImageProtocol::Kitty;
    app.editor.lines = (0..80).map(|i| format!("line {i}")).collect();
    let strip = ratatui::layout::Rect {
        x: 100,
        y: 1,
        width: 6,
        height: 40,
    };
    app.update_minimap_overlay(strip);
    let first = app.minimap_image_payload().map(|(o, _)| o.to_string());
    assert!(first.is_some(), "minimap must bake");
    let _ = app.consume_minimap_image_clear();
    app.mark_minimap_image_displayed();

    // Same-line edit right after a bake waits until MINIMAP_EDIT_REBAKE.
    app.editor.lines[0] = String::from("changed");
    app.editor.edit_seq += 1;
    app.update_minimap_overlay(strip);
    assert_eq!(
        app.minimap_image_payload().map(|(o, _)| o.to_string()),
        first,
        "a keystroke right after a bake waits"
    );
    assert!(!app.tick_minimap(), "not due yet");
    app.minimap.baked_at = Some(std::time::Instant::now() - super::MINIMAP_EDIT_REBAKE);
    assert!(app.tick_minimap(), "the wait is over: redraw");
    assert!(!app.tick_minimap(), "one redraw per deferred bake");
    app.update_minimap_overlay(strip);
    assert!(
        !app.consume_minimap_image_clear(),
        "deferred content rebake replaces in place"
    );
    assert_ne!(
        app.minimap_image_payload().map(|(o, _)| o.to_string()),
        first,
        "the deferred edit is baked"
    );
    assert!(!app.tick_minimap());

    // Line-count change also rebakes in place without blanking the screen.
    app.mark_minimap_image_displayed();
    app.editor.lines.push(String::from("one more line"));
    app.editor.edit_seq += 1;
    app.update_minimap_overlay(strip);
    assert!(
        !app.consume_minimap_image_clear(),
        "a content-only minimap change must replace in place, not blank the screen"
    );
    assert!(app.minimap_image_payload().is_some());

    // Scrolling rebakes immediately without throttling.
    app.editor.scroll = 5;
    let before = app.minimap_image_payload().map(|(o, _)| o.to_string());
    app.update_minimap_overlay(strip);
    assert_ne!(
        app.minimap_image_payload().map(|(o, _)| o.to_string()),
        before
    );

    // Moving the strip arms the eviction clear so no ghost remains.
    app.mark_minimap_image_displayed();
    let moved = ratatui::layout::Rect { x: 60, ..strip };
    app.update_minimap_overlay(moved);
    assert!(
        app.consume_minimap_image_clear(),
        "a moved minimap strip must arm the eviction clear"
    );
}

/// Under Croft Present, the first frame skips the full-canvas raster
/// glow pass so launch latency stays flat; once `startup_gate` opens,
/// `tick_minimap` requests one redraw and the rebake applies the glow.
#[test]
fn present_defers_minimap_glow_past_first_frame_and_rebakes_on_tick() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.apply_theme(crate::theme::Theme::from_id("present"));
    app.cell_pixel = Some((8, 16));
    app.inline_protocol = crate::iterm2_inline::InlineImageProtocol::Kitty;
    app.last_frame_area = ratatui::layout::Rect::new(0, 0, 120, 40);
    app.editor.lines = (0..80).map(|i| format!("line {i}")).collect();
    let strip = ratatui::layout::Rect {
        x: 112,
        y: 1,
        width: 6,
        height: 36,
    };

    app.update_minimap_overlay_deferring(strip, true);
    let first_payload = app
        .minimap_image_payload()
        .map(|(o, _)| o.to_string())
        .expect("minimap bakes on first frame");
    assert!(app.minimap.glow_deferred, "glow pass marked deferred");
    assert!(
        app.minimap.base.as_ref().unwrap().sig.7.is_none(),
        "first frame skips the full-canvas glow pass"
    );
    assert!(
        !app.tick_minimap_with_pending(true),
        "tick does not fire while the first frame is still pending"
    );

    assert!(
        app.tick_minimap_with_pending(false),
        "tick requests redraw once first frame completes"
    );
    assert!(
        !app.tick_minimap_with_pending(false),
        "deferred glow triggers at most one redraw"
    );

    app.update_minimap_overlay_deferring(strip, false);
    assert!(!app.minimap.glow_deferred);
    let base = app.minimap.base.as_ref().unwrap();
    assert!(base.sig.7.is_some(), "second frame applies ambient glow");
    let br_idx = (((base.h - 1) * base.w + (base.w - 1)) * 4) as usize;
    assert!(
        base.rgba[br_idx] > 10 && base.rgba[br_idx] > base.rgba[br_idx + 2],
        "bottom-right minimap pixel glows warm amber: {:?}",
        &base.rgba[br_idx..br_idx + 4]
    );
    assert_ne!(
        app.minimap_image_payload().map(|(o, _)| o.to_string()),
        Some(first_payload),
        "rebaked minimap payload reflects the ambient glow"
    );
}

/// #1544, #1570: clicking/dragging only the line-number columns selects whole
/// lines (never setting breakpoints); blank chevron, spacer, text body, and
/// `LineNumbers::Off` move the caret without selecting; the fold chevron folds
/// while off-line and Shift+lane clicks set no breakpoints.
#[test]
fn gutter_and_line_number_clicks_select_lines_without_false_breakpoints() {
    use crate::widgets::editor::LineNumbers;
    use crossterm::event::{MouseButton, MouseEventKind};

    let (mut app, _tmp, f) = app_with_painted_file("l1\nl2\nl3\nl4\nl5\n");
    let x = app.editor.last_inner.x;
    let y = app.editor.last_inner.y;
    let number = x + 2;
    let spacer = x + app.editor.last_gutter_width - 1;
    let text_x = x + app.editor.last_gutter_width + 1;
    let selected = |app: &App| app.editor.selection.map(|s| s.normalised());

    // Line-number click selects the line; dragging down or up selects whole lines.
    click_and_release(&mut app, number, y + 1);
    assert_eq!(selected(&app), Some(((1, 0), (2, 0))));
    for (from, to, want, caret) in [(1, 3, ((1, 0), (4, 0)), 4), (3, 0, ((0, 0), (4, 0)), 0)] {
        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            number,
            y + from,
        ));
        app.handle_mouse(mouse(
            MouseEventKind::Drag(MouseButton::Left),
            number,
            y + to,
        ));
        app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), number, y + to));
        assert_eq!(selected(&app), Some(want));
        assert_eq!(app.editor.cursor_row, caret, "{from}->{to}");
    }

    // Text click moves the caret; neither text nor number click sets a breakpoint.
    app.editor_click.clear();
    click_and_release(&mut app, text_x + 1, y + 3);
    assert_eq!(app.editor.cursor_row, 3, "the text click moves the caret");
    assert!(app.editor.breakpoint_lines(&f).is_empty());

    // Non-number gutter columns (blank chevron, spacer) and LineNumbers::Off do not select.
    for col in [x + 1, spacer] {
        app.editor_click.clear();
        click_and_release(&mut app, col, y + 1);
        assert_eq!(selected(&app), None, "column {col} selects nothing");
        assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (1, 0));
    }
    app.editor.line_numbers = LineNumbers::Off;
    draw(&mut app, 100, 30);
    app.editor_click.clear();
    click_and_release(&mut app, x + 2, y + 2);
    assert_eq!(selected(&app), None, "no numbers, no line selection");
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (2, 0));

    // Fold chevron folds body; off-line and Shift+click in lane set no breakpoints.
    let (mut py, _tmp2, pf) = app_with_painted_file("def f():\n    a = 1\n    b = 2\n");
    let px = py.editor.last_inner.x;
    let py_y = py.editor.last_inner.y;
    click_and_release(&mut py, px + 1, py_y);
    assert!(py.editor.is_line_hidden(1), "the chevron folds the body");
    assert!(py.editor.breakpoint_lines(&pf).is_empty());
    py.editor_click.clear();
    click_and_release(&mut py, px, py_y + 20);
    assert!(py.editor.breakpoint_lines(&pf).is_empty(), "no line there");
    py.editor_click.clear();
    let mut shift = mouse(MouseEventKind::Down(MouseButton::Left), px, py_y);
    shift.modifiers = KeyModifiers::SHIFT;
    py.handle_mouse(shift);
    assert!(
        py.editor.breakpoint_lines(&pf).is_empty(),
        "Shift+click keeps extending the selection"
    );
}

/// #1570: a third click on the same cell inside the double-click window
/// selects the whole line, newline included, so typing replaces it. It used
/// to start over as a single click and drop the word the double selected.
/// Holding the third press and dragging extends the selection by lines.
#[test]
fn a_triple_click_selects_the_line_and_a_drag_extends_it_by_lines() {
    use crossterm::event::{MouseButton, MouseEventKind};
    let (mut app, _tmp, _f) = app_with_painted_file("def f():\n    return 1\n    pass\n");
    let col = app.editor.last_inner.x + app.editor.last_gutter_width + 1 + 6;
    let row = app.editor.last_inner.y + 1;
    click_and_release(&mut app, col, row);
    click_and_release(&mut app, col, row);
    assert_eq!(
        app.editor.selection.map(|s| s.normalised()),
        Some(((1, 4), (1, 10))),
        "the double selects `return`"
    );
    click_and_release(&mut app, col, row);
    assert_eq!(
        app.editor.selection.map(|s| s.normalised()),
        Some(((1, 0), (2, 0))),
        "the triple selects line 2 through the start of line 3"
    );
    app.handle_key(key(KeyCode::Char('Z'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.lines, ["def f():", "Z    pass"]);

    let (mut app, _tmp, _f) = app_with_painted_file("def f():\n    return 1\n    pass\n");
    click_and_release(&mut app, col, row);
    click_and_release(&mut app, col, row);
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), col, row));
    app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), col, row + 1));
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), col, row + 1));
    assert_eq!(
        app.editor.selection.map(|s| s.normalised()),
        Some(((1, 0), (2, 8))),
        "the drag takes whole lines 2 and 3, the last to its end"
    );
}

/// Dragging from editor line numbers across into the Explorer must not move
/// the tree selection and still finishes the line-selection gesture cleanly.
#[test]
fn dragging_line_numbers_into_the_explorer_does_not_change_the_tree_selection() {
    use crossterm::event::{MouseButton, MouseEventKind};
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("a.txt");
    std::fs::write(&f, "l1\nl2\nl3\nl4\n").unwrap();
    std::fs::write(tmp.path().join("b.txt"), "b").unwrap();
    std::fs::write(tmp.path().join("c.txt"), "c").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&f).unwrap();
    draw(&mut app, 120, 40);

    app.tree.select(0);
    let number = app.editor.last_inner.x + 2;
    let y = app.editor.last_inner.y;
    let tree_col = app.tree.last_inner.x + 2;
    let tree_row = app.tree.last_inner.y + 2;
    assert!(
        app.tree.node_at_y(tree_row).is_some_and(|i| i != 0),
        "precondition: target tree row must name a different node than index 0"
    );

    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        number,
        y + 1,
    ));
    app.handle_mouse(mouse(
        MouseEventKind::Drag(MouseButton::Left),
        tree_col,
        tree_row,
    ));
    assert_eq!(
        app.tree.selected, 0,
        "an editor line-number drag crossing into Explorer must not move the tree selection"
    );
    app.handle_mouse(mouse(
        MouseEventKind::Up(MouseButton::Left),
        tree_col,
        tree_row,
    ));
    assert_eq!(
        app.editor.selection.map(|s| s.normalised()),
        Some(((1, 0), (2, 0)))
    );
    assert!(app.gesture.is_none());
}

/// #1563, #1569: with word wrap enabled, Down/Up at the edges reach the ends
/// of the last/first wrapped rows, Shift+End selects to the wrapped row break
/// then to line end on a second press, and Ctrl+A/Ctrl+E jump to logical ends
/// in one press.
#[test]
fn wrapped_navigation_arrows_shift_end_and_readline_ctrl_a_e() {
    use ratatui::widgets::Widget as _;

    // #1563: Down on last wrapped row -> line end; Up on first row -> col 0.
    let (_tmp, mut app) = app_with_run_script();
    let last = app.editor.lines.len() - 1;
    let long = "done # ".to_string() + &"word ".repeat(30);
    app.editor.lines[last] = long.clone();
    app.editor.toggle_wrap();
    assert!(app.editor.wrap_enabled());
    let area = Rect::new(0, 0, 40, 20);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    (&mut *app.editor).render(area, &mut buf);

    app.editor.cursor_row = last;
    app.editor.cursor_col = 2;
    for _ in 0..10 {
        app.handle_key(key(KeyCode::Down, KeyModifiers::NONE))
            .unwrap();
    }
    assert_eq!(
        (app.editor.cursor_row, app.editor.cursor_col),
        (last, long.chars().count())
    );
    app.editor.cursor_row = 0;
    app.editor.cursor_col = 6;
    app.handle_key(key(KeyCode::Up, KeyModifiers::NONE))
        .unwrap();
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (0, 0));

    // #1569: Shift+End selects one wrapped row then full line. On macOS Ctrl+A/E hit logical ends.
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("long.txt");
    let words: Vec<String> = (0..60).map(|i| format!("word{i}")).collect();
    std::fs::write(&f, format!("Notes: {}\n", words.join(" "))).unwrap();
    let mut wrap_app = App::new(tmp.path().to_path_buf()).unwrap();
    wrap_app.editor.open(&f).unwrap();
    wrap_app.editor.toggle_wrap();
    assert!(wrap_app.editor.wrap_enabled());
    wrap_app.focus_pane(Pane::Editor);
    draw(&mut wrap_app, 100, 30);

    wrap_app.handle_editor_key(key(KeyCode::Down, KeyModifiers::NONE));
    let row_start = wrap_app.editor.cursor_col;
    assert!(row_start > 0, "Down moved onto row 2 of line 1");
    wrap_app.handle_editor_key(key(KeyCode::End, KeyModifiers::SHIFT));
    let selected = wrap_app.editor.selection_text();
    assert!(
        !selected.is_empty() && selected.len() < 60,
        "one row, not the paragraph: {selected:?}"
    );
    assert_eq!(
        wrap_app.editor.lines[0]
            .chars()
            .nth(wrap_app.editor.cursor_col),
        Some(' '),
        "up to the space the row breaks at: {selected:?}"
    );
    wrap_app.handle_editor_key(key(KeyCode::End, KeyModifiers::SHIFT));
    let selected = wrap_app.editor.selection_text();
    assert!(selected.ends_with("word59"), "{selected:?}");

    wrap_app.editor.selection = None;
    wrap_app.editor.cursor_col = row_start + 3;
    if !cfg!(target_os = "macos") {
        wrap_app.handle_editor_key(ctrl('a'));
        assert_eq!(
            wrap_app.editor.selection_text(),
            wrap_app.editor.lines.join("\n")
        );
        return;
    }
    wrap_app.handle_editor_key(key(KeyCode::Char('e'), KeyModifiers::CONTROL));
    assert_eq!(
        wrap_app.editor.cursor_col,
        wrap_app.editor.lines[0].chars().count()
    );
    wrap_app.editor.cursor_col = row_start + 3;
    wrap_app.handle_editor_key(key(KeyCode::Char('a'), KeyModifiers::CONTROL));
    assert_eq!(wrap_app.editor.cursor_col, 0);
}

/// Editor scrolling: dragging the horizontal scrollbar pans and releases its
/// gesture, Home resets horizontal scroll after panning right, and the mouse
/// wheel scrolls long text files down and back up.
#[test]
fn editor_scrolling_hscrollbar_drag_wheel_and_home_reset() {
    use crossterm::event::{MouseButton, MouseEventKind};

    // Horizontal scrollbar click/drag/release.
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let f = tmp.path().join("long.txt");
    let long: String = std::iter::repeat_n('z', 500).collect();
    std::fs::write(&f, format!("{long}\n")).unwrap();
    app.editor.open(&f).unwrap();
    app.focus_pane(Pane::Editor);

    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let bar = app.editor.last_hscrollbar;
    assert!(
        bar.width > 0 && bar.height == 1,
        "an overflowing line must paint a horizontal scrollbar"
    );

    let right_x = bar.x + bar.width - 1;
    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        right_x,
        bar.y,
    ));
    assert!(
        app.editor.scroll_col > 0,
        "clicking the right of the track must pan right"
    );
    let after_down = app.editor.scroll_col;
    app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), bar.x, bar.y));
    assert_eq!(app.editor.scroll_col, 0, "dragging left edge pans home");
    assert_ne!(after_down, app.editor.scroll_col);
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), bar.x, bar.y));
    assert!(
        app.gesture != Some(Gesture::EditorHScrollbar),
        "releasing must clear the drag flag"
    );

    // Home after scrolling far right resets both cursor_col and scroll_col.
    let tmp2 = tempfile::tempdir().unwrap();
    let (mut wide, _wterm) = wide_line_app(tmp2.path());
    wide.handle_key(key(KeyCode::End, KeyModifiers::NONE))
        .unwrap();
    wide.editor.scroll_col = 500;
    wide.editor.cursor_col = 600;
    wide.handle_key(key(KeyCode::Home, KeyModifiers::NONE))
        .unwrap();
    assert_eq!((wide.editor.cursor_col, wide.editor.scroll_col), (0, 0));

    // Wheel scrolls a long text file down and back up.
    let tmp3 = tempfile::tempdir().unwrap();
    let tall = tmp3.path().join("tall.txt");
    let body: String = (0..500).map(|i| format!("line {i}\n")).collect();
    std::fs::write(&tall, body).unwrap();
    let mut wheel_app = App::new(tmp3.path().to_path_buf()).unwrap();
    wheel_app.editor.open(&tall).unwrap();
    let (col, row) = place_editor_pane(&mut wheel_app);
    wheel(&mut wheel_app, MouseEventKind::ScrollDown, col, row);
    assert_eq!(wheel_app.editor.scroll, 3, "wheel down scrolls text");
    wheel(&mut wheel_app, MouseEventKind::ScrollUp, col, row);
    assert_eq!(wheel_app.editor.scroll, 0, "wheel up scrolls text back");
}

/// #1352: F7 in an editor tab walks its change bars (line 5, then the
/// deletion boundary at line 9) and wraps; Shift+F7 goes back.
#[test]
fn next_change_in_the_editor_walks_the_change_bars_and_wraps() {
    let (mut app, _t) = app_with_change_bars();
    app.editor.cursor_row = 0;
    let f7 = |app: &mut App, m: KeyModifiers| {
        app.handle_key(key(KeyCode::F(7), m)).unwrap();
        app.editor.cursor_row
    };
    assert_eq!(f7(&mut app, KeyModifiers::NONE), 4);
    assert_eq!(f7(&mut app, KeyModifiers::NONE), 8);
    assert_eq!(f7(&mut app, KeyModifiers::NONE), 4, "wraps to the first");
    assert_eq!(f7(&mut app, KeyModifiers::SHIFT), 8, "Shift+F7 wraps back");
    assert_eq!(f7(&mut app, KeyModifiers::SHIFT), 4);
}

/// #349: inline blame annotates only the cursor line and toggles cleanly via
/// `ToggleInlineBlame`; `ToggleProvenance` persists across `sync_blame` and
/// reaches every tab across split groups via `sync_focus_flags`.
#[test]
fn inline_blame_paints_cursor_line_and_toggles_with_provenance_lens() {
    use crate::widgets::command_palette::Command;

    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("m.rs");
    std::fs::write(&f, "fn main() {}\nlet x = 1;\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&f).unwrap();
    app.focus_pane(Pane::Editor);
    app.editor.cursor_row = 0;
    app.editor.set_blame(
        f,
        Some(crate::git::Blame::new(
            vec![
                std::sync::Arc::new(crate::git::BlameCommit {
                    hash: "abc12345".into(),
                    summary: "init".into(),
                    author: "Vitali".into(),
                    age_secs: 3600,
                    uncommitted: false,
                }),
                std::sync::Arc::new(crate::git::BlameCommit {
                    hash: "abc12345".into(),
                    summary: "add x".into(),
                    author: "Alice".into(),
                    age_secs: 60,
                    uncommitted: false,
                }),
            ],
            None,
        )),
    );
    let whole = draw_screen(&mut app, 120, 30);
    assert!(
        whole.contains("Vitali, 1 hour ago"),
        "cursor line blame annotation must render:\n{whole}"
    );
    assert!(
        !whole.contains("Alice"),
        "only the cursor line is annotated, not every line"
    );

    // ToggleInlineBlame pref + sync_blame.
    assert!(app.inline_blame_enabled, "inline blame is on by default");
    app.run_command(Command::ToggleInlineBlame);
    assert!(!app.inline_blame_enabled);
    app.sync_blame();
    assert!(!app.editor.blame_enabled);
    app.run_command(Command::ToggleInlineBlame);
    assert!(app.inline_blame_enabled);
    app.sync_blame();
    assert!(app.editor.blame_enabled);

    // ToggleProvenance across tabs and split groups via sync_blame and sync_focus_flags.
    let mut lens = editor_app_with_lines(&["one", "two"]);
    assert!(!lens.editor.provenance_overlay, "off by default");
    lens.editor
        .push_editor(crate::widgets::editor::Editor::new());
    assert!(lens.editor.editors.len() >= 2);
    lens.editor.path = Some(std::path::PathBuf::from("split-anchor.txt"));
    lens.split_editor();

    lens.run_command(Command::ToggleProvenance);
    assert!(lens.editor.provenance_overlay);
    assert_eq!(lens.status, "Provenance: on");
    lens.sync_blame();
    assert!(lens.editor.provenance_overlay, "tick sync keeps it on");
    lens.sync_focus_flags();
    assert!(
        every_editor(&lens).iter().all(|e| e.provenance_overlay),
        "every tab in every group carries the lens after sync"
    );

    lens.run_command(Command::ToggleProvenance);
    lens.sync_blame();
    lens.sync_focus_flags();
    assert!(
        every_editor(&lens).iter().all(|e| !e.provenance_overlay),
        "toggling again turns every tab off"
    );
}

/// #349: the diff group-by-seat lens reports seats per added line and toggles
/// off cleanly, splits lone carriage returns the same way the diff opener
/// does, and reloads against rebuilt rows when `refresh_open_diff_views` runs.
#[test]
fn group_by_seat_diff_lens_reports_seats_handles_lone_cr_and_survives_rebuild() {
    use crate::provenance::Seat;
    use crate::widgets::command_palette::Command;

    // 1. Reports seats + unrecorded lines, updates status, toggles off.
    {
        let tmp = tempfile::tempdir().unwrap();
        let hist = tempfile::tempdir().unwrap();
        let f = tmp.path().join("note.txt");
        std::fs::write(&f, "kept\nmine\nnobody's\n").unwrap();
        let mut seats = crate::provenance::Provenance::new();
        seats.record(1..2, Seat::Me);
        crate::history::record_with_seats_in(
            hist.path(),
            &f,
            &std::fs::read(&f).unwrap(),
            1_000,
            &seats,
        )
        .unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.history_root = hist.path().to_path_buf();
        app.focus_pane(Pane::Editor);
        app.editor
            .open_head_diff_with_text(
                std::path::PathBuf::from("note.txt (HEAD)"),
                "kept\n",
                &f,
                true,
            )
            .unwrap();
        assert!(!app.editor.diff.as_ref().unwrap().group_by_seat);
        app.run_command(Command::DiffToggleGroupBySeat);
        let diff = app.editor.diff.as_ref().unwrap();
        assert!(diff.group_by_seat);
        assert_eq!(diff.seat_summary(), "you 1 \u{2022} unrecorded 1");
        assert_eq!(
            app.status,
            "Diff: group by seat \u{2022} you 1 \u{2022} unrecorded 1"
        );
        app.run_command(Command::DiffToggleGroupBySeat);
        assert!(!app.editor.diff.as_ref().unwrap().group_by_seat);
    }

    // 2. Handles a lone CR inside a line consistently with str::lines.
    {
        let tmp = tempfile::tempdir().unwrap();
        let hist = tempfile::tempdir().unwrap();
        let f = tmp.path().join("note.txt");
        std::fs::write(&f, "kept\na\rb\n").unwrap();
        let mut seats = crate::provenance::Provenance::new();
        seats.record(1..2, Seat::Me);
        crate::history::record_with_seats_in(
            hist.path(),
            &f,
            &std::fs::read(&f).unwrap(),
            1_000,
            &seats,
        )
        .unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.history_root = hist.path().to_path_buf();
        app.focus_pane(Pane::Editor);
        app.editor
            .open_head_diff_with_text(
                std::path::PathBuf::from("note.txt (HEAD)"),
                "kept\n",
                &f,
                true,
            )
            .unwrap();
        assert_eq!(app.editor.diff.as_ref().unwrap().right_lines.len(), 2);
        app.run_command(Command::DiffToggleGroupBySeat);
        assert_eq!(app.editor.diff.as_ref().unwrap().seat_summary(), "you 1");
    }

    // 3. Survives refresh_open_diff_views rebuild and reloads new seats.
    {
        let (tmp, f) = repo_with_seed("kept\n");
        let hist = tempfile::tempdir().unwrap();
        std::fs::write(&f, "kept\nmine\n").unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.history_root = hist.path().to_path_buf();
        app.focus_pane(Pane::Editor);
        let record = |millis: u64, seats: &crate::provenance::Provenance| {
            crate::history::record_with_seats_in(
                hist.path(),
                &f,
                &std::fs::read(&f).unwrap(),
                millis,
                seats,
            )
            .unwrap();
        };
        let mut seats = crate::provenance::Provenance::new();
        seats.record(1..2, Seat::Me);
        record(1_000, &seats);
        app.editor
            .open_head_diff_with_text(
                std::path::PathBuf::from("seed.txt (HEAD)"),
                "kept\n",
                &f,
                true,
            )
            .unwrap();
        app.tag_open_diff(crate::widgets::diff::DiffSource::HeadVsWorking {
            root: tmp.path().to_path_buf(),
            rel: String::from("seed.txt"),
        });
        app.run_command(Command::DiffToggleGroupBySeat);
        assert_eq!(app.editor.diff.as_ref().unwrap().seat_summary(), "you 1");

        rewrite_later(&f, "kept\nmine\ntheirs\n");
        let mut seats2 = crate::provenance::Provenance::new();
        seats2.record(1..2, Seat::Me);
        seats2.record(2..3, Seat::Agent(String::from("pane 2")));
        record(500_000, &seats2);
        let no_paths = std::collections::BTreeSet::new();
        assert!(app.refresh_open_diff_views(false, &[], &no_paths));
        let diff = app.editor.diff.as_ref().unwrap();
        assert_eq!(diff.right_lines.len(), 3);
        assert!(diff.group_by_seat, "lens stays on across rebuild");
        assert_eq!(diff.seat_summary(), "you 1 \u{2022} agent (pane 2) 1");
    }
}

/// #349: the group-by-seat lens refuses a seat map whose text no longer
/// matches the diff view's rows (even on same-length rewrites), and refuses
/// non-working-tree diffs such as Timeline snapshot diffs.
#[test]
fn group_by_seat_diff_lens_refuses_stale_and_non_working_tree_diffs() {
    use crate::provenance::Seat;
    use crate::widgets::command_palette::Command;

    // 1. Same-length rewrite on disk: newer map is refused for stale rows.
    let tmp = tempfile::tempdir().unwrap();
    let hist = tempfile::tempdir().unwrap();
    let f = tmp.path().join("note.txt");
    std::fs::write(&f, "kept\nmine\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.history_root = hist.path().to_path_buf();
    app.focus_pane(Pane::Editor);
    app.editor
        .open_head_diff_with_text(
            std::path::PathBuf::from("note.txt (HEAD)"),
            "kept\n",
            &f,
            true,
        )
        .unwrap();
    std::fs::write(&f, "kept\nelse\n").unwrap();
    let mut seats = crate::provenance::Provenance::new();
    seats.record(1..2, Seat::Me);
    crate::history::record_with_seats_in(
        hist.path(),
        &f,
        &std::fs::read(&f).unwrap(),
        1_000,
        &seats,
    )
    .unwrap();
    app.run_command(Command::DiffToggleGroupBySeat);
    let diff = app.editor.diff.as_ref().unwrap();
    assert_eq!(diff.right_lines, ["kept", "mine"]);
    assert_eq!(
        diff.seat_summary(),
        "unrecorded 1",
        "newer map refused for lines the view does not show"
    );

    // 2. Non-working-tree diff (left_is_git_head = false): lens stays off.
    let f2 = tmp.path().join("snap.txt");
    std::fs::write(&f2, "one\n").unwrap();
    app.editor
        .open_head_diff_with_text(
            std::path::PathBuf::from("snap.txt (snapshot)"),
            "old\n",
            &f2,
            false,
        )
        .unwrap();
    app.run_command(Command::DiffToggleGroupBySeat);
    assert!(!app.editor.diff.as_ref().unwrap().group_by_seat);
    assert!(
        app.status.contains("working tree"),
        "and says why: {}",
        app.status
    );
}

/// #349: provenance survives restart for unchanged UTF-8, empty, and UTF-16LE
/// files, returns after same-path buffer swaps (`revert_to_disk` and `open`),
/// and is reconsidered once a dirty tab becomes clean.
#[test]
fn provenance_persists_across_restart_encodings_swaps_and_dirty_recovery() {
    use crate::provenance::Seat;

    // 1. Save -> restart -> revert/reopen swaps -> dirty-then-clean recovery.
    let tmp = tempfile::tempdir().unwrap();
    let hist = tempfile::tempdir().unwrap();
    let f = tmp.path().join("note.txt");
    std::fs::write(&f, "one\ntwo\nthree\n").unwrap();
    {
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.history_root = hist.path().to_path_buf();
        app.editor.open(&f).unwrap();
        app.focus_pane(Pane::Editor);
        app.editor.provenance.record(0..1, Seat::Navigator);
        app.editor
            .provenance
            .record(1..2, Seat::Agent(String::from("pane 2")));
        app.editor.dirty = true;
        app.save();
        let snaps = wait_for_snapshots(&app.history_root, &f);
        assert_eq!(snaps.len(), 1);
        assert_eq!(
            std::fs::read(&snaps[0].file).unwrap(),
            std::fs::read(&f).unwrap()
        );
        wait_for_seats(&app.history_root, &f, snaps[0].millis);
    }

    let mut expected = crate::provenance::Provenance::new();
    expected.record(0..1, Seat::Navigator);
    expected.record(1..2, Seat::Agent(String::from("pane 2")));

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.history_root = hist.path().to_path_buf();
    app.editor.open(&f).unwrap();
    assert_eq!(app.editor.provenance.attributed(), 0);
    app.sync_provenance();
    assert_eq!(app.editor.provenance, expected);
    assert_eq!(
        app.editor.provenance.seat(2),
        None,
        "untouched line unknown"
    );

    // Same-path swaps clear and automatically re-sync provenance.
    app.editor.revert_to_disk().unwrap();
    assert_eq!(app.editor.provenance.attributed(), 0, "revert cleared map");
    app.sync_provenance();
    assert_eq!(app.editor.provenance, expected, "restored after revert");

    app.editor.open(&f).unwrap();
    assert_eq!(app.editor.provenance.attributed(), 0, "reopen cleared map");
    app.editor.dirty = true;
    app.sync_provenance();
    assert_eq!(
        app.editor.provenance.attributed(),
        0,
        "dirty tab takes no map"
    );
    app.editor.dirty = false;
    app.sync_provenance();
    assert_eq!(
        app.editor.provenance, expected,
        "reconsidered once clean after reopen"
    );

    // 2. Empty file (opens as one empty sentinel line) recovers its map.
    let empty = tmp.path().join("empty.txt");
    std::fs::write(&empty, "").unwrap();
    let mut nav = crate::provenance::Provenance::new();
    nav.record(0..1, Seat::Navigator);
    crate::history::record_with_seats_in(hist.path(), &empty, b"", 1_000, &nav).unwrap();
    app.editor.open(&empty).unwrap();
    assert_eq!(app.editor.lines, [""]);
    app.sync_provenance();
    assert_eq!(app.editor.provenance, nav, "emptied file map comes back");

    // 3. UTF-16LE file with BOM decodes matching snapshot bytes and recovers its map.
    let u16_file = tmp.path().join("utf16.txt");
    let mut bytes = vec![0xFF, 0xFE];
    for unit in "one\ntwo\n".encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    std::fs::write(&u16_file, &bytes).unwrap();
    crate::history::record_with_seats_in(hist.path(), &u16_file, &bytes, 1_000, &nav).unwrap();
    app.editor.open(&u16_file).unwrap();
    assert_eq!(app.editor.lines, ["one", "two"]);
    app.sync_provenance();
    assert_eq!(app.editor.provenance, nav, "UTF-16 file map comes back");
}

/// #349: provenance syncs independently onto newly split and inactive groups,
/// an inactive group auto-save persists that buffer's own map (not the focused
/// tab's), and a stale clean sibling tab is not credited from the newer snapshot.
#[test]
fn provenance_syncs_splits_and_records_inactive_save_without_crediting_stale_tabs() {
    use crate::provenance::Seat;

    // 1. Both post-sync splits and pre-sync inactive splits receive the map.
    {
        let tmp = tempfile::tempdir().unwrap();
        let hist = tempfile::tempdir().unwrap();
        let f = tmp.path().join("note.txt");
        std::fs::write(&f, "one\n").unwrap();
        let mut seats = crate::provenance::Provenance::new();
        seats.record(0..1, Seat::Navigator);
        crate::history::record_with_seats_in(
            hist.path(),
            &f,
            &std::fs::read(&f).unwrap(),
            1_000,
            &seats,
        )
        .unwrap();

        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.history_root = hist.path().to_path_buf();
        app.editor.open(&f).unwrap();
        app.focus_pane(Pane::Editor);
        app.sync_provenance();
        assert_eq!(app.editor.provenance, seats);
        app.split_editor();
        assert_eq!(app.editor.path.as_deref(), Some(f.as_path()));
        assert_eq!(app.editor.provenance.attributed(), 0);
        app.sync_provenance();
        assert_eq!(app.editor.provenance, seats, "post-sync split synced");

        let mut both = App::new(tmp.path().to_path_buf()).unwrap();
        both.history_root = hist.path().to_path_buf();
        both.editor.open(&f).unwrap();
        both.focus_pane(Pane::Editor);
        both.split_editor();
        both.sync_provenance();
        assert_eq!(both.editor.provenance, seats);
        assert_eq!(
            both.editor_layout
                .inactive_groups()
                .next()
                .unwrap()
                .provenance,
            seats,
            "pre-sync inactive group synced too"
        );
    }

    // 2. Inactive group auto-save records its own map (not the focused group's).
    {
        let tmp = tempfile::tempdir().unwrap();
        let hist = tempfile::tempdir().unwrap();
        let f = tmp.path().join("note.txt");
        std::fs::write(&f, "one\n").unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.history_root = hist.path().to_path_buf();
        app.editor.open(&f).unwrap();
        app.focus_pane(Pane::Editor);
        app.split_editor();
        app.editor
            .provenance
            .record(0..1, Seat::Peer(String::from("ana")));
        {
            let mut groups = app.editor_layout.inactive_groups_mut().collect::<Vec<_>>();
            let other: &mut crate::widgets::editor::Editor = &mut *groups[0];
            other.cursor_row = 0;
            other.cursor_col = 0;
            other.insert_str_as("nav\n", Seat::Navigator);
            age_last_edit(other);
        }
        app.auto_save = true;
        assert!(app.tick_auto_save());
        assert!(std::fs::read_to_string(&f).unwrap().starts_with("nav\n"));
        let snaps = wait_for_snapshots(&app.history_root, &f);
        assert_eq!(snaps.len(), 1);
        wait_for_seats(&app.history_root, &f, snaps[0].millis);
        let recorded = crate::history::seats_for(&app.history_root, &f, snaps[0].millis).unwrap();
        assert_eq!(
            recorded.seat(0),
            Some(&Seat::Navigator),
            "sidecar holds the saved buffer's map, not the focused tab's: {recorded:?}"
        );
    }

    // 3. Stale clean tab holding pre-save text is not credited from sibling save's map.
    {
        let tmp = tempfile::tempdir().unwrap();
        let hist = tempfile::tempdir().unwrap();
        let f = tmp.path().join("note.txt");
        std::fs::write(&f, "one\n").unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.history_root = hist.path().to_path_buf();
        app.editor.open(&f).unwrap();
        app.focus_pane(Pane::Editor);
        app.split_editor();
        {
            let mut groups = app.editor_layout.inactive_groups_mut().collect::<Vec<_>>();
            let other: &mut crate::widgets::editor::Editor = &mut *groups[0];
            other.cursor_row = 0;
            other.cursor_col = 0;
            other.insert_str_as("nav\n", Seat::Navigator);
            age_last_edit(other);
        }
        app.auto_save = true;
        assert!(app.tick_auto_save());
        let snaps = wait_for_snapshots(&app.history_root, &f);
        wait_for_seats(&app.history_root, &f, snaps[0].millis);
        assert_eq!(
            std::fs::read(&snaps[0].file).unwrap(),
            std::fs::read(&f).unwrap()
        );
        // The plain split follows the save (#1020). Inject a stale
        // snapshot explicitly to exercise the attribution guard (#349).
        assert!(!app.editor.dirty && app.editor.lines == ["nav", "one"]);
        assert_eq!(app.editor.provenance.seat(0), Some(&Seat::Navigator));
        app.editor.replace_all_lines(vec!["one".into()]);
        app.editor.dirty = false;
        app.editor.provenance = crate::provenance::Provenance::new();
        app.sync_provenance();
        assert_eq!(
            app.editor.provenance.attributed(),
            0,
            "stale buffer is not credited from text it never held"
        );
    }
}

/// #349, #2925: empty-history tabs cache their synced generation until a
/// worker signals completion; mismatched-byte saves withhold the sidecar while
/// keeping the snapshot; external edits after save prevent stale attribution.
#[test]
fn provenance_guards_stale_external_edits_mismatched_bytes_and_caches_empty_lookups() {
    use crate::provenance::Seat;

    // 1. #2925: no-history tab is looked up once until history_done_tx fires.
    {
        let tmp = tempfile::tempdir().unwrap();
        let hist = tempfile::tempdir().unwrap();
        let f = tmp.path().join("note.txt");
        std::fs::write(&f, "one\n").unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.history_root = hist.path().to_path_buf();
        app.editor.open(&f).unwrap();
        app.sync_provenance();
        assert_eq!(app.editor.provenance_synced_seq, Some(app.editor.edit_seq));

        let mut seats = crate::provenance::Provenance::new();
        seats.record(0..1, Seat::Navigator);
        crate::history::record_with_seats_in(
            hist.path(),
            &f,
            &std::fs::read(&f).unwrap(),
            1_000,
            &seats,
        )
        .unwrap();
        app.sync_provenance();
        assert_eq!(
            app.editor.provenance.attributed(),
            0,
            "next pass does not re-read disk"
        );
        app.history_done_tx.send(f).unwrap();
        app.sync_explorer_panels();
        app.sync_provenance();
        assert_eq!(app.editor.provenance, seats, "recorded snapshot picked up");
    }

    // 2. Mismatched bytes withhold sidecar; matching bytes record it.
    {
        let tmp = tempfile::tempdir().unwrap();
        let hist = tempfile::tempdir().unwrap();
        let f = tmp.path().join("note.txt");
        std::fs::write(&f, "one\n").unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.history_root = hist.path().to_path_buf();
        app.editor.open(&f).unwrap();
        app.focus_pane(Pane::Editor);
        let mut seats = crate::provenance::Provenance::new();
        seats.record(0..1, Seat::Navigator);
        std::fs::write(&f, "someone else\n").unwrap();
        app.record_history_snapshot_of(&f, seats, Some(b"one\n".to_vec()));
        let snaps = wait_for_snapshots(&app.history_root, &f);
        assert_eq!(snaps.len(), 1);
        assert_eq!(std::fs::read(&snaps[0].file).unwrap(), b"someone else\n");
        assert_eq!(
            crate::history::seats_for(&app.history_root, &f, snaps[0].millis),
            None,
            "mismatched bytes carry no sidecar"
        );

        let mut seats2 = crate::provenance::Provenance::new();
        seats2.record(0..1, Seat::Peer(String::from("ana")));
        let on_disk = std::fs::read(&f).unwrap();
        app.record_history_snapshot_of(&f, seats2, Some(on_disk));
        crate::test_budget::await_spawned(
            std::time::Duration::from_millis(500),
            "the control's sidecar",
            || {
                crate::history::entries_in(&app.history_root, &f)
                    .first()
                    .is_some_and(|s| {
                        crate::history::seats_for(&app.history_root, &f, s.millis).is_some()
                    })
            },
        );
    }

    // 3. External edit after save prevents restoring stale map on restart.
    {
        let tmp = tempfile::tempdir().unwrap();
        let hist = tempfile::tempdir().unwrap();
        let f = tmp.path().join("note.txt");
        std::fs::write(&f, "v1\n").unwrap();
        {
            let mut app = App::new(tmp.path().to_path_buf()).unwrap();
            app.history_root = hist.path().to_path_buf();
            app.editor.open(&f).unwrap();
            app.focus_pane(Pane::Editor);
            app.editor.cursor_row = 0;
            app.editor.cursor_col = 0;
            app.editor.insert_str_as("nav\n", Seat::Navigator);
            app.save();
            let snaps = wait_for_snapshots(&app.history_root, &f);
            assert_eq!(snaps.len(), 1);
            wait_for_seats(&app.history_root, &f, snaps[0].millis);
        }
        let mut on_disk = std::fs::read_to_string(&f).unwrap();
        on_disk.insert_str(0, "someone else\n");
        std::fs::write(&f, on_disk).unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.history_root = hist.path().to_path_buf();
        app.editor.open(&f).unwrap();
        app.sync_provenance();
        assert_eq!(app.editor.provenance.attributed(), 0);
    }
}

/// Every open editor: the active group's tabs and every tab of the split.
fn every_editor(app: &App) -> Vec<&crate::widgets::editor::Editor> {
    app.editor
        .editors
        .iter()
        .chain(
            app.editor_layout
                .inactive_groups()
                .flat_map(|g| g.editors.iter()),
        )
        .collect()
}

/// #1576, #2075: indent guides, bracket colors, render whitespace, and line
/// numbers cycle through their modes, propagate via `sync_focus_flags` to tabs
/// opened afterwards, and reach every tab of every split group immediately on
/// settings reload or palette command without waiting for a focus change.
#[test]
fn view_toggles_cycle_and_sync_to_new_tabs_and_all_split_groups() {
    use crate::widgets::command_palette::Command;
    use crate::widgets::editor::{LineNumbers, WhitespaceMode};

    // 1. Defaults, cycles, and frame sync onto tabs opened after toggling.
    let mut app = editor_app_with_lines(&["fn a(x: u8) {", "    x;", "}"]);
    assert!(app.indent_guides_enabled);
    assert!(app.bracket_colors_enabled);
    assert_eq!(app.whitespace_mode, WhitespaceMode::Selection);
    assert_eq!(app.line_numbers, LineNumbers::On);

    app.run_command(Command::ToggleIndentGuides);
    assert!(!app.indent_guides_enabled);
    app.editor
        .open_text_buffer(std::path::Path::new("later.rs"), "fn x() {\n    y();\n}")
        .unwrap();
    assert!(
        app.editor.show_indent_guides,
        "fresh tab starts on default before sync"
    );
    app.sync_focus_flags();
    assert!(app.editor.editors.iter().all(|e| !e.show_indent_guides));
    app.run_command(Command::ToggleIndentGuides);
    app.editor
        .open_text_buffer(std::path::Path::new("even-later.rs"), "fn z() {}")
        .unwrap();
    app.sync_focus_flags();
    assert!(app.editor.editors.iter().all(|e| e.show_indent_guides));

    app.run_command(Command::ToggleBracketColors);
    assert!(!app.bracket_colors_enabled);
    app.editor
        .open_text_buffer(std::path::Path::new("later_b.rs"), "g(1)")
        .unwrap();
    app.sync_focus_flags();
    assert!(app.editor.editors.iter().all(|e| !e.show_bracket_colors));
    app.run_command(Command::ToggleBracketColors);
    app.sync_focus_flags();
    assert!(app.editor.editors.iter().all(|e| e.show_bracket_colors));

    for want in [
        WhitespaceMode::All,
        WhitespaceMode::None,
        WhitespaceMode::Selection,
    ] {
        app.run_command(Command::ToggleRenderWhitespace);
        assert_eq!(app.whitespace_mode, want);
        app.editor
            .open_text_buffer(std::path::Path::new("ws.txt"), "c d")
            .unwrap();
        app.sync_focus_flags();
        assert!(app.editor.editors.iter().all(|e| e.whitespace_mode == want));
    }

    let mut seen_ln = Vec::new();
    for _ in 0..4 {
        app.run_command(Command::CycleLineNumbers);
        app.editor
            .open_text_buffer(std::path::Path::new("ln.txt"), "c d")
            .unwrap();
        app.sync_focus_flags();
        assert!(
            app.editor
                .editors
                .iter()
                .all(|e| e.line_numbers == app.line_numbers)
        );
        seen_ln.push(app.status.clone());
    }
    assert_eq!(
        seen_ln,
        [
            "Line Numbers: relative",
            "Line Numbers: interval",
            "Line Numbers: off",
            "Line Numbers: on"
        ]
    );

    // 2. Immediate propagation across multiple tabs and split groups without focus sync.
    let tmp = tempfile::tempdir().unwrap();
    let mut split = app_with_open_file(tmp.path(), "a.rs", "fn a() {\n    (1)\n}\n");
    let b = tmp.path().join("b.rs");
    std::fs::write(&b, "fn b() {\n    (2)\n}\n").unwrap();
    split.editor.open_pinned(&b).unwrap();
    split.split_editor_dir(editor_layout::SplitDir::Horizontal, true);
    assert_eq!(every_editor(&split).len(), 3, "two tabs and a split");

    split.run_command(Command::CycleLineNumbers);
    assert!(
        every_editor(&split)
            .iter()
            .all(|e| e.line_numbers == LineNumbers::Relative)
    );

    split.apply_merged_settings(&crate::prefs::Prefs {
        disable_indent_guides: true,
        disable_bracket_colors: true,
        render_whitespace: String::from("all"),
        line_numbers: String::from("off"),
        ..Default::default()
    });
    for ed in every_editor(&split) {
        assert!(!ed.show_indent_guides, "{:?}: indent guides", ed.path);
        assert!(!ed.show_bracket_colors, "{:?}: bracket colors", ed.path);
        assert_eq!(ed.whitespace_mode, WhitespaceMode::All, "{:?}", ed.path);
        assert_eq!(ed.line_numbers, LineNumbers::Off, "{:?}", ed.path);
    }

    split.run_command(Command::ToggleIndentGuides);
    split.run_command(Command::ToggleBracketColors);
    split.run_command(Command::ToggleRenderWhitespace);
    split.run_command(Command::CycleLineNumbers);
    for ed in every_editor(&split) {
        assert!(ed.show_indent_guides, "{:?}: indent guides", ed.path);
        assert!(ed.show_bracket_colors, "{:?}: bracket colors", ed.path);
        assert_eq!(ed.whitespace_mode, WhitespaceMode::None, "{:?}", ed.path);
        assert_eq!(ed.line_numbers, LineNumbers::On, "{:?}", ed.path);
    }
}

/// #1524, #1569: a settings reload normalizes rulers and carries both rulers
/// and `home_walks_wrapped_rows` straight onto every open editor tab.
#[test]
fn reloaded_rulers_and_home_walk_reach_every_open_editor() {
    let mut app = editor_app_with_lines(&["a b"]);
    app.editor
        .open_text_buffer(std::path::Path::new("later.txt"), "c d")
        .unwrap();
    assert!(app.editor.editors.len() >= 2);

    app.apply_merged_settings(&crate::prefs::Prefs {
        rulers: vec![80, 100],
        home_walks_wrapped_rows: true,
        ..Default::default()
    });
    assert!(app.editor.editors.iter().all(|e| e.rulers == [80, 100]));
    assert!(app.editor.editors.iter().all(|e| e.home_walks_rows));

    app.apply_merged_settings(&crate::prefs::Prefs {
        rulers: vec![100, 80, 100],
        ..Default::default()
    });
    assert!(
        app.editor.editors.iter().all(|e| e.rulers == [80, 100]),
        "normalized on the way in"
    );

    app.apply_merged_settings(&crate::prefs::Prefs::default());
    assert!(app.editor.editors.iter().all(|e| e.rulers.is_empty()));
    assert!(app.editor.editors.iter().all(|e| !e.home_walks_rows));
}

/// #940: sticky scroll pins enclosing symbol headers scrolled above the
/// viewport (outermost first), uses the `class`/`def` name line rather than
/// decorator lines, and pins nothing when the header itself is at the top.
#[test]
fn build_sticky_lines_pins_enclosing_and_decorated_headers() {
    use crate::lsp::manager::OutlineKind;
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("m.rs");
    std::fs::write(&f, "x\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&f).unwrap();
    app.outline.set_symbols(
        f,
        vec![
            sym("Widget", OutlineKind::Class, 0, 0, 40),
            sym("build", OutlineKind::Method, 1, 10, 30),
        ],
    );
    app.editor.scroll = 20;
    assert_eq!(app.build_sticky_lines(), [0, 10], "outermost first");
    app.editor.scroll = 5;
    assert_eq!(app.build_sticky_lines(), [0]);
    app.editor.scroll = 0;
    assert!(app.build_sticky_lines().is_empty());

    // #940: decorated definitions pin their `class`/`def` name line, not the decorator.
    let py = tmp.path().join("api.py");
    std::fs::write(&py, "x\n").unwrap();
    app.editor.open(&py).unwrap();
    let mut order = sym("Order", OutlineKind::Class, 0, 3, 40);
    order.line = 4;
    let mut validate = sym("validate", OutlineKind::Method, 1, 6, 30);
    validate.line = 7;
    app.outline.set_symbols(py, vec![order, validate]);
    app.editor.scroll = 20;
    assert_eq!(app.build_sticky_lines(), [4, 7], "the name lines");
    app.editor.scroll = 4;
    assert!(app.build_sticky_lines().is_empty());
}

/// A header on a row the band covers is pinned too: with the class pinned, the
/// method whose name line is the top row would otherwise vanish under the band.
#[test]
fn build_sticky_lines_pins_a_header_hidden_under_the_band() {
    use crate::lsp::manager::OutlineKind;
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("m.rs");
    std::fs::write(&f, "x\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&f).unwrap();
    app.outline.set_symbols(
        f,
        vec![
            sym("Widget", OutlineKind::Class, 0, 0, 40),
            sym("build", OutlineKind::Method, 1, 10, 30),
        ],
    );
    app.editor.scroll = 10;
    assert_eq!(app.build_sticky_lines(), [0, 10], "the top row is a header");
    app.editor.scroll = 11;
    assert_eq!(app.build_sticky_lines(), [0, 10]);
    app.editor.scroll = 5;
    assert_eq!(app.build_sticky_lines(), [0]);
}

/// Scopes that end on the same line stay pinned on their last rows: the rows
/// their own headers cover are not a reason to unpin them.
#[test]
fn build_sticky_lines_keeps_scopes_that_end_under_the_band() {
    use crate::lsp::manager::OutlineKind;
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("m.py");
    std::fs::write(&f, "x\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&f).unwrap();
    app.outline.set_symbols(
        f,
        vec![
            sym("Widget", OutlineKind::Class, 0, 0, 30),
            sym("build", OutlineKind::Method, 1, 10, 30),
        ],
    );
    for top in [28, 29, 30] {
        app.editor.scroll = top;
        assert_eq!(app.build_sticky_lines(), [0, 10], "top row {top}");
    }
}

/// The band's rows are painted rows: with a method folded under it, the row
/// after its header is the next sibling, not a line the fold hides.
#[test]
fn build_sticky_lines_counts_painted_rows_past_a_collapsed_method() {
    use crate::lsp::manager::OutlineKind;
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("m.py");
    let mut text = String::from("class Widget:\n");
    text.push_str(&"    x = 1\n".repeat(9));
    text.push_str("    def a(self):\n");
    text.push_str(&"        y = 1\n".repeat(10));
    text.push_str("    def b(self):\n");
    text.push_str(&"        z = 1\n".repeat(10));
    std::fs::write(&f, &text).unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&f).unwrap();
    app.outline.set_symbols(
        f,
        vec![
            sym("Widget", OutlineKind::Class, 0, 0, 40),
            sym("a", OutlineKind::Method, 1, 10, 20),
            sym("b", OutlineKind::Method, 1, 21, 31),
        ],
    );
    app.editor.toggle_fold(10);
    assert_eq!(app.editor.line_painted_at_row(10, 1), 21, "a is folded");
    app.editor.scroll = 10;
    // One row of band covers `a`'s header; `b` is the first painted row left,
    // so the band must not grow to pin `a` and cover `b` as well.
    assert_eq!(app.build_sticky_lines(), [0]);
    // Folding alone, without a scroll, measures the band again.
    app.editor.toggle_fold(10);
    app.sync_breadcrumbs_and_sticky();
    assert_eq!(app.editor.sticky_lines, [0, 10], "a is open");
    app.editor.toggle_fold(10);
    app.sync_breadcrumbs_and_sticky();
    assert_eq!(app.editor.sticky_lines, [0], "a is folded again");
}

/// #1486: dropping onto a pinned row in the Explorer sticky band targets the
/// pinned ancestor directory rather than the scrolled row covered behind it.
#[test]
fn drag_target_over_the_sticky_band_is_the_pinned_directory() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join("outer/inner")).unwrap();
    for i in 0..25 {
        std::fs::write(tmp.path().join(format!("outer/inner/f{i:02}.rs")), "x\n").unwrap();
    }
    std::fs::write(tmp.path().join("loose.txt"), "x\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.tree.set_compact_folders(false);
    let outer = app
        .tree
        .nodes
        .iter()
        .position(|n| n.path.ends_with("outer"))
        .unwrap();
    app.tree.selected = outer;
    app.tree.expand_selected();
    let inner = app
        .tree
        .nodes
        .iter()
        .position(|n| n.path.ends_with("inner"))
        .unwrap();
    app.tree.selected = inner;
    app.tree.expand_selected();
    let deep = app
        .tree
        .nodes
        .iter()
        .position(|n| n.path.ends_with("f20.rs"))
        .unwrap();
    app.tree.selected = deep;
    app.tree.scroll = deep.saturating_sub(3);
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 20)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let (band_y, pinned_idx) = {
        let rows = app.tree.sticky_rows_for_test();
        assert!(rows.len() >= 3, "band must pin root/outer/inner here");
        rows[1]
    };
    let loose = tmp.path().join("loose.txt");
    let target = drag_target_index(&app.tree, band_y, std::slice::from_ref(&loose))
        .expect("a pinned directory is a valid drop target");
    assert_eq!(
        target, pinned_idx,
        "drop target under the band is the PINNED directory, not the covered row"
    );
    assert_ne!(
        app.tree.node_at_y(band_y),
        Some(target),
        "precondition: the band actually covers a different row there"
    );
}

/// Toggling terminal timestamps paints `HH:MM:SS` at each row's right gutter
/// and hides it again on the second toggle.
#[test]
fn timestamps_gutter_toggles_on_and_shows_arrival_times() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.terminals[0] = crate::widgets::terminal::PtyTerminal::new_running(
        "/bin/sh",
        &[
            String::from("-c"),
            String::from("g=gutter; echo ${g}-row-9; sleep 30"),
        ],
        tmp.path(),
    )
    .unwrap();
    app.focus_pane(Pane::Terminal);
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "the pane output \"gutter-row-9\"",
        || {
            app.terminals[0]
                .grid_lines()
                .0
                .iter()
                .any(|l| l.starts_with("gutter-row-9"))
        },
    );
    fn gutter_of(rows: &[String], needle: &str) -> Option<String> {
        let row = rows.iter().find(|r| r.contains(needle))?;
        let inner = row.trim_end().trim_end_matches(['│', '┃']);
        Some(
            inner
                .chars()
                .rev()
                .take(8)
                .collect::<String>()
                .chars()
                .rev()
                .collect(),
        )
    }
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();

    term.draw(|f| app.render(f)).unwrap();
    let g = gutter_of(&screen_char_rows(&term), "gutter-row-9").unwrap_or_default();
    assert!(
        g.chars().filter(|c| *c == ':').count() != 2,
        "no gutter while the toggle is off: {g:?}"
    );

    app.toggle_terminal_timestamps();
    assert!(app.show_terminal_timestamps);
    term.draw(|f| app.render(f)).unwrap();
    let g = gutter_of(&screen_char_rows(&term), "gutter-row-9").expect("row still on screen");
    let looks_like_clock = g.len() == 8
        && g.as_bytes()[2] == b':'
        && g.as_bytes()[5] == b':'
        && g.chars().filter(|c| c.is_ascii_digit()).count() == 6;
    assert!(
        looks_like_clock,
        "the toggled gutter shows HH:MM:SS at the row's right edge: {g:?}"
    );

    app.toggle_terminal_timestamps();
    term.draw(|f| app.render(f)).unwrap();
    let g = gutter_of(&screen_char_rows(&term), "gutter-row-9").unwrap_or_default();
    assert!(
        !(g.len() == 8 && g.as_bytes()[2] == b':' && g.as_bytes()[5] == b':'),
        "toggling off removes the gutter: {g:?}"
    );
}

/// Scrolling into a command's OSC 133 output pins the command header to the
/// terminal pane's top row and unpins when returning to the live bottom.
#[test]
fn sticky_command_header_pins_the_command_while_scrolled_into_its_output() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let script = "b=build; printf \"\\033]133;A\\007$ \\033]133;B\\007${b}-it-77 now\\n\\033]133;C\\007\"; i=0; while [ $i -lt 80 ]; do echo out-$i; i=$((i+1)); done; printf '\\033]133;D;0\\007'; sleep 30";
    app.terminals[0] = crate::widgets::terminal::PtyTerminal::new_running(
        "/bin/sh",
        &[String::from("-c"), String::from(script)],
        tmp.path(),
    )
    .unwrap();
    app.focus_pane(Pane::Terminal);
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "the command to finish",
        || !app.terminals[0].command_decorations().is_empty(),
    );
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let inner = app.terminals[0].last_inner;

    let rows = screen_char_rows(&term);
    assert!(
        !rows[inner.y as usize].contains("build-it-77"),
        "no header at the live bottom: {:?}",
        rows[inner.y as usize]
    );

    app.terminals[0].scroll_to_top();
    for _ in 0..4 {
        app.terminals[0].scroll_down(1);
    }
    term.draw(|f| app.render(f)).unwrap();
    let rows = screen_char_rows(&term);
    assert!(
        rows[inner.y as usize].contains("build-it-77 now"),
        "the command must pin to the pane's top row: {:?}",
        rows[inner.y as usize]
    );

    app.terminals[0].reset_scrollback();
    term.draw(|f| app.render(f)).unwrap();
    let rows = screen_char_rows(&term);
    assert!(
        !rows[inner.y as usize].contains("build-it-77"),
        "the header unpins at the live bottom: {:?}",
        rows[inner.y as usize]
    );
}

/// #1653: the issue's `nested.py` open with the caret on line 1. Lines:
/// 0 `class Outer`, 1 `def method_one`, 2 `if`, 3 `for`, 4 `print`,
/// 5 `def method_two`, 6 `return`.
fn nested_fold_app(dir: &std::path::Path) -> App {
    std::fs::write(
        dir.join("nested.py"),
        "class Outer:\n    def method_one(self):\n        if True:\n            for i in range(10):\n                print(i)\n    def method_two(self):\n        return 1\n",
    )
    .unwrap();
    let mut app = App::new(dir.to_path_buf()).unwrap();
    app.editor.open_pinned(&dir.join("nested.py")).unwrap();
    app.focus_pane(Pane::Editor);
    app
}

/// #1653: the lines of the open buffer still in view.
fn visible_lines(app: &App) -> Vec<usize> {
    (0..app.editor.lines.len())
        .filter(|&l| !app.editor.is_line_hidden(l))
        .collect()
}

/// Run a command palette fold command by id.
fn run_fold_command(app: &mut App, id: &str) {
    let cmd = crate::widgets::command_palette::Command::from_id(id)
        .unwrap_or_else(|| panic!("croft has no {id} command"));
    app.run_command(cmd);
}

/// #254, #1653: region folding works without an LSP; fold levels 1/2/3 (and
/// Cmd+K Cmd+3) collapse at the requested depth while preserving inner folds;
/// recursive fold/unfold stays inside its block; flat files are unaffected.
#[test]
fn fold_levels_recursive_and_regions_work_without_lsp() {
    // #254: #region/#endregion folding in a plain-text file with no LSP.
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("notes.txt"),
        "#region setup\nline a\nline b\n#endregion\nrest\n",
    )
    .unwrap();
    let mut regions = App::new(tmp.path().to_path_buf()).unwrap();
    regions
        .editor
        .open_pinned(&tmp.path().join("notes.txt"))
        .unwrap();
    regions.focus_pane(Pane::Editor);
    regions.run_command(crate::widgets::command_palette::Command::FoldAllRegions);
    assert!(regions.editor.is_line_hidden(1) && regions.editor.is_line_hidden(2));
    assert!(!regions.editor.is_line_hidden(0) && !regions.editor.is_line_hidden(4));
    regions.run_command(crate::widgets::command_palette::Command::UnfoldAllRegions);
    assert!(!regions.editor.is_line_hidden(1), "regions expanded again");

    // #1653: Fold Level 1 preserves deeper folds; Fold Level 2 shows class + methods.
    let mut app = nested_fold_app(tmp.path());
    run_fold_command(&mut app, "fold_level_1");
    assert_eq!(visible_lines(&app), [0]);
    app.editor.toggle_fold(0);
    assert_eq!(visible_lines(&app), [0, 1, 2, 3, 4, 5, 6]);
    app.editor.toggle_fold(2);
    run_fold_command(&mut app, "fold_level_1");
    app.editor.toggle_fold(0);
    assert_eq!(
        visible_lines(&app),
        [0, 1, 2, 5, 6],
        "deeper fold keeps its state"
    );

    let mut l2 = nested_fold_app(tmp.path());
    run_fold_command(&mut l2, "fold_level_2");
    assert_eq!(visible_lines(&l2), [0, 1, 5]);

    // Cmd+K Cmd+3 folds level 3.
    let mut l3 = nested_fold_app(tmp.path());
    l3.handle_key(key(KeyCode::Char('k'), KeyModifiers::SUPER))
        .unwrap();
    l3.handle_key(key(KeyCode::Char('3'), KeyModifiers::SUPER))
        .unwrap();
    assert_eq!(visible_lines(&l3), [0, 1, 2, 5, 6]);

    // Fold/Unfold Recursively stays inside its own block without touching siblings.
    let mut rec = nested_fold_app(tmp.path());
    rec.editor.cursor_row = 1;
    run_fold_command(&mut rec, "fold_recursively");
    assert_eq!(visible_lines(&rec), [0, 1, 5, 6]);
    rec.editor.toggle_fold(1);
    assert_eq!(visible_lines(&rec), [0, 1, 2, 5, 6], "the if stays folded");
    rec.editor.toggle_fold(1);
    run_fold_command(&mut rec, "unfold_recursively");
    assert_eq!(visible_lines(&rec), [0, 1, 2, 3, 4, 5, 6]);

    rec.editor.toggle_fold(5);
    run_fold_command(&mut rec, "fold_recursively");
    run_fold_command(&mut rec, "unfold_recursively");
    assert_eq!(
        visible_lines(&rec),
        [0, 1, 2, 3, 4, 5],
        "method_two stays folded"
    );

    // Flat file with no fold ranges is untouched by fold_level_1.
    std::fs::write(tmp.path().join("flat.txt"), "one\ntwo\nthree\n").unwrap();
    rec.editor
        .open_pinned(&tmp.path().join("flat.txt"))
        .unwrap();
    run_fold_command(&mut rec, "fold_level_1");
    assert_eq!(visible_lines(&rec), [0, 1, 2]);
}

/// #1653: VS Code's fold level and recursive fold keybindings import.
#[test]
fn vscode_fold_level_keybindings_import() {
    let mut report = crate::import_vscode::Report::default();
    crate::import_vscode::convert_keybindings(
        &serde_json::json!([
            { "key": "ctrl+alt+2", "command": "editor.foldLevel2" },
            { "key": "ctrl+alt+r", "command": "editor.foldRecursively" },
            { "key": "ctrl+alt+u", "command": "editor.unfoldRecursively" }
        ]),
        &mut report,
    );
    assert!(
        report.dropped_keybindings.is_empty(),
        "{:?}",
        report.dropped_keybindings
    );
    let commands: Vec<String> = serde_json::to_value(&report.keybindings)
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row[1].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        commands,
        ["fold_level_2", "fold_recursively", "unfold_recursively"]
    );
}

/// #254: Expand Selection falls back to tree-sitter ancestry when the LSP
/// reports unsupported, and Shrink Selection retraces back to the bare caret.
#[test]
fn expand_selection_falls_back_to_tree_sitter_when_the_lsp_cannot_route() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("lib.rs"),
        "fn main() {\n    let value = 1;\n}\n",
    )
    .unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&tmp.path().join("lib.rs")).unwrap();
    app.focus_pane(Pane::Editor);
    app.editor.cursor_row = 1;
    app.editor.cursor_col = 9;
    app.run_command(crate::widgets::command_palette::Command::ExpandSelection);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.editor.selection.is_none() && std::time::Instant::now() < deadline {
        app.drain_lsp_selection_ranges();
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let sel = app
        .editor
        .selection
        .expect("the fallback grew a selection")
        .normalised();
    assert!(
        sel.0 <= (1, 8) && sel.1 >= (1, 13),
        "the identifier (or an enclosing node) is selected: {sel:?}"
    );
    app.run_command(crate::widgets::command_palette::Command::ShrinkSelection);
    assert!(app.editor.selection.is_none(), "back to the bare caret");
}

/// Cmd+K Shift+E runs the caret line's sole code lens immediately, or opens a
/// context menu when multiple lenses sit on that line.
#[test]
fn cmd_k_shift_e_runs_the_caret_lines_only_lens() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "a.rs", "fn main() {}\n");
    app.editor.code_lenses = vec![lens_at(
        0,
        "fn main() {}",
        "Frobnicate",
        "vendor.frobnicate",
    )];
    assert!(app.handle_cmd_k_chord(key(KeyCode::Char('E'), KeyModifiers::SHIFT)));
    assert!(app.status.starts_with("Code lens:"), "{}", app.status);
    app.editor
        .code_lenses
        .push(lens_at(0, "fn main() {}", "Other", "vendor.other"));
    assert!(app.handle_cmd_k_chord(key(KeyCode::Char('e'), KeyModifiers::SHIFT)));
    assert!(
        app.context_menu.is_some(),
        "two lenses open a menu to pick from"
    );
}

/// #850: a syntax pass that outlives its keystroke lands through the tick,
/// in the focused group and in a split's other group alike, with the colors
/// a whole-buffer pass gives, and the minimap strip re-bakes in them.
#[test]
fn a_syntax_pass_that_outlives_the_keystroke_lands_on_a_later_tick() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "main.rs", "fn main() {\n    let x = 1;\n}\n");
    app.split_editor();
    let path = tmp.path().join("main.rs");
    let type_into = |ed: &mut crate::widgets::editor::Editor| {
        ed.defer_highlights_for_test();
        ed.cursor_row = 1;
        ed.cursor_col = 4;
        ed.insert_str("let y = \"s\"; // (note)\n    ");
        assert!(ed.highlight_pending(), "the keystroke did not wait");
    };
    type_into(&mut app.editor);
    type_into(app.editor_layout.inactive_groups_mut().next().unwrap());
    app.cell_pixel = Some((8, 16));
    app.inline_protocol = crate::iterm2_inline::InlineImageProtocol::Kitty;
    let strip = ratatui::layout::Rect {
        x: 100,
        y: 1,
        width: 6,
        height: 40,
    };
    app.update_minimap_overlay(strip);
    let carried = app.minimap_image_payload().map(|(o, _)| o.to_string());
    assert!(carried.is_some());

    let pending = |app: &mut App| {
        app.editor.highlight_pending()
            || app
                .editor_layout
                .inactive_groups()
                .next()
                .unwrap()
                .highlight_pending()
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let mut landed = false;
    while pending(&mut app) {
        landed |= app.poll_highlights();
        assert!(
            std::time::Instant::now() < deadline,
            "the passes never landed"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(
        landed,
        "the tick reported the landing, so the frame repaints"
    );
    let want = |lines: &[String]| {
        let fresh =
            crate::widgets::editor::Editor::historical(&path, &lines.join("\n"), Vec::new());
        format!("{:?}", fresh.highlights_for_test())
    };
    let inactive = &app.editor_layout.inactive_groups().next().unwrap();
    assert_eq!(
        format!("{:?}", inactive.highlights_for_test()),
        want(&inactive.lines),
        "the other group's tab"
    );
    assert_eq!(
        format!("{:?}", app.editor.highlights_for_test()),
        want(&app.editor.lines),
        "the focused tab"
    );

    app.minimap.baked_at = Some(std::time::Instant::now() - super::MINIMAP_EDIT_REBAKE);
    app.update_minimap_overlay(strip);
    assert_ne!(
        app.minimap_image_payload().map(|(o, _)| o.to_string()),
        carried,
        "the strip re-bakes in the landed colors"
    );
}

/// Non-UTF-8 files decode HEAD with the same encoding as the buffer so git
/// gutter marks match only added lines (Windows-1252 after reopen and UTF-16LE
/// with BOM).
#[test]
fn non_utf8_files_get_git_gutter_marks() {
    // 1. Windows-1252 after Reopen with Encoding.
    let (tmp, f) = encoded_repo("latin1.txt", LATIN1_HEAD, LATIN1_ADDED);
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&f).unwrap();
    app.sync_git_gutters();
    app.editor
        .reopen_with_encoding(encoding_rs::WINDOWS_1252)
        .unwrap();
    app.sync_git_gutters();
    assert_eq!(
        app.editor.git_head_lines.as_deref(),
        Some(&crate::packed_lines::PackedLines::from(
            &["name;city", "Müller;Köln", "José;Málaga"][..]
        ))
    );
    draw(&mut app, 100, 30);
    assert_eq!(
        app.editor.git_mark_at(3),
        Some(crate::widgets::editor::GitMark::Added { staged: false })
    );
    assert_eq!(app.editor.git_mark_at(1), None);

    // 2. UTF-16LE with BOM decoded on both HEAD and working copy.
    let utf16 = |s: &str| -> Vec<u8> { s.encode_utf16().flat_map(u16::to_le_bytes).collect() };
    let head = [&[0xff, 0xfe][..], &utf16("one\ntwo\n")].concat();
    let (tmp2, f2) = encoded_repo("app.rc", &head, &utf16("three\n"));
    let mut app2 = App::new(tmp2.path().to_path_buf()).unwrap();
    app2.editor.open_pinned(&f2).unwrap();
    app2.sync_git_gutters();
    assert_eq!(
        app2.editor.git_head_lines.as_deref(),
        Some(&crate::packed_lines::PackedLines::from(&["one", "two"][..]))
    );
    draw(&mut app2, 100, 30);
    assert_eq!(
        app2.editor.git_mark_at(2),
        Some(crate::widgets::editor::GitMark::Added { staged: false })
    );
}

/// Croft Loch chrome: the tab strip and hairline seam run through the minimap
/// column, layout icons rest muted and lift onto a hover chip, and a modal
/// quick input replaces the focused editor's accent lip with the scrimmed
/// hairline until dismissed.
#[test]
fn loch_chrome_seam_minimap_column_modal_scrim_and_layout_icons() {
    let (_tmp, mut app) = text_minimap_app();
    app.chrome_bake = None;
    app.overlays.activity.clear_images();
    let t = crate::theme::tones(app.theme).expect("Loch is the default");
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(160, 40)).unwrap();
    term.draw(|f| app.render(f)).unwrap();

    // Tab strip and hairline seam cross the minimap column.
    let strip = app.minimap.img_rect;
    let top = app.editor.last_full_area.y;
    let seam_y = app.editor.last_body.y;
    {
        let buf = term.backend().buffer();
        for x in strip.x..strip.x + strip.width {
            assert_eq!(buf[(x, top)].bg, app.theme.tab_strip_bg(), "column {x}");
            assert_eq!(buf[(x, seam_y)].symbol(), "\u{2594}", "column {x}");
            assert_eq!(buf[(x, seam_y)].fg, t.hairline());
        }
    }

    // Layout icons rest muted without a chip and lift on hover.
    let side = app.layout_icon_areas.toggle_side_bar;
    let cust = app.layout_icon_areas.customize;
    assert!(side.width == 2 && cust.width == 2);
    app.pointer_cell = Some((cust.x, cust.y));
    term.draw(|f| app.render(f)).unwrap();
    {
        let buf = term.backend().buffer();
        let idle = &buf[(side.x + 1, side.y)];
        assert_eq!(idle.fg, t.muted());
        assert_eq!(idle.bg, app.theme.tab_strip_bg(), "no chip at rest");
        let chip = t.hover_on(t.chrome);
        assert_eq!(buf[(cust.x + 1, cust.y)].fg, t.strong());
        assert_eq!(buf[(cust.x, cust.y)].bg, chip);
        assert_eq!(buf[(cust.x + 1, cust.y)].bg, chip);
    }

    // Focused editor seam shows accent lip, drops under modal scrim, and returns.
    app.focus_pane(Pane::Editor);
    let theme = app.theme;
    let behind_scrim = |c: ratatui::style::Color| {
        let mut b = ratatui::buffer::Buffer::empty(Rect::new(0, 0, 1, 1));
        b[(0, 0)].set_fg(c).set_bg(t.canvas());
        crate::widgets::surface::dim_backdrop(&mut b, Rect::default(), theme);
        b[(0, 0)].fg
    };
    let mut seam = |app: &mut App| {
        term.draw(|f| app.render(f)).unwrap();
        let body = app.editor.last_body;
        term.backend().buffer()[(body.x, body.y)].fg
    };
    assert_eq!(seam(&mut app), t.accent(), "the focused editor's lip");
    app.open_command_palette();
    let palette_open = seam(&mut app);
    assert_eq!(
        palette_open,
        behind_scrim(t.hairline()),
        "the palette has the keyboard"
    );
    assert_ne!(palette_open, behind_scrim(t.accent()));
    assert!(app.focus == Pane::Editor && app.editor.focused);
    app.command_palette = None;
    assert_eq!(seam(&mut app), t.accent());
}

/// With the terminal maximized the editor is not on screen: the cells where
/// its text (or a navigator's comment) was drawn last frame are arrow again.
#[test]
fn a_maximized_terminal_leaves_no_editor_pointer_shapes() {
    use crate::pointer_shape::PointerShape::{Arrow, Text};
    let (mut app, _tmp, col, row) = app_with_open_file_and_editor_cell();
    assert_eq!(app.pointer_shape_at(col, row), Text, "fixture: editor text");
    app.show_terminal = true;
    app.terminal_maximized = true;
    assert_eq!(app.pointer_shape_at(col, row), Arrow, "editor covered");
}

/// A navigator's comment box takes the hand over its body and its Ignore
/// button; the footer's reply field keeps the I-beam, as in the editor.
#[test]
fn the_pointer_is_a_hand_over_a_comment_box_but_an_i_beam_over_its_reply() {
    use crate::pointer_shape::PointerShape::{Pointer, Text};
    use crate::widgets::editor::CommentBox;
    let (mut app, _tmp, _col, _row) = app_with_open_file_and_editor_cell();
    app.editor.comment_boxes = vec![CommentBox {
        id: 7,
        line: 0,
        author: "navigator".into(),
        body: "tighten this".into(),
    }];
    let area = ratatui::layout::Rect {
        x: 30,
        y: 2,
        width: 70,
        height: 12,
    };
    let mut buf = ratatui::buffer::Buffer::empty(area);
    ratatui::widgets::Widget::render(&mut app.editor, area, &mut buf);
    let text_x = app.editor.last_inner.x + app.editor.last_gutter_width + 1;
    let top = app.editor.last_inner.y;
    // Line 0 is text; the box hangs under it: title, body, footer.
    assert_eq!(app.pointer_shape_at(text_x + 2, top), Text, "buffer text");
    assert_eq!(app.pointer_shape_at(text_x + 2, top + 2), Pointer, "body");
    let footer = (top..top + 8)
        .find(|&r| {
            matches!(
                app.editor.comment_box_hit(text_x + 2, r),
                Some((_, crate::widgets::editor::CommentHit::Reply))
            )
        })
        .expect("a footer row");
    assert_eq!(
        app.pointer_shape_at(text_x + 2, footer),
        Text,
        "reply field"
    );
    let ignore_x = (area.x..area.x + area.width)
        .find(|&x| buf[(x, footer)].symbol() == "\u{2715}")
        .expect("the Ignore button");
    assert_eq!(app.pointer_shape_at(ignore_x, footer), Pointer, "Ignore");
}

/// An overflowing tab strip paints the "Show All Open Tabs" button, which
/// opens the open-tab list picker and scrolls the strip to the chosen tab.
#[test]
fn a_crowded_tab_strip_offers_a_list_of_all_open_tabs() {
    use crate::widgets::list_picker::ListPurpose;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    for i in 0..14 {
        let f = tmp.path().join(format!("a_rather_long_name_{i:02}.txt"));
        std::fs::write(&f, "x\n").unwrap();
        app.editor.open_pinned(&f).unwrap();
    }
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let y = app.editor.tab_strip_y_for_test();
    let col = (0..100)
        .find(|&c| app.editor.tab_list_button_at(c, y))
        .expect("the tabs overflow, so the strip draws the list button");
    assert_eq!(app.ui_tooltip_at(col, y), Some("Show All Open Tabs"));
    app.handle_mouse(mouse(
        crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
        col,
        y,
    ));
    let picker = app.list_picker.as_ref().expect("the button opens the list");
    assert_eq!(picker.purpose, ListPurpose::OpenTab);
    assert_eq!(picker.rows.len(), 14);
    assert_eq!(picker.selected, 13, "the active tab is the selected row");
    for _ in 0..13 {
        app.handle_key(key(KeyCode::Up, KeyModifiers::NONE))
            .unwrap();
    }
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.active_index(), 0);
    term.draw(|f| app.render(f)).unwrap();
    assert!(
        app.editor.tab_screen_x(0).is_some_and(|(_, w)| w > 0),
        "the picked tab is on screen"
    );
}

/// Build an editor-focused app containing `text` with caret at `(0, 0)`.
fn overwrite_app(text: &str) -> (tempfile::TempDir, App) {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.focus = Pane::Editor;
    app.editor.lines = text.lines().map(String::from).collect();
    app.editor.cursor_row = 0;
    app.editor.cursor_col = 0;
    (tmp, app)
}

/// Insert toggles overwrite mode and its status-bar glyph (without adding
/// `OVR`), typing replaces in one undo step separated from insert runs,
/// non-empty selections replace once, and empty selections are dropped.
#[test]
fn overwrite_mode_toggle_undo_selection_and_status_glyph() {
    let (_t, mut app) = overwrite_app("abcdef");
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 30)).unwrap();
    let bar = |t: &ratatui::Terminal<ratatui::backend::TestBackend>| -> String {
        let b = t.backend().buffer();
        let y = b.area.height - 1;
        (0..b.area.width)
            .map(|x| b[(x, y)].symbol().to_string())
            .collect()
    };

    term.draw(|f| app.render(f)).unwrap();
    let insert_bar = bar(&term);
    assert!(
        !insert_bar.contains('\u{2380}') && !insert_bar.contains('\u{2381}'),
        "Insert mode adds no glyph: {insert_bar}"
    );
    app.handle_key(key(KeyCode::Char('X'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.lines[0], "Xabcdef");

    // Insert switches to Overwrite mode, shows glyph after workspace cap, starts new undo step.
    app.handle_key(key(KeyCode::Insert, KeyModifiers::NONE))
        .unwrap();
    assert!(app.overwrite_mode);
    assert_eq!(app.status, "Overwrite mode");
    term.draw(|f| app.render(f)).unwrap();
    let over_bar = bar(&term);
    assert!(
        over_bar.contains("\u{e0b4} \u{2381}"),
        "overwrite glyph after workspace cap: {over_bar}"
    );
    assert!(!over_bar.contains("OVR"), "Ln/Col segment unchanged");

    app.handle_key(key(KeyCode::Char('Y'), KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Char('Z'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.lines[0], "XYZcdef", "overwrite replaces a, b");
    assert_eq!(app.editor.cursor_col, 3);

    // Overwrite run undoes in one step, separate from the preceding insert step.
    app.editor.undo();
    assert_eq!(
        app.editor.lines[0], "Xabcdef",
        "overwrite run undoes as one step separate from insert"
    );
    app.editor.undo();
    assert_eq!(app.editor.lines[0], "abcdef");

    // Returning to Insert mode resumes pushing characters.
    app.handle_key(key(KeyCode::Insert, KeyModifiers::NONE))
        .unwrap();
    assert!(!app.overwrite_mode);
    assert_eq!(app.status, "Insert mode");
    app.handle_key(key(KeyCode::Char('!'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.lines[0], "!abcdef");

    // Non-empty selection is replaced once; empty click selection is dropped.
    let (_t2, mut sel_app) = overwrite_app("hello");
    sel_app.overwrite_mode = true;
    sel_app.editor.selection = Some(crate::widgets::editor::EditorSelection {
        anchor: (0, 1),
        head: (0, 4),
    });
    sel_app.editor.cursor_col = 4;
    sel_app
        .handle_key(key(KeyCode::Char('_'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(sel_app.editor.lines[0], "h_o", "selection replaced once");

    let (_t3, mut empty_sel) = overwrite_app("abcd");
    empty_sel.overwrite_mode = true;
    empty_sel.editor.selection = Some(crate::widgets::editor::EditorSelection {
        anchor: (0, 0),
        head: (0, 0),
    });
    empty_sel
        .handle_key(key(KeyCode::Char('x'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(empty_sel.editor.lines[0], "xbcd");
    assert!(
        empty_sel.editor.selection.is_none(),
        "no stale anchor for a later Shift+arrow"
    );
}

/// Overwrite mode appends at line end, replaces whole ZWJ emoji clusters,
/// attaches combining marks to the preceding letter in one undo step, and
/// advances past newly joined regional-indicator or ZWJ clusters.
#[test]
fn overwrite_mode_handles_line_end_and_grapheme_clusters() {
    // 1. Replaces whole ZWJ family emoji and appends at line end.
    let (_t1, mut emoji) = overwrite_app("a\u{1F468}\u{200D}\u{1F469}b");
    emoji.overwrite_mode = true;
    emoji.editor.cursor_col = 1;
    emoji
        .handle_key(key(KeyCode::Char('x'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(emoji.editor.lines[0], "axb", "ZWJ cluster goes as one");
    emoji.editor.cursor_col = 3;
    emoji
        .handle_key(key(KeyCode::Char('!'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(emoji.editor.lines[0], "axb!", "at line end it appends");

    // 2. Regional indicator joining a flag pair steps caret past the joined pair.
    let (_t2, mut flag) = overwrite_app("a\u{1F1EB}\u{1F1F7}");
    flag.overwrite_mode = true;
    flag.handle_key(key(KeyCode::Char('\u{1F1FA}'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(flag.editor.lines[0], "\u{1F1FA}\u{1F1EB}\u{1F1F7}");
    assert_eq!(flag.editor.cursor_col, 2, "after the joined pair");
    flag.handle_key(key(KeyCode::Char('x'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(flag.editor.lines[0], "\u{1F1FA}\u{1F1EB}x");

    // 3. Combining mark attaches to preceding letter without eating next char.
    let (_t3, mut comb) = overwrite_app("abcd");
    comb.overwrite_mode = true;
    comb.handle_key(key(KeyCode::Char('e'), KeyModifiers::NONE))
        .unwrap();
    comb.handle_key(key(KeyCode::Char('\u{301}'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(comb.editor.lines[0], "e\u{301}bcd");
    assert_eq!(comb.editor.cursor_col, 2);
    comb.handle_key(key(KeyCode::Char('x'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(comb.editor.lines[0], "e\u{301}xcd");
    comb.editor.undo();
    assert_eq!(comb.editor.lines[0], "abcd", "still one undo step");

    // 4. Typed ZWJ joining two emojis steps caret past the joined emoji.
    let (_t4, mut zwj) = overwrite_app("\u{1F469}\u{1F4BB}x");
    zwj.overwrite_mode = true;
    zwj.editor.cursor_col = 1;
    zwj.handle_key(key(KeyCode::Char('\u{200D}'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(zwj.editor.lines[0], "\u{1F469}\u{200D}\u{1F4BB}x");
    assert_eq!(zwj.editor.cursor_col, 3, "after the joined emoji");
    zwj.handle_key(key(KeyCode::Char('a'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(zwj.editor.lines[0], "\u{1F469}\u{200D}\u{1F4BB}a");
}

/// Clicking another comment box's reply field keeps the first box's unsent
/// draft: focusing the first box again brings it back.
#[test]
fn clicking_another_comment_box_keeps_the_first_boxs_draft() {
    use crate::widgets::editor::{CommentBox, CommentFocus, CommentHit};
    let (mut app, _tmp, _col, _row) = app_with_open_file_and_editor_cell();
    app.editor.comment_boxes = ["one", "two"]
        .iter()
        .enumerate()
        .map(|(i, b)| CommentBox {
            id: i as u64 + 1,
            line: 0,
            author: "navigator".into(),
            body: (*b).into(),
        })
        .collect();
    let area = ratatui::layout::Rect {
        x: 30,
        y: 2,
        width: 70,
        height: 20,
    };
    let mut buf = ratatui::buffer::Buffer::empty(area);
    ratatui::widgets::Widget::render(&mut app.editor, area, &mut buf);
    let text_x = app.editor.last_inner.x + app.editor.last_gutter_width + 1;
    let hits: Vec<_> = (area.y..area.y + area.height)
        .map(|r| (r, app.editor.comment_box_hit(text_x + 6, r)))
        .collect();
    let second_reply = hits
        .iter()
        .find(|(_, h)| matches!(h, Some((2, CommentHit::Reply))))
        .map(|(r, _)| *r)
        .unwrap_or_else(|| panic!("the second box's footer: {hits:?} text_x={text_x}"));
    app.editor.comment_focus = Some(CommentFocus {
        id: 1,
        reply: "unsent".into(),
        cursor: 6,
    });
    left_click(&mut app, text_x + 6, second_reply);
    assert_eq!(app.editor.comment_focus.as_ref().map(|f| f.id), Some(2));
    assert_eq!(app.editor.focus_for_comment(1).reply, "unsent");
}

/// OSC 22: the Find bar's input rows are text fields, so over them the pointer
/// is an I-beam; over its border, title and mode chips it is an arrow.
#[test]
fn the_pointer_is_an_i_beam_over_the_find_bars_input_rows() {
    use crate::pointer_shape::PointerShape::{Arrow, Text};
    let (mut app, _tmp, _, _) = app_with_open_file_and_editor_cell();
    app.open_editor_find();
    draw(&mut app, 100, 30);
    let bar = app.editor_find.as_ref().unwrap().last_rect;
    assert!(bar.width > 0, "the bar is drawn");
    assert_eq!(
        app.pointer_shape_at(bar.x + 4, bar.y + 1),
        Text,
        "query row"
    );
    assert_eq!(
        app.pointer_shape_at(bar.x + 4, bar.y),
        Arrow,
        "title border"
    );
    app.editor_find.as_mut().unwrap().replace_visible = true;
    draw(&mut app, 100, 30);
    let bar = app.editor_find.as_ref().unwrap().last_rect;
    assert_eq!(
        app.pointer_shape_at(bar.x + 4, bar.y + 2),
        Text,
        "replace row"
    );
}

/// The Find bar has the terminal's caret, as a block on the cell where its
/// typing lands: no pane's caret shows behind it, and none is painted in it.
#[test]
fn an_open_find_bar_takes_the_terminals_caret() {
    let (mut app, _tmp, _, _) = app_with_open_file_and_editor_cell();
    app.focus_pane(Pane::Editor);
    draw(&mut app, 100, 30);
    let editor_caret = app.last_frame_cursor;
    assert!(editor_caret.is_some(), "the editor's caret shows before");
    app.open_editor_find();
    {
        let bar = app.editor_find.as_mut().unwrap();
        bar.query = String::from("ab");
        bar.query_selected = false;
        bar.set_caret(2);
    }
    let buf = draw_buffer(&mut app, 100, 30);
    let bar = app.editor_find.as_ref().unwrap();
    let (cx, cy) = bar.last_caret.expect("the bar places the caret");
    assert_eq!(cy, bar.last_rect.y + 1, "on the query row");
    assert_eq!(cx, bar.last_rect.x + 1 + 2 + 2, "after `> ab`");
    assert_eq!(
        app.last_frame_cursor.map(|p| (p.x, p.y)),
        Some((cx, cy)),
        "the terminal's caret is the bar's"
    );
    assert_ne!(app.last_frame_cursor, editor_caret);
    let cell = &buf[(cx, cy)];
    assert_ne!(cell.symbol(), "_", "no painted caret");
    assert!(!cell.modifier.contains(ratatui::style::Modifier::SLOW_BLINK));
}

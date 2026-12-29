//! The welcome screen, its release highlights and the tour.

use super::*;

fn note_fixture(
    kind: crate::release_notes::NoteKind,
    summary: &'static str,
) -> crate::release_notes::ReleaseNote {
    crate::release_notes::ReleaseNote { kind, summary }
}

/// Pure welcome layout math: note summary wrapping, recents height accounting
/// for continuation rows, Start-list column geometry, and Croft Loch vertical
/// plan priorities.
#[test]
fn welcome_layout_math_wrapping_columns_and_plan_priorities() {
    let feat = note_fixture(
        crate::release_notes::NoteKind::Feature,
        "Code Actions and Quick Fix on Cmd+., aggregated across every running language server in the workspace",
    );
    let lines = wrapped_welcome_note_summary(&feat, 42);
    assert!(lines.len() > 1, "long highlight summaries should wrap");
    for line in &lines {
        assert!(line.chars().count() <= welcome_note_summary_width(42) as usize);
    }

    let fix = note_fixture(
        crate::release_notes::NoteKind::Fix,
        "A reasonably long highlight summary that will certainly wrap to more than a single line in a narrow column",
    );
    let h = welcome_recents_height(&[fix], 42);
    assert!(
        h > 1 + 1 + 1,
        "height must include wrapped continuation rows; got {h}"
    );

    assert_eq!(welcome_start_columns(15, 20), (19, 39));
    assert_eq!(welcome_start_columns(13, 0), (17, 13));

    // A 21-row editor: wordmark, tagline, Start (heading and four rows),
    // then a card of two whole notes and the "+N more" row: 21 rows.
    let plan = loch_welcome_plan(21, true, 4, true, &[3, 3, 2, 3, 2]);
    assert_eq!(plan.logo_y, 0);
    assert_eq!(plan.logo_h, 1);
    assert_eq!(plan.tagline_y, 2);
    assert_eq!(plan.start_y, Some(4));
    assert_eq!(plan.chip_y, None);
    assert_eq!((plan.card_y, plan.card_h, plan.notes), (10, 11, 2));
    // Too short for any note: the card goes, the rest is centred.
    let plan = loch_welcome_plan(14, true, 4, true, &[3, 3]);
    assert_eq!(plan.notes, 0);
    assert_eq!(plan.logo_y, 2, "nine rows centred in fourteen");
    // No room for the Start list: the tour chip takes its place.
    let plan = loch_welcome_plan(6, true, 4, true, &[3]);
    assert_eq!((plan.start_y, plan.chip_y), (None, Some(4)));
    // Every note fits: the picture grows, capped at fourteen rows.
    let plan = loch_welcome_plan(40, false, 4, true, &[3, 3]);
    assert_eq!(plan.logo_h, 14);
    assert_eq!(plan.notes, 2);
    assert_eq!(plan.logo_y, (40 - (14 + 2 + 6 + 12)) / 2);
    // Not every note fits: the picture keeps its floor and the card drops a note.
    let plan = loch_welcome_plan(23, false, 4, true, &[3, 3]);
    assert_eq!((plan.logo_h, plan.notes), (4, 1));
}

/// #954: Croft Loch's welcome screen renders inline Markdown (`**bold**` and
/// `` `code` ``) without markers, paints the raised release card with quiet
/// `+`/`•` marks and muted italic tagline, avoids underlines and the removed
/// slogan footer, and clamps cleanly in an 80x25 terminal with many notes.
#[test]
fn welcome_panel_renders_markdown_release_card_without_underlines_slogan_or_overflow() {
    let t = crate::theme::tones(crate::theme::Theme::LOCH).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.welcome.set_test_notes(vec![
        note_fixture(
            crate::release_notes::NoteKind::Feature,
            "Press **Add Database** or `Cmd+K V` to start",
        ),
        note_fixture(crate::release_notes::NoteKind::Fix, "Fixed an old thing"),
    ]);
    let area = Rect::new(0, 0, 120, 44);
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 44)).unwrap();
    term.draw(|f| app.render_welcome(f, area)).unwrap();
    let buf = term.backend().buffer();

    let rows: Vec<String> = (0..area.height)
        .map(|y| (0..area.width).map(|x| buf[(x, y)].symbol()).collect())
        .collect();
    for y in 0..area.height {
        for x in 0..area.width {
            let cell = &buf[(x, y)];
            assert!(
                !cell.modifier.contains(Modifier::UNDERLINED),
                "cell at ({x}, {y}) symbol={:?} has UNDERLINED set",
                cell.symbol()
            );
            let s = cell.symbol();
            assert!(
                s != "\u{f135}" && s != "\u{f188}",
                "no rocket or bug at ({x},{y})"
            );
        }
        for needle in [
            "Blazingly fast by design",
            "Secure by default",
            "Loved by developers",
            "**",
            "`",
        ] {
            assert!(
                !rows[y as usize].contains(needle),
                "welcome row {y} unexpectedly carries {needle:?}: {:?}",
                rows[y as usize]
            );
        }
    }

    let find = |needle: &str| -> (u16, u16) {
        for (y, row) in rows.iter().enumerate() {
            if let Some(i) = row.find(needle) {
                return (row[..i].chars().count() as u16, y as u16);
            }
        }
        panic!("{needle:?} not on screen");
    };

    // Croft Loch raised release card header, version, and quiet note marks.
    let (hx, hy) = find("What's new");
    assert_eq!(buf[(hx, hy)].fg, t.strong(), "heading outranks notes");
    assert!(buf[(hx, hy)].modifier.contains(Modifier::BOLD));
    assert_eq!(buf[(hx, hy)].bg, t.raised(), "on the raised card");
    let version = format!("v{}", env!("CARGO_PKG_VERSION"));
    let vx = rows[hy as usize]
        .find(&version)
        .expect("the version on the header row") as u16;
    assert!(vx > hx + 10, "the version right-aligned on the header");
    assert_eq!(buf[(vx, hy)].fg, t.muted());

    // Inline markdown rendering + muted `+` feature mark.
    let (fx, fy) = find("Press Add Database or Cmd+K V to start");
    assert_eq!(buf[(fx - 2, fy)].symbol(), "+");
    assert_eq!(buf[(fx - 2, fy)].fg, t.muted(), "a muted mark, not teal");
    assert_eq!(buf[(fx, fy)].fg, t.text());
    let row = &rows[fy as usize];
    let at = |needle: &str| row[..row.find(needle).unwrap()].chars().count() as u16;
    assert!(buf[(at("Add"), fy)].modifier.contains(Modifier::BOLD));
    assert!(!buf[(at("Press"), fy)].modifier.contains(Modifier::BOLD));
    assert_ne!(
        buf[(at("Cmd"), fy)].fg,
        buf[(at("Press"), fy)].fg,
        "code is drawn in its own colour"
    );

    // Fix note mark + calm italic tagline.
    let (bx, by) = find("Fixed an old thing");
    assert_eq!(buf[(bx - 2, by)].symbol(), "\u{2022}");
    assert_eq!(buf[(bx - 2, by)].fg, t.muted());
    let (tx, ty) = find(App::WELCOME_TAGLINE_CALM);
    assert_eq!(buf[(tx, ty)].fg, t.muted());
    assert!(buf[(tx, ty)].modifier.contains(Modifier::ITALIC));

    // Overflow clamp at ratatui's initial 80x25 size with 40 long notes.
    app.welcome.set_test_notes(
        (0..40)
            .map(|_| {
                note_fixture(
                    crate::release_notes::NoteKind::Feature,
                    "this is a long highlight summary that will wrap to multiple lines on a narrow column",
                )
            })
            .collect(),
    );
    let small = Rect::new(0, 0, 80, 25);
    let mut small_term =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 25)).unwrap();
    small_term.draw(|f| app.render_welcome(f, small)).unwrap();
}

/// Croft Black frames the welcome area with a full line box (`─│┌┐└┘`) so
/// the editor boundary is visible, whereas Croft Loch uses blank padding on
/// the canvas with zero box-drawing glyphs anywhere inside.
#[test]
fn welcome_frame_boxes_croft_black_and_uses_borderless_padding_on_loch() {
    let tmp = tempfile::tempdir().unwrap();
    let area = Rect::new(40, 0, 80, 40);
    let render = |theme: crate::theme::Theme| {
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.apply_theme(theme);
        let backend = ratatui::backend::TestBackend::new(120, 40);
        let mut term = ratatui::Terminal::new(backend).unwrap();
        term.draw(|f| app.render_welcome(f, area)).unwrap();
        term.backend().buffer().clone()
    };
    let black = render(crate::theme::Theme::BLACK);
    let loch = render(crate::theme::Theme::LOCH);

    // Croft Black paints all four borders and corners.
    let (left, right, top, bot) = (
        area.x,
        area.x + area.width - 1,
        area.y,
        area.y + area.height - 1,
    );
    let left_bars = ((top + 1)..bot)
        .filter(|&y| black[(left, y)].symbol() == "│")
        .count();
    let right_bars = ((top + 1)..bot)
        .filter(|&y| black[(right, y)].symbol() == "│")
        .count();
    let top_bars = ((left + 1)..right)
        .filter(|&x| black[(x, top)].symbol() == "─")
        .count();
    let bot_bars = ((left + 1)..right)
        .filter(|&x| black[(x, bot)].symbol() == "─")
        .count();
    let inner_h = (bot - top - 1) as usize;
    let inner_w = (right - left - 1) as usize;
    assert!(
        left_bars >= inner_h / 2,
        "left edge underpainted: {left_bars}"
    );
    assert!(
        right_bars >= inner_h / 2,
        "right edge underpainted: {right_bars}"
    );
    assert!(top_bars >= inner_w / 2, "top edge underpainted: {top_bars}");
    assert!(
        bot_bars >= inner_w / 2,
        "bottom edge underpainted: {bot_bars}"
    );
    assert_eq!(black[(left, top)].symbol(), "┌");
    assert_eq!(black[(right, top)].symbol(), "┐");
    assert_eq!(black[(left, bot)].symbol(), "└");
    assert_eq!(black[(right, bot)].symbol(), "┘");

    // Croft Loch uses blank padding with zero box-drawing glyphs.
    let cells = |r: Rect| {
        (r.top()..r.bottom()).flat_map(move |y| (r.left()..r.right()).map(move |x| (x, y)))
    };
    let inner = Rect::new(area.x + 1, area.y + 1, area.width - 2, area.height - 2);
    let frame: Vec<(u16, u16)> = cells(area).filter(|&p| !inner.contains(p.into())).collect();
    assert_eq!(
        frame
            .iter()
            .filter(|&&p| "─│┌┐└┘".contains(loch[p].symbol()))
            .count(),
        0,
        "no line box around Croft Loch's welcome"
    );
    for &(x, y) in frame.iter().filter(|p| p.1 > area.y) {
        assert_eq!(loch[(x, y)].symbol(), " ", "padding at ({x}, {y})");
    }
    for (x, y) in cells(inner) {
        assert!(
            !"─│┌┐└┘╭╮╰╯".contains(loch[(x, y)].symbol()),
            "a line-box glyph at ({x}, {y}) on Croft Loch's welcome"
        );
    }
}

/// #1843: the version never shares a cell with the logo or the tagline across
/// window sizes and themes (boxed beside the logo on Croft Black, a one-row
/// pill beside the picture logo on Croft Loch, or a centred pill two cells
/// after Croft Loch's text wordmark).
#[test]
fn the_welcome_version_never_overlaps_the_logo_or_the_tagline() {
    let tmp = tempfile::tempdir().unwrap();
    let version = format!("v{}", env!("CARGO_PKG_VERSION"));
    for theme in [crate::theme::Theme::BLACK, crate::theme::Theme::LOCH] {
        let loch = theme.surfaces().is_some();
        let tagline = if loch {
            App::WELCOME_TAGLINE_CALM
        } else {
            WELCOME_TAGLINE
        };
        let mut seen_badge = false;
        let mut seen_below = false;
        for notes in [Vec::new(), long_test_note()] {
            let mut app = App::new(tmp.path().to_path_buf()).unwrap();
            app.apply_theme(theme);
            if loch {
                app.inline_protocol = crate::iterm2_inline::InlineImageProtocol::Kitty;
                app.cell_pixel = Some((8, 16));
            }
            app.welcome.set_test_notes(notes);
            for w in (30..=200).step_by(3) {
                for h in (8..=56).step_by(2) {
                    let mut term =
                        ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
                    term.draw(|f| app.render_welcome(f, f.area())).unwrap();
                    let buf = term.backend().buffer();
                    let rows: Vec<String> = (0..h)
                        .map(|y| (0..w).map(|x| buf[(x, y)].symbol().to_string()).collect())
                        .collect();
                    let logo = *app.overlays.welcome.layout().expect("laid out");
                    let hits: Vec<(u16, u16)> = rows
                        .iter()
                        .enumerate()
                        .take((logo.cell_y + logo.cell_h + 1) as usize)
                        .filter_map(|(y, r)| {
                            r.find(&version)
                                .map(|i| (r[..i].chars().count() as u16, y as u16))
                        })
                        .collect();
                    let Some(&(vx, vy)) = hits.first() else {
                        continue;
                    };
                    assert_eq!(hits.len(), 1, "one version at {w}x{h}");
                    let x1 = vx + version.chars().count() as u16 + 1;
                    let boxed = !loch && vx >= 2 && buf[(vx - 2, vy)].symbol() == "\u{2502}";
                    let pill = loch && vx >= 2 && buf[(vx - 2, vy)].symbol() == "\u{2590}";
                    let (x0, x1, y0, y1) = if boxed {
                        seen_badge = true;
                        for (x, y, corner) in [
                            (vx - 2, vy - 1, "\u{256d}"),
                            (x1, vy - 1, "\u{256e}"),
                            (vx - 2, vy + 1, "\u{2570}"),
                            (x1, vy + 1, "\u{256f}"),
                        ] {
                            assert_eq!(buf[(x, y)].symbol(), corner, "badge corner at {w}x{h}");
                        }
                        (vx - 2, x1, vy - 1, vy + 1)
                    } else if pill {
                        seen_badge = true;
                        assert_eq!(buf[(x1, vy)].symbol(), "\u{258c}", "pill cap at {w}x{h}");
                        for y in [vy.saturating_sub(1), vy + 1] {
                            for x in vx - 2..=x1 {
                                assert!(
                                    !"\u{256d}\u{256e}\u{2570}\u{256f}\u{2500}\u{2502}"
                                        .contains(buf[(x, y)].symbol()),
                                    "Croft Loch draws no box round the version at {w}x{h}"
                                );
                            }
                        }
                        (vx - 2, x1, vy, vy)
                    } else {
                        seen_below = true;
                        (vx, vx + version.chars().count() as u16 - 1, vy, vy)
                    };
                    let logo_x1 = logo.cell_x + logo.cell_w - 1;
                    let logo_y1 = logo.cell_y + logo.cell_h - 1;
                    assert!(
                        x1 < logo.cell_x || x0 > logo_x1 || y1 < logo.cell_y || y0 > logo_y1,
                        "the version overlaps the logo at {w}x{h}"
                    );
                    if let Some(t) = rows.iter().position(|r| r.contains(tagline)) {
                        let t = t as u16;
                        assert!(
                            t < y0 || t > y1,
                            "the tagline crosses the version at {w}x{h}"
                        );
                    }
                }
            }
        }
        assert!(seen_badge, "the badge beside the logo must be exercised");
        assert!(
            seen_below,
            "the version under a narrow logo must be exercised"
        );
    }

    // Croft Loch text wordmark path: version pill sits two cells after `cr<>ft`
    // and the pair centres as one group across every width.
    let pill_label = format!(" v{} ", env!("CARGO_PKG_VERSION"));
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    for w in (30..=200).step_by(7) {
        let area = Rect::new(0, 0, w, 36);
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, 36)).unwrap();
        term.draw(|f| app.render_welcome(f, area)).unwrap();
        let buf = term.backend().buffer();
        let logo = *app.overlays.welcome.layout().expect("laid out");
        assert_eq!((logo.cell_w, logo.cell_h), (6, 1), "the wordmark's cells");
        let row: String = (0..w).map(|x| buf[(x, logo.cell_y)].symbol()).collect();
        let mark_x = row.find("cr<>ft").expect("the wordmark") as u16;
        assert_eq!(mark_x, logo.cell_x);
        let cap = mark_x + 6 + 2;
        assert_eq!(buf[(cap - 1, logo.cell_y)].symbol(), " ", "a 2-cell gap");
        assert_eq!(buf[(cap, logo.cell_y)].symbol(), "\u{2590}", "pill cap");
        let label: String = (cap + 1..cap + 1 + pill_label.len() as u16)
            .map(|x| buf[(x, logo.cell_y)].symbol())
            .collect();
        assert_eq!(label, pill_label, "version inside the pill at {w}");
        let end = cap + 1 + pill_label.len() as u16;
        assert_eq!(buf[(end, logo.cell_y)].symbol(), "\u{258c}");
        let (inner_l, inner_r) = (area.x + 1, area.right() - 1);
        let (left, right) = (mark_x - inner_l, inner_r - (end + 1));
        assert!(
            left.abs_diff(right) <= 1,
            "centred at {w}: {left} vs {right}"
        );
    }
}

/// The bundled welcome logo PNG is valid and decodable, and feeding it through
/// `fit_image` + `build_inline_image_osc` yields an OSC-1337 PNG whose corner
/// pixels match the theme's opaque editor background.
#[test]
fn welcome_image_bake_produces_osc1337_carrying_logo_pixels() {
    let bytes = crate::iterm2_inline::WELCOME_LOGO_PNG;
    assert!(bytes.len() > 1024, "welcome logo asset suspiciously small");
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n", "not a PNG file");
    let src = image::load_from_memory_with_format(bytes, image::ImageFormat::Png)
        .expect("welcome logo PNG must decode");
    assert!(src.width() > 0 && src.height() > 0);

    let canvas_w = 48u32 * 8;
    let canvas_h = 14u32 * 16;
    let bg_rgb = crate::theme::Theme::DARK_BLUE.editor_bg_rgb();
    let bg = image::Rgba([bg_rgb.0, bg_rgb.1, bg_rgb.2, 0xff]);
    let baked =
        crate::iterm2_inline::fit_image(bytes, canvas_w, canvas_h, bg).expect("baked welcome PNG");
    assert_eq!(
        &baked[..8],
        b"\x89PNG\r\n\x1a\n",
        "fit_image must emit a PNG"
    );
    let osc = crate::iterm2_inline::build_inline_image_osc(&baked, 48, 14, false);
    assert!(osc.starts_with("\x1b]1337;File=inline=1"));
    assert!(osc.ends_with('\x07'));
    assert!(osc.contains("width=48"));
    assert!(osc.contains("height=14"));

    let img = image::load_from_memory_with_format(&baked, image::ImageFormat::Png)
        .unwrap()
        .to_rgba8();
    for &(x, y) in &[
        (0u32, 0u32),
        (canvas_w - 1, 0),
        (0, canvas_h - 1),
        (canvas_w - 1, canvas_h - 1),
    ] {
        let p = img.get_pixel(x, y);
        assert_eq!(
            (p.0[0], p.0[1], p.0[2], p.0[3]),
            (bg_rgb.0, bg_rgb.1, bg_rgb.2, 0xff),
            "canvas corner ({x}, {y}) must be opaque editor bg"
        );
    }
}

/// The cells of `area` in `buf`, as text.
fn cells_text(buf: &ratatui::buffer::Buffer, area: crate::app::WelcomeLayout) -> String {
    let mut text = String::new();
    for y in area.cell_y..area.cell_y + area.cell_h {
        for x in area.cell_x..area.cell_x + area.cell_w {
            text.push_str(buf[(x, y)].symbol());
        }
    }
    text
}

/// #1973: the welcome logo bakes off the UI thread (cells stay blank until
/// the bake lands with matching dimensions and dirties the overlay), and when
/// no inline image protocol is available it falls back to `"croft"` on Croft
/// Black and `"cr<>ft"` (with brand-orange `<>`) on Croft Loch.
#[test]
fn welcome_logo_bakes_off_ui_thread_and_falls_back_without_protocol() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.inline_protocol = crate::iterm2_inline::InlineImageProtocol::Kitty;
    app.cell_pixel = Some((8, 16));
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
    term.draw(|f| app.render_welcome(f, f.area())).unwrap();
    let logo = *app.overlays.welcome.layout().expect("laid out");
    assert!(
        app.overlays.welcome.image_is_none(),
        "the frame waited for the logo bake"
    );
    let text = cells_text(term.backend().buffer(), logo);
    assert!(
        !text.contains("croft") && !text.contains("cr<>ft"),
        "the text label flashed where the logo is about to go"
    );
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(500),
        "the welcome logo bake to land",
        || app.poll_welcome_bake(),
    );
    let osc = app.overlays.welcome.image().expect("the logo is up");
    assert!(
        osc.contains(&format!("c={},r={}", logo.cell_w, logo.cell_h)),
        "the logo was baked for another layout"
    );
    assert!(app.overlays.welcome.is_dirty(), "the logo is due on screen");

    for (theme, label) in [
        (crate::theme::Theme::BLACK, "croft"),
        (crate::theme::Theme::LOCH, "cr<>ft"),
    ] {
        let mut fallback = App::new(tmp.path().to_path_buf()).unwrap();
        fallback.apply_theme(theme);
        fallback.inline_protocol = crate::iterm2_inline::InlineImageProtocol::None;
        fallback.cell_pixel = Some((8, 16));
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
        term.draw(|f| fallback.render_welcome(f, f.area())).unwrap();
        crate::test_budget::await_spawned(
            std::time::Duration::from_millis(500),
            "the welcome logo bake to land",
            || fallback.poll_welcome_bake(),
        );
        assert!(fallback.overlays.welcome.image_is_none());
        term.draw(|f| fallback.render_welcome(f, f.area())).unwrap();
        let logo = *fallback.overlays.welcome.layout().expect("laid out");
        let buf = term.backend().buffer();
        let text = cells_text(buf, logo);
        assert!(text.contains(label), "{label:?} in {text:?}");
        if theme.surfaces().is_some() {
            let at = text.find("<>").unwrap();
            let (x, y) = (
                logo.cell_x + (at as u16 % logo.cell_w),
                logo.cell_y + (at as u16 / logo.cell_w),
            );
            assert_eq!(buf[(x, y)].fg, crate::theme::BRAND_ORANGE);
        }
    }
}

/// #2927: a bake for a layout the welcome screen has since left is dropped:
/// only the picture for the layout on screen ever goes up.
#[test]
fn a_welcome_logo_baked_for_an_old_layout_never_goes_up() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.inline_protocol = crate::iterm2_inline::InlineImageProtocol::Kitty;
    app.cell_pixel = Some((8, 16));
    let mut wide = ratatui::Terminal::new(ratatui::backend::TestBackend::new(160, 50)).unwrap();
    wide.draw(|f| app.render_welcome(f, f.area())).unwrap();
    let old = *app.overlays.welcome.layout().expect("laid out");
    let mut narrow = ratatui::Terminal::new(ratatui::backend::TestBackend::new(70, 30)).unwrap();
    narrow.draw(|f| app.render_welcome(f, f.area())).unwrap();
    let new = *app.overlays.welcome.layout().expect("laid out");
    assert_ne!(old, new, "the two sizes must lay the logo out apart");
    let mut landed = false;
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(500),
        "the old layout's bake to land and give way to one for the new layout",
        || {
            landed |= app.poll_welcome_bake();
            landed
                || app
                    .welcome_bake
                    .as_ref()
                    .is_some_and(|(key, _)| key.layout == new)
        },
    );
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(500),
        "the new layout's bake to land",
        || {
            landed |= app.poll_welcome_bake();
            landed
        },
    );
    let osc = app.overlays.welcome.image().expect("the logo is up");
    assert!(
        osc.contains(&format!("c={},r={}", new.cell_w, new.cell_h)),
        "a logo baked for the old layout went up"
    );
}

/// `consume_welcome_image_clear` is a no-op while blank or never shown,
/// consumes a reposition clear request while blank, and fires once when a
/// file opens over a displayed welcome image.
#[test]
fn consume_welcome_image_clear_tracks_display_reposition_and_file_open() {
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("hi.txt");
    std::fs::write(&f, "hi").unwrap();

    // Blank editor with displayed welcome image: no clear.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.overlays.welcome.set_displayed(true);
    assert!(!app.consume_welcome_image_clear());
    assert!(
        app.overlays.welcome.is_displayed(),
        "flag must NOT reset while image is still meant to show"
    );

    // Explicit reposition clear while blank consumes both flags.
    app.overlays.welcome.request_clear();
    assert!(app.consume_welcome_image_clear());
    assert!(!app.overlays.welcome.is_displayed());
    assert!(!app.overlays.welcome.clear_requested());

    // Never displayed when a file opens: no clear.
    app.overlays.welcome.set_displayed(false);
    app.editor.open_pinned(&f).unwrap();
    assert!(!app.consume_welcome_image_clear());

    // Displayed when a file is open: fires once and resets.
    app.overlays.welcome.set_displayed(true);
    assert!(app.consume_welcome_image_clear(), "first call must fire");
    assert!(
        !app.overlays.welcome.is_displayed(),
        "flag must reset after consume"
    );
    assert!(
        !app.consume_welcome_image_clear(),
        "second call must be a no-op until welcome is re-shown"
    );
}

/// Croft Loch's Start list sits above the card in its text column, aligns all
/// keycaps four cells past the widest label, hugs its painted width with one
/// cell of hover lift and click padding on each side, includes the tour row,
/// and dispatches actions on click.
#[test]
fn croft_loch_start_list_geometry_hover_and_click_actions() {
    let t = crate::theme::tones(crate::theme::Theme::LOCH).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.welcome.set_test_notes(long_test_note());
    app.tour_done = false;
    let (w, h) = (120u16, 50u16);
    let draw = |app: &mut App| {
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
        term.draw(|f| app.render_welcome(f, Rect::new(0, 0, w, h)))
            .unwrap();
        term.backend().buffer().clone()
    };
    let buf = draw(&mut app);
    let rows: Vec<String> = (0..h)
        .map(|y| {
            (0..w)
                .map(|x| buf[(x, y)].symbol().chars().next().unwrap_or(' '))
                .collect()
        })
        .collect();
    let row_of = |needle: &str| {
        rows.iter()
            .position(|r| r.contains(needle))
            .unwrap_or_else(|| panic!("{needle:?} on screen:\n{}", rows.join("\n"))) as u16
    };
    let col = |y: u16, needle: &str| -> u16 {
        let r = &rows[y as usize];
        r[..r.find(needle).unwrap()].chars().count() as u16
    };

    let start = row_of("Start   ");
    let new_file = row_of("New File");
    let card_body = row_of("deliberately");
    assert!(
        start < new_file && new_file < card_body,
        "Start sits above the card"
    );
    assert!(
        rows[card_body as usize..]
            .iter()
            .any(|r| r.contains("cardclip-endcap."))
    );

    let x0 = col(start, "Start");
    assert_eq!(buf[(x0, start)].fg, t.strong(), "heading outranks its rows");
    assert!(buf[(x0, start)].modifier.contains(Modifier::BOLD));
    let card = row_of("What's new");
    assert_eq!(col(card, "What's new"), x0, "the card's text column");

    let quick = crate::widgets::command_palette::platform_hint("Cmd+P");
    let (_, key_cap) = quick.split_once('+').unwrap();
    let go_to = row_of("Go to File");
    assert!(
        rows[go_to as usize].contains(&format!(" {key_cap} ")),
        "the chord as keycaps: {:?}",
        rows[go_to as usize]
    );

    let widest = "Command Palette".len() as u16;
    let keys_x = x0 + widest + 4;
    let cap_bg = t.keycap_on(t.canvas());
    for label in ["New File", "Go to File", "Command Palette"] {
        let y = row_of(label);
        assert_eq!(col(y, label), x0, "{label} on the list's edge");
        let first_cap = (x0..w).find(|&x| buf[(x, y)].bg == cap_bg).unwrap();
        assert_eq!(first_cap, keys_x, "{label}'s keycaps in the one column");
        let label_end = x0 + label.len() as u16;
        assert!(
            (label_end..keys_x).all(|x| buf[(x, y)].symbol() == " "),
            "only the gap between {label} and its keycaps"
        );
    }

    let tour = row_of("Take the Tour");
    assert_eq!(app.welcome_tour_button.y, tour);
    assert_eq!(
        rows.iter().filter(|r| r.contains("Take the Tour")).count(),
        1
    );

    // The note under the list is as wide as its own text.
    let actions: Vec<_> = app
        .welcome
        .start_rows()
        .iter()
        .filter(|(_, a)| *a != crate::app::welcome::StartAction::Shortcuts)
        .collect();
    let painted_right = actions
        .iter()
        .map(|(r, _)| {
            (x0..w)
                .rev()
                .find(|&x| buf[(x, r.y)].symbol() != " " || buf[(x, r.y)].bg == cap_bg)
                .unwrap()
                + 1
        })
        .max()
        .unwrap();
    let card_version = col(card, &format!("v{}", env!("CARGO_PKG_VERSION")));
    assert!(
        painted_right + 10 < card_version,
        "the list hugs its chords"
    );
    let mut rects: Vec<Rect> = actions.iter().map(|(r, _)| *r).collect();
    rects.push(app.welcome_tour_button);
    for r in &rects {
        assert_eq!(
            (r.x, r.right()),
            (x0 - 1, painted_right + 1),
            "a row's rect is the painted list and a cell either side"
        );
    }

    // Hover lift matches the rect; clicking edges and actions behaves as expected.
    let palette = app
        .welcome
        .start_rows()
        .iter()
        .find(|(_, a)| *a == crate::app::welcome::StartAction::CommandPalette)
        .unwrap()
        .0;
    app.pointer_cell = Some((palette.right() - 1, palette.y));
    let buf = draw(&mut app);
    let lift = t.hover_on(t.canvas);
    assert_eq!(buf[(palette.x, palette.y)].bg, lift);
    assert_eq!(buf[(palette.right() - 1, palette.y)].bg, lift);
    assert_eq!(buf[(palette.right(), palette.y)].bg, t.canvas());
    assert!(!app.click_welcome_start(palette.right(), palette.y));
    assert!(app.click_welcome_start(palette.right() - 1, palette.y));
    assert!(app.command_palette.is_some(), "the palette opened");

    app.close_all_modals_for_test();
    let go = app
        .welcome
        .start_rows()
        .iter()
        .find(|(_, a)| {
            *a == crate::app::welcome::StartAction::Command(
                crate::widgets::command_palette::Command::QuickOpen,
            )
        })
        .unwrap()
        .0;
    assert!(app.click_welcome_start(go.x + 3, go.y));
    assert!(app.file_finder.is_some(), "Go to File opened the finder");
    assert!(
        !app.click_welcome_start(go.x + 3, go.y + 30),
        "not on a row"
    );
}

/// Five notes for the Croft Loch layout tests, each wrapping to a few rows
/// in a card and ending in a token of its own, so a test can tell which
/// notes the card shows and that each one it shows is whole.
fn five_test_notes() -> Vec<crate::release_notes::ReleaseNote> {
    use crate::release_notes::{NoteKind, ReleaseNote};
    [
        "The first highlight is long enough to wrap onto a second row of the card \
         at the common widths, and it ends in its token: note-one-end.",
        "The second highlight wraps the same way, a sentence or two that a release \
         card carries for a change worth naming: note-two-end.",
        "A third, shorter one: note-three-end.",
        "The fourth highlight wraps again, a line about a fix the card lists in \
         the muted ink like any other: note-four-end.",
        "And a fifth to round it off: note-five-end.",
    ]
    .into_iter()
    .enumerate()
    .map(|(i, summary)| ReleaseNote {
        kind: if i == 3 {
            NoteKind::Fix
        } else {
            NoteKind::Feature
        },
        summary,
    })
    .collect()
}

/// The tokens [`five_test_notes`] end in, in order.
const FIVE_NOTE_ENDS: [&str; 5] = [
    "note-one-end.",
    "note-two-end.",
    "note-three-end.",
    "note-four-end.",
    "note-five-end.",
];

/// Croft Loch keeps the Start list ahead of the release card across heights
/// 8..=50 (dropping whole trailing notes with a `+N more` footer), and in a
/// full 140x36 layout with sidebar and terminal open aligns wordmark,
/// tagline, Start list, and shortened card while answering mouse clicks.
#[test]
fn croft_loch_release_card_shortens_and_fits_short_editor() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.welcome.set_test_notes(five_test_notes());
    app.tour_done = false;
    let mut seen_short = false;
    for h in 8..=50 {
        let area = Rect::new(0, 0, 120, h);
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, h)).unwrap();
        term.draw(|f| app.render_welcome(f, area)).unwrap();
        let buf = term.backend().buffer();
        let text: String = (0..h)
            .map(|y| (0..120).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(
            text.contains("New File"),
            h >= 11,
            "the Start list shows whenever it fits, at height {h}"
        );
        let shown = FIVE_NOTE_ENDS
            .iter()
            .take_while(|end| text.contains(*end))
            .count();
        assert!(
            FIVE_NOTE_ENDS[shown..]
                .iter()
                .all(|end| !text.contains(end)),
            "the card keeps the first notes at height {h}"
        );
        if text.contains("What's new") {
            assert!(shown > 0, "a card shows at least one note whole at {h}");
            assert!(
                text.contains("New File"),
                "the card never shows without the Start list at {h}"
            );
            let more = format!("+{} more", 5 - shown);
            assert_eq!(
                text.contains(&more),
                shown < 5,
                "the card says what it left out at height {h}"
            );
            seen_short |= shown < 5;
        } else {
            assert_eq!(shown, 0, "no note outside a card at height {h}");
        }
    }
    assert!(seen_short, "a shortened card must be exercised");

    // Full app render at 140x36 (sidebar and terminal panel open).
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 36)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let buf = term.backend().buffer().clone();
    let rows: Vec<String> = (0..36)
        .map(|y| {
            (0..140)
                .map(|x| buf[(x, y)].symbol().chars().next().unwrap_or(' '))
                .collect()
        })
        .collect();
    let col = |y: usize, needle: &str| -> u16 {
        let r = &rows[y];
        r[..r.find(needle).unwrap()].chars().count() as u16
    };
    let row_of = |needle: &str| {
        rows.iter()
            .position(|r| r.contains(needle))
            .unwrap_or_else(|| panic!("{needle:?} on screen:\n{}", rows.join("\n")))
    };
    let mark = row_of("cr<>ft  \u{2590}");
    let tagline = row_of(App::WELCOME_TAGLINE_CALM);
    let start = row_of("Start   ");
    let tour = row_of("Take the Tour");
    let card = row_of("What's new");
    for label in ["New File", "Go to File", "Command Palette"] {
        let y = row_of(label);
        assert!(start < y && y < tour, "{label} in the Start list");
    }
    assert_eq!(col(start, "Start"), col(card, "What's new"));
    assert_eq!(tagline, mark + 2, "one blank row under the wordmark");
    assert_eq!(start, tagline + 2, "one blank row under the tagline");
    assert_eq!(tour, start + 4, "the tour is the list's last row");
    assert_eq!(row_of("Your terminal may take a shortcut first"), tour + 1);
    assert_eq!(
        card,
        tour + 4,
        "one blank row between the list and the card"
    );
    let shown = FIVE_NOTE_ENDS
        .iter()
        .filter(|end| rows.iter().any(|r| r.contains(*end)))
        .count();
    assert!((1..5).contains(&shown), "a shortened card: {shown} notes");
    row_of(&format!("+{} more", 5 - shown));

    let version = format!("v{}", env!("CARGO_PKG_VERSION"));
    let pill_end = col(mark, &version) + version.len() as u16 + 1;
    let axis = col(mark, "cr<>ft") + pill_end;
    let tagline_axis = col(tagline, "Lightweight") + col(tagline, "developers.") + 10;
    let card_version = col(card, &version) + version.len() as u16 - 1;
    let card_end = card_version + u16::from(rows[card].contains(&format!("{version}+")));
    let card_axis = col(card, "What's new") + card_end;
    for (what, c) in [("tagline", tagline_axis), ("card", card_axis)] {
        assert!(c.abs_diff(axis) <= 2, "the {what} centred: {c} vs {axis}");
    }

    let go = app
        .welcome
        .start_rows()
        .iter()
        .find(|(_, a)| {
            *a == crate::app::welcome::StartAction::Command(
                crate::widgets::command_palette::Command::QuickOpen,
            )
        })
        .unwrap()
        .0;
    assert_eq!(go.x, col(start, "Start") - 1);
    assert_eq!(go.y as usize, row_of("Go to File"));
    assert_eq!(app.welcome_tour_button.y as usize, tour);
    left_click(&mut app, go.x + 2, go.y);
    assert!(app.file_finder.is_some(), "Go to File opened the finder");
}

/// A long fixed note for the welcome-card tests: the live notes change with
/// every release (`src/release_notes/<version>.md`, or the pending fragments in
/// `src/release_notes/unreleased/`), so pinning against them would let a future
/// one-line note quietly gut these tests. The distinctive final word is the
/// clip detector.
fn long_test_note() -> Vec<crate::release_notes::ReleaseNote> {
    vec![crate::release_notes::ReleaseNote {
        kind: crate::release_notes::NoteKind::Fix,
        summary: "A deliberately long highlight that wraps across several rows at \
                  every sane width so the card's height measure and its paint pass \
                  are both exercised, ending in a distinctive final token that no \
                  other part of the interface paints: cardclip-endcap.",
    }]
}

/// #99: the release-note card never clips its final line at default 140x40
/// (the logo shrinks first) or across full-window widths 60..=180.
#[test]
fn welcome_release_note_never_clips_across_widths_or_default_140x40() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.welcome.set_test_notes(long_test_note());

    // Default layout (sidebar and panel visible) at 140x40.
    let screen = draw_screen(&mut app, 140, 40);
    assert!(
        screen.contains("deliberately"),
        "precondition: the release-note card must paint at 140x40"
    );
    assert!(
        screen.contains("cardclip-endcap."),
        "at 140x40 the card clips its final line while the logo still occupies max height"
    );

    // Full-window welcome isolates measure-vs-paint wrap arithmetic across widths.
    app.show_tree = false;
    app.show_terminal = false;
    for width in (60u16..=180).step_by(2) {
        let text = draw_screen(&mut app, width, 50);
        if !text.contains("deliberately") {
            continue;
        }
        assert!(
            text.contains("cardclip-endcap."),
            "at {width} cols the release-note card clips its final line"
        );
    }
}

/// Steady-state redraws of the Croft Loch welcome page allocate nothing
/// (#2062): chords format on the stack, keycaps paint straight into the
/// buffer, and wrapped release notes are cached by card inner width.
#[test]
fn redrawing_the_loch_welcome_panel_makes_no_heap_allocations() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.theme = crate::theme::Theme::from_id("loch");
    app.welcome.set_test_notes(vec![
        crate::release_notes::ReleaseNote {
            kind: crate::release_notes::NoteKind::Feature,
            summary: "Allocation budgets hold **every frame** to a count",
        },
        crate::release_notes::ReleaseNote {
            kind: crate::release_notes::NoteKind::Fix,
            summary: "An idle pass makes `no` allocations",
        },
    ]);
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
    let area = Rect::new(0, 0, 120, 40);
    // Warm the wrap cache and Start-row vec capacity on the first draw.
    term.draw(|f| app.render_welcome(f, area)).unwrap();
    let ((), made) = crate::alloc_count::allocations_in(|| {
        term.draw(|f| app.render_welcome(f, area)).unwrap();
    });
    assert_eq!(
        made, 0,
        "steady-state render_welcome should make 0 heap allocations, made {made}"
    );
    let dump = |term: &ratatui::Terminal<ratatui::backend::TestBackend>| -> String {
        let buf = term.backend().buffer();
        (buf.area.y..buf.area.bottom())
            .flat_map(|y| (buf.area.x..buf.area.right()).map(move |x| buf[(x, y)].symbol()))
            .collect()
    };
    let text = dump(&term);
    assert!(text.contains("cr<>ft"));
    assert!(text.contains("New File"));
    assert!(text.contains("every frame"));
    assert!(text.contains("no allocations"));
    // Negative: replacing notes invalidates the wrap cache so stale text is
    // never painted on the next frame.
    app.welcome
        .set_test_notes(vec![crate::release_notes::ReleaseNote {
            kind: crate::release_notes::NoteKind::Feature,
            summary: "Fresh **replacement** note",
        }]);
    term.draw(|f| app.render_welcome(f, Rect::new(0, 0, 80, 40)))
        .unwrap();
    let updated = dump(&term);
    assert!(updated.contains("Fresh replacement note"));
    assert!(!updated.contains("every frame"));
}

/// #377, #863: `Help: Take the Tour` is wired as a palette command, sweeps
/// dead marked scratch folders while keeping live/unmarked ones, runs in a
/// scratch workspace without mutating the sample on Enter, blocks re-entry
/// while running, and on Esc closes even edited/split sample tabs and
/// restores the original workspace.
#[test]
fn demo_tour_lifecycle_reentry_guard_dead_sweep_and_edited_tab_cleanup() {
    use crate::widgets::command_palette::Command;
    assert_eq!(
        Command::from_id("help_take_the_tour"),
        Some(Command::TakeTheTour)
    );
    assert_eq!(Command::TakeTheTour.title(), "Help: Take the Tour");

    let _guard = relay_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let home = tempfile::tempdir().unwrap();
    with_relay_home(home.path(), || {
        let demo = croft_cache_dir().join("demo");
        let make = |name: &str, marked: bool| {
            let dir = demo.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("README.md"), "# old tour\n").unwrap();
            if marked {
                std::fs::write(dir.join(crate::tour::SCRATCH_MARKER), "scratch\n").unwrap();
            }
            dir
        };
        let dead = make("croft-demo-2147483647-1", true);
        let unmarked = make("croft-demo-2147483646-1", false);
        let mine = make(&format!("croft-demo-{}-1", std::process::id()), true);

        let tmp = tempfile::tempdir().unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        let _settings = own_settings(&mut app);
        app.start_demo();
        let Some(workspace_load::Request::Root(pending)) =
            app.workspace_load.as_ref().map(|load| load.request.clone())
        else {
            panic!("missing scratch root");
        };
        assert!(pending.is_dir());
        assert!(app.cancel_workspace_load());
        crate::test_budget::await_spawned(
            std::time::Duration::from_secs(5),
            "the abandoned scratch folder to go",
            || !pending.exists(),
        );
        assert_eq!(app.workspace_root(), tmp.path());
        app.start_demo();
        app.settle_workspace_load();

        assert!(app.tour.is_some());
        assert!(!dead.exists(), "the dead tour's folder is swept");
        assert!(
            unmarked.is_dir(),
            "an unmarked folder is not croft's to delete"
        );
        assert!(mine.is_dir(), "this croft's own folder stays");

        let scratch = app.workspace_root().to_path_buf();
        assert_ne!(scratch, tmp.path(), "not the user's workspace");
        app.finish_tour();
        assert!(app.cancel_workspace_load());
        assert!(app.tour.is_some());
        assert_eq!(app.workspace_root(), scratch);
        assert!(scratch.is_dir());
        assert!(scratch.join(crate::tour::SCRATCH_MARKER).is_file());
        assert_eq!(
            app.editor.path.as_deref(),
            Some(scratch.join("src/main.rs").as_path())
        );
        let screen = draw_screen(&mut app, 140, 36);
        assert!(
            screen.contains("1/8"),
            "caption chip shows progress:\n{screen}"
        );

        // Starting again while running refuses and preserves the way home.
        app.run_command(Command::TakeTheTour);
        assert!(app.status.contains("already running"), "{}", app.status);
        assert_eq!(app.workspace_root(), scratch);

        // Enter advances instead of typing into the sample buffer.
        let lines = app.editor.lines.clone();
        app.focus_pane(Pane::Editor);
        app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
            .unwrap();
        assert_eq!(app.tour.as_ref().unwrap().tour.index, 1);
        assert_eq!(app.editor.lines, lines, "no newline typed into the sample");

        // Esc closes even dirty & split sample tabs and cleans up scratch.
        app.close_all_modals_for_test();
        app.focus_pane(Pane::Editor);
        app.editor.insert_char('x');
        assert!(app.editor.dirty);
        app.split_editor();
        app.close_all_modals_for_test();
        app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
            .unwrap();
        app.settle_workspace_load();
        assert!(app.tour.is_none(), "Esc leaves the tour");
        assert_eq!(
            app.workspace_root(),
            tmp.path(),
            "back in original workspace"
        );
        assert!(!scratch.exists(), "the sample project is gone");
        let left: Vec<_> = app
            .editor_layout
            .all_groups(&app.editor)
            .flat_map(|g| g.editors.iter())
            .filter_map(|e| e.path.clone())
            .filter(|p| p.starts_with(&scratch))
            .collect();
        assert!(left.is_empty(), "tabs naming the deleted sample: {left:?}");
    });
}

/// Whether the Color Theme picker is up: a list picker since #1036.
fn theme_picker_up(app: &App) -> bool {
    app.list_picker
        .as_ref()
        .is_some_and(|p| p.purpose == crate::widgets::list_picker::ListPurpose::ColorTheme)
}

/// #377, #863: clicking the welcome tour button starts the tour, pressing Esc
/// while a tour-opened picker (theme picker) is up closes both picker and
/// tour without changing the theme, persists `tour_done`, and hides the
/// welcome button afterwards.
#[test]
fn welcome_tour_button_starts_tour_and_esc_from_picker_persists_done() {
    let _guard = relay_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let home = tempfile::tempdir().unwrap();
    with_relay_home(home.path(), || {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.config_dir = tmp.path().join("config");
        app.tour_done = false;
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 40)).unwrap();
        term.draw(|f| app.render(f)).unwrap();
        let button = app.welcome_tour_button;
        assert!(button.width > 0, "the welcome panel offers the tour");
        left_click(&mut app, button.x + 1, button.y);
        app.settle_workspace_load();
        assert!(app.tour.is_some(), "clicking starts it: {}", app.status);

        let scratch = app.workspace_root().to_path_buf();
        let theme = app.theme;
        let mut presses = 0;
        while !theme_picker_up(&app) && app.tour.is_some() && presses < 20 {
            app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
                .unwrap();
            presses += 1;
        }
        assert!(theme_picker_up(&app), "fixture: the theme picker is up");
        // An arrow previews another theme (#1036); leaving takes it back.
        app.handle_key(key(KeyCode::Down, KeyModifiers::NONE))
            .unwrap();
        assert_ne!(app.theme, theme, "fixture: Down previews another theme");
        app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
            .unwrap();
        app.settle_workspace_load();
        assert!(app.tour.is_none(), "Esc leaves the tour from a picker");
        assert!(
            app.list_picker.is_none() && app.context_menu.is_none(),
            "and the picker goes with it"
        );
        assert!(app.command_palette.is_none() && app.file_finder.is_none());
        assert_eq!(app.theme, theme, "leaving picked no theme");
        assert_eq!(app.workspace_root(), tmp.path());
        assert!(!scratch.exists());

        assert!(app.tour_done, "a skipped tour counts as done");
        let saved = crate::prefs::Prefs::load(&tmp.path().join("config").join("config.json"))
            .unwrap_or_default();
        assert!(saved.tour_done, "persisted in prefs");
        while app.editor.tab_count() > 1 {
            app.editor.close_active();
        }
        app.editor.close_active();
        term.draw(|f| app.render(f)).unwrap();
        assert_eq!(app.welcome_tour_button.width, 0, "not offered again");
    });
}

/// #377, as a user takes it: `croft demo`, then Enter and nothing else.
/// Every popup a step opens takes its own Enter, and that Enter must do the
/// harmless thing the caption says (open app.py, open the theme picker,
/// keep the theme), never whatever sorts first (the marker file, or Move
/// Line Up into the sample). The tour then ends with the sample's files as
/// they were created, and no tab left naming a deleted file.
#[test]
fn the_whole_tour_takes_enter_only_and_leaves_nothing_behind() {
    let _guard = relay_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let home = tempfile::tempdir().unwrap();
    with_relay_home(home.path(), || {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        let _settings = own_settings(&mut app);
        app.start_demo();
        app.settle_workspace_load();
        let scratch = app.workspace_root().to_path_buf();
        let mut opened = Vec::new();
        let mut presses = 0;
        let mut saw_theme_picker = false;
        while app.tour.is_some() && app.workspace_load.is_none() && presses < 30 {
            if let Some(step) = app.tour.as_ref().and_then(|r| r.tour.current()) {
                for (rel, text) in crate::tour::sample_files() {
                    if let Ok(on_disk) = std::fs::read_to_string(scratch.join(rel)) {
                        assert_eq!(on_disk, text, "{rel} at {:?}", step.action);
                    }
                }
            }
            app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
                .unwrap();
            presses += 1;
            saw_theme_picker |= theme_picker_up(&app);
            if let Some(path) = app.editor.path.clone()
                && !opened.contains(&path)
            {
                opened.push(path);
            }
            let dirty: Vec<_> = app
                .editor_layout
                .all_groups(&app.editor)
                .flat_map(|g| g.editors.iter())
                .filter(|e| e.dirty)
                .filter_map(|e| e.path.clone())
                .collect();
            assert!(dirty.is_empty(), "Enter #{presses} edited {dirty:?}");
        }
        app.settle_workspace_load();
        assert!(app.tour.is_none(), "Enter alone finishes the tour");
        assert!(presses <= 12, "{presses} presses for an 8-step tour");
        assert!(
            app.context_menu.is_none()
                && app.command_palette.is_none()
                && app.list_picker.is_none(),
            "no picker the tour opened outlives it"
        );
        assert!(
            saw_theme_picker,
            "the palette's Enter opened the theme picker, and Enter closed it"
        );
        assert!(
            opened.contains(&scratch.join("app.py")),
            "Quick Open's Enter opened app.py: {opened:?}"
        );
        assert!(
            !opened.contains(&scratch.join(crate::tour::SCRATCH_MARKER)),
            "never the marker file: {opened:?}"
        );
        assert!(!scratch.exists(), "the sample project is gone");
        assert_eq!(app.workspace_root(), tmp.path());
        let left: Vec<_> = app
            .editor_layout
            .all_groups(&app.editor)
            .flat_map(|g| g.editors.iter())
            .filter_map(|e| e.path.clone())
            .filter(|p| p.starts_with(&scratch))
            .collect();
        assert!(left.is_empty(), "tabs naming the deleted sample: {left:?}");
    });
}

/// #863: at 80x24 every built-in tour step shows its whole caption, progress,
/// and keys without colliding with the theme picker; Quick Open names the
/// platform's modifier (`Cmd+P` on macOS, `Ctrl+P` elsewhere); frames too
/// small for the caption omit it without panicking; and walking all 8 steps
/// finishes cleanly and deletes the scratch workspace.
#[test]
fn every_tour_caption_shows_whole_with_platform_keys_and_small_frame_guard() {
    let _guard = relay_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let home = tempfile::tempdir().unwrap();
    with_relay_home(home.path(), || {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        let _settings = own_settings(&mut app);
        app.start_demo();
        app.settle_workspace_load();
        let scratch = app.workspace_root().to_path_buf();

        // Small-frame guard: omit caption panel when frame is too small.
        assert!(app.tour_caption_panel(Rect::new(0, 0, 80, 24)).is_some());
        assert!(app.tour_caption_panel(Rect::new(0, 0, 19, 24)).is_none());
        assert!(app.tour_caption_panel(Rect::new(0, 0, 80, 3)).is_none());
        for (w, h) in [(20, 4), (19, 24), (80, 3), (12, 2)] {
            let _ = draw_screen(&mut app, w, h);
        }

        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        let words = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut check = |app: &mut App, when: &str| {
            let step = app.tour.as_ref().and_then(|r| r.tour.current()).unwrap();
            let caption = step.caption_text();
            let progress = app.tour.as_ref().unwrap().tour.progress();
            term.draw(|f| app.render(f)).unwrap();
            let buf = term.backend().buffer();
            let (panel, _) = app.tour_caption_panel(buf.area).expect("a panel");
            let row = |y: u16| {
                (panel.x..panel.right())
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            };
            let body: Vec<String> = (panel.y..panel.bottom() - 1).map(row).collect();
            assert_eq!(
                words(&body.join(" ")),
                words(&caption),
                "{when}: the caption is cut: {body:#?}"
            );
            let keys = row(panel.bottom() - 1);
            assert!(
                keys.contains("Enter next \u{b7} Esc leave") && keys.contains(&progress),
                "{when}: the keys row lost its hint: {keys:?}"
            );
            assert!(body.len() <= 3, "{when}: {} caption rows", body.len());
            // The panel and how its first cell is drawn, to tell a lit
            // caption from one a picker's backdrop dimmed.
            (panel, buf[(panel.x, panel.y)].style())
        };

        let mut steps = 0;
        let mut saw_picker = false;
        let mut saw_platform_modifier = false;
        while app.tour.is_some() && app.workspace_load.is_none() && steps < 20 {
            let action = app
                .tour
                .as_ref()
                .unwrap()
                .tour
                .current()
                .unwrap()
                .action
                .clone();
            check(&mut app, &format!("{action:?}"));
            if matches!(action, crate::tour::TourAction::Palette(_)) {
                // The caption's look before the picker: its backdrop must
                // not dim it.
                let (_, lit) = check(&mut app, "before the theme picker");
                // Enter runs the typed command: the theme picker, a list
                // picker over the middle of the frame (#1036).
                app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
                    .unwrap();
                assert!(theme_picker_up(&app), "the theme picker opened");
                let (panel, style) = check(&mut app, "the theme picker");
                let picker = app.list_picker.as_ref().unwrap().last_rect;
                assert!(
                    !panel.intersects(picker),
                    "the picker {picker:?} covers the caption {panel:?}"
                );
                assert_eq!(style, lit, "the picker's backdrop dims the caption");
                saw_picker = true;
            }
            app.close_all_modals_for_test();
            if steps == 1 {
                let screen = draw_screen(&mut app, 200, 50);
                let (want, not) = if cfg!(target_os = "macos") {
                    ("Cmd+P finds", "Ctrl+P finds")
                } else {
                    ("Ctrl+P finds", "Cmd+P finds")
                };
                assert!(
                    screen.contains(want) && !screen.contains(not),
                    "the Quick Open caption names {want:?}:\n{screen}"
                );
                saw_platform_modifier = true;
            }
            app.advance_tour();
            steps += 1;
        }
        app.settle_workspace_load();
        assert!(app.tour.is_none(), "the tour ends");
        assert_eq!(steps, 8, "every built-in step was checked");
        assert!(saw_picker, "the theme picker step was checked");
        assert!(saw_platform_modifier, "the Quick Open modifier was checked");
        assert_eq!(app.workspace_root(), tmp.path());
        assert!(!scratch.exists());
        assert!(app.tour_caption_panel(Rect::new(0, 0, 80, 24)).is_none());
    });
}

fn start_foreground_stdin_app(term: &mut crate::widgets::terminal::PtyTerminal) {
    // Runs a foreground Python process that prints APP-READY (plus a decoy
    // error reference naming an existing sample file other than app.py) and
    // echoes any stdin line prefixed with APP-GOT:. Adjacent Python string
    // literals keep the echoed command line from matching the output markers.
    term.write_input(
        b"python3 -u -c 'import sys; print(\"APP-\" \"READY\", flush=True); print(\"File \\\"web/index\" \".html\\\", line 1\", flush=True); [print(\"APP-\" \"GOT:\" + l.strip(), flush=True) for l in sys.stdin]'\n",
    );
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "foreground stdin app to print APP-READY",
        || {
            let (lines, _) = term.grid_lines();
            lines
                .iter()
                .any(|l| l.contains("APP-READY") && !l.contains("python3"))
        },
    );
    let mut fg = None;
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "kernel to report foreign foreground group for the stdin app",
        || {
            fg = term.foreground_resolved_for_test();
            fg == Some(false)
        },
    );
    assert_eq!(fg, Some(false));
}

fn advance_tour_to(app: &mut App, want: impl Fn(&crate::tour::TourAction) -> bool) {
    for _ in 0..20 {
        if app
            .tour
            .as_ref()
            .and_then(|r| r.tour.current())
            .is_some_and(|s| want(&s.action))
        {
            return;
        }
        app.close_all_modals_for_test();
        app.advance_tour();
    }
    panic!("tour never reached the requested step");
}

/// The tour opens a dedicated terminal when the user's active pane runs a
/// foreground app, refuses to write into a tour terminal that later becomes
/// busy (spawning a fresh second tour pane), reads `JumpToError` from its own
/// pane rather than the user's decoy error, and closes every tour pane on
/// finish without parking them in undo-close.
#[test]
fn tour_isolates_busy_user_and_tour_terminals_and_cleans_up_all_panes() {
    let _guard = relay_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let home = tempfile::tempdir().unwrap();
    with_relay_home(home.path(), || {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        let _settings = own_settings(&mut app);
        app.show_terminal = true;
        let user_uid = app.terminals[0].uid();
        start_foreground_stdin_app(&mut app.terminals[0]);

        app.start_demo();
        app.settle_workspace_load();
        let scratch = app.workspace_root().to_path_buf();
        let canonical_scratch = scratch.canonicalize().unwrap_or_else(|_| scratch.clone());

        advance_tour_to(&mut app, |a| matches!(a, crate::tour::TourAction::Terminal));
        assert_eq!(
            app.terminals.len(),
            2,
            "the tour must open a new terminal instead of reusing the busy app pane"
        );
        let tour_uid_1 = app.terminal().uid();
        assert_ne!(tour_uid_1, user_uid);
        if crate::proc::info::cwd_is_observable() {
            assert_eq!(
                app.terminal().kernel_shell_cwd(),
                Some(canonical_scratch),
                "the tour terminal must start in the sample workspace"
            );
        }

        // User starts a foreground app inside the tour's own terminal before Run.
        let tour_idx_1 = app
            .terminals
            .iter()
            .position(|t| t.uid() == tour_uid_1)
            .unwrap();
        start_foreground_stdin_app(&mut app.terminals[tour_idx_1]);

        advance_tour_to(&mut app, |a| matches!(a, crate::tour::TourAction::Run(_)));
        let tour_uid_2 = app.terminal().uid();
        assert_ne!(
            tour_uid_2, tour_uid_1,
            "Run must refuse the busy tour terminal and open a fresh one"
        );
        assert_ne!(tour_uid_2, user_uid);
        let tour_idx_2 = app
            .terminals
            .iter()
            .position(|t| t.uid() == tour_uid_2)
            .unwrap();
        crate::test_budget::await_spawned(
            crate::test_budget::tests::SHELL_PAINT_BASE,
            "py_compile error to appear in the second tour terminal",
            || {
                let (lines, _) = app.terminals[tour_idx_2].grid_lines();
                lines.iter().any(|l| l.contains("SyntaxError"))
            },
        );
        for (label, uid) in [("user", user_uid), ("busy tour", tour_uid_1)] {
            let idx = app.terminals.iter().position(|t| t.uid() == uid).unwrap();
            let (lines, _) = app.terminals[idx].grid_lines();
            assert!(
                !lines.iter().any(|l| l.contains("APP-GOT:")),
                "no tour command bytes may reach the {label} pane:\n{}",
                lines.join("\n")
            );
        }

        // Switching back to the user pane (with its decoy error) still jumps
        // to the tour terminal's app.py error.
        let user_idx = app
            .terminals
            .iter()
            .position(|t| t.uid() == user_uid)
            .unwrap();
        app.open_at(&scratch.join("README.md"), 0, 0).unwrap();
        app.active_terminal = user_idx;
        advance_tour_to(&mut app, |a| {
            matches!(a, crate::tour::TourAction::JumpToError)
        });
        assert_eq!(
            app.editor.path.as_deref(),
            Some(scratch.join("app.py").as_path()),
            "JumpToError must open the sample's app.py, not the user pane's decoy error"
        );

        app.finish_tour();
        app.settle_workspace_load();
        assert_eq!(
            app.terminals.len(),
            1,
            "both tour terminals must be closed when the tour ends"
        );
        assert_eq!(app.terminals[0].uid(), user_uid);
        assert_eq!(app.active_terminal, 0);
        assert!(app.show_terminal, "panel visibility is restored");
        assert!(
            app.closed_terminals
                .iter()
                .all(|p| p.term.uid() != tour_uid_1 && p.term.uid() != tour_uid_2),
            "neither tour terminal is left in undo-close"
        );
        let (user_lines_after, _) = app.terminals[0].grid_lines();
        assert!(
            !user_lines_after.iter().any(|l| l.contains("APP-GOT:")),
            "still no tour bytes in the user's app:\n{}",
            user_lines_after.join("\n")
        );
        assert_eq!(app.workspace_root(), tmp.path());
        assert!(!scratch.exists());
    });
}

/// The tour opens a dedicated terminal, reuses it on `Run`, switches to the
/// TERMINAL tab, leaves an idle user shell and its cwd untouched, and
/// restores the prior bottom panel tab on finish.
#[test]
fn tour_uses_dedicated_terminal_and_leaves_idle_user_shell_untouched() {
    let _guard = relay_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let home = tempfile::tempdir().unwrap();
    with_relay_home(home.path(), || {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        let _settings = own_settings(&mut app);
        app.show_terminal = true;
        app.bottom_panel_tab = BottomPanelTab::Problems;
        let user_uid = app.terminals[0].uid();
        app.terminals[0].write_input(b"echo USER''-SHELL-OK\n");
        crate::test_budget::await_spawned(
            crate::test_budget::tests::SHELL_PAINT_BASE,
            "user shell to finish echo and return to its prompt",
            || {
                let (lines, _) = app.terminals[0].grid_lines();
                lines
                    .iter()
                    .any(|l| l.contains("USER-SHELL-OK") && !l.contains("echo"))
                    && app.terminals[0].foreground_resolved_for_test() == Some(true)
            },
        );
        let user_cwd_before = app.terminals[0].kernel_shell_cwd();

        app.start_demo();
        app.settle_workspace_load();
        let scratch = app.workspace_root().to_path_buf();

        advance_tour_to(&mut app, |a| matches!(a, crate::tour::TourAction::Terminal));
        assert_eq!(app.terminals.len(), 2, "dedicated tour terminal opened");
        let tour_uid = app.terminal().uid();
        assert_ne!(tour_uid, user_uid);
        assert_eq!(
            app.bottom_panel_tab,
            BottomPanelTab::Terminal,
            "tour reveals the TERMINAL tab"
        );

        advance_tour_to(&mut app, |a| matches!(a, crate::tour::TourAction::Run(_)));
        assert_eq!(
            app.terminal().uid(),
            tour_uid,
            "the Run step reuses the idle tour terminal"
        );
        let tour_idx = app
            .terminals
            .iter()
            .position(|t| t.uid() == tour_uid)
            .unwrap();
        crate::test_budget::await_spawned(
            crate::test_budget::tests::SHELL_PAINT_BASE,
            "py_compile error to appear in the tour terminal",
            || {
                let (lines, _) = app.terminals[tour_idx].grid_lines();
                lines.iter().any(|l| l.contains("SyntaxError"))
            },
        );

        let user_idx = app
            .terminals
            .iter()
            .position(|t| t.uid() == user_uid)
            .unwrap();
        let (user_lines, _) = app.terminals[user_idx].grid_lines();
        assert!(
            !user_lines.iter().any(|l| l.contains("py_compile")),
            "tour command must not run in the user's shell:\n{}",
            user_lines.join("\n")
        );
        if crate::proc::info::cwd_is_observable() {
            assert_eq!(
                app.terminals[user_idx].kernel_shell_cwd(),
                user_cwd_before,
                "the tour must not cd the user's shell into the scratch directory"
            );
        }

        app.finish_tour();
        app.settle_workspace_load();
        assert_eq!(app.terminals.len(), 1);
        assert_eq!(app.terminals[0].uid(), user_uid);
        assert_eq!(app.active_terminal, 0);
        assert!(app.show_terminal);
        assert_eq!(
            app.bottom_panel_tab,
            BottomPanelTab::Problems,
            "previous bottom panel tab is restored"
        );
        assert!(!scratch.exists());
    });
}

/// Negative: a hidden terminal running a launched program (`new_running`) is
/// never replaced as a disposable startup shell and receives no tour input.
#[test]
fn tour_does_not_replace_hidden_terminal_running_a_program() {
    let _guard = relay_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let home = tempfile::tempdir().unwrap();
    with_relay_home(home.path(), || {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        let _settings = own_settings(&mut app);
        app.show_terminal = false;
        let args = [
            String::from("-u"),
            String::from("-c"),
            String::from(
                "import sys; print('APP-' 'READY', flush=True); [print('APP-' 'GOT:' + l.strip(), flush=True) for l in sys.stdin]",
            ),
        ];
        app.terminals[0] =
            crate::widgets::terminal::PtyTerminal::new_running("python3", &args, tmp.path())
                .unwrap();
        let user_uid = app.terminals[0].uid();
        crate::test_budget::await_spawned(
            crate::test_budget::tests::SHELL_PAINT_BASE,
            "hidden new_running app to print APP-READY",
            || {
                let (lines, _) = app.terminals[0].grid_lines();
                lines.iter().any(|l| l.contains("APP-READY"))
            },
        );

        app.start_demo();
        app.settle_workspace_load();
        advance_tour_to(&mut app, |a| matches!(a, crate::tour::TourAction::Run(_)));
        assert_eq!(
            app.terminals.len(),
            2,
            "hidden run pane must be kept alongside the new tour terminal"
        );
        let tour_uid = app.terminal().uid();
        assert_ne!(tour_uid, user_uid);

        let tour_idx = app
            .terminals
            .iter()
            .position(|t| t.uid() == tour_uid)
            .unwrap();
        crate::test_budget::await_spawned(
            crate::test_budget::tests::SHELL_PAINT_BASE,
            "py_compile error to appear in the tour terminal",
            || {
                let (lines, _) = app.terminals[tour_idx].grid_lines();
                lines.iter().any(|l| l.contains("SyntaxError"))
            },
        );

        let user_idx = app
            .terminals
            .iter()
            .position(|t| t.uid() == user_uid)
            .unwrap();
        let (user_lines, _) = app.terminals[user_idx].grid_lines();
        assert!(
            !user_lines.iter().any(|l| l.contains("APP-GOT:")),
            "hidden run pane must receive no tour input:\n{}",
            user_lines.join("\n")
        );

        app.finish_tour();
        app.settle_workspace_load();
        assert_eq!(app.terminals.len(), 1);
        assert_eq!(app.terminals[0].uid(), user_uid);
        assert!(!app.show_terminal, "hidden terminal panel stays hidden");
        assert!(
            app.focus != Pane::Terminal,
            "focus must leave the hidden terminal"
        );
    });
}

/// #3302: a row under the Start list says that the terminal may take a
/// shortcut first, and opens the keyboard help, which says what to do. It is
/// the first to go where the page is short.
#[test]
fn the_welcome_page_says_why_a_shortcut_may_not_work() {
    use crate::app::welcome::StartAction;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.theme = crate::theme::Theme::LOCH;
    let screen = draw_screen(&mut app, 160, 60);
    assert!(
        screen.contains("Your terminal may take a shortcut first. Press F1"),
        "{screen}"
    );
    let note = |app: &App| {
        app.welcome
            .start_rows()
            .iter()
            .find(|(_, a)| *a == StartAction::Shortcuts)
            .map(|(r, _)| *r)
    };
    let row = note(&app).expect("the note is a row");
    left_click(&mut app, row.x + 2, row.y);
    assert!(app.shortcuts_modal.is_some(), "a click opens the help");
    let screen = draw_screen(&mut app, 160, 60);
    assert!(screen.contains("croft setup-ghostty"), "{screen}");
    app.close_all_modals_for_test();

    // The rows a height leaves the list, and whether the note is with it.
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 60)).unwrap();
    let mut at = |h: u16| {
        term.draw(|f| app.render_welcome(f, Rect::new(0, 0, 120, h)))
            .unwrap();
        (app.welcome.start_rows().len(), note(&app).is_some())
    };
    let first = (1..60).find(|&h| at(h).0 > 0).unwrap();
    assert!(
        !at(first).1,
        "a page with no row to spare keeps the list alone"
    );
    assert!(at(59).1);
    // croft's own window takes no shortcut first.
    app.welcome.in_a_terminal = false;
    let screen = draw_screen(&mut app, 160, 60);
    assert!(!screen.contains("Press F1 for what to do"), "{screen}");
}

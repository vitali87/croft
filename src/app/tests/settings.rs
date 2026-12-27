//! Settings, configuration files, themes, colours and locale.

use super::*;

// --- Themes, gradient borders, chrome & host terminal colours -------------

/// Gradient boxes skip off-buffer rects without panicking, paint rounded
/// corners with `GRAD_TL`/`GRAD_TR` colours, and render in both light and heavy
/// edge weights (#470).
#[test]
fn gradient_box_bounds_corners_colours_and_weights() {
    use ratatui::buffer::Buffer;

    let buf_area = Rect {
        x: 0,
        y: 0,
        width: 80,
        height: 25,
    };
    let mut buf = Buffer::empty(buf_area);
    let oversized = Rect {
        x: 0,
        y: 0,
        width: 80,
        height: 60,
    };
    paint_gradient_box(&mut buf, oversized);
    paint_gradient_box(&mut buf, buf_area);
    assert_eq!(buf[(0, 0)].symbol(), "\u{256d}");

    let area = Rect {
        x: 0,
        y: 0,
        width: 8,
        height: 4,
    };
    let sym = |b: &Buffer, x: u16, y: u16| b[(x, y)].symbol().to_string();
    let mut light = Buffer::empty(area);
    paint_gradient_box(&mut light, area);
    let mut heavy = Buffer::empty(area);
    crate::gradient::paint_gradient_box_heavy(&mut heavy, area);

    assert_eq!(light[(0, 0)].symbol(), "\u{256d}", "top-left rounded");
    assert_eq!(light[(7, 0)].symbol(), "\u{256e}", "top-right rounded");
    assert_eq!(light[(0, 3)].symbol(), "\u{2570}", "bottom-left rounded");
    assert_eq!(light[(7, 3)].symbol(), "\u{256f}", "bottom-right rounded");
    assert_eq!(light[(0, 0)].fg, rgb_color(GRAD_TL));
    assert_eq!(light[(7, 0)].fg, rgb_color(GRAD_TR));

    for (x, y, what) in [(3u16, 0u16, "top"), (3, 3, "bottom")] {
        assert_eq!(sym(&light, x, y), "\u{2500}", "light {what} edge");
        assert_eq!(sym(&heavy, x, y), "\u{2501}", "heavy {what} edge");
    }
    for (x, y, what) in [(0u16, 1u16, "left"), (7, 1, "right")] {
        assert_eq!(sym(&light, x, y), "\u{2502}", "light {what} edge");
        assert_eq!(sym(&heavy, x, y), "\u{2503}", "heavy {what} edge");
    }
    for (x, y) in [(0, 0), (7, 0), (0, 3), (7, 3)] {
        assert_eq!(
            sym(&light, x, y),
            sym(&heavy, x, y),
            "corner ({x},{y}) shares the same arc in both weights"
        );
    }
}

/// Default theme is Croft Loch; switching themes arms an activity-image clear;
/// `popup_gradient` tracks Black vs Croft Dark; iTerm2 OSC-1337 sRGB and
/// portable OSC 10/11/110/111 host dynamic colour sequences follow the theme (#207).
#[test]
fn theme_switch_repaint_and_host_color_sequences() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    assert_eq!(
        app.theme,
        crate::theme::Theme::LOCH,
        "fresh install defaults to Croft Loch"
    );
    app.apply_theme(crate::theme::Theme::DARK_BLUE);
    assert_eq!(app.theme, crate::theme::Theme::DARK_BLUE);
    assert!(app.consume_activity_image_clear());
    assert!(!app.popup_gradient());
    app.theme = crate::theme::Theme::BLACK;
    assert!(app.popup_gradient());

    let seq = set_session_bg_srgb_seq(crate::theme::Theme::DARK_BLUE.editor_bg_rgb());
    assert_eq!(seq, "\x1b]1337;SetColors=bg=srgb:1e222e\x07");

    let light = crate::theme::Theme::from_id("light");
    let light_seq = super::host_colors_seq(light);
    assert!(
        light_seq.contains("\x1b]11;rgb:ff/ff/ff"),
        "light bg via OSC 11"
    );
    assert!(
        light_seq.contains("\x1b]10;rgb:3b/3b/3b"),
        "light fg via OSC 10"
    );
    let black_seq = super::host_colors_seq(crate::theme::Theme::BLACK);
    assert!(black_seq.contains("\x1b]11;rgb:00/00/00"));
    assert!(
        String::from_utf8_lossy(super::TERMINAL_RESTORE_SEQ).contains("\x1b]110\x07\x1b]111\x07"),
        "panic/exit restore must reset the host's own colors"
    );
}

/// Render once and return the terminal pane's `+` add-button rect.
fn terminal_header_probe(app: &mut App) -> Rect {
    draw(app, 140, 50);
    let area = app.terminal().last_area;
    assert!(
        area.width > 20 && area.height > 2,
        "terminal pane must render"
    );
    app.panel_hits.add_buttons[0]
}

/// Black theme paints chipless brand headers, near-black status bar, teal
/// active tabs/action buttons/terminal icons (lifting to teal pill on hover),
/// gradient context menus, and zero legacy navy or button-blue cells.
#[test]
fn black_theme_chrome_menus_buttons_and_no_legacy_blue() {
    use crate::gradient::{
        GRAD_TL, INNER_ACCENT, PANEL_TITLE_FG, POPUP_SEL_BG, PRIMARY_BTN_BG, rgb_color,
    };
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("probe.py");
    std::fs::write(&f, "alpha\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.apply_theme(crate::theme::Theme::BLACK);
    app.editor.open_pinned(&f).unwrap();

    let navy = Color::Rgb(0x1e, 0x3a, 0x6e);
    let button_blue = Color::Rgb(0x09, 0x67, 0xb8);
    let near_black = Color::Rgb(0x18, 0x18, 0x18);

    // Every sidebar view paints zero legacy navy / VS Code button blue, plus
    // view-specific Black-theme chrome assertions.
    for view in [
        SidebarView::Explorer,
        SidebarView::Search,
        SidebarView::SourceControl,
        SidebarView::Remote,
        SidebarView::RunDebug,
    ] {
        app.sidebar_view = view;
        let buf = draw_buffer(&mut app, 140, 50);
        assert_eq!(count_bg(&buf, navy), 0, "navy leaked into {view:?}");
        assert_eq!(
            count_bg(&buf, button_blue),
            0,
            "button blue leaked into {view:?}"
        );
        match view {
            SidebarView::Explorer => {
                let last_y = buf.area.height - 1;
                assert!(
                    (0..buf.area.width).any(|x| buf[(x, last_y)].bg == near_black),
                    "status bar paints near-black seam under Black theme"
                );
                let tree = app.tree.last_area;
                assert_eq!(buf[(tree.x + 2, tree.y)].symbol(), "E");
                assert_eq!(buf[(tree.x + 2, tree.y)].fg, rgb_color(PANEL_TITLE_FG));
                assert!(
                    count_bg(&buf, rgb_color(POPUP_SEL_BG)) > 0,
                    "active tab wears muted teal fill"
                );
            }
            SidebarView::Remote => {
                let remote = app.remote.last_area;
                assert_eq!(buf[(remote.x + 2, remote.y)].symbol(), "R");
                assert_eq!(buf[(remote.x + 2, remote.y)].fg, rgb_color(PANEL_TITLE_FG));
                let add = app.remote.header_add_btn;
                assert!(add.width > 0);
                assert_eq!(buf[(add.x, add.y)].fg, rgb_color(PANEL_TITLE_FG));
            }
            SidebarView::SourceControl => {
                let init = app.source_control.last_init_repo_button_area;
                assert!(init.width > 0, "Initialize button renders outside a repo");
                assert_eq!(
                    buf[(init.x + init.width / 2, init.y + init.height / 2)].bg,
                    rgb_color(PRIMARY_BTN_BG)
                );
            }
            SidebarView::RunDebug => {
                let run = app.run_debug.last_button_area;
                assert!(run.width > 0, "Run and Debug button renders");
                assert_eq!(
                    buf[(run.x + run.width / 2, run.y + run.height / 2)].bg,
                    rgb_color(PRIMARY_BTN_BG)
                );
            }
            _ => {}
        }
    }

    // Terminal header `+` button: idle teal icon, hover teal pill.
    let add = terminal_header_probe(&mut app);
    let plus = (add.x + 1, add.y);
    let buf = draw_buffer(&mut app, 140, 50);
    assert_eq!(buf[plus].symbol(), "+");
    assert_eq!(buf[plus].fg, rgb_color(INNER_ACCENT));
    assert_ne!(buf[plus].bg, navy);

    app.handle_mouse(crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::Moved,
        column: plus.0,
        row: plus.1,
        modifiers: KeyModifiers::NONE,
    });
    let buf = draw_buffer(&mut app, 140, 50);
    assert_eq!(buf[plus].bg, rgb_color(POPUP_SEL_BG));
    assert_eq!(buf[plus].fg, Color::White);

    // Context menu wears gradient border and muted dark-teal selection.
    app.context_menu = Some(ContextMenu::flat(
        (10, 10),
        vec![
            (
                String::from("New File"),
                MenuAction::Create(CreateKind::File),
            ),
            (
                String::from("New Folder"),
                MenuAction::Create(CreateKind::Folder),
            ),
        ],
        tmp.path().to_path_buf(),
    ));
    let buf = draw_buffer(&mut app, 140, 50);
    assert_eq!(buf[(10, 10)].fg, rgb_color(GRAD_TL));
    assert_eq!(buf[(11, 11)].bg, rgb_color(POPUP_SEL_BG));
}

/// Croft Loch draws a context menu as a raised card: the selected row is
/// the band with the accent bar on the card's edge, a separator runs from
/// rim to rim, and a shortcut is keycaps the panel is widened to hold.
#[test]
fn croft_loch_context_menu_is_a_card_with_keycaps_and_a_selected_bar() {
    use crate::widgets::surface;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.theme = crate::theme::Theme::from_id("loch");
    let t = crate::theme::tones(app.theme).unwrap();
    let mut menu = ContextMenu::flat(
        (10, 10),
        vec![
            (
                String::from("New File"),
                MenuAction::Create(CreateKind::File),
            ),
            (
                String::from("New Folder"),
                MenuAction::Create(CreateKind::Folder),
            ),
        ],
        tmp.path().to_path_buf(),
    );
    menu.items.insert(1, MenuEntry::Separator);
    app.context_menu = Some(menu);
    let buf = draw_buffer(&mut app, 140, 50);
    let r = app.menu_rect().unwrap();
    assert_eq!(buf[(r.x, r.y + 1)].symbol(), surface::ROW_BAR);
    assert_eq!(buf[(r.x, r.y + 1)].fg, t.accent());
    assert_eq!(buf[(r.x + 2, r.y + 1)].bg, t.band());
    for x in r.x..r.right() {
        assert_eq!(buf[(x, r.y + 2)].symbol(), "\u{2500}", "({x}) on the rule");
    }
    let hint = menu_hint(&MenuAction::Create(CreateKind::Folder), &app.keymap).unwrap();
    let caps: u16 = surface::keycap_spans(&hint, t, t.raised(), false)
        .iter()
        .map(|s| s.width() as u16)
        .sum();
    assert!(r.width >= "New Folder".len() as u16 + caps + 4, "{r:?}");
    let cap_bg = t.keycap_on(t.raised());
    assert!((r.x..r.right()).any(|x| buf[(x, r.y + 3)].bg == cap_bg));
    assert_eq!(
        buf[(r.right() - 1, r.y + 3)].symbol(),
        "\u{2595}",
        "rim kept"
    );
}

/// Croft Loch chrome: sidebar titles are strong (never bold) only when focused,
/// Explorer sections are separated by hairlines with muted chevrons, sidebar
/// and terminal buttons rest muted and lift on hover, and no legacy blue leaks.
#[test]
fn croft_loch_chrome_titles_hairlines_and_muted_buttons() {
    let t = crate::theme::tones(crate::theme::Theme::LOCH).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("a.py"), "x = 1\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&tmp.path().join("a.py")).unwrap();
    if !app.explorer_views.is_visible(ExplorerView::Outline) {
        app.toggle_explorer_view(ExplorerView::Outline);
    }

    // Focused EXPLORER title + hairline + Outline chevron.
    let buf = draw_buffer(&mut app, 140, 50);
    let tree = app.tree.last_area;
    let outline = app.outline.last_area;
    let e = (tree.x + 2, tree.y);
    assert_eq!(buf[e].symbol(), "E");
    assert_eq!(buf[e].fg, t.strong(), "focused view's title");
    assert!(!buf[e].modifier.contains(Modifier::BOLD));
    assert_eq!(buf[(tree.x + 10, tree.y)].symbol(), " ", "breathing room");
    assert_eq!(buf[(tree.x + 11, tree.y)].symbol(), "\u{2594}", "the lip");
    assert_eq!(outline.y, tree.bottom(), "outline follows tree");
    let seam = (tree.x + 3, tree.bottom() - 1);
    assert_eq!(buf[seam].symbol(), "\u{2581}", "hairline under tree");
    assert_eq!(buf[seam].fg, t.hairline());
    let chevron = (outline.x + 1, outline.y);
    assert_eq!(
        buf[chevron].symbol(),
        crate::widgets::surface::CHEVRON_FOLDED.to_string()
    );
    assert_eq!(buf[chevron].fg, t.muted());

    // Unfocused title recedes to muted.
    app.focus_pane(Pane::Editor);
    let buf = draw_buffer(&mut app, 140, 50);
    assert_eq!(buf[e].fg, t.muted(), "unfocused view's title recedes");

    // Remote header button rests muted (not bold), and no legacy blue across views.
    let navy = Color::Rgb(0x1e, 0x3a, 0x6e);
    let button_blue = Color::Rgb(0x09, 0x67, 0xb8);
    for view in [
        SidebarView::Explorer,
        SidebarView::Search,
        SidebarView::SourceControl,
        SidebarView::Remote,
        SidebarView::RunDebug,
    ] {
        app.sidebar_view = view;
        let buf = draw_buffer(&mut app, 140, 50);
        assert_eq!(count_bg(&buf, navy), 0, "navy in {view:?}");
        assert_eq!(count_bg(&buf, button_blue), 0, "button blue in {view:?}");
        if view == SidebarView::Remote {
            let add = app.remote.header_add_btn;
            assert!(add.width > 0);
            assert_eq!(buf[(add.x, add.y)].fg, t.muted());
            assert!(!buf[(add.x, add.y)].modifier.contains(Modifier::BOLD));
        }
    }

    // Terminal `+` button: muted idle, strong on faint hover chip when hovered.
    let add = terminal_header_probe(&mut app);
    let plus = (add.x + 1, add.y);
    let buf = draw_buffer(&mut app, 140, 50);
    assert_eq!(buf[plus].fg, t.muted(), "idle: muted, not accent");
    app.handle_mouse(crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::Moved,
        column: plus.0,
        row: plus.1,
        modifiers: KeyModifiers::NONE,
    });
    let buf = draw_buffer(&mut app, 140, 50);
    assert_eq!(buf[plus].fg, t.strong(), "hover lifts the icon");
    assert_eq!(buf[plus].bg, t.hover_on(t.chrome), "onto a faint chip");
}

/// Croft Dark (`DARK_BLUE`) keeps its legacy navy sidebar/tab/terminal chips
/// and VS Code blue Run and Debug primary button.
#[test]
fn dark_blue_theme_keeps_legacy_blue_chrome_and_terminal_buttons() {
    let tmp = tempfile::tempdir().unwrap();
    // Runnable file so Run and Debug renders its primary button (#2943).
    let f = tmp.path().join("probe.py");
    std::fs::write(&f, "alpha\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.theme = crate::theme::Theme::DARK_BLUE;
    app.sync_focus_flags();
    app.editor.open_pinned(&f).unwrap();

    let add = terminal_header_probe(&mut app);
    let buf = draw_buffer(&mut app, 140, 50);
    let navy = Color::Rgb(0x1e, 0x3a, 0x6e);
    let tree = app.tree.last_area;
    assert_eq!(buf[(tree.x + 2, tree.y)].bg, navy, "EXPLORER chip is navy");
    assert!(count_bg(&buf, navy) > 0, "active tab is navy");
    assert_eq!(buf[(add.x + 1, add.y)].bg, navy, "terminal + keeps navy");

    app.sidebar_view = SidebarView::RunDebug;
    let buf = draw_buffer(&mut app, 140, 50);
    let run = app.run_debug.last_button_area;
    assert_eq!(
        buf[(run.x + run.width / 2, run.y + run.height / 2)].bg,
        Color::Rgb(0x09, 0x67, 0xb8),
        "Run and Debug button stays VS Code blue under Croft Dark"
    );
}

// --- Opening config files & templates (#1617) -----------------------------

/// #1617: opening a config file preserves unsaved edits in the active tab,
/// seeds a fresh `config.json` with `{}` (no defaults baked in), leaves an
/// existing config untouched, and gitignores workspace-local config before opening.
#[test]
fn opening_config_files_seeds_preserves_existing_unsaved_and_gitignores_local() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.txt");
    std::fs::write(&a, "saved\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&a).unwrap();
    app.editor.lines = vec![String::from("unsaved")];
    app.editor.dirty = true;

    let layer = tmp.path().join(".croft").join("config.json");
    std::fs::create_dir_all(layer.parent().unwrap()).unwrap();
    app.open_config_file_in_editor(layer.clone(), ConfigFileSeed::SettingsLayer);
    assert_eq!(app.editor.path.as_deref(), Some(layer.as_path()));
    let kept = app
        .editor
        .editors
        .iter()
        .find(|e| e.path.as_deref() == Some(a.as_path()))
        .expect("a.txt still has its tab");
    assert!(kept.dirty);
    assert_eq!(kept.lines, [String::from("unsaved")]);

    let fresh = tmp.path().join("user").join("config.json");
    app.open_config_file_in_editor(fresh.clone(), ConfigFileSeed::Settings);
    assert_eq!(app.editor.path.as_deref(), Some(fresh.as_path()));
    let written = std::fs::read_to_string(&fresh).unwrap();
    let doc: serde_json::Value =
        serde_json::from_str(&crate::jsonc::strip_jsonc(&written)).unwrap();
    assert_eq!(doc, serde_json::json!({}), "{written}");
    assert!(written.contains("docs/SETTINGS.md"), "{written}");
    assert_eq!(
        crate::prefs::Prefs::load(&fresh).unwrap(),
        crate::prefs::Prefs::default()
    );

    let existing = tmp.path().join("existing.json");
    std::fs::write(&existing, "{ \"vim_mode\": true }\n").unwrap();
    app.open_config_file_in_editor(existing.clone(), ConfigFileSeed::Settings);
    assert_eq!(app.editor.path.as_deref(), Some(existing.as_path()));
    assert_eq!(
        std::fs::read_to_string(&existing).unwrap(),
        "{ \"vim_mode\": true }\n"
    );

    app.open_workspace_settings(true);
    let gi = std::fs::read_to_string(tmp.path().join(".croft/.gitignore")).unwrap();
    assert!(gi.contains("config.local.json"), "{gi}");
    let local = crate::config_layers::workspace_local_config_path(tmp.path());
    assert_eq!(app.editor.path.as_deref(), Some(local.as_path()));
    let seeded = std::fs::read_to_string(&local).unwrap();
    assert!(seeded.contains("settings overlay"), "{seeded}");
}

// --- Activity bar settings gear & sponsor heart (#1842, #1940) ------------

/// #1842 & #1940: Settings gear anchors at the bottom matching the top view
/// inset with Sponsor heart directly above it; on short bars the heart drops
/// before the gear and the gear clears whichever last view icon is shown.
#[test]
fn activity_bar_gear_and_sponsor_heart_layout_and_short_bar_visibility() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.overlays.activity.set_images(dummy_activity_images());
    draw(&mut app, 120, 40);

    let explorer = app.sidebar_areas.activity_icons[ActivityIcon::Explorer];
    let run_debug = app.sidebar_areas.activity_icons[ActivityIcon::RunDebug];
    let heart = app.sidebar_areas.activity_icons[ActivityIcon::Sponsor];
    let gear = app.sidebar_areas.activity_icons[ActivityIcon::Settings];
    assert!(gear.width > 0 && heart.width > 0);
    assert!(gear.y > run_debug.y);
    assert_eq!(app.pending_activity_image_overlays().len(), 12);
    let bar_bottom = app.last_frame_area.height - 2;
    let top_inset = explorer.y - app.last_frame_area.y;
    let bottom_inset = bar_bottom - (gear.y + gear.height - 1);
    assert_eq!(bottom_inset, top_inset);
    assert_eq!((heart.x, heart.width), (gear.x, gear.width));
    assert_eq!(heart.y + heart.height, gear.y, "no gap above the gear");
    assert_eq!(app.ui_tooltip_at(heart.x, heart.y), Some("Sponsor croft"));

    let bar = |height| Rect::new(0, 0, 3, height);
    let shortest = |codeql| {
        (1..80)
            .find(|&h| activity_settings_block(bar(h), codeql).width > 0)
            .expect("the gear fits on some bar")
    };
    assert_eq!(
        shortest(true) - shortest(false),
        activity_view_y(bar(80), ActivityIcon::CodeQL.slot().unwrap())
            - activity_view_y(bar(80), ActivityIcon::Testing.slot().unwrap()),
        "one icon slot less without CodeQL"
    );
    for codeql in [false, true] {
        let s = shortest(codeql);
        assert_eq!(activity_sponsor_block(bar(s), codeql).width, 0);
        let taller = s + ACTIVITY_ICON_HEIGHT - 1;
        assert_eq!(activity_sponsor_block(bar(taller), codeql).width, 0);
        assert!(activity_sponsor_block(bar(taller + 1), codeql).width > 0);
    }
}

/// #1940: clicking the Sponsor heart (or running its palette command) opens
/// the Sponsors URL without opening a menu or hiding the sidebar; clicking the
/// Settings gear opens Color Theme / Customize Layout and then the theme picker.
#[test]
fn clicking_gear_and_sponsor_heart_actions_and_palette_command() {
    use crate::widgets::command_palette::Command;
    assert_eq!(
        Command::from_id("help_sponsor_croft"),
        Some(Command::SponsorCroft)
    );
    assert_eq!(Command::SponsorCroft.title(), "Help: Sponsor croft");

    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.overlays.activity.set_images(dummy_activity_images());
    draw(&mut app, 120, 40);

    let view = app.sidebar_view;
    let heart = app.sidebar_areas.activity_icons[ActivityIcon::Sponsor];
    left_click(&mut app, heart.x, heart.y);
    assert_eq!(app.status, "Open https://github.com/sponsors/vitali87");
    assert!(app.context_menu.is_none());
    assert_eq!(app.sidebar_view, view);
    assert!(app.show_tree);

    app.status.clear();
    app.run_command(Command::SponsorCroft);
    assert_eq!(app.status, "Open https://github.com/sponsors/vitali87");

    let gear = app.sidebar_areas.activity_icons[ActivityIcon::Settings];
    left_click(&mut app, gear.x, gear.y);
    let menu = app.context_menu.as_ref().expect("gear opens a menu");
    assert!(matches!(
        menu.items.as_slice(),
        [
            MenuEntry::Item {
                action: MenuAction::OpenThemePicker,
                ..
            },
            MenuEntry::Item {
                action: MenuAction::OpenCustomizeLayout,
                ..
            }
        ]
    ));
    // Selecting Color Theme replaces the gear menu with the searchable theme
    // picker (#1036).
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(app.context_menu.is_none(), "gear menu closes");
    let picker = app.list_picker.as_ref().expect("theme picker opens");
    assert_eq!(
        picker.purpose,
        crate::widgets::list_picker::ListPurpose::ColorTheme
    );
    assert_eq!(picker.rows.len(), crate::theme::Theme::all().len());
    assert!(
        picker
            .rows
            .iter()
            .all(|r| crate::theme::Theme::all().iter().any(|t| t.id() == r.id)),
        "every picker row maps to a registered theme"
    );
}

/// #1036: the Color Theme picker groups themes into Dark / Light / High
/// Contrast, filters as you type, live-previews the highlighted theme on
/// navigation, restores the original on Esc / click outside / focus loss, and
/// keeps the new theme only on Enter or clicking a row (never a header).
#[test]
fn theme_picker_previews_filters_groups_and_reverts_on_cancel() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let original = app.theme;

    // Open and verify Dark / Light / High Contrast grouping.
    app.open_theme_picker();
    let picker = app.list_picker.as_ref().expect("theme picker open");
    assert_eq!(
        picker.purpose,
        crate::widgets::list_picker::ListPurpose::ColorTheme
    );
    assert!(picker.groups.contains(&"Dark"));
    assert!(picker.groups.contains(&"Light"));
    assert!(picker.groups.contains(&"High Contrast"));
    assert_eq!(
        picker.selected_row().map(|r| r.id.as_str()),
        Some(original.id()),
        "picker starts on the active theme"
    );

    // Arrow down live-previews the next theme immediately.
    app.handle_key(key(KeyCode::Down, KeyModifiers::NONE))
        .unwrap();
    let previewed_id = app
        .list_picker
        .as_ref()
        .unwrap()
        .selected_row()
        .unwrap()
        .id
        .clone();
    assert_eq!(app.theme.id(), previewed_id);
    assert_ne!(app.theme, original);

    // Esc restores the original theme and closes the picker.
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(app.list_picker.is_none());
    assert_eq!(app.theme, original, "Esc must restore the original theme");

    // Typing "monokai" filters the list and previews Monokai live; losing
    // window focus dismisses the picker and restores the original theme.
    app.open_theme_picker();
    for c in "monokai".chars() {
        app.handle_key(key(KeyCode::Char(c), KeyModifiers::NONE))
            .unwrap();
    }
    assert_eq!(app.list_picker.as_ref().unwrap().visible_count(), 1);
    assert_eq!(app.theme.id(), "monokai");
    assert!(app.on_window_focus_lost());
    assert!(app.list_picker.is_none());
    assert_eq!(
        app.theme, original,
        "losing window focus must restore the original theme"
    );

    // Clicking a group header does nothing; clicking outside restores original.
    app.open_theme_picker();
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let list_top = app.list_picker.as_ref().unwrap().last_list;
    // Row 0 of the grouped list is the "Dark" group header.
    assert_eq!(
        app.list_picker.as_ref().unwrap().row_index_at(list_top.y),
        None,
        "group header row must not be selectable"
    );
    app.handle_key(key(KeyCode::Down, KeyModifiers::NONE))
        .unwrap();
    assert_ne!(app.theme, original);
    app.handle_mouse(crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::Down(MouseButton::Left),
        column: 0,
        row: 0,
        modifiers: KeyModifiers::NONE,
    });
    assert!(app.list_picker.is_none());
    assert_eq!(
        app.theme, original,
        "clicking outside must restore the original theme"
    );

    // Filtering and pressing Enter commits the chosen theme.
    app.open_theme_picker();
    for c in "monokai".chars() {
        app.handle_key(key(KeyCode::Char(c), KeyModifiers::NONE))
            .unwrap();
    }
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(app.list_picker.is_none());
    assert_eq!(app.theme.id(), "monokai");
    assert!(app.theme_preview_origin.is_none());
}

// --- Translated chrome & locale catalog (#1583) ---------------------------

/// #1583: a German catalog for the frame's own titles, as a translator
/// would write it.
const CHROME_DE: &str = r#"{
    "EXPLORER": "ERKUNDER",
    "OUTLINE": "GLIEDERUNG",
    "TIMELINE": "ZEITACHSE",
    "SOURCE CONTROL": "QUELLCODEVERWALTUNG",
    "PROBLEMS": "PROBLEME",
    "OUTPUT": "AUSGABE",
    "TERMINAL": "KONSOLE",
    "Command Palette — Esc to close, ↑/↓ to navigate, Enter to run": "Befehlspalette — Esc schließt",
    "UNSAVED CHANGES": "NICHT GESPEICHERT",
    "This tab has unsaved changes:": "Dieser Tab ist nicht gespeichert:",
    "DISCARD CHANGES?": "ÄNDERUNGEN VERWERFEN?",
    "This will overwrite your local changes from HEAD.": "Lokale Änderungen werden überschrieben."
}"#;

/// Render `app` at 140x50 with `catalog` active and return the screen. On
/// Croft Black, so a focused pane's title keeps the padding the assertions
/// match on: Croft Loch's focus rule draws over it.
fn screen_with_catalog(app: &mut App, catalog: &str) -> String {
    app.apply_theme(crate::theme::Theme::BLACK);
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 50)).unwrap();
    crate::i18n::with_test_catalog(catalog, || term.draw(|f| app.render(f)).unwrap());
    screen_text(&term)
}

/// #1583: sidebar views, bottom panel tabs, Command Palette, and unsaved /
/// discard confirmation modals all render titles and text from the active catalog.
#[test]
fn chrome_titles_palette_and_prompts_come_from_the_catalog() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "a.py", "x = 1\n");
    for view in [ExplorerView::Outline, ExplorerView::Timeline] {
        if !app.explorer_views.is_visible(view) {
            app.toggle_explorer_view(view);
        }
    }
    let screen = screen_with_catalog(&mut app, CHROME_DE);
    for want in [
        " ERKUNDER ",
        "GLIEDERUNG",
        "ZEITACHSE",
        " PROBLEME ",
        " AUSGABE ",
        " KONSOLE ",
    ] {
        assert!(screen.contains(want), "{want:?} missing:\n{screen}");
    }
    for gone in [" EXPLORER ", " PROBLEMS ", " OUTPUT ", " TERMINAL "] {
        assert!(!screen.contains(gone), "{gone:?} still drawn:\n{screen}");
    }

    app.sidebar_view = SidebarView::SourceControl;
    let screen = screen_with_catalog(&mut app, CHROME_DE);
    assert!(screen.contains("QUELLCODEVERWALTUNG"), "{screen}");
    assert!(!screen.contains("SOURCE CONTROL"), "{screen}");

    app.open_command_palette();
    let screen = screen_with_catalog(&mut app, CHROME_DE);
    assert!(
        screen.contains(" Befehlspalette — Esc schließt "),
        "{screen}"
    );
    assert!(
        !screen.contains("Command Palette — Esc to close"),
        "{screen}"
    );
    app.command_palette = None;

    app.pending_unsaved = Some(UnsavedExit::CloseTab { idx: 0, path: None });
    let screen = screen_with_catalog(&mut app, CHROME_DE);
    assert!(screen.contains(" NICHT GESPEICHERT "), "{screen}");
    assert!(
        screen.contains("Dieser Tab ist nicht gespeichert:"),
        "{screen}"
    );
    assert!(!screen.contains("UNSAVED CHANGES"), "{screen}");
    app.pending_unsaved = None;

    app.pending_discard = Some(PendingDiscard {
        root: std::path::PathBuf::new(),
        rel_path: String::from("a.txt"),
        untracked: false,
        staged: false,
    });
    let screen = screen_with_catalog(&mut app, CHROME_DE);
    assert!(screen.contains(" ÄNDERUNGEN VERWERFEN? "), "{screen}");
    assert!(
        screen.contains("Lokale Änderungen werden überschrieben."),
        "{screen}"
    );
    assert!(!screen.contains("DISCARD CHANGES?"), "{screen}");
}

/// #1583: translated panel tabs size their click targets in display cells
/// (including CJK double-width labels), while entries absent from the catalog
/// stay English with their English click widths.
#[test]
fn translated_panel_tab_click_widths_and_english_fallback() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    screen_with_catalog(
        &mut app,
        r#"{"PROBLEMS": "問題", "OUTPUT": "AUSGABE-UND-PROTOKOLL"}"#,
    );
    let problems = app.panel_hits.problems_tab;
    let output = app.panel_hits.output_tab;
    assert_eq!(problems.width, 6, "' 問題 ' is six cells wide");
    assert_eq!(output.x, problems.x + problems.width + 1);
    assert_eq!(output.width, " AUSGABE-UND-PROTOKOLL ".len() as u16);
    left_click(&mut app, output.x + output.width - 2, output.y);
    assert_eq!(app.bottom_panel_tab, BottomPanelTab::Output);

    let screen = screen_with_catalog(&mut app, r#"{"Move Line Up": "Zeile nach oben"}"#);
    for want in [" EXPLORER ", " PROBLEMS ", " OUTPUT ", " TERMINAL "] {
        assert!(screen.contains(want), "{want:?} missing:\n{screen}");
    }
    assert_eq!(app.panel_hits.output_tab.width, " OUTPUT ".len() as u16);
}

// --- VS Code settings: excludes, per-language & line numbers --------------

/// #1479: the issue's repo. `.vscode/settings.json` hides `build`, meaning
/// the root's output folder; `scripts/build/release.py` is source.
fn app_excluding_vscode_build() -> (App, tempfile::TempDir) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for dir in [".vscode", "build", "scripts/build", "src"] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
    }
    std::fs::write(
        root.join(".vscode/settings.json"),
        r#"{ "files.exclude": { "build": true } }"#,
    )
    .unwrap();
    std::fs::write(root.join("build/out.js"), "release_step()\n").unwrap();
    std::fs::write(
        root.join("scripts/build/release.py"),
        "def release_step(): ...\n",
    )
    .unwrap();
    std::fs::write(root.join("src/main.py"), "release_step()\n").unwrap();
    let app = App::new(root.to_path_buf()).unwrap();
    (app, tmp)
}

/// #1479: a bare `.vscode/settings.json` `files.exclude` hides the root folder
/// while keeping identically named nested folders in Search, Explorer, and Go
/// to File.
#[test]
fn vscode_bare_exclude_keeps_nested_folders_in_search_explorer_and_file_finder() {
    let (mut app, t) = app_excluding_vscode_build();
    assert_eq!(
        search_hit_paths(&mut app, t.path(), "release_step"),
        [
            String::from("scripts/build/release.py"),
            String::from("src/main.py")
        ]
    );
    let release = t.path().join("scripts/build/release.py");
    assert!(app.tree.reveal_path(&release));
    let listed: Vec<_> = app.tree.nodes.iter().map(|n| n.path.clone()).collect();
    assert!(
        listed.contains(&t.path().join("scripts/build")),
        "{listed:?}"
    );
    assert!(!listed.contains(&t.path().join("build")), "{listed:?}");

    // Go to File skips `build` by default, so test bare exclude with `gen`.
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for dir in [".vscode", "gen", "scripts/gen"] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
    }
    std::fs::write(
        root.join(".vscode/settings.json"),
        r#"{ "files.exclude": { "gen": true } }"#,
    )
    .unwrap();
    std::fs::write(root.join("gen/out.py"), "\n").unwrap();
    std::fs::write(root.join("scripts/gen/release.py"), "\n").unwrap();
    let mut app = App::new(root.to_path_buf()).unwrap();
    app.open_file_finder();
    let rels: Vec<String> = app
        .file_finder
        .as_ref()
        .unwrap()
        .entries
        .iter()
        .map(|e| e.rel.clone())
        .collect();
    assert!(
        rels.contains(&String::from("scripts/gen/release.py")),
        "{rels:?}"
    );
    assert!(!rels.iter().any(|r| r.starts_with("gen/")), "{rels:?}");
}

/// #1440: per-language `.vscode/settings.json` overrides apply to getters, the
/// active editor on tab switch/render, and distinct VS Code language IDs that
/// share a grammar (`[javascriptreact]`, `[jsonc]`, `[scss]`).
#[test]
fn per_language_vscode_settings_apply_to_matching_tabs_and_shared_grammars() {
    use crate::widgets::editor::WhitespaceMode;
    let (tmp, mut app) = app_with_vscode_settings(
        r#"{
            "[python]": {
                "editor.formatOnType": true,
                "editor.autoClosingBrackets": "never",
                "editor.renderWhitespace": "all",
                "editor.inlayHints.enabled": "off"
            },
            "[javascriptreact]": { "editor.formatOnSave": true },
            "[jsonc]": { "editor.formatOnSave": true },
            "[scss]": { "editor.formatOnSave": true }
        }"#,
    );
    assert!(app.format_on_type_for("python"));
    assert!(!app.format_on_type_for("c"));
    assert!(!app.auto_close_pairs_for("python"));
    assert!(app.auto_close_pairs_for("c"));
    assert_eq!(app.whitespace_mode_for("python"), WhitespaceMode::All);
    assert_eq!(app.whitespace_mode_for("c"), app.whitespace_mode);
    assert!(!app.inlay_hints_enabled_for("python"));
    assert!(app.inlay_hints_enabled_for("c"));

    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    app.editor.open(&tmp.path().join("m.py")).unwrap();
    app.sync_blame();
    term.draw(|frame| app.render(frame)).unwrap();
    assert!(!app.editor.auto_close_pairs);
    assert_eq!(app.editor.whitespace_mode, WhitespaceMode::All);

    app.editor.open(&tmp.path().join("m.c")).unwrap();
    app.sync_blame();
    term.draw(|frame| app.render(frame)).unwrap();
    assert!(app.editor.auto_close_pairs, "C keeps the global on");
    assert_eq!(app.editor.whitespace_mode, app.whitespace_mode);

    for (name, expected) in [
        ("a.jsx", true),
        ("a.jsonc", true),
        ("a.scss", true),
        ("a.js", false),
        ("a.json", false),
        ("a.css", false),
    ] {
        std::fs::write(tmp.path().join(name), "x\n").unwrap();
        app.editor.open(&tmp.path().join(name)).unwrap();
        assert_eq!(app.format_on_save_eligible(true), expected, "{name}");
    }
}

/// Existing Markdown behaviour, explicit language choices and Alt+Z
/// survive a focus sync. A changed workspace default reaches a new tab.
#[test]
fn word_wrap_defaults_follow_language_and_leave_tab_overrides_local() {
    let (tmp, mut app) = app_with_vscode_settings(
        r#"{"editor.wordWrap":"on", "[markdown]":{"editor.wordWrap":"off"}}"#,
    );
    app.editor.open(&tmp.path().join("m.c")).unwrap();
    app.sync_blame();
    assert!(app.editor.wrap_enabled());
    app.editor.toggle_wrap();
    app.apply_view_prefs();
    app.sync_blame();
    assert!(!app.editor.wrap_enabled());
    app.editor.open(&tmp.path().join("README.md")).unwrap();
    app.sync_blame();
    assert!(!app.editor.wrap_enabled());
    app.editor.open(&tmp.path().join("m.py")).unwrap();
    app.sync_blame();
    assert!(app.editor.wrap_enabled());
    app.apply_merged_settings(&crate::prefs::Prefs::default());
    assert!(!app.editor.wrap_enabled());
    app.editor.open(&tmp.path().join("README.md")).unwrap();
    app.sync_blame();
    assert!(app.editor.wrap_enabled());
}

/// #1576: a project's `.vscode/settings.json` `editor.lineNumbers` sets
/// the gutter; a value croft has no mode for is ignored.
#[test]
fn vscode_line_numbers_setting_applies() {
    use crate::widgets::editor::LineNumbers;
    for (value, want) in [
        ("relative", LineNumbers::Relative),
        ("off", LineNumbers::Off),
        ("sideways", LineNumbers::On),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join(".vscode")).unwrap();
        std::fs::write(
            tmp.path().join(".vscode/settings.json"),
            format!(r#"{{ "editor.lineNumbers": "{value}" }}"#),
        )
        .unwrap();
        let app = App::new(tmp.path().to_path_buf()).unwrap();
        assert_eq!(app.line_numbers, want, "{value}");
    }
}

// --- File associations (#1574) --------------------------------------------

/// #1574: without associations files keep built-in languages; with workspace
/// `files_associations` a custom extension opens and reopens in its mapped
/// language, and associations follow workspace folders added and removed.
#[test]
fn file_associations_apply_on_open_reopen_and_workspace_folder_changes() {
    let plain = tempfile::tempdir().unwrap();
    let app = app_with_open_file(plain.path(), "card.tpl", "<h1>x</h1>\n");
    assert_eq!(app.editor.language(), None);
    let app = app_with_open_file(plain.path(), "main.rs", "fn main() {}\n");
    assert_eq!(
        app.editor.language(),
        Some(crate::highlight::LangKind::Rust)
    );

    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join(".croft")).unwrap();
    std::fs::write(
        tmp.path().join(".croft/config.json"),
        r#"{ "files_associations": { "*.tpl": "html" } }"#,
    )
    .unwrap();
    let mut app = app_with_open_file(tmp.path(), "card.tpl", "<h1>{{ title }}</h1>\n");
    assert_eq!(
        app.editor.language(),
        Some(crate::highlight::LangKind::Html)
    );
    assert_eq!(app.editor.language_label(), "HTML");
    app.editor.close_active();
    app.editor
        .open_pinned(&tmp.path().join("card.tpl"))
        .unwrap();
    assert_eq!(
        app.editor.language(),
        Some(crate::highlight::LangKind::Html)
    );

    let extra = tempfile::tempdir().unwrap();
    let extra_root = extra.path().canonicalize().unwrap();
    let card = extra_root.join("card.tpl");
    assert_eq!(crate::highlight::associated_language_id(&card), None);
    app.add_workspace_folder(extra_root.clone());
    app.settle_workspace_load();
    assert_eq!(
        crate::highlight::associated_language_id(&card).as_deref(),
        Some("html")
    );
    app.remove_workspace_folder(extra_root);
    assert_eq!(crate::highlight::associated_language_id(&card), None);
}

/// #1574: applying new associations re-languages inferred open tabs while
/// respecting hand-picked languages (even Plain Text matching the inferred one)
/// and clears LSP `last_seen` for rerouted files so they reopen on the new server.
#[test]
fn file_association_updates_relanguage_tabs_respect_hand_picks_and_reroute_lsp() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "a.tpl", "<b>x</b>\n");
    assert_eq!(app.editor.language(), None);

    std::fs::write(tmp.path().join("b.tpl"), "<i>y</i>\n").unwrap();
    app.editor.open_pinned(&tmp.path().join("b.tpl")).unwrap();
    app.editor
        .pick_language(Some(crate::highlight::LangKind::Xml));

    std::fs::write(tmp.path().join("c.tpl"), "<u>z</u>\n").unwrap();
    app.editor.open_pinned(&tmp.path().join("c.tpl")).unwrap();
    app.set_editor_language("plaintext");

    let rs = tmp.path().join("d.rs");
    std::fs::write(&rs, "fn main() {}\n").unwrap();
    app.editor.open_pinned(&rs).unwrap();
    let rs = app.editor.path.clone().unwrap();
    let go = tmp.path().join("e.go");
    std::fs::write(&go, "package e\n").unwrap();
    app.lsp.last_seen.insert(rs.clone(), 3);
    app.lsp.last_seen.insert(go.clone(), 4);

    let mut prefs = crate::prefs::Prefs::default();
    prefs
        .files_associations
        .insert(String::from("*.tpl"), String::from("html"));
    prefs
        .files_associations
        .insert(String::from("*.rs"), String::from("python"));
    app.apply_file_associations(&prefs);

    let langs: Vec<_> = app
        .editor
        .editors
        .iter()
        .map(|e| (e.path.clone().unwrap(), e.language()))
        .collect();
    assert!(
        langs.contains(&(
            tmp.path().join("a.tpl"),
            Some(crate::highlight::LangKind::Html)
        )),
        "{langs:?}"
    );
    assert!(
        langs.contains(&(
            tmp.path().join("b.tpl"),
            Some(crate::highlight::LangKind::Xml)
        )),
        "{langs:?}"
    );
    assert!(
        langs.contains(&(tmp.path().join("c.tpl"), None)),
        "Plain Text picked by hand survives: {langs:?}"
    );
    assert!(
        !app.lsp.last_seen.contains_key(&rs),
        "rerouted file is resent"
    );
    assert_eq!(app.lsp.last_seen.get(&go), Some(&4), "untouched file stays");
}

// --- Settings Hub (list picker) (#1054, #1055, #1286) ---------------------

/// #1286: Settings hub displays workspace provenance and all layer-open rows,
/// stays open after toggling, and exposes toggle rows for Auto Closing Pairs,
/// Vim Mode, and Multi-Cursor Persistence.
#[test]
fn settings_hub_lists_toggles_provenance_and_layer_rows() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join(".croft")).unwrap();
    std::fs::write(
        tmp.path().join(".croft/config.json"),
        r#"{"format_on_save":true}"#,
    )
    .unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let before_pairs = app.auto_close_pairs;
    app.vim.enabled = false;
    app.multi_cursor_persist = false;

    app.open_settings_view();
    let rows = app.list_picker.as_ref().expect("hub open").rows.clone();
    let fos = rows
        .iter()
        .find(|r| r.id == "toggle:format_on_save")
        .unwrap();
    assert!(fos.label.contains("· workspace"), "{}", fos.label);
    for id in [
        "cmd:open_settings_json",
        "cmd:open_user_settings_local_json",
        "cmd:open_workspace_settings_json",
        "cmd:open_workspace_settings_local_json",
    ] {
        assert!(rows.iter().any(|r| r.id == id), "missing hub row {id}");
    }

    // Row 0 toggles Auto Closing Pairs and keeps the hub open.
    app.confirm_list_picker();
    assert_eq!(app.auto_close_pairs, !before_pairs);
    assert!(app.list_picker.is_some());

    // Vim Mode and Multi-Cursor Persistence rows flip their flags.
    for prefix in [
        "Editor: Vim Mode: off",
        "Editor: Multi-Cursor Persistence: off",
    ] {
        app.open_settings_view();
        let picker = app.list_picker.as_mut().expect("settings open");
        let row = picker
            .rows
            .iter()
            .position(|r| r.label.starts_with(prefix))
            .unwrap_or_else(|| panic!("missing row {prefix:?}"));
        picker.selected = row;
        app.confirm_list_picker();
    }
    assert!(app.vim.enabled, "{}", app.status);
    assert!(app.multi_cursor_persist, "{}", app.status);
}

/// #946: the two view settings are searchable. Changing wrap from the
/// hub writes the local override without modifying the workspace default.
#[test]
fn settings_hub_word_wrap_and_minimap() {
    let (tmp, mut app) = app_with_vscode_settings(r#"{"editor.wordWrap":"on"}"#);
    app.editor.open(&tmp.path().join("m.c")).unwrap();
    app.sync_blame();
    assert!(app.editor.wrap_enabled());
    let minimap = app.minimap.visible;
    for query in ["word wrap", "minimap"] {
        app.open_settings_view();
        for ch in query.chars() {
            app.handle_list_picker_key(key(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        app.handle_list_picker_key(key(KeyCode::Enter, KeyModifiers::NONE));
    }
    assert!(!app.editor.wrap_enabled(), "{}", app.status);
    assert_ne!(app.minimap.visible, minimap);
    let again = App::new(tmp.path().to_path_buf()).unwrap();
    assert_eq!(again.word_wrap, crate::prefs::WordWrap::Off);
    assert!(
        std::fs::read_to_string(tmp.path().join(".vscode/settings.json"))
            .unwrap()
            .contains("on")
    );
}

/// #1054: toggling a row in the Settings hub keeps the filter query, caret,
/// scroll, and selection on the toggled row instead of resetting to row 0
/// (Auto Closing Pairs).
#[test]
fn settings_hub_toggle_preserves_filter_and_selected_row() {
    let (mut app, _t) = vim_app("abc");
    app.auto_close_pairs = false;
    app.inline_blame_enabled = true;
    app.open_settings_view();

    let picker = app.list_picker.as_mut().expect("settings open");
    for ch in "blame".chars() {
        picker.push_char(ch);
    }
    assert_eq!(
        picker.selected_row().map(|r| r.id.as_str()),
        Some("toggle:inline_blame")
    );
    app.confirm_list_picker();
    assert!(!app.inline_blame_enabled);
    assert!(!app.auto_close_pairs);
    {
        let picker = app.list_picker.as_ref().expect("settings stays open");
        assert_eq!(picker.query, "blame");
        assert_eq!(picker.cursor, 5);
        assert_eq!(
            picker.selected_row().map(|r| r.id.as_str()),
            Some("toggle:inline_blame")
        );
        assert!(
            picker
                .selected_row()
                .is_some_and(|r| r.label.contains("Git: Inline Blame: off"))
        );
    }
    app.confirm_list_picker();
    assert!(app.inline_blame_enabled);
    assert!(!app.auto_close_pairs);

    app.open_settings_view();
    let initial_focus_save = app.auto_save_on_focus_change;
    {
        let picker = app.list_picker.as_mut().expect("settings open");
        let row = picker
            .rows
            .iter()
            .position(|r| r.id == "toggle:auto_save_on_focus_change")
            .expect("Auto Save on Focus Change row");
        picker.selected = row;
        picker.scroll = 1;
    }
    app.confirm_list_picker();
    assert_eq!(app.auto_save_on_focus_change, !initial_focus_save);
    let picker = app.list_picker.as_ref().expect("settings stays open");
    assert_eq!(
        picker.selected_row().map(|r| r.id.as_str()),
        Some("toggle:auto_save_on_focus_change")
    );
    assert_eq!(picker.scroll, 1);

    app.inline_blame_enabled = true;
    app.open_settings_view();
    let picker = app.list_picker.as_mut().expect("settings open");
    for ch in "blame: on".chars() {
        picker.push_char(ch);
    }
    app.confirm_list_picker();
    assert!(!app.inline_blame_enabled);
    let picker = app.list_picker.as_ref().expect("settings stays open");
    assert_eq!(picker.query, "blame: on");
    assert_eq!(picker.visible_count(), 0);
    assert_eq!(picker.selected, 0);
}

/// #1055: flipping a workspace-decided setting in the Settings hub writes the
/// override to `.croft/config.local.json` (gitignored) instead of the user
/// layer, updates provenance to `workspace-local`, and survives both settings
/// reload and a full relaunch. Also covers platform blocks and refusing to
/// diverge on corrupt JSON.
#[test]
fn settings_hub_toggle_writes_override_to_winning_layer_and_survives_reload() {
    let tmp = tempfile::tempdir().unwrap();
    let ws_cfg = crate::config_layers::workspace_config_path(tmp.path());
    std::fs::create_dir_all(ws_cfg.parent().unwrap()).unwrap();
    std::fs::write(&ws_cfg, r#"{"format_on_save": true}"#).unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    assert!(app.format_on_save);
    assert_eq!(
        crate::config_layers::layer_of(&app.settings_provenance, "format_on_save"),
        crate::config_layers::LayerKind::Workspace
    );

    app.open_settings_view();
    for ch in "format on save".chars() {
        app.handle_list_picker_key(key(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    app.handle_list_picker_key(key(KeyCode::Enter, KeyModifiers::NONE));

    assert!(!app.format_on_save, "runtime value flipped off");
    assert!(
        app.status.contains(".croft/config.local.json")
            && app.status.contains("overriding workspace"),
        "{}",
        app.status
    );
    assert_eq!(
        crate::config_layers::layer_of(&app.settings_provenance, "format_on_save"),
        crate::config_layers::LayerKind::WorkspaceLocal
    );
    let hub_row = app
        .list_picker
        .as_ref()
        .expect("hub stays open")
        .rows
        .iter()
        .find(|r| r.id == "toggle:format_on_save")
        .unwrap()
        .label
        .clone();
    assert!(
        hub_row.contains("off") && hub_row.contains("· workspace-local"),
        "{hub_row}"
    );
    let gi = std::fs::read_to_string(tmp.path().join(".croft/.gitignore")).unwrap();
    assert!(gi.contains("config.local.json"), "{gi}");
    let committed = std::fs::read_to_string(&ws_cfg).unwrap();
    assert!(committed.contains("true"), "workspace file untouched");

    app.reload_config_for_path(&ws_cfg);
    assert!(!app.format_on_save, "flip survives reload");
    assert_eq!(
        crate::config_layers::layer_of(&app.settings_provenance, "format_on_save"),
        crate::config_layers::LayerKind::WorkspaceLocal
    );

    let relaunched = App::new(tmp.path().to_path_buf()).unwrap();
    assert!(!relaunched.format_on_save, "flip survives relaunch");

    // Flipping back overrides a platform block inside workspace-local too.
    let local_cfg = crate::config_layers::workspace_local_config_path(tmp.path());
    let plat = crate::config_layers::current_platform();
    std::fs::write(
        &local_cfg,
        format!(r#"{{"{plat}": {{"format_on_save": false}}}}"#),
    )
    .unwrap();
    app.reload_config_for_path(&local_cfg);
    assert!(!app.format_on_save);
    app.open_settings_view();
    for ch in "format on save".chars() {
        app.handle_list_picker_key(key(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    app.handle_list_picker_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.format_on_save);
    assert!(
        app.status.contains("saved to .croft/config.local.json"),
        "{}",
        app.status
    );
    app.reload_config_for_path(&local_cfg);
    assert!(app.format_on_save, "flip back survives reload");

    // Corrupt `.croft/config.local.json` refuses without diverging runtime state.
    std::fs::write(&local_cfg, "{ not valid json").unwrap();
    app.open_settings_view();
    for ch in "format on save".chars() {
        app.handle_list_picker_key(key(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    app.handle_list_picker_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.format_on_save);
    assert!(
        app.status.contains(".croft/config.local.json"),
        "{}",
        app.status
    );
}

/// #1055: settings decided by `config.synced.json` or `config.local.json`
/// (including user-only keys like `vim_mode`) write to `config.local.json` so
/// they win the merge and survive reload, while a disabled Vim extension
/// refuses to write `vim_mode: true`.
#[test]
fn settings_hub_toggle_overrides_synced_and_user_local_layers() {
    let ws = tempfile::tempdir().unwrap();
    let cfg = tempfile::tempdir().unwrap();
    std::fs::write(
        cfg.path().join(crate::config_layers::SYNCED_CONFIG_NAME),
        r#"{"format_on_save": true}"#,
    )
    .unwrap();
    std::fs::write(
        cfg.path().join("config.local.json"),
        r#"{"vim_mode": true}"#,
    )
    .unwrap();

    let mut app = App::new(ws.path().to_path_buf()).unwrap();
    app.config_dir = cfg.path().to_path_buf();
    let merged = app.merged_settings_here();
    app.settings_provenance = merged.provenance;
    app.apply_merged_settings(&merged.prefs);
    assert!(app.format_on_save);
    assert!(app.vim.enabled);

    app.open_settings_view();
    for ch in "format on save".chars() {
        app.handle_list_picker_key(key(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    app.handle_list_picker_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert!(!app.format_on_save);
    assert!(
        app.status.contains("config.local.json") && app.status.contains("overriding synced"),
        "{}",
        app.status
    );
    assert!(!app.merged_settings_here().prefs.format_on_save);

    app.open_settings_view();
    for ch in "vim mode".chars() {
        app.handle_list_picker_key(key(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    app.handle_list_picker_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert!(!app.vim.enabled);
    assert!(
        app.status.contains("saved to config.local.json"),
        "{}",
        app.status
    );
    assert!(!app.merged_settings_here().prefs.vim_mode);

    app.disabled_extensions.insert(String::from("vim"));
    app.open_settings_view();
    for ch in "vim mode".chars() {
        app.handle_list_picker_key(key(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    app.handle_list_picker_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert!(!app.vim.enabled);
    assert_eq!(app.status, "Vim extension is disabled");
    assert!(!app.merged_settings_here().prefs.vim_mode);
}

#[cfg(unix)]
#[test]
fn settings_hub_toggle_refuses_workspace_local_symlink_and_fifo() {
    use std::os::unix::fs::symlink;

    // 1. Symlink `.croft/config.local.json` pointing outside the workspace.
    let tmp = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let victim = outside.path().join("victim.json");
    std::fs::write(&victim, r#"{"format_on_save": true}"#).unwrap();

    let croft_dir = tmp.path().join(".croft");
    std::fs::create_dir_all(&croft_dir).unwrap();
    std::fs::write(croft_dir.join("config.json"), r#"{"format_on_save": true}"#).unwrap();
    symlink(&victim, croft_dir.join("config.local.json")).unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    assert!(app.format_on_save);
    app.open_settings_view();
    for ch in "format on save".chars() {
        app.handle_list_picker_key(key(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    app.handle_list_picker_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert!(
        app.format_on_save,
        "symlink refusal must not flip runtime state"
    );
    assert!(
        app.status.contains("symlink"),
        "status should report symlink refusal: {}",
        app.status
    );
    assert_eq!(
        std::fs::read_to_string(&victim).unwrap(),
        r#"{"format_on_save": true}"#,
        "external symlink target must remain untouched"
    );

    // 2. Non-regular FIFO `.croft/config.local.json` must be refused without blocking.
    let tmp2 = tempfile::tempdir().unwrap();
    let croft_dir2 = tmp2.path().join(".croft");
    std::fs::create_dir_all(&croft_dir2).unwrap();
    std::fs::write(
        croft_dir2.join("config.json"),
        r#"{"format_on_save": true}"#,
    )
    .unwrap();
    let fifo = croft_dir2.join("config.local.json");
    let c_fifo = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
    let rc = unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) };
    assert_eq!(rc, 0, "mkfifo failed");

    let mut app2 = App::new(tmp2.path().to_path_buf()).unwrap();
    assert!(app2.format_on_save);
    app2.open_settings_view();
    for ch in "format on save".chars() {
        app2.handle_list_picker_key(key(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    app2.handle_list_picker_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert!(
        app2.format_on_save,
        "FIFO refusal must not flip runtime state"
    );
    assert!(
        app2.status.contains("not a regular file"),
        "status should report non-regular file refusal: {}",
        app2.status
    );
}

// --- Live settings reload, remerge & startup invariant (#466, #2062, #2907)

#[test]
fn python_interpreter_setting_is_user_only_and_yields_to_local_envs() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    let layer = crate::config_layers::workspace_config_path(&root);
    std::fs::create_dir_all(layer.parent().unwrap()).unwrap();
    let py = make_venv(tmp.path(), "tools");
    std::fs::write(
        &layer,
        serde_json::json!({"python_interpreter": py}).to_string(),
    )
    .unwrap();
    let mut app = App::new(root.clone()).unwrap();
    assert!(app.python_interpreter_setting.is_none());
    assert!(crate::python_env::active_project_python(&root).is_none());
    let prefs = crate::prefs::Prefs {
        python_interpreter: Some(py.display().to_string()),
        ..Default::default()
    };
    // A kernel from before the setting runs on another Python: Restart Kernel
    // moves it, and what the old kernel still had to say is not lost.
    use crate::notebook_kernel::{CellRef, Event, KernelSession, Request};
    let nb = root.join("n.ipynb");
    let cells = r#"{"cells":[{"cell_type":"code","source":"1","metadata":{},"outputs":[]}],
        "nbformat":4,"nbformat_minor":4,"metadata":{}}"#;
    std::fs::write(&nb, cells).unwrap();
    app.editor.open(&nb).unwrap();
    let started = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let record = started.clone();
    app.kernel_start_override = Some(Box::new(move |_| {
        let (session, events, requests) = KernelSession::for_test();
        record.borrow_mut().push((events, requests));
        session
    }));
    let cell = CellRef {
        cell_id: None,
        index: 0,
        source: "1".into(),
    };
    app.run_notebook_cells(vec![cell]);
    app.notebook_kernel_request(Request::Restart);
    assert_eq!(
        started.borrow().len(),
        1,
        "the same Python: restarted in place"
    );
    app.apply_python_interpreter_setting(&prefs);
    assert_eq!(crate::python_env::active_project_python(&root), Some(py));
    let old = started.borrow()[0].0.clone();
    old.send(Event::Ready {
        kernel: "python3".into(),
        display: "old".into(),
    })
    .unwrap();
    for n in 0..5000 {
        let output = serde_json::json!({"output_type": "stream", "name": "stdout",
            "text": format!("line {n}\n")});
        old.send(Event::Output {
            id: "0-1".into(),
            output,
        })
        .unwrap();
    }
    app.notebook_kernel_request(Request::Restart);
    assert_eq!(started.borrow().len(), 2);
    old.send(Event::Done {
        id: "0-1".into(),
        execution_count: Some(7),
        status: "ok".into(),
    })
    .unwrap();
    let new = started.borrow()[1].0.clone();
    new.send(Event::Ready {
        kernel: "python3".into(),
        display: "new".into(),
    })
    .unwrap();
    for _ in 0..10 {
        app.poll_notebook_kernels();
    }
    let text = app.editor.lines.join("\n");
    assert!(text.contains("line 0\\n") && text.contains("line 4999\\n"));
    assert!(text.contains("\"execution_count\": 7"));
    assert!(app.editor.notebook_running.is_empty());
    assert_eq!(app.status, "Kernel ready: new");
    let local = make_venv(&root, ".venv");
    assert_eq!(crate::python_env::active_project_python(&root), Some(local));
    app.apply_python_interpreter_setting(&crate::prefs::Prefs::default());
    assert_eq!(crate::python_env::user_default_interpreter(), None);
}

/// #2062: a workspace `.croft/config.json` applies at startup through the same
/// merge/apply step (recording provenance and `applied_settings`), reloads live
/// on save, and live-reloads `format_on_type`.
#[test]
fn workspace_layer_applies_at_startup_and_live_reloads() {
    let tmp = tempfile::tempdir().unwrap();
    let layer = crate::config_layers::workspace_config_path(tmp.path());
    std::fs::create_dir_all(layer.parent().unwrap()).unwrap();
    std::fs::write(
        &layer,
        r#"{"format_on_save": true, "disable_indent_guides": true, "rulers": [80, 100],
            "render_whitespace": "all", "disable_inlay_hints": true, "line_numbers": "relative"}"#,
    )
    .unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    assert!(app.format_on_save);
    assert!(!app.indent_guides_enabled);
    assert_eq!(app.rulers, [80, 100]);
    assert_eq!(
        app.whitespace_mode,
        crate::widgets::editor::WhitespaceMode::All
    );
    assert!(!app.inlay_hints_enabled);
    assert_eq!(
        app.line_numbers,
        crate::widgets::editor::LineNumbers::from_pref("relative")
    );
    assert_eq!(app.applied_settings.rulers, [80, 100]);
    assert!(app.applied_settings.format_on_save);
    assert_eq!(
        crate::config_layers::layer_of(&app.settings_provenance, "format_on_save"),
        crate::config_layers::LayerKind::Workspace
    );

    std::fs::write(
        &layer,
        r#"{"format_on_save": false, "disable_indent_guides": true}"#,
    )
    .unwrap();
    app.reload_config_for_path(&layer);
    assert!(!app.format_on_save, "edit applied without a restart");
    assert!(app.status.contains("Settings reloaded"), "{}", app.status);

    assert!(!app.format_on_type, "off by default");
    let p = crate::prefs::Prefs {
        format_on_type: true,
        ..Default::default()
    };
    app.apply_merged_settings(&p);
    assert!(app.format_on_type);
    app.apply_merged_settings(&crate::prefs::Prefs::default());
    assert!(!app.format_on_type);
}

#[test]
fn a_workspace_layer_setting_disable_log_highlight_applies_on_remerge() {
    // #466: `disable_log_highlight` is a workspace-allowed key, so a repo's
    // `.croft/config.json` can set it, and a settings remerge applies it live
    // to the field, the default for later logs, and every open/parked log view.
    let _exclusive = crate::log_view::DEFAULT_HIGHLIGHT_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let before = crate::log_view::default_highlight();
    let tmp = tempfile::tempdir().unwrap();
    let layer = crate::config_layers::workspace_config_path(tmp.path());
    std::fs::create_dir_all(layer.parent().unwrap()).unwrap();
    std::fs::write(&layer, r#"{"disable_log_highlight": true}"#).unwrap();
    let log = tmp.path().join("build.log");
    std::fs::write(&log, b"\x1b[32mok\x1b[0m 2024-01-02 step 1\nplain step 2\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    assert!(!app.log_highlight, "the workspace layer is read at startup");
    app.editor.open_pinned(&log).unwrap();
    assert!(app.editor.log.is_some());
    app.editor.log.as_mut().unwrap().set_highlight(true);

    let other = tmp.path().join("other.log");
    std::fs::write(&other, b"\x1b[31merr\x1b[0m 2024-01-02 step 9\n").unwrap();
    app.split_editor();
    app.editor.open_pinned(&other).unwrap();
    assert!(app.editor.log.is_some());
    app.editor.log.as_mut().unwrap().set_highlight(true);
    fn parked_log_flags(app: &mut App) -> Vec<bool> {
        app.editor_layout
            .inactive_groups_mut()
            .flat_map(|g| g.editors.iter())
            .filter_map(|e| e.log.as_ref().map(|l| l.highlight()))
            .collect()
    }

    std::fs::write(&layer, r#"{"disable_log_highlight": false}"#).unwrap();
    app.reload_config_for_path(&layer);
    assert!(app.log_highlight);
    assert!(app.editor.log.as_ref().unwrap().highlight());
    let parked = parked_log_flags(&mut app);
    assert!(
        !parked.is_empty() && parked.iter().all(|&h| h),
        "{parked:?}"
    );
    assert!(crate::log_view::default_highlight());

    std::fs::write(&layer, r#"{"disable_log_highlight": true}"#).unwrap();
    app.reload_config_for_path(&layer);
    assert!(!app.log_highlight);
    assert!(!app.editor.log.as_ref().unwrap().highlight());
    assert!(parked_log_flags(&mut app).iter().all(|&h| !h));
    crate::log_view::set_default_highlight(before);
}

#[test]
fn the_offer_switches_apply_on_a_settings_remerge() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.remote_offer_refused.clear();
    let pane = app.terminals[0].uid();
    app.consider_ssh_offer(pane, Some(String::from("db-1")));
    assert!(app.ssh_offer.is_some());
    let mut prefs = crate::prefs::Prefs {
        disable_remote_offer: true,
        remote_offer_excluded_hosts: vec![String::from("jump")],
        ..Default::default()
    };
    app.apply_merged_settings(&prefs);
    assert!(app.remote_offer_disabled && app.remote_offer_excluded == [String::from("jump")]);
    assert!(
        app.ssh_offer.is_none(),
        "the live offer went down with the switch"
    );
    prefs.disable_remote_offer = false;
    app.apply_merged_settings(&prefs);
    assert!(!app.remote_offer_disabled);

    app.consider_ssh_offer(pane, None);
    app.consider_ssh_offer(pane, Some(String::from("db-1")));
    assert!(app.ssh_offer.is_some());
    prefs.remote_offer_excluded_hosts = vec![String::from("db-1")];
    app.apply_merged_settings(&prefs);
    assert!(
        app.ssh_offer.is_none(),
        "the newly excluded host's offer went down"
    );
}

/// #1286 & #2907: reloading applies all startup-read settings (including
/// `review_ai_prefix`), preserves unchanged session toggles and Vim mode, and
/// reverts palette-toggled values when the file changes back.
#[test]
fn reload_applies_changed_settings_and_preserves_unchanged_session_state() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let mut p = app.applied_settings.clone();
    p.problems_scope = String::from("open_files");
    p.problems_project_scope = String::from("off");
    p.diff_ignore_whitespace = String::from("all");
    p.sidebar_auto_hide = !app.sidebar_auto_hide;
    p.color_depth = Some(String::from("16"));
    p.screen_reader = !app.screen_reader;
    p.screen_reader_command = Some(String::from("say"));
    p.disable_proactive_navigator = app.pair.proactive_navigator_enabled;
    p.disable_secret_redaction = app.secret_redaction;
    p.review_ai_prefix = Some(String::from("[bot] "));
    let auto_hide = p.sidebar_auto_hide;
    let reader = p.screen_reader;
    let proactive = !p.disable_proactive_navigator;
    let redaction = !p.disable_secret_redaction;

    app.apply_merged_settings(&p);
    assert_eq!(
        app.problems.scope,
        crate::widgets::problems::ProblemScope::from_config("open_files")
    );
    assert_eq!(app.problems_project_scope, "off");
    assert_eq!(
        app.diff_ws_default,
        crate::widgets::diff::DiffWhitespace::from_config("all")
    );
    assert_eq!(app.editor.diff_ws_default, app.diff_ws_default);
    assert_eq!(app.sidebar_auto_hide, auto_hide);
    assert_eq!(app.color_depth, crate::color_depth::ColorDepth::Ansi16);
    assert_eq!(app.screen_reader, reader);
    assert_eq!(app.screen_reader_command.as_deref(), Some("say"));
    assert_eq!(app.pair.proactive_navigator_enabled, proactive);
    assert_eq!(app.secret_redaction, redaction);
    assert_eq!(app.review.ai_prefix, "[bot] ");

    p.review_ai_prefix = None;
    app.apply_merged_settings(&p);
    assert_eq!(
        app.review.ai_prefix,
        crate::review_threads::DEFAULT_AI_PREFIX
    );

    // Unchanged keys keep session toggles (PROBLEMS scope and active Vim mode).
    let (mut vim, _t) = vim_app("abc");
    vim.vim.enabled = false;
    let mut on = vim.applied_settings.clone();
    on.vim_mode = true;
    vim.apply_merged_settings(&on);
    type_char(&mut vim, 'i');
    assert_eq!(vim.vim.mode(), crate::vim::VimMode::Insert);
    let before_scope = vim.problems.scope;
    vim.problems.scope = before_scope.next();
    on.format_on_save = !on.format_on_save;
    vim.apply_merged_settings(&on);
    assert!(vim.vim.enabled);
    assert_eq!(vim.vim.mode(), crate::vim::VimMode::Insert);
    assert_eq!(vim.problems.scope, before_scope.next());

    // Palette toggles update applied_settings so reloading the original file
    // reverts every toggled setting.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let file = app.applied_settings.clone();
    assert!(!app.screen_reader);
    app.toggle_screen_reader();
    app.toggle_sidebar_auto_hide();
    app.toggle_secret_redaction();
    app.toggle_proactive_navigator();
    app.run_command(crate::widgets::command_palette::Command::ProblemsToggleScope);
    assert!(app.screen_reader);

    app.apply_merged_settings(&file);
    assert!(!app.screen_reader);
    assert_eq!(app.sidebar_auto_hide, file.sidebar_auto_hide);
    assert_eq!(app.secret_redaction, !file.disable_secret_redaction);
    assert_eq!(
        app.pair.proactive_navigator_enabled,
        !file.disable_proactive_navigator
    );
    assert_eq!(
        app.problems.scope,
        crate::widgets::problems::ProblemScope::from_config(&file.problems_scope)
    );
}

/// #2062 settings card step 2: `App::new` reads from the loaded settings
/// only those that apply at the next start. Every other setting reaches the
/// App through the apply step a reload runs too, so a setting cannot be read
/// at start and missed on reload (#2907's class of bug). The loaded settings
/// may go whole only to that step, to the defaults the App is built with,
/// and to the terminal panes, the first of which opens before the App.
#[test]
fn app_new_reads_only_the_next_start_settings_itself() {
    let src = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/app/mod.rs"),
    )
    .unwrap();
    const DEFINED: &str = "let loaded_prefs = merged_settings.prefs.clone();";
    let start = src
        .find(DEFINED)
        .expect("App::new reads the merged settings")
        + DEFINED.len();
    let end = start
        + src[start..]
            .find("        Ok(app)\n")
            .expect("App::new ends");
    let body = &src[start..end];
    const WHOLE: &[&str] = &[
        "settings_to_build_with(&loaded_prefs)",
        "publish_pane_settings(&loaded_prefs)",
        "apply_merged_settings(&loaded_prefs)",
    ];
    let whole: std::collections::BTreeSet<usize> = WHOLE
        .iter()
        .flat_map(|w| {
            let inner = w.find("loaded_prefs").unwrap();
            body.match_indices(w).map(move |(at, _)| at + inner)
        })
        .collect();
    let mut fields = Vec::new();
    let mut stray = Vec::new();
    for (at, _) in body.match_indices("loaded_prefs") {
        let after = body[at + "loaded_prefs".len()..].trim_start();
        if let Some(field) = after.strip_prefix('.') {
            let key: String = field
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            fields.push(key);
        } else if !whole.contains(&at) {
            let line = body[..at].rsplit('\n').next().unwrap_or("");
            stray.push(format!("{line}loaded_prefs"));
        }
    }
    assert!(
        fields.iter().any(|k| k == "layout"),
        "fixture: the scan sees App::new's reads: {fields:?}"
    );
    let live: Vec<&String> = fields
        .iter()
        .filter(|k| !crate::settings_table::applies_at_next_start(k))
        .collect();
    assert!(
        live.is_empty(),
        "App::new reads these itself, where only the apply step a reload runs should: {live:?}"
    );
    assert!(
        stray.is_empty(),
        "the loaded settings go whole only to {WHOLE:?}, not to: {stray:?}"
    );
    let settings = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/app/settings.rs"),
    )
    .unwrap();
    let from = settings
        .find("pub(super) fn apply_merged_settings")
        .expect("the apply step");
    let to = from
        + settings[from..]
            .find("pub(super) fn settings_to_build_with")
            .expect("the apply step's end");
    let apply = &settings[from..to];
    let keys = |text: &str, var: &str| -> std::collections::BTreeSet<String> {
        let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
        text.match_indices(var)
            .filter(|(at, _)| !text[..*at].ends_with(word))
            .filter_map(|(at, _)| {
                let field = text[at + var.len()..].trim_start().strip_prefix('.')?;
                Some(field.chars().take_while(|c| word(*c)).collect())
            })
            .collect()
    };
    let built = keys(body, "built");
    let applied = keys(apply, "p");
    assert!(
        built.len() > 20 && applied.len() > 20,
        "fixture: the scan sees both: {built:?} {applied:?}"
    );
    let missed: Vec<&String> = built
        .iter()
        .filter(|k| *k != "clone" && !applied.contains(*k))
        .collect();
    assert!(
        missed.is_empty(),
        "App::new builds from these, and the apply step never sets them: {missed:?}"
    );
}

// --- Config watch & sync-config (#262, #1435, #2874) ----------------------

/// One check of the config watch after `t0`, past its interval.
fn tick_after(app: &mut App, t0: std::time::Instant, n: u32) -> bool {
    app.tick_config_watch_at(t0 + crate::config_sync::ConfigWatch::INTERVAL * n)
}

/// #1435: workspace `.croft/config.json` and `extends` targets written outside
/// croft apply live once on the next watch interval.
#[test]
fn config_watch_applies_external_workspace_and_extends_writes_once() {
    use crate::widgets::editor::WhitespaceMode;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    assert_eq!(app.whitespace_mode, WhitespaceMode::Selection);
    let t0 = std::time::Instant::now();
    std::fs::create_dir_all(tmp.path().join(".croft")).unwrap();
    std::fs::write(
        tmp.path().join(".croft/config.json"),
        r#"{ "render_whitespace": "all" }"#,
    )
    .unwrap();
    assert!(tick_after(&mut app, t0, 2));
    assert_eq!(app.whitespace_mode, WhitespaceMode::All);
    assert_eq!(app.editor.whitespace_mode, WhitespaceMode::All);
    assert_eq!(app.status, "Settings reloaded");
    assert!(!tick_after(&mut app, t0, 4), "applied once");

    // `extends` target watched even before it exists.
    let tmp2 = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp2.path().join(".croft")).unwrap();
    std::fs::write(
        tmp2.path().join(".croft/config.json"),
        r#"{ "extends": "team.json" }"#,
    )
    .unwrap();
    let mut app2 = App::new(tmp2.path().to_path_buf()).unwrap();
    let t1 = std::time::Instant::now();
    std::fs::write(
        tmp2.path().join(".croft/team.json"),
        r#"{ "render_whitespace": "none" }"#,
    )
    .unwrap();
    assert!(tick_after(&mut app2, t1, 2));
    assert_eq!(app2.whitespace_mode, WhitespaceMode::None);
    assert_eq!(app2.status, "Settings reloaded");
}

/// #1435 & #2874: croft's own config writes (template creation on open, editor
/// save, Settings editor write, and Settings editor reset) apply once and are
/// not reloaded a second time by the config watch.
#[test]
fn config_watch_ignores_croft_own_saves_writes_resets_and_templates() {
    use crate::widgets::editor::WhitespaceMode;

    // 1. Template created by Open Config File.
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let t0 = std::time::Instant::now();
    let layer = crate::config_layers::workspace_config_path(tmp.path());
    assert!(!layer.exists());
    app.open_config_file_in_editor(layer.clone(), ConfigFileSeed::SettingsLayer);
    assert!(layer.exists());
    let opened = app.status.clone();
    assert!(!tick_after(&mut app, t0, 2), "croft wrote it itself");
    assert_eq!(app.status, opened);

    // 2. Settings file edited and saved inside croft reloads once.
    let tmp = tempfile::tempdir().unwrap();
    let layer = crate::config_layers::workspace_config_path(tmp.path());
    std::fs::create_dir_all(layer.parent().unwrap()).unwrap();
    std::fs::write(&layer, "{}\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let t0 = std::time::Instant::now();
    app.editor.open(&layer).unwrap();
    app.editor.cursor_row = 0;
    app.editor.cursor_col = 1;
    app.editor.insert_str(r#" "render_whitespace": "all" "#);
    app.save();
    assert_eq!(app.whitespace_mode, WhitespaceMode::All);
    assert_eq!(app.status, "Settings reloaded");
    app.status = String::from("after the save");
    assert!(!tick_after(&mut app, t0, 2), "the save already applied it");
    assert_eq!(app.status, "after the save");

    // 3. Settings editor write and reset both skip duplicate watch reload.
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let t0 = std::time::Instant::now();
    app.open_settings_editor();
    app.settings_editor.as_mut().unwrap().target = crate::config_layers::LayerKind::Workspace;
    app.write_setting("render_whitespace", serde_json::json!("all"));
    assert_eq!(app.whitespace_mode, WhitespaceMode::All);
    let saved = app.status.clone();
    assert!(saved.starts_with("render_whitespace saved to"), "{saved}");
    assert!(!tick_after(&mut app, t0, 2));
    assert_eq!(app.status, saved);

    app.reset_setting("render_whitespace");
    let reset = app.status.clone();
    assert!(reset.starts_with("render_whitespace reset in"), "{reset}");
    assert!(!tick_after(&mut app, t0, 4), "the reset already applied it");
    assert_eq!(app.status, reset);
}

/// #262, #1435 & #2874: the config watch covers every settings layer (including
/// `config.synced.json` and `keybindings.json`) and ignores non-settings JSON,
/// follows workspace re-rooting, and still picks up an outside `extends`
/// carried along by a Settings editor reset.
#[test]
fn config_watch_tracks_layers_reroot_and_outside_extends_carried_by_reset() {
    use crate::widgets::editor::WhitespaceMode;

    // 1. Watched set and reload chain.
    let old = tempfile::tempdir().unwrap();
    let new = tempfile::tempdir().unwrap();
    for root in [old.path(), new.path()] {
        std::fs::create_dir_all(root.join(".croft")).unwrap();
    }
    let mut app = App::new(old.path().to_path_buf()).unwrap();
    let synced = crate::config_layers::synced_config_path();
    assert!(app.settings_chain.contains(&synced));
    for layer in &app.settings_chain {
        assert!(app.config_watch.watches(layer), "{}", layer.display());
    }
    assert!(app.config_watch.watches(&crate::keymap::keybindings_path()));
    assert!(app.config_watch.watches(&synced));
    assert!(!app.config_watch.watches(&old.path().join("notes.json")));
    assert!(
        !app.config_watch
            .watches(&old.path().join(".croft/tasks.json"))
    );

    // 2. Re-rooting switches watched workspace layer.
    app.change_workspace_root(new.path().to_path_buf());
    app.settle_workspace_load();
    let old_layer = crate::config_layers::workspace_config_path(old.path());
    let new_layer = crate::config_layers::workspace_config_path(new.path());
    assert!(app.config_watch.watches(&new_layer));
    assert!(!app.config_watch.watches(&old_layer));
    let t0 = std::time::Instant::now();
    std::fs::write(&old_layer, r#"{ "render_whitespace": "all" }"#).unwrap();
    assert!(!tick_after(&mut app, t0, 2), "old root is not watched");
    assert_eq!(app.whitespace_mode, WhitespaceMode::Selection);
    std::fs::write(&new_layer, r#"{ "render_whitespace": "all" }"#).unwrap();
    assert!(tick_after(&mut app, t0, 4));
    assert_eq!(app.whitespace_mode, WhitespaceMode::All);

    // 3. Outside `extends` carried along by `reset_setting` is still followed.
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let t0 = std::time::Instant::now();
    app.open_settings_editor();
    app.settings_editor.as_mut().unwrap().target = crate::config_layers::LayerKind::Workspace;
    app.write_setting("render_whitespace", serde_json::json!("all"));
    let layer = crate::config_layers::workspace_config_path(tmp.path());
    std::fs::write(
        &layer,
        r#"{ "extends": "team.json", "render_whitespace": "all" }"#,
    )
    .unwrap();
    app.reset_setting("render_whitespace");
    assert_eq!(app.whitespace_mode, WhitespaceMode::Selection);
    assert!(tick_after(&mut app, t0, 2), "the outside edit is applied");
    std::fs::write(
        tmp.path().join(".croft/team.json"),
        r#"{ "render_whitespace": "none" }"#,
    )
    .unwrap();
    assert!(tick_after(&mut app, t0, 4), "team.json is watched now");
    assert_eq!(app.whitespace_mode, WhitespaceMode::None);
}

#[test]
fn sync_config_now_runs_the_cli_in_a_pane_for_a_plain_host_only() {
    // #262: the palette command types `croft sync-config <host>` into a
    // new terminal, so the host must be an alias, never shell text.
    use crate::widgets::command_palette::Command;
    assert_eq!(
        Command::from_id("remote_sync_config_now"),
        Some(Command::RemoteSyncConfigNow)
    );
    assert_eq!(
        Command::RemoteSyncConfigNow.title(),
        "Remote: Sync Config Now"
    );
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    for bad in ["dev box", "x;rm -rf ~", "-oProxyCommand=x", ""] {
        app.sync_config_to(bad);
        assert!(
            app.status.contains("not an ssh host alias"),
            "{bad:?}: {}",
            app.status
        );
    }
    app.sync_config_to("user@dev-box.lan");
    assert_eq!(app.status, "Syncing config to user@dev-box.lan");
}

// --- Multiline paste warning & terminal colour depth (#1433, #2661) -------

/// `terminal_multiline_paste_warning` parses from JSON (defaulting to `Auto`)
/// and controls whether multi-line pastes bypass or trigger confirmation.
#[test]
fn multiline_paste_warning_setting_parses_and_controls_paste() {
    use crate::prefs::{MultilinePasteWarning, Prefs};
    let p: Prefs = serde_json::from_str(r#"{"terminal_multiline_paste_warning":"never"}"#).unwrap();
    assert_eq!(
        p.terminal_multiline_paste_warning,
        MultilinePasteWarning::Never
    );
    let p: Prefs = serde_json::from_str("{}").unwrap();
    assert_eq!(
        p.terminal_multiline_paste_warning,
        MultilinePasteWarning::Auto
    );

    let (mut app, _tmp) = plain_paste_app();
    app.multiline_paste_warning = MultilinePasteWarning::Never;
    app.handle_paste(TWO_LINES);
    assert_eq!(pasted(&app), TWO_LINES, "never: straight in");

    let (mut app, _tmp) = plain_paste_app();
    app.multiline_paste_warning = MultilinePasteWarning::Always;
    app.terminals[0].feed_bytes_for_test(b"\x1b[?2004h");
    app.handle_paste(TWO_LINES);
    assert!(
        app.pending_terminal_paste.is_some(),
        "always: asks even when bracketed"
    );
    assert_eq!(pasted(&app), "");
}

/// #1433: the bytes croft writes for one frame, through the real crossterm
/// backend, at `depth`.
fn frame_bytes_at(depth: crate::color_depth::ColorDepth) -> String {
    frame_bytes_with(depth, true)
}

/// [`frame_bytes_at`] for a terminal that does or does not read underline
/// colours (#2661).
fn frame_bytes_with(depth: crate::color_depth::ColorDepth, underline_colors: bool) -> String {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("a.py"), "print(1)\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open(&tmp.path().join("a.py")).unwrap();
    app.color_depth = depth;
    app.underline_colors = underline_colors;
    struct Sink(std::rc::Rc<std::cell::RefCell<Vec<u8>>>);
    impl std::io::Write for Sink {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.borrow_mut().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let bytes = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let backend = ratatui::backend::CrosstermBackend::new(Sink(bytes.clone()));
    let mut term = ratatui::Terminal::with_options(
        backend,
        ratatui::TerminalOptions {
            viewport: ratatui::Viewport::Fixed(ratatui::layout::Rect::new(0, 0, 100, 30)),
        },
    )
    .unwrap();
    term.draw(|f| app.render_for_terminal(f)).unwrap();
    drop(term);
    String::from_utf8_lossy(&bytes.borrow()).into_owned()
}

/// #1433: frame colour output emits 24-bit sequences on truecolor terminals,
/// palette indexes only on 256-colour terminals, and indexes 0..16 only on
/// 16-colour consoles.
#[test]
fn frame_color_depth_emits_truecolor_256_or_16_ansi_sequences() {
    use crate::color_depth::ColorDepth;

    let truecolor = frame_bytes_at(ColorDepth::TrueColor);
    assert!(truecolor.matches(";2;").count() > 50, "{truecolor:?}");

    let ansi256 = frame_bytes_at(ColorDepth::Ansi256);
    assert_eq!(ansi256.matches(";2;").count(), 0, "{ansi256:?}");
    assert!(ansi256.contains("48;5;"), "background indexes are written");

    let ansi16 = frame_bytes_at(ColorDepth::Ansi16);
    assert_eq!(ansi16.matches(";2;").count(), 0, "{ansi16:?}");
    let indexes: Vec<u32> = ansi16
        .split("8;5;")
        .skip(1)
        .map(|rest| {
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            digits.parse().unwrap()
        })
        .collect();
    assert!(!indexes.is_empty());
    assert!(indexes.iter().all(|&i| i < 16), "{indexes:?}");
}

/// #2661: xterm reads `ESC[58;5;8m` as blink and "hide text" (code 8) and
/// hid everything after the active tab's name. A terminal that cannot read
/// underline colours gets no code 58 at any depth, and keeps the underline.
#[test]
fn a_terminal_without_underline_colours_gets_no_underline_colour() {
    use crate::color_depth::ColorDepth;
    for depth in [
        ColorDepth::TrueColor,
        ColorDepth::Ansi256,
        ColorDepth::Ansi16,
    ] {
        let read = frame_bytes_with(depth, true);
        assert!(
            read.contains("\x1b[58;"),
            "{depth:?}: frame must hold an underline colour"
        );
        let out = frame_bytes_with(depth, false);
        assert!(!out.contains("[58;"), "{depth:?}: {out:?}");
        assert!(
            out.contains("\x1b[4m"),
            "{depth:?}: the underline itself stays"
        );
    }
}

// --- Settings Editor (UI) (#612, #1555, #1587, #1655, #2904, #2906, #2907) -

/// An App over `tmp` whose user config lives in `cfg`, never the real one.
fn settings_editor_app(cfg: &std::path::Path, tmp: &std::path::Path) -> App {
    let mut app = App::new(tmp.to_path_buf()).unwrap();
    app.config_dir = cfg.to_path_buf();
    app.run_command(crate::widgets::command_palette::Command::OpenSettingsEditor);
    assert!(app.settings_editor.is_some(), "the editor opens");
    app
}

/// #1655: the user `config.json` the Settings editor test app reads.
fn user_config(cfg: &std::path::Path) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(cfg.join("config.json")).unwrap()).unwrap()
}

/// #1655: the selected Settings editor row.
fn selected_setting(app: &App) -> crate::settings_editor::Row {
    app.settings_editor
        .as_ref()
        .unwrap()
        .selected_row()
        .cloned()
        .unwrap()
}

/// A Settings editor app over `tmp` whose user config is `cfg`, with the
/// `work` profile active and setting the light theme.
fn settings_editor_app_in_profile(cfg: &std::path::Path, tmp: &std::path::Path) -> App {
    let work = cfg.join("profiles/work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(
        work.join("config.json"),
        "{\n  \"theme\": \"light\",\n  \"auto_save\": true\n}\n",
    )
    .unwrap();
    std::fs::write(cfg.join("config.json"), "{\n  \"auto_save\": false\n}\n").unwrap();
    let mut app = App::new(tmp.to_path_buf()).unwrap();
    app.config_dir = cfg.to_path_buf();
    app.settings_profile = Some(String::from("work"));
    app.run_command(crate::widgets::command_palette::Command::OpenSettingsEditor);
    assert!(app.settings_editor.is_some(), "the editor opens");
    app
}

fn settings_row(app: &App, key: &str) -> crate::settings_editor::Row {
    app.settings_editor
        .as_ref()
        .unwrap()
        .rows
        .iter()
        .find(|r| r.key == key)
        .cloned()
        .unwrap()
}

/// #612, #2904 & #2907: Settings editor writes user and allowed workspace
/// layers, refuses user-only keys in workspace, notes next-start settings on
/// save, and preserves comments when writing/resetting JSONC layer files.
#[test]
fn settings_editor_writes_user_workspace_and_commented_layers() {
    use crate::config_layers::LayerKind;
    use crate::widgets::editor::WhitespaceMode;

    // 1. User layer write + provenance + next-start notice.
    let cfg = tempfile::tempdir().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        cfg.path().join("config.json"),
        "{\n  \"auto_save\": false\n}\n",
    )
    .unwrap();
    std::fs::create_dir_all(tmp.path().join(".croft")).unwrap();
    std::fs::write(
        tmp.path().join(".croft/config.json"),
        "{ \"copy_on_select\": true }",
    )
    .unwrap();
    let mut app = settings_editor_app(cfg.path(), tmp.path());
    assert_eq!(
        settings_row(&app, "copy_on_select").layer,
        LayerKind::Workspace
    );
    type_keys(&mut app, "auto save");
    let row = selected_setting(&app);
    assert_eq!(row.key, "auto_save");
    assert_eq!(row.value, serde_json::json!(false));
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(
        user_config(cfg.path())["auto_save"],
        serde_json::json!(true)
    );
    assert!(app.auto_save, "applied to the live session");
    let row = selected_setting(&app);
    assert_eq!(row.value, serde_json::json!(true));
    assert_eq!(row.layer, LayerKind::User);

    app.write_setting("locale", serde_json::json!("de"));
    assert!(
        app.status
            .ends_with("it applies the next time croft starts"),
        "{}",
        app.status
    );
    app.write_setting("format_on_save", serde_json::json!(true));
    assert!(!app.status.contains("next time"), "{}", app.status);

    // 2. Workspace layer allows workspace keys and refuses user-only keys.
    let cfg = tempfile::tempdir().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let mut app = settings_editor_app(cfg.path(), tmp.path());
    app.handle_key(key(KeyCode::Tab, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(
        app.settings_editor.as_ref().unwrap().target,
        LayerKind::Workspace
    );
    type_keys(&mut app, "format on save");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    let ws: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(tmp.path().join(".croft/config.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(ws["format_on_save"], serde_json::json!(true));
    assert!(!cfg.path().join("config.json").exists());
    for _ in 0.."format on save".len() {
        app.handle_key(key(KeyCode::Backspace, KeyModifiers::NONE))
            .unwrap();
    }
    type_keys(&mut app, "sidebar auto hide");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(app.status.contains("user"), "{}", app.status);
    let ws = std::fs::read_to_string(tmp.path().join(".croft/config.json")).unwrap();
    assert!(!ws.contains("sidebar_auto_hide"), "{ws}");

    // 3. JSONC layer file with comments preserves comments across write and reset.
    let tmp = tempfile::tempdir().unwrap();
    let file = crate::config_layers::workspace_config_path(tmp.path());
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, crate::app::settings::SETTINGS_TEMPLATE).unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.open_settings_editor();
    app.settings_editor.as_mut().unwrap().target = LayerKind::Workspace;
    app.write_setting("render_whitespace", serde_json::json!("all"));
    assert!(
        app.status.starts_with("render_whitespace saved to"),
        "{}",
        app.status
    );
    assert_eq!(app.whitespace_mode, WhitespaceMode::All);
    assert!(
        std::fs::read_to_string(&file)
            .unwrap()
            .contains("// Your croft settings")
    );
    app.reset_setting("render_whitespace");
    assert!(
        app.status.starts_with("render_whitespace reset in"),
        "{}",
        app.status
    );
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains("// Your croft settings"), "{text}");
    assert!(!text.contains("render_whitespace"), "{text}");
}

/// #1655: Del resets toggled and numeric settings to default (dropping the key
/// while keeping siblings and workspace overrides), writes nothing when unset
/// in the target layer, and the UI marks non-default rows and advertises Del.
#[test]
fn settings_editor_del_resets_layers_and_marks_changed_rows() {
    use crate::config_layers::LayerKind;

    // 1. Del on an unset target layer writes nothing (user or workspace).
    let cfg = tempfile::tempdir().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let mut app = settings_editor_app(cfg.path(), tmp.path());
    type_keys(&mut app, "copy on select");
    app.handle_key(key(KeyCode::Delete, KeyModifiers::NONE))
        .unwrap();
    assert!(!cfg.path().join("config.json").exists());
    assert!(app.status.contains("not set"), "{}", app.status);
    std::fs::write(
        cfg.path().join("config.json"),
        "{ \"copy_on_select\": true }",
    )
    .unwrap();
    app.handle_key(key(KeyCode::Tab, KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Delete, KeyModifiers::NONE))
        .unwrap();
    assert!(!tmp.path().join(".croft/config.json").exists());
    assert_eq!(
        user_config(cfg.path())["copy_on_select"],
        serde_json::json!(true)
    );

    // 2. Non-default rows get a bullet; explicit defaults get none; footer shows Del reset.
    let cfg = tempfile::tempdir().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        cfg.path().join("config.json"),
        "{ \"auto_save\": true, \"auto_save_on_focus_change\": false }",
    )
    .unwrap();
    let mut app = settings_editor_app(cfg.path(), tmp.path());
    type_keys(&mut app, "auto save");
    let buf = draw_buffer(&mut app, 140, 50);
    let lines: Vec<String> = (0..buf.area.height)
        .map(|y| {
            (0..buf.area.width)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
        })
        .collect();
    let line_of = |needle: &str| {
        lines
            .iter()
            .find(|l| l.contains(needle))
            .unwrap_or_else(|| panic!("{needle:?} not drawn:\n{}", lines.join("\n")))
            .clone()
    };
    assert!(line_of("Esc close").contains("Del reset"));
    let changed = lines
        .iter()
        .find(|l| l.contains("Auto save ") && !l.contains("focus"))
        .cloned()
        .unwrap_or_default();
    assert!(changed.contains("\u{2022} Auto save "), "{changed}");
    assert!(!line_of("Auto save on focus change").contains('\u{2022}'));

    // 3. Del drops bool and number keys while keeping sibling settings.
    let cfg = tempfile::tempdir().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        cfg.path().join("config.json"),
        "{\n  \"auto_save_on_focus_change\": false,\n  \"copy_on_select\": true,\n  \"terminal_scrollback\": 5000,\n  \"auto_save\": true\n}\n",
    )
    .unwrap();
    let mut app = settings_editor_app(cfg.path(), tmp.path());
    type_keys(&mut app, "auto save on focus change");
    assert_eq!(selected_setting(&app).layer, LayerKind::User);
    app.handle_key(key(KeyCode::Delete, KeyModifiers::NONE))
        .unwrap();
    let written = user_config(cfg.path());
    assert!(written.get("auto_save_on_focus_change").is_none());
    assert_eq!(written["copy_on_select"], serde_json::json!(true));
    assert_eq!(selected_setting(&app).layer, LayerKind::Default);
    assert!(app.status.contains("reset"), "{}", app.status);

    app.open_settings_editor();
    type_keys(&mut app, "terminal scrollback");
    app.handle_key(key(KeyCode::Delete, KeyModifiers::NONE))
        .unwrap();
    assert!(user_config(cfg.path()).get("terminal_scrollback").is_none());
    let default = serde_json::to_value(crate::prefs::Prefs::default()).unwrap();
    assert_eq!(selected_setting(&app).value, default["terminal_scrollback"]);
    assert!(app.auto_save, "sibling key still applies");

    // 4. Resetting user value leaves workspace override in force.
    let cfg = tempfile::tempdir().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        cfg.path().join("config.json"),
        "{ \"copy_on_select\": false }",
    )
    .unwrap();
    std::fs::create_dir_all(tmp.path().join(".croft")).unwrap();
    std::fs::write(
        tmp.path().join(".croft/config.json"),
        "{ \"copy_on_select\": true }",
    )
    .unwrap();
    let mut app = settings_editor_app(cfg.path(), tmp.path());
    type_keys(&mut app, "copy on select");
    app.handle_key(key(KeyCode::Delete, KeyModifiers::NONE))
        .unwrap();
    assert!(user_config(cfg.path()).get("copy_on_select").is_none());
    let row = selected_setting(&app);
    assert_eq!(row.layer, LayerKind::Workspace);
    assert_eq!(row.value, serde_json::json!(true));
    assert!(
        std::fs::read_to_string(tmp.path().join(".croft/config.json"))
            .unwrap()
            .contains("copy_on_select")
    );
}

/// #1587 & #2906: with a profile active, Settings editor displays and writes
/// the profile's `config.json`, names the profile in its header, keeps the
/// shared machine-local `config.local.json`, and without a profile reads and
/// writes the default `config.json`.
#[test]
fn settings_editor_profiles_read_write_header_and_local_layer() {
    use crate::config_layers::LayerKind;
    let cfg = tempfile::tempdir().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let mut app = settings_editor_app_in_profile(cfg.path(), tmp.path());

    let theme = settings_row(&app, "theme");
    assert_eq!(theme.value, serde_json::json!("light"));
    assert_eq!(theme.layer, LayerKind::User);
    assert_eq!(
        settings_row(&app, "auto_save").value,
        serde_json::json!(true)
    );
    assert_eq!(
        app.settings_editor.as_ref().unwrap().profile.as_deref(),
        Some("work")
    );
    let text = draw_screen(&mut app, 140, 40);
    assert!(text.contains("profile work"), "{text}");

    type_keys(&mut app, "auto save");
    assert_eq!(selected_setting(&app).key, "auto_save");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    let work: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(cfg.path().join("profiles/work/config.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(work["auto_save"], serde_json::json!(false));
    assert_eq!(work["theme"], serde_json::json!("light"));
    assert_eq!(
        std::fs::read_to_string(cfg.path().join("config.json")).unwrap(),
        "{\n  \"auto_save\": false\n}\n"
    );
    assert!(!app.auto_save);
    assert_eq!(
        settings_row(&app, "theme").value,
        serde_json::json!("light")
    );

    // Machine-local `config.local.json` in config root still applies in a profile.
    std::fs::write(
        cfg.path().join("config.local.json"),
        r#"{ "format_on_save": true }"#,
    )
    .unwrap();
    let merged = app.merged_settings_here();
    assert!(merged.prefs.format_on_save);
    assert_eq!(
        crate::config_layers::layer_of(&merged.provenance, "format_on_save"),
        LayerKind::UserLocal
    );
    assert!(merged.chain.contains(&cfg.path().join("config.local.json")));

    // Without a profile active, Settings editor reads and writes default config.json.
    let cfg = tempfile::tempdir().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(cfg.path().join("profiles/work")).unwrap();
    std::fs::write(
        cfg.path().join("profiles/work/config.json"),
        "{ \"auto_save\": true }",
    )
    .unwrap();
    std::fs::write(
        cfg.path().join("config.json"),
        "{\n  \"auto_save\": false\n}\n",
    )
    .unwrap();
    let mut app = settings_editor_app(cfg.path(), tmp.path());
    assert_eq!(
        settings_row(&app, "auto_save").value,
        serde_json::json!(false)
    );
    type_keys(&mut app, "auto save");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(
        user_config(cfg.path())["auto_save"],
        serde_json::json!(true)
    );
    assert_eq!(
        std::fs::read_to_string(cfg.path().join("profiles/work/config.json")).unwrap(),
        "{ \"auto_save\": true }"
    );
    let text = draw_screen(&mut app, 140, 40);
    assert!(text.contains("Writing to user (config.json)"), "{text}");
}

/// #1555: numeric/string value prompts draw on top of the Settings editor,
/// reject non-numbers, accept trimmed numbers, unset optional numbers on empty
/// entry, and preserve explicitly empty strings like `review_ai_prefix`.
#[test]
fn settings_editor_value_prompts_validation_and_overlay_render() {
    use crate::widgets::input_prompt::InputPurpose;

    // 1. Number prompt renders on top, validates input, and saves trimmed number.
    let cfg = tempfile::tempdir().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let mut app = settings_editor_app(cfg.path(), tmp.path());
    type_keys(&mut app, "terminal scrollback");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(matches!(
        app.input_prompt.as_ref().map(|p| &p.purpose),
        Some(InputPurpose::SettingValue { key }) if key == "terminal_scrollback"
    ));
    type_keys(&mut app, "424242");
    assert!(draw_screen(&mut app, 120, 36).contains("424242"));
    app.close_input_prompt();
    app.submit_setting_value("terminal_scrollback", "lots");
    assert!(app.status.contains("number"), "{}", app.status);
    assert!(!cfg.path().join("config.json").exists());
    app.submit_setting_value("terminal_scrollback", " 5000 ");
    assert_eq!(
        user_config(cfg.path())["terminal_scrollback"],
        serde_json::json!(5000)
    );

    // 2. Unset optional number opens empty, saves number, and unsets on empty.
    let cfg = tempfile::tempdir().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let mut app = settings_editor_app(cfg.path(), tmp.path());
    type_keys(&mut app, "terminal rewind");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(matches!(
        app.input_prompt.as_ref().map(|p| &p.purpose),
        Some(InputPurpose::SettingValue { key }) if key == "terminal_rewind_mb"
    ));
    assert_eq!(app.input_prompt.as_ref().unwrap().value, "");
    app.close_input_prompt();
    app.submit_setting_value("terminal_rewind_mb", "500");
    assert_eq!(
        user_config(cfg.path())["terminal_rewind_mb"],
        serde_json::json!(500)
    );
    app.submit_setting_value("terminal_rewind_mb", "");
    assert!(user_config(cfg.path()).get("terminal_rewind_mb").is_none());

    // 3. Explicitly empty `review_ai_prefix` opens empty and stays `""` on confirm.
    let cfg = tempfile::tempdir().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        cfg.path().join("config.json"),
        "{\n  \"review_ai_prefix\": \"\"\n}\n",
    )
    .unwrap();
    let mut app = settings_editor_app(cfg.path(), tmp.path());
    type_keys(&mut app, "review_ai_prefix");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    let value = app
        .input_prompt
        .as_ref()
        .expect("text prompt")
        .value
        .clone();
    assert_eq!(value, "");
    app.close_input_prompt();
    app.submit_setting_value("review_ai_prefix", &value);
    assert_eq!(
        user_config(cfg.path())["review_ai_prefix"],
        serde_json::json!("")
    );
}

/// #1555: choice settings open a picker or step with Shift+Enter, even
/// when absent from `config.json`. Cancel leaves the file alone and invalid
/// choice values are refused without writing.
#[test]
fn settings_editor_choice_fields_and_invalid_values() {
    let cfg = tempfile::tempdir().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let mut app = settings_editor_app(cfg.path(), tmp.path());
    type_keys(&mut app, "locale");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(app.settings_editor.is_some(), "still in editor");
    let picker = app.list_picker.as_ref().expect("language choices");
    assert_eq!(picker.selected_row().unwrap().label, "System language");
    assert!(!app.popup_takes_the_mouse());
    assert!(!cfg.path().join("config.json").exists());
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(app.list_picker.is_none());
    assert_eq!(selected_setting(&app).key, "locale");
    assert!(!cfg.path().join("config.json").exists());
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    type_keys(&mut app, "de");
    assert_eq!(app.settings_editor.as_ref().unwrap().query, "locale");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    let lang = user_config(cfg.path())["locale"].clone();
    assert_eq!(lang, "de");
    assert_eq!(selected_setting(&app).value, lang);

    let cfg = tempfile::tempdir().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let mut app = settings_editor_app(cfg.path(), tmp.path());
    app.write_setting("code_scanning", serde_json::json!("enabled"));
    assert!(app.status.contains("can't be enabled"), "{}", app.status);
    assert!(!cfg.path().join("config.json").exists());
    type_keys(&mut app, "code scanning");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(app.input_prompt.is_none());
    assert!(app.list_picker.is_some());
    app.handle_key(key(KeyCode::Down, KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(
        user_config(cfg.path())["code_scanning"],
        serde_json::json!("on")
    );

    let cfg = tempfile::tempdir().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let mut app = settings_editor_app(cfg.path(), tmp.path());
    app.settings_editor
        .as_mut()
        .unwrap()
        .set_query(String::from("column_select_mode"));
    app.handle_settings_editor_key(key(KeyCode::Enter, KeyModifiers::SHIFT));
    assert_eq!(
        app.column_select_mode,
        crate::prefs::ColumnSelectMode::ShiftAlt,
        "{}",
        app.status
    );
    let text = std::fs::read_to_string(app.user_settings_dir().join("config.json")).unwrap();
    assert!(
        text.contains("\"column_select_mode\": \"shift_alt\""),
        "{text}"
    );
}

/// #1555: Ctrl+, finds the settings that have no quick toggle. All routes
/// use the editor's typed controls, even when the stored flag is negative.
#[test]
fn settings_hub_search_opens_typed_settings_and_positive_toggles() {
    for (query, expected) in [
        ("language", "locale"),
        ("files.exclude", "files_exclude"),
        ("search.exclude", "search_exclude"),
        ("scrollback", "terminal_scrollback"),
        ("save before", "disable_save_before_debug"),
    ] {
        let cfg = tempfile::tempdir().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.config_dir = cfg.path().to_path_buf();
        app.run_command(crate::widgets::command_palette::Command::OpenSettings);
        type_keys(&mut app, query);
        let row = app.list_picker.as_ref().unwrap().selected_row().unwrap();
        assert_eq!(row.id, format!("setting:{expected}"), "{query}");
        app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
            .unwrap();
        match expected {
            "locale" => assert_eq!(app.list_picker.as_ref().unwrap().title, "Language"),
            "terminal_scrollback" => assert!(app.input_prompt.is_some()),
            "disable_save_before_debug" => {
                assert!(!app.save_before_debug);
                assert_eq!(user_config(cfg.path())[expected], true);
                let row = selected_setting(&app);
                assert_eq!(row.label(&row.value), "Off");
                app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
                    .unwrap();
                assert!(app.save_before_debug);
                assert_eq!(user_config(cfg.path())[expected], false);
            }
            _ => {
                assert!(app.settings_editor.is_none());
                assert_eq!(
                    app.editor.path.as_deref(),
                    Some(cfg.path().join("config.json").as_path())
                );
            }
        }
    }
}

/// #1555: pressing Enter on a list setting opens the chosen layer's config file
/// (workspace or user) with the caret positioned on that key's line.
#[test]
fn settings_editor_list_settings_open_chosen_layer_at_key() {
    let cfg = tempfile::tempdir().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join(".croft")).unwrap();
    std::fs::write(
        tmp.path().join(".croft/config.json"),
        "{\n  \"auto_save\": true,\n  \"files_exclude\": [\"target\"]\n}\n",
    )
    .unwrap();
    let mut app = settings_editor_app(cfg.path(), tmp.path());
    app.handle_key(key(KeyCode::Tab, KeyModifiers::NONE))
        .unwrap();
    type_keys(&mut app, "files_exclude");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(app.settings_editor.is_none());
    let opened = app.editor.path.clone().unwrap();
    assert!(
        opened.ends_with(".croft/config.json"),
        "{}",
        opened.display()
    );
    assert_eq!(app.editor.cursor_row, 2, "on the key's line");
    assert!(app.status.contains("files exclude"), "{}", app.status);

    let cfg = tempfile::tempdir().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        cfg.path().join("config.json"),
        "{\n  \"theme\": \"dark\",\n  \"auto_save\": true,\n  \"search_exclude\": []\n}\n",
    )
    .unwrap();
    let mut app = settings_editor_app(cfg.path(), tmp.path());
    type_keys(&mut app, "search exclude");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    let opened = app.editor.path.clone().unwrap();
    assert_eq!(opened.file_name().unwrap(), "config.json");
    assert!(
        opened.starts_with(cfg.path()) || opened.starts_with(cfg.path().canonicalize().unwrap())
    );
    assert_eq!(app.editor.cursor_row, 3);
}

/// Non-NotFound read errors (such as invalid UTF-8) must abort `write_setting`
/// without overwriting or truncating the existing configuration file.
#[test]
fn write_setting_preserves_file_on_read_error() {
    let cfg = tempfile::tempdir().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = cfg.path().join("config.json");
    let invalid_utf8 = b"{\n  \"theme\": \"dark\",\n  \"note\": \"\xff\"\n}\n";
    std::fs::write(&cfg_path, invalid_utf8).unwrap();

    let mut app = settings_editor_app(cfg.path(), tmp.path());
    app.write_setting("save_before_debug", serde_json::json!("all"));

    assert_eq!(
        std::fs::read(&cfg_path).unwrap(),
        invalid_utf8,
        "existing config bytes must be preserved on read error"
    );
    assert!(
        app.status.contains("config.json"),
        "status must report the failed config read: {}",
        app.status
    );
}

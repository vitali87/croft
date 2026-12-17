//! The window chrome: side bars, the activity bar, panels, the status bar,
//! Zen Mode, splitters and Customize Layout.

use super::*;

// --- Narrow-window & layout permutation rendering ---------------------------

/// #1132, #1133: narrow frames render multi-pane editor splits and a scrolled
/// secondary side bar without panicking, and the panel tab strip paints again
/// once the window grows back.
#[test]
fn narrow_window_renders_splits_secondary_bar_and_recovers_panel_strip() {
    let tmp = tempfile::tempdir().unwrap();

    // #1133: two rows, then a normal height, still draws the panel tab strip.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    draw(&mut app, 100, 2);
    let term = draw_terminal(&mut app, 100, 30);
    let buf = term.backend().buffer();
    let rows: Vec<String> = (0..30)
        .map(|y| (0..100).map(|x| buf[(x, y)].symbol().to_string()).collect())
        .collect();
    assert!(
        rows.iter()
            .any(|r| r.contains("PROBLEMS") && r.contains("TERMINAL")),
        "panel tab strip must paint once room returns: {rows:#?}"
    );

    // #1132: editor groups that cannot all sit at their minimum width stay
    // inside the frame across five-way and two-way splits.
    let mut splits = app_with_open_file(tmp.path(), "api.py", "def f():\n    pass\n");
    draw(&mut splits, 80, 24);
    for _ in 0..4 {
        splits.split_editor();
        draw(&mut splits, 80, 24);
    }
    assert_eq!(splits.editor_layout.leaf_count(), 5);
    draw(&mut splits, 60, 20);
    draw(&mut splits, 22, 8);

    let mut two = app_with_open_file(tmp.path(), "b.py", "x = 1\n");
    two.split_editor();
    draw(&mut two, 22, 8);
    draw(&mut two, 20, 8);

    // #1132 (comment): the secondary side bar's OUTLINE scrollbar at narrow sizes.
    let src: String = (0..80)
        .map(|i| format!("def f{i}():\n    pass\n"))
        .collect();
    let mut outline = app_with_open_file(tmp.path(), "sessions.py", &src);
    outline.toggle_secondary_side_bar();
    for (w, h) in [(120, 35), (30, 9), (30, 24), (12, 9)] {
        draw(&mut outline, w, h);
    }
}

/// Exercises the real `render()` path across every Customize Layout permutation
/// (side bar position, chrome visibility, panel alignment, and Zen Mode) so no
/// branch writes out of bounds.
#[test]
fn render_survives_every_customize_layout_combination() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let aligns = [
        PanelAlignment::Left,
        PanelAlignment::Center,
        PanelAlignment::Right,
        PanelAlignment::Justify,
    ];
    for pos in [SideBarPosition::Left, SideBarPosition::Right] {
        for activity in [true, false] {
            for secondary in [true, false] {
                for status in [true, false] {
                    for align in aligns {
                        app.side_bar_position = pos;
                        app.activity_bar_visible = activity;
                        app.secondary_side_bar_visible = secondary;
                        app.status_bar_visible = status;
                        app.panel_alignment = align;
                        for (w, h) in [(120u16, 40u16), (40, 12)] {
                            draw(&mut app, w, h);
                        }
                    }
                }
            }
        }
    }
    app.toggle_zen_mode();
    draw(&mut app, 30, 8);
}

// --- Chrome tooltips, hover dwell & activity-bar geometry -------------------

/// Hovering activity icons arms and clears hints, compact chrome tooltips paint
/// clear of the activity-bar image column rather than clamped into the editor,
/// and sidebar header actions resolve per active view without leaking across views.
#[test]
fn chrome_tooltips_arm_per_view_and_paint_clear_of_activity_bar() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let mut term = draw_terminal(&mut app, 140, 50);

    // Resting on an activity icon arms its button hint; moving to inert space clears it.
    let icon = app.sidebar_areas.activity_icons[ActivityIcon::Search];
    let (cx, cy) = (icon.x + icon.width / 2, icon.y);
    app.on_mouse_moved(cx, cy, false);
    assert_eq!(
        app.ui_tooltip_label.as_deref(),
        Some("Search"),
        "hovering the Search activity-bar icon arms its hint label"
    );
    app.on_mouse_moved(cx, icon.y + 200, false);
    assert_eq!(app.ui_tooltip_label, None);

    // A compact chrome tooltip anchored at the sidebar paints near the sidebar
    // (not clamped into the editor) and clear of the activity-bar image columns.
    app.ui_tooltip = Some(crate::widgets::hover_popup::HoverPopup::new_compact(
        "Search".into(),
        (2, 6),
    ));
    term.draw(|f| app.render(f)).unwrap();
    let buf = term.backend().buffer();
    let popup_bg = app.theme.ui(Color::Rgb(0x1e, 0x21, 0x2a));
    let painted = (0..20).any(|x| (0..12).any(|y| buf[(x, y)].bg == popup_bg));
    assert!(
        painted,
        "the chrome tooltip must paint near its sidebar anchor, not be clamped into the editor"
    );
    let over_bar = (0..ACTIVITY_BAR_WIDTH).any(|x| (0..50).any(|y| buf[(x, y)].bg == popup_bg));
    assert!(
        !over_bar,
        "the tooltip must be shifted clear of the activity-bar image column"
    );

    // Sidebar header actions are tooltipped per view and go inert when another view shows.
    let cell = |x| Rect::new(x, 1, 2, 1);
    app.sidebar_view = SidebarView::Explorer;
    app.tree.header_new_file_btn = cell(20);
    app.tree.header_new_folder_btn = cell(23);
    app.tree.header_refresh_btn = cell(26);
    app.tree.header_collapse_btn = cell(29);
    app.tree.header_views_btn = cell(32);
    for (x, expected) in [
        (20, "New File"),
        (23, "New Folder"),
        (26, "Refresh Explorer"),
        (29, "Collapse Folders in Explorer"),
        (32, "Views and More Actions"),
    ] {
        assert_eq!(app.ui_tooltip_at(x, 1), Some(expected), "Explorer x={x}");
    }

    app.sidebar_view = SidebarView::Remote;
    app.remote.header_add_btn = cell(20);
    app.remote.header_refresh_btn = cell(23);
    assert_eq!(
        app.ui_tooltip_at(20, 1),
        Some("Open SSH Configuration File")
    );
    assert_eq!(app.ui_tooltip_at(23, 1), Some("Refresh"));

    app.sidebar_view = SidebarView::SourceControl;
    app.source_control.header_refresh_btn = cell(20);
    assert_eq!(app.ui_tooltip_at(20, 1), Some("Refresh"));

    app.sidebar_view = SidebarView::Explorer;
    assert_eq!(app.ui_tooltip_at(23, 1), Some("New Folder"));
}

/// A fresh tap on the same editor cell restarts the hover dwell so a dismissed
/// popup can be re-summoned without moving away first.
#[test]
fn a_second_tap_on_the_same_cell_rearms_the_dwell() {
    let (mut app, _tmp, col, row) = app_with_open_file_and_editor_cell();
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), col, row));
    app.hover.dwell.mark_fired();
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), col, row));
    assert!(
        app.hover
            .dwell
            .due(std::time::Instant::now() + HOVER_DELAY, HOVER_DELAY),
        "a fresh tap must restart the dwell even on the same cell"
    );
}

/// #2062: the activity-bar table preserves VS Code's icon order (with Run and
/// Debug between Source Control and Remote, and CodeQL omitted by default),
/// matches enum index order, and hit-tests every rendered icon with its label.
#[test]
fn activity_bar_icon_order_hit_testing_and_labels() {
    let bar = Rect::new(0, 3, ACTIVITY_BAR_WIDTH, 40);
    let tops: Vec<(ActivityIcon, u16)> = ActivityIcon::ALL
        .into_iter()
        .filter_map(|icon| {
            icon.slot()
                .map(|slot| (icon, activity_view_block(bar, slot).y))
        })
        .collect();
    assert_eq!(
        tops,
        [
            (ActivityIcon::Explorer, 4),
            (ActivityIcon::Search, 6),
            (ActivityIcon::SourceControl, 8),
            (ActivityIcon::Remote, 12),
            (ActivityIcon::RunDebug, 10),
            (ActivityIcon::Extensions, 14),
            (ActivityIcon::Testing, 16),
            (ActivityIcon::CodeQL, 18),
        ]
    );
    for (index, icon) in ActivityIcon::ALL.into_iter().enumerate() {
        assert_eq!(icon as usize, index, "{icon:?} is stored where it is drawn");
    }

    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    draw(&mut app, 120, 40);
    let scm = app.sidebar_areas.activity_icons[ActivityIcon::SourceControl];
    let run = app.sidebar_areas.activity_icons[ActivityIcon::RunDebug];
    let rem = app.sidebar_areas.activity_icons[ActivityIcon::Remote];
    assert!(run.height > 0, "run-debug icon must claim a non-zero block");
    assert!(
        scm.y < run.y && run.y < rem.y,
        "run-debug must sit between source-control and remote: scm={} run={} rem={}",
        scm.y,
        run.y,
        rem.y
    );

    let names: Vec<(ActivityIcon, &str)> = ActivityIcon::ALL
        .into_iter()
        .filter(|&icon| app.sidebar_areas.activity_icons[icon].width > 0)
        .map(|icon| {
            let block = app.sidebar_areas.activity_icons[icon];
            assert_eq!(app.activity_icon_at(block.x, block.y), Some(icon));
            (icon, icon.label())
        })
        .collect();
    assert_eq!(
        names,
        [
            (ActivityIcon::Explorer, "Explorer"),
            (ActivityIcon::Search, "Search"),
            (ActivityIcon::SourceControl, "Source Control"),
            (ActivityIcon::Remote, "Remote"),
            (ActivityIcon::RunDebug, "Run and Debug"),
            (ActivityIcon::Extensions, "Extensions"),
            (ActivityIcon::Testing, "Testing"),
            (ActivityIcon::Sponsor, "Sponsor croft"),
            (ActivityIcon::Settings, "Manage"),
        ],
        "CodeQL is not added by default, so it has no block"
    );
}

// --- Panel focus, preview tabs, chords & pair lock --------------------------

/// Negative: opening a location from a panel (a search hit, a problem) is
/// not a code navigation from the tab, so a preview tab is still replaced
/// as before.
#[test]
fn a_panel_open_still_replaces_the_preview_tab() {
    let (_tmp, mut app, mc, main, mh) = preview_nav_fixture();
    app.editor.open_preview(&main).unwrap();
    app.open_at(&mh, 1, 0).unwrap();
    assert_eq!(open_tab_paths(&app), [mc, mh]);
}

/// Hiding a maximized terminal via Ctrl+J clears maximize so reopening restores
/// the normal editor+terminal split rather than a stuck maximized terminal.
#[test]
fn ctrl_j_clears_maximize_when_hiding_terminal() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let max_chord = key(
        KeyCode::Char('J'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    );
    let toggle_chord = key(KeyCode::Char('j'), KeyModifiers::CONTROL);
    app.handle_key(max_chord).unwrap();
    assert!(app.terminal_maximized);
    app.handle_key(toggle_chord).unwrap();
    assert!(!app.show_terminal, "Ctrl+J hides the terminal");
    assert!(
        !app.terminal_maximized,
        "hiding the terminal also clears maximize"
    );
    app.handle_key(toggle_chord).unwrap();
    assert!(app.show_terminal, "Ctrl+J reshows the terminal");
    assert!(
        !app.terminal_maximized,
        "reopened terminal stays in normal split, not maximized"
    );
}

/// #2951: a `croft://` link that lands on the terminal shows a panel that
/// started hidden (`layout.hide_terminal_on_start`, `--zen`), while landing on
/// the editor leaves a hidden panel hidden.
#[test]
fn a_link_landing_on_the_terminal_shows_a_hidden_panel() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.show_terminal = false;
    app.bottom_panel_tab = BottomPanelTab::Problems;
    app.land_launch_focus("terminal");
    assert!(app.show_terminal, "the panel is shown");
    assert!(app.focus == Pane::Terminal, "the terminal has focus");
    assert_eq!(app.bottom_panel_tab, BottomPanelTab::Terminal);

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.show_terminal = false;
    app.land_launch_focus("editor");
    assert!(!app.show_terminal);
    assert!(app.focus == Pane::Editor, "the editor has focus");
}

/// Guard (#843): the shell keeps `Ctrl`+`K` only while it has the keyboard.
/// With the bottom panel on PROBLEMS the focused panel is not a shell, so
/// `Ctrl`+`K` leads there as in any other pane.
#[cfg(not(target_os = "macos"))]
#[test]
fn ctrl_k_leads_from_the_panel_while_it_shows_problems() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.bottom_panel_tab = BottomPanelTab::Problems;
    app.focus_pane(Pane::Terminal);
    app.handle_key(key(KeyCode::Char('k'), KeyModifiers::CONTROL))
        .unwrap();
    assert!(app.cmd_k_leader.is_some());
}

/// A window whose spawn FAILED must not keep the workspace's single-host
/// lock: it cannot host, so holding the flock only blocks the window that
/// can. The failed spawner un-appoints itself and releases; the next window
/// acquires and seats.
#[test]
fn a_failed_spawner_releases_the_lock_so_another_window_can_host() {
    use std::time::{Duration, Instant};
    let tmp = tempfile::tempdir().unwrap();
    let socket = tmp.path().join("collab.sock");
    let lock_path = tmp.path().join("host.lock");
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
    let record = crate::session::PairRecord {
        model: None,
        name: "nav".into(),
        enabled: true,
        task: None,
        provider: None,
        base_url: None,
        context: None,
        tuning: Default::default(),
    };

    let mut a = App::new(tmp.path().to_path_buf()).unwrap();
    a.pair.record_path = tmp.path().join("a.pair.json");
    a.pair.socket = socket.clone();
    a.pair.host_lock_path = lock_path.clone();
    a.pair.spawn_override = Some(Box::new(|_| anyhow::bail!("claude is broken")));
    crate::session::write_pair_record(&a.pair.record_path, &record).unwrap();
    a.pair.last_check = None;
    a.maybe_seat_navigator();
    assert!(a.pair.host.is_none());
    assert!(
        a.pair.navigator_down,
        "the failure latches, no 1s retry storm"
    );
    assert!(
        a.pair.host_lock.is_none(),
        "a window that cannot host must release the lock"
    );
    assert!(
        a.collab.config.is_none(),
        "the same-tick self-appointment is undone with it"
    );

    let mut b = App::new(tmp.path().to_path_buf()).unwrap();
    b.pair.record_path = tmp.path().join("b.pair.json");
    b.pair.socket = socket;
    b.pair.host_lock_path = lock_path;
    b.pair.spawn_override = Some(Box::new(local_test_spawn));
    crate::session::write_pair_record(&b.pair.record_path, &record).unwrap();
    b.pair.last_check = None;
    b.maybe_seat_navigator();
    assert!(
        b.pair.host.is_some(),
        "the working window must be able to host: {}",
        b.status
    );
}

// --- Async chrome icon baking & image-overlay eviction ----------------------

/// A bake input for an 8x16-pixel cell on a Kitty-protocol terminal.
fn kitty_chrome_bake_input() -> ChromeBakeInput {
    ChromeBakeInput {
        protocol: crate::iterm2_inline::InlineImageProtocol::Kitty,
        cell: (8, 16),
        is_tmux: false,
        icon_bg: ::image::Rgba([0x1e, 0x1e, 0x1e, 0xff]),
        icon_ink: crate::iterm2_inline::IconInk::default(),
        sponsor_ink: crate::iterm2_inline::IconInk::default(),
    }
}

/// Bake `input` and wait for its pictures to go up.
fn bake_chrome_and_wait(app: &mut App, input: ChromeBakeInput) {
    app.start_chrome_bake(input);
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(3),
        "the activity-bar icon bake to land",
        || app.poll_chrome_bake(),
    );
}

/// #1973: activity-bar icons and panel illustrations bake off the UI thread
/// with codicon glyphs standing in until they land; a theme switch evicts the
/// old theme's icons immediately; and a newer bake supersedes an in-flight one.
#[test]
fn chrome_icons_bake_async_supersede_and_evict_on_theme_switch() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.inline_protocol = crate::iterm2_inline::InlineImageProtocol::Kitty;
    app.cell_pixel = Some((8, 16));
    app.start_chrome_bake(kitty_chrome_bake_input());
    assert!(
        !app.overlays.activity.has_images(),
        "the caller waited for the icon bake"
    );
    let term = draw_terminal(&mut app, 100, 40);
    let bar: String = (0..40)
        .flat_map(|y| (0..ACTIVITY_BAR_WIDTH).map(move |x| (x, y)))
        .map(|(x, y)| term.backend().buffer()[(x, y)].symbol().to_string())
        .collect();
    assert!(
        bar.contains(crate::icons::ACTIVITY_EXPLORER),
        "the bar must draw its glyphs while the icons bake: {bar:?}"
    );
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(3),
        "the activity-bar icon bake to land",
        || app.poll_chrome_bake(),
    );
    assert!(app.overlays.activity.has_images());
    assert!(app.overlays.activity.dirty(), "the icons are due on screen");
    assert!(app.overlays.run_debug.has_image());
    assert!(app.overlays.ssh.has_image());

    // Theme switch takes the old theme's icons down at once and evicts them.
    let _ = app.consume_activity_image_clear();
    let light = ChromeBakeInput {
        icon_bg: ::image::Rgba([0xf3, 0xf3, 0xf3, 0xff]),
        ..kitty_chrome_bake_input()
    };
    app.start_chrome_bake(light);
    assert!(
        !app.overlays.activity.has_images(),
        "the old theme's icons stayed up while the new ones baked"
    );
    assert!(!app.overlays.run_debug.has_image());
    assert!(
        app.consume_activity_image_clear(),
        "the old icons must be evicted from the screen, not just forgotten"
    );
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(3),
        "the new theme's icons to land",
        || app.poll_chrome_bake(),
    );
    assert!(app.overlays.activity.has_images());

    // A newer bake supersedes one still running so only one set ever lands.
    let mut replacing = App::new(tmp.path().to_path_buf()).unwrap();
    replacing.start_chrome_bake(kitty_chrome_bake_input());
    replacing.start_chrome_bake(kitty_chrome_bake_input());
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(3),
        "the activity-bar icon bake to land",
        || replacing.poll_chrome_bake(),
    );
    assert!(replacing.overlays.activity.has_images());
    assert!(
        !replacing.poll_chrome_bake(),
        "a second set of icons went up"
    );
}

/// A font zoom on Kitty rescales the icons in their cells, so they stay up
/// until the ones for the new cell size land; on sixel a picture is sized
/// in pixels and would outgrow its cells (#1843), so it comes down at once.
#[test]
fn a_cell_size_change_takes_icons_down_only_on_sixel() {
    for (protocol, stays) in [
        (crate::iterm2_inline::InlineImageProtocol::Kitty, true),
        (crate::iterm2_inline::InlineImageProtocol::Sixel, false),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        let input = ChromeBakeInput {
            protocol,
            ..kitty_chrome_bake_input()
        };
        bake_chrome_and_wait(&mut app, input);
        app.start_chrome_bake(ChromeBakeInput {
            cell: (10, 20),
            ..input
        });
        assert_eq!(
            app.overlays.activity.has_images(),
            stays,
            "{protocol:?}: icons {} while the new cell size baked",
            if stays { "came down" } else { "stayed up" }
        );
    }
}

/// `on_resize` arms one-shot activity-image clear and unconditional full text
/// repaint latches (even on Kitty), and shifted icon positions within a flush
/// arm the same one-shot clear to prevent ghosted bitmaps.
#[test]
fn resize_and_icon_shift_arm_one_shot_clear_and_repaint_latches() {
    use crate::iterm2_inline::InlineImageProtocol;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.overlays.activity.set_images(empty_activity_images());
    assert!(
        !app.consume_resize_repaint(),
        "no repaint owed before any resize"
    );

    app.on_resize();
    assert!(
        app.consume_activity_image_clear(),
        "resize must arm a one-shot clear to evict stale activity icons"
    );
    assert!(
        !app.consume_activity_image_clear(),
        "activity-image clear latch must be one-shot"
    );
    assert!(
        app.overlays.activity.dirty(),
        "resize must mark icons dirty so post-draw flush re-emits them"
    );
    assert!(
        app.consume_resize_repaint(),
        "WINCH must force a full text repaint"
    );
    assert!(
        !app.consume_resize_repaint(),
        "resize repaint latch must be one-shot"
    );

    // Move detection inside the flush arms one-shot clear only when positions shift.
    let place = |app: &mut App, base: u16| {
        for (i, icon) in [
            ActivityIcon::Explorer,
            ActivityIcon::Search,
            ActivityIcon::SourceControl,
            ActivityIcon::Remote,
            ActivityIcon::RunDebug,
            ActivityIcon::Extensions,
            ActivityIcon::Testing,
        ]
        .into_iter()
        .enumerate()
        {
            app.sidebar_areas.activity_icons[icon] = Rect::new(0, base + (i as u16) * 2, 2, 1);
        }
    };
    place(&mut app, 2);
    app.overlays.activity.mark_dirty();
    app.flush_activity_image_overlays(&[]);
    assert!(
        !app.consume_activity_image_clear(),
        "first emit has no prior positions, so it must not arm a clear"
    );
    place(&mut app, 3);
    app.overlays.activity.mark_dirty();
    app.flush_activity_image_overlays(&[]);
    assert!(
        app.consume_activity_image_clear(),
        "shifted icons must arm a one-shot clear"
    );
    assert!(!app.consume_activity_image_clear());

    // Kitty skips image eviction wipes, so WINCH must still arm its full text repaint.
    app.inline_protocol = InlineImageProtocol::Kitty;
    assert!(!app.consume_resize_repaint());
    app.on_resize();
    assert!(
        app.consume_resize_repaint(),
        "WINCH must force full text repaint on Kitty as well"
    );
    assert!(!app.consume_resize_repaint());
}

/// Activity icons beside a centered modal keep emitting, whereas icons
/// intersected by a modal on a narrow terminal are suppressed so they cannot
/// ghost over modal text.
#[test]
fn activity_icons_stay_visible_beside_modal_and_suppress_when_covered() {
    let tmp = tempfile::tempdir().unwrap();

    // Wide terminal (120x40): centered F1 shortcuts modal leaves the activity bar uncovered.
    let mut wide = App::new(tmp.path().to_path_buf()).unwrap();
    wide.overlays.activity.set_images(dummy_activity_images());
    let mut term = draw_terminal(&mut wide, 120, 40);
    let before = wide.pending_activity_image_overlays().len();
    assert_eq!(
        before, 12,
        "precondition: 7 view icons + sponsor heart + settings gear + 3 layout toolbar icons"
    );
    wide.handle_key(key(KeyCode::F(1), KeyModifiers::NONE))
        .unwrap();
    term.draw(|f| wide.render(f)).unwrap();
    assert_eq!(
        wide.pending_activity_image_overlays().len(),
        before,
        "uncovered far-left activity icons must keep re-emitting beside the centered modal"
    );

    // Narrow terminal (40x40): centered modal reaches column 0 and suppresses covered icons.
    let mut narrow = App::new(tmp.path().to_path_buf()).unwrap();
    narrow.overlays.activity.set_images(dummy_activity_images());
    let mut term = draw_terminal(&mut narrow, 40, 40);
    let before = narrow.pending_activity_image_overlays().len();
    narrow
        .handle_key(key(KeyCode::F(1), KeyModifiers::NONE))
        .unwrap();
    term.draw(|f| narrow.render(f)).unwrap();
    let during = narrow.pending_activity_image_overlays().len();
    assert!(
        during < before || before == 0,
        "icons intersecting the modal must be suppressed: before={before}, during={during}"
    );
}

/// #682: small chrome images go out when new, changed, moved, back from
/// hiding, or (iTerm2) repainted around; not on every frame.
#[test]
fn a_chrome_image_is_sent_only_when_it_could_be_missing() {
    use crate::iterm2_inline::InlineImageProtocol;
    use ratatui::buffer::Buffer;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let at = Rect::new(2, 2, 3, 1);
    let mut buf = Buffer::empty(Rect::new(0, 0, 20, 10));
    app.inline_protocol = InlineImageProtocol::ITerm2;
    assert!(app.chrome_image_due("k", "img", at, &buf), "new");
    app.end_chrome_flush();
    assert!(
        !app.chrome_image_due("k", "img", at, &buf),
        "unchanged frame"
    );
    app.end_chrome_flush();
    assert!(app.chrome_image_due("k", "img2", at, &buf), "changed");
    assert!(
        app.chrome_image_due("k", "img2", Rect::new(3, 2, 3, 1), &buf),
        "moved"
    );
    app.end_chrome_flush();
    buf[(2, 2)].set_symbol("x");
    assert!(
        app.chrome_image_due("k", "img2", Rect::new(3, 2, 3, 1), &buf),
        "a neighbour repainted on iTerm2"
    );
    app.end_chrome_flush();
    app.end_chrome_flush();
    assert!(
        app.chrome_image_due("k", "img2", Rect::new(3, 2, 3, 1), &buf),
        "back after a frame hidden"
    );
    app.end_chrome_flush();
    app.inline_protocol = InlineImageProtocol::Kitty;
    assert!(app.chrome_image_due("k", "img2", Rect::new(3, 2, 3, 1), &buf));
    app.end_chrome_flush();
    buf[(2, 3)].set_symbol("y");
    assert!(
        !app.chrome_image_due("k", "img2", Rect::new(3, 2, 3, 1), &buf),
        "Kitty ignores neighbours"
    );
}

// --- Theme rendering: Light, Loch, Presentability & panel chrome ------------

/// #225, #1940: activity-bar rendering stays legible on Croft Light (distinct
/// selected/inactive ink), steps muted -> text -> strong with a tinted unsaved
/// badge on Croft Loch, and leaves the sponsor heart's rows clear for its baked image.
#[test]
fn activity_bar_theme_rendering_on_light_and_loch() {
    let tmp = tempfile::tempdir().unwrap();
    let find_glyph = |buf: &ratatui::buffer::Buffer, glyph: char| {
        (0..40u16)
            .flat_map(|y| (0..4u16).map(move |x| (x, y)))
            .find(|&(x, y)| buf[(x, y)].symbol() == glyph.to_string())
            .map(|(x, y)| ((x, y), buf[(x, y)].clone()))
            .unwrap_or_else(|| panic!("the activity bar must paint {glyph:?}"))
    };

    // #225: Croft Light selected icon wears activityBar.foreground, distinct from inactive and bg.
    let mut light_app = App::new(tmp.path().to_path_buf()).unwrap();
    let light = crate::theme::Theme::from_id("light");
    light_app.apply_theme(light);
    let buf = draw_buffer(&mut light_app, 120, 40);
    let (_, selected) = find_glyph(&buf, crate::icons::ACTIVITY_EXPLORER);
    let (_, resting) = find_glyph(&buf, crate::icons::ACTIVITY_SEARCH);
    assert_eq!(selected.fg, light.activity_icon_active());
    assert_eq!(resting.fg, light.activity_icon_inactive());
    assert_ne!(selected.fg, resting.fg);
    assert_ne!(selected.fg, selected.bg);

    // Croft Loch: muted resting icons, body-text hover, strong selected beside
    // accent pill, no bold glyphs, and an accent-tinted unsaved count badge.
    let (mut loch_app, _) = app_with_unsaved_file(tmp.path());
    let t = crate::theme::tones(loch_app.theme).expect("Croft Loch is the default");
    let mut term = draw_terminal(&mut loch_app, 120, 40);
    let search = loch_app.sidebar_areas.activity_icons[ActivityIcon::Search];
    loch_app.handle_mouse(mouse(MouseEventKind::Moved, search.x + 1, search.y));
    term.draw(|frame| loch_app.render(frame)).unwrap();
    let buf = term.backend().buffer();
    let ((ex, ey), selected) = find_glyph(buf, crate::icons::ACTIVITY_EXPLORER);
    let (_, hovered) = find_glyph(buf, crate::icons::ACTIVITY_SEARCH);
    let (_, resting) = find_glyph(buf, crate::icons::ACTIVITY_EXTENSIONS);
    assert_eq!(selected.fg, t.strong());
    assert_eq!(hovered.fg, t.text());
    assert_eq!(resting.fg, t.muted());
    for cell in [&selected, &hovered, &resting] {
        assert!(!cell.modifier.contains(Modifier::BOLD), "no bold glyphs");
    }
    let pill = &buf[(0, ey)];
    assert_eq!((pill.symbol(), pill.fg), ("\u{258e}", t.accent()));
    let badge = &buf[(ex + 1, ey + 1)];
    assert_eq!(badge.symbol(), "1");
    let fill = crate::gradient::rgb_color(lerp_rgb(t.chrome, t.accent, 0.22));
    assert_eq!(badge.bg, fill, "a tint of the accent, not the accent");
    assert!(!badge.modifier.contains(Modifier::BOLD));

    // #1940: Croft Loch fills gaps with chrome while leaving sponsor heart rows to its image.
    let mut img_app = App::new(tmp.path().to_path_buf()).unwrap();
    img_app.apply_theme(crate::theme::Theme::from_id("loch"));
    img_app
        .overlays
        .activity
        .set_images(ActivityBarImages::default());
    let buf = draw_buffer(&mut img_app, 120, 40);
    let chrome = crate::theme::Theme::from_id("loch")
        .surfaces()
        .unwrap()
        .chrome();
    let heart = img_app.sidebar_areas.activity_icons[ActivityIcon::Sponsor];
    assert!(!heart.is_empty(), "a 40-row bar has room for the heart");
    for y in heart.top()..heart.bottom() {
        assert_ne!(
            buf[(heart.x, y)].bg,
            chrome,
            "heart row {y} left to its image"
        );
    }
    let above = heart.top() - 1;
    let last_view = img_app.sidebar_areas.activity_icons[ActivityIcon::Testing].bottom();
    assert!(
        above >= last_view.max(img_app.sidebar_areas.activity_icons[ActivityIcon::CodeQL].bottom())
    );
    assert_eq!(
        buf[(heart.x, above)].bg,
        chrome,
        "the gap above the heart is chrome"
    );
}

/// Croft Loch paints the workbench as surfaces on exactly the layout every
/// other theme gets: the same side bar and tree rects as Croft Black, no
/// line box in the side bar or the panel, the side bar and status bar on
/// chrome, and a hairline seam where the side bar meets the editor column.
#[test]
fn croft_loch_paints_surfaces_on_croft_blacks_layout() {
    let render = |id: &str| {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.apply_theme(crate::theme::Theme::from_id(id));
        let buf = draw_buffer(&mut app, 120, 40);
        let side = app.last_sidebar_area.expect("the side bar is shown");
        let panel = app.terminals[0].last_area;
        (side, app.tree.last_inner, panel, buf)
    };
    let (side, tree, panel, black) = render("black");
    let (loch_side, loch_tree, loch_panel, buf) = render("loch");
    assert_eq!((loch_side, loch_tree, loch_panel), (side, tree, panel));
    assert!(!panel.is_empty(), "the terminal panel is painted");
    let boxed = |r: Rect, b: &ratatui::buffer::Buffer| {
        (r.top()..r.bottom())
            .flat_map(|y| (r.left()..r.right()).map(move |x| (x, y)))
            .filter(|&(x, y)| {
                "\u{250c}\u{2510}\u{2500}\u{2502}\u{2501}\u{2503}\u{256d}\u{256e}\u{2570}\u{256f}"
                    .contains(b[(x, y)].symbol())
            })
            .count()
    };
    assert!(boxed(side, &black) > 0 && boxed(panel, &black) > 0);
    assert_eq!(boxed(side, &buf), 0, "no box in Croft Loch's side bar");
    assert_eq!(boxed(panel, &buf), 0, "no box around Croft Loch's terminal");
    let s = crate::theme::Theme::from_id("loch").surfaces().unwrap();
    let seam = (side.top()..side.bottom())
        .map(|y| &buf[(side.right() - 1, y)])
        .filter(|c| c.symbol() == "\u{2595}" && c.fg == s.hairline())
        .count();
    assert!(
        seam > side.height as usize / 2,
        "a hairline down the side bar's edge"
    );
    assert_eq!(buf[(side.x + 2, side.bottom() - 2)].bg, s.chrome());
    assert_eq!(buf[(60, 39)].bg, s.chrome(), "the status bar is chrome");
}

/// Croft Loch panel chrome: active tab underline hugs the word (not pad spaces),
/// tabs step muted -> text (hover) -> strong with accent underline and align to
/// the shell column, panes draw a top hairline or accent lip on focus, and the
/// Command Palette scrim sinks the active tab's underline along with the backdrop.
#[test]
fn croft_loch_panel_tabs_underline_scrim_and_top_edge() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let t = crate::theme::tones(app.theme).expect("Croft Loch is the default");
    app.focus_pane(Pane::Editor);
    let mut term = draw_terminal(&mut app, 140, 50);

    let top = |term: &ratatui::Terminal<ratatui::backend::TestBackend>, x: u16, y: u16| {
        let c = &term.backend().buffer()[(x, y)];
        (c.symbol().to_string(), c.fg)
    };

    // Active TERMINAL underline hugs the word only, not the leading/trailing pad spaces.
    {
        let tab = app.panel_hits.terminal_tab;
        let buf = term.backend().buffer();
        let underlined = (tab.x..tab.x + tab.width)
            .filter(|&x| buf[(x, tab.y)].modifier.contains(Modifier::UNDERLINED))
            .count();
        assert_eq!(
            underlined,
            "TERMINAL".len(),
            "underline spans only the word"
        );
        assert!(!buf[(tab.x, tab.y)].modifier.contains(Modifier::UNDERLINED));
        assert!(
            !buf[(tab.x + tab.width - 1, tab.y)]
                .modifier
                .contains(Modifier::UNDERLINED)
        );
    }

    // Unfocused terminal top edge is the hairline.
    let pane = app.terminals[0].last_area;
    assert_eq!(
        top(&term, pane.x + 4, pane.y),
        ("\u{2594}".to_string(), t.hairline()),
        "an unfocused pane's top edge is the hairline"
    );

    // Hovering OUTPUT lifts it to body text while active stays strong and rest muted.
    let out = app.panel_hits.output_tab;
    app.handle_mouse(mouse(MouseEventKind::Moved, out.x + 2, out.y));
    term.draw(|f| app.render(f)).unwrap();
    {
        let buf = term.backend().buffer();
        let word = |r: Rect| {
            (r.x..r.right())
                .map(|x| &buf[(x, r.y)])
                .find(|c| c.symbol() != " ")
                .unwrap()
                .clone()
        };
        let active = word(app.panel_hits.terminal_tab);
        assert_eq!(active.fg, t.strong());
        assert!(!active.modifier.contains(Modifier::BOLD));
        assert!(active.modifier.contains(Modifier::UNDERLINED));
        assert_eq!(active.underline_color, t.accent());
        assert_eq!(word(app.panel_hits.output_tab).fg, t.text());
        assert_eq!(word(app.panel_hits.ports_tab).fg, t.muted());
        let first = app.panel_hits.problems_tab;
        assert_eq!(buf[(first.x, first.y)].symbol(), "P", "no leading pad");
        assert_eq!(first.x, app.terminals[0].last_inner.x);
    }

    // Focused terminal shows the accent lip; unfocused PROBLEMS draws the hairline.
    app.focus_pane(Pane::Terminal);
    term.draw(|f| app.render(f)).unwrap();
    assert_eq!(
        top(&term, pane.x, pane.y),
        ("\u{2594}".to_string(), t.accent()),
        "the focused pane's lip starts in the accent"
    );
    app.set_bottom_panel_tab(BottomPanelTab::Problems);
    app.focus_pane(Pane::Editor);
    term.draw(|f| app.render(f)).unwrap();
    let view = app.problems.last_area;
    assert_eq!(
        top(&term, view.x, view.y),
        ("\u{2594}".to_string(), t.hairline()),
        "PROBLEMS draws the same edge"
    );

    // Behind a Command Palette scrim, the active panel tab's accent underline sinks.
    app.set_bottom_panel_tab(BottomPanelTab::Terminal);
    app.open_command_palette();
    app.command_palette
        .as_mut()
        .unwrap()
        .set_query("toggle terminal");
    term.draw(|f| app.render(f)).unwrap();
    let card = app.command_palette.as_ref().unwrap().last_rect;
    let tab = app.panel_hits.terminal_tab;
    assert!(
        card.intersection(tab).is_empty(),
        "the tab is behind the scrim: {card:?} / {tab:?}"
    );
    let buf = term.backend().buffer();
    let word = (tab.x..tab.right())
        .map(|x| &buf[(x, tab.y)])
        .find(|c| c.symbol() != " ")
        .unwrap();
    assert!(word.modifier.contains(Modifier::UNDERLINED));
    assert_ne!(word.underline_color, t.accent(), "no full-strength teal");
    let Color::Rgb(r, g, b) = word.bg else {
        panic!("the scrim leaves an RGB fill: {:?}", word.bg);
    };
    let sunk = lerp_rgb(t.accent, (r, g, b), 0.58);
    assert_eq!(
        word.underline_color,
        crate::gradient::rgb_color(sunk),
        "the underline sinks as far as the title's ink does"
    );
}

/// Croft Present bathes every pane's resting background (activity bar,
/// side bar, editor, bottom panel, status bar) in a continuous top-left teal
/// to bottom-right warm amber radial glow, keeps hairline seams legible over
/// the glow, and floats modals crisply on their raised surface.
#[test]
fn croft_present_paints_ambient_glow_across_all_panes_and_keeps_modals_crisp() {
    let tmp = tempfile::tempdir().unwrap();
    let sample = tmp.path().join("demo.rs");
    std::fs::write(&sample, "fn main() {\n    println!(\"hello\");\n}\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.apply_theme(crate::theme::Theme::from_id("present"));
    assert!(app.open_file_at_launch(&sample));
    app.show_terminal = true;
    app.bottom_panel_tab = BottomPanelTab::Problems;

    let mut term = draw_terminal(&mut app, 120, 40);
    let buf = term.backend().buffer().clone();

    let rgb = |x: u16, y: u16| match buf[(x, y)].bg {
        Color::Rgb(r, g, b) => (r, g, b),
        other => panic!("expected Rgb bg at ({x},{y}), got {other:?}"),
    };
    let s = app.theme.surfaces().unwrap();

    // Activity bar & Explorer top-left catch the cool teal glow (G, B > R).
    let act_tl = rgb(1, 0);
    let side_tl = rgb(10, 0);
    assert!(
        act_tl.1 > s.chrome.1 && act_tl.1 > act_tl.0,
        "activity bar TL glows teal: {act_tl:?}"
    );
    assert!(
        side_tl.1 > s.chrome.1 && side_tl.1 > side_tl.0,
        "sidebar TL glows teal: {side_tl:?}"
    );

    // Hairline seam in the top-left corner lifts with the glow.
    let Color::Rgb(sr, sg, sb) = buf[(4, 0)].fg else {
        panic!("expected Rgb seam fg");
    };
    assert!(
        sg > side_tl.1 && sb > side_tl.2 && sr > side_tl.0,
        "TL seam ({sr},{sg},{sb}) stays brighter than glowing chrome {side_tl:?}"
    );

    // Editor top-left catches the teal spillover; editor center stays obsidian.
    let ed_tl = rgb(38, 4);
    let ed_mid = rgb(85, 14);
    assert!(
        ed_tl.1 > ed_tl.0 && ed_tl.1 > 4,
        "editor TL glows teal: {ed_tl:?}"
    );
    assert!(
        ed_mid.0 <= 2 && ed_mid.1 <= 2 && ed_mid.2 <= 2,
        "editor center stays calm obsidian: {ed_mid:?}"
    );

    // Bottom-right panel and status bar catch the warm amber glow (R > G > B).
    let panel_br = rgb(110, 36);
    let status_br = rgb(110, 39);
    assert!(
        panel_br.0 > panel_br.1 && panel_br.1 > panel_br.2 && panel_br.0 > 14,
        "panel BR glows warm amber: {panel_br:?}"
    );
    assert!(
        status_br.0 > status_br.1 && status_br.0 > s.chrome.0 + 10,
        "status bar BR glows warm amber: {status_br:?}"
    );

    // Opening Command Palette floats on its raised card and dims the backdrop.
    app.open_command_palette();
    term.draw(|frame| app.render(frame)).unwrap();
    let modal_buf = term.backend().buffer();
    let Color::Rgb(dr, _, _) = modal_buf[(110, 36)].bg else {
        panic!("expected dimmed Rgb, got {:?}", modal_buf[(110, 36)].bg);
    };
    assert!(
        dr < panel_br.0,
        "scrim dims glowing backdrop: {dr} < {}",
        panel_br.0
    );
    assert!(
        (0..120)
            .flat_map(|x| (0..40).map(move |y| (x, y)))
            .any(|(x, y)| modal_buf[(x, y)].bg == s.raised()),
        "Command Palette card keeps its raised fill"
    );
}

/// Under Kitty graphics protocol, Croft Present bakes transparent chrome
/// icons over glowing activity-bar cells (keeping opaque canvases on iTerm2),
/// leaves deep-z PNG previews on `Color::Reset`, and paints explicit RGB scrims
/// while suppressing image emission when a modal opens.
#[test]
fn croft_present_kitty_transparent_icons_and_deep_z_image_occlusion() {
    use crate::iterm2_inline::InlineImageProtocol;
    let tmp = tempfile::tempdir().unwrap();

    // Transparent Kitty chrome/welcome backgrounds vs opaque iTerm2 canvases.
    let mut chrome_app = App::new(tmp.path().to_path_buf()).unwrap();
    chrome_app.apply_theme(crate::theme::Theme::from_id("present"));
    chrome_app.inline_protocol = InlineImageProtocol::Kitty;
    assert_eq!(chrome_app.chrome_bg_pixel(), ::image::Rgba([0, 0, 0, 0]));
    assert_eq!(chrome_app.welcome_bg_pixel(), ::image::Rgba([0, 0, 0, 0]));
    assert_eq!(chrome_app.theme_bg_pixel(), ::image::Rgba([0, 0, 0, 0xff]));

    chrome_app
        .overlays
        .activity
        .set_images(ActivityBarImages::default());
    let buf = draw_buffer(&mut chrome_app, 120, 40);
    let explorer = chrome_app.sidebar_areas.activity_icons[ActivityIcon::Explorer];
    let Color::Rgb(r, g, b) = buf[(explorer.x, explorer.y)].bg else {
        panic!("expected glowing chrome behind transparent Kitty icon");
    };
    assert!(
        g > r && g > 0x10,
        "icon cell carries TL teal glow: ({r},{g},{b})"
    );

    chrome_app.inline_protocol = InlineImageProtocol::ITerm2;
    assert_eq!(chrome_app.chrome_bg_pixel().0[3], 0xff);
    assert_eq!(chrome_app.welcome_bg_pixel().0[3], 0xff);
    assert_eq!(chrome_app.theme_bg_pixel().0[3], 0xff);

    // Deep-z PNG preview keeps Color::Reset across its canvas, sidebar keeps
    // TL teal glow, and an open modal paints explicit RGB and holds emission.
    let png_path = tmp.path().join("sample.png");
    let mut png = Vec::new();
    ::image::RgbaImage::from_pixel(16, 16, ::image::Rgba([20, 180, 140, 255]))
        .write_to(
            &mut std::io::Cursor::new(&mut png),
            ::image::ImageFormat::Png,
        )
        .expect("encode test png");
    std::fs::write(&png_path, &png).unwrap();

    let mut img_app = App::new(tmp.path().to_path_buf()).unwrap();
    img_app.apply_theme(crate::theme::Theme::from_id("present"));
    img_app.inline_protocol = InlineImageProtocol::Kitty;
    img_app.cell_pixel = Some((8, 16));
    img_app.open_file_at_launch(&png_path);

    let mut term = draw_terminal(&mut img_app, 120, 40);
    let (_, layout) = img_app
        .editor_image_payload(0)
        .expect("editor PNG preview must bake on Kitty");
    let img_rect = Rect::new(layout.cell_x, layout.cell_y, layout.cell_w, layout.cell_h);
    let buf = term.backend().buffer();
    for y in img_rect.y..img_rect.bottom() {
        for x in img_rect.x..img_rect.right() {
            assert_eq!(
                buf[(x, y)].bg,
                Color::Reset,
                "Kitty deep-z image cell ({x}, {y}) must stay Color::Reset"
            );
        }
    }
    let Color::Rgb(sr, sg, sb) = buf[(10, 2)].bg else {
        panic!("expected glowing chrome in sidebar");
    };
    assert!(
        sg > sr && sb > sr && sg > 0x10,
        "sidebar keeps TL teal glow alongside Kitty image: ({sr},{sg},{sb})"
    );

    img_app.open_command_palette();
    term.draw(|frame| img_app.render(frame)).unwrap();
    let modal_buf = term.backend().buffer();
    let center = (
        img_rect.x + img_rect.width / 2,
        img_rect.y + img_rect.height / 2,
    );
    assert!(
        matches!(modal_buf[center].bg, Color::Rgb(_, _, _)),
        "popup + scrim must paint explicit RGB over the image rect, got {:?}",
        modal_buf[center].bg
    );
    assert!(
        img_app.editor_image_payload(0).is_none(),
        "modal holds back emitting the picture while open"
    );
}

// --- Sidebar splitter dragging & width clamping -----------------------------

/// Dragging the sidebar splitter resizes the sidebar, clamps to `SIDEBAR_WIDTH_MIN`,
/// clears the drag on mouse-up, and also grabs one column left of the seam.
#[test]
fn sidebar_splitter_drag_grabs_seam_resizes_and_clamps_to_min() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.sidebar_splitter_x = Some(36); // activity(4) + sidebar(32)
    app.last_content_width = 60;
    app.last_content_height = 20;
    app.sidebar_width = 32;

    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 36, 5));
    assert_eq!(app.gesture, Some(Gesture::Splitter(SplitterDrag::Sidebar)));
    app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 46, 5));
    assert_eq!(app.sidebar_width, 42);
    // Drag far left: clamps to minimum rather than collapsing.
    app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 5, 5));
    assert_eq!(app.sidebar_width, SIDEBAR_WIDTH_MIN);
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), 5, 5));
    assert!(!matches!(app.gesture, Some(Gesture::Splitter(_))));

    // Grabbing the cell immediately left of the seam also starts the drag.
    app.sidebar_width = 32;
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 35, 5));
    assert_eq!(app.gesture, Some(Gesture::Splitter(SplitterDrag::Sidebar)));
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), 35, 5));
}

/// A release croft never receives (the button let go outside the window,
/// or a terminal that drops it) must not leave that drag live: the next
/// press starts a new gesture. Here a side-bar splitter press loses its
/// release, then a drag in the editor's text selects text and leaves the
/// side bar's width alone.
#[test]
fn a_press_after_a_lost_release_starts_a_new_gesture() {
    let (mut app, _tmp, _f) = app_with_painted_file("alpha beta gamma delta\nsecond line\n");
    let seam = app
        .sidebar_splitter_x
        .expect("the side bar is shown, so its splitter is drawn");
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), seam, 5));
    assert_eq!(app.gesture, Some(Gesture::Splitter(SplitterDrag::Sidebar)));
    // The release of that press never arrives.
    let width = app.sidebar_width;
    let x = app.editor.last_inner.x + app.editor.last_gutter_width + 1;
    let y = app.editor.last_inner.y;
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), x, y));
    app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), x + 6, y));
    assert_eq!(
        app.sidebar_width, width,
        "the drag after a new press is the new press's, not the lost splitter drag's"
    );
    assert!(
        app.editor.selection.is_some(),
        "the drag in the text selects text"
    );
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), x + 6, y));
    assert!(!matches!(app.gesture, Some(Gesture::Splitter(_))));
}

/// #1139: a transient narrow terminal clamps the sidebar for that frame only
/// and restores the user's preferred width when the window widens again.
#[test]
fn transient_narrow_window_preserves_preferred_sidebar_width() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.sidebar_width = 32;

    let mut wide = draw_terminal(&mut app, 120, 40);
    assert_eq!(app.last_sidebar_area.unwrap().width, 32);

    let mut narrow = draw_terminal(&mut app, 36, 40);
    assert_eq!(app.last_sidebar_area.unwrap().width, SIDEBAR_WIDTH_MIN);
    assert_eq!(app.sidebar_width, 32);

    wide.draw(|f| app.render(f)).unwrap();
    assert_eq!(app.last_sidebar_area.unwrap().width, 32);
    assert_eq!(app.sidebar_width, 32);

    // Dragging a right-docked splitter while temporarily clamped computes from
    // the real rendered frame width, not the inflated preferred width.
    app.side_bar_position = SideBarPosition::Right;
    narrow.draw(|f| app.render(f)).unwrap();
    let splitter = app.sidebar_splitter_x.expect("right-docked splitter");
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), splitter, 5));
    app.handle_mouse(mouse(
        MouseEventKind::Drag(MouseButton::Left),
        splitter.saturating_sub(2),
        5,
    ));
    assert_eq!(app.sidebar_width, SIDEBAR_WIDTH_MIN);
}

// --- Terminal pane maximize, reorder & seam unfold --------------------------

/// `toggle_terminal_pane_maximize` drops hidden panes' `last_inner`, hides
/// collapsed strips without clearing collapse flags, restores strips on exit,
/// and never lands focus on a folded pane when leaving maximize.
#[test]
fn terminal_pane_maximize_drops_hidden_rects_and_preserves_collapse_state() {
    let (_tmp, mut app, mut term) = app_with_terminal_panes(3);
    assert!(app.terminals[1].last_inner.width > 0, "precondition");

    app.toggle_terminal_collapse(2);
    app.active_terminal = 0;
    app.toggle_terminal_pane_maximize();
    term.draw(|f| app.render(f)).unwrap();
    assert_eq!(
        app.terminals[1].last_inner,
        Rect::default(),
        "the maximize gesture must drop a hidden pane's last_inner"
    );
    assert!(
        app.terminals[2].collapsed,
        "maximize must not silently clear folding"
    );
    assert_eq!(
        app.panel_hits
            .collapsed_strips
            .iter()
            .filter(|r| r.width > 0)
            .count(),
        0,
        "no strip is painted while maximize owns the panel"
    );

    app.toggle_terminal_pane_maximize();
    term.draw(|f| app.render(f)).unwrap();
    assert_eq!(
        app.panel_hits.collapsed_strips[2].width, 1,
        "leaving maximize brings the strip back"
    );

    // Selecting a folded pane via the rail while maximized must not land focus
    // on a one-column strip when leaving maximize.
    app.toggle_terminal_pane_maximize();
    term.draw(|f| app.render(f)).unwrap();
    app.active_terminal = 2;
    app.toggle_terminal_pane_maximize();
    assert!(!app.terminal_pane_maximized);
    assert!(
        !app.terminals[app.active_terminal].collapsed,
        "leaving maximize must not leave focus on a strip"
    );
}

/// Drag-reordering a rail row while maximized carries the live pane rect onto
/// the active dragged terminal within the same input burst before redraw.
#[test]
fn reordering_a_maximized_pane_keeps_its_rect_with_the_terminal() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.split_terminal().unwrap();
    app.split_terminal().unwrap();
    for (i, t) in app.terminals.iter_mut().enumerate() {
        t.set_manual_name(Some(format!("pane{i}")));
    }
    app.terminal_pane_maximized = true;
    draw(&mut app, 180, 40);
    assert_eq!(app.active_terminal, 2);
    let pane = app.terminals[2].last_area;
    assert!(
        pane.width > 100,
        "the maximized pane owns the panel's width"
    );

    // Press rail row 0 and drag onto row 2 with no redraw in between.
    let press = app.panel_hits.rail_rows[0];
    let target = app.panel_hits.rail_rows[2];
    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        press.x + 1,
        press.y,
    ));
    app.handle_mouse(mouse(
        MouseEventKind::Drag(MouseButton::Left),
        target.x + 1,
        target.y,
    ));

    assert_eq!(app.terminals[2].label(), "pane0");
    assert_eq!(app.active_terminal, 2);
    assert_eq!(app.terminals[2].last_area, pane);
    assert!(app.terminals[..2].iter().all(|t| t.last_area.width == 0));
    assert_eq!(
        app.terminal_at_pos(pane.x + pane.width / 2, pane.y + pane.height / 2),
        Some(2),
        "a hit inside the maximized pane names the active terminal"
    );
}

/// #468: a collapsed terminal strip sitting on the sidebar seam's grab zone
/// still unfolds its pane rather than starting a sidebar resize drag, on both
/// Left and Right sidebar docks.
#[test]
fn a_strip_on_the_sidebar_seam_still_unfolds_its_pane() {
    for pos in [SideBarPosition::Left, SideBarPosition::Right] {
        let (_tmp, mut app, mut term) = app_with_terminal_panes(2);
        app.side_bar_position = pos;
        let idx = match pos {
            SideBarPosition::Left => 0,
            SideBarPosition::Right => 1,
        };
        app.toggle_terminal_collapse(idx);
        term.draw(|f| app.render(f)).unwrap();

        let strip = app.panel_hits.collapsed_strips[idx];
        assert_eq!(strip.width, 1, "{pos:?}: pane {idx} is folded to a strip");
        let seam = app
            .sidebar_splitter_x
            .expect("the side bar is shown, so its seam exists");
        assert!(
            strip.x == seam || strip.x + 1 == seam,
            "{pos:?}: precondition - strip x={} must meet the seam at x={seam}",
            strip.x
        );

        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Left),
            strip.x,
            strip.y + strip.height / 2,
        ));
        assert!(
            !app.terminals[idx].collapsed,
            "{pos:?}: the strip on the seam is still the way back out"
        );
        assert!(
            !matches!(app.gesture, Some(Gesture::Splitter(_))),
            "{pos:?}: a click on a strip is not a sidebar resize"
        );
    }
}

// --- New Window refusal & macOS host-terminal argv --------------------------

/// Move/Copy into New Window refuses path-less unsaved buffers and remote SSH
/// sessions, explaining the refusal and leaving tabs untouched.
#[test]
fn new_window_refuses_unsaved_buffer_and_remote_ssh_sessions() {
    let tmp = tempfile::tempdir().unwrap();
    let mut unsaved = App::new(tmp.path().to_path_buf()).unwrap();
    unsaved.copy_into_new_window(0);
    assert!(
        unsaved.status.contains("save the file first"),
        "the refusal is explained: {}",
        unsaved.status
    );
    assert_eq!(unsaved.editor.tab_count(), 1);

    let mut remote = app_with_open_file(tmp.path(), "a.txt", "hello");
    remote.session.is_remote = true;
    let before = remote.editor.tab_count();
    remote.move_into_new_window(remote.editor.active_index());
    assert!(
        remote.status.contains("not available over SSH"),
        "the refusal is explained: {}",
        remote.status
    );
    assert_eq!(remote.editor.tab_count(), before);
    assert!(remote.editor.path.is_some());
}

/// On macOS, New Window detects the host terminal (including `TERM=xterm-ghostty`
/// and unknown fallbacks) and builds Ghostty's `open` argv suppressing a stray
/// default window.
#[cfg(target_os = "macos")]
#[test]
fn macos_new_window_detects_host_terminal_and_builds_ghostty_argv() {
    use std::ffi::OsStr;
    let exe = std::path::Path::new("/usr/local/bin/croft");
    let root = std::path::Path::new("/home/me/project");
    let file = std::path::Path::new("/home/me/project/src/main.rs");
    let argv = ghostty_open_argv(exe, root, file);
    let argv: Vec<&OsStr> = argv.iter().map(|s| s.as_os_str()).collect();
    assert_eq!(
        argv,
        [
            OsStr::new("-na"),
            OsStr::new("Ghostty"),
            OsStr::new("--args"),
            OsStr::new("--initial-window=false"),
            OsStr::new("--quit-after-last-window-closed=true"),
            OsStr::new("-e"),
            OsStr::new("/usr/local/bin/croft"),
            OsStr::new("/home/me/project"),
            OsStr::new("--open-file"),
            OsStr::new("/home/me/project/src/main.rs"),
            OsStr::new("--zen"),
        ],
        "one Ghostty window, focused on the file, no stray default window"
    );

    for (term_program, term_env, expected) in [
        (Some("iTerm.app"), None, HostTerminal::ITerm2),
        (Some("ghostty"), None, HostTerminal::Ghostty),
        (Some("Apple_Terminal"), None, HostTerminal::AppleTerminal),
        (None, Some("xterm-ghostty"), HostTerminal::Ghostty),
        (
            Some("WezTerm"),
            None,
            HostTerminal::Unknown("WezTerm".to_string()),
        ),
    ] {
        assert_eq!(
            detect_host_terminal(term_program, term_env),
            expected,
            "term_program={term_program:?} term={term_env:?}"
        );
    }
}

// --- On-Screen Keyboard (OSK) -----------------------------------------------

/// The on-screen keyboard reserves its scaled bottom band above the status bar
/// and folds away non-focused panes (terminal on Tree/Editor focus; editor on
/// Terminal focus with the terminal riding directly above the band).
#[test]
fn osk_layout_adapts_to_tree_editor_and_terminal_focus() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("notes.txt");
    std::fs::write(&path, "hello\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_preview(&path).unwrap();
    app.osk = Some(crate::widgets::osk::Osk::new());

    // Default focus is the sidebar: full-width band docks above status bar, terminal folds away.
    draw(&mut app, 80, 40);
    let band = app.osk.as_ref().unwrap().last_area;
    assert_eq!(band.height, crate::widgets::osk::band_height(40));
    assert_eq!(band.y + band.height, 40 - 1);
    assert_eq!(band.width, 80);
    assert_eq!(app.terminals[0].last_area, Rect::default());

    // Editor focus: terminal stays folded and editor remains above the band.
    app.focus_pane(Pane::Editor);
    draw(&mut app, 80, 40);
    let band = app.osk.as_ref().unwrap().last_area;
    assert!(band.height > 0);
    assert_eq!(app.terminals[0].last_area, Rect::default());
    let e = app.editor.last_full_area;
    assert!(e.height > 0);
    assert!(e.y + e.height <= band.y);

    // Terminal focus: editor folds away and terminal rides directly atop the keyboard.
    app.focus_pane(Pane::Terminal);
    draw(&mut app, 80, 40);
    let band = app.osk.as_ref().unwrap().last_area;
    let t = app.terminals[0].last_area;
    assert!(t.height > 0);
    assert_eq!(t.y + t.height, band.y);
    assert_eq!(t.y, 1, "terminal body sits under the panel tab strip");
    assert_eq!(app.editor.last_area.height, 0);
}

/// Auto-showing the OSK triggers on terminal and editor taps only when armed,
/// hides on the Hide key, types into the focused editor, and routes into open
/// modals such as File Finder.
#[test]
fn osk_auto_show_typing_modal_routing_and_hide_key() {
    use crate::widgets::osk::OskKey;
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("notes.txt");
    std::fs::write(&path, "").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    // Desktop default (`osk_auto = false`): tapping terminal keeps band hidden.
    app.osk_auto = false;
    draw(&mut app, 80, 40);
    let t = app.terminals[0].last_area;
    assert!(t.width > 0 && t.height > 0);
    left_click(&mut app, t.x + t.width / 2, t.y + t.height / 2);
    assert!(app.osk.is_none());

    // Armed (`osk_auto = true`): terminal tap raises OSK; Hide key dismisses it.
    app.osk_auto = true;
    left_click(&mut app, t.x + t.width / 2, t.y + t.height / 2);
    assert!(app.osk.is_some(), "terminal tap raises OSK when armed");
    draw(&mut app, 80, 40);
    let hide = app
        .osk
        .as_ref()
        .unwrap()
        .rect_for(OskKey::Hide)
        .expect("hide key is always present");
    left_click(&mut app, hide.x + hide.width / 2, hide.y);
    assert!(app.osk.is_none(), "hide key dismisses OSK");

    // Editor tap raises OSK and letter tap types into the buffer.
    app.editor.open_preview(&path).unwrap();
    app.focus_pane(Pane::Editor);
    draw(&mut app, 80, 40);
    let e = app.editor.last_area;
    left_click(&mut app, e.x + e.width / 2, e.y + e.height / 2);
    assert!(app.osk.is_some(), "editor tap raises OSK");
    draw(&mut app, 80, 40);
    let key_a = app
        .osk
        .as_ref()
        .unwrap()
        .rect_for(OskKey::Char('a'))
        .expect("lower layer exposes the letter a");
    left_click(&mut app, key_a.x + key_a.width / 2, key_a.y);
    assert_eq!(app.editor.lines[0], "a");

    // Open modal (File Finder) receives OSK taps instead of swallowing them.
    app.open_file_finder();
    draw(&mut app, 80, 40);
    let key_a = app
        .osk
        .as_ref()
        .unwrap()
        .rect_for(OskKey::Char('a'))
        .unwrap();
    left_click(&mut app, key_a.x + key_a.width / 2, key_a.y);
    assert_eq!(app.file_finder.as_ref().unwrap().query, "a");
}

// --- Activity bar inline-image overlays & count badges ----------------------

/// #1845, #1940: activity-bar inline images emit active/inactive/hovered
/// variants (including the sponsor heart), re-dirty only when hover changes,
/// and unpill the active view's icon when the side bar collapses.
#[test]
fn activity_bar_image_overlays_track_hover_sponsor_dirty_and_collapse() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let tag = |icon| match icon {
        ActivityIcon::Explorer => "E",
        ActivityIcon::Search => "S",
        ActivityIcon::SourceControl => "C",
        ActivityIcon::Remote => "R",
        ActivityIcon::RunDebug => "D",
        ActivityIcon::Extensions => "X",
        ActivityIcon::Testing => "T",
        ActivityIcon::CodeQL => "Q",
        ActivityIcon::Sponsor => "H",
        ActivityIcon::Settings => "G",
    };
    let images = ActivityBarImages {
        icons: ActivityIcon::ALL.map(|icon| {
            let p = tag(icon);
            ActivityIconImages {
                active: (icon != ActivityIcon::Sponsor).then(|| format!("{p}A")),
                inactive: format!("{p}I"),
                hovered: format!("{p}H"),
            }
        }),
        ..dummy_activity_images()
    };
    app.overlays.activity.set_images(images);

    let emitted = |app: &App| -> Vec<String> {
        app.pending_activity_image_overlays()
            .into_iter()
            .map(|(_, s)| s.to_string())
            .collect()
    };

    draw(&mut app, 120, 40);
    let initial = emitted(&app);
    assert!(initial.contains(&"EA".to_string()));
    assert!(initial.contains(&"SI".to_string()));
    assert!(initial.contains(&"HI".to_string()));

    // An unchanged frame re-sends nothing.
    app.overlays.activity.mark_emitted();
    draw(&mut app, 120, 40);
    assert!(!app.overlays.activity.dirty());

    // Hovering a non-selected icon re-dirties and swaps to its hovered variant.
    let search = app.sidebar_areas.activity_icons[ActivityIcon::Search];
    app.handle_mouse(mouse(MouseEventKind::Moved, search.x, search.y + 1));
    assert_eq!(app.hovered_activity_icon, Some(ActivityIcon::Search));
    assert!(app.overlays.activity.dirty());
    let hovered = emitted(&app);
    assert!(hovered.contains(&"SH".to_string()));
    assert!(!hovered.contains(&"SI".to_string()));
    assert!(hovered.contains(&"EA".to_string()));

    // Drifting inside the same icon costs nothing: no re-dirty.
    app.overlays.activity.mark_emitted();
    app.handle_mouse(mouse(MouseEventKind::Moved, search.x + 1, search.y));
    assert_eq!(app.hovered_activity_icon, Some(ActivityIcon::Search));
    assert!(!app.overlays.activity.dirty());

    // #1940: hovering the sponsor heart swaps HI -> HH.
    let heart = app.sidebar_areas.activity_icons[ActivityIcon::Sponsor];
    app.handle_mouse(mouse(MouseEventKind::Moved, heart.x, heart.y));
    assert_eq!(app.hovered_activity_icon, Some(ActivityIcon::Sponsor));
    assert!(app.overlays.activity.dirty());
    let heart_hovered = emitted(&app);
    assert!(
        heart_hovered.contains(&"HH".to_string()),
        "{heart_hovered:?}"
    );
    assert!(
        !heart_hovered.contains(&"HI".to_string()),
        "{heart_hovered:?}"
    );

    // Leaving the bar clears hover and re-dirties.
    app.overlays.activity.mark_emitted();
    app.handle_mouse(mouse(MouseEventKind::Moved, 40, 20));
    assert_eq!(app.hovered_activity_icon, None);
    assert!(app.overlays.activity.dirty());

    // #1845: collapsing the side bar unpills the active view and re-dirties on render.
    app.overlays.activity.mark_emitted();
    app.toggle_side_bar();
    draw(&mut app, 120, 40);
    assert!(app.overlays.activity.dirty());
    let collapsed = emitted(&app);
    assert!(collapsed.contains(&"EI".to_string()), "{collapsed:?}");
    assert!(!collapsed.contains(&"EA".to_string()), "{collapsed:?}");
}

/// The top-right Customize Layout toolbar emits on/off and hover inline images
/// matching sidebar/panel visibility and pointer position.
#[test]
fn layout_toolbar_emits_2x_inline_images_reflecting_on_off_state() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let imgs = ActivityBarImages {
        layout_sidebar_on: "SIDE_ON".into(),
        layout_sidebar_on_hover: "SIDE_ON_H".into(),
        layout_sidebar_off: "SIDE_OFF".into(),
        layout_panel_on: "PANEL_ON".into(),
        layout_panel_off: "PANEL_OFF".into(),
        layout_customize: "CUSTOMIZE".into(),
        layout_customize_hover: "CUSTOMIZE_H".into(),
        ..dummy_activity_images()
    };
    app.overlays.activity.set_images(imgs);
    app.sidebar_areas = SidebarAreas::default();
    app.layout_icon_areas = LayoutIconAreas {
        toggle_side_bar: Rect::new(50, 0, LAYOUT_ICON_CELLS_W, LAYOUT_ICON_CELLS_H),
        toggle_panel: Rect::new(55, 0, LAYOUT_ICON_CELLS_W, LAYOUT_ICON_CELLS_H),
        customize: Rect::new(60, 0, LAYOUT_ICON_CELLS_W, LAYOUT_ICON_CELLS_H),
    };
    app.show_tree = true;
    app.show_terminal = false;
    app.pointer_cell = None;
    let overlays = app.pending_activity_image_overlays();
    assert!(
        overlays
            .iter()
            .any(|(p, s)| *p == (50, 0) && *s == "SIDE_ON")
    );
    assert!(
        overlays
            .iter()
            .any(|(p, s)| *p == (55, 0) && *s == "PANEL_OFF")
    );
    assert!(
        overlays
            .iter()
            .any(|(p, s)| *p == (60, 0) && *s == "CUSTOMIZE")
    );

    app.pointer_cell = Some((61, 0));
    let overlays = app.pending_activity_image_overlays();
    assert!(
        overlays
            .iter()
            .any(|(p, s)| *p == (60, 0) && *s == "CUSTOMIZE_H")
    );
    assert!(
        overlays
            .iter()
            .any(|(p, s)| *p == (50, 0) && *s == "SIDE_ON")
    );

    app.pointer_cell = Some((51, 0));
    let overlays = app.pending_activity_image_overlays();
    assert!(
        overlays
            .iter()
            .any(|(p, s)| *p == (50, 0) && *s == "SIDE_ON_H")
    );

    app.pointer_cell = None;
    app.show_tree = false;
    app.show_terminal = true;
    let overlays = app.pending_activity_image_overlays();
    assert!(
        overlays
            .iter()
            .any(|(p, s)| *p == (50, 0) && *s == "SIDE_OFF")
    );
    assert!(
        overlays
            .iter()
            .any(|(p, s)| *p == (55, 0) && *s == "PANEL_ON")
    );
}

/// #2062: `CountBadge` rebuilds only on count change or invalidation (clearing
/// at zero and skipping builds without pictures), and the Explorer's unsaved
/// badge emits over its bottom-right corner after every icon with its Kitty id.
#[test]
fn activity_badge_rebuilds_only_on_change_and_emits_after_icons() {
    let mut badge = CountBadge::default();
    let builds = std::cell::Cell::new(0);
    let build = |n: usize| {
        builds.set(builds.get() + 1);
        Some(format!("BADGE{n}"))
    };
    assert!(badge.refresh(3, true, || build(3)));
    assert!(!badge.refresh(3, true, || build(3)));
    assert_eq!(builds.get(), 1);
    let icon = Rect::new(0, 4, 4, 2);
    let width = crate::iterm2_inline::count_badge_cells_w;
    assert_eq!(
        badge.placed(icon),
        Some((Rect::new(4 - width(3), 5, width(3), 1), "BADGE3"))
    );
    assert!(badge.refresh(12, true, || build(12)));
    assert_eq!(
        badge.placed(icon),
        Some((Rect::new(4 - width(12), 5, width(12), 1), "BADGE12"))
    );
    badge.invalidate();
    assert!(badge.refresh(12, true, || build(12)));
    assert_eq!(builds.get(), 3);
    assert!(badge.refresh(0, true, || build(0)));
    assert_eq!(badge.placed(icon), None);
    assert_eq!(builds.get(), 3);
    assert!(badge.refresh(5, false, || build(5)));
    assert_eq!(badge.placed(icon), None);
    assert_eq!(builds.get(), 3);

    // End-to-end: Explorer unsaved badge goes out after every icon with its Kitty id.
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.txt");
    std::fs::write(&a, "aaa").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.auto_save = false;
    app.auto_save_on_focus_change = false;
    app.format_on_save = false;
    app.inline_protocol = crate::iterm2_inline::InlineImageProtocol::Kitty;
    app.cell_pixel = Some((8, 16));
    app.overlays.activity.set_images(empty_activity_images());
    app.editor.open_pinned(&a).unwrap();
    app.focus_pane(Pane::Editor);
    app.handle_key(key(KeyCode::Char('X'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.unsaved_count(), 1);
    draw(&mut app, 120, 40);
    let sent = app.pending_activity_image_overlays();
    let explorer = app.sidebar_areas.activity_icons[ActivityIcon::Explorer];
    let corner = (
        explorer.x + explorer.width - width(1),
        explorer.y + explorer.height - 1,
    );
    let badge_at = sent
        .iter()
        .position(|(at, _)| *at == corner)
        .expect("the badge goes out at the Explorer icon's bottom-right");
    let shown_icons = ActivityIcon::ALL
        .into_iter()
        .filter(|&icon| app.sidebar_areas.activity_icons[icon].width > 0)
        .count();
    assert!(
        badge_at >= shown_icons,
        "after every icon: {badge_at} of {sent:?}"
    );
    let id = crate::iterm2_inline::KITTY_ID_EXPLORER_BADGE;
    assert!(
        sent[badge_at].1.contains(&format!("i={id}")),
        "built with the Explorer badge's own picture id"
    );
}

// --- Status bar -------------------------------------------------------------

/// #865: the status bar shows document facts (cursor & language, not a key
/// cheat-sheet), pins indent style via its menu action, triggers rebuild from
/// its update pill, and aligns click targets accurately after wide workspace names.
#[test]
fn status_bar_facts_indent_update_pill_and_wide_workspace_targets() {
    use crate::widgets::editor::IndentStyle;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.path = Some(PathBuf::from("x.rs"));
    app.editor
        .set_language(Some(crate::highlight::LangKind::Rust));
    let term = draw_terminal(&mut app, 140, 50);
    let row = status_row(&term);
    assert!(row.contains("Ln 1, Col 1"), "{row:?}");
    assert!(row.contains("Rust"), "{row:?}");
    assert!(
        !row.contains("Cycle pane") && !row.contains("Quit"),
        "keyboard cheat-sheet must be gone: {row:?}"
    );

    // Indent pill action pins editor indent style.
    let tabs = IndentStyle {
        width: 4,
        use_spaces: false,
    };
    app.dispatch_menu_action(MenuAction::SetIndentStyle(tabs), tmp.path().to_path_buf());
    assert_eq!(app.editor.indent_style(), tabs);
    assert_eq!(app.editor.indent_style().label(), "Tab Size: 4");

    // #865: update drift pill advertises its chord and starts rebuild on click.
    app.local_drift = Some(String::from("def456"));
    let term = draw_terminal(&mut app, 200, 30);
    let pill = app.status_hits.update;
    assert!(pill.width > 0, "the drift pill is a click target");
    let bar = status_row(&term);
    assert!(
        bar.contains(&format!("{} to rebuild", super::UPDATE_CROFT_CHORD)),
        "{bar}"
    );
    left_click(&mut app, pill.x + 1, pill.y);
    assert!(app.self_install.is_some(), "a click starts the rebuild");

    // Wide CJK workspace folder name (`项目`) keeps diagnostics target under its glyph.
    let root = tmp.path().join("\u{9879}\u{76ee}");
    std::fs::create_dir(&root).unwrap();
    let mut wide_app = App::new(root).unwrap();
    let term = draw_terminal(&mut wide_app, 120, 30);
    let buf = term.backend().buffer();
    let y = buf.area.height - 1;
    let glyph_x = (0..buf.area.width)
        .find(|&x| buf[(x, y)].symbol() == "\u{ea87}")
        .expect("the error count's glyph is on the bar");
    let row = status_row(&term);
    assert!(row.contains("\u{9879} \u{76ee} "), "{row:?}");
    assert_eq!(wide_app.status_hits.diagnostics.x + 1, glyph_x);
    assert_eq!(wide_app.status_hits.diagnostics.y, y);
}

/// #1356: the status bar and the git status name the operation and, for
/// a rebase, the step.
#[test]
fn the_status_bar_names_the_operation_in_progress() {
    let tmp = diverged_repo();
    let p = tmp.path();
    assert!(!git_succeeds(p, &["merge", "feat"]));
    let status = crate::git::query(p);
    let text: String = git_status_spans(&status, crate::theme::Theme::default())
        .iter()
        .map(|s| s.content.to_string())
        .collect();
    assert!(text.contains("main") && text.contains("MERGING"), "{text}");
    assert!(git_succeeds(p, &["merge", "--abort"]));
    assert!(git_succeeds(p, &["checkout", "-q", "feat"]));
    assert!(!git_succeeds(p, &["rebase", "main"]));
    let status = crate::git::query(p);
    let text: String = git_status_spans(&status, crate::theme::Theme::default())
        .iter()
        .map(|s| s.content.to_string())
        .collect();
    assert!(text.contains("REBASING 1/1"), "{text}");
}

/// The recorder's prompt from Preferences: Open Keyboard Shortcuts, which
/// is longer than the room the right-hand cluster leaves at 140 columns.
fn recorder_prompt() -> String {
    String::from(
        "Press the new shortcut for \u{201c}Sort Lines Ascending\u{201d} (a function key or a chord with Cmd/Ctrl/Alt; Esc cancels)",
    )
}

/// #100, #925, #1609: multi-line status text joins words with spaces, new long
/// messages take the whole bar until input restores the cluster, and over-long
/// ASCII and wide-char paths middle-elide to keep their filename tail.
#[test]
fn status_bar_elision_wide_bar_multiline_and_wide_chars() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let mut term = draw_terminal(&mut app, 140, 30);

    // #925: line breaks and tabs become spaces so adjacent words stay apart.
    app.status =
        String::from("Branch: overwritten by checkout:\n\ta.txt\nswitch branches.\nAborting");
    term.draw(|f| app.render(f)).unwrap();
    let row = status_row(&term);
    assert!(
        row.contains("Branch: overwritten by checkout: a.txt switch branches. Aborting"),
        "{row:?}"
    );

    // #1609: a new long message takes the full bar until user input arrives.
    app.status = recorder_prompt();
    term.draw(|f| app.render(f)).unwrap();
    let row = status_row(&term);
    assert!(row.contains(&recorder_prompt()), "{row:?}");
    assert!(!row.contains("Ln 1, Col 1"), "cluster made room: {row:?}");
    term.draw(|f| app.render(f)).unwrap();
    assert!(status_row(&term).contains(&recorder_prompt()));

    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 60, 5));
    app.status = recorder_prompt();
    term.draw(|f| app.render(f)).unwrap();
    let row = status_row(&term);
    assert!(
        row.contains("Ln 1, Col 1"),
        "click restores cluster: {row:?}"
    );
    assert!(row.contains('\u{2026}'), "old message elides: {row:?}");

    // #100, #1609: over-long ASCII path keeps its tail both wide and beside the cluster.
    let deep: String = "directory-segment/".repeat(7);
    app.status = format!("Opened /{deep}main.rs");
    term.draw(|f| app.render(f)).unwrap();
    assert!(status_row(&term).contains("main.rs"));
    app.handle_key(key(KeyCode::Right, KeyModifiers::NONE))
        .unwrap();
    app.status = format!("Opened /{deep}main.rs");
    app.status_logged = app.status.clone();
    term.draw(|f| app.render(f)).unwrap();
    let row = status_row(&term);
    assert!(
        row.contains("main.rs") && row.contains("Ln 1, Col 1"),
        "{row:?}"
    );

    // #1609: wide CJK characters are measured in display cells so the tail survives.
    let wide_deep = "\u{76ee}\u{5f55}/".repeat(15);
    app.status = format!("Opened /{wide_deep}main.rs");
    app.status_logged = app.status.clone();
    app.status_wide = false;
    term.draw(|f| app.render(f)).unwrap();
    let row = status_row(&term);
    assert!(
        row.contains("Ln 1, Col 1") && row.contains("main.rs"),
        "{row:?}"
    );
}

/// #1609: messages that fit leave the right cluster in place, empty status logs
/// nothing and has no hit target, and non-empty messages log once each into the
/// Messages output channel which opens on click.
#[test]
fn status_messages_log_to_channel_and_short_or_empty_messages_behave() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let mut term = draw_terminal(&mut app, 120, 30);

    app.status = String::from("Saved");
    term.draw(|f| app.render(f)).unwrap();
    let row = status_row(&term);
    assert!(
        row.contains("Saved") && row.contains("Ln 1, Col 1"),
        "{row:?}"
    );

    app.status.clear();
    term.draw(|f| app.render(f)).unwrap();
    let lines = crate::output::snapshot(crate::output::CHANNEL_MESSAGES).unwrap_or_default();
    assert!(
        lines.iter().all(|l| !l.text.is_empty()),
        "an empty status is not logged"
    );
    assert_eq!(app.status_hits.message.width, 0);

    let first = format!("{} #{}", recorder_prompt(), std::process::id());
    let second = format!("Fleet: no host named web1 #{}", std::process::id());
    app.status = first.clone();
    term.draw(|f| app.render(f)).unwrap();
    app.status = second.clone();
    term.draw(|f| app.render(f)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let lines: Vec<String> = crate::output::snapshot(crate::output::CHANNEL_MESSAGES)
        .unwrap_or_default()
        .into_iter()
        .map(|l| l.text)
        .collect();
    assert_eq!(
        lines.iter().filter(|l| **l == first).count(),
        1,
        "{lines:?}"
    );
    assert_eq!(lines.iter().filter(|l| **l == second).count(), 1);

    let r = app.status_hits.message;
    assert!(r.width > 0, "the message has a click target");
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), r.x + 1, r.y));
    assert_eq!(app.bottom_panel_tab, BottomPanelTab::Output);
    assert_eq!(
        app.output.selected_name().as_deref(),
        Some(crate::output::CHANNEL_MESSAGES)
    );
}

/// Exact-fit status bar width arithmetic with a real git branch segment paints
/// a fitting transient verbatim without premature elision.
#[test]
fn status_elision_never_fires_on_a_message_that_fits() {
    let tmp = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| git_succeeds(tmp.path(), args);
    git_init(tmp.path());
    std::fs::write(tmp.path().join("a.txt"), "x\n").unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-qm", "init"]);
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        let _ = app.drain_git_responses();
        if app.git.status().branch.is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    app.status = String::from("Quick select: type a label to copy, UPPERCASE pastes, Esc cancels");
    let term = draw_terminal(&mut app, 153, 40);
    let last_row = status_row(&term);
    assert!(
        last_row.contains(app.status.as_str()),
        "a transient that fits beside the right cluster must paint verbatim: {last_row:?}"
    );
}

// --- Pure chrome geometry & panel alignment ---------------------------------

/// #1132: `compute_chrome_layout` tiles Left/Right positions cleanly, reclaims
/// hidden regions with no splitter, shrinks primary to preserve `RIGHT_PANE_MIN`,
/// and drops or keeps the secondary bar according to available width.
#[test]
fn compute_chrome_layout_positions_clamping_and_hidden_regions() {
    let band = Rect::new(0, 0, 100, 30);

    // Left position: activity | primary | editor | secondary.
    let left = compute_chrome_layout(band, true, true, true, SideBarPosition::Left, 20, 30);
    let (a, p, s) = (
        left.activity.expect("activity"),
        left.primary_side.expect("primary"),
        left.secondary_side.expect("secondary"),
    );
    assert_eq!((a.x, a.width), (0, ACTIVITY_BAR_WIDTH));
    assert_eq!((p.x, p.width), (a.x + a.width, 20));
    assert_eq!(left.right.x, p.x + p.width);
    assert_eq!(s.x, left.right.x + left.right.width);
    assert_eq!(left.sidebar_splitter_x, Some(left.right.x));
    assert_eq!(a.width + p.width + left.right.width + s.width, 100);

    // Right position: secondary | editor | primary | activity.
    let right = compute_chrome_layout(band, true, true, true, SideBarPosition::Right, 20, 30);
    let (s, p, a) = (
        right.secondary_side.expect("secondary"),
        right.primary_side.expect("primary"),
        right.activity.expect("activity"),
    );
    assert_eq!(s.x, 0);
    assert_eq!(right.right.x, s.x + s.width);
    assert_eq!(p.x, right.right.x + right.right.width);
    assert_eq!(a.x, p.x + p.width);
    assert_eq!(right.sidebar_splitter_x, Some(p.x));
    assert_eq!(s.width + right.right.width + p.width + a.width, 100);

    // Hidden regions consume zero width and emit no splitter.
    let hidden = compute_chrome_layout(band, false, false, false, SideBarPosition::Left, 20, 30);
    assert!(hidden.activity.is_none());
    assert!(hidden.primary_side.is_none());
    assert!(hidden.secondary_side.is_none());
    assert_eq!(hidden.sidebar_splitter_x, None);
    assert_eq!((hidden.right.x, hidden.right.width), (0, 100));

    // Narrow primary request shrinks primary so editor keeps RIGHT_PANE_MIN.
    let clamped = compute_chrome_layout(band, true, true, false, SideBarPosition::Left, 90, 0);
    assert_eq!(clamped.right.width, RIGHT_PANE_MIN);
    assert_eq!(
        clamped.primary_side.unwrap().width,
        100 - ACTIVITY_BAR_WIDTH - RIGHT_PANE_MIN
    );

    // #1132: secondary side bar drops at 30 cols on both Left and Right docks.
    let narrow = Rect::new(0, 0, 30, 9);
    for pos in [SideBarPosition::Left, SideBarPosition::Right] {
        let l = compute_chrome_layout(narrow, true, true, true, pos, 20, 30);
        assert!(
            l.secondary_side.is_none(),
            "{pos:?}: {:?}",
            l.secondary_side
        );
        for r in [l.activity, l.primary_side, Some(l.right)]
            .into_iter()
            .flatten()
        {
            assert!(r.right() <= narrow.right(), "{pos:?}: {r:?}");
        }
    }

    // Negative: when secondary fits next to editor's minimum, it keeps full width.
    let fits = compute_chrome_layout(band, true, false, true, SideBarPosition::Left, 20, 30);
    assert_eq!(fits.secondary_side.map(|s| s.width), Some(30));
}

#[test]
fn panel_band_center_left_right_and_justify_follow_vscode_alignment() {
    let main = Rect::new(0, 0, 120, 40);
    // Activity(4) + Primary(26) on the left; Secondary(20) on the right;
    // Editor column spans [30..100) (width 70).
    let editor = Rect::new(30, 0, 70, 40);
    let center = panel_band_rect(main, editor, 26, 14, PanelAlignment::Center);
    assert_eq!(center, Rect::new(30, 26, 70, 14));

    let left = panel_band_rect(main, editor, 26, 14, PanelAlignment::Left);
    assert_eq!(left, Rect::new(0, 26, 100, 14));

    let right = panel_band_rect(main, editor, 26, 14, PanelAlignment::Right);
    assert_eq!(right, Rect::new(30, 26, 90, 14));

    let justify = panel_band_rect(main, editor, 26, 14, PanelAlignment::Justify);
    assert_eq!(justify, Rect::new(0, 26, 120, 14));

    // When the primary side bar is on the right and no secondary bar is shown,
    // editor starts at x=0 so Left equals Center.
    let editor_left = Rect::new(0, 0, 90, 40);
    assert_eq!(
        panel_band_rect(main, editor_left, 26, 14, PanelAlignment::Left),
        panel_band_rect(main, editor_left, 26, 14, PanelAlignment::Center)
    );
}

/// #1429: Panel Alignment Left/Right extend the bottom panel under the side
/// bar on that side (shortening that side bar and activity bar to stop at the
/// panel's top edge) and never shrink the panel narrower than the editor.
#[test]
fn panel_alignment_extends_under_sidebar_and_never_shrinks_below_editor() {
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("a.rs");
    std::fs::write(&f, "fn main() {}\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&f).unwrap();
    app.show_tree = true;
    app.show_terminal = true;
    app.activity_bar_visible = true;
    app.secondary_side_bar_visible = false;
    app.side_bar_position = SideBarPosition::Left;

    let render = |app: &mut App| {
        let backend = ratatui::backend::TestBackend::new(160, 45);
        let mut term = ratatui::Terminal::new(backend).unwrap();
        term.draw(|f| app.render(f)).unwrap();
    };

    // Left alignment with primary side bar on the left: panel starts at x=0,
    // ends at the editor column's right edge, and the side bar stops at panel.y.
    app.panel_alignment = PanelAlignment::Left;
    render(&mut app);
    let panel = app.last_panel_area.expect("panel area");
    let sidebar = app.last_sidebar_area.expect("sidebar area");
    let (ed_x, ed_w) = editor_column(&app);
    assert_eq!(panel.x, 0, "Left panel reaches window left edge");
    assert_eq!(
        panel.x + panel.width,
        ed_x + ed_w,
        "Left panel ends at editor right edge"
    );
    assert_eq!(
        sidebar.y + sidebar.height,
        panel.y,
        "left side bar stops at panel top edge"
    );
    assert!(panel.width > ed_w);

    // Left alignment with primary side bar on the right (no secondary bar)
    // matches Center alignment.
    app.side_bar_position = SideBarPosition::Right;
    app.panel_alignment = PanelAlignment::Center;
    render(&mut app);
    let center_panel = app.last_panel_area.expect("center panel");
    app.panel_alignment = PanelAlignment::Left;
    render(&mut app);
    let left_with_right_bar = app.last_panel_area.expect("left panel");
    assert_eq!(left_with_right_bar, center_panel);

    // Right alignment with primary side bar on the right extends under it to
    // the window's right edge and shortens the right side bar.
    app.panel_alignment = PanelAlignment::Right;
    render(&mut app);
    let right_panel = app.last_panel_area.expect("right panel");
    let right_sidebar = app.last_sidebar_area.expect("right sidebar");
    let (ed_rx, _) = editor_column(&app);
    assert_eq!(right_panel.x, ed_rx);
    assert_eq!(right_panel.x + right_panel.width, 160);
    assert_eq!(right_sidebar.y + right_sidebar.height, right_panel.y);

    // Across every combination, no alignment makes the panel narrower than the editor.
    for pos in [SideBarPosition::Left, SideBarPosition::Right] {
        for secondary in [false, true] {
            for align in [
                PanelAlignment::Left,
                PanelAlignment::Center,
                PanelAlignment::Right,
                PanelAlignment::Justify,
            ] {
                app.side_bar_position = pos;
                app.secondary_side_bar_visible = secondary;
                app.panel_alignment = align;
                render(&mut app);
                let p = app.last_panel_area.expect("panel");
                let (_, ew) = editor_column(&app);
                assert!(
                    p.width >= ew,
                    "panel narrower than editor for pos={pos:?} secondary={secondary} align={align:?}: panel={p:?} editor_w={ew}"
                );
            }
        }
    }
}

/// #1429: before any drag the panel has no pinned height (it takes its
/// default share of the column), and the first drag must still move its
/// top edge with the pointer. Measured from the splitter, the column height
/// put the panel's bottom far below the window, so a one-row drag jumped
/// the panel to its largest size, under every alignment.
#[test]
fn the_first_panel_drag_follows_the_pointer_under_every_alignment() {
    use crossterm::event::{MouseButton, MouseEventKind};
    for align in [
        PanelAlignment::Center,
        PanelAlignment::Left,
        PanelAlignment::Right,
        PanelAlignment::Justify,
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.show_tree = true;
        app.show_terminal = true;
        app.panel_alignment = align;
        let backend = ratatui::backend::TestBackend::new(120, 40);
        let mut term = ratatui::Terminal::new(backend).unwrap();
        term.draw(|f| app.render(f)).unwrap();
        assert_eq!(app.terminal_height, None, "{align:?}: no height pinned yet");
        let panel = app.last_panel_area.expect("the panel is drawn");
        let seam = app.terminal_splitter_y.expect("the splitter is drawn");
        assert_eq!(seam, panel.y);
        let x = app.editor.last_full_area.x + 2;
        app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), x, seam - 1));
        assert_eq!(
            app.gesture,
            Some(Gesture::Splitter(SplitterDrag::Terminal)),
            "{align:?}"
        );
        app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), x, seam - 1));
        assert_eq!(
            app.terminal_height,
            Some(panel.height + 1),
            "{align:?}: a one-row drag grows the panel by one row"
        );
        term.draw(|f| app.render(f)).unwrap();
        assert_eq!(app.terminal_splitter_y, Some(seam - 1), "{align:?}");
    }
}

/// #1429: a panel extended under the activity bar (Left alignment with the
/// bar on the left, Right with it on the right) shortens the bar, and the
/// icons that no longer fit leave with it: none is drawn, pictured or
/// clickable over the panel, badges included, while those above it stay.
#[test]
fn activity_icons_below_a_shortened_bar_are_left_out() {
    for (pos, align) in [
        (SideBarPosition::Left, PanelAlignment::Left),
        (SideBarPosition::Right, PanelAlignment::Right),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.overlays.activity.set_images(dummy_activity_images());
        app.show_tree = true;
        app.show_terminal = true;
        app.activity_bar_visible = true;
        app.side_bar_position = pos;
        app.panel_alignment = align;
        app.terminal_height = Some(28);
        let backend = ratatui::backend::TestBackend::new(120, 40);
        let mut term = ratatui::Terminal::new(backend).unwrap();
        term.draw(|f| app.render(f)).unwrap();
        // A count on an icon that fits and on one that does not; the frame
        // counts them again, so they are set after it.
        app.activity_badges[ActivityIcon::Explorer as usize]
            .refresh(2, true, || Some(String::from("EXPLORER-BADGE")));
        app.activity_badges[ActivityIcon::Testing as usize]
            .refresh(3, true, || Some(String::from("TESTING-BADGE")));
        let panel = app.last_panel_area.expect("the panel is drawn");
        let icons = app.sidebar_areas.activity_icons;
        let bar_x = icons[ActivityIcon::Explorer].x;
        assert!(
            rect_contains(panel, bar_x, panel.y),
            "{align:?}: precondition, the panel reaches under the activity bar: {panel:?}"
        );
        assert!(
            icons[ActivityIcon::Explorer].width > 0,
            "{align:?}: an icon that fits stays"
        );
        assert_eq!(
            icons[ActivityIcon::Testing],
            Rect::default(),
            "{align:?}: precondition, Testing's slot is below the shortened bar"
        );
        for icon in ActivityIcon::ALL {
            let block = icons[icon];
            assert!(
                block.width == 0 || block.bottom() <= panel.y,
                "{align:?}: {icon:?} at {block:?} reaches the panel at {panel:?}"
            );
        }
        for row in panel.y..panel.bottom() {
            assert_eq!(
                app.activity_icon_at(bar_x + 1, row),
                None,
                "{align:?}: a click on the panel at row {row} is the panel's"
            );
        }
        let emitted = app.pending_activity_image_overlays();
        assert!(
            emitted.iter().any(|&((x, _), _)| x == bar_x),
            "{align:?}: the icons that fit still show"
        );
        assert!(
            emitted.iter().any(|&(_, image)| image == "EXPLORER-BADGE"),
            "{align:?}: with their badges"
        );
        for &((x, y), image) in &emitted {
            assert!(
                !rect_contains(panel, x, y),
                "{align:?}: a picture at ({x},{y}) lands on the panel"
            );
            assert_ne!(image, "TESTING-BADGE", "{align:?}");
        }
    }
}

// --- Zen Mode & Centered Layout ---------------------------------------------

/// The editor as last drawn, `(x, width)` (#1585): its text and the
/// minimap strip carved from its right edge. Centered Layout centres the
/// two together, as VS Code centres an editor with its minimap.
fn editor_column(app: &App) -> (u16, u16) {
    let text = app.editor.last_full_area;
    let strip = if app.minimap.visible && app.minimap.room {
        MINIMAP_WIDTH_CELLS
    } else {
        0
    };
    (text.x, text.width + strip)
}

/// #1585: Zen Mode snapshots and restores chrome visibility, shows a temporary
/// exit hint cleared on timeout or exit, exits on `Esc Esc` (never entering on
/// `Esc Esc`), and launch `--zen` survives opening a file.
#[test]
fn zen_mode_snapshot_restore_esc_exit_hint_and_launch_open() {
    // Launch `--zen` collapses explorer and terminal and survives open_file_at_launch.
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("hi.rs");
    std::fs::write(&file, "fn main() {}").unwrap();
    let mut launch = App::new(tmp.path().to_path_buf()).unwrap();
    assert!(launch.show_tree && launch.show_terminal);
    launch.show_tree = false;
    launch.show_terminal = false;
    launch.open_file_at_launch(&file);
    assert!(!launch.show_tree && !launch.show_terminal);
    assert_eq!(launch.editor.path.as_deref(), Some(file.as_path()));

    // Snapshot / restore, exit hint timer, and Esc Esc exit on a non-default layout.
    let (_tmp, mut app) = zen_app();
    app.show_tree = true;
    app.show_terminal = false;
    app.secondary_side_bar_visible = true;
    app.activity_bar_visible = true;
    app.status_bar_visible = true;
    assert!(!draw_screen(&mut app, 120, 30).contains("Esc Esc to exit"));

    app.toggle_zen_mode();
    assert!(app.zen_mode());
    assert!(
        !app.activity_bar_visible
            && !app.status_bar_visible
            && !app.show_tree
            && !app.secondary_side_bar_visible
            && !app.show_terminal
    );
    assert!(draw_screen(&mut app, 120, 30).contains(zen_hint_text()));
    assert!(!app.expire_zen_hint(std::time::Instant::now()), "not yet");
    assert!(app.expire_zen_hint(std::time::Instant::now() + ZEN_HINT_FOR));
    assert!(!draw_screen(&mut app, 120, 30).contains("Esc Esc to exit"));

    // One Esc stays in Zen; a second Esc exits and restores the exact snapshot.
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(app.zen_mode(), "one Esc is not enough");
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(!app.zen_mode(), "Esc Esc leaves Zen");
    assert!(app.show_tree);
    assert!(!app.show_terminal, "restored prior hidden panel");
    assert!(app.secondary_side_bar_visible);
    assert!(app.activity_bar_visible);
    assert!(app.status_bar_visible);

    // Esc Esc outside Zen never enters Zen.
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(!app.zen_mode());

    // Leaving Zen immediately drops a hint still showing.
    app.toggle_zen_mode();
    assert!(app.zen_hint_until.is_some());
    app.toggle_zen_mode();
    assert!(app.zen_hint_until.is_none());
}

/// #1585: Centered Layout centres the editor (including its minimap) in wide
/// windows both inside and outside Zen Mode, uncentres when toggled inside Zen,
/// and keeps full width on narrow windows or when `zen_center_layout` is off.
#[test]
fn centered_layout_in_zen_outside_zen_and_narrow_windows() {
    use crate::widgets::command_palette::Command;
    assert_eq!(
        centered_editor_rect(Rect::new(5, 1, 50, 9), 0),
        Rect::new(5, 1, 50, 9),
        "a zero width centres nothing"
    );
    assert_eq!(
        centered_editor_rect(Rect::new(5, 1, 51, 9), 20),
        Rect::new(20, 1, 20, 9)
    );

    let (_tmp, mut app) = zen_app();
    // Outside Zen: ToggleCenteredLayout centres and reports status; Customize Layout exposes it.
    app.show_tree = false;
    app.activity_bar_visible = false;
    app.show_terminal = false;
    app.run_command(Command::ToggleCenteredLayout);
    assert!(app.centered_layout);
    assert_eq!(app.status, "Centered Layout on");
    draw(&mut app, 200, 30);
    assert_eq!(editor_column(&app), (40, 120));
    app.run_command(Command::ToggleCenteredLayout);
    assert!(!app.centered_layout);
    assert!(app.customize_layout_items().iter().any(|r| matches!(
        r,
        MenuEntry::Item {
            label,
            action: MenuAction::ToggleCenteredLayout,
        } if label.contains("Centered Layout")
    )));

    // Inside Zen: wide window centres editor + minimap (and text alone without minimap);
    // narrow window keeps full width; ToggleCenteredLayout uncentres Zen.
    app.toggle_zen_mode();
    assert!(app.centered_layout_active(), "Zen starts centred");
    draw(&mut app, 200, 30);
    assert!(app.minimap.visible && app.minimap.room);
    assert_eq!(editor_column(&app), (40, 120));
    app.toggle_minimap();
    draw(&mut app, 200, 30);
    assert_eq!(
        (app.editor.last_full_area.x, app.editor.last_full_area.width),
        (40, 120)
    );
    app.toggle_minimap();
    draw(&mut app, 110, 30);
    assert_eq!(editor_column(&app), (0, 110));

    app.run_command(Command::ToggleCenteredLayout);
    assert!(!app.centered_layout_active() && !app.centered_layout);
    draw(&mut app, 200, 30);
    assert_eq!(editor_column(&app), (0, 200));

    app.toggle_zen_mode();
    draw(&mut app, 200, 30);
    assert!(
        editor_column(&app).1 > 120,
        "out of Zen the editor fills its column again"
    );

    // With zen_center_layout off, Zen keeps the full width.
    app.zen_center_layout = false;
    app.toggle_zen_mode();
    draw(&mut app, 200, 30);
    assert_eq!(editor_column(&app), (0, 200));
}

// --- Side bar toggles, activity/toolbar clicks & Customize Layout -----------

/// #304: Cmd+B and Ctrl+B toggle the primary side bar outside the terminal,
/// Alt+Cmd+B maps exclusively to the secondary side bar, `cmd_active` treats
/// Ctrl as Cmd only on Termux, and toggling secondary side bar flips visibility.
#[test]
fn sidebar_toggle_chords_and_key_predicates() {
    let mut app = editor_app_with_lines(&["x"]);
    assert!(app.focus == Pane::Editor, "editor focused outside terminal");
    assert!(app.show_tree, "sidebar starts visible");
    app.handle_key(key(KeyCode::Char('b'), KeyModifiers::SUPER))
        .unwrap();
    assert!(!app.show_tree, "Cmd+B hides the side bar");
    app.handle_key(key(KeyCode::Char('b'), KeyModifiers::SUPER))
        .unwrap();
    assert!(app.show_tree, "Cmd+B again shows it");
    app.handle_key(key(KeyCode::Char('b'), KeyModifiers::CONTROL))
        .unwrap();
    assert!(!app.show_tree, "Ctrl+B toggles the side bar from editor");

    let before_secondary = app.secondary_side_bar_visible;
    app.toggle_secondary_side_bar();
    assert_eq!(app.secondary_side_bar_visible, !before_secondary);

    assert!(is_secondary_sidebar_toggle_key(key(
        KeyCode::Char('b'),
        KeyModifiers::SUPER | KeyModifiers::ALT
    )));
    assert!(!is_secondary_sidebar_toggle_key(key(
        KeyCode::Char('b'),
        KeyModifiers::SUPER
    )));
    assert!(!is_sidebar_toggle_key(key(
        KeyCode::Char('b'),
        KeyModifiers::SUPER | KeyModifiers::ALT
    )));

    assert!(!cmd_active(KeyModifiers::CONTROL, false));
    assert!(cmd_active(KeyModifiers::CONTROL, true));
}

/// #1845: layout toolbar clicks toggle the side bar and open Customize Layout,
/// activity-bar clicks toggle the active view or switch/expand a collapsed bar,
/// view changes close an open commit dropdown, and collapsing from a maximized
/// terminal hands focus to the terminal without un-maximizing it.
#[test]
fn activity_bar_and_layout_toolbar_clicks_toggle_switch_and_preserve_maximized_terminal() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    draw(&mut app, 120, 40);

    // Layout toolbar side-bar toggle and customize popup.
    let side = app.layout_icon_areas.toggle_side_bar;
    let cust = app.layout_icon_areas.customize;
    assert!(side.width > 0 && cust.width > 0);
    left_click(&mut app, side.x, side.y);
    assert!(!app.show_tree, "side-bar toolbar icon hides tree");
    left_click(&mut app, side.x, side.y);
    assert!(app.show_tree, "second click restores tree");

    left_click(&mut app, cust.x, cust.y);
    let menu = app.context_menu.as_ref().expect("customize popup opens");
    assert!(matches!(
        menu.items.first(),
        Some(MenuEntry::Item {
            action: MenuAction::ToggleActivityBar,
            ..
        })
    ));
    assert_eq!(app.ui_tooltip_at(cust.x, cust.y), Some("Customize Layout"));
    app.context_menu = None;

    // #1845: clicking the open view's activity icon collapses, then reopens.
    let explorer = app.sidebar_areas.activity_icons[ActivityIcon::Explorer];
    let search = app.sidebar_areas.activity_icons[ActivityIcon::Search];
    app.focus_pane(Pane::Tree);
    left_click(&mut app, explorer.x, explorer.y);
    assert!(!app.show_tree);
    assert!(app.focus == Pane::Editor);
    draw(&mut app, 120, 40);
    left_click(&mut app, explorer.x, explorer.y);
    assert!(app.show_tree);
    assert_eq!(app.sidebar_view, SidebarView::Explorer);
    assert!(app.focus == Pane::Tree);

    // Clicking another view switches without collapsing; any icon expands a collapsed bar.
    left_click(&mut app, search.x, search.y);
    assert!(app.show_tree && app.sidebar_view == SidebarView::Search);
    left_click(&mut app, search.x, search.y);
    assert!(!app.show_tree);
    left_click(&mut app, explorer.x, explorer.y);
    assert!(app.show_tree && app.sidebar_view == SidebarView::Explorer);

    // Switching sidebar view closes an open Source Control commit dropdown.
    app.set_sidebar_view(SidebarView::SourceControl);
    app.open_commit_actions_menu(false);
    assert!(app.context_menu.is_some());
    app.set_sidebar_view(SidebarView::RunDebug);
    assert!(app.context_menu.is_none());

    // Collapsing while a terminal is maximized hands focus to the terminal.
    app.set_sidebar_view(SidebarView::Explorer);
    app.show_terminal = true;
    app.terminal_maximized = true;
    app.focus_pane(Pane::Tree);
    draw(&mut app, 120, 40);
    left_click(&mut app, explorer.x, explorer.y);
    assert!(!app.show_tree);
    assert!(app.focus == Pane::Terminal);
    assert!(app.terminal_maximized);
}

/// #260, #852: Customize Layout preserves its hardcoded reopen indices, renders
/// checkmarks for active toggles and radios, opens from the Command Palette,
/// and cancelling the panel-alignment picker leaves alignment unchanged.
#[test]
fn customize_layout_menu_checks_reopen_indices_and_palette_entry() {
    use crate::widgets::command_palette::Command;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    // #260: hardcoded reopen indices 0..=6 must not shift.
    let items = app.customize_layout_items();
    for (i, expected) in [
        "Activity Bar",
        "Primary Side Bar",
        "Secondary Side Bar",
        "Panel",
        "Status Bar",
        "Minimap",
        "Auto-Hide Side Bar",
    ]
    .into_iter()
    .enumerate()
    {
        assert!(
            menu_label(&items[i]).contains(expected),
            "row {i} must be {expected}, got {:?}",
            menu_label(&items[i])
        );
    }

    // Checkmarks reflect current toggle & radio state.
    app.activity_bar_visible = true;
    app.status_bar_visible = false;
    app.side_bar_position = SideBarPosition::Right;
    app.panel_alignment = PanelAlignment::Justify;
    let items = app.customize_layout_items();
    assert!(menu_label(&items[0]).starts_with('\u{2713}'));
    assert!(!menu_label(&items[4]).starts_with('\u{2713}'));
    let labels = menu_labels(&items);
    assert!(
        labels
            .iter()
            .any(|l| l.starts_with('\u{2713}') && l.contains("Right"))
    );
    assert!(
        labels
            .iter()
            .any(|l| l.starts_with('\u{2713}') && l.contains("Justify"))
    );

    // #852: typing "customize layout" in the palette opens the popup.
    open_palette_852(&mut app);
    type_keys(&mut app, "customize layout");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    let menu = app
        .context_menu
        .as_ref()
        .expect("View: Customize Layout opens the Customize Layout popup");
    assert!(menu.items.iter().any(|e| matches!(
        e,
        MenuEntry::Item {
            action: MenuAction::ToggleStatusBar,
            ..
        }
    )));
    app.context_menu = None;

    // #852 negative: alignment picker opens on current alignment and Esc preserves it.
    app.panel_alignment = PanelAlignment::Right;
    app.run_command(Command::SetPanelAlignment);
    let picker = app.list_picker.as_ref().expect("the picker opens");
    assert_eq!(picker.selected_row().map(|r| r.id.as_str()), Some("right"));
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(app.list_picker.is_none());
    assert_eq!(app.panel_alignment, PanelAlignment::Right);
}

/// #852 guard: no Customize Layout row ships mouse-only. Every row names
/// the palette command that reaches it, the command is in the palette and found
/// by "layout", and running it lands on the state the row's click sets.
#[test]
fn every_customize_layout_row_has_a_palette_command_that_does_the_same() {
    use crate::command_registry::{ALL_COMMANDS, Command, LAYOUT_COMMANDS};
    fn command_for(action: &MenuAction) -> Option<Command> {
        match action {
            MenuAction::ToggleActivityBar => Some(Command::ToggleActivityBar),
            MenuAction::ToggleSideBar => Some(Command::ToggleSideBar),
            MenuAction::ToggleSecondarySideBar => Some(Command::ToggleSecondarySideBar),
            MenuAction::TogglePanel => Some(Command::ToggleTerminal),
            MenuAction::ToggleStatusBar => Some(Command::ToggleStatusBar),
            MenuAction::ToggleMinimap => Some(Command::ToggleMinimap),
            MenuAction::ToggleAutoHideSideBar => Some(Command::ToggleAutoHideSideBar),
            MenuAction::SetSideBarPosition(_) => Some(Command::ToggleSideBarPosition),
            MenuAction::SetPanelAlignment(_) => Some(Command::SetPanelAlignment),
            MenuAction::SetQuickInputPosition(_) => Some(Command::SetQuickInputPosition),
            MenuAction::ToggleZenMode => Some(Command::ToggleZenMode),
            MenuAction::ToggleCenteredLayout => Some(Command::ToggleCenteredLayout),
            _ => None,
        }
    }
    fn off_option(app: &mut App, action: &MenuAction) {
        match *action {
            MenuAction::SetSideBarPosition(p) => {
                app.side_bar_position = if p == SideBarPosition::Left {
                    SideBarPosition::Right
                } else {
                    SideBarPosition::Left
                };
            }
            MenuAction::SetPanelAlignment(al) => {
                app.panel_alignment = if al == PanelAlignment::Left {
                    PanelAlignment::Center
                } else {
                    PanelAlignment::Left
                };
            }
            MenuAction::SetQuickInputPosition(p) => {
                app.quick_input_position = if p == QuickInputPosition::Top {
                    QuickInputPosition::Center
                } else {
                    QuickInputPosition::Top
                };
            }
            _ => {}
        }
    }
    let snapshot = |app: &App| {
        (
            app.activity_bar_visible,
            app.show_tree,
            app.secondary_side_bar_visible,
            app.show_terminal,
            app.status_bar_visible,
            app.minimap.visible,
            app.sidebar_auto_hide,
            app.side_bar_position,
            app.panel_alignment,
            app.quick_input_position,
            app.zen_mode(),
            app.centered_layout,
        )
    };
    let tmp = tempfile::tempdir().unwrap();
    let rows: Vec<(String, MenuAction)> = App::new(tmp.path().to_path_buf())
        .unwrap()
        .customize_layout_items()
        .into_iter()
        .filter_map(|e| match e {
            MenuEntry::Item { label, action } => Some((label, action)),
            _ => None,
        })
        .collect();
    assert!(rows.len() >= 12, "the popup's rows: {rows:?}");
    for (label, action) in rows {
        let cmd = command_for(&action)
            .unwrap_or_else(|| panic!("Customize Layout row {label:?} has no palette command"));
        assert!(ALL_COMMANDS.contains(&cmd), "{cmd:?} is not in the palette");
        assert!(
            LAYOUT_COMMANDS.contains(&cmd),
            "{cmd:?} is not found by the query \"layout\""
        );
        let mut by_click = App::new(tmp.path().to_path_buf()).unwrap();
        let mut by_palette = App::new(tmp.path().to_path_buf()).unwrap();
        off_option(&mut by_click, &action);
        off_option(&mut by_palette, &action);
        assert_eq!(snapshot(&by_click), snapshot(&by_palette), "fixture");
        by_click.dispatch_menu_action(action.clone(), tmp.path().to_path_buf());
        by_palette.run_command(cmd);
        if let Some(picker) = by_palette.list_picker.as_mut() {
            let option = label.trim_start_matches('\u{2713}').trim().to_lowercase();
            for c in option.chars() {
                picker.push_char(c);
            }
            assert_eq!(picker.visible_count(), 1, "{cmd:?} offers {option:?}");
            by_palette.confirm_list_picker();
        }
        assert_eq!(
            snapshot(&by_palette),
            snapshot(&by_click),
            "{cmd:?} must do what the row {label:?} does"
        );
    }
}

// --- Sidebar auto-hide & dwell timer ----------------------------------------

/// #260, #302: leaving the sidebar arms a dwell that waits out the grace window,
/// cancels on returning to the sidebar, does not push its deadline out across
/// non-sidebar pane hops, collapses for both editor and terminal focus, and
/// restores on deliberate sidebar view switches.
#[test]
fn auto_hide_collapses_after_dwell_and_honors_grace_window_and_hops() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("a.rs"), "fn main() {}\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.sidebar_auto_hide = true;
    app.show_tree = true;
    assert!(app.sidebar_auto_hide_allowed(), "precondition");

    // Grace window waits: mid-window tick does not fire and leaves dwell armed.
    let before = std::time::Instant::now();
    app.focus_pane(Pane::Editor);
    assert!(app.show_tree, "not collapsed immediately on focus move");
    assert!(!app.tick_sidebar_auto_hide_at(before + AUTO_HIDE_DWELL / 2));
    assert!(app.show_tree && app.sidebar_dwell.armed());

    // Returning to the sidebar inside the window disarms the pending collapse.
    app.focus_pane(Pane::Tree);
    assert!(app.show_tree);
    assert!(
        !app.sidebar_dwell.armed(),
        "returning to Tree must disarm the dwell"
    );
    assert!(!app.tick_sidebar_auto_hide_at(std::time::Instant::now() + AUTO_HIDE_DWELL));
    assert!(app.show_tree);

    // Non-sidebar pane hops inside the window must not push the deadline out.
    app.focus_pane(Pane::Editor);
    let armed_at = std::time::Instant::now();
    app.focus_pane(Pane::Terminal);
    app.focus_pane(Pane::Editor);
    assert!(app.show_tree);
    assert!(
        app.tick_sidebar_auto_hide_at(armed_at + AUTO_HIDE_DWELL),
        "deadline stays anchored to the first arm"
    );
    assert!(!app.show_tree);

    // Deliberate view switch reveals and focuses Tree (releasing any pin);
    // leaving to Editor or Terminal collapses again after dwell.
    app.set_sidebar_view(SidebarView::Search);
    assert!(app.show_tree && app.focus == Pane::Tree && !app.sidebar_pinned_open);

    app.focus_pane(Pane::Editor);
    assert!(app.tick_sidebar_auto_hide_at(std::time::Instant::now() + AUTO_HIDE_DWELL));
    assert!(!app.show_tree);

    app.set_sidebar_view(SidebarView::Explorer);
    app.focus_pane(Pane::Tree);
    app.focus_pane(Pane::Terminal);
    assert!(app.tick_sidebar_auto_hide_at(std::time::Instant::now() + AUTO_HIDE_DWELL));
    assert!(!app.show_tree, "terminal focus also collapses the sidebar");
}

/// #260, #294, #302: auto-hide yields to seam drags, Zen Mode, modal overlays,
/// hidden activity bar, opt-in off, and programmatic focus moves, and retries a
/// transiently suppressed collapse once the overlay closes without a new focus move.
#[test]
fn auto_hide_suppressions_and_transient_retry() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.sidebar_auto_hide = true;
    app.show_tree = true;
    assert!(app.sidebar_auto_hide_allowed());

    // Seam drag suppresses even past the dwell window.
    app.gesture = Some(Gesture::Splitter(SplitterDrag::Sidebar));
    assert!(!app.sidebar_auto_hide_allowed());
    app.focus_pane(Pane::Editor);
    assert!(!app.tick_sidebar_auto_hide_at(std::time::Instant::now() + AUTO_HIDE_DWELL));
    assert!(app.show_tree);
    app.gesture = None;
    app.focus_pane(Pane::Tree);

    // Zen Mode, Command Palette, hidden activity bar, and opt-in off all suppress.
    app.pre_zen = Some(PreZenLayout::default());
    assert!(!app.sidebar_auto_hide_allowed());
    app.pre_zen = None;

    app.command_palette = Some(crate::widgets::command_palette::CommandPalette::new());
    assert!(!app.sidebar_auto_hide_allowed());
    app.command_palette = None;

    app.activity_bar_visible = false;
    assert!(!app.sidebar_auto_hide_allowed());
    app.activity_bar_visible = true;

    app.sidebar_auto_hide = false;
    assert!(!app.sidebar_auto_hide_allowed());
    app.focus_pane(Pane::Editor);
    assert!(app.show_tree);
    app.sidebar_auto_hide = true;
    app.focus_pane(Pane::Tree);

    // Programmatic focus move does not trigger auto-hide.
    app.without_auto_hide(|a| a.focus_pane(Pane::Editor));
    assert!(!app.tick_sidebar_auto_hide_at(std::time::Instant::now() + AUTO_HIDE_DWELL));
    assert!(app.show_tree);
    app.focus_pane(Pane::Tree);

    // Transient suppression (open palette) defers rather than cancels the pending collapse.
    app.focus_pane(Pane::Editor);
    let armed_at = std::time::Instant::now();
    app.command_palette = Some(crate::widgets::command_palette::CommandPalette::new());
    assert!(!app.sidebar_auto_hide_allowed());
    assert!(!app.tick_sidebar_auto_hide_at(armed_at + AUTO_HIDE_DWELL * 5));
    assert!(app.show_tree);
    app.command_palette = None;
    assert!(app.sidebar_auto_hide_allowed());
    assert!(
        app.tick_sidebar_auto_hide_at(armed_at + AUTO_HIDE_DWELL * 5),
        "closing the palette lets the deferred collapse fire without a new focus move"
    );
    assert!(!app.show_tree);
}

/// #294, #302: revealing via Cmd+B/Ctrl+B banks a one-shot exemption only when
/// auto-hide is enabled, neither arming nor an unrelated suppression spends it,
/// firing consumes it so the next move collapses, and a manual reveal cancels
/// any stale deferred dwell so an idle tick cannot consume the fresh pin.
#[test]
fn auto_hide_reveal_pin_lifecycle_and_suppression_preservation() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    // Revealing while auto-hide is off must not bank an exemption.
    app.sidebar_auto_hide = false;
    app.show_tree = false;
    app.handle_key(key(KeyCode::Char('b'), KeyModifiers::SUPER))
        .unwrap();
    assert!(app.show_tree && !app.sidebar_pinned_open);
    app.sidebar_auto_hide = true;
    app.focus_pane(Pane::Editor);
    assert!(app.tick_sidebar_auto_hide_at(std::time::Instant::now() + AUTO_HIDE_DWELL));
    assert!(!app.show_tree);

    // Real Cmd+B reveals & banks pin; arming and seam-drag suppression preserve it.
    app.handle_key(key(KeyCode::Char('b'), KeyModifiers::SUPER))
        .unwrap();
    assert!(app.show_tree && app.sidebar_pinned_open);
    app.focus_pane(Pane::Editor);
    assert!(
        app.sidebar_pinned_open,
        "arming alone must not spend the reveal pin"
    );
    app.gesture = Some(Gesture::Splitter(SplitterDrag::Sidebar));
    let now = std::time::Instant::now();
    assert!(!app.tick_sidebar_auto_hide_at(now + AUTO_HIDE_DWELL));
    assert!(
        app.show_tree && app.sidebar_pinned_open,
        "an unrelated drag suppression must not spend the reveal pin"
    );

    // Releasing drag and re-arming without touching Tree spends the pin once;
    // the following Editor focus collapses, proving the exemption is one-shot.
    app.gesture = None;
    app.focus_pane(Pane::Terminal);
    assert!(!app.tick_sidebar_auto_hide_at(now + AUTO_HIDE_DWELL * 2));
    assert!(app.show_tree && !app.sidebar_pinned_open);

    app.focus_pane(Pane::Editor);
    assert!(app.tick_sidebar_auto_hide_at(now + AUTO_HIDE_DWELL * 3));
    assert!(!app.show_tree);

    // Real Ctrl+B pins identically to Cmd+B.
    app.handle_key(key(KeyCode::Char('b'), KeyModifiers::CONTROL))
        .unwrap();
    assert!(app.show_tree);
    app.focus_pane(Pane::Editor);
    assert!(!app.tick_sidebar_auto_hide_at(std::time::Instant::now() + AUTO_HIDE_DWELL));
    assert!(app.show_tree);

    // Manual hide+reveal cancels a deferred pending collapse so an idle tick
    // neither collapses nor spends the newly banked pin.
    let mut manual = App::new(tmp.path().to_path_buf()).unwrap();
    manual.sidebar_auto_hide = true;
    manual.show_tree = true;
    manual.focus_pane(Pane::Editor);
    let armed_at = std::time::Instant::now();
    manual.command_palette = Some(crate::widgets::command_palette::CommandPalette::new());
    assert!(!manual.tick_sidebar_auto_hide_at(armed_at + AUTO_HIDE_DWELL * 5));
    manual.command_palette = None;

    manual.toggle_side_bar();
    manual.toggle_side_bar();
    assert!(manual.show_tree && manual.sidebar_pinned_open);
    assert!(!manual.tick_sidebar_auto_hide_at(armed_at + AUTO_HIDE_DWELL * 6));
    assert!(manual.sidebar_pinned_open);
    manual.focus_pane(Pane::Editor);
    assert!(!manual.tick_sidebar_auto_hide_at(armed_at + AUTO_HIDE_DWELL * 20));
    assert!(manual.show_tree);
}

/// #294, #302: toggling the auto-hide setting reports status and drops both a
/// banked pin and any pending dwell, and hiding the activity bar likewise
/// cancels pending dwells and banked pins so nothing fires or absorbs later moves.
#[test]
fn auto_hide_setting_toggle_and_activity_bar_toggle_clear_dwell_and_pin() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    assert!(!app.sidebar_auto_hide, "off by default");

    app.toggle_sidebar_auto_hide();
    assert!(app.sidebar_auto_hide && app.status.contains("on"));
    app.toggle_sidebar_auto_hide();
    assert!(!app.sidebar_auto_hide && app.status.contains("off"));

    // Bank a pin and arm a dwell, then toggle auto-hide off and back on.
    app.sidebar_auto_hide = true;
    app.show_tree = false;
    app.toggle_side_bar();
    assert!(app.show_tree && app.sidebar_pinned_open);
    let armed_at = std::time::Instant::now();
    app.focus_pane(Pane::Editor);
    assert!(app.sidebar_dwell.armed());

    app.toggle_sidebar_auto_hide();
    assert!(!app.sidebar_auto_hide && !app.sidebar_pinned_open);
    app.toggle_sidebar_auto_hide();
    assert!(app.sidebar_auto_hide);
    assert!(
        !app.tick_sidebar_auto_hide_at(armed_at + AUTO_HIDE_DWELL * 1000),
        "dwell armed before disabling must not fire after re-enabling"
    );
    assert!(app.show_tree);

    let t0 = std::time::Instant::now();
    app.focus_pane(Pane::Editor);
    assert!(
        app.tick_sidebar_auto_hide_at(t0 + AUTO_HIDE_DWELL * 2),
        "first collapse after re-enabling fires with no stranded pin"
    );

    // Hiding the activity bar via Customize Layout drops both pending dwell and pin.
    let mut bar_app = App::new(tmp.path().to_path_buf()).unwrap();
    bar_app.sidebar_auto_hide = true;
    bar_app.show_tree = true;
    bar_app.sidebar_pinned_open = true;
    let armed_at = std::time::Instant::now();
    bar_app.focus_pane(Pane::Editor);
    assert!(bar_app.sidebar_dwell.armed());

    let root = bar_app.active_workspace_root();
    bar_app.dispatch_menu_action(MenuAction::ToggleActivityBar, root.clone());
    assert!(!bar_app.activity_bar_visible);
    bar_app.dispatch_menu_action(MenuAction::ToggleActivityBar, root);
    assert!(bar_app.activity_bar_visible);
    bar_app.context_menu = None;
    assert!(bar_app.sidebar_auto_hide_allowed());
    assert!(!bar_app.sidebar_dwell.armed());
    assert!(!bar_app.tick_sidebar_auto_hide_at(armed_at + AUTO_HIDE_DWELL * 1000));
    assert!(bar_app.show_tree && !bar_app.sidebar_pinned_open);

    let t1 = std::time::Instant::now();
    bar_app.focus_pane(Pane::Tree);
    bar_app.focus_pane(Pane::Editor);
    assert!(bar_app.tick_sidebar_auto_hide_at(t1 + AUTO_HIDE_DWELL * 2));
}

/// #302: entering Zen Mode cancels any pending dwell and drops any banked reveal
/// pin so neither fires nor eats a collapse after Zen exits, and revealing the
/// sidebar while inside Zen banks no pin.
#[test]
fn auto_hide_zen_entry_cancels_dwell_and_pin_and_refuses_in_zen_pin() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.sidebar_auto_hide = true;
    app.show_tree = false;

    // Normal reveal banks the one-shot pin; Editor focus arms a dwell.
    app.toggle_side_bar();
    assert!(app.show_tree && app.sidebar_pinned_open);
    app.focus_pane(Pane::Editor);
    let armed_at = std::time::Instant::now();

    // Entering Zen drops the pin and cancels the pending dwell.
    app.toggle_zen_mode();
    assert!(app.zen_mode() && !app.show_tree && !app.sidebar_pinned_open);

    // Exiting Zen restores the sidebar; a far-future idle tick does not collapse.
    app.toggle_zen_mode();
    assert!(!app.zen_mode() && app.show_tree);
    assert!(
        !app.tick_sidebar_auto_hide_at(armed_at + AUTO_HIDE_DWELL * 1000),
        "dwell armed before Zen must not fire on Zen exit"
    );
    assert!(app.show_tree);

    // Fresh Editor focus collapses without any stale pin from before Zen.
    let t0 = std::time::Instant::now();
    app.focus_pane(Pane::Editor);
    assert!(app.tick_sidebar_auto_hide_at(t0 + AUTO_HIDE_DWELL * 2));
    assert!(!app.show_tree);

    // Revealing under Zen shows the sidebar but banks no pin.
    app.pre_zen = Some(PreZenLayout::default());
    app.activity_bar_visible = false;
    app.toggle_side_bar();
    assert!(app.show_tree && !app.sidebar_pinned_open);
}

/// #302: a dwell armed while Zen Mode or a hidden activity bar is active
/// survives repeated main-loop ticks past the deadline, re-stamps so no stale
/// collapse fires immediately on exit, and still recovers once the grace period
/// elapses after the structural suppression lifts.
#[test]
fn auto_hide_dwell_survives_sustained_structural_suppression_and_recovers() {
    let tmp = tempfile::tempdir().unwrap();

    // Sustained ticks while Zen Mode is active.
    let mut zen = App::new(tmp.path().to_path_buf()).unwrap();
    zen.sidebar_auto_hide = true;
    zen.show_tree = false;
    zen.toggle_zen_mode();
    assert!(zen.zen_mode() && !zen.sidebar_auto_hide_allowed());
    zen.toggle_side_bar();
    assert!(zen.show_tree && !zen.sidebar_pinned_open);

    let t0 = std::time::Instant::now();
    zen.focus_pane(Pane::Editor);
    for i in 0..50u32 {
        assert!(
            !zen.tick_sidebar_auto_hide_at(
                t0 + AUTO_HIDE_DWELL * 2 + std::time::Duration::from_millis(8 * i as u64)
            ),
            "no collapse fires inside Zen (tick {i})"
        );
    }
    assert!(zen.sidebar_dwell.armed());

    zen.toggle_zen_mode();
    zen.show_tree = true;
    assert!(zen.sidebar_auto_hide_allowed());
    assert!(
        !zen.tick_sidebar_auto_hide_at(t0 + AUTO_HIDE_DWELL * 2),
        "re-stamped dwell gives full grace period after Zen exits"
    );
    assert!(zen.show_tree);
    let after_zen = t0 + AUTO_HIDE_DWELL * 2 + std::time::Duration::from_millis(8 * 49);
    assert!(
        zen.tick_sidebar_auto_hide_at(after_zen + AUTO_HIDE_DWELL * 2),
        "retained dwell fires once post-Zen grace period elapses"
    );

    // Sustained ticks while the activity bar is hidden; recovers with no focus move.
    let mut bar = App::new(tmp.path().to_path_buf()).unwrap();
    bar.sidebar_auto_hide = true;
    bar.show_tree = true;
    bar.activity_bar_visible = false;
    bar.focus_pane(Pane::Tree);
    assert!(!bar.sidebar_auto_hide_allowed());

    let t0 = std::time::Instant::now();
    bar.focus_pane(Pane::Editor);
    for i in 0..50u32 {
        let t = t0 + AUTO_HIDE_DWELL * 2 + std::time::Duration::from_millis(8 * i as u64);
        assert!(
            !bar.tick_sidebar_auto_hide_at(t),
            "no collapse while activity bar is hidden (tick {i})"
        );
    }
    assert!(bar.sidebar_dwell.armed() && bar.show_tree);

    bar.activity_bar_visible = true;
    assert!(bar.focus == Pane::Editor && bar.sidebar_auto_hide_allowed());
    let last_tick = t0 + AUTO_HIDE_DWELL * 2 + std::time::Duration::from_millis(8 * 49);
    assert!(bar.tick_sidebar_auto_hide_at(last_tick + AUTO_HIDE_DWELL * 2));
    assert!(!bar.show_tree);
}

// --- Bottom panel tabs, Output view, hover & secondary outline focus --------

/// #852: every bottom-panel tab is reachable from its palette command, and
/// `Ctrl/Cmd+Shift+M`, `+U`, and `Cmd+Shift+T` reveal and switch between
/// PROBLEMS, OUTPUT, and TERMINAL from any pane without colliding with shell keys.
#[test]
fn bottom_panel_tabs_are_reachable_by_palette_and_chords() {
    use crate::widgets::command_palette::ALL_COMMANDS;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    for tab in BottomPanelTab::ALL {
        let cmd = tab.show_command();
        assert!(
            ALL_COMMANDS.contains(&cmd),
            "{cmd:?} (shows {tab:?}) is missing from the palette"
        );
        app.show_terminal = false;
        app.focus_pane(Pane::Editor);
        app.bottom_panel_tab = if tab == BottomPanelTab::Terminal {
            BottomPanelTab::Problems
        } else {
            BottomPanelTab::Terminal
        };
        app.run_command(cmd);
        assert_eq!(app.bottom_panel_tab, tab, "{cmd:?}");
        assert!(app.show_terminal, "{cmd:?} must reveal the panel");
        assert!(app.focus == Pane::Terminal);
    }

    // Chords reveal a hidden panel and switch across Editor, PROBLEMS, and live shell.
    let ctrl_shift = KeyModifiers::CONTROL | KeyModifiers::SHIFT;
    let cmd_shift = KeyModifiers::SUPER | KeyModifiers::SHIFT;
    app.show_terminal = false;
    app.bottom_panel_tab = BottomPanelTab::Terminal;
    app.focus_pane(Pane::Editor);
    app.handle_key(key(KeyCode::Char('M'), ctrl_shift)).unwrap();
    assert_eq!(app.bottom_panel_tab, BottomPanelTab::Problems);
    assert!(app.show_terminal && app.focus == Pane::Terminal);

    app.handle_key(key(KeyCode::Char('u'), cmd_shift)).unwrap();
    assert_eq!(app.bottom_panel_tab, BottomPanelTab::Output);

    app.handle_key(key(KeyCode::Char('T'), cmd_shift)).unwrap();
    assert_eq!(app.bottom_panel_tab, BottomPanelTab::Terminal);
    assert!(app.focus == Pane::Terminal);

    app.handle_key(key(KeyCode::Char('U'), ctrl_shift)).unwrap();
    assert_eq!(app.bottom_panel_tab, BottomPanelTab::Output);

    // Negative guards: plain Ctrl+M / Ctrl+U stay shell keys; Cmd+Opt+Shift+U is Transform Upper.
    assert!(!is_show_problems_key(key(
        KeyCode::Char('m'),
        KeyModifiers::CONTROL
    )));
    assert!(!is_show_output_key(key(
        KeyCode::Char('u'),
        KeyModifiers::CONTROL
    )));
    assert!(!is_show_output_key(key(
        KeyCode::Char('U'),
        cmd_shift | KeyModifiers::ALT
    )));
}

/// #852, #2861: Output: Select Channel picks a pushed channel from the keyboard,
/// the OUTPUT view renders error and info lines from that channel, and clicking
/// the toolbar's `clear` action empties the shown log immediately.
#[test]
fn output_view_renders_selects_channel_by_keyboard_and_clears() {
    use crate::output::OutputLevel;
    use crate::widgets::command_palette::Command;
    use crate::widgets::list_picker::ListPurpose;

    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let channel = "Output Reach Clear 852 2861";
    crate::output::push(channel, OutputLevel::Error, "boom-from-server");
    for i in 0..3 {
        crate::output::push(channel, OutputLevel::Info, &format!("cleared line {i}"));
    }

    app.run_command(Command::OutputSelectChannel);
    let picker = app.list_picker.as_mut().expect("the channel picker opens");
    assert_eq!(picker.purpose, ListPurpose::OutputChannel);
    for c in "reach clear 852".chars() {
        picker.push_char(c);
    }
    assert_eq!(picker.visible_count(), 1);
    app.confirm_list_picker();
    assert_eq!(app.bottom_panel_tab, BottomPanelTab::Output);
    assert!(app.focus == Pane::Terminal);
    assert_eq!(app.output.selected_name().as_deref(), Some(channel));

    let mut term = draw_terminal(&mut app, 140, 50);
    let area = app.output.last_area;
    let shown = |term: &ratatui::Terminal<ratatui::backend::TestBackend>| {
        let buf = term.backend().buffer();
        (area.y..area.bottom())
            .flat_map(|y| (area.x..area.right()).map(move |x| (x, y)))
            .map(|(x, y)| buf[(x, y)].symbol().to_string())
            .collect::<String>()
    };
    let initial = shown(&term);
    assert!(initial.contains("boom-from-server"), "{initial}");
    assert!(initial.contains("cleared line 2"), "{initial}");

    // Click the toolbar's `clear` token on the header row.
    let header: Vec<String> = {
        let buf = term.backend().buffer();
        (area.x..area.right())
            .map(|x| buf[(x, area.y)].symbol().to_string())
            .collect()
    };
    let at = (0..header.len().saturating_sub(5))
        .find(|&i| header[i..i + 5].concat() == "clear")
        .expect("the toolbar draws its clear button") as u16;
    let (x, y) = (area.x + at + 1, area.y);
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), x, y));
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), x, y));
    term.draw(|f| app.render(f)).unwrap();
    let after = shown(&term);
    assert!(
        !after.contains("cleared line") && !after.contains("boom-from-server"),
        "clear empties the shown log: {after}"
    );
}

/// #2848: OUTPUT draws a scrollbar that jumps on track press and drags with the
/// thumb back to the tail, and yields clicks in its column to the open channel
/// dropdown without starting a scrollbar drag.
#[test]
fn output_scrollbar_scrolls_log_and_yields_to_open_channel_dropdown() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let channel = "Scrollbar Drag 2848";
    for i in 0..200 {
        crate::output::push(
            channel,
            crate::output::OutputLevel::Info,
            &format!("log line {i:03}"),
        );
    }
    app.output.sync();
    assert!(app.output.select_by_name(channel));
    app.bottom_panel_tab = BottomPanelTab::Output;

    let mut term = draw_terminal(&mut app, 140, 50);
    let bar = app.output.last_scrollbar;
    assert!(bar.width > 0 && bar.height > 2);
    let left = app.output.last_area.x;
    let top_row = |term: &ratatui::Terminal<ratatui::backend::TestBackend>| {
        let buf = term.backend().buffer();
        (left..bar.x)
            .map(|x| buf[(x, bar.y)].symbol())
            .collect::<String>()
    };
    let opened = top_row(&term);
    assert!(opened.contains("log line") && !opened.contains("log line 000"));

    // Press track top -> jumps to start; drag to foot -> returns to tail.
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), bar.x, bar.y));
    term.draw(|f| app.render(f)).unwrap();
    assert!(top_row(&term).contains("log line 000"));

    app.handle_mouse(mouse(
        MouseEventKind::Drag(MouseButton::Left),
        bar.x,
        bar.y + bar.height - 1,
    ));
    term.draw(|f| app.render(f)).unwrap();
    assert_eq!(top_row(&term), opened);
    app.handle_mouse(mouse(
        MouseEventKind::Up(MouseButton::Left),
        bar.x,
        bar.y + bar.height - 1,
    ));
    assert!(app.gesture.is_none());

    // Open the channel dropdown; pressing the scrollbar's column closes the list
    // rather than starting a scrollbar drag.
    let area = app.output.last_area;
    let toolbar: String = {
        let buf = term.backend().buffer();
        (area.x..area.x + area.width)
            .map(|x| buf[(x, area.y)].symbol())
            .collect()
    };
    let at = toolbar
        .find(channel)
        .expect("the toolbar names the shown channel");
    let button_x = area.x + toolbar[..at].chars().count() as u16;
    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        button_x,
        area.y,
    ));
    app.handle_mouse(mouse(
        MouseEventKind::Up(MouseButton::Left),
        button_x,
        area.y,
    ));
    assert!(app.output.dropdown_open());
    term.draw(|f| app.render(f)).unwrap();

    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), bar.x, bar.y));
    assert!(!app.output.dropdown_open());
    assert!(app.gesture.is_none());
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), bar.x, bar.y));
}

/// #2068: the row under the mouse in PROBLEMS, OUTPUT, PORTS and CAPTURES
/// lights up on every move and goes dark when the pointer leaves, as in the
/// side bar.
#[test]
fn bottom_panel_hover_follows_the_pointer() {
    use crate::widgets::ports::PortOrigin;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    for port in [3000, 3001, 3002] {
        app.ports
            .upsert(port, None, None, PortOrigin::Remote("box".into()));
    }
    app.bottom_panel_tab = BottomPanelTab::Ports;
    draw(&mut app, 140, 50);
    let area = app.ports.last_area;
    let (x, second, third) = (area.x + 2, area.y + 2, area.y + 3);
    let lift = crate::gradient::rgb_color(crate::gradient::POPUP_SEL_BG);
    let lit = |app: &mut App, at: Option<(u16, u16)>| {
        if let Some((px, py)) = at {
            app.handle_mouse(mouse(MouseEventKind::Moved, px, py));
        }
        let buf = draw_buffer(app, 140, 50);
        (buf[(x, second)].bg == lift, buf[(x, third)].bg == lift)
    };
    assert_eq!(lit(&mut app, Some((x, second))), (true, false));
    assert_eq!(lit(&mut app, Some((x, third))), (false, true));
    assert_eq!(lit(&mut app, Some((x, 2))), (false, false));
}

/// #2068: with the secondary side bar open, the Explorer's own OUTLINE
/// section shows the Explorer's focus: its scrollbar thumb takes the focused
/// colour while the Explorer has the keyboard and the plain one after.
#[test]
fn the_secondary_side_bar_leaves_the_explorer_outline_s_focus_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _) = secondary_outline_app(&tmp, 120);
    app.set_sidebar_view(SidebarView::Explorer);
    let focused = app.theme.scrollbar_thumb_focused();
    let thumb_lit = |app: &mut App| {
        let buf = draw_buffer(app, 140, 40);
        let bar = app.outline.last_scrollbar;
        assert!(bar.height > 0, "the Explorer's OUTLINE scrolls");
        (bar.y..bar.bottom()).any(|y| buf[(bar.x, y)].bg == focused)
    };
    assert!(thumb_lit(&mut app), "the Explorer has focus");
    app.focus_pane(Pane::Editor);
    assert!(!thumb_lit(&mut app), "and then it does not");
}

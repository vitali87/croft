//! Terminal panes as a set: splitting, closing, maximizing, folding,
//! reordering, labels and restoring them across launches.

use super::*;

/// #2569: a pane-label lookup whose thread crashed is no longer in flight.
/// The crash notice tells the user; the next lookup then runs on cadence,
/// instead of labels, agent detection and the ssh offer freezing until a
/// restart.
#[test]
fn a_pane_label_lookup_whose_thread_crashed_lets_the_next_one_run() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.label_pass = Some(
        crate::jobs::Job::spawn(
            "pane-labels",
            crate::jobs::Start::Now,
            || -> crate::app::terminal_panes::LabelPass {
                panic!("the lookup crashed (on purpose, in a test)")
            },
        )
        .unwrap(),
    );
    // Not yet time for the next lookup, so only the crashed one settles.
    app.last_label_refresh = std::time::Instant::now();
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(1),
        "the crashed lookup to settle",
        || {
            app.refresh_terminal_labels();
            app.label_pass.is_none()
        },
    );
    let due = std::time::Instant::now()
        .checked_sub(crate::app::terminal_panes::TERMINAL_LABEL_INTERVAL)
        .expect("the clock is past one lookup interval");
    app.last_label_refresh = due;
    app.refresh_terminal_labels();
    assert!(app.last_label_refresh > due, "the next lookup ran");
}

/// The text a frame painted across `r`, one cell per character.
fn painted(term: &ratatui::Terminal<ratatui::backend::TestBackend>, r: Rect) -> String {
    let buf = term.backend().buffer();
    (r.x..r.right())
        .map(|x| buf[(x, r.y)].symbol().to_string())
        .collect()
}

fn chevron_round_trip(app: &mut App, term: &mut ratatui::Terminal<ratatui::backend::TestBackend>) {
    let panel_rows = |app: &App| app.terminals[0].last_area.height;
    let split_rows = panel_rows(app);
    let b = app.panel_hits.maximize_button;
    assert!(b.width > 0, "the panel paints its maximize button");
    assert_eq!(b.y, app.panel_hits.terminal_tab.y, "on the panel's tab row");
    let focus = app.panel_hits.focus_button;
    assert!(focus.width > 0 && b.x >= focus.right(), "rightmost, past ⛶");
    assert!(painted(term, b).contains('\u{eab7}'), "chevron-up");

    left_click(app, b.x + 1, b.y);
    assert!(app.terminal_maximized, "the click maximizes the panel");
    term.draw(|f| app.render(f)).unwrap();
    assert!(
        panel_rows(app) > split_rows,
        "the panes grow over the editor"
    );
    let b = app.panel_hits.maximize_button;
    assert!(
        painted(term, b).contains('\u{eab4}'),
        "chevron-down restores"
    );

    left_click(app, b.x + 1, b.y);
    assert!(!app.terminal_maximized, "the second click restores");
    assert!(app.context_menu.is_none(), "and opens no layout menu");
    term.draw(|f| app.render(f)).unwrap();
    assert_eq!(panel_rows(app), split_rows, "back to the split height");
}

/// Whole-panel maximize (#1980): the panel chevron round-trips over both the
/// welcome screen and an open file without hitting stale editor controls,
/// `Ctrl+Shift+J` zeroes `editor.last_area.height` while keeping its column
/// width so mouse drags select terminal text rather than moving the editor
/// caret, and opening a file from the Explorer restores the editor.
#[test]
fn whole_panel_maximize_chevron_chord_drag_and_file_open_restore() {
    let tmp = tempfile::tempdir().unwrap();
    let probe = tmp.path().join("probe.txt");
    let other = tmp.path().join("a.txt");
    std::fs::write(&probe, "alpha\nbeta\ngamma\n").unwrap();
    std::fs::write(&other, "hello").unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.split_terminal().unwrap();
    let mut term = draw_terminal(&mut app, 160, 30);

    // Over the welcome screen (no open editor tab).
    chevron_round_trip(&mut app, &mut term);

    // Over an open file: the editor claims a real rect in split layout, and
    // the chevron still restores without opening the editor layout menu.
    app.editor.open_pinned(&probe).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let before = app.editor.last_area;
    assert!(
        before.width > 0 && before.height > 0,
        "precondition: open file must claim a non-empty editor rect"
    );
    chevron_round_trip(&mut app, &mut term);

    // Ctrl+Shift+J collapses the editor hit-test rect to zero height while
    // retaining its column width, so a drag in the fullscreen terminal selects
    // terminal text instead of poking the editor caret.
    app.handle_key(key(
        KeyCode::Char('J'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ))
    .unwrap();
    assert!(app.terminal_maximized);
    term.draw(|f| app.render(f)).unwrap();
    assert_eq!(
        app.editor.last_area.height, 0,
        "maximized terminal must collapse editor hit-test rect to zero rows"
    );
    assert!(
        app.editor.last_full_area.width > 0,
        "editor still tracks its column for hit-testing"
    );

    let term_area = app.terminal().last_area;
    assert!(
        term_area.width > 4 && term_area.height > 4,
        "precondition: maximized terminal owns a real rect"
    );
    let click_col = term_area.x + 2;
    let click_row = term_area.y + 2;
    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        click_col,
        click_row,
    ));
    app.handle_mouse(mouse(
        MouseEventKind::Drag(MouseButton::Left),
        click_col + 5,
        click_row,
    ));
    assert!(
        app.terminal().selection().is_some_and(|s| s.has_area()),
        "drag inside maximized terminal must seed a non-empty selection"
    );

    // Opening a file from Explorer over a maximized terminal restores the editor.
    open_from_explorer(&mut app, "a.txt");
    assert!(matches!(app.focus, Pane::Editor));
    assert!(
        !app.terminal_maximized,
        "focusing the editor must restore it from under a maximized terminal"
    );
}

/// Terminal pane split, close, and Command Palette lifecycle (#1562): closing
/// or killing the last pane is refused, palette Split/Rename/Kill act on the
/// active pane, splitting inserts immediately right of the active pane, and
/// closing steps focus cleanly back down to the final pane.
#[test]
fn split_close_and_palette_terminal_lifecycle() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    // Closing or killing the lone pane is refused.
    assert!(!app.close_active_terminal());
    assert_eq!((app.terminals.len(), app.active_terminal), (1, 0));
    app.run_command(crate::widgets::command_palette::Command::TerminalKill);
    assert_eq!(app.terminals.len(), 1);
    assert!(
        app.status.starts_with("Cannot close the last terminal"),
        "{}",
        app.status
    );

    // Palette Split, Rename, and Kill act on the active pane.
    app.focus_pane(Pane::Editor);
    assert!(run_palette_row_titled(&mut app, "Terminal: Split Terminal"));
    assert_eq!(app.terminals.len(), 2);
    assert!(app.show_terminal);
    app.active_terminal = 1;
    assert!(run_palette_row_titled(&mut app, "Terminal: Rename"));
    assert!(matches!(
        app.prompt.as_ref().map(|p| &p.kind),
        Some(PromptKind::RenameTerminal(1))
    ));
    app.prompt = None;
    assert!(run_palette_row_titled(
        &mut app,
        "Terminal: Kill the Active Terminal Instance"
    ));
    assert_eq!(app.terminals.len(), 1);

    // Splitting appends and activates when on the rightmost pane, and inserts
    // immediately to the right of an active non-rightmost pane.
    app.split_terminal().unwrap();
    assert_eq!((app.terminals.len(), app.active_terminal), (2, 1));
    app.split_terminal().unwrap();
    assert_eq!((app.terminals.len(), app.active_terminal), (3, 2));
    let pid_t0 = app.terminals[0].pid();
    let pid_t1 = app.terminals[1].pid();
    let pid_t2 = app.terminals[2].pid();
    app.active_terminal = 0;
    app.split_terminal().unwrap();
    assert_eq!(app.terminals.len(), 4);
    assert_eq!(
        app.active_terminal, 1,
        "split from leftmost must focus the new pane at index 1"
    );
    assert_eq!(app.terminals[0].pid(), pid_t0);
    assert_eq!(app.terminals[2].pid(), pid_t1);
    assert_eq!(app.terminals[3].pid(), pid_t2);

    // Closing active panes drops them down to the final surviving pane.
    app.active_terminal = 3;
    for expected in [(3, 2), (2, 1), (1, 0)] {
        assert!(app.close_active_terminal());
        assert_eq!((app.terminals.len(), app.active_terminal), expected);
    }
}

/// Terminal split and focus chords: `Cmd+Shift+T` unhides a collapsed panel
/// and focuses it, `Cmd+T` / `Ctrl+Shift+t` / `Ctrl+Shift+T` split from any
/// pane without colliding with `Cmd+Shift+T` or `Cmd+Opt+T`.
#[test]
fn terminal_split_and_focus_key_chords() {
    assert!(
        !is_terminal_split_key(key(
            KeyCode::Char('t'),
            KeyModifiers::SUPER | KeyModifiers::SHIFT
        )),
        "Cmd+Shift+T is focus, not split"
    );
    assert!(
        !is_terminal_split_key(key(
            KeyCode::Char('t'),
            KeyModifiers::SUPER | KeyModifiers::ALT
        )),
        "Cmd+Opt+T is iTerm2's relocated New Tab, not split"
    );

    let mut app = editor_app_with_lines(&["x"]);
    app.focus_pane(Pane::Editor);
    app.show_terminal = false;
    app.handle_key(key(
        KeyCode::Char('T'),
        KeyModifiers::SUPER | KeyModifiers::SHIFT,
    ))
    .unwrap();
    assert!(
        app.show_terminal,
        "Cmd+Shift+T must unhide a collapsed terminal panel"
    );
    assert!(matches!(app.focus, Pane::Terminal));

    for (label, chord) in [
        ("Cmd+T", key(KeyCode::Char('t'), KeyModifiers::SUPER)),
        (
            "Ctrl+Shift+t",
            key(
                KeyCode::Char('t'),
                KeyModifiers::CONTROL | KeyModifiers::SHIFT,
            ),
        ),
        (
            "Ctrl+Shift+T",
            key(
                KeyCode::Char('T'),
                KeyModifiers::CONTROL | KeyModifiers::SHIFT,
            ),
        ),
    ] {
        app.focus_pane(Pane::Editor);
        let before = app.terminals.len();
        app.handle_key(chord).unwrap();
        assert_eq!(
            app.terminals.len(),
            before + 1,
            "{label} must split the terminal globally"
        );
        assert_eq!(app.active_terminal, before, "{label} activates new pane");
    }
}

/// Header `[+]` and `[-]` mouse targets: `[+]` wins over the terminal
/// splitter on the same row without starting a drag, and `[-]` closes the
/// clicked pane whether active or non-active while preserving the active pane.
#[test]
fn terminal_header_add_and_close_button_clicks() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    // Splitter and [+] share a row: [+] splits and must not start a splitter drag.
    app.terminal_splitter_y = Some(30);
    app.panel_hits.add_buttons = vec![Rect {
        x: 50,
        y: 30,
        width: 3,
        height: 1,
    }];
    left_click(&mut app, 51, 30);
    assert!(
        !matches!(app.gesture, Some(Gesture::Splitter(_))),
        "click on [+] must not start a splitter drag"
    );
    assert_eq!((app.terminals.len(), app.active_terminal), (2, 1));

    // Three panes with rightmost active: clicking [-] on leftmost closes idx 0
    // and shifts active_terminal so the same rightmost pane stays active.
    app.split_terminal().unwrap();
    assert_eq!((app.terminals.len(), app.active_terminal), (3, 2));
    let pid_left = app.terminals[0].pid();
    let pid_right = app.terminals[2].pid();
    app.panel_hits.close_buttons = vec![
        Rect {
            x: 10,
            y: 30,
            width: 3,
            height: 1,
        },
        Rect {
            x: 30,
            y: 30,
            width: 3,
            height: 1,
        },
        Rect {
            x: 50,
            y: 30,
            width: 3,
            height: 1,
        },
    ];
    left_click(&mut app, 11, 30);
    assert_eq!(app.terminals.len(), 2);
    assert!(
        app.terminals.iter().all(|t| t.pid() != pid_left),
        "clicked leftmost terminal must be gone"
    );
    assert_eq!(app.terminals[1].pid(), pid_right);
    assert_eq!(
        app.active_terminal, 1,
        "active index shifts down so the same terminal stays active"
    );

    // Clicking [-] on the active pane drops it too.
    app.panel_hits.close_buttons = vec![
        Rect {
            x: 10,
            y: 30,
            width: 3,
            height: 1,
        },
        Rect {
            x: 50,
            y: 30,
            width: 3,
            height: 1,
        },
    ];
    left_click(&mut app, 51, 30);
    assert_eq!(app.terminals.len(), 1);
}

/// Terminal cycling (#313, #843): requires Super off Termux, stays put on a
/// lone pane, wraps forward and backward via API and `Cmd+[`/`]`/`{`/`}`, and
/// skips folded panes in both cycling and palette focus commands.
#[test]
fn terminal_cycling_wraps_handles_bracket_chords_and_skips_collapsed_panes() {
    use crate::widgets::command_palette::Command;

    assert!(is_terminal_cycle_key(key(
        KeyCode::Char(']'),
        KeyModifiers::SUPER
    )));
    assert!(!is_terminal_cycle_key(key(
        KeyCode::Char(']'),
        KeyModifiers::CONTROL
    )));
    assert!(is_terminal_cycle_back_key(key(
        KeyCode::Char('['),
        KeyModifiers::SUPER
    )));

    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.run_command(Command::FocusNextTerminal);
    assert_eq!(app.active_terminal, 0);
    app.run_command(Command::FocusPreviousTerminal);
    assert_eq!(app.active_terminal, 0);

    // Three panes: forward and backward wrap, plus Cmd+]/[ and Cmd+}/{ chords.
    app.split_terminal().unwrap();
    app.split_terminal().unwrap();
    app.active_terminal = 0;
    for want in [1, 2, 0] {
        app.cycle_terminal();
        assert_eq!(app.active_terminal, want, "forward cycle wrap");
    }
    for want in [2, 1, 0] {
        app.cycle_terminal_back();
        assert_eq!(app.active_terminal, want, "backward cycle wrap");
    }
    app.focus = Pane::Terminal;
    let _ = app.handle_key(key(KeyCode::Char(']'), KeyModifiers::SUPER));
    assert_eq!(app.active_terminal, 1, "Cmd+] moves right");
    let _ = app.handle_key(key(KeyCode::Char('}'), KeyModifiers::SUPER));
    assert_eq!(app.active_terminal, 2, "Cmd+}} moves right");
    let _ = app.handle_key(key(KeyCode::Char('['), KeyModifiers::SUPER));
    assert_eq!(app.active_terminal, 1, "Cmd+[ moves left");
    let _ = app.handle_key(key(KeyCode::Char('{'), KeyModifiers::SUPER));
    assert_eq!(app.active_terminal, 0, "Cmd+{{ moves left");

    // Four panes with pane 1 folded: both raw cycle and focus commands skip it,
    // and restoring all panes returns to single-step cycling.
    app.split_terminal().unwrap();
    app.toggle_terminal_collapse(1);
    app.active_terminal = 0;
    app.cycle_terminal();
    assert_eq!(app.active_terminal, 2, "forward cycling skips folded strip");
    assert!(!app.terminals[app.active_terminal].collapsed);
    app.cycle_terminal_back();
    assert_eq!(
        app.active_terminal, 0,
        "backward cycling skips folded strip"
    );
    app.run_command(Command::FocusNextTerminal);
    assert_eq!(
        app.active_terminal, 2,
        "FocusNextTerminal skips folded strip"
    );
    app.run_command(Command::FocusPreviousTerminal);
    assert_eq!(
        app.active_terminal, 0,
        "FocusPreviousTerminal skips folded strip"
    );

    app.restore_all_terminal_panes();
    app.active_terminal = 0;
    app.cycle_terminal();
    assert_eq!(app.active_terminal, 1, "unfolded row steps by one");
}

/// #2832: a closed pane whose undo window lapsed ends in the background so
/// `reap_closed_terminals` returns immediately even when its shell ignores
/// SIGHUP, and `wait_for_ending_terminals` waits until ending shells are
/// reaped while leaving live panes running.
#[test]
fn reaping_closed_stubborn_panes_runs_off_ui_thread_and_wait_reaps_them() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let close_stubborn = |app: &mut App| -> libc::pid_t {
        // The marker is assembled at run time so the pane's command echo never
        // satisfies the wait before the HUP trap is armed.
        let stubborn = PtyTerminal::new_running(
            "/bin/sh",
            &[
                String::from("-c"),
                String::from("trap '' HUP; x=ar; echo \"${x}med\"; while :; do sleep 1; done"),
            ],
            tmp.path(),
        )
        .unwrap();
        let pid = stubborn.pid().expect("the shell is running") as libc::pid_t;
        app.insert_terminal(stubborn);
        let idx = app.active_terminal;
        crate::test_budget::await_spawned(
            crate::test_budget::tests::SHELL_PAINT_BASE,
            "the shell to ignore hang-up",
            || {
                app.terminals[idx]
                    .grid_lines()
                    .0
                    .iter()
                    .any(|l| l.contains("armed"))
            },
        );
        assert!(app.close_terminal_at(idx));
        for parked in &mut app.closed_terminals {
            parked.closed_at =
                std::time::Instant::now() - UNDO_CLOSE_GRACE - std::time::Duration::from_secs(1);
        }
        pid
    };

    // Non-blocking reap tick returns at once and finishes in the background.
    let pid1 = close_stubborn(&mut app);
    let reap = std::time::Instant::now();
    app.reap_closed_terminals();
    let took = reap.elapsed();
    assert!(app.closed_terminals.is_empty(), "expired pane is reaped");
    assert!(
        took < std::time::Duration::from_millis(100),
        "reap waited {took:?} for the shell to end"
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !app.ending_terminals.is_empty() {
        assert!(
            std::time::Instant::now() < deadline,
            "the pane must finish ending"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
        app.reap_closed_terminals();
    }
    // SAFETY: signal 0 only asks whether the pid exists.
    assert_ne!(
        unsafe { libc::kill(pid1, 0) },
        0,
        "the shell that ignored hang-up was killed and reaped"
    );

    // Explicit exit-time wait reaps ending shells while keeping live panes.
    let pid2 = close_stubborn(&mut app);
    app.reap_closed_terminals();
    let live = app.terminals.len();
    app.wait_for_ending_terminals();
    assert!(app.ending_terminals.is_empty());
    // SAFETY: signal 0 only asks whether the pid exists.
    assert_ne!(
        unsafe { libc::kill(pid2, 0) },
        0,
        "the closed pane's shell was killed and reaped"
    );
    assert_eq!(app.terminals.len(), live, "the live panes stay");
}

/// #912: a non-last pane whose shell exits closes immediately without parking
/// for undo-close; the last pane stays open waiting for input, counts as not
/// live, and starts a fresh shell on either a keypress or a paste.
#[test]
fn exited_shell_closes_split_pane_and_restarts_last_pane_on_key_or_paste() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.split_terminal().unwrap();
    let survivor = app.terminals[0].uid();

    // Split pane exits with code 2 -> auto-closes without parking.
    app.terminals[1].write_input(b"exit 2\n");
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(1500),
        "the exited pane to close",
        || {
            app.drain_terminal_bells();
            app.terminals.len() == 1
        },
    );
    assert_eq!(app.terminals[0].uid(), survivor);
    assert_eq!(app.active_terminal, 0);
    assert!(app.closed_terminals.is_empty(), "not parked for undo-close");
    assert!(app.status.ends_with("exited with code 2"), "{}", app.status);

    // Last pane exits -> stays open until a keypress starts a fresh shell.
    let dead1 = app.terminals[0].uid();
    app.terminals[0].write_input(b"exit\n");
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(1500),
        "the last pane's shell to exit",
        || {
            app.drain_terminal_bells();
            app.terminals[0].has_exited()
        },
    );
    assert_eq!(app.terminals.len(), 1);
    assert_eq!(app.live_terminal_count(), 0);
    assert!(app.status.ends_with("start a new shell"), "{}", app.status);
    app.focus_pane(Pane::Terminal);
    app.handle_key(key(KeyCode::Char('l'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.terminals.len(), 1);
    assert_ne!(app.terminals[0].uid(), dead1, "key starts a new shell");
    assert!(!app.terminals[0].has_exited());
    assert!(app.closed_terminals.is_empty());
    assert_eq!(app.status, "Started a new shell");

    // A paste into an exited last pane also starts a new shell with no prompt.
    let dead2 = app.terminals[0].uid();
    app.terminals[0].write_input(b"exit\n");
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(1500),
        "the restarted pane's shell to exit",
        || {
            app.drain_terminal_bells();
            app.terminals[0].has_exited()
        },
    );
    app.paste_terminal_input(b"ls\n");
    assert_eq!(app.terminals.len(), 1);
    assert_ne!(app.terminals[0].uid(), dead2, "paste starts a new shell");
    assert!(
        app.pending_terminal_paste.is_none(),
        "no paste prompt for a dead shell"
    );
    assert_eq!(app.status, "Started a new shell");
}

/// #1980 negative guards: the focus button needs two terminals and the
/// TERMINAL tab, panel-row controls never overlap tabs on narrow widths, and
/// a one-row window drops every tab-row hit rect.
#[test]
fn panel_row_controls_visibility_narrow_clipping_and_one_row_window() {
    let (_tmp, mut app, mut term) = app_with_terminal_panes(1);
    assert_eq!(app.panel_hits.focus_button, Rect::default(), "one terminal");
    assert!(app.panel_hits.maximize_button.width > 0);

    app.split_terminal().unwrap();
    app.bottom_panel_tab = BottomPanelTab::Problems;
    term.draw(|f| app.render(f)).unwrap();
    assert_eq!(app.panel_hits.focus_button, Rect::default(), "PROBLEMS tab");
    assert!(
        app.panel_hits.maximize_button.width > 0,
        "chevron stays on every tab"
    );

    app.show_terminal = false;
    term.draw(|f| app.render(f)).unwrap();
    assert_eq!(
        app.panel_hits.maximize_button,
        Rect::default(),
        "hidden panel drops chevron"
    );

    // Narrow panel sweep: controls give way rather than covering a tab.
    app.show_terminal = true;
    app.bottom_panel_tab = BottomPanelTab::Terminal;
    app.show_tree = false;
    for w in (30..=70).step_by(4) {
        draw(&mut app, w, 30);
        let tabs = [
            app.panel_hits.problems_tab,
            app.panel_hits.output_tab,
            app.panel_hits.terminal_tab,
            app.panel_hits.ports_tab,
            app.panel_hits.captures_tab,
        ];
        let last_tab = tabs.iter().map(|r| r.right()).max().unwrap();
        for b in [app.panel_hits.maximize_button, app.panel_hits.focus_button] {
            assert!(
                b.is_empty() || b.x > last_tab,
                "width {w}: control {b:?} overlaps tab ending at {last_tab}"
            );
        }
        if w == 30 {
            assert_eq!(app.panel_hits.maximize_button, Rect::default(), "no room");
        }
    }
    assert!(app.panel_hits.focus_button.width > 0, "room for both at 70");

    // One-row window: no tab row is painted, so no stale panel-row targets remain.
    app.show_tree = true;
    app.toggle_terminal_maximize();
    term.draw(|f| app.render(f)).unwrap();
    assert!(app.panel_hits.maximize_button.width > 0, "precondition");
    assert!(app.panel_hits.focus_button.width > 0, "precondition");
    assert!(app.panel_hits.terminal_tab.width > 0, "precondition");

    let mut one = ratatui::Terminal::new(ratatui::backend::TestBackend::new(160, 1)).unwrap();
    one.draw(|f| app.render(f)).unwrap();
    assert!(
        !painted(&one, Rect::new(0, 0, 160, 1)).contains("TERMINAL"),
        "setup: no tab row is on screen"
    );
    assert_eq!(app.panel_hits.maximize_button, Rect::default());
    assert_eq!(app.panel_hits.focus_button, Rect::default());
    assert_eq!(app.panel_hits.terminal_tab, Rect::default());
}

/// Croft Loch hangs a lone terminal's `∨ +` on the tab row, between the last
/// tab and the panel chevron, so the panel's controls share one row and the
/// pane's top edge stays a clean rule. Croft Black keeps them on the pane,
/// and splitting to two panes moves them back onto each pane's header row.
#[test]
fn croft_loch_hangs_a_lone_terminals_buttons_on_the_tab_row() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.show_tree = false;
    let term = draw_terminal(&mut app, 140, 40);
    let strip_y = app.panel_hits.terminal_tab.y;
    let tabs_end = [
        app.panel_hits.problems_tab,
        app.panel_hits.output_tab,
        app.panel_hits.terminal_tab,
        app.panel_hits.ports_tab,
        app.panel_hits.captures_tab,
    ]
    .iter()
    .map(|r| r.right())
    .max()
    .unwrap();
    let (add, caret, chevron) = (
        app.panel_hits.add_buttons[0],
        app.panel_hits.profile_buttons[0],
        app.panel_hits.maximize_button,
    );
    assert_eq!((add.y, caret.y), (strip_y, strip_y), "on the tab row");
    assert!(
        caret.x > tabs_end && caret.right() == add.x,
        "{caret:?} {add:?}"
    );
    assert_eq!(add.right(), chevron.x, "`+` meets the chevron's padding");
    let pane = app.terminals[0].last_area;
    let edge: String = (pane.x..pane.right())
        .map(|x| term.backend().buffer()[(x, pane.y)].symbol().to_string())
        .collect();
    assert!(
        edge.chars().all(|c| c == '\u{2594}'),
        "the pane's top edge is one unbroken rule: {edge:?}"
    );

    // Croft Black keeps them on the pane, as before.
    let loch = app.theme;
    app.apply_theme(crate::theme::Theme::BLACK);
    draw(&mut app, 140, 40);
    assert_eq!(
        app.panel_hits.add_buttons[0].y,
        app.terminals[0].last_area.y
    );
    app.apply_theme(loch);
    draw(&mut app, 140, 40);

    // Clicking `+` on the tab row splits, and two panes move buttons back to each pane.
    left_click(&mut app, add.x + 1, add.y);
    assert_eq!(app.terminals.len(), 2, "the `+` still splits");
    draw(&mut app, 140, 40);
    assert_eq!(
        app.panel_hits.add_buttons[0].y,
        app.terminals[0].last_area.y
    );
}

/// #510: a pane skipped by rendering — whether hidden under single-pane
/// maximize or folded into a collapsed strip — must clear `last_inner` as
/// well as `last_area` so terminal image overlays cannot anchor to stale rects.
#[test]
fn hidden_and_collapsed_panes_drop_last_inner() {
    let (_tmp, mut app, mut term) = app_with_terminal_panes(3);
    let active = app.active_terminal;
    let hidden = (0..app.terminals.len()).find(|i| *i != active).unwrap();
    assert!(
        app.terminals[hidden].last_inner.width > 0,
        "precondition: split pane painted a real inner rect"
    );

    app.terminal_pane_maximized = true;
    term.draw(|f| app.render(f)).unwrap();
    assert_eq!(
        app.terminals[hidden].last_inner,
        Rect::default(),
        "maximized-away pane must drop last_inner"
    );

    app.terminal_pane_maximized = false;
    term.draw(|f| app.render(f)).unwrap();
    assert!(app.terminals[1].last_inner.width > 0, "precondition");
    app.toggle_terminal_collapse(1);
    term.draw(|f| app.render(f)).unwrap();
    assert_eq!(
        app.terminals[1].last_inner,
        Rect::default(),
        "collapsed pane must drop last_inner too"
    );
}

/// Single-pane focus/maximize mode (#1980): the panel-row `⛶` button and
/// `Cmd+K M` toggle focus mode on the active pane, the maximized pane spans
/// the panel while hidden panes drop hit rects and appear in the vertical
/// rail, clicking a rail row switches panes while staying maximized, and
/// closing down to one terminal exits focus mode.
#[test]
fn pane_focus_mode_toggle_rail_navigation_and_close_exit() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.split_terminal().unwrap();
    app.split_terminal().unwrap();
    app.active_terminal = 1;
    let mut term = draw_terminal(&mut app, 180, 40);

    // Focus button sits on the tab row right of TERMINAL with ⛶ and toggles on.
    let b = app.panel_hits.focus_button;
    assert!(b.width > 0, "two or more terminals paint the focus button");
    assert_eq!(b.y, app.panel_hits.terminal_tab.y);
    assert!(b.x > app.panel_hits.terminal_tab.right());
    assert!(painted(&term, b).contains('\u{eb4c}'), "the ⛶ glyph");
    left_click(&mut app, b.x + 1, b.y);
    assert!(app.terminal_pane_maximized);
    assert_eq!(app.active_terminal, 1, "focus mode keeps the active pane");

    // Maximized layout: restore glyph, full width, hidden rects cleared, vertical rail.
    term.draw(|f| app.render(f)).unwrap();
    let b = app.panel_hits.focus_button;
    assert!(
        painted(&term, b).contains('\u{eb4d}'),
        "button turns into restore"
    );
    assert!(
        app.terminals[1].last_area.width >= 100,
        "maximized pane spans panel width, got {}",
        app.terminals[1].last_area.width
    );
    for (i, t) in app.terminals.iter().enumerate() {
        if i != 1 {
            assert_eq!(t.last_area, Rect::default(), "hidden pane {i} clears rect");
        }
    }
    assert_eq!(app.panel_hits.rail_rows.len(), 3);
    let xs: std::collections::HashSet<u16> = app.panel_hits.rail_rows.iter().map(|r| r.x).collect();
    let ys: std::collections::HashSet<u16> = app.panel_hits.rail_rows.iter().map(|r| r.y).collect();
    assert_eq!(xs.len(), 1, "rail rows stack in one column");
    assert_eq!(ys.len(), 3, "each rail row sits on its own line");

    // Clicking a rail row switches the maximized pane while staying maximized.
    let r = app.panel_hits.rail_rows[0];
    left_click(&mut app, r.x + 1, r.y);
    assert_eq!(app.active_terminal, 0);
    assert!(app.terminal_pane_maximized);
    term.draw(|f| app.render(f)).unwrap();
    assert!(app.terminals[0].last_area.width >= 100);

    // Clicking the focus button again restores the split.
    left_click(&mut app, b.x + 1, b.y);
    assert!(!app.terminal_pane_maximized);

    // Cmd+K M toggles focus mode on and off.
    app.handle_key(key(KeyCode::Char('k'), KeyModifiers::SUPER))
        .unwrap();
    app.handle_key(key(KeyCode::Char('m'), KeyModifiers::NONE))
        .unwrap();
    assert!(app.terminal_pane_maximized, "Cmd+K M maximizes");
    app.handle_key(key(KeyCode::Char('k'), KeyModifiers::SUPER))
        .unwrap();
    app.handle_key(key(KeyCode::Char('m'), KeyModifiers::NONE))
        .unwrap();
    assert!(!app.terminal_pane_maximized, "Cmd+K M restores");

    // Closing down to a lone terminal exits focus mode automatically.
    assert!(app.close_terminal_at(2));
    app.terminal_pane_maximized = true;
    assert!(app.close_terminal_at(0));
    assert!(
        !app.terminal_pane_maximized,
        "a lone terminal exits maximize mode"
    );
}

/// Maximized terminal rail presentation: Croft Loch's selected-row anatomy
/// (`ROW_BAR` accent band for active, muted for inactive), fixed
/// `TERMINAL_RAIL_W` width truncating labels to 4 chars, and strict clipping
/// when the rail is clamped beside a secondary side bar.
#[test]
fn maximized_rail_column_width_clamping_and_croft_loch_styling() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let t = crate::theme::tones(app.theme).expect("Croft Loch is the default");
    app.split_terminal().unwrap();
    app.terminal_pane_maximized = true;
    app.active_terminal = 0;
    app.focus_pane(Pane::Terminal);

    // Croft Loch active/inactive row anatomy.
    app.terminals[0].set_manual_name(Some(String::from("zsh")));
    app.terminals[1].set_manual_name(Some(String::from("logs")));
    let mut term = draw_terminal(&mut app, 180, 40);
    {
        let buf = term.backend().buffer();
        let (on, off) = (app.panel_hits.rail_rows[0], app.panel_hits.rail_rows[1]);
        let bar = &buf[(on.x, on.y)];
        assert_eq!(
            (bar.symbol(), bar.fg),
            (crate::widgets::surface::ROW_BAR, t.accent())
        );
        assert_eq!(bar.bg, t.band_on(t.canvas));
        let z = (on.x..on.right())
            .find(|&x| buf[(x, on.y)].symbol() == "z")
            .unwrap();
        assert_eq!(buf[(z, on.y)].fg, t.text());
        assert!(!buf[(z, on.y)].modifier.contains(Modifier::BOLD));
        let l = (off.x..off.right())
            .find(|&x| buf[(x, off.y)].symbol() == "l")
            .unwrap();
        assert_eq!(buf[(l, off.y)].fg, t.muted());
        assert_ne!(buf[(l, off.y)].bg, t.band_on(t.canvas));
    }

    // Fixed narrow width showing exactly 4 label characters.
    app.terminals[1].set_manual_name(Some(String::from("a-very-long-terminal-pane-name")));
    term.draw(|f| app.render(f)).unwrap();
    for r in &app.panel_hits.rail_rows {
        assert_eq!(r.width, TERMINAL_RAIL_W);
    }
    let rail = app.panel_hits.rail_rows[1];
    let cells = painted(&term, rail);
    assert!(
        cells.contains("a-ve") && !cells.contains("a-ver"),
        "rail row must show first 4 label chars, got {cells:?}"
    );

    // Clamped rail beside the secondary side bar never bleeds past its column.
    app.terminals[0].set_manual_name(Some(String::from("§§§§")));
    app.terminals[1].set_manual_name(Some(String::from("§§§§")));
    app.secondary_side_bar_visible = true;
    app.sidebar_width = 21;
    let narrow = draw_terminal(&mut app, 80, 24);
    assert!(
        app.panel_hits
            .rail_rows
            .iter()
            .any(|r| r.width < TERMINAL_RAIL_W),
        "layout must clamp the rail to test clipping"
    );
    for rail in &app.panel_hits.rail_rows {
        let past = rail.x + rail.width;
        let inside = painted(&narrow, *rail);
        assert!(
            inside.contains('§'),
            "rail must paint part of its label, got {inside:?}"
        );
        let bleed = painted(&narrow, Rect::new(past, rail.y, 80 - past, 1));
        assert!(
            !bleed.contains('§'),
            "rail label bled past its column into {bleed:?}"
        );
    }
}

/// A rail taller than the panel scrolls to keep the active terminal visible
/// and responds to the mouse wheel instead of dropping off-window terminals.
#[test]
fn a_rail_taller_than_the_panel_scrolls_instead_of_dropping_terminals() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    for _ in 0..5 {
        app.split_terminal().unwrap();
    }
    app.terminal_pane_maximized = true;
    app.terminal_height = Some(TERMINAL_HEIGHT_MIN);
    let mut term = draw_terminal(&mut app, 180, 40);

    let live = |app: &App| -> usize {
        app.panel_hits
            .rail_rows
            .iter()
            .filter(|r| r.width > 0)
            .count()
    };
    assert!(
        live(&app) < app.terminals.len(),
        "layout must actually overflow the rail"
    );
    assert_eq!(app.panel_hits.rail_rows.len(), app.terminals.len());
    assert!(
        app.panel_hits.rail_rows[app.active_terminal].width > 0,
        "rail must scroll to keep the active terminal visible"
    );

    let rail = app.panel_hits.rail;
    assert!(rail.width > 0, "rail records its area for wheel events");
    for _ in 0..app.terminals.len() {
        app.handle_mouse(mouse(MouseEventKind::ScrollUp, rail.x, rail.y));
    }
    term.draw(|f| app.render(f)).unwrap();
    assert!(
        app.panel_hits.rail_rows[0].width > 0,
        "scrolling rail up must reach the first terminal"
    );
}

/// Long pane labels — measured in display cells for both single-width (`§`)
/// and double-width (`項`) glyphs — clip cleanly before the header button strip
/// even with broadcast prefixes enabled (#313, #1980).
#[test]
fn a_long_pane_label_never_overpaints_the_header_buttons() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    for _ in 0..3 {
        app.split_terminal().unwrap();
    }
    app.broadcast_input = true;
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 30)).unwrap();
    for name in ["§".repeat(30), "項".repeat(30)] {
        assert_pane_pill_clears_its_buttons(&mut app, &mut term, &name);
    }
}

fn assert_pane_pill_clears_its_buttons(
    app: &mut App,
    term: &mut ratatui::Terminal<ratatui::backend::TestBackend>,
    name: &str,
) {
    for t in app.terminals.iter_mut() {
        t.set_manual_name(Some(String::from(name)));
    }
    term.draw(|f| app.render(f)).unwrap();
    let glyph = name.chars().next().unwrap();

    let mut checked = 0;
    let families: [(&str, &Vec<Rect>, char); 1] =
        [("collapse", &app.panel_hits.collapse_buttons, '\u{eab5}')];
    for (i, pill) in app.panel_hits.pane_labels.iter().enumerate() {
        let painted_btns: Vec<(&str, Rect, char)> = families
            .iter()
            .filter(|(_, rects, _)| rects[i].width > 0)
            .map(|(f, rects, want)| (*f, rects[i], *want))
            .collect();
        if painted_btns.is_empty() {
            continue;
        }
        let leftmost = painted_btns.iter().map(|(_, r, _)| r.x).min().unwrap();
        assert!(
            pill.width > 0 && pill.x + pill.width + 1 >= leftmost,
            "pane {i}'s pill must reach the button strip, pill={pill:?} strip starts at {leftmost}"
        );
        for (family, btn, want) in painted_btns {
            let cells = painted(term, btn);
            assert!(
                !cells.contains(glyph),
                "pane {i}'s {glyph:?} label painted over its {family} button: {cells:?}"
            );
            assert!(
                cells.contains(want),
                "pane {i}'s {family} glyph must survive a {glyph:?} label, got {cells:?}"
            );
            checked += 1;
        }
    }
    assert!(
        checked >= 4,
        "this layout must paint the collapse button on every pane to test"
    );
}

/// Renaming a terminal pane via the prompt sets its label, renders it once a
/// second pane is open, and clears back to the automatic label on blank input.
#[test]
fn terminal_pane_rename_prompt_and_label_display() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.bottom_panel_tab = BottomPanelTab::Terminal;
    app.show_terminal = true;

    app.begin_rename_terminal(0);
    match app.prompt.as_mut() {
        Some(p) => {
            assert!(matches!(p.kind, super::PromptKind::RenameTerminal(0)));
            p.buffer = "server".into();
        }
        None => panic!("rename prompt did not open"),
    }
    app.commit_prompt();
    assert_eq!(app.terminals[0].label(), "server");

    // Split to two panes so the header pill paints the pane label.
    app.split_terminal().unwrap();
    let screen = draw_screen(&mut app, 160, 50);
    assert!(screen.contains("server"), "named pane shows its label");

    // Blank rename clears the manual name back to the automatic label.
    app.begin_rename_terminal(0);
    app.prompt.as_mut().unwrap().buffer = "   ".into();
    app.commit_prompt();
    assert_ne!(
        app.terminals[0].label(),
        "server",
        "blank rename clears the manual name"
    );
}

/// Profile caret and new-profile prompt: clicking the profile caret opens an
/// anchored shell-profile menu, and submitting an unsafe profile name keeps
/// the prompt open with an inline error.
#[test]
fn terminal_profile_caret_menu_and_unsafe_profile_name_validation() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.bottom_panel_tab = BottomPanelTab::Terminal;
    app.show_terminal = true;
    draw(&mut app, 140, 50);
    let caret = *app
        .panel_hits
        .profile_buttons
        .first()
        .expect("profile caret is rendered on the pane header");
    assert!(app.context_menu.is_none());
    left_click(&mut app, caret.x, caret.y);
    let menu = app
        .context_menu
        .as_ref()
        .expect("context menu opens on caret click");
    assert_eq!(menu.origin, (caret.x, caret.y + 1));
    assert!(!menu.items.is_empty(), "menu lists shells");
    assert!(
        menu.items.iter().all(|e| matches!(
            e,
            MenuEntry::Item {
                action: MenuAction::NewTerminalWithProfile(_),
                ..
            }
        )),
        "every row opens a new terminal with a shell profile"
    );

    app.prompt = Some(Prompt {
        label: String::from("New profile name"),
        buffer: String::from("../escape"),
        caret: usize::MAX,
        anchor: None,
        kind: PromptKind::NewProfile,
        target_dir: tmp.path().to_path_buf(),
        error: None,
    });
    app.commit_prompt();
    let p = app.prompt.as_ref().expect("prompt stays open on bad name");
    assert!(
        p.error
            .as_deref()
            .is_some_and(|e| e.contains("profile name")),
        "{:?}",
        p.error
    );
}

/// Reordering panes keeps `active_terminal` attached to the same underlying
/// terminal, ignores no-op and out-of-range indices, and defers session disk
/// persistence off the input path until `flush_terminal_session`.
#[test]
fn reordering_panes_tracks_active_ignores_oob_and_defers_session_write() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.terminal_session_path = tmp.path().join("terminal-sessions.json");
    app.split_terminal().unwrap();
    app.split_terminal().unwrap();
    for (i, name) in ["one", "two", "three"].iter().enumerate() {
        app.terminals[i].set_manual_name(Some((*name).to_string()));
    }
    let _ = std::fs::remove_file(&app.terminal_session_path);

    app.active_terminal = 0;
    app.move_terminal(0, 2);
    let order: Vec<&str> = app.terminals.iter().map(|t| t.label()).collect();
    assert_eq!(order, ["two", "three", "one"]);
    assert_eq!(app.active_terminal, 2, "dragged pane stays active");
    assert!(
        !app.terminal_session_path.exists(),
        "session write must not sit on the input path"
    );
    assert!(app.terminal_session_dirty, "move is marked pending");
    app.flush_terminal_session();
    assert!(
        app.terminal_session_path.exists(),
        "deferred write lands on flush"
    );
    assert!(!app.terminal_session_dirty);

    app.active_terminal = 1; // "three"
    app.move_terminal(2, 0); // move "one" back to front
    let order: Vec<&str> = app.terminals.iter().map(|t| t.label()).collect();
    assert_eq!(order, ["one", "two", "three"]);
    assert_eq!(
        app.terminals[app.active_terminal].label(),
        "three",
        "unrelated active pane keeps its terminal when indices shift"
    );

    app.move_terminal(1, 1);
    app.move_terminal(9, 0);
    app.move_terminal(0, 9);
    let order: Vec<&str> = app.terminals.iter().map(|t| t.label()).collect();
    assert_eq!(order, ["one", "two", "three"]);
}

/// Mouse-driven pane drag-reordering: repeated drag reports over one slot
/// with no intervening redraw settle without flip-flopping, and dragging both
/// a side-by-side label pill and a maximized rail row reorders end to end.
#[test]
fn dragging_pane_labels_and_rail_rows_reorders_without_flip_flop() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.split_terminal().unwrap();
    app.split_terminal().unwrap();
    for (i, name) in ["one", "two", "three"].iter().enumerate() {
        app.terminals[i].set_manual_name(Some((*name).to_string()));
    }
    let mut term = draw_terminal(&mut app, 180, 50);

    // Four queued Drag reports over slot 1 with no redraw between them.
    let grab = app.panel_hits.pane_labels[0];
    assert!(grab.width > 0, "pane label records a drag handle");
    let dest = app.terminals[1].last_area;
    let (dx, dy) = (dest.x + dest.width / 2, dest.y + dest.height / 2);
    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        grab.x + 1,
        grab.y,
    ));
    for _ in 0..4 {
        app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), dx, dy));
    }
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), dx, dy));
    let order: Vec<&str> = app.terminals.iter().map(|t| t.label()).collect();
    assert_eq!(
        order,
        ["two", "one", "three"],
        "pane settles where pointer is regardless of drag event parity"
    );

    // Side-by-side drag from first slot to third slot.
    term.draw(|f| app.render(f)).unwrap();
    let grab = app.panel_hits.pane_labels[0];
    let dest = app.terminals[2].last_area;
    let (dx, dy) = (dest.x + dest.width / 2, dest.y + 2);
    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        grab.x + 1,
        grab.y,
    ));
    app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), dx, dy));
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), dx, dy));
    let order: Vec<&str> = app.terminals.iter().map(|t| t.label()).collect();
    assert_eq!(order, ["one", "three", "two"], "label drag moves pane");
    assert_eq!(app.active_terminal, 2, "dragged pane lands focused");

    // Maximize mode: drag top rail row onto bottom rail row.
    app.terminal_pane_maximized = true;
    term.draw(|f| app.render(f)).unwrap();
    let from_row = app.panel_hits.rail_rows[0];
    let to_row = app.panel_hits.rail_rows[2];
    assert!(from_row.width > 0 && to_row.width > 0, "rail rows painted");
    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        from_row.x + 1,
        from_row.y,
    ));
    app.handle_mouse(mouse(
        MouseEventKind::Drag(MouseButton::Left),
        to_row.x + 1,
        to_row.y,
    ));
    app.handle_mouse(mouse(
        MouseEventKind::Up(MouseButton::Left),
        to_row.x + 1,
        to_row.y,
    ));
    let order: Vec<&str> = app.terminals.iter().map(|t| t.label()).collect();
    assert_eq!(order, ["three", "two", "one"], "rail drag moves row");
}

/// Terminal session restore and pruning (#1458, #307/#422): local launch
/// (`respawn: false`) skips saved ended plain panes and keeps the single
/// default shell; respawn restore resurrects pane layout, names, focus, and
/// live shells; closing back to one unnamed pane prunes the saved entry.
#[test]
fn terminal_session_restore_respawn_local_skip_and_prune() {
    let tmp = tempfile::tempdir().unwrap();
    let session_path = tmp.path().join("sessions.json");
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.terminal_session_path = session_path.clone();
    app.split_terminal().unwrap();
    app.terminals[1].set_manual_name(Some(String::from("srv")));
    app.active_terminal = 1;
    app.save_terminal_session();
    let raw = std::fs::read_to_string(&session_path).unwrap();
    assert!(raw.contains("srv"), "session records pane names: {raw}");
    drop(app);

    // Local launch (`respawn = false`): keeps the one default terminal.
    let mut app2 = App::new(tmp.path().to_path_buf()).unwrap();
    app2.terminal_session_path = session_path.clone();
    let default_pane = app2.terminals[0].uid();
    app2.restore_terminal_session_with(false);
    assert_eq!(app2.terminals.len(), 1, "local launch keeps one terminal");
    assert_eq!(app2.terminals[0].uid(), default_pane);
    assert_ne!(app2.terminals[0].label(), "srv");
    assert_eq!(app2.active_terminal, 0);
    assert!(
        !app2.status.contains("Restored terminal session"),
        "{}",
        app2.status
    );

    // Respawn restore (`respawn = true`): brings back layout, names, focus, live shell.
    app2.restore_terminal_session_with(true);
    assert_eq!(app2.terminals.len(), 2, "both panes come back");
    assert_eq!(app2.terminals[1].label(), "srv", "names survive");
    assert_eq!(app2.active_terminal, 1, "focus returns to active pane");
    app2.terminals[1].write_input(b"s=ali; echo ${s}ve-42\n");
    crate::test_budget::await_spawned(
        crate::test_budget::tests::RESTORED_SHELL_BASE,
        "the restored pane's shell to answer",
        || {
            app2.terminals[1]
                .grid_lines()
                .0
                .iter()
                .any(|l| l.contains("alive-42"))
        },
    );

    // Closing back down to one unnamed pane at the root prunes the store entry.
    app2.terminals[1].set_manual_name(None);
    assert!(app2.close_terminal_at(1));
    app2.save_terminal_session();
    let map = crate::terminal_session::load(&session_path);
    assert!(
        !map.contains_key(&tmp.path().display().to_string()),
        "trivial session is pruned"
    );
}

/// When a local launch drops the saved active plain pane while keeping saved
/// lanes, focus falls back to the first restored pane rather than a neighbour.
#[test]
fn a_local_launch_focuses_the_first_pane_when_the_active_one_is_left_out() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_lane_repo(&repo);
    let session = tmp.path().join("sessions.json");
    let root_key = repo.display().to_string();
    let lane = |name: &str| {
        let dir = tmp.path().join(format!("repo-{name}"));
        std::fs::create_dir_all(&dir).unwrap();
        crate::terminal_session::PaneRecord {
            host: None,
            cwd: dir.display().to_string(),
            name: Some(format!("Lane: {name}")),
            transcript: Vec::new(),
            lane: Some(crate::terminal_session::LaneRecord {
                path: dir.display().to_string(),
                branch: format!("agent/{name}"),
                agent: None,
                base: None,
                launch_owed: false,
            }),
        }
    };
    let rec = crate::terminal_session::SessionRecord {
        panes: vec![
            lane("one"),
            crate::terminal_session::PaneRecord {
                host: None,
                cwd: root_key.clone(),
                name: Some(String::from("plain")),
                transcript: Vec::new(),
                lane: None,
            },
            lane("two"),
        ],
        active: 1,
    };
    crate::terminal_session::save_for_root(&session, &root_key, rec).unwrap();
    let mut app = App::new(repo).unwrap();
    app.terminal_session_path = session;
    app.restore_terminal_session_with(false);
    assert_eq!(app.terminals.len(), 2, "both lanes come back");
    assert_eq!(app.terminals[0].manual_name(), Some("Lane: one"));
    assert_eq!(app.active_terminal, 0, "focus falls back to the first pane");
}

/// Local launch reattaches a shell still running in its pane host socket and
/// drops any pane whose host socket is gone instead of respawning it (#694).
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_local_launch_reattaches_a_shell_still_running_in_its_pane_host() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("ws");
    std::fs::create_dir_all(&root).unwrap();
    let spec = crate::pane_host::PaneSpec {
        socket: tmp.path().join("pane.sock"),
        cwd: Some(root.clone()),
        env: Vec::new(),
        cols: 80,
        rows: 24,
        argv: ["sh", "-c", "echo still-$((6*7)); exec sh"]
            .iter()
            .map(|a| a.to_string())
            .collect(),
    };
    let socket = spec.socket.clone();
    let host = std::thread::spawn(move || crate::pane_host::serve(&spec));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !crate::session::is_alive(&socket) {
        assert!(
            std::time::Instant::now() < deadline,
            "the host never listened"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let root_key = root.display().to_string();
    let pane = |name: &str, host: Option<String>| crate::terminal_session::PaneRecord {
        cwd: root_key.clone(),
        name: Some(String::from(name)),
        lane: None,
        transcript: Vec::new(),
        host,
    };
    let session = tmp.path().join("sessions.json");
    let rec = crate::terminal_session::SessionRecord {
        panes: vec![
            pane(
                "gone",
                Some(tmp.path().join("dead.sock").display().to_string()),
            ),
            crate::terminal_session::PaneRecord {
                lane: Some(crate::terminal_session::LaneRecord {
                    path: root_key.clone(),
                    branch: String::from("agent/kept"),
                    agent: Some(String::from("claude")),
                    base: None,
                    launch_owed: true,
                }),
                ..pane("kept", Some(socket.display().to_string()))
            },
        ],
        active: 1,
    };
    crate::terminal_session::save_for_root(&session, &root_key, rec).unwrap();

    let mut app = App::new(root).unwrap();
    app.terminal_session_path = session.clone();
    app.restore_terminal_session_with(false);
    assert_eq!(app.terminals.len(), 1, "the dead pane is not respawned");
    // croft ended while the lane's agent waited: said, not typed again.
    assert!(app.status.contains("may not have been"), "{}", app.status);
    assert!(app.lane_launches.is_empty());
    let saved = &crate::terminal_session::load(&session)[&root_key].panes[0];
    assert!(!saved.lane.as_ref().unwrap().launch_owed, "said once");
    assert_eq!(app.terminals[0].host_socket(), Some(socket.as_path()));
    assert_eq!(app.terminals[0].manual_name(), Some("kept"));
    assert_eq!(app.active_terminal, 0);

    drop(app);
    host.join().unwrap().unwrap();
}

/// Re-rooting workspace terminals (#137, #1458): locally re-rooting a pristine
/// panel into ended panes keeps one terminal, re-rooting away persists the
/// outgoing layout under its own key without writing under the incoming key,
/// and a touched live shell survives re-rooting into a workspace with saved panes.
#[test]
fn change_workspace_root_saves_outgoing_and_guards_incoming_panes() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a");
    let b = tmp.path().join("b");
    let c = tmp.path().join("c");
    let d = tmp.path().join("d");
    for dir in [&a, &b, &c, &d] {
        std::fs::create_dir(dir).unwrap();
    }
    let pane = |dir: &Path, name: Option<&str>| crate::terminal_session::PaneRecord {
        host: None,
        cwd: dir.display().to_string(),
        name: name.map(String::from),
        transcript: Vec::new(),
        lane: None,
    };

    // Pristine panel re-rooting locally into a workspace of ended panes keeps one shell.
    let session1 = tmp.path().join("sessions1.json");
    crate::terminal_session::save_for_root(
        &session1,
        &b.display().to_string(),
        crate::terminal_session::SessionRecord {
            panes: vec![pane(&b, None), pane(&b, Some("srv")), pane(&b, None)],
            active: 1,
        },
    )
    .unwrap();
    let mut app = App::new(a).unwrap();
    app.terminal_session_path = session1;
    app.terminal_restore_respawns = false;
    app.change_workspace_root(b.clone());
    app.settle_workspace_load();
    assert_eq!((app.terminals.len(), app.active_terminal), (1, 0));

    // Re-rooting away saves the outgoing layout under ITS key, not the incoming key.
    let session2 = tmp.path().join("sessions2.json");
    app.terminal_session_path = session2.clone();
    app.terminals[0].set_manual_name(Some(String::from("srv")));
    assert!(!session2.exists(), "precondition: nothing saved yet");
    app.change_workspace_root(c.clone());
    app.settle_workspace_load();
    let map = crate::terminal_session::load(&session2);
    let rec = map
        .get(&b.display().to_string())
        .expect("outgoing workspace layout must be persisted under its own key");
    assert_eq!(rec.panes[0].name.as_deref(), Some("srv"));
    assert!(
        !map.contains_key(&c.display().to_string()),
        "incoming root must not be written on re-root"
    );

    // A touched terminal survives re-rooting even when the incoming workspace has saved panes.
    crate::terminal_session::save_for_root(
        &session2,
        &d.display().to_string(),
        crate::terminal_session::SessionRecord {
            panes: vec![pane(&d, None), pane(&d, Some("other"))],
            active: 0,
        },
    )
    .unwrap();
    app.terminal_restore_respawns = true;
    app.terminal_mut().write_input(b"echo touched\n");
    let uid = app.terminals[0].uid();
    app.change_workspace_root(d);
    app.settle_workspace_load();
    assert_eq!(
        app.terminals.len(),
        1,
        "a touched panel is never replaced by incoming saved panes"
    );
    assert_eq!(
        app.terminals[0].uid(),
        uid,
        "surviving pane is the same live shell"
    );
}

/// A collapsed pane records no geometry, and does not poison the next one.
///
/// `record_active_screen`'s guard is `size != self.recorded_size && size.0 > 0
/// && size.1 > 0`, and the two size conjuncts had never run: every fixture in
/// the suite holds a non-zero rect. They carry two claims. A pane whose
/// `last_inner` has collapsed must not write a degenerate `r` announcing a
/// zero-column window, and it must not overwrite `recorded_size` with that
/// zero, which would make the NEXT record emit a resize back to a geometry
/// the player already had.
///
/// Drop EITHER size conjunct and the sequence gains two `r` events instead
/// of none: `size.0 > 0` from the width fold, `size.1 > 0` from the height
/// fold. The first version of this doc named only the width half, which is
/// the shape an earlier round was pulled up for: the doc is what the next
/// editor reads before the assert message.
#[test]
fn a_collapsed_pane_records_no_resize_and_leaves_the_last_one_standing() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.terminals[0].last_inner = ratatui::layout::Rect {
        x: 1,
        y: 1,
        width: 40,
        height: 20,
    };
    app.terminals[0].resize(40, 20);

    // Toggling on writes the first frame itself, at t=0 (#961).
    app.run_command(crate::widgets::command_palette::Command::ToggleSessionRecording);
    app.terminals[0].last_inner.width = 0;
    app.record_active_screen();
    app.terminals[0].last_inner.width = 40;
    app.record_active_screen();
    app.terminals[0].last_inner.height = 0;
    app.record_active_screen();
    app.terminals[0].last_inner.height = 20;
    app.record_active_screen();
    app.run_command(crate::widgets::command_palette::Command::ToggleSessionRecording);

    let path = std::fs::read_dir(app.workspace_root())
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .find(|p| p.extension().is_some_and(|x| x == "cast"))
        .expect("a .cast file was written");
    let text = std::fs::read_to_string(&path).unwrap();
    let kinds: Vec<String> = text
        .lines()
        .skip(1)
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter_map(|ev| ev[1].as_str().map(String::from))
        .collect();

    assert_eq!(
        kinds,
        ["o", "o", "o", "o", "o"],
        "five frames and NO resize; got {kinds:?}"
    );
}

/// Collapsed panes take one column each while expanded panes divide the
/// remaining horizontal space evenly (#313).
#[test]
fn collapsed_panes_keep_one_column_and_the_rest_divide_what_is_left() {
    let solve = |flags: &[bool], width: u16| -> Vec<u16> {
        Layout::default()
            .direction(Direction::Horizontal)
            .constraints(terminal_pane_constraints(flags))
            .split(Rect {
                x: 0,
                y: 0,
                width,
                height: 10,
            })
            .iter()
            .map(|r| r.width)
            .collect()
    };

    let even = solve(&[false; 4], 100);
    assert_eq!(even, [25, 25, 25, 25]);
    let widths = solve(&[false, true, true, false], 100);
    assert_eq!(widths, [49, 1, 1, 49], "collapsed panes cost one column");
    assert_eq!(widths.iter().sum::<u16>(), 100, "row is fully spent");
    assert!(widths[0] > even[0], "collapsing hands width to open panes");
}

/// Collapsed-pane state invariants (#313, #468): folding hands focus to the
/// nearest neighbour (left tie-break), is inert while single-pane maximize is
/// active, folds/restores via `Cmd+K [` / `Cmd+K ]`, reopens closed folded
/// panes expanded, refuses to fold the last expanded pane, never leaves focus
/// on a folded strip after a neighbour closes, and auto-expands the survivor
/// when the only expanded pane is closed (from either side).
#[test]
fn collapsed_pane_focus_chords_close_undo_and_guard_invariants() {
    let (_tmp, mut app, mut term) = app_with_terminal_panes(4);

    // Folding hands focus to the nearest neighbour (2, not front 0) and breaks
    // equidistant ties to the left (pane 1 -> 0).
    app.active_terminal = 3;
    app.toggle_terminal_collapse(3);
    assert!(app.terminals[3].collapsed);
    assert_eq!(
        app.active_terminal, 2,
        "focus hands off to nearest neighbour"
    );
    app.toggle_terminal_collapse(3);

    app.active_terminal = 1;
    app.toggle_terminal_collapse(1);
    assert!(app.terminals[1].collapsed);
    assert_eq!(app.active_terminal, 0, "equidistant tie goes left");
    assert!(!app.terminals[app.active_terminal].collapsed);
    app.toggle_terminal_collapse(1);

    // Collapse is inert while single-pane maximize owns the panel.
    app.active_terminal = 1;
    app.toggle_terminal_pane_maximize();
    assert!(app.terminal_pane_maximized);
    assert!(app.handle_cmd_k_chord(key(KeyCode::Char('['), KeyModifiers::NONE)));
    assert_eq!(app.active_terminal, 1);
    assert!(!app.terminals.iter().any(|t| t.collapsed));
    app.toggle_terminal_pane_maximize();

    // Cmd+K [ folds active panes; Cmd+K ] restores every folded pane at once.
    app.active_terminal = 3;
    assert!(app.handle_cmd_k_chord(key(KeyCode::Char('['), KeyModifiers::NONE)));
    app.active_terminal = 2;
    assert!(app.handle_cmd_k_chord(key(KeyCode::Char('['), KeyModifiers::NONE)));
    assert_eq!(app.terminals.iter().filter(|t| t.collapsed).count(), 2);
    assert!(app.handle_cmd_k_chord(key(KeyCode::Char(']'), KeyModifiers::NONE)));
    assert!(!app.terminals.iter().any(|t| t.collapsed));
    assert!(app.status.contains("Restored 2"), "{:?}", app.status);

    // Closing a folded pane and reopening it brings it back expanded.
    app.toggle_terminal_collapse(3);
    assert!(app.close_terminal_at(3));
    app.undo_close_terminal();
    assert_eq!(app.terminals.len(), 4, "reopened pane must return");
    assert!(
        !app.terminals.iter().any(|t| t.collapsed),
        "reopened pane comes back expanded"
    );

    // Closing the focused pane beside a folded one never leaves focus on a strip.
    assert!(app.close_terminal_at(3));
    assert_eq!(app.terminals.len(), 3);
    app.active_terminal = 1;
    app.toggle_terminal_collapse(1);
    assert_eq!(app.active_terminal, 0, "precondition: focus went left");
    assert!(app.close_terminal_at(0), "close the pane holding focus");
    assert!(
        !app.terminals[app.active_terminal].collapsed,
        "closing a neighbour must not leave focus on a strip"
    );
    // Now 2 panes remain: pane 0 is collapsed, pane 1 is the last expanded pane.
    assert!(app.terminals[0].collapsed && !app.terminals[1].collapsed);

    // The last expanded pane refuses to collapse.
    app.toggle_terminal_collapse(1);
    assert!(!app.terminals[1].collapsed);
    assert!(
        app.status.contains("last expanded"),
        "refusal explains why: {:?}",
        app.status
    );

    // Closing the only expanded pane unfolds the survivor (both orientations).
    assert!(app.close_terminal_at(1));
    assert_eq!(app.terminals.len(), 1);
    assert!(!app.terminals[0].collapsed, "survivor regains its width");

    app.split_terminal().unwrap();
    term.draw(|f| app.render(f)).unwrap();
    app.toggle_terminal_collapse(1);
    assert!(app.terminals[1].collapsed && !app.terminals[0].collapsed);
    assert!(app.close_terminal_at(0));
    term.draw(|f| app.render(f)).unwrap();
    assert_eq!(app.terminals.len(), 1);
    assert!(
        !app.terminals[0].collapsed,
        "closing pane 0 while pane 1 is folded must expand the survivor"
    );
}

/// EXHAUSTIVE recovery sweep for #468: every pane index (including the
/// leftmost index 0), both side bar positions, click positions along the
/// strip, and with a resize or a maximize cycle interleaved, must recover
/// from its strip.
#[test]
fn every_collapsed_pane_recovers_from_its_strip_in_every_layout() {
    for panes in [2usize, 3] {
        let (_tmp, mut app, _) = app_with_terminal_panes(panes);
        for right_bar in [false, true] {
            for (p_idx, perturb) in ["none", "resize", "maximize"].iter().enumerate() {
                for idx in 0..panes {
                    app.side_bar_position = if right_bar {
                        crate::app::SideBarPosition::Right
                    } else {
                        crate::app::SideBarPosition::Left
                    };
                    let mut term = draw_terminal(&mut app, 160, 30);

                    app.toggle_terminal_collapse(idx);
                    assert!(
                        app.terminals[idx].collapsed,
                        "premise: pane {idx} folds ({panes} panes, right_bar={right_bar})"
                    );

                    match *perturb {
                        "resize" => {
                            term =
                                ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 24))
                                    .unwrap();
                        }
                        "maximize" => {
                            app.toggle_terminal_pane_maximize();
                            term.draw(|f| app.render(f)).unwrap();
                            app.toggle_terminal_pane_maximize();
                        }
                        _ => {}
                    }
                    term.draw(|f| app.render(f)).unwrap();

                    assert!(
                        app.terminals[idx].collapsed,
                        "pane {idx} must stay folded after {perturb} \
                         ({panes} panes, right_bar={right_bar})"
                    );
                    let strip = app.panel_hits.collapsed_strips[idx];
                    assert_eq!(
                        strip.width, 1,
                        "pane {idx} keeps a one-column strip after {perturb} \
                         ({panes} panes, right_bar={right_bar})"
                    );
                    assert!(strip.height > 1, "strip runs the height of the panel");

                    // Exercise top, row+1, and mid-strip click coordinates across sweeps.
                    let click_y = match (p_idx + idx) % 3 {
                        0 => strip.y,
                        1 => strip.y + 1,
                        _ => strip.y + strip.height / 2,
                    };
                    left_click(&mut app, strip.x, click_y);
                    assert!(
                        !app.terminals[idx].collapsed,
                        "pane {idx} must unfold from its strip at ({}, {click_y}) after \
                         {perturb} ({panes} panes, right_bar={right_bar})",
                        strip.x
                    );
                }
            }
        }
    }
}

/// Collapsed strip rendering and geometry (#313): collapsing never reflows
/// the shell's grid and clears `last_area`, reordering never hands a folded
/// pane an expanded slot's hit rect, the strip renders the chevron and vertical
/// pane name, wide-character names paint a single-cell stand-in, and long
/// names never paint outside the strip column.
#[test]
fn collapsed_strip_rendering_no_reflow_reorder_and_wide_names() {
    let (_tmp, mut app, mut term) = app_with_terminal_panes(3);
    let before_cols = app.terminals[1].grid_cols();
    assert!(before_cols > 2, "precondition: pane starts at a real width");

    app.terminals[1].set_manual_name(Some(String::from("build")));
    app.toggle_terminal_collapse(1);
    term.draw(|f| app.render(f)).unwrap();

    // No reflow and cleared hit rect.
    assert_eq!(
        app.terminals[1].grid_cols(),
        before_cols,
        "collapsed shell keeps its geometry"
    );
    assert_eq!(
        app.terminals[1].last_area,
        Rect::default(),
        "collapsed pane clears last_area"
    );

    // Strip paints expand chevron followed by pane name.
    let strip = app.panel_hits.collapsed_strips[1];
    let column: String = (strip.y..strip.y + strip.height)
        .map(|y| {
            term.backend()
                .buffer()
                .cell(ratatui::layout::Position::new(strip.x, y))
                .unwrap()
                .symbol()
                .to_string()
        })
        .collect();
    assert!(
        column.starts_with('\u{eab6}'),
        "expand chevron heads the strip: {column:?}"
    );
    assert!(
        column.contains("build"),
        "pane name runs down the strip: {column:?}"
    );

    // Reordering never gives the collapsed pane a live hit rect while expanded panes keep theirs.
    app.move_terminal(0, 2);
    let folded = app
        .terminals
        .iter()
        .position(|t| t.collapsed)
        .expect("folded pane survived reorder");
    assert_eq!(
        app.terminals[folded].last_area,
        Rect::default(),
        "folded pane must not inherit an expanded slot's hit rect"
    );
    assert!(
        app.terminals
            .iter()
            .filter(|t| !t.collapsed)
            .any(|t| t.last_area.width > 0),
        "expanded panes keep their slot geometry"
    );
    app.move_terminal(2, 0);

    // Wide-character name still marks the strip with a single-width stand-in.
    app.terminals[1].set_manual_name(Some(String::from("\u{9805}\u{76ee}")));
    term.draw(|f| app.render(f)).unwrap();
    let strip = app.panel_hits.collapsed_strips[1];
    assert!(strip.width == 1 && strip.height > 2);
    let marked = (strip.y + 1..strip.y + strip.height)
        .filter(|&y| {
            !term
                .backend()
                .buffer()
                .cell(ratatui::layout::Position::new(strip.x, y))
                .map(|c| c.symbol().to_string())
                .unwrap_or_default()
                .trim()
                .is_empty()
        })
        .count();
    assert!(
        marked > 0,
        "strip must carry a visible mark under the chevron for wide names"
    );
    assert_eq!(
        unicode_width::UnicodeWidthChar::width(TERMINAL_STRIP_WIDE_STANDIN),
        Some(1),
        "stand-in fits the one column the strip owns"
    );

    // Long pane names never paint outside the strip column across lengths 1..=height+2.
    const MARK: &str = "\u{3a9}";
    let height = strip.height;
    for len in 1..=(height as usize + 2) {
        app.terminals[1].set_manual_name(Some(MARK.repeat(len)));
        term.draw(|f| app.render(f)).unwrap();
        let strip = app.panel_hits.collapsed_strips[1];
        assert_eq!(strip.width, 1, "still one column at name length {len}");
        let buf = term.backend().buffer();
        let mark_at = |x: u16, y: u16| {
            buf.cell(ratatui::layout::Position::new(x, y))
                .is_some_and(|c| c.symbol() == MARK)
        };
        let area = buf.area();
        let on_screen = (0..area.height)
            .flat_map(|y| (0..area.width).map(move |x| (x, y)))
            .filter(|&(x, y)| mark_at(x, y))
            .count();
        let in_strip = (strip.y..strip.y + strip.height)
            .filter(|&y| mark_at(strip.x, y))
            .count();
        assert!(in_strip > 0, "name must be painted at length {len}");
        assert_eq!(
            on_screen, in_strip,
            "a {len}-character name painted outside its strip"
        );
    }
}

/// Folded strip context menus (#313, #468): right-clicking either the leftmost
/// strip (index 0) or an inner strip offers only indexed pane entries
/// (`Rename Terminal`, `Expand Terminal`, `Kill Terminal`) and omits every
/// active-pane-only entry, while an expanded pane still offers them.
#[test]
fn a_folded_strips_menu_offers_nothing_that_acts_on_the_active_pane() {
    let (_tmp, mut app, mut term) = app_with_terminal_panes(3);
    app.broadcast_input = true;
    let labels = |app: &App| -> Vec<String> {
        app.context_menu
            .as_ref()
            .expect("a right-click opens the pane menu")
            .items
            .iter()
            .filter_map(|e| match e {
                MenuEntry::Item { label, .. } => Some(label.clone()),
                _ => None,
            })
            .collect()
    };

    // Leftmost strip (index 0, #468) offers Expand Terminal.
    app.toggle_terminal_collapse(0);
    term.draw(|f| app.render(f)).unwrap();
    let left_strip = app.panel_hits.collapsed_strips[0];
    assert_eq!(left_strip.width, 1);
    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Right),
        left_strip.x,
        left_strip.y + 1,
    ));
    let left_labels = labels(&app);
    assert!(
        left_labels.iter().any(|l| l == "Expand Terminal"),
        "leftmost folded pane offers Expand Terminal: {left_labels:?}"
    );
    app.context_menu = None;
    app.toggle_terminal_collapse(0);

    // Inner strip (index 1): index-free active-pane entries are suppressed.
    app.toggle_terminal_collapse(1);
    term.draw(|f| app.render(f)).unwrap();
    let strip = app.panel_hits.collapsed_strips[1];
    assert_eq!(strip.width, 1);
    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Right),
        strip.x,
        strip.y + 1,
    ));
    assert_ne!(app.active_terminal, 1, "focus cannot rest on a folded pane");
    let folded = labels(&app);
    for entry in [
        "Copy",
        "Paste",
        "Quick Select",
        "Copy Mode",
        "Command History",
        "Open Scrollback in Editor",
        "Exclude from Broadcast",
        "Include in Broadcast",
        "Split Terminal",
    ] {
        assert!(
            !folded.iter().any(|l| l == entry),
            "{entry:?} acts on the active pane, not this folded strip: {folded:?}"
        );
    }
    assert!(
        folded.iter().any(|l| l == "Rename Terminal")
            && folded.iter().any(|l| l == "Expand Terminal")
            && folded.iter().any(|l| l == "Kill Terminal"),
        "indexed entries stay: {folded:?}"
    );

    // Control: an expanded pane still offers all active-pane entries.
    app.context_menu = None;
    let area = app.terminals[0].last_area;
    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Right),
        area.x + 1,
        area.y + 1,
    ));
    let expanded = labels(&app);
    for entry in [
        "Paste",
        "Split Terminal",
        "Quick Select",
        "Copy Mode",
        "Command History",
        "Open Scrollback in Editor",
    ] {
        assert!(
            expanded.iter().any(|l| l == entry),
            "{entry:?} belongs on an expanded pane's menu: {expanded:?}"
        );
    }
}

/// #540, #933: the pane menu falls back to croft's own last copy when no host
/// clipboard can be read, offers Copy only when a selection exists, copies the
/// selection to the clipboard, and pastes the clipboard into the pane child.
#[test]
fn the_pane_menu_copies_a_selection_and_pastes_clipboard_or_own_copy() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    // Silent child so no shell prompt races grid coordinates or written bytes.
    app.terminals[0] = crate::widgets::terminal::PtyTerminal::new_running(
        "/bin/sh",
        &[String::from("-c"), String::from("sleep 60")],
        tmp.path(),
    )
    .unwrap();
    app.show_terminal = true;
    app.focus_pane(Pane::Terminal);

    // #933: with no readable host clipboard, Paste sends croft's remembered copy.
    assert_eq!(crate::clipboard::read_string(), None, "precondition");
    crate::clipboard::remember_copy("copied-933");
    app.dispatch_menu_action(MenuAction::TerminalPaste, tmp.path().to_path_buf());
    let sent = String::from_utf8_lossy(&app.terminals[0].written_bytes_for_test()).to_string();
    assert!(
        sent.contains("copied-933"),
        "menu Paste must fall back to croft's own copy, sent {sent:?}"
    );

    draw(&mut app, 160, 30);
    let area = app.terminals[0].last_area;
    let inner = app.terminals[0].last_inner;
    let labels = |app: &App| -> Vec<String> {
        menu_labels(
            &app.context_menu
                .as_ref()
                .expect("a right-click opens the pane menu")
                .items,
        )
        .iter()
        .map(|l| l.to_string())
        .collect()
    };

    // Nothing selected: Paste is offered, Copy is not.
    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Right),
        area.x + 1,
        area.y + 1,
    ));
    let empty = labels(&app);
    assert!(empty.iter().any(|l| l == "Paste"), "{empty:?}");
    assert!(!empty.iter().any(|l| l == "Copy"), "{empty:?}");
    app.context_menu = None;

    // With a selection, Copy joins the menu and puts the selection on the clipboard.
    app.terminals[0].feed_bytes_for_test(b"\r\ncopy-me-540\r\n");
    let (lines, top) = app.terminals[0].grid_lines();
    let vrow = (top
        + lines
            .iter()
            .position(|l| l.starts_with("copy-me-540"))
            .expect("fed text reaches grid") as i32) as u16;
    app.terminals[0].start_selection_at(inner.x, inner.y + vrow);
    app.terminals[0].extend_selection_to(inner.x + 20, inner.y + vrow);
    let expected = app.terminals[0].selection_text();
    assert!(expected.contains("copy-me-540"), "{expected:?}");
    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Right),
        area.x + 1,
        area.y + 1,
    ));
    let selected = labels(&app);
    assert!(selected.iter().any(|l| l == "Copy"), "{selected:?}");
    app.context_menu = None;
    app.dispatch_menu_action(MenuAction::TerminalCopySelection, tmp.path().to_path_buf());
    assert_eq!(
        crate::clipboard::read_string().as_deref(),
        Some(expected.as_str())
    );

    // Paste sends the host clipboard on to the pane's child.
    let before = app.terminals[0].written_bytes_for_test().len();
    assert!(crate::clipboard::write_string("pasted-540"));
    app.dispatch_menu_action(MenuAction::TerminalPaste, tmp.path().to_path_buf());
    let written = app.terminals[0].written_bytes_for_test();
    let sent = String::from_utf8_lossy(&written[before..]).to_string();
    assert!(
        sent.contains("pasted-540"),
        "menu Paste must reach the shell, sent {sent:?}"
    );
}

/// #1598: a lone terminal's pane menu offers Split Terminal without Kill
/// Terminal; with two or more panes it carries both with their shortcuts,
/// Split adds a pane, and Kill closes the right-clicked pane even when
/// another pane holds focus.
#[test]
fn the_pane_menu_splits_and_kills_terminals() {
    let (_tmp, mut app, mut term) = app_with_terminal_panes(1);
    let right_click = |app: &mut App, term: &mut ratatui::Terminal<_>, idx: usize| {
        term.draw(|f| app.render(f)).unwrap();
        app.context_menu = None;
        let area = app.terminals[idx].last_area;
        app.handle_mouse(mouse(
            MouseEventKind::Down(MouseButton::Right),
            area.x + 1,
            area.y + 1,
        ));
        app.context_menu
            .as_ref()
            .expect("a right-click opens the pane menu")
            .items
            .iter()
            .filter_map(|e| match e {
                MenuEntry::Item { label, action } => Some((label.clone(), action.clone())),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let pick = |items: &[(String, MenuAction)], label: &str| {
        items
            .iter()
            .find(|(l, _)| l == label)
            .map(|(_, a)| a.clone())
            .unwrap_or_else(|| panic!("no {label:?} in {items:?}"))
    };
    let tmp_root = app.tree.root.clone();

    // Negative: lone pane offers Split Terminal but no Kill Terminal.
    let lone = right_click(&mut app, &mut term, 0);
    assert!(lone.iter().any(|(l, _)| l == "Split Terminal"), "{lone:?}");
    assert!(!lone.iter().any(|(l, _)| l == "Kill Terminal"), "{lone:?}");

    // Split from 1 -> 2, then verify both shortcuts and split 2 -> 3.
    app.dispatch_menu_action(pick(&lone, "Split Terminal"), tmp_root.clone());
    assert_eq!(app.terminals.len(), 2);
    let items = right_click(&mut app, &mut term, 1);
    assert_eq!(shortcut_for(&pick(&items, "Split Terminal")), Some("⌘T"));
    assert_eq!(shortcut_for(&pick(&items, "Kill Terminal")), Some("⌘W"));
    app.dispatch_menu_action(pick(&items, "Split Terminal"), tmp_root.clone());
    assert_eq!(app.terminals.len(), 3, "{}", app.status);
    assert!(
        app.status.contains("Split terminal: 3 active"),
        "{}",
        app.status
    );

    // Kill acts on the right-clicked pane even when another has focus.
    let doomed = app.terminals[0].uid();
    let items = right_click(&mut app, &mut term, 0);
    app.active_terminal = 2;
    app.dispatch_menu_action(pick(&items, "Kill Terminal"), tmp_root);
    assert_eq!(app.terminals.len(), 2);
    assert!(
        app.terminals.iter().all(|t| t.uid() != doomed),
        "right-clicked pane closed"
    );
    assert!(
        app.status.contains("Closed terminal: 2 remaining"),
        "{}",
        app.status
    );
}

/// #1598: LINUX.md's way to copy, close and split terminal panes without
/// `Super` must work in GNOME Terminal and Konsole, which keep
/// `Ctrl`+`Shift`+`C` / `W` / `T` for themselves: each row names the pane
/// menu entry, and the Ctrl+Shift chords are no longer the whole answer.
#[test]
fn linux_terminal_pane_fallbacks_name_the_pane_menu() {
    let doc = include_str!("../../../docs/LINUX.md");
    let row = |first: &str| -> &str {
        doc.lines()
            .find(|l| l.starts_with(&format!("| {first} |")))
            .unwrap_or_else(|| panic!("no LINUX.md row {first:?}"))
            .trim_matches('|')
            .split(" | ")
            .nth(2)
            .unwrap()
            .trim()
    };
    let copy_close = row(
        "`Cmd`+`C` / `Cmd`+`W` copy the selection / close the active terminal, in the terminal pane",
    );
    let split = row("`Cmd`+`T` split terminal");
    for (cell, entries) in [
        (copy_close, &["Copy", "Kill Terminal"][..]),
        (split, &["Split Terminal"][..]),
    ] {
        assert!(cell.contains("right-click menu"), "{cell}");
        for entry in entries {
            assert!(cell.contains(entry), "{entry} missing from {cell}");
        }
        assert!(
            !cell.starts_with("`Ctrl`+`Shift`"),
            "the host terminal's own chord is not the fallback: {cell}"
        );
    }
    assert!(
        doc.contains("GNOME Terminal and Konsole keep `Ctrl`+`Shift`+`C`, `W` and `T`"),
        "LINUX.md says why the Ctrl+Shift chords do not reach croft there"
    );
}

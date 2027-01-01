//! Remote work: SSH, the relay, ports, fleet, devcontainers and drop to
//! local.

use super::*;

/// #862, #2071: Drop to Local via `Cmd+K L` and the palette refuses locally,
/// leaves `Cmd+Shift+L` selecting all occurrences on both local and remote
/// sessions, exits immediately when clean, and prompts/saves when dirty.
#[test]
fn drop_to_local_chords_palette_and_unsaved_prompt() {
    // Local session has nothing to leave.
    let mut app = editor_app_with_lines(&["x"]);
    app.session.is_remote = false;
    app.handle_key(key(KeyCode::Char('k'), KeyModifiers::SUPER))
        .unwrap();
    app.handle_key(key(KeyCode::Char('l'), KeyModifiers::NONE))
        .unwrap();
    assert!(!app.drop_to_local && !app.quit);
    assert!(
        app.status.contains("not a remote session"),
        "{}",
        app.status
    );

    // Cmd+Shift+L selects all occurrences on both local and remote sessions.
    for remote in [false, true] {
        let mut app = editor_app_with_lines(&["foo bar foo", "foo"]);
        app.session.is_remote = remote;
        app.handle_key(key(
            KeyCode::Char('l'),
            KeyModifiers::SUPER | KeyModifiers::SHIFT,
        ))
        .unwrap();
        assert!(!app.drop_to_local && !app.quit, "remote={remote}");
        assert!(
            app.status.contains("Selected 3 occurrences"),
            "remote={remote}: {}",
            app.status
        );
    }

    // Clean remote session: Cmd+K L and the palette row both hand back cleanly.
    let mut app = editor_app_with_lines(&["x"]);
    app.session.is_remote = true;
    app.handle_key(key(KeyCode::Char('k'), KeyModifiers::SUPER))
        .unwrap();
    app.handle_key(key(KeyCode::Char('l'), KeyModifiers::NONE))
        .unwrap();
    assert!(
        app.drop_to_local && app.quit,
        "Cmd+K L on a remote-launched croft must request a clean hand-back to the local croft"
    );

    let mut app = editor_app_with_lines(&["x"]);
    app.session.is_remote = true;
    app.run_command(crate::widgets::command_palette::Command::DropToLocal);
    assert!(
        app.drop_to_local && app.quit,
        "and so does the palette's row"
    );

    // Dirty remote session asks before dropping, and S saves first.
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, a) = app_with_unsaved_file(tmp.path());
    app.session.is_remote = true;
    app.handle_key(key(KeyCode::Char('k'), KeyModifiers::SUPER))
        .unwrap();
    app.handle_key(key(KeyCode::Char('l'), KeyModifiers::NONE))
        .unwrap();
    assert!(!app.quit && !app.drop_to_local);
    assert_eq!(app.pending_unsaved, Some(UnsavedExit::DropToLocal));
    app.handle_key(key(KeyCode::Char('s'), KeyModifiers::NONE))
        .unwrap();
    assert!(app.drop_to_local && app.quit);
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "xalpha\n");
}

/// The two install outcomes that hand this terminal to the remote croft:
/// one was already there (it launches while the reinstall runs on), or the
/// install just finished.
fn handoff_events() -> [crate::install_session::InstallEvent; 2] {
    use crate::install_session::InstallEvent;
    [InstallEvent::CanLaunch, InstallEvent::Done(Ok(()))]
}

/// #862: remote handoff proceeds immediately when clean, prompts and saves on S
/// for edits made during the install, and drops the armed launch on Esc or on a
/// refused save when the file changed on disk.
#[test]
fn remote_handoff_unsaved_prompt_save_cancel_and_refusal() {
    for event in handoff_events() {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = app_with_open_file(tmp.path(), "a.txt", "alpha\n");
        ready_to_hand_off(&mut app, event);
        app.poll_install_session();
        assert!(app.quit, "clean handoff proceeds at once");
        assert!(app.pending_unsaved.is_none(), "nothing to ask about");
        assert!(app.remote_launch.is_some());
    }

    for event in handoff_events() {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = app_with_open_file(tmp.path(), "a.txt", "alpha\n");
        type_keys(&mut app, "x");
        ready_to_hand_off(&mut app, event);
        app.poll_install_session();
        assert!(!app.quit, "the unsaved a.txt must not go with the handoff");
        assert!(app.pending_unsaved.is_some(), "it asks");
        let screen = draw_screen(&mut app, 160, 40);
        assert!(screen.contains("ave all and connect"), "{screen}");
        app.handle_key(key(KeyCode::Char('s'), KeyModifiers::NONE))
            .unwrap();
        assert!(app.quit, "saved, so it hands off: {}", app.status);
        assert!(app.remote_launch.is_some(), "to the remote croft");
        let a = tmp.path().join("a.txt");
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "xalpha\n");
    }

    // Esc cancels the handoff, keeps edits, and disarms remote_launch.
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, a) = app_with_unsaved_file(tmp.path());
    ready_to_hand_off(&mut app, crate::install_session::InstallEvent::CanLaunch);
    app.poll_install_session();
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(!app.quit);
    assert!(app.remote_launch.is_none(), "the launch is dropped");
    assert!(app.install_session.is_none());
    assert!(app.editor.dirty && app.editor.lines[0] == "xalpha");
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "alpha\n");
    assert!(app.status.contains("did not connect"), "{}", app.status);

    // Refused save (file changed externally) stays here and disarms launch.
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, a) = app_with_unsaved_file(tmp.path());
    std::fs::write(&a, "changed elsewhere\n").unwrap();
    ready_to_hand_off(&mut app, crate::install_session::InstallEvent::CanLaunch);
    app.poll_install_session();
    app.handle_key(key(KeyCode::Char('s'), KeyModifiers::NONE))
        .unwrap();
    assert!(!app.quit);
    assert!(app.status.contains("Did not connect"), "{}", app.status);
    assert!(app.remote_launch.is_none(), "not left armed");
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "changed elsewhere\n");
}

/// #2607, #2610: a crashing install thread marks the connect dialog failed and
/// closes on Esc, and a failed install closes its adopted SSH master socket dir.
#[test]
fn failed_or_crashed_remote_install_fails_dialog_and_closes_ssh_master() {
    // A failed install is remembered on disk: keep it off this machine's.
    let _serial = relay_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let _restore = override_cache_dir(tmp.path().join("cache"));
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    // Crashing install thread transitions the dialog to Failed with crash detail.
    app.connect_dialog = Some(crate::widgets::connect_dialog::ConnectDialog::new(
        String::from("devbox"),
    ));
    app.install_session = Some(crate::install_session::InstallSession::crashing("devbox"));
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(1),
        "the crashed install to end",
        || {
            app.poll_install_session();
            app.install_session.is_none()
        },
    );
    let dialog = app.connect_dialog.as_ref().expect("the dialog says why");
    assert_eq!(
        dialog.phase,
        crate::widgets::connect_dialog::DialogPhase::Failed
    );
    assert_eq!(
        dialog.error.as_deref(),
        Some(crate::install_session::CRASHED_DETAIL)
    );
    assert!(
        !app.status.contains("Remote install failed"),
        "the status line is left to the crash notice: {}",
        app.status
    );
    app.handle_connect_dialog_key(key(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.connect_dialog.is_none(), "Esc closes it");

    // Failed install with an adopted SSH master removes its socket directory.
    let socket_dir = tmp.path().join("ctl");
    std::fs::create_dir(&socket_dir).unwrap();
    let adopted = crate::remote::AdoptedMaster {
        host: String::from("devbox"),
        socket_dir: socket_dir.clone(),
        socket_path: socket_dir.join("ctl"),
    };
    app.connect_dialog = Some(crate::widgets::connect_dialog::ConnectDialog::new(
        String::from("devbox"),
    ));
    app.install_session = Some(crate::install_session::InstallSession::with_events(
        "devbox",
        None,
        Some(adopted),
        vec![crate::install_session::InstallEvent::Done(Err(
            String::from("no space left on device"),
        ))],
    ));
    app.poll_install_session();
    assert!(app.install_session.is_none());
    assert!(
        !socket_dir.exists(),
        "the connection's socket directory is gone"
    );
}

/// Cmd+Shift+R jumps to the Remote sidebar view from any pane, and leaving
/// Remote view or opening a modal over the SSH empty-state illustration arms an
/// image-clear so inline image cells do not ghost.
#[test]
fn remote_view_shortcut_and_ssh_empty_state_image_clear() {
    let mut app = editor_app_with_lines(&["x"]);
    app.focus_pane(Pane::Editor);
    app.handle_key(key(
        KeyCode::Char('r'),
        KeyModifiers::SUPER | KeyModifiers::SHIFT,
    ))
    .unwrap();
    assert_eq!(app.sidebar_view, SidebarView::Remote);

    // Switching off Remote view arms image clear.
    app.overlays.ssh.set_displayed(true);
    app.set_sidebar_view(SidebarView::Explorer);
    app.flush_ssh_empty_state_overlay(&ratatui::buffer::Buffer::empty(app.last_frame_area));
    assert!(
        app.consume_ssh_empty_state_image_clear(),
        "leaving the Remote view after the illustration was painted must arm one terminal.clear()"
    );
    assert!(!app.overlays.ssh.is_displayed());

    // Opening F1 modal over Remote view also arms image clear.
    app.set_sidebar_view(SidebarView::Remote);
    app.overlays.ssh.set_displayed(true);
    app.handle_key(key(KeyCode::F(1), KeyModifiers::NONE))
        .unwrap();
    app.flush_ssh_empty_state_overlay(&ratatui::buffer::Buffer::empty(app.last_frame_area));
    assert!(
        app.consume_ssh_empty_state_image_clear(),
        "F1 opening the shortcuts modal over the SSH empty state must arm an image-clear"
    );
}

/// Drop relay request IDs are unique per request; Finder drags queue pull
/// requests with or without Explorer tree focus; draining handles both `.ok`
/// imports (with cleanup) and `.err` status messages.
#[test]
fn remote_drop_queues_pull_and_drains_ok_and_error_replies() {
    let ids: Vec<String> = (0..64).map(|_| App::relay_request_id("forward")).collect();
    let unique: std::collections::HashSet<&String> = ids.iter().collect();
    assert_eq!(unique.len(), ids.len(), "every request id must be distinct");
    assert!(ids[0].starts_with("forward-"), "kind stays in the id");

    let _guard = relay_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let workspace = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let mut app = App::new(workspace.path().to_path_buf()).unwrap();
    app.set_sidebar_view(SidebarView::Explorer);

    let (log, request_dir) = with_relay_home(home.path(), || {
        let log = app.relay_log_path().expect("relay log path derivable");
        app.focus_pane(Pane::Tree);
        app.handle_paste("/Users/vitali/Documents/foo.txt\n");
        assert_eq!(app.pending_remote_pulls.len(), 1);

        // Focus on Editor (not Tree): pure-path drag must still queue a pull.
        app.focus_pane(Pane::Editor);
        app.handle_paste("/Users/vitali/Documents/dragged.txt\n");
        assert_eq!(app.pending_remote_pulls.len(), 2);

        app.pending_remote_pulls.clear();
        let inbox = app.relay_inbox_path().expect("relay inbox derivable");

        // `.ok` reply imports the staged file and cleans up its request dir.
        let request_dir = inbox.join("test-req-1");
        std::fs::create_dir_all(&request_dir).unwrap();
        std::fs::write(request_dir.join("foo.txt"), "payload").unwrap();
        std::fs::write(request_dir.join(".ok"), b"").unwrap();
        app.pending_remote_pulls.push(PendingRemotePull {
            request_id: String::from("test-req-1"),
            src_display: String::from("/Users/v/Docs/foo.txt"),
            basename: String::from("foo.txt"),
            dest_dir: workspace.path().to_path_buf(),
            started_at: std::time::Instant::now(),
            kind: RemotePullKind::File,
            open_after_forward: None,
            remote_ipv6: false,
        });
        assert!(app.drain_remote_pulls());
        assert!(app.pending_remote_pulls.is_empty());
        assert!(app.status.contains("Pulled"), "{}", app.status);

        // `.err` reply surfaces the relay error message.
        let err_dir = inbox.join("req-2");
        std::fs::create_dir_all(&err_dir).unwrap();
        std::fs::write(err_dir.join(".err"), b"scp exited with 1").unwrap();
        app.pending_remote_pulls.push(PendingRemotePull {
            request_id: String::from("req-2"),
            src_display: String::from("/Users/v/missing.txt"),
            basename: String::from("missing.txt"),
            dest_dir: workspace.path().to_path_buf(),
            started_at: std::time::Instant::now(),
            kind: RemotePullKind::File,
            open_after_forward: None,
            remote_ipv6: false,
        });
        assert!(app.drain_remote_pulls());
        (log, request_dir)
    });

    let written = std::fs::read_to_string(&log).expect("relay log was written");
    assert!(
        written.starts_with("pull\t")
            && written.contains("/Users/vitali/Documents/foo.txt")
            && written.contains("/Users/vitali/Documents/dragged.txt"),
        "both drags must queue pull requests, got: {written:?}",
    );
    let landed = workspace.path().join("foo.txt");
    assert_eq!(std::fs::read_to_string(&landed).unwrap(), "payload");
    assert!(
        !request_dir.exists(),
        "relay request dir must be cleaned up after import",
    );
    assert!(app.status.contains("scp exited with 1"), "{}", app.status);
}

/// #2568: port polling recovers after a crashed probe thread (both resetting
/// backoff and allowing the next poll to spawn), backs off while idle, resets
/// on incomplete probes, accepts delayed listeners, and honours manual `r`.
#[test]
fn port_polling_recovers_from_crash_backs_off_and_accepts_listeners() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    assert!(
        app.terminals.iter().any(|t| t.pid().is_some()),
        "setup: a pane with a shell to poll"
    );

    // Crashed poll settles and permits the next poll to spawn.
    app.port_poll = Some(
        crate::jobs::Job::spawn("port-poll", crate::jobs::Start::Now, || -> PortPoll {
            panic!("the poll crashed (on purpose, in a test)")
        })
        .unwrap(),
    );
    app.port_poll_cadence.started(std::time::Instant::now());
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(1),
        "the crashed poll to settle",
        || {
            app.drain_ports_and_poll();
            app.port_poll.is_none()
        },
    );
    app.port_poll_cadence.request();
    app.drain_ports_and_poll();
    assert!(app.port_poll.is_some(), "the next poll started");

    // Feed snapshots directly without asynchronous shell output resetting cadence.
    app.port_poll = None;
    app.terminals.clear();
    let feed = |app: &mut App, now: std::time::Instant, snap: PortPoll| {
        app.port_poll_cadence.started(now);
        app.port_poll = Some(
            crate::jobs::Job::spawn("port-poll", crate::jobs::Start::Now, move || snap).unwrap(),
        );
        crate::test_budget::await_spawned(
            std::time::Duration::from_secs(1),
            "injected port poll to land",
            || {
                app.drain_ports_and_poll();
                app.port_poll.is_none()
            },
        );
    };
    let now = std::time::Instant::now();
    let empty = PortPoll {
        scoped_complete: true,
        preview_servers: vec![],
        hits: Vec::new(),
        listening: Some(std::collections::HashSet::new()),
    };
    for _ in 0..6 {
        feed(&mut app, now, empty.clone());
    }
    assert!(!app.port_poll_cadence.due(now + Duration::from_secs(20)));
    // A crashed poll thread is not evidence of stability: it resets backoff too.
    app.port_poll_cadence.started(now);
    app.port_poll = Some(
        crate::jobs::Job::spawn("port-poll", crate::jobs::Start::Now, || -> PortPoll {
            panic!("simulated probe crash")
        })
        .unwrap(),
    );
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(1),
        "crashed poll to settle",
        || {
            app.drain_ports_and_poll();
            app.port_poll.is_none()
        },
    );
    assert!(app.port_poll_cadence.due(now + Duration::from_secs(3)));
    for _ in 0..6 {
        feed(&mut app, now, empty.clone());
    }
    assert!(!app.port_poll_cadence.due(now + Duration::from_secs(20)));
    for _ in 0..2 {
        feed(
            &mut app,
            now,
            PortPoll {
                scoped_complete: false,
                ..empty.clone()
            },
        );
        assert!(app.port_poll_cadence.due(now + Duration::from_secs(3)));
    }
    feed(
        &mut app,
        now,
        PortPoll {
            scoped_complete: true,
            preview_servers: vec![],
            hits: vec![crate::port_detect::PortHit {
                port: 34567,
                url: None,
                process: Some("silent-server".into()),
                listener_pid: None,
            }],
            listening: Some(std::collections::HashSet::from([34567])),
        },
    );
    assert!(
        app.ports
            .selected()
            .is_some_and(|entry| entry.port == 34567),
        "a silent listener still surfaces"
    );
    assert!(app.port_poll_cadence.due(now + Duration::from_secs(4)));
    app.handle_ports_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));
    assert!(app.port_poll_cadence.due(std::time::Instant::now()));
}

#[test]
fn pty_output_resets_port_poll_backoff_even_after_redraw_drains_pending_bytes() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.terminals[0] = crate::widgets::terminal::PtyTerminal::new_running(
        "/bin/sh",
        &[
            String::from("-c"),
            String::from("read line; echo \"$line\"; sleep 60"),
        ],
        tmp.path(),
    )
    .unwrap();
    // Sync initial PIDs and baseline output counter, then back the cadence off to 30s.
    app.drain_ports_and_poll();
    let now = std::time::Instant::now();
    for _ in 0..5 {
        app.port_poll_cadence.started(now);
        app.port_poll_cadence.completed(true);
    }
    assert!(!app.port_poll_cadence.due(now + Duration::from_secs(20)));
    // Trigger PTY output and consume it via a redraw before drain_ports_and_poll runs.
    let before = app.terminals[0].total_output_bytes();
    app.terminals[0].write_input(b"hello\n");
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(2),
        "shell echo to reach PTY reader",
        || app.terminals[0].total_output_bytes() > before,
    );
    app.drain_terminals_dirty();
    assert_eq!(
        app.peek_terminals_pending_bytes(),
        0,
        "redraw drained pending bytes before port polling ran"
    );
    app.drain_ports_and_poll();
    assert!(
        app.port_poll_cadence.due(now + Duration::from_secs(3)),
        "monotonic output counter still resets backoff after redraw consumption"
    );
}

/// #317: clicking the PORTS tab activates it, detected ports render,
/// double-clicking a row opens it while single and modified clicks do not pair,
/// and the Croft Loch port toast renders as a raised card that Dismiss clears.
#[test]
fn ports_panel_and_toast_rendering_and_mouse_interactions() {
    use crate::widgets::ports::PortOrigin;
    // Hold the relay lock so forwarding a remote port never writes into a
    // concurrent relay test's log.
    let _guard = relay_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 50)).unwrap();

    // Clicking the PORTS tab switches the bottom panel view.
    term.draw(|f| app.render(f)).unwrap();
    let r = app.panel_hits.ports_tab;
    assert!(r.width > 0, "the PORTS tab must have a hit rect");
    left_click(&mut app, r.x, r.y);
    assert_eq!(app.bottom_panel_tab, BottomPanelTab::Ports);

    // Upsert a remote port with process name and confirm both render.
    app.ports.upsert(
        3000,
        None,
        Some("node".into()),
        PortOrigin::Remote("box".into()),
    );
    term.draw(|f| app.render(f)).unwrap();
    let text: String = term
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(text.contains("3000"), "the detected port is listed");
    assert!(text.contains("node"), "its process is listed");

    // Double-click guard (#317): modified clicks neither arm nor complete a pair,
    // a single plain click does not open, and two plain clicks forward the port.
    let x = app.ports.last_area.x + 2;
    let y = app.ports.last_area.y + 1;
    let click_with = |app: &mut App, modifiers| {
        app.handle_mouse(crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: x,
            row: y,
            modifiers,
        });
    };
    click_with(&mut app, KeyModifiers::CONTROL);
    click_with(&mut app, KeyModifiers::empty());
    assert!(
        !app.status.contains("orward"),
        "a plain click after a ctrl+click must not open the port: {}",
        app.status
    );
    click_with(&mut app, KeyModifiers::empty());
    app.status.clear();
    click_with(&mut app, KeyModifiers::CONTROL);
    assert!(
        !app.status.contains("orward"),
        "a ctrl+click must not complete a double-click: {}",
        app.status
    );
    app.status.clear();
    click_with(&mut app, KeyModifiers::empty());
    assert!(
        !app.status.contains("orward"),
        "a single click must not open the port: {}",
        app.status
    );
    click_with(&mut app, KeyModifiers::empty());
    assert!(
        app.status.contains("orward"),
        "two ordinary clicks must open (forward) the port: {}",
        app.status
    );

    // Croft Loch port toast renders as a raised card and Dismiss clears it.
    app.theme = crate::theme::Theme::from_id("loch");
    let t = crate::theme::tones(app.theme).unwrap();
    app.show_port_toast(3000, Some("node".into()));
    term.draw(|f| app.render(f)).unwrap();
    let buf = term.backend().buffer();
    let buttons = app.port_toast.as_ref().unwrap().buttons.clone();
    let (open, _) = buttons[0];
    let (dismiss, _) = *buttons.last().unwrap();
    let top = open.y - 2;
    let x0 = open.x - 2;
    assert_eq!(buf[(x0, top)].symbol(), "\u{2594}");
    assert_eq!(buf[(x0, top)].fg, t.accent(), "the lip");
    let edge: String = (x0..x0 + 20).map(|x| buf[(x, top)].symbol()).collect();
    assert!(!edge.contains("PORT"), "{edge}");
    assert_eq!(buf[(open.x - 1, open.y)].bg, t.raised());
    assert_eq!(buf[(open.x, open.y)].bg, app.theme.button());
    assert!(!buf[(open.x, open.y)].modifier.contains(Modifier::BOLD));
    assert_eq!(buf[(dismiss.x + 1, dismiss.y)].fg, t.muted());
    assert_eq!(buf[(dismiss.x + 1, dismiss.y)].bg, t.raised());

    let dismiss_rect = buttons
        .iter()
        .find(|(_, a)| matches!(a, super::PortToastAction::Dismiss))
        .map(|(r, _)| *r)
        .expect("the toast has a dismiss button");
    left_click(&mut app, dismiss_rect.x, dismiss_rect.y);
    assert!(
        app.port_toast.is_none(),
        "clicking dismiss clears the toast"
    );
}

#[test]
fn web_preview_follows_only_a_matching_restart_without_stealing_focus() {
    use crate::app::web_preview::Server;
    use crate::widgets::ports::PortOrigin;
    let tmp = tempfile::tempdir().unwrap();
    crate::proc::stand_in_script(tmp.path(), "tg", "cat >/dev/null");
    let mut app = App::new(tmp.path().into()).unwrap();
    app.terminals.clear();
    app.inline_protocol = crate::iterm2_inline::InlineImageProtocol::Kitty;
    app.cell_pixel = Some((10, 20));
    app.ports.upsert(62010, None, None, PortOrigin::Local);
    app.preview_selected_port();
    let tab = app.editor.tab_id;
    app.focus_editor_group(true);
    let source = app.editor.tab_id;
    let scan = |app: &mut App, servers: Vec<Server>, complete: bool, unknown: Option<u16>| {
        let mut snapshot = PortPoll {
            scoped_complete: complete,
            hits: vec![],
            listening: Some(servers.iter().map(|s| s.port).collect()),
            preview_servers: servers,
        };
        if let Some(port) = unknown {
            snapshot.listening.as_mut().unwrap().insert(port);
            snapshot.include_listener(
                Some(1),
                crate::port_detect::PortHit {
                    port,
                    url: None,
                    process: Some("python".into()),
                    listener_pid: None,
                },
            );
        }
        app.port_poll = Some(
            crate::jobs::Job::spawn("port-poll", crate::jobs::Start::Now, move || snapshot)
                .unwrap(),
        );
        crate::test_budget::await_spawned(Duration::from_secs(1), "listener snapshot", || {
            app.drain_ports_and_poll();
            app.port_poll.is_none()
        });
        draw_screen(app, 150, 45)
    };
    let observe = |app: &mut App, servers, complete| scan(app, servers, complete, None);
    let old = Server {
        shell: 1,
        pid: 2,
        command: 3,
        port: 62010,
    };
    let new = Server {
        pid: 4,
        port: 62747,
        ..old
    };
    assert!(observe(&mut app, vec![old], true).contains(":62010"));
    for candidates in [
        vec![old, new],
        vec![Server { shell: 9, ..new }],
        vec![Server { command: 9, ..new }],
        vec![new, Server { port: 62748, ..new }],
        vec![],
    ] {
        assert!(observe(&mut app, candidates, true).contains(":62010"));
    }
    assert!(observe(&mut app, vec![new], false).contains(":62010"));
    assert!(
        scan(&mut app, vec![new], true, Some(62748)).contains(":62010"),
        "an unidentified second listener could also be a match"
    );
    assert!(
        app.ports
            .announced_entry(62748, &PortOrigin::Local)
            .is_some(),
        "still show its row"
    );
    assert!(
        observe(&mut app, vec![new], true).contains(":62747"),
        "the open tab should follow a new port"
    );
    assert_eq!(app.editor.tab_id, source);
    app.focus_editor_group(false);
    assert_eq!(app.editor.tab_id, tab);
    app.editor.close_active();
    app.collapse_split_if_empty();
    app.poll_web_preview();
    observe(&mut app, vec![old], true);
    assert!(app.web_previews.is_empty(), "a closed tab must stay closed");
}

#[test]
fn web_preview_toast_targets_the_announced_local_port_and_reuses_the_tab() {
    use crate::widgets::ports::PortOrigin;
    let tmp = tempfile::tempdir().unwrap();
    crate::proc::stand_in_script(tmp.path(), "tg", "cat >/dev/null");
    let mut app = App::new(tmp.path().into()).unwrap();
    app.inline_protocol = crate::iterm2_inline::InlineImageProtocol::Kitty;
    app.cell_pixel = Some((10, 20));
    app.ports.upsert(3000, None, None, PortOrigin::Local);
    app.ports.upsert(
        5173,
        Some("http://localhost:5173/demo".into()),
        None,
        PortOrigin::Local,
    );
    app.show_port_toast(5173, None);
    let buf = draw_buffer(&mut app, 150, 45);
    let preview_button = |app: &App| {
        app.port_toast
            .as_ref()?
            .buttons
            .iter()
            .find_map(|&(area, action)| (action == super::PortToastAction::Preview).then_some(area))
    };
    let button = preview_button(&app).expect("local preview button");
    let label: String = (button.x..button.right())
        .map(|x| buf[(x, button.y)].symbol())
        .collect();
    assert_eq!(label.trim(), "Preview in split");
    assert!(
        app.web_previews.is_empty(),
        "a banner alone never opens a page"
    );
    left_click(&mut app, button.x + 1, button.y);
    assert!(app.web_preview_focused());
    let tab = app.editor.tab_id;
    assert!(draw_screen(&mut app, 150, 45).contains("localhost:5173"));
    app.preview_selected_port();
    assert_eq!(app.editor.tab_id, tab);
    assert_eq!(app.editor_layout.leaf_count(), 2);
    assert!(draw_screen(&mut app, 150, 45).contains("127.0.0.1:3000"));
    app.session.is_remote = true;
    app.show_port_toast(5173, None);
    draw(&mut app, 150, 45);
    assert!(preview_button(&app).is_none());
}

#[test]
fn web_preview_f5_recovers_after_a_renderer_failure() {
    use crate::widgets::ports::PortOrigin;
    let tmp = tempfile::tempdir().unwrap();
    crate::proc::stand_in_script(
        tmp.path(),
        "tg",
        r#"
        echo '{"event":"frame","frame":1,"png":"bm90IHBuZw=="}'
        # Stay connected until Croft rejects the frame. Closing stdin here
        # would race the writer's first open request with a broken pipe.
        cat >/dev/null
    "#,
    );
    let mut app = App::new(tmp.path().into()).unwrap();
    app.inline_protocol = crate::iterm2_inline::InlineImageProtocol::Kitty;
    app.cell_pixel = Some((10, 20));
    app.ports.upsert(5173, None, None, PortOrigin::Local);
    app.preview_selected_port();
    let tab = app.editor.tab_id;
    draw(&mut app, 150, 45);
    crate::test_budget::await_spawned(Duration::from_secs(2), "rejected invalid PNG", || {
        app.poll_web_preview()
    });
    assert!(app.status.contains("Invalid TGK PNG"), "{}", app.status);
    assert!(app.editor_image_payload(1).is_none());
    app.handle_key(key(KeyCode::F(5), KeyModifiers::NONE))
        .unwrap();
    assert!(draw_screen(&mut app, 150, 45).contains("Opening http://127.0.0.1:5173"));
    assert_eq!(app.editor.tab_id, tab);
}

#[test]
fn web_preview_routes_input_resizes_and_closes_without_changing_the_source() {
    use crate::widgets::ports::PortOrigin;
    let tmp = tempfile::tempdir().unwrap();
    let log = tmp.path().join("requests");
    crate::proc::stand_in_script(
        tmp.path(),
        "tg",
        r#"
        log="$(dirname "$0")/requests"
        while IFS= read -r request; do
            echo "$request" >> "$log"
            case "$request" in
                *'"op":"credit"'*)
                    echo '{"event":"frame","frame":1,"view":"preview","png":"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="}' ;;
            esac
        done
        echo closed >> "$log"
    "#,
    );
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.inline_protocol = crate::iterm2_inline::InlineImageProtocol::Kitty;
    app.cell_pixel = Some((10, 20));
    app.minimap.visible = true;
    app.editor.lines = vec!["still editing".into()];
    app.editor.dirty = true;
    let source = app.editor.tab_id;
    app.ports.upsert(
        5173,
        Some("http://localhost:5173/demo".into()),
        None,
        PortOrigin::Local,
    );
    app.set_bottom_panel_tab(BottomPanelTab::Ports);
    app.handle_key(key(KeyCode::Char('p'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor_layout.leaf_count(), 2);
    assert!(app.web_preview_focused() && app.editor.scratch);
    draw(&mut app, 150, 45);
    crate::test_budget::await_spawned(Duration::from_secs(2), "the first TGK frame", || {
        app.poll_web_preview()
    });
    draw(&mut app, 150, 45);
    let (bytes, layout) = app
        .editor_image_payload(1)
        .expect("preview in the right group");
    assert!(bytes.contains("iVBORw0K"));
    let (x, y) = (layout.cell_x, layout.cell_y);
    let preview_width = layout.cell_w;
    assert!(app.editor.cursor_screen_pos().is_none());
    app.handle_key(key(KeyCode::Char('a'), KeyModifiers::NONE))
        .unwrap();
    app.handle_paste("hello");
    app.handle_key(key(KeyCode::F(5), KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.tab_id, source);
    assert!(app.editor.dirty);
    assert_eq!(app.editor.lines, ["still editing"]);
    draw(&mut app, 150, 45);
    assert_eq!(app.editor_image_payload(1).unwrap().1.cell_w, preview_width);
    left_click(&mut app, x + 3, y + 2);
    assert!(app.web_preview_focused());
    draw(&mut app, 184, 52);
    app.editor.close_active();
    app.collapse_split_if_empty();
    app.poll_web_preview();
    assert!(app.web_previews.is_empty());
    assert_eq!(app.editor.tab_id, source);
    crate::test_budget::await_spawned(Duration::from_secs(2), "tg serve EOF", || {
        std::fs::read_to_string(&log).is_ok_and(|s| s.ends_with("closed\n"))
    });
    let records: Vec<serde_json::Value> = std::fs::read_to_string(log)
        .unwrap()
        .lines()
        .take_while(|s| *s != "closed")
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    let op = |name: &str| {
        records
            .iter()
            .find(|r| r["op"] == name)
            .unwrap_or_else(|| panic!("{name} missing in {records:?}"))
    };
    assert_eq!(op("frames")["as"], "png");
    assert_eq!(op("open")["spec"]["url"], "http://localhost:5173/demo");
    assert_eq!(op("ack")["frame"], 1);
    assert_eq!(op("key")["key"], "a");
    assert_eq!(op("text")["text"], "hello");
    assert_eq!(op("reload")["view"], "preview");
    assert_eq!(op("pointer")["x"], 3.5);
    assert_eq!(op("pointer")["y"], 2.5);
    assert_ne!(op("resize")["cols"], op("open")["cols"]);
}

#[test]
fn web_preview_requires_local_loopback_and_an_image_host() {
    use crate::widgets::ports::PortOrigin;
    for (origin, url) in [
        (PortOrigin::Remote("box".into()), "http://localhost:5173/"),
        (PortOrigin::Local, "http://localhost:5173@example.org/"),
        (PortOrigin::Local, "http://user@127.0.0.1:5173/"),
        (PortOrigin::Local, "http://localhost:8000/"),
        (PortOrigin::Local, "file:///tmp/example"),
    ] {
        let mut app = editor_app_with_lines(&["source"]);
        app.inline_protocol = crate::iterm2_inline::InlineImageProtocol::Kitty;
        app.cell_pixel = Some((10, 20));
        app.ports.upsert(5173, Some(url.into()), None, origin);
        app.preview_selected_port();
        assert!(
            app.web_previews.is_empty() && !app.editor_layout.is_split(),
            "{url}"
        );
    }
    let mut app = editor_app_with_lines(&["source"]);
    app.inline_protocol = crate::iterm2_inline::InlineImageProtocol::None;
    app.cell_pixel = Some((10, 20));
    app.ports.upsert(5173, None, None, PortOrigin::Local);
    app.preview_selected_port();
    assert!(app.status.contains("images"));
    assert!(app.web_previews.is_empty());
    app.inline_protocol = crate::iterm2_inline::InlineImageProtocol::Kitty;
    app.cell_pixel = None;
    app.preview_selected_port();
    assert!(
        app.web_previews.is_empty(),
        "a host without a cell size cannot draw the preview"
    );
}

/// #648: `plan_port_open` routes local ports directly, unforwarded remote ports
/// to Forward, and forwarded remote ports via relay; repeated clicks deduplicate
/// in-flight forwards and reuse existing tunnels.
#[test]
fn port_open_planning_and_forward_dedup_reuse() {
    use crate::widgets::ports::{PortOrigin, PortsPanel};

    let mut local = PortsPanel::new();
    local.upsert(8000, None, None, PortOrigin::Local);
    match super::plan_port_open(local.selected().unwrap(), false) {
        super::PortOpenAction::OpenDirect(url) => assert!(url.contains("8000"), "{url}"),
        other => panic!("expected direct open, got {other:?}"),
    }

    let mut remote = PortsPanel::new();
    remote.upsert(3000, None, None, PortOrigin::Remote("box".into()));
    assert!(matches!(
        super::plan_port_open(remote.selected().unwrap(), true),
        super::PortOpenAction::Forward(3000)
    ));
    remote.mark_forwarded(3000, 3001);
    match super::plan_port_open(remote.selected().unwrap(), true) {
        super::PortOpenAction::OpenViaRelay(url) => assert_eq!(url, "http://127.0.0.1:3001/"),
        other => panic!("expected relay open, got {other:?}"),
    }

    let _guard = relay_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let workspace = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let mut app = App::new(workspace.path().to_path_buf()).unwrap();
    let log = with_relay_home(home.path(), || {
        let log = app.relay_log_path().expect("relay log path derivable");
        app.request_remote_forward(3000, true);
        app.request_remote_forward(3000, true);
        let first = std::fs::read_to_string(&log).unwrap_or_default();
        assert_eq!(first.matches("forward\t").count(), 1, "{first:?}");
        // Once forwarded, a click opens the existing tunnel.
        app.pending_remote_pulls.clear();
        app.ports
            .upsert(3000, None, None, PortOrigin::Remote("box".into()));
        app.ports.mark_forwarded(3000, 3001);
        app.request_remote_forward(3000, true);
        log
    });
    let all = std::fs::read_to_string(&log).unwrap();
    assert_eq!(all.matches("forward\t").count(), 1, "{all:?}");
    assert!(all.contains("http://127.0.0.1:3001/"), "{all:?}");
}

/// Losing the relay link must not be silent: the app detects the dead
/// channel, drops the session, and reconnects through the normal backoff
/// path. Before detection existed, `is_live` stayed true forever and the
/// guest typed into a buffer whose ops reached nobody.
#[test]
fn losing_the_relay_reconnects_instead_of_typing_into_the_void() {
    use std::time::{Duration, Instant};
    let tmp = tempfile::tempdir().unwrap();
    let socket = tmp.path().join("collab.sock");
    // A hand-rolled "relay": accepts, then hangs up on command.
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let mut guest = App::new(tmp.path().to_path_buf()).unwrap();
    guest.collab.config = Some((socket.clone(), crate::collab::CollabRole::Guest));
    guest.poll_collab();
    assert!(guest.collab.session.is_some(), "first connect");
    let (peer, _) = listener.accept().unwrap();
    drop(peer); // the relay dies

    // Detection: the dead session is dropped.
    let deadline = Instant::now() + Duration::from_secs(3);
    while guest.collab.session.is_some() {
        assert!(
            Instant::now() < deadline,
            "the dead session was never dropped"
        );
        guest.poll_collab();
        std::thread::sleep(Duration::from_millis(10));
    }
    // Recovery: a fresh session connects (the listener's backlog accepts).
    let deadline = Instant::now() + Duration::from_secs(5);
    while guest.collab.session.is_none() {
        assert!(Instant::now() < deadline, "never reconnected");
        guest.poll_collab();
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Relay startup failure is the spawn failure's sibling: the window has
/// already acquired the workspace host lock, cannot host without a relay,
/// and must release the lock on the way out so another window can try.
/// Holding it made every other window report "hosted by another croft
/// window" while nobody hosted anything.
#[test]
fn a_relay_failure_releases_the_host_lock() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.pair.record_path = tmp.path().join("x.pair.json");
    // A socket inside a directory that does not exist: the relay can never
    // bind it, so ensure_relay fails after its aliveness poll.
    app.pair.socket = tmp.path().join("missing-dir").join("collab.sock");
    app.pair.host_lock_path = tmp.path().join("x.host.lock");
    app.pair.spawn_override = Some(Box::new(|_| panic!("must not reach the spawn")));
    crate::session::write_pair_record(
        &app.pair.record_path,
        &crate::session::PairRecord {
            model: None,
            name: "nav".into(),
            enabled: true,
            task: None,
            provider: None,
            base_url: None,
            context: None,
            tuning: Default::default(),
        },
    )
    .unwrap();
    app.pair.last_check = None;
    app.maybe_seat_navigator();
    assert!(app.pair.host.is_none());
    assert!(
        app.status.contains("relay failed"),
        "the failure is announced: {}",
        app.status
    );
    assert!(
        app.pair.host_lock.is_none(),
        "a window without a relay cannot host; the lock must be released"
    );
}

/// #363, #2566: fleet runs report non-blockingly through the job channel with
/// summary counts, per-host timings, line-level diffs, shell quoting, and
/// recovery after a crashed fleet worker thread.
#[test]
fn fleet_results_diff_output_shell_quoting_and_crash_recovery() {
    assert_eq!(fleet_shell_command("localhost"), None);
    assert_eq!(fleet_shell_command("db-1").as_deref(), Some("ssh 'db-1'"));
    assert_eq!(
        fleet_shell_command("docker:web").as_deref(),
        Some("docker exec -it 'web' sh")
    );

    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    assert!(!app.drain_fleet_results(), "no run, nothing to report");

    let host_result =
        |host: &str, output: &str, exit: Option<i32>, ms: u64| crate::fleet::HostResult {
            host: String::from(host),
            output: String::from(output),
            status: exit.map_or(
                crate::fleet::HostStatus::TimedOut,
                crate::fleet::HostStatus::Exited,
            ),
            elapsed: std::time::Duration::from_millis(ms),
        };

    // Summary reporting and single consumption.
    app.fleet_run = Some(crate::jobs::Job::finished(vec![
        host_result("a", "5.15.0", Some(0), 0),
        host_result("b", "5.15.0", Some(0), 0),
        host_result("odd", "6.1.0", Some(0), 0),
        host_result("down", "timed out", None, 0),
    ]));
    assert!(app.drain_fleet_results(), "a delivered result must report");
    assert!(app.fleet_run.is_none(), "the run is no longer in flight");
    assert!(
        app.status.contains("2 identical")
            && app.status.contains("1 differ")
            && app.status.contains("1 timed out"),
        "the summary must reach the user: {}",
        app.status
    );
    assert!(!app.drain_fleet_results(), "results are consumed once");

    // Per-host timing and line-level diff in OUTPUT > Fleet.
    app.fleet_run = Some(crate::jobs::Job::finished(vec![
        host_result("zz363-a", "Linux\n6.8.0-45", Some(0), 120),
        host_result("zz363-b", "Linux\n6.8.0-45", Some(0), 80),
        host_result("zz363-odd", "Linux\n6.8.0-31", Some(0), 1500),
    ]));
    assert!(app.drain_fleet_results());
    let lines: Vec<String> = crate::output::snapshot(crate::output::CHANNEL_FLEET)
        .unwrap()
        .into_iter()
        .map(|l| l.text)
        .collect();
    let odd = lines
        .iter()
        .position(|l| l.starts_with("zz363-odd"))
        .expect("the odd host has a row");
    assert!(
        lines[odd].contains("[DIFFERS]") && lines[odd].contains("1.5s"),
        "{}",
        lines[odd]
    );
    assert_eq!(
        lines[odd + 1..odd + 3],
        ["    - 6.8.0-45", "    + 6.8.0-31"],
        "the reference's line and the host's, alone"
    );
    let a = lines.iter().find(|l| l.starts_with("zz363-a")).unwrap();
    assert!(a.contains("0.1s"), "{a}");
    assert!(
        !lines
            .iter()
            .any(|l| l.ends_with(" Linux") && l.starts_with("    ")),
        "an equal line is not marked"
    );

    // A crashed fleet worker settles, logs its stop, and permits a fresh run.
    app.fleet_run = Some(
        crate::jobs::Job::spawn("fleet-run", crate::jobs::Start::Now, || {
            panic!("the run crashed (on purpose, in a test)")
        })
        .unwrap(),
    );
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(1),
        "the crashed run to settle",
        || {
            app.drain_fleet_results();
            app.fleet_run.is_none()
        },
    );
    let lines: Vec<String> = crate::output::snapshot(crate::output::CHANNEL_FLEET)
        .unwrap_or_default()
        .into_iter()
        .map(|l| l.text)
        .collect();
    assert!(
        lines
            .iter()
            .any(|l| l == "the fleet run stopped without results"),
        "{lines:?}"
    );
    app.run_fleet_command("localhost: echo fleet-again");
    assert_eq!(app.status, "Fleet: running on 1 host… (c to cancel)");
    assert!(app.fleet_run.is_some(), "the next run started");
}

/// #364: SSH workspace offers appear once per session, end with the session,
/// clear on accept or Esc, guide on Cmd+K G when absent, follow shell PID
/// samples, and respect global, per-host exclusion, and learned refusal gates.
#[test]
fn ssh_offer_lifecycle_gates_exclusions_and_label_samples() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    // Keep this machine's real cache refusal memory out of the test.
    app.remote_offer_refused.clear();
    let pane = app.terminals[0].uid();

    // Cmd+K G with no offer open gives guidance and launches nothing.
    assert!(app.ssh_offer.is_none());
    assert!(app.handle_cmd_k_chord(key(KeyCode::Char('g'), KeyModifiers::NONE)));
    assert!(
        app.status.starts_with("No ssh workspace offer is open"),
        "status: {}",
        app.status
    );
    assert!(app.connect_dialog.is_none() && app.pending_remote_launch_host.is_none());

    // New session offers once, ignores duplicate samples, drops on end, re-offers on new session.
    app.consider_ssh_offer(pane, Some(String::from("db-1")));
    assert!(
        app.ssh_offer
            .as_ref()
            .is_some_and(|o| o.pane == pane && o.host == "db-1")
    );
    assert!(
        app.status.starts_with("Connected to db-1"),
        "{:?}",
        app.status
    );
    app.status = String::from("something else happened");
    app.consider_ssh_offer(pane, Some(String::from("db-1")));
    assert_eq!(app.status, "something else happened");
    app.status = String::from("Connected to db-1 · Open workspace here?");
    app.consider_ssh_offer(pane, None);
    assert!(app.ssh_offer.is_none() && app.status.is_empty());

    // Accept clears and cannot be accepted twice; Esc dismisses from any pane.
    app.consider_ssh_offer(pane, Some(String::from("db-1")));
    assert_eq!(
        app.accept_ssh_offer().map(|(host, _)| host).as_deref(),
        Some("db-1")
    );
    assert!(app.ssh_offer.is_none() && app.status.is_empty());
    assert_eq!(app.accept_ssh_offer(), None);

    app.consider_ssh_offer(pane, None);
    app.consider_ssh_offer(pane, Some(String::from("db-1")));
    assert!(app.ssh_offer.is_some());
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(app.ssh_offer.is_none() && app.status.is_empty());

    // Label-thread samples map real shell PIDs and ignore unknown PIDs.
    let shell = app.terminals[0]
        .shell_pid()
        .expect("the pane has a shell pid");
    app.consider_ssh_offer(pane, None);
    app.apply_ssh_samples(vec![
        (shell, Some(String::from("db-1"))),
        (-42, Some(String::from("x"))),
    ]);
    assert!(
        app.ssh_offer
            .as_ref()
            .is_some_and(|o| o.pane == pane && o.host == "db-1")
    );
    app.apply_ssh_samples(vec![(shell, None)]);
    assert!(app.ssh_offer.is_none());

    // Gates: per-host exclusion (case-insensitive), learned refusals, global switch.
    app.remote_offer_excluded = vec![String::from("DB-1")];
    app.consider_ssh_offer(pane, Some(String::from("db-1")));
    assert!(app.ssh_offer.is_none(), "per-host opt-out");
    app.remote_offer_excluded.clear();
    app.remote_offer_refused
        .insert(String::from("db-1"), std::time::SystemTime::now());
    app.consider_ssh_offer(pane, None);
    app.consider_ssh_offer(pane, Some(String::from("db-1")));
    assert!(app.ssh_offer.is_none(), "learned refusal");
    app.remote_offer_refused.clear();
    app.remote_offer_disabled = true;
    app.consider_ssh_offer(pane, None);
    app.consider_ssh_offer(pane, Some(String::from("db-1")));
    assert!(app.ssh_offer.is_none(), "global switch");
    app.remote_offer_disabled = false;
    app.consider_ssh_offer(pane, None);

    // Live exclusion updates via apply_merged_settings offer an already-open session
    // once un-excluded, retract on re-exclusion, and keep still-excluded hosts quiet.
    let mut prefs = crate::prefs::Prefs {
        remote_offer_excluded_hosts: vec![String::from("DB-1")],
        ..Default::default()
    };
    app.apply_merged_settings(&prefs);
    app.consider_ssh_offer(pane, Some(String::from("db-1")));
    app.consider_ssh_offer(pane, Some(String::from("db-1")));
    assert!(app.ssh_offer.is_none());
    prefs.remote_offer_excluded_hosts.clear();
    app.apply_merged_settings(&prefs);
    app.consider_ssh_offer(pane, Some(String::from("db-1")));
    assert!(
        app.ssh_offer
            .as_ref()
            .is_some_and(|o| o.pane == pane && o.host == "db-1"),
        "the live session is offered once its host is allowed again"
    );
    prefs.remote_offer_excluded_hosts = vec![String::from("jump"), String::from("db-1")];
    app.apply_merged_settings(&prefs);
    assert!(
        app.ssh_offer.is_none(),
        "re-excluding db-1 takes its offer down"
    );
    app.consider_ssh_offer(pane, Some(String::from("jump")));
    prefs.remote_offer_excluded_hosts = vec![String::from("jump")];
    app.apply_merged_settings(&prefs);
    app.consider_ssh_offer(pane, Some(String::from("jump")));
    assert!(
        app.ssh_offer.is_none(),
        "jump stayed excluded and stayed quiet"
    );
}

/// #364: failed provisioning persists a refusal in memory and on disk and logs
/// to OUTPUT > Remote; a later success forgets both local and cross-instance
/// disk refusals and logs success.
#[test]
fn provisioning_refusal_persistence_cross_instance_clear_and_logging() {
    let _serial = relay_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let cache = tmp.path().join("cache");
    let _restore = override_cache_dir(cache.clone());
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    assert!(
        app.remote_offer_refused.is_empty(),
        "a fresh cache dir remembers nothing"
    );
    let pane = app.terminals[0].uid();
    let refused_path = crate::remote::refused_hosts_path(&cache);

    // Failure records in memory (lower-cased) + on disk, blocks offer, and logs Error.
    app.note_provisioning_failed("ZZ364-A.EXAMPLE", "no space left on device");
    assert!(app.remote_offer_refused.contains_key("zz364-a.example"));
    assert!(
        crate::remote::load_refused_hosts(&refused_path, std::time::SystemTime::now())
            .contains_key("zz364-a.example")
    );
    app.consider_ssh_offer(pane, Some(String::from("zz364-a.example")));
    assert!(app.ssh_offer.is_none(), "a refused host is not offered");

    // Success forgets memory + disk refusal, allows offering again, and logs non-Error.
    app.note_provisioning_succeeded("zz364-a.example");
    assert!(!app.remote_offer_refused.contains_key("zz364-a.example"));
    assert!(
        !crate::remote::load_refused_hosts(&refused_path, std::time::SystemTime::now())
            .contains_key("zz364-a.example")
    );
    app.consider_ssh_offer(pane, None);
    app.consider_ssh_offer(pane, Some(String::from("zz364-a.example")));
    assert!(app.ssh_offer.is_some(), "and the host is offered again");

    // A refusal written to disk by another croft instance is still erased on success.
    crate::remote::remember_refused_host(&refused_path, "db-1", std::time::SystemTime::now())
        .unwrap();
    assert!(
        crate::remote::load_refused_hosts(&refused_path, std::time::SystemTime::now())
            .contains_key("db-1")
    );
    app.note_provisioning_succeeded("DB-1");
    assert!(
        !crate::remote::load_refused_hosts(&refused_path, std::time::SystemTime::now())
            .contains_key("db-1"),
        "the disk refusal is gone even though this instance never held it"
    );

    // Both failure (with reason) and success reach OUTPUT > Remote.
    app.note_provisioning_succeeded("zz364-b.example");
    let lines =
        crate::output::snapshot(crate::output::CHANNEL_REMOTE).expect("the Remote channel exists");
    let failed = lines
        .iter()
        .find(|l| l.text.contains("ZZ364-A.EXAMPLE"))
        .expect("the failure is logged");
    assert!(
        failed.text.contains("no space left on device"),
        "{}",
        failed.text
    );
    assert_eq!(failed.level, crate::output::OutputLevel::Error);
    assert!(
        lines
            .iter()
            .any(|l| l.text.contains("zz364-b.example")
                && l.level != crate::output::OutputLevel::Error),
        "the success is logged"
    );
}

/// #363 end to end: a fleet run's results open as tiles in the Fleet tab,
/// `s` saves the whole run to a file, `d` switches to full output, Enter
/// opens a shell pane on the selected host, and Esc closes the tab.
#[test]
fn a_fleet_run_opens_tiles_that_save_and_open_a_shell() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.run_fleet_command("localhost: echo fleet-ok");
    assert!(
        app.editor.fleet.as_ref().is_some_and(|v| v.running),
        "Fleet tab opens immediately in running state instead of showing stale results"
    );
    crate::test_budget::await_spawned(std::time::Duration::from_secs(10), "the fleet run", || {
        app.drain_fleet_results();
        app.editor.fleet.as_ref().is_some_and(|v| !v.running)
    });
    let view = app.editor.fleet.as_ref().unwrap();
    assert_eq!(view.command, "echo fleet-ok");
    assert_eq!(view.results.len(), 1);
    assert_eq!(view.results[0].output, "fleet-ok");
    assert_eq!(app.editor.path.as_deref(), Some(Path::new("Fleet")));
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 30)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let screen: String = (0..30)
        .map(|y| {
            (0..120)
                .map(|x| term.backend().buffer()[(x, y)].symbol())
                .collect::<String>()
                + "\n"
        })
        .collect();
    assert!(screen.contains("localhost"), "{screen}");

    app.handle_key(key(KeyCode::Char('d'), KeyModifiers::NONE))
        .unwrap();
    assert!(!app.editor.fleet.as_ref().unwrap().diff_mode);
    app.handle_key(key(KeyCode::Char('s'), KeyModifiers::NONE))
        .unwrap();
    let saved = std::fs::read_dir(tmp.path())
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .find(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("fleet-"))
        })
        .expect("a capture file");
    let text = std::fs::read_to_string(saved).unwrap();
    assert!(text.starts_with("$ echo fleet-ok\n"), "{text}");
    assert!(text.contains("== localhost (exit 0,"), "{text}");

    let panes = app.terminals.len();
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(
        app.terminals.len(),
        panes + 1,
        "a shell pane opened: {}",
        app.status
    );
    app.focus_pane(Pane::Editor);
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(app.editor.fleet.is_none());
}

/// #1040: a command that actually times out still has output, including
/// stderr. The program's own text cannot turn a timeout into a cancellation.
#[test]
fn fleet_timeout_is_distinct_from_failure_and_cancellation() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.fleet_timeout_secs = Some(0);
    app.run_fleet_command("localhost [1s]: echo partial; echo cancelled >&2; sleep 12");
    crate::test_budget::await_spawned(std::time::Duration::from_secs(10), "timeout", || {
        app.drain_fleet_results()
    });
    assert_eq!(app.status, "Fleet: 1 timed out");
    let view = app.editor.fleet.as_ref().unwrap();
    let result = &view.results[0];
    assert_eq!(result.status, crate::fleet::HostStatus::TimedOut);
    assert_eq!(result.output, "partial\ncancelled\n— timed out after 1s");
    let report = view.capture();
    assert!(report.contains("== localhost (timed out,"));
    assert!(report.contains(&result.output));
}

/// #1040: Fleet Run supports per-run `[timeout]` overrides, clears stale tiles
/// immediately on re-run, and lets `c` cancel an in-flight run while keeping
/// whatever output already arrived.
#[test]
fn fleet_run_supports_per_run_timeout_live_running_state_and_cancel() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    // First run completes and shows its output.
    app.fleet_timeout_secs = Some(45);
    app.run_fleet_command("localhost: echo first-run");
    assert_eq!(
        app.editor.fleet.as_ref().unwrap().timeout,
        Some(std::time::Duration::from_secs(45))
    );
    crate::test_budget::await_spawned(std::time::Duration::from_secs(10), "first fleet", || {
        app.drain_fleet_results();
        app.editor.fleet.as_ref().is_some_and(|v| !v.running)
    });
    assert_eq!(
        app.editor.fleet.as_ref().unwrap().results[0].output,
        "first-run"
    );

    // Re-running with `[0]` (no timeout) immediately clears the stale tile to
    // a live running view, and pressing `c` cancels it while preserving output.
    let marker = tmp.path().join("fleet-started");
    let cmd = format!(
        "echo started-second; touch '{}'; sleep 30",
        marker.display()
    );
    app.run_fleet_command(&format!("localhost [0]: {cmd}"));
    {
        let view = app.editor.fleet.as_ref().unwrap();
        assert!(view.running, "re-run must replace stale tile with running");
        assert_eq!(view.timeout, None);
        assert_eq!(view.command, cmd);
        assert_ne!(view.results[0].output, "first-run");
    }
    crate::test_budget::await_spawned(std::time::Duration::from_secs(10), "fleet marker", || {
        marker.exists()
    });
    app.handle_key(key(KeyCode::Char('c'), KeyModifiers::NONE))
        .unwrap();
    assert!(app.status.contains("cancelling"), "{}", app.status);
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(10),
        "cancelled fleet",
        || {
            app.drain_fleet_results();
            app.editor.fleet.as_ref().is_some_and(|v| !v.running)
        },
    );
    assert_eq!(app.status, "Fleet: 1 cancelled");
    let capture = app.editor.fleet.as_ref().unwrap().capture();
    assert!(capture.contains("== localhost (cancelled,"));
    assert!(!capture.contains("timed out"));
    let out = &app.editor.fleet.as_ref().unwrap().results[0].output;
    assert!(
        out.contains("started-second") && out.contains("cancelled"),
        "cancelled fleet tile must preserve partial output: {out:?}"
    );
}

/// #1040 review fix: closing a running Fleet tab via Esc/q or normal tab close
/// must never strand the active run without a way to reopen and cancel it.
#[test]
fn closing_running_fleet_tab_still_allows_reopening_and_cancelling() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let marker = tmp.path().join("fleet-reopen-started");
    let cmd = format!(
        "echo started-reopen; touch '{}'; sleep 30",
        marker.display()
    );
    app.run_fleet_command(&format!("localhost [0]: {cmd}"));
    crate::test_budget::await_spawned(std::time::Duration::from_secs(10), "fleet marker", || {
        marker.exists()
    });

    // Closing with Esc hides the tab while telling the user how to reopen it.
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(app.editor.fleet.is_none());
    assert!(app.fleet_run.is_some());
    assert!(app.status.contains("Terminal: Fleet Run"), "{}", app.status);

    // Invoking Terminal: Fleet Run reopens the running tab immediately instead
    // of opening a dead-end prompt.
    app.run_command(crate::command_registry::Command::FleetRun);
    assert!(app.input_prompt.is_none());
    let view = app.editor.fleet.as_ref().unwrap();
    assert!(view.running);
    assert_eq!(view.command, cmd);
    assert_eq!(view.timeout, None);
    assert!(app.status.contains("c to cancel"), "{}", app.status);

    // Normal tab close followed by direct run_fleet_command also reopens it.
    app.editor.close_active();
    assert!(app.editor.fleet.is_none());
    app.run_fleet_command("localhost: echo blocked");
    assert!(app.editor.fleet.as_ref().is_some_and(|v| v.running));

    // Pressing `c` on the reopened tab cancels the in-flight run cleanly.
    app.handle_key(key(KeyCode::Char('c'), KeyModifiers::NONE))
        .unwrap();
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(10),
        "cancelled reopened fleet",
        || {
            app.drain_fleet_results();
            app.fleet_run.is_none()
        },
    );
    assert_eq!(app.status, "Fleet: 1 cancelled");
    let out = &app.editor.fleet.as_ref().unwrap().results[0].output;
    assert!(
        out.contains("started-reopen") && out.contains("cancelled"),
        "cancelled fleet tile must preserve partial output: {out:?}"
    );
}

/// A local croft (no update watcher) never pauses its servers, and the
/// marker is read at most once a second.
#[test]
fn only_a_remote_launched_croft_polls_the_build_marker() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    assert!(app.update_watch.is_none());
    assert!(!app.poll_source_build_marker());
    assert!(
        app.build_marker_checked.is_none(),
        "a local croft read the marker"
    );
    assert!(app.lsp.manager.is_some());

    app.update_watch = Some(crate::update_watch::UpdateWatch::start(
        tmp.path().to_path_buf(),
        String::new(),
    ));
    let just_now = std::time::Instant::now();
    app.build_marker_checked = Some(just_now);
    assert!(!app.poll_source_build_marker());
    assert_eq!(
        app.build_marker_checked,
        Some(just_now),
        "the marker was read again within the second"
    );
}

/// The pill of a remote's own update names the step it is at and, after a
/// minute, how long it has been going (#3322).
#[test]
fn the_update_pill_says_what_the_update_is_doing() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let cache = tmp.path().join("cache");
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::write(cache.join("updating"), "sending it").unwrap();
    app.update_watch = Some(crate::update_watch::UpdateWatch::start(
        cache,
        String::new(),
    ));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !app.any_update_in_progress() {
        assert!(std::time::Instant::now() < deadline, "no update seen");
        std::thread::sleep(std::time::Duration::from_millis(20));
        app.poll_update_watch();
    }
    let screen = draw_screen(&mut app, 160, 30);
    assert!(
        screen.contains("Updating croft in the background: sending it "),
        "{screen}"
    );
    app.update_spinner_start =
        std::time::Instant::now().checked_sub(std::time::Duration::from_secs(185));
    assert_eq!(app.update_stage_label(), ": sending it (3 min)");
}

#[test]
fn the_output_ports_and_captures_tabs_are_announced_by_name_and_row() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.focus = Pane::Terminal;

    let channel = "a11y-1295-channel";
    crate::output::push(channel, crate::output::OutputLevel::Info, "hello");
    app.output.sync();
    assert!(app.output.select_by_name(channel));
    app.bottom_panel_tab = BottomPanelTab::Output;
    assert_eq!(app.a11y_snapshot().focus, format!("Output, {channel}"));

    app.bottom_panel_tab = BottomPanelTab::Ports;
    let snap = app.a11y_snapshot();
    assert_eq!((snap.focus.as_str(), snap.item), ("Ports, none", None));
    app.ports.upsert(
        3000,
        Some("http://localhost:3000".into()),
        Some("node".into()),
        crate::widgets::ports::PortOrigin::Local,
    );
    let snap = app.a11y_snapshot();
    assert_eq!(snap.focus, "Ports, 1 port");
    assert_eq!(
        snap.item.as_deref(),
        Some("Port 3000, node, http://localhost:3000")
    );

    app.bottom_panel_tab = BottomPanelTab::Captures;
    assert_eq!(app.a11y_snapshot().focus, "Captures, none");
    app.captures.push(crate::widgets::captures::CapturedLine {
        pane: "zsh".into(),
        shell_pid: None,
        message: "Build failed".into(),
        line: "error: build failed".into(),
        anchor: None,
    });
    let snap = app.a11y_snapshot();
    assert_eq!(snap.focus, "Captures, 1 capture");
    assert_eq!(snap.item.as_deref(), Some("Build failed, from zsh"));
}

/// OSC 22: the Remote view is text the user types into, so over it the
/// pointer is an I-beam; with another view in the side bar it is the arrow.
#[test]
fn the_pointer_is_an_i_beam_over_the_remote_view() {
    use crate::pointer_shape::PointerShape::{Arrow, Text};
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.sidebar_view = SidebarView::Remote;
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let area = app.remote.last_area;
    assert!(area.width > 2 && area.height > 2, "the view is on screen");
    let (col, row) = (area.x + 1, area.y + 1);
    assert_eq!(app.pointer_shape_at(col, row), Text);
    app.sidebar_view = SidebarView::Explorer;
    assert_eq!(app.pointer_shape_at(col, row), Arrow);
}

/// #538, #2070: on a relay session every copy (terminal selection with ID-only
/// wire format, editor Copy, Copy Path, Delete Line, Ports copy, and Cut +
/// Paste) routes to the user's local clipboard instead of the remote box's.
#[test]
fn relay_copies_and_cut_paste_route_to_local_clipboard() {
    let _guard = relay_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    // Terminal selection copy writes an ID-only `copy\t<id>` line and payload file.
    app.terminals[0] = crate::widgets::terminal::PtyTerminal::new_running(
        "/bin/sh",
        &[String::from("-c"), String::from("sleep 60")],
        tmp.path(),
    )
    .unwrap();
    app.show_terminal = true;
    app.focus_pane(Pane::Terminal);
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(160, 30)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let inner = app.terminals[0].last_inner;
    app.terminals[0].feed_bytes_for_test(b"copy-me-538\r\n");
    let (lines, top) = app.terminals[0].grid_lines();
    let vrow = (top
        + lines
            .iter()
            .position(|l| l.starts_with("copy-me-538"))
            .expect("the fed text reached the grid") as i32) as u16;
    app.terminals[0].start_selection_at(inner.x, inner.y + vrow);
    app.terminals[0].extend_selection_to(inner.x + 20, inner.y + vrow);
    let expected = app.terminals[0].selection_text();
    assert!(expected.contains("copy-me-538"), "got {expected:?}");

    app.session.relay_key = Some(String::from("testrelay"));
    let (log, inbox_for_assert) = with_relay_home(home.path(), || {
        let log = app.relay_log_path().expect("relay log path derivable");
        let inbox = app.relay_inbox_path().expect("relay inbox path derivable");
        app.handle_key(key(KeyCode::Char('c'), KeyModifiers::SUPER))
            .unwrap();
        (log, inbox)
    });
    let written = std::fs::read_to_string(&log).expect("relay log was written");
    assert!(written.starts_with("copy\t"), "got {written:?}");
    let request_id = written
        .trim_end()
        .split('\t')
        .nth(1)
        .expect("the request carries an id");
    assert_eq!(
        written.trim_end().split('\t').count(),
        2,
        "no path belongs on the wire, got {written:?}"
    );
    let payload = std::fs::read_to_string(inbox_for_assert.join(format!("{request_id}.txt")))
        .expect("the payload file was written");
    assert_eq!(payload, expected);
    assert!(app.status.contains("local"), "got {:?}", app.status);

    // Editor Copy, Copy Path, Delete Line, and Ports copy all go to the local clipboard.
    let p = tmp.path().join("a.txt");
    std::fs::write(&p, "alpha beta\nsecond\n").unwrap();
    app.editor.open(&p).unwrap();
    app.focus_pane(Pane::Editor);

    app.handle_key(key(KeyCode::Char('a'), KeyModifiers::SUPER))
        .unwrap();
    let sent = relay_copied(&mut app, |app| {
        app.handle_key(key(KeyCode::Char('c'), KeyModifiers::SUPER))
            .unwrap();
    });
    assert_eq!(sent.as_deref(), Some("alpha beta\nsecond"), "editor Copy");
    assert!(app.status.contains("local clipboard"), "{}", app.status);

    let sent = relay_copied(&mut app, |app| app.copy_path_to_clipboard(p.clone()));
    assert_eq!(sent, Some(p.display().to_string()), "Copy Path");
    assert!(
        app.status.ends_with("sent to the local clipboard"),
        "{}",
        app.status
    );

    app.editor.clear_selection();
    app.editor.cursor_row = 0;
    let sent = relay_copied(&mut app, |app| app.delete_current_line());
    assert_eq!(sent.as_deref(), Some("alpha beta\n"), "Delete Line");

    app.ports
        .upsert(3000, None, None, crate::widgets::ports::PortOrigin::Local);
    let sent = relay_copied(&mut app, |app| app.ports_copy_selected());
    assert_eq!(
        sent.as_deref(),
        Some("http://127.0.0.1:3000/"),
        "Ports copy"
    );

    // Cut then Paste returns the cut text instead of reading a stale remote clipboard.
    let b = tmp.path().join("b.txt");
    std::fs::write(&b, "alpha beta\n").unwrap();
    app.clipboard_reader = || Some(String::from("stale remote text"));
    app.editor.open(&b).unwrap();
    app.focus_pane(Pane::Editor);
    app.editor.selection = Some(crate::widgets::editor::EditorSelection {
        anchor: (0, 0),
        head: (0, 5),
    });
    app.editor.cursor_col = 5;
    let sent = relay_copied(&mut app, |app| {
        app.handle_key(key(KeyCode::Char('x'), KeyModifiers::SUPER))
            .unwrap();
    });
    assert_eq!(sent.as_deref(), Some("alpha"), "the cut went home");
    assert_eq!(app.editor.lines[0], " beta");
    app.editor.cursor_col = app.editor.lines[0].chars().count();
    app.handle_key(key(KeyCode::Char('v'), KeyModifiers::SUPER))
        .unwrap();
    assert_eq!(app.editor.lines[0], " betaalpha", "{}", app.status);
}

/// #2070: when the local machine has no clipboard to write, its pump
/// answers the copy with `.err`, and the copy goes by OSC 52 from here, as
/// it did before copies went home. A copy with no answer sends nothing.
#[test]
fn a_relay_copy_the_local_machine_could_not_take_goes_by_osc52() {
    let _guard = relay_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.session.relay_key = Some(String::from("testrelay"));
    let _ = crate::clipboard::test_clip::take_osc52_sent();
    with_relay_home(home.path(), || {
        let inbox = app.relay_inbox_path().expect("relay inbox derivable");
        assert_eq!(app.copy_where_pasted("landed"), CopyLanding::Local);
        assert_eq!(app.copy_where_pasted("refused"), CopyLanding::Local);
        let ids: Vec<String> = app
            .pending_relay_copies
            .iter()
            .map(|c| c.request_id.clone())
            .collect();
        assert_eq!(ids.len(), 2, "both copies wait for an answer");

        assert!(!app.drain_relay_copies(), "no answer yet");
        assert!(crate::clipboard::test_clip::take_osc52_sent().is_empty());

        let refused = inbox.join(&ids[1]);
        std::fs::create_dir_all(&refused).unwrap();
        std::fs::write(refused.join(".err"), "no clipboard to write").unwrap();
        assert!(app.drain_relay_copies());
        assert_eq!(
            crate::clipboard::test_clip::take_osc52_sent(),
            vec![String::from("refused")]
        );
        assert!(app.status.contains("via OSC 52"), "{}", app.status);
        assert!(!refused.exists(), "the answer is cleared");
        assert_eq!(app.pending_relay_copies.len(), 1, "the other still waits");

        app.pending_relay_copies[0].started_at -= RELAY_COPY_ANSWER_WAIT;
        assert!(!app.drain_relay_copies());
        assert!(
            app.pending_relay_copies.is_empty(),
            "silence means it landed"
        );
        assert!(crate::clipboard::test_clip::take_osc52_sent().is_empty());
    });
}

/// #2965: on a remote session, clicking a PDF web link routes through the drop
/// relay (trust confirm, direct relay open, or loopback port forward) and
/// refuses cleanly on a plain SSH session without a relay rather than trying
/// to launch a browser on the headless remote host.
#[test]
fn pdf_external_links_route_through_relay_and_refuse_plain_remote() {
    let _guard = relay_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.session.is_remote = true;

    // Without a relay, a remote session refuses rather than invoking the OS opener.
    app.follow_pdf_link(crate::pdf::LinkTarget::Url(String::from(
        "https://example.com/spec.pdf",
    )));
    assert!(
        app.status.contains("Running remotely"),
        "plain remote session must refuse browser open, got {:?}",
        app.status
    );
    assert!(app.pending_local_open.is_none());

    // With a relay active: untrusted prompts for confirmation; trusted queues
    // an open request; a loopback URL queues a port forward.
    with_relay_home(home.path(), || {
        app.trust_local_browser = false;
        app.follow_pdf_link(crate::pdf::LinkTarget::Url(String::from(
            "https://example.com/spec.pdf",
        )));
        assert_eq!(
            app.pending_local_open.as_deref(),
            Some("https://example.com/spec.pdf")
        );

        // Public lookalike hosts starting with "localhost" must NOT be treated
        // as loopback forwards: they follow the external-link confirm path.
        app.pending_local_open = None;
        app.pending_remote_pulls.clear();
        app.follow_pdf_link(crate::pdf::LinkTarget::Url(String::from(
            "https://localhost.run/docs",
        )));
        assert_eq!(
            app.pending_local_open.as_deref(),
            Some("https://localhost.run/docs")
        );
        assert!(
            app.pending_remote_pulls.is_empty(),
            "public lookalike host must not queue a port forward"
        );

        app.pending_local_open = None;
        app.trust_local_browser = true;
        let log = app.relay_log_path().expect("relay log path derivable");
        app.follow_pdf_link(crate::pdf::LinkTarget::Url(String::from(
            "https://example.com/manual",
        )));
        let written = std::fs::read_to_string(&log).expect("relay log written");
        assert!(
            written.contains("open\t") && written.contains("https://example.com/manual"),
            "trusted relay open should queue open request, got {written:?}"
        );

        app.pending_remote_pulls.clear();
        app.follow_pdf_link(crate::pdf::LinkTarget::Url(String::from(
            "https://localhost:8443/docs/spec.pdf?download=1#page=3",
        )));
        let written = std::fs::read_to_string(&log).expect("relay log updated");
        let fwd_req = app
            .pending_remote_pulls
            .iter()
            .find(|p| matches!(p.kind, RemotePullKind::Forward { remote_port: 8443 }))
            .expect("loopback PDF link should queue port 8443 forward")
            .request_id
            .clone();
        assert!(
            written.contains(&format!("forward\t{fwd_req}\t8443\t0\n")),
            "loopback PDF link must forward without auto-opening bare http root, got {written:?}"
        );

        // Once the relay answers with the chosen local port, drain_remote_pulls
        // registers the forwarded port in PORTS even when it was never scraped
        // from a terminal pane, and opens the original HTTPS URL rewritten to
        // 127.0.0.1:<local_port>, keeping scheme, path, query and fragment intact.
        let inbox = app.relay_inbox_path().expect("relay inbox derivable");
        let fwd_dir = inbox.join(&fwd_req);
        std::fs::create_dir_all(&fwd_dir).unwrap();
        std::fs::write(fwd_dir.join(".ok"), "51234").unwrap();
        assert!(app.drain_remote_pulls());
        assert_eq!(
            app.ports.forwarded_local_port(8443),
            Some(51234),
            "completed PDF port forward must register in PORTS even without prior detection"
        );
        let written = std::fs::read_to_string(&log).expect("relay log updated after forward");
        assert!(
            written.contains("open\t")
                && written.contains("https://127.0.0.1:51234/docs/spec.pdf?download=1#page=3"),
            "forwarded PDF link must preserve scheme, path, query and fragment, got {written:?}"
        );

        // A second PDF link to the same port reuses the tunnel recorded above
        // (no manual PORTS upsert) and immediately opens the rewritten URL.
        let before_len = written.len();
        app.follow_pdf_link(crate::pdf::LinkTarget::Url(String::from(
            "https://localhost:8443/other?v=2#top",
        )));
        let written = std::fs::read_to_string(&log).expect("relay log updated on reuse");
        let appended = &written[before_len..];
        assert!(
            !appended.contains("forward\t"),
            "already-forwarded port must reuse existing tunnel, got {appended:?}"
        );
        assert!(
            appended.contains("open\t")
                && appended.contains("https://127.0.0.1:51234/other?v=2#top"),
            "reused tunnel must open rewritten destination URL, got {appended:?}"
        );
        // An IPv6 loopback PDF link on the SAME port number carries `[::1]`
        // and stays distinct from the IPv4 tunnel on port 8443.
        let before_v6_len = written.len();
        app.follow_pdf_link(crate::pdf::LinkTarget::Url(String::from(
            "http://[::1]:8443/v6docs?k=1#top",
        )));
        let written = std::fs::read_to_string(&log).expect("relay log updated for ipv6");
        let appended_v6 = &written[before_v6_len..];
        let v6_req = app
            .pending_remote_pulls
            .iter()
            .find(|p| {
                matches!(p.kind, RemotePullKind::Forward { remote_port: 8443 }) && p.remote_ipv6
            })
            .expect("IPv6 loopback PDF link should queue its own [::1] forward")
            .request_id
            .clone();
        assert!(
            appended_v6.contains(&format!("forward\t{v6_req}\t8443\t0\t[::1]\n")),
            "IPv6 forward request must name remote [::1], got {appended_v6:?}"
        );
        let v6_dir = inbox.join(&v6_req);
        std::fs::create_dir_all(&v6_dir).unwrap();
        std::fs::write(v6_dir.join(".ok"), "51235").unwrap();
        assert!(app.drain_remote_pulls());
        assert_eq!(app.ports.forwarded_local_port_for(8443, false), Some(51234));
        assert_eq!(app.ports.forwarded_local_port_for(8443, true), Some(51235));
        let written = std::fs::read_to_string(&log).expect("relay log updated after ipv6 open");
        assert!(
            written.contains("open\t") && written.contains("http://127.0.0.1:51235/v6docs?k=1#top"),
            "completed IPv6 forward must open rewritten URL on its local port, got {written:?}"
        );

        // Stopping the IPv6 row via `x` leaves the IPv4 tunnel intact; pressing
        // `f` or Enter on the stopped IPv6 row restarts it as IPv6 (`[::1]`),
        // and dismissing the stopped IPv6 row via `x` removes only the IPv6 row.
        app.ports.select_index(1);
        assert!(app.ports.selected().is_some_and(|e| e.remote_ipv6));
        let before_stop_len = written.len();
        app.ports_stop_selected();
        let written = std::fs::read_to_string(&log).expect("relay log updated after ipv6 stop");
        assert!(
            written[before_stop_len..].contains("\t51235\t8443\t[::1]\n"),
            "stopping selected IPv6 row must send [::1] unforward, got {:?}",
            &written[before_stop_len..]
        );
        assert_eq!(
            app.ports.forwarded_local_port_for(8443, false),
            Some(51234),
            "stopping IPv6 row must keep IPv4 tunnel intact"
        );
        assert_eq!(app.ports.forwarded_local_port_for(8443, true), None);

        // Restarting the stopped IPv6 row via `f` preserves `[::1]`.
        let before_restart_len = written.len();
        app.pending_remote_pulls.clear();
        app.ports_forward_selected();
        let written = std::fs::read_to_string(&log).expect("relay log updated after ipv6 restart");
        assert!(
            written[before_restart_len..].contains("\t8443\t0\t[::1]\n"),
            "restarting stopped IPv6 row via `f` must forward [::1], got {:?}",
            &written[before_restart_len..]
        );
        assert!(
            app.pending_remote_pulls.iter().any(|p| matches!(
                p.kind,
                RemotePullKind::Forward { remote_port: 8443 }
            ) && p.remote_ipv6),
            "restarted IPv6 forward pull must carry remote_ipv6=true"
        );

        // Restarting the stopped IPv6 row via Enter (`ports_open_selected`)
        // also preserves `[::1]`.
        let before_open_len = written.len();
        app.pending_remote_pulls.clear();
        app.ports_open_selected();
        let written = std::fs::read_to_string(&log).expect("relay log updated after ipv6 open");
        assert!(
            written[before_open_len..].contains("\t8443\t1\t[::1]\n"),
            "restarting stopped IPv6 row via Enter must forward [::1], got {:?}",
            &written[before_open_len..]
        );

        // Dismissing the unforwarded IPv6 row via `x` removes only the IPv6 row
        // and keeps the live IPv4 tunnel on the same port untouched.
        app.ports_stop_selected();
        assert_eq!(app.ports.len(), 1);
        assert_eq!(
            app.ports.forwarded_local_port_for(8443, false),
            Some(51234),
            "dismissing IPv6 row must leave IPv4 tunnel on same port intact"
        );
        assert_eq!(app.ports.forwarded_local_port_for(8443, true), None);
    });
}

/// What a pane was sent, without bracketed-paste markers. Whether the pane's
/// shell has switched bracketed paste on when the reply lands depends on how
/// far its startup got, so the markers come and go between runs; which pane
/// got the text, and the text itself, are what the test below checks.
fn without_paste_brackets(bytes: Vec<u8>) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut rest = bytes.as_slice();
    while let Some((&first, tail)) = rest.split_first() {
        if rest.starts_with(b"\x1b[200~") || rest.starts_with(b"\x1b[201~") {
            rest = &rest[6..];
        } else {
            out.push(first);
            rest = tail;
        }
    }
    out
}

/// #2967: local terminal paste reads `clipboard_reader` (falling back to
/// `last_copy()`), while relay terminal paste requests the user's local
/// clipboard through the relay, delivers replies (single-line and confirmed
/// multiline) only to the requesting pane, and cancels if that pane closed.
#[test]
fn relay_terminal_paste_routes_clipboard_to_requesting_pane() {
    let _guard = relay_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let workspace = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let mut app = App::new(workspace.path().to_path_buf()).unwrap();
    app.focus_pane(Pane::Terminal);
    app.multiline_paste_warning = crate::prefs::MultilinePasteWarning::Always;

    // Local session reads through `clipboard_reader`, falling back to `last_copy()`.
    app.clipboard_reader = || Some(String::from("local-one\nlocal-two"));
    app.paste_clipboard_into_terminal();
    assert_eq!(
        app.pending_terminal_paste.take().as_deref(),
        Some(b"local-one\nlocal-two".as_slice())
    );

    crate::clipboard::remember_copy("copied-a\ncopied-b");
    app.clipboard_reader = || None;
    app.paste_clipboard_into_terminal();
    assert_eq!(
        app.pending_terminal_paste.take().as_deref(),
        Some(b"copied-a\ncopied-b".as_slice())
    );

    let stage_reply = |inbox: &std::path::Path, req_id: &str, payload: &[u8]| {
        let dir = inbox.join(req_id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("clipboard.txt"), payload).unwrap();
        std::fs::write(dir.join(".ok"), b"").unwrap();
    };

    app.split_terminal().unwrap();
    app.active_terminal = 0;
    app.clipboard_reader = || Some(String::from("stale-remote-one\nstale-remote-two"));
    with_relay_home(home.path(), || {
        // Without opting into a relay session, a local App stays local.
        app.paste_clipboard_into_terminal();
        assert_eq!(
            app.pending_terminal_paste.take().as_deref(),
            Some(b"stale-remote-one\nstale-remote-two".as_slice())
        );

        app.session.relay_key = Some(String::from("testrelay"));
        let log = app.relay_log_path().expect("relay log path derivable");
        let inbox = app.relay_inbox_path().expect("relay inbox path derivable");

        // 1. Single-line relay paste requested in pane 0 while switched to pane 1.
        app.active_terminal = 0;
        let pane0_uid = app.terminals[0].uid();
        app.paste_clipboard_into_terminal();
        assert!(app.pending_terminal_paste.is_none());
        assert!(app.pending_remote_pulls.iter().any(|p| matches!(
            p.kind,
            RemotePullKind::Clipboard { terminal_uid } if terminal_uid == Some(pane0_uid)
        )));
        let written = std::fs::read_to_string(&log).expect("relay log written");
        assert!(written.contains("clipboard\t"), "got {written:?}");
        let req_id = app.pending_remote_pulls.last().unwrap().request_id.clone();
        app.active_terminal = 1;
        stage_reply(&inbox, &req_id, b"hello-pane-0");
        assert!(app.drain_remote_pulls());
        assert_eq!(
            without_paste_brackets(app.terminals[0].written_bytes_for_test()),
            b"hello-pane-0"
        );
        assert!(app.terminals[1].written_bytes_for_test().is_empty());

        // 2. Multi-line relay paste confirmed after switching to pane 1 still targets pane 0.
        app.active_terminal = 0;
        app.paste_clipboard_into_terminal();
        let req_id = app.pending_remote_pulls.last().unwrap().request_id.clone();
        app.active_terminal = 1;
        stage_reply(&inbox, &req_id, b"line-one\nline-two");
        assert!(app.drain_remote_pulls());
        assert_eq!(
            app.pending_terminal_paste.as_deref(),
            Some(b"line-one\nline-two".as_slice())
        );
        app.confirm_pending_terminal_paste(false);
        assert_eq!(
            without_paste_brackets(app.terminals[0].written_bytes_for_test()),
            b"hello-pane-0line-one\nline-two"
        );
        assert!(app.terminals[1].written_bytes_for_test().is_empty());

        // 3. Closing pane 0 before reply arrives cancels the paste.
        app.active_terminal = 0;
        app.paste_clipboard_into_terminal();
        let req_id = app.pending_remote_pulls.last().unwrap().request_id.clone();
        app.terminals.retain(|t| t.uid() != pane0_uid);
        app.active_terminal = 0; // remaining pane is old pane 1
        stage_reply(&inbox, &req_id, b"must-not-paste");
        assert!(app.drain_remote_pulls());
        assert!(app.terminals[0].written_bytes_for_test().is_empty());
        assert!(
            app.status.contains("requesting terminal closed"),
            "got {:?}",
            app.status
        );
    });
}

/// #2062: local/remote session origin, relay key, persistence and update-check
/// environment variables must be read once through `HostSession::from_env` in
/// `src/app/remote_sessions.rs`, never scattered across feature files.
#[test]
fn session_origin_env_vars_are_read_only_in_host_session() {
    let app_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/app");
    let mut violations = Vec::new();

    fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let p = entry.path();
            if p.is_dir() {
                if p.file_name().is_some_and(|n| n == "tests") {
                    continue;
                }
                walk(&p, out);
            } else if p.extension().is_some_and(|e| e == "rs") {
                out.push(p);
            }
        }
    }

    let mut files = Vec::new();
    walk(&app_dir, &mut files);
    files.sort();
    assert!(!files.is_empty());

    let env_keys = [
        "CROFT_RELAY_KEY",
        "CROFT_SESSION_PERSISTENT",
        "CROFT_REMOTE_AUTOUPDATE",
        "CROFT_NO_UPDATE_CHECK",
        "SSH_CONNECTION",
        "SSH_TTY",
        "SSH_CLIENT",
    ];
    for file in files {
        if file.ends_with("src/app/remote_sessions.rs") {
            continue;
        }
        let text = std::fs::read_to_string(&file).unwrap();
        for (idx, line) in text.lines().enumerate() {
            let trimmed = line.trim_start();
            if trimmed.starts_with("//") {
                continue;
            }
            let calls_env =
                trimmed.contains("env::var") && env_keys.iter().any(|k| trimmed.contains(k));
            let calls_remote_fn =
                trimmed.contains("running_over_ssh") || trimmed.contains("is_remote_session");
            if calls_env || calls_remote_fn {
                violations.push(format!("{}:{}: {}", file.display(), idx + 1, trimmed));
            }
        }
    }
    assert!(
        violations.is_empty(),
        "session-origin env reads must live in HostSession (src/app/remote_sessions.rs):\n{}",
        violations.join("\n")
    );
}

/// #2062: every web-URL opener in `src/app/` must go through
/// `App::open_web_url` in `src/app/remote_sessions.rs` rather than calling
/// `open_url(...)` directly and drifting on scheme or remote-session checks.
#[test]
fn web_links_route_through_one_opener() {
    let app_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/app");
    let mut violations = Vec::new();

    fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let p = entry.path();
            if p.is_dir() {
                if p.file_name().is_some_and(|n| n == "tests") {
                    continue;
                }
                walk(&p, out);
            } else if p.extension().is_some_and(|e| e == "rs") {
                out.push(p);
            }
        }
    }

    let mut files = Vec::new();
    walk(&app_dir, &mut files);
    files.sort();
    for file in files {
        // Allowed outside remote_sessions.rs: the local media-file player
        // (commands.rs) and the planned port opener (bottom_panel.rs).
        if file.ends_with("src/app/commands.rs") || file.ends_with("src/app/bottom_panel.rs") {
            continue;
        }
        let in_remote_sessions = file.ends_with("src/app/remote_sessions.rs");
        let text = std::fs::read_to_string(&file).unwrap();
        let mut current_fn = String::new();
        for (idx, line) in text.lines().enumerate() {
            let trimmed = line.trim_start();
            if let Some(rest) = trimmed
                .find("fn ")
                .map(|pos| &trimmed[pos + 3..])
                .filter(|_| !trimmed.starts_with("//"))
            {
                let name: String = rest
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .collect();
                if !name.is_empty() {
                    current_fn = name;
                }
            }
            if trimmed.starts_with("//") || trimmed.starts_with("fn open_url(") {
                continue;
            }
            if trimmed.contains("open_url(") && !trimmed.contains(".open_url(") {
                // Inside remote_sessions.rs only the unified opener itself and
                // the local port-toast button may call `open_url`.
                if in_remote_sessions
                    && matches!(
                        current_fn.as_str(),
                        "open_web_url" | "handle_port_toast_click"
                    )
                {
                    continue;
                }
                violations.push(format!(
                    "{}:{} (in fn {}): {}",
                    file.display(),
                    idx + 1,
                    current_fn,
                    trimmed
                ));
            }
        }
    }
    assert!(
        violations.is_empty(),
        "web URL opens must go through App::open_web_url in src/app/remote_sessions.rs:\n{}",
        violations.join("\n")
    );
}

/// #2965, #2966: PDF, terminal, document, SSH-doc, and user web-link openers
/// all reject non-web schemes and control characters, refuse cleanly on plain
/// SSH sessions without a relay, and route through the relay (prompt, trusted
/// open, or loopback forward) when active.
#[test]
fn web_link_openers_validate_schemes_and_route_consistently() {
    let _guard = relay_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    // Non-web schemes and control chars refused via PDF links and try_open_url_for_user.
    for hostile in [
        "file:///etc/hosts",
        "vscode://file/etc/passwd",
        "javascript:alert(1)",
        "mailto:a@b.c",
    ] {
        app.follow_pdf_link(crate::pdf::LinkTarget::Url(String::from(hostile)));
        assert!(
            app.status.starts_with("Refused to open non-web link:"),
            "{hostile} must be refused, got {:?}",
            app.status
        );
    }
    for malformed in [
        "https://example.com\nopen\tevil",
        "https://exa\u{0}mple.com",
    ] {
        app.follow_pdf_link(crate::pdf::LinkTarget::Url(String::from(malformed)));
        assert!(
            app.status.starts_with("Refused to open malformed link:"),
            "{malformed:?} must be refused, got {:?}",
            app.status
        );
    }
    assert!(!app.try_open_url_for_user("javascript:alert(1)"));
    assert_eq!(
        app.status,
        "Refused to open non-web link: javascript:alert(1)"
    );
    assert!(!app.try_open_url_for_user("https://example.com/\nboom"));
    assert!(
        app.status.starts_with("Refused to open malformed link:"),
        "got {:?}",
        app.status
    );

    // Valid web URL stays inert locally and trims surrounding whitespace.
    assert!(app.try_open_url_for_user("  https://example.com/docs  "));
    assert_eq!(app.status, "Open https://example.com/docs");

    // Plain remote session (no relay) refuses across all four link paths.
    app.session.is_remote = true;
    app.open_detected_url("https://example.com/term");
    assert!(app.status.contains("Running remotely"), "{:?}", app.status);
    app.open_ssh_learn_more();
    assert!(app.status.contains("Running remotely"), "{:?}", app.status);
    app.open_document_link("https://example.com/doc");
    assert!(app.status.contains("Running remotely"), "{:?}", app.status);
    assert!(!app.try_open_url_for_user("https://example.com/release"));
    assert!(app.status.contains("Running remotely"), "{:?}", app.status);

    // Relay active: local App stays inert; untrusted remote prompts across all
    // four paths; trusted remote logs open, preserves label, and forwards loopback.
    with_relay_home(home.path(), || {
        let mut local_app = App::new(tmp.path().to_path_buf()).unwrap();
        assert!(local_app.try_open_url_for_user("https://example.com/local"));
        assert_eq!(local_app.status, "Open https://example.com/local");
        assert!(local_app.pending_local_open.is_none());

        app.trust_local_browser = false;
        app.pending_local_open = None;
        app.open_detected_url("https://example.com/term");
        assert_eq!(
            app.pending_local_open.as_deref(),
            Some("https://example.com/term")
        );

        app.pending_local_open = None;
        app.open_ssh_learn_more();
        assert_eq!(
            app.pending_local_open.as_deref(),
            Some("https://man.openbsd.org/ssh_config")
        );

        app.pending_local_open = None;
        app.open_document_link("https://example.com/doc");
        assert_eq!(
            app.pending_local_open.as_deref(),
            Some("https://example.com/doc")
        );

        app.pending_local_open = None;
        assert!(app.try_open_url_for_user("https://example.com/release"));
        assert_eq!(
            app.pending_local_open.as_deref(),
            Some("https://example.com/release")
        );

        app.session.relay_key = Some(String::from("web-opener-test"));
        app.trust_local_browser = true;
        let log_path = app.relay_log_path().unwrap();

        assert!(!app.try_open_url_for_user("file:///etc/passwd"));
        assert_eq!(
            app.status,
            "Refused to open non-web link: file:///etc/passwd"
        );

        app.pending_remote_pulls.clear();
        app.open_ssh_learn_more();
        assert_eq!(app.status, "Opening ssh_config(5) on your local Mac");
        assert!(app.pending_remote_pulls.iter().any(|p| {
            p.kind == RemotePullKind::Open && p.src_display == "https://man.openbsd.org/ssh_config"
        }));
        let relay_log = std::fs::read_to_string(&log_path).unwrap();
        assert!(
            relay_log.contains("open\t")
                && relay_log.contains("https://man.openbsd.org/ssh_config"),
            "relay log should record the open request, got {relay_log:?}"
        );

        app.pending_remote_pulls.clear();
        assert!(app.try_open_url_for_user("http://127.0.0.1:4321/app"));
        assert!(
            app.pending_remote_pulls
                .iter()
                .any(|p| matches!(p.kind, RemotePullKind::Forward { remote_port: 4321 })),
            "loopback URL should forward port 4321 via relay"
        );
    });
}

/// Cross-platform parity check (#2062): a persistent, relay-backed remote
/// session and a local session must render cell-for-cell identical frames
/// across core views (welcome, workbench with code open, command palette,
/// quick open, settings editor), while a non-persistent remote session MUST
/// visibly diverge by drawing its persistence warning in the status bar.
#[test]
fn local_and_remote_render_byte_identical_frames_across_core_views() {
    struct PlainHostGuard;
    impl PlainHostGuard {
        fn enter() -> Self {
            crate::iterm2_inline::PLAIN_HOST_FRAMES.with(|f| f.set(true));
            Self
        }
    }
    impl Drop for PlainHostGuard {
        fn drop(&mut self) {
            crate::iterm2_inline::PLAIN_HOST_FRAMES.with(|f| f.set(false));
        }
    }

    fn make_app(root: &std::path::Path, session: HostSession) -> App {
        let mut app = App::new(root.to_path_buf()).unwrap();
        app.color_depth = crate::color_depth::ColorDepth::TrueColor;
        app.underline_colors = true;
        app.inline_protocol = crate::iterm2_inline::InlineImageProtocol::None;
        app.sixel_supported = false;
        app.cell_pixel = None;
        app.osk_auto = false;
        app.status = String::from("Ready");
        app.bottom_panel_tab = BottomPanelTab::Problems;
        app.persistence_warning = remote_persistence_status(session.is_remote, session.persistent);
        app.terminal_restore_respawns = session.is_remote;
        app.session = session;
        app.welcome
            .set_test_notes(vec![crate::release_notes::ReleaseNote {
                kind: crate::release_notes::NoteKind::Feature,
                summary: "Local and remote share one renderer",
            }]);
        app
    }

    fn draw_buf(app: &mut App, width: u16, height: u16) -> ratatui::buffer::Buffer {
        for _ in 0..8 {
            let started = std::time::Instant::now();
            let backend = ratatui::backend::TestBackend::new(width, height);
            let mut terminal = ratatui::Terminal::new(backend).unwrap();
            app.cursor_blink.poke();
            terminal.draw(|f| app.render_for_terminal(f)).unwrap();
            if started.elapsed() < super::cursor_blink::HALF && app.cursor_visible_phase() {
                return terminal.backend().buffer().clone();
            }
        }
        panic!("frame did not draw inside the visible blink half-period");
    }

    fn remote_persistent() -> HostSession {
        HostSession {
            is_remote: true,
            relay_key: Some(String::from("parity-relay")),
            persistent: true,
            remote_autoupdate: true,
            no_update_check: false,
        }
    }

    fn pair(root: &std::path::Path) -> (App, App) {
        (
            make_app(root, HostSession::default()),
            make_app(root, remote_persistent()),
        )
    }

    let _plain = PlainHostGuard::enter();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("parity");
    std::fs::create_dir_all(root.join("src")).unwrap();
    let main_rs = root.join("src/main.rs");
    std::fs::write(&main_rs, "fn main() {\n    println!(\"hello\");\n}\n").unwrap();
    std::fs::write(root.join("README.md"), "# parity\n").unwrap();

    // 1. Welcome page
    {
        let (mut local, mut remote) = pair(&root);
        assert_eq!(
            draw_buf(&mut local, 120, 40),
            draw_buf(&mut remote, 120, 40),
            "welcome frame must match between local and persistent remote"
        );
    }

    // 2. Workbench with file open
    {
        let (mut local, mut remote) = pair(&root);
        assert!(local.open_file_at_launch(&main_rs));
        assert!(remote.open_file_at_launch(&main_rs));
        assert_eq!(
            draw_buf(&mut local, 120, 40),
            draw_buf(&mut remote, 120, 40),
            "workbench frame must match between local and persistent remote"
        );
    }

    // 3. Command palette with query
    {
        let (mut local, mut remote) = pair(&root);
        assert!(local.open_file_at_launch(&main_rs));
        assert!(remote.open_file_at_launch(&main_rs));
        for app in [&mut local, &mut remote] {
            app.open_command_palette();
            for ch in "toggle side".chars() {
                app.handle_key(key(KeyCode::Char(ch), KeyModifiers::NONE))
                    .unwrap();
            }
        }
        assert_eq!(
            draw_buf(&mut local, 120, 40),
            draw_buf(&mut remote, 120, 40),
            "command palette frame must match between local and persistent remote"
        );
    }

    // 4. Quick Open with indexed query
    {
        let (mut local, mut remote) = pair(&root);
        for app in [&mut local, &mut remote] {
            crate::test_budget::await_spawned(
                std::time::Duration::from_millis(500),
                "the Go to File index to be built",
                || {
                    app.poll_file_finder_index();
                    app.file_finder_index.is_some()
                },
            );
            app.run_command(crate::widgets::command_palette::Command::QuickOpen);
            for ch in "main".chars() {
                app.handle_key(key(KeyCode::Char(ch), KeyModifiers::NONE))
                    .unwrap();
            }
        }
        assert_eq!(
            draw_buf(&mut local, 120, 40),
            draw_buf(&mut remote, 120, 40),
            "quick-open frame must match between local and persistent remote"
        );
    }

    // 5. Settings Editor
    {
        let (mut local, mut remote) = pair(&root);
        local.run_command(crate::widgets::command_palette::Command::OpenSettingsEditor);
        remote.run_command(crate::widgets::command_palette::Command::OpenSettingsEditor);
        assert_eq!(
            draw_buf(&mut local, 120, 40),
            draw_buf(&mut remote, 120, 40),
            "settings editor frame must match between local and persistent remote"
        );
    }

    // 6. Negative check: non-persistent remote MUST visibly diverge in status bar.
    {
        let (mut local, mut remote) = pair(&root);
        assert!(local.open_file_at_launch(&main_rs));
        assert!(remote.open_file_at_launch(&main_rs));
        remote.session.persistent = false;
        remote.persistence_warning =
            remote_persistence_status(remote.session.is_remote, remote.session.persistent);
        let local_buf = draw_buf(&mut local, 120, 40);
        let remote_buf = draw_buf(&mut remote, 120, 40);
        assert_ne!(
            remote_buf, local_buf,
            "non-persistent remote session must visibly differ from local workbench"
        );
        let status_row: String = (0..120).map(|x| remote_buf[(x, 39)].symbol()).collect();
        assert!(
            status_row.contains("Persistence off: install dtach"),
            "status bar should show persistence warning, got {status_row:?}"
        );
    }
}

/// Contract test for every intentional behavioral difference between local and
/// remote sessions (#2062). Any drift from this explicit list is a bug.
#[test]
fn intentional_remote_session_differences_follow_one_contract() {
    use crate::widgets::ports::PortOrigin;

    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("note.txt");
    std::fs::write(&file, "hello\n").unwrap();

    // 1. Persistence warning is only raised for non-persistent remote sessions.
    assert_eq!(remote_persistence_status(false, false), None);
    assert_eq!(remote_persistence_status(false, true), None);
    assert_eq!(remote_persistence_status(true, true), None);
    assert_eq!(
        remote_persistence_status(true, false),
        Some("Persistence off: install dtach")
    );

    // 2. Drop to Local: refused locally, sets drop_to_local + quit remotely.
    let mut local = App::new(tmp.path().to_path_buf()).unwrap();
    local.session = HostSession::default();
    local.drop_to_local_if_remote();
    assert!(!local.drop_to_local);
    assert!(!local.quit);
    assert_eq!(
        local.status,
        "Drop to Local: this croft is not a remote session"
    );

    let mut remote = App::new(tmp.path().to_path_buf()).unwrap();
    remote.session = HostSession {
        is_remote: true,
        relay_key: Some(String::from("contract-relay")),
        persistent: true,
        remote_autoupdate: true,
        no_update_check: false,
    };
    remote.drop_to_local_if_remote();
    assert!(remote.drop_to_local);
    assert!(remote.quit);

    // 3. New Window: refused on remote sessions (no local window server).
    remote.drop_to_local = false;
    remote.quit = false;
    assert!(remote.open_file_at_launch(&file));
    assert!(!remote.open_tab_in_new_window(0));
    assert_eq!(remote.status, "New Window: not available over SSH");

    // 4. PORTS origin: Local vs Remote(host).
    assert_eq!(local.port_origin(), PortOrigin::Local);
    assert!(matches!(remote.port_origin(), PortOrigin::Remote(_)));

    // 5. macOS Finder reveal menu item is shown locally and hidden remotely.
    #[cfg(target_os = "macos")]
    {
        assert!(local.open_file_at_launch(&file));
        let local_items = build_tab_context_menu_items(
            0,
            local.editor.tab_count(),
            false,
            Some(&file),
            !local.session.is_remote && cfg!(target_os = "macos"),
            false,
            true,
        );
        let remote_items = build_tab_context_menu_items(
            0,
            remote.editor.tab_count(),
            false,
            Some(&file),
            !remote.session.is_remote && cfg!(target_os = "macos"),
            false,
            true,
        );
        let has_finder = |items: &[MenuEntry]| {
            items.iter().any(
                |entry| matches!(entry, MenuEntry::Item { label, .. } if label.contains("Finder")),
            )
        };
        assert!(has_finder(&local_items), "local macOS menu includes Finder");
        assert!(!has_finder(&remote_items), "remote macOS menu omits Finder");
    }

    // 6. Remote media-open and update-check refusals read `app.session` directly.
    let media = tmp.path().join("clip.md");
    std::fs::write(&media, "# clip\n").unwrap();
    remote.editor.open_pinned(&media).unwrap();
    remote.toggle_markdown_preview();
    remote.editor.markdown_preview.as_mut().unwrap().media = true;
    remote.run_command(crate::widgets::command_palette::Command::MediaOpenExternal);
    assert!(
        remote.status.contains("Running remotely: copy"),
        "MediaOpenExternal should read app.session.is_remote, got {:?}",
        remote.status
    );
    remote.update_croft();
    assert!(
        remote
            .status
            .contains("updated by the croft that launched it"),
        "update_croft should read app.session.remote_autoupdate, got {:?}",
        remote.status
    );
    assert!(remote.manual_update_check.is_none());
    remote.session.remote_autoupdate = false;
    remote.session.no_update_check = true;
    remote.update_croft();
    assert!(
        remote.status.contains("CROFT_NO_UPDATE_CHECK"),
        "update_croft should read app.session.no_update_check, got {:?}",
        remote.status
    );
    assert!(remote.manual_update_check.is_none());
}

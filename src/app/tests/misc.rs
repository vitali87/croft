//! Tests that fit no other file in this directory. Prefer a topical file
//! when one fits.

use super::*;

#[test]
fn offload_drop_runs_the_destructor_off_the_calling_thread() {
    // Regression for the UI freeze: dropping a notify FSEvents watcher runs
    // FsEventWatcher::stop(), which busy-spins on thread::yield_now() until
    // its CFRunLoop thread parks. On a MustScanSubDirs rescan that spin never
    // ends, so dropping on the UI thread (change_workspace_root -> rebind,
    // or disable) freezes the app and pins a core. offload_drop must run the
    // destructor on another thread so the caller never blocks on stop().
    use std::sync::mpsc;
    use std::time::Duration;

    struct DropSignal(mpsc::Sender<std::thread::ThreadId>);
    impl Drop for DropSignal {
        fn drop(&mut self) {
            let _ = self.0.send(std::thread::current().id());
        }
    }

    let (tx, rx) = mpsc::channel();
    let caller = std::thread::current().id();
    super::fs_watch::offload_drop(DropSignal(tx));
    let dropped_on = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("destructor must run within the timeout");
    assert_ne!(
        dropped_on, caller,
        "watcher destructor must run off the calling (UI) thread, not block it"
    );
}

/// Pure geometry, colour interpolation, modifier/key predicate, and index-shift
/// helpers (`rect_contains`, `fallback_popup_rect`, `lerp_rgb`, `cmd_active`,
/// `is_delete_node_key`, and `index_after_removals`).
#[test]
fn geometry_predicate_and_index_helpers() {
    let r = Rect {
        x: 5,
        y: 5,
        width: 10,
        height: 10,
    };
    for (label, rect, x, y, want) in [
        ("top-left inside", r, 5, 5, true),
        ("bottom-right inside", r, 14, 14, true),
        ("left of rect", r, 4, 5, false),
        ("past right edge", r, 15, 5, false),
        ("past bottom edge", r, 5, 15, false),
        (
            "zero-sized rect is empty",
            Rect::new(0, 0, 0, 0),
            0,
            0,
            false,
        ),
    ] {
        assert_eq!(rect_contains(rect, x, y), want, "{label}");
    }

    // Zero-sized frames (host window mid-collapse) get no fallback popup;
    // a real frame keeps the fallback popup strictly inside it.
    for (label, frame, pct) in [
        ("0x0 frame", Rect::new(0, 0, 0, 0), 100),
        ("0-height frame", Rect::new(0, 0, 80, 0), 110),
    ] {
        let popup = fallback_popup_rect(frame, pct);
        assert_eq!(popup.area(), 0, "{label}: {popup:?}");
    }
    let popup = fallback_popup_rect(Rect::new(2, 3, 30, 8), 110);
    assert!(
        popup.x >= 2 && popup.y >= 3 && popup.right() <= 32 && popup.bottom() <= 11,
        "a real frame keeps the popup inside it: {popup:?}"
    );

    let a = (10u8, 20, 30);
    let b = (100u8, 200, 250);
    assert_eq!(lerp_rgb(a, b, 0.0), a);
    assert_eq!(lerp_rgb(a, b, 1.0), b);
    let mid = lerp_rgb(a, b, 0.5);
    assert!(mid.0 > a.0 && mid.0 < b.0);

    assert!(!is_delete_node_key(key(
        KeyCode::Char('d'),
        KeyModifiers::CONTROL
    )));
    // Super is the command modifier on every platform, Termux or not.
    assert!(cmd_active(KeyModifiers::SUPER, false));
    assert!(cmd_active(KeyModifiers::SUPER, true));

    // Stopped member index shifts past lower removals only, and disappears if removed itself.
    let index_cases: &[(&str, usize, &[usize], Option<usize>)] = &[
        ("no removals", 2, &[], Some(2)),
        ("one lower removal", 2, &[0], Some(1)),
        ("two lower removals", 3, &[0, 1], Some(1)),
        ("removals above do not move it", 1, &[2, 3], Some(1)),
        ("it ended itself", 2, &[0, 2], None),
    ];
    for &(label, idx, removed, want) in index_cases {
        assert_eq!(index_after_removals(idx, removed), want, "{label}");
    }
}

/// Terminal title building, OSC-0 title sequence escaping (including control
/// byte stripping), and iTerm2 session background reset escape sequence.
#[test]
fn terminal_title_and_session_escape_sequences() {
    let title_cases: &[(&str, &str, &[u8])] = &[
        ("basic ASCII", "croft", b"\x1b]0;croft\x07"),
        ("empty title", "", b"\x1b]0;\x07"),
        (
            "unicode passthrough",
            "croft  README.md",
            "\x1b]0;croft  README.md\x07".as_bytes(),
        ),
        ("strips BEL", "evil\x07file", b"\x1b]0;evilfile\x07"),
        ("strips ESC", "evil\x1bfile", b"\x1b]0;evilfile\x07"),
        ("strips newline", "evil\nfile", b"\x1b]0;evilfile\x07"),
    ];
    for &(label, input, want) in title_cases {
        assert_eq!(set_title_seq(input), want, "{label}");
    }

    assert_eq!(
        build_title(std::path::Path::new("/Users/somebody/projects/croft")),
        "croft  croft"
    );
    assert_eq!(build_title(std::path::Path::new("/")), "croft  /");

    // On exit we must revert iTerm2's session bg so the user's shell
    // doesn't keep croft's forced bg colour.
    assert_eq!(
        crate::host_colors::reset_session_bg_seq(),
        "\x1b]1337;SetColors=bg=default\x07"
    );
}

/// Status bar workspace cap formatting and cell-width elision, high-contrast
/// dim-tone preservation (#1548), and zero-allocation workspace-relative path
/// shortening (#2062).
#[test]
fn status_bar_workspace_cap_tones_and_relative_paths() {
    let theme = crate::theme::Theme::default();
    let spans = workspace_cap_spans(theme, "proj");
    let text: String = spans.iter().map(|s| s.content.as_ref()).collect();
    assert_eq!(text, " <> proj \u{e0b4}");
    let bracket = spans.iter().find(|s| s.content == "<>").unwrap();
    assert_eq!(bracket.style.fg, Some(BRAND_ORANGE));
    assert_eq!(bracket.style.bg, Some(theme.selection()));
    let cap = spans.iter().find(|s| s.content == PILL_CAP_R).unwrap();
    assert_eq!(cap.style.fg, Some(theme.selection()));

    // Long ASCII name elides to WORKSPACE_CAP_MAX characters with ellipsis.
    let long = "a-workspace-folder-name-far-too-long-for-the-bar";
    let long_text: String = workspace_cap_spans(theme, long)
        .iter()
        .map(|s| s.content.as_ref())
        .collect();
    let long_name = long_text
        .trim()
        .trim_start_matches("<> ")
        .trim_end_matches('\u{e0b4}');
    assert_eq!(
        long_name.trim().chars().count(),
        WORKSPACE_CAP_MAX,
        "{long_text}"
    );
    assert!(long_name.trim().ends_with('\u{2026}'), "{long_text}");

    // Double-width chars elide by painted cell width rather than char count.
    let wide = "\u{9879}".repeat(30);
    let wide_spans = workspace_cap_spans(theme, &wide);
    let wide_name = wide_spans
        .iter()
        .find(|s| s.content.contains('\u{9879}'))
        .map(|s| s.content.trim().to_string())
        .unwrap();
    assert!(wide_name.ends_with('\u{2026}'), "{wide_name}");
    assert!(
        status_cells(&wide_name) as usize <= WORKSPACE_CAP_MAX,
        "{wide_name}"
    );

    // #1548: high-contrast themes keep status bar dim tone at full muted strength.
    let hc: Vec<_> = crate::theme::Theme::all()
        .iter()
        .filter(|t| t.high_contrast())
        .collect();
    assert!(!hc.is_empty(), "the bundled themes include high contrast");
    for hc_theme in hc {
        let tones = StatusTones::new(*hc_theme, status_bar_bg(*hc_theme));
        assert_eq!(tones.dim, tones.muted, "{}", hc_theme.label());
    }

    // Workspace-relative shortening and zero-allocation borrowing (#2062).
    let root = std::path::Path::new("/home/me/proj");
    for (label, input, want) in [
        (
            "single workspace path",
            "Saved /home/me/proj/src/main.rs",
            "Saved src/main.rs",
        ),
        (
            "quoted and repeated workspace paths",
            "Moved '/home/me/proj/a.rs' to /home/me/proj/b/a.rs",
            "Moved 'a.rs' to b/a.rs",
        ),
        (
            "root alone unchanged",
            "Opened /home/me/proj",
            "Opened /home/me/proj",
        ),
        (
            "sibling folder unchanged",
            "Saved /home/me/proj2/x.rs",
            "Saved /home/me/proj2/x.rs",
        ),
        (
            "nested prefix unchanged",
            "Saved /mnt/home/me/proj/x.rs",
            "Saved /mnt/home/me/proj/x.rs",
        ),
    ] {
        assert_eq!(workspace_relative(input, root), want, "{label}");
    }
    let (borrowed, made) = crate::alloc_count::allocations_in(|| workspace_relative("Ready", root));
    assert_eq!(borrowed, "Ready");
    assert_eq!(
        made, 0,
        "workspace_relative should not allocate when root is absent, made {made}"
    );
}

#[test]
fn no_stale_tcode_pill_literal_in_source() {
    let src = app_source();
    assert!(
        !src.contains("\" tcode \""),
        "stale ` tcode ` pill literal still present in the app's source"
    );
}

/// Open `path` for writing as a hanging script and hold it open for `hold`,
/// so starting it fails with "Text file busy" until then.
fn busy_script(path: &std::path::Path, hold: std::time::Duration) -> std::thread::JoinHandle<()> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt;
    let mut writer = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o755)
        .open(path)
        .unwrap();
    writer.write_all(b"#!/bin/sh\nsleep 30\n").unwrap();
    writer.flush().unwrap();
    std::thread::spawn(move || {
        std::thread::sleep(hold);
        drop(writer);
    })
}

/// The `gh` client enforces its timeout on hanging commands (including closed
/// stdout, #2062) and counts "Text file busy" wait time against the same
/// budget (#2422) while returning output cleanly when a command succeeds.
#[test]
fn gh_client_enforces_timeout_on_hanging_and_busy_programs() {
    use std::time::{Duration, Instant};

    let started = Instant::now();
    let dir = std::env::temp_dir();
    let quick = crate::gh::Client::new("sh", &dir, Duration::from_millis(500));
    assert!(matches!(
        quick.run(&["-c", "sleep 30"]),
        Err(crate::gh::Error::NoAnswer(_))
    ));
    assert!(matches!(
        quick.run(&["-c", "exec 1>&-; sleep 30"]),
        Err(crate::gh::Error::NoAnswer(_))
    ));
    assert!(started.elapsed() < Duration::from_secs(10));
    let out = crate::gh::Client::new("sh", &dir, Duration::from_secs(10))
        .run(&["-c", "printf 42"])
        .unwrap();
    assert_eq!(out, b"42");

    // #2422: waiting out ETXTBSY counts against the client's budget.
    let tmp = tempfile::tempdir().unwrap();
    let none: [&str; 0] = [];

    let always_busy = tmp.path().join("always-busy");
    let release = busy_script(&always_busy, Duration::from_secs(2));
    let started = Instant::now();
    assert!(
        crate::gh::Client::new(&always_busy, tmp.path(), Duration::from_millis(50))
            .run(&none)
            .is_err()
    );
    let waited = started.elapsed();
    assert!(
        waited < Duration::from_millis(400),
        "a 50 ms budget waited {waited:?} on a busy program"
    );
    release.join().unwrap();

    let late = tmp.path().join("late");
    let release = busy_script(&late, Duration::from_millis(400));
    let started = Instant::now();
    assert!(
        crate::gh::Client::new(&late, tmp.path(), Duration::from_millis(450))
            .run(&none)
            .is_err()
    );
    let waited = started.elapsed();
    assert!(
        waited < Duration::from_millis(700),
        "a 450 ms budget waited {waited:?} on a program busy for 400 ms"
    );
    release.join().unwrap();
}

/// Runner path and cwd reuse guards: relative block-script directories are
/// resolved against croft's cwd (#1630), and pane cwd reuse distinguishes
/// moved-away shells (including descendants) from platforms that cannot
/// observe cwd (#430).
#[test]
fn runner_block_dir_and_pane_cwd_reuse_guards() {
    let dir = super::absolute_block_dir(PathBuf::from(".cache/croft/blocks"));
    assert!(dir.is_absolute(), "{dir:?}");
    assert_eq!(
        dir,
        std::env::current_dir().unwrap().join(".cache/croft/blocks")
    );
    assert!(super::block_script_dir().is_absolute());

    let root = Path::new("/w/a");
    for (label, observed, can_observe, want) in [
        ("exact match", Some(Path::new("/w/a")), true, true),
        (
            "descendant rejected (#430)",
            Some(Path::new("/w/a/sub")),
            true,
            false,
        ),
        ("sibling rejected", Some(Path::new("/w/b")), true, false),
        ("unreadable when observable stays closed", None, true, false),
        (
            "unreadable when platform cannot observe allows reuse",
            None,
            false,
            true,
        ),
        (
            "different cwd still refused without capability",
            Some(Path::new("/w/a/sub")),
            false,
            false,
        ),
    ] {
        assert_eq!(cwd_matches(observed, root, can_observe), want, "{label}");
    }

    // Label half of the predicate on a live pane.
    let tmp = tempfile::tempdir().unwrap();
    let real_root = tmp.path().canonicalize().unwrap();
    let app = App::new(tmp.path().to_path_buf()).unwrap();
    assert!(!pane_is_idle_at(
        &app.terminals[0],
        "Task: nonexistent",
        &real_root
    ));
}

/// A lock file croft cannot open is not another window (#337): the status
/// names the path and the error, never "another croft". And the refusal is
/// latched by KIND: when the reason changes (the directory appears but a
/// second window now holds the flock) the new reason is announced, and
/// when the lock frees this window hosts.
#[test]
fn an_unopenable_host_lock_is_reported_as_such_and_re_announced_when_the_reason_changes() {
    use std::time::{Duration, Instant};
    let tmp = tempfile::tempdir().unwrap();
    let socket = tmp.path().join("collab.sock");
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
    let lock_dir = tmp.path().join("no-such-dir");
    let lock_path = lock_dir.join("host.lock");
    let mut b = App::new(tmp.path().to_path_buf()).unwrap();
    b.pair.record_path = tmp.path().join("b.pair.json");
    b.pair.socket = socket.clone();
    b.pair.host_lock_path = lock_path.clone();
    b.pair.spawn_override = Some(Box::new(local_test_spawn));
    crate::session::write_pair_record(
        &b.pair.record_path,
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
    b.pair.last_check = None;
    b.maybe_seat_navigator();
    assert!(b.pair.host.is_none(), "cannot host without the lock");
    assert!(
        b.status.contains("cannot open host lock") && b.status.contains("no-such-dir"),
        "an unopenable lock names the path and the error, got: {}",
        b.status
    );
    assert!(
        !b.status.to_lowercase().contains("another croft"),
        "an open failure must never be blamed on another window: {}",
        b.status
    );

    // Same reason next tick: quiet.
    b.status = String::from("Saved src/foo.rs");
    b.pair.last_check = None;
    assert!(
        !b.maybe_seat_navigator(),
        "an unchanged refusal stays quiet"
    );
    assert_eq!(b.status, "Saved src/foo.rs");

    // The directory appears, but another window holds the flock: the
    // reason changed, so it is announced.
    std::fs::create_dir_all(&lock_dir).unwrap();
    let holder = crate::session::try_acquire_pair_host_lock(&lock_path).expect("holder acquires");
    b.pair.last_check = None;
    assert!(
        b.maybe_seat_navigator(),
        "a changed reason dirties the frame"
    );
    assert!(
        b.status.to_lowercase().contains("another croft"),
        "now it IS another window, got: {}",
        b.status
    );

    // The reverse transition: the holder is still there but the lock's
    // directory vanishes, so the refusal is an open failure again - and
    // that change of reason is announced too.
    std::fs::remove_dir_all(&lock_dir).unwrap();
    b.pair.last_check = None;
    assert!(b.maybe_seat_navigator(), "Busy -> Io is a changed reason");
    assert!(
        b.status.contains("cannot open host lock"),
        "the open failure is named again, got: {}",
        b.status
    );
    std::fs::create_dir_all(&lock_dir).unwrap();

    // The holder exits: this window takes over.
    drop(holder);
    b.pair.last_check = None;
    b.maybe_seat_navigator();
    assert!(
        b.pair.host.is_some(),
        "B hosts once the lock frees: {}",
        b.status
    );
    assert!(b.pair.host_lock.is_some());
}

/// Project-check size hint one-shot lifecycle (#256): a run warranting no hint
/// leaves the one-shot unspent, and a later hint arriving in the same tick as
/// a check result survives alongside the result instead of being overwritten.
#[cfg(unix)]
#[test]
fn project_check_size_hint_lifecycle_and_same_tick_result() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    // A run that produces no hint leaves the one-shot unspent.
    app.queue_project_check_result_for_test(tmp.path(), "", "", true);
    app.sync_explorer_panels();
    assert!(
        !app.project_check_hinted_for_test(),
        "a check with no hint must not consume the one-shot"
    );

    // Hint and result in flight before ONE `sync_explorer_panels` drain: the
    // outcome leads, the one-shot hint survives alongside it, and is now spent.
    app.send_project_hint_for_test();
    app.queue_project_check_result_for_test(tmp.path(), "", "", true);
    app.sync_explorer_panels();
    assert!(
        app.status.contains("no problems"),
        "the outcome the user asked for still leads: {:?}",
        app.status
    );
    assert!(
        app.status.contains("too large"),
        "and the one-shot hint survives rather than being overwritten: {:?}",
        app.status
    );
    assert!(
        app.project_check_hinted_for_test(),
        "and NOW the one-shot is spent"
    );
}

/// Every raw-CUP post-draw overlay writer checks the screen bound, and nothing
/// is emittable before the first frame has laid out `last_frame_area` (#513).
#[test]
fn post_draw_overlay_screen_bound_guards() {
    let src = app_source();
    let guards = src.matches("app.overlay_fits_on_screen(").count();
    assert_eq!(
        guards, 5,
        "expected the five payload writers in the post-draw block to be \
         guarded (editor split slots share one call site, plus terminal, \
         markdown, minimap, welcome); the activity-bar writer calls \
         `self.overlay_fits_on_screen` from inside its own method. A \
         change here means a writer was added or removed - guard it."
    );
    assert!(
        src.contains("self.overlay_fits_on_screen(*x, *y, 1, 1)"),
        "the activity-bar writer keeps its own guard, which picks the icons \
         that go in its batch"
    );

    let tmp = tempfile::tempdir().unwrap();
    let app = App::new(tmp.path().to_path_buf()).unwrap();
    assert!(
        !app.overlay_fits_on_screen(0, 0, 1, 1),
        "no frame drawn yet: a 1x1 payload at the origin still has no screen"
    );
}

#[test]
fn an_in_memory_refusal_stops_blocking_once_its_window_has_passed() {
    // The TTL is applied when the policy is asked, not only when the file
    // is loaded: a croft left open past the window offers the host again.
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.remote_offer_refused.clear();
    let pane = app.terminals[0].uid();
    app.remote_offer_refused.insert(
        String::from("db-1"),
        std::time::SystemTime::now()
            - crate::remote::REFUSED_HOST_TTL
            - std::time::Duration::from_secs(60),
    );
    app.consider_ssh_offer(pane, Some(String::from("db-1")));
    assert!(
        app.ssh_offer.is_some(),
        "a refusal older than the TTL no longer suppresses the offer"
    );
}

/// The `croft view` IPC listener stays non-blocking on idle polls and enforces
/// `MAX_REQUEST_BYTES` even when a terminating newline lands inside the chunk
/// that crosses the cap.
#[test]
fn view_ipc_listener_nonblocking_idle_drain_and_request_cap() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let sock = seat_view_listener(&mut app, tmp.path());

    // Asserted on O_NONBLOCK directly so losing non-blocking mode fails fast
    // instead of hanging in `accept`.
    let flags = {
        use std::os::unix::io::AsRawFd;
        let listener = app.view_listener.as_ref().unwrap();
        unsafe { libc::fcntl(listener.as_raw_fd(), libc::F_GETFL) }
    };
    assert!(
        flags != -1 && flags & libc::O_NONBLOCK != 0,
        "the frame loop polls this listener, so it must be non-blocking"
    );
    let started = std::time::Instant::now();
    assert!(!app.drain_view_requests(), "nothing was sent");
    assert!(
        started.elapsed() < std::time::Duration::from_millis(500),
        "the drain blocked for {:?}",
        started.elapsed()
    );

    // Oversized terminated request whose newline lands inside the chunk that
    // crosses `MAX_REQUEST_BYTES` must still be refused by the length cap.
    let sock2 = sock.clone();
    let flood = std::thread::spawn(move || {
        let Ok(mut c) = std::os::unix::net::UnixStream::connect(&sock2) else {
            return;
        };
        let mut line = vec![b'x'; (crate::view_ipc::MAX_REQUEST_BYTES as usize) + 100];
        line.push(b'\n');
        let _ = std::io::Write::write_all(&mut c, &line);
        let _ = std::io::Write::flush(&mut c);
        std::thread::sleep(std::time::Duration::from_millis(300));
    });
    std::thread::sleep(std::time::Duration::from_millis(50));

    let listener = app.view_listener.as_ref().unwrap();
    let stream = accept_when_ready(listener);
    let deadline = std::time::Instant::now()
        + crate::test_budget::spawn_budget(crate::test_budget::tests::VIEW_SERVER_DEADLINE_BASE);
    let (reply, opened) = app.answer_view_client(stream, deadline);
    let _ = flood.join();

    assert!(!opened, "an oversized request names nothing to open");
    match reply {
        crate::view_ipc::ViewReply::Err { message } => assert!(
            message.contains("exceeded the maximum length"),
            "the LENGTH cap must be what refuses this, not an incidental parse \
             failure downstream of accepting it: {message}"
        ),
        other => panic!("an oversized request must not be accepted: {other:?}"),
    }
}

/// #1039: closing a tab opened by `croft edit --wait` (such as a `git rebase -i`
/// plan) returns focus to the terminal pane that launched it, instead of leaving
/// focus in the empty editor area where typing creates an untitled buffer.
#[cfg(unix)]
#[test]
fn closing_edit_wait_tab_returns_focus_to_waiting_terminal_pane() {
    let tmp = tempfile::tempdir().unwrap();
    let plan = tmp.path().join("git-rebase-todo");
    std::fs::write(&plan, "pick 1234567 first\n").unwrap();
    let other = tmp.path().join("plain.txt");
    std::fs::write(&other, "hello\n").unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let pane_uid = app.terminals[0].uid();
    app.show_terminal = false;
    app.focus_pane(Pane::Editor);

    // Non-wait open leaves focus in the editor on close.
    app.editor.open_pinned(&other).unwrap();
    app.close_tab_now(app.editor.active_index());
    assert!(app.focus == Pane::Editor);

    // Opening via `croft edit --wait` records the waiting pane; closing it
    // switches the bottom panel back to Terminal (even if Problems was active)
    // and focuses that terminal pane.
    let reply = app.apply_view_request(&plan);
    assert_eq!(reply, crate::view_ipc::ViewReply::Ok);
    app.record_edit_wait_return_pane(&plan, Some(pane_uid));
    app.set_bottom_panel_tab(BottomPanelTab::Problems);
    app.focus_pane(Pane::Editor);

    app.close_tab_now(app.editor.active_index());
    assert!(app.show_terminal, "waiting terminal should be visible");
    assert_eq!(
        app.bottom_panel_tab,
        BottomPanelTab::Terminal,
        "closing edit --wait tab must switch the bottom panel back to Terminal"
    );
    assert!(
        app.focus == Pane::Terminal,
        "closing edit --wait tab must return focus to the waiting terminal pane"
    );
    assert_eq!(app.terminals[app.active_terminal].uid(), pane_uid);

    // Bulk closes (Close All Editors) must also return focus to the waiting
    // terminal and consume the tracking entry so a later ordinary edit does
    // not jump back to the terminal.
    app.show_terminal = false;
    assert_eq!(
        app.apply_view_request(&plan),
        crate::view_ipc::ViewReply::Ok
    );
    app.record_edit_wait_return_pane(&plan, Some(pane_uid));
    assert!(app.focus == Pane::Editor);
    app.close_all_tabs();
    assert!(app.show_terminal);
    assert!(
        app.focus == Pane::Terminal,
        "Close All Editors must return focus to the waiting terminal pane"
    );
    assert!(
        app.edit_wait_return_pane.is_empty(),
        "Close All Editors must consume the edit --wait tracking entry"
    );
    app.show_terminal = false;
    app.focus_pane(Pane::Editor);
    app.editor.open_pinned(&plan).unwrap();
    app.close_tab_now(app.editor.active_index());
    assert!(
        app.focus == Pane::Editor,
        "ordinary reopen+close after bulk close must not focus the terminal"
    );

    // Bulk-closing two edit --wait files where one waiting pane was already
    // closed must still focus the surviving waiting pane instead of letting
    // the closed pane shadow it.
    let second = tmp.path().join("second-wait.txt");
    std::fs::write(&second, "two\n").unwrap();
    app.show_terminal = false;
    assert_eq!(
        app.apply_view_request(&plan),
        crate::view_ipc::ViewReply::Ok
    );
    app.record_edit_wait_return_pane(&plan, Some(u64::MAX)); // closed pane uid
    assert_eq!(
        app.apply_view_request(&second),
        crate::view_ipc::ViewReply::Ok
    );
    app.record_edit_wait_return_pane(&second, Some(pane_uid)); // live pane uid
    app.focus_pane(Pane::Editor);
    app.close_all_tabs();
    assert!(
        app.focus == Pane::Terminal && app.terminals[app.active_terminal].uid() == pane_uid,
        "surviving waiting pane must still receive focus when another waiting pane is gone"
    );
    assert!(app.edit_wait_return_pane.is_empty());

    // Moving an edit --wait tab via Save As stops matching the original path;
    // when the waiter's probe receives PROBE_CLOSED, the tracking entry is
    // consumed immediately so closing an unrelated tab later cannot jump focus.
    let renamed = tmp.path().join("renamed.txt");
    app.show_terminal = false;
    assert_eq!(
        app.apply_view_request(&plan),
        crate::view_ipc::ViewReply::Ok
    );
    app.record_edit_wait_return_pane(&plan, Some(pane_uid));
    app.save_as(&renamed).unwrap();
    let probe = app.handle_probe_view_request(&plan, Some(pane_uid));
    assert_eq!(
        probe,
        crate::view_ipc::ViewReply::Err {
            message: String::from(crate::view_ipc::PROBE_CLOSED),
        }
    );
    assert!(
        app.edit_wait_return_pane.is_empty(),
        "PROBE_CLOSED must consume the completed tracking entry"
    );
    app.show_terminal = false;
    app.focus_pane(Pane::Editor);
    app.editor.open_pinned(&other).unwrap();
    app.close_tab_now(app.editor.active_index());
    assert!(
        app.focus == Pane::Editor,
        "closing an unrelated tab after Save As + PROBE_CLOSED must not jump to terminal"
    );
}

/// #856 guard: a run-at-cursor asked for while a run is in flight is
/// turned away, and does not take over the first run's pending outcome:
/// the status names the first run when it ends. Turned away with the way
/// to stop the first (#1534), not silently.
#[cfg(unix)]
#[test]
fn a_run_asked_for_mid_run_does_not_take_over_the_first_runs_outcome() {
    let mut s = CodeqlStandIn::new();
    s.will(STAND_IN_PASS, 0);
    s.app.run_named_test(String::from("Find.qlref"));
    assert_eq!(s.app.status, "Running test test/Find::Find.qlref");
    s.app.run_named_test(String::from("Other.qlref"));
    assert_eq!(s.app.status, TEST_RUN_IN_PROGRESS);
    s.finish();
    assert!(
        s.app.status.starts_with("Find.qlref passed ("),
        "{}",
        s.app.status
    );
}

/// #356: a recorded frame is masked like a scrollback dump. The cast is a
/// file made to be shared, so a key on screen is recorded as •••, and a
/// reveal on screen does not reach it.
#[test]
fn a_recorded_frame_masks_secrets_even_while_revealed() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.terminals[0].last_inner = ratatui::layout::Rect {
        x: 1,
        y: 1,
        width: 60,
        height: 10,
    };
    app.terminals[0].resize(60, 10);
    let key = "AKIAIOSFODNN7EXAMPLE";
    app.terminals[0].feed_bytes_for_test(format!("export KEY={key}\r\n").as_bytes());
    app.reveal_redacted_secrets();
    app.run_command(crate::widgets::command_palette::Command::ToggleSessionRecording);
    app.record_active_screen();
    app.run_command(crate::widgets::command_palette::Command::ToggleSessionRecording);
    let path = std::fs::read_dir(app.workspace_root())
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .find(|p| p.extension().is_some_and(|x| x == "cast"))
        .expect("a .cast file was written");
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(!text.contains(key), "the key reached the cast:\n{text}");
    assert!(text.contains("export KEY="), "{text}");
}

/// #694: Developer: Show Memory Usage opens a read-only rendered report in the
/// active theme, lists running language servers (with live RSS on Linux/macOS)
/// even when holding zero diagnostics, and attributes subsystem memory and
/// per-server diagnostics when present.
#[test]
fn show_memory_usage_report_theme_diagnostics_and_running_servers() {
    use crate::lsp::manager::DiagnosticSeverity;
    use crate::widgets::command_palette::Command;

    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let light = crate::theme::Theme::from_id("light");
    assert_ne!(light.accent(), crate::theme::Theme::default().accent());
    app.apply_theme(light);

    let pid = std::process::id();
    app.lsp
        .manager
        .as_ref()
        .expect("LSP manager available")
        .set_running_servers_for_test(vec![(String::from("rust-analyzer"), Some(pid))]);
    app.run_command(Command::DeveloperShowMemoryUsage);
    let md = app
        .editor
        .markdown_preview
        .as_ref()
        .expect("opens rendered");
    let title = (md.lines.iter().flat_map(|l| &l.spans))
        .find(|s| s.content.contains("croft memory usage"))
        .expect("the title is built");
    assert_eq!(
        title.style.fg,
        Some(light.accent()),
        "the title wears the active theme's accent from the first frame"
    );
    let first_text = app.editor.lines.join("\n");
    assert!(
        first_text.contains("## Running language servers (1)"),
        "running server section must count live servers:\n{first_text}"
    );
    assert!(
        first_text.contains(&format!("`rust-analyzer` (pid {pid})")),
        "running server must list name and PID:\n{first_text}"
    );
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        assert!(
            !first_text.contains("Process RSS: unavailable"),
            "Process RSS must be reported on Linux and macOS:\n{first_text}"
        );
        assert!(
            first_text.contains("RSS\n"),
            "live server RSS must be reported on Linux and macOS:\n{first_text}"
        );
    }
    assert!(
        first_text.contains("## Language server diagnostics (0 servers)\n\nNone held."),
        "zero diagnostics stays distinct from zero running servers:\n{first_text}"
    );

    // Close the first report, populate diagnostics, and reopen to verify
    // subsystem sections, scrolling to diagnostics, and read-only preview input.
    app.close_tab_now(app.editor.active_index());
    let mut by_server = std::collections::HashMap::new();
    by_server.insert(
        String::from("ruff"),
        vec![
            diag(0, 1, DiagnosticSeverity::Warning),
            diag(2, 3, DiagnosticSeverity::Error),
        ],
    );
    app.lsp
        .diagnostics
        .insert(tmp.path().join("a.py"), by_server);
    app.run_command(Command::DeveloperShowMemoryUsage);
    assert_eq!(app.editor.path.as_deref(), Some(Path::new("Memory Usage")));
    let text = app.editor.lines.join("\n");
    for section in ["Terminal panes", "Undo history", "OUTPUT channels"] {
        assert!(text.contains(section), "{text}");
    }
    assert!(text.contains("`ruff`: 2 diagnostics in 1 files"), "{text}");
    assert!(
        app.editor.markdown_preview.is_some(),
        "the report opens rendered"
    );
    draw(&mut app, 120, 40);
    app.handle_key(key(KeyCode::End, KeyModifiers::NONE))
        .unwrap();
    draw(&mut app, 120, 40);
    let shown: String = app
        .editor
        .markdown_preview
        .as_ref()
        .unwrap()
        .rows
        .iter()
        .map(|r| r.concat())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(shown.contains("ruff: 2 diagnostics in 1 files"), "{shown}");
    type_keys(&mut app, "zz");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    app.handle_key(key(KeyCode::Backspace, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(
        app.editor.lines.join("\n"),
        text,
        "typing leaves the report alone"
    );
    assert!(!app.editor.dirty, "nothing was edited");
}

/// Background panic handling (#2077, #2609, #2616): only UI-thread panics end
/// croft; background crashes report once, recovered tasks do not ask for a
/// restart, stacked unrecovered+recovered crashes keep restart advice and name
/// every thread, and tasks that claim their own crash keep the status line.
#[test]
fn background_panic_notices_recovery_stacking_claiming_and_ui_thread_guard() {
    let _slot = crash_slot_lock();
    let ui = std::thread::current().id();
    assert!(
        panic_ends_croft(ui, ui),
        "a crash on the screen's thread ends croft"
    );
    std::thread::Builder::new()
        .name(String::from("git-status"))
        .spawn(move || {
            let me = std::thread::current();
            assert!(
                !panic_ends_croft(me.id(), ui),
                "a background thread's crash does not"
            );
            note_background_panic(me.name().unwrap(), false);
        })
        .unwrap()
        .join()
        .unwrap();

    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    assert!(app.poll_background_panic(), "the crash is shown");
    assert!(
        app.status.contains("(git-status)") && app.status.contains("restart croft"),
        "{}",
        app.status
    );
    assert!(!app.poll_background_panic(), "and shown once");

    // #2609: a recovered task says croft carried on and never asks to restart.
    note_background_panic("check-project", true);
    assert!(app.poll_background_panic(), "the recovered crash is shown");
    assert!(
        app.status.contains("(check-project)")
            && app.status.contains("croft carried on")
            && !app.status.contains("restart")
            && app.status.contains("~/.cache/croft/panic.log"),
        "{}",
        app.status
    );

    // #2616: stacked crashes keep every thread name; any unrecovered wins.
    note_background_panic("pane-reader", false);
    note_background_panic("check-project", true);
    assert!(app.poll_background_panic());
    assert!(
        app.status.contains("(pane-reader, check-project)") && app.status.contains("restart croft"),
        "{}",
        app.status
    );

    // #2616: claiming a task's panic leaves its own status message intact.
    note_background_panic(crate::voice::THREAD, true);
    claim_background_panic(crate::voice::THREAD);
    app.status = String::from("the task's own message");
    assert!(!app.poll_background_panic(), "nothing left to say");
    assert_eq!(app.status, "the task's own message");
}

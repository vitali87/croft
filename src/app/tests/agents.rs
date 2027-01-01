//! Agent lanes, approvals, agent hooks, MCP, inline AI completion and the
//! resident pair navigator.

use super::*;
use crate::inline_complete::Ghost;

/// MCP tool trust gate (#624) and output delivery: an unchanged tool
/// fingerprint passes, a changed definition is refused with recovery
/// instructions, and a successful MCP outcome opens a scratch tab named after
/// the command and tells the user where it went.
#[test]
fn mcp_scratch_tab_delivery_and_tool_trust_gate() {
    let tmp = tempfile::tempdir().unwrap();
    assert_eq!(mcp_tool_trust(tmp.path(), "ext.go", "go", "fp1"), Ok(()));
    assert_eq!(mcp_tool_trust(tmp.path(), "ext.go", "go", "fp1"), Ok(()));
    let err = mcp_tool_trust(tmp.path(), "ext.go", "go", "fp2").unwrap_err();
    assert!(err.starts_with("refusing to run: the 'go' tool"), "{err}");
    assert!(err.contains("toggle the extension off and on"), "{err}");

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    tx.send(crate::mcp::McpOutcome {
        title: String::from("Web: Fetch URL as Markdown"),
        body: Ok(String::from("# Example Domain\n\nbody text")),
    })
    .unwrap();
    app.mcp_rx = Some(rx);
    assert!(app.poll_mcp(), "a delivered outcome must request a redraw");
    let active_path = app
        .editor
        .path
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    assert!(
        active_path.contains("Web: Fetch URL as Markdown"),
        "fetched markdown must be active tab; got {active_path:?}"
    );
    assert!(
        app.status.to_lowercase().contains("tab"),
        "status must say output opened in a tab; got: {}",
        app.status
    );
}

/// `diff_worktree_lane` refuses rather than diffing the wrong thing — naming
/// separate reasons for the primary folder, an unrecorded root, and a baseless
/// lane — sets `base..lane` when a base exists, and switching SCM roots drops
/// the revspec so it never leaks into another repository (#348).
#[test]
fn diffing_a_lane_refuses_without_base_and_drops_on_root_switch() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    // Primary folder is not a lane.
    app.diff_worktree_lane();
    assert_eq!(app.graph_revspec, None);
    assert!(app.status.contains("not a lane"), "{}", app.status);

    // Non-primary root with no recorded lane pane.
    let lane_dir = tmp.path().join("lane");
    std::fs::create_dir_all(&lane_dir).unwrap();
    app.active_scm_root = lane_dir.clone();
    app.diff_worktree_lane();
    assert_eq!(app.graph_revspec, None);
    assert!(app.status.contains("No lane is open"), "{}", app.status);

    // Lane without a recorded base branch.
    app.lane_panes.insert(
        1,
        crate::terminal_session::LaneRecord {
            path: lane_dir.to_string_lossy().into_owned(),
            branch: String::from("agent/fix"),
            agent: None,
            base: None,
            launch_owed: false,
        },
    );
    app.diff_worktree_lane();
    assert_eq!(app.graph_revspec, None);
    assert!(app.status.contains("no base branch"), "{}", app.status);

    // Positive control: lane with recorded base sets base..lane.
    app.lane_panes.insert(
        1,
        crate::terminal_session::LaneRecord {
            path: lane_dir.to_string_lossy().into_owned(),
            branch: String::from("agent/fix"),
            agent: None,
            base: Some(String::from("main")),
            launch_owed: false,
        },
    );
    app.diff_worktree_lane();
    assert_eq!(app.graph_revspec, Some(String::from("main..agent/fix")));

    // Switching SCM roots drops the lane diff revspec.
    let other = tmp.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    app.seed_active_scm(other);
    assert_eq!(
        app.graph_revspec, None,
        "a lane diff must not follow the user into another repository"
    );
}

/// Pure collab participant helpers: action IDs round-trip and reject invalid
/// forms, participant rows format role and non-zero size, and navigator
/// carets wear `NAVIGATOR_ACCENT` by site id while humans keep the palette.
#[test]
fn collab_participant_actions_rows_and_caret_colors() {
    for (raw, want) in [
        ("grant:3", Some((ParticipantVerb::Grant, 3))),
        ("revoke:0", Some((ParticipantVerb::Revoke, 0))),
        ("kick:12", Some((ParticipantVerb::Kick, 12))),
        ("deny:5", Some((ParticipantVerb::Deny, 5))),
        ("grant:", None),
        ("promote:1", None),
        ("grant", None),
    ] {
        assert_eq!(parse_participant_action(raw), want, "input={raw:?}");
    }

    let writer = crate::session_host::Participant {
        id: 7,
        name: String::from("vitali@mac"),
        cols: 120,
        rows: 40,
        control: true,
        version: String::new(),
    };
    let row = participant_row(&writer);
    assert_eq!(row.id, "7");
    assert!(row.label.contains("vitali@mac"));
    assert!(row.label.contains("120\u{d7}40"));
    assert!(row.label.contains("write"));

    let guest = crate::session_host::Participant {
        id: 8,
        name: String::from("guest@box"),
        cols: 0,
        rows: 0,
        control: false,
        version: String::new(),
    };
    let row = participant_row(&guest);
    assert!(row.label.contains("read-only"));
    assert!(!row.label.contains("0\u{d7}0"));

    assert_eq!(
        collab_caret_color(&[3, 7], 3),
        crate::widgets::editor::NAVIGATOR_ACCENT
    );
    assert_eq!(collab_caret_color(&[3, 7], 5), participant_color(5));
    assert_eq!(collab_caret_color(&[], 3), participant_color(3));
}

/// The resident navigator: an enabled pair record seats the pilot within a
/// throttled tick, a plain-launch croft self-appoints the collab OWNER seat
/// (nobody else would answer the pilot's snapshot requests), and a disabled
/// record unseats it without clearing a same-named human's caret.
#[test]
fn navigator_record_seats_the_pilot_and_self_appoints_owner() {
    use std::time::{Duration, Instant};
    if !crate::lsp::manager::is_on_path("python3") {
        eprintln!("SKIPPED: python3 not on PATH");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("f.txt"), "l0\nl1\nl2").unwrap();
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
    let script = tmp.path().join("fake_claude.py");
    std::fs::write(&script, crate::pair::FAKE_CLAUDE).unwrap();
    let log = tmp.path().join("stdin.log");

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.pair.record_path = tmp.path().join("x.pair.json");
    app.pair.socket = socket.clone();
    app.pair.host_lock_path = tmp.path().join("x.pair-host.lock");
    let (script2, log2, socket2) = (script.clone(), log.clone(), socket.clone());
    app.pair.spawn_override = Some(Box::new(move |cfg| {
        let mut cmd = std::process::Command::new("python3");
        cmd.arg(&script2).arg(&log2).arg("notes");
        crate::pair_host::PairHost::spawn_cmd(&socket2, &cfg.name, cfg.task.as_deref(), cmd)
    }));

    assert!(!app.maybe_seat_navigator());
    assert!(app.pair.host.is_none());

    crate::session::write_pair_record(
        &app.pair.record_path,
        &crate::session::PairRecord {
            model: None,
            name: "navigator".into(),
            enabled: true,
            task: None,
            provider: None,
            base_url: None,
            context: None,
            tuning: Default::default(),
        },
    )
    .unwrap();
    assert!(app.collab.config.is_none(), "plain launch precondition");
    app.pair.last_check = None;
    assert!(app.maybe_seat_navigator());
    assert!(app.pair.host.is_some(), "pilot must seat");
    assert_eq!(
        app.collab.config,
        Some((socket.clone(), crate::collab::CollabRole::Owner)),
        "plain launch self-appoints the owner seat"
    );
    assert!(
        app.status.to_lowercase().contains("seated"),
        "got: {}",
        app.status
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while app.collab.session.is_none() {
        assert!(Instant::now() < deadline, "owner seat never connected");
        app.poll_collab();
        std::thread::sleep(Duration::from_millis(5));
    }

    app.pair
        .host
        .as_ref()
        .unwrap()
        .send_ask_turn("f.txt", (1, 1), "", "look here", "l0\nl1\nl2")
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let pilot_sites = loop {
        app.poll_collab();
        let sites = app.pair.host.as_ref().unwrap().caret_sites();
        if sites.iter().any(|s| app.collab.carets.contains_key(s)) {
            break sites;
        }
        assert!(
            Instant::now() < deadline,
            "the pilot's parked caret never reached the app"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    app.collab.carets.insert(
        9999,
        CollabCaret {
            file: "f.txt".into(),
            row: 0,
            col: 0,
            name: "navigator".into(),
            last_moved: Instant::now(),
        },
    );

    crate::session::write_pair_record(
        &app.pair.record_path,
        &crate::session::PairRecord {
            model: None,
            name: "navigator".into(),
            enabled: false,
            task: None,
            provider: None,
            base_url: None,
            context: None,
            tuning: Default::default(),
        },
    )
    .unwrap();
    app.pair.last_check = None;
    assert!(app.maybe_seat_navigator());
    assert!(app.pair.host.is_none(), "pilot must unseat");
    assert!(
        !pilot_sites
            .iter()
            .any(|s| app.collab.carets.contains_key(s)),
        "unseated navigator's caret must not linger"
    );
    assert!(
        app.collab.carets.contains_key(&9999),
        "a human named like the navigator keeps their caret"
    );
}

/// Navigator local-provider mapping and toggle round-trip: a record with
/// `--provider ollama` reaches the seat config as `Provider::Local` with its
/// endpoint and model, and toggling the navigator off and back on preserves
/// provider, base_url, model, and seat name.
#[test]
fn navigator_local_provider_mapping_and_toggle_preservation() {
    type SeenConfig = Option<(crate::pair::Provider, Option<String>)>;

    let tmp = tempfile::tempdir().unwrap();
    let socket = tmp.path().join("collab.sock");
    let seen: std::rc::Rc<std::cell::RefCell<SeenConfig>> =
        std::rc::Rc::new(std::cell::RefCell::new(None));
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.pair.record_path = tmp.path().join("pair.json");
    app.pair.socket = socket.clone();
    app.pair.host_lock_path = tmp.path().join("pair-host.lock");
    app.collab.config = Some((socket, crate::collab::CollabRole::Owner));
    let seen2 = seen.clone();
    app.pair.spawn_override = Some(Box::new(move |cfg| {
        *seen2.borrow_mut() = Some((cfg.provider.clone(), cfg.model.clone()));
        anyhow::bail!("captured the config; no seat needed")
    }));
    crate::session::write_pair_record(
        &app.pair.record_path,
        &crate::session::PairRecord {
            model: Some(String::from("qwen3-coder:30b")),
            name: String::from("navigator"),
            enabled: true,
            task: None,
            provider: Some(String::from("ollama")),
            base_url: Some(String::from("http://localhost:11500")),
            context: None,
            tuning: Default::default(),
        },
    )
    .unwrap();
    app.pair.last_check = None;
    assert!(app.maybe_seat_navigator());
    assert_eq!(
        *seen.borrow(),
        Some((
            crate::pair::Provider::Local {
                base_url: "http://localhost:11500".into(),
                context: None,
            },
            Some(String::from("qwen3-coder:30b")),
        )),
        "recorded provider and model must reach the seat config"
    );

    // Off/on toggle preserves the local provider, endpoint, model, and name.
    app.toggle_navigator();
    let mid = crate::session::read_pair_record(&app.pair.record_path).unwrap();
    assert!(!mid.enabled);
    assert_eq!(mid.name, "navigator");
    assert_eq!(mid.provider.as_deref(), Some("ollama"));
    assert_eq!(mid.base_url.as_deref(), Some("http://localhost:11500"));
    assert_eq!(mid.model.as_deref(), Some("qwen3-coder:30b"));

    app.toggle_navigator();
    let r = crate::session::read_pair_record(&app.pair.record_path).unwrap();
    assert!(r.enabled);
    assert_eq!(r.name, "navigator");
    assert_eq!(r.provider.as_deref(), Some("ollama"));
    assert_eq!(r.base_url.as_deref(), Some("http://localhost:11500"));
    assert_eq!(r.model.as_deref(), Some("qwen3-coder:30b"));
}

/// Navigator death latch, same-mtime record rewrite re-arm, and mid-turn
/// counter cleanup (#2878): a failed seat latches down without respawn storms,
/// deactivation or a same-mtime record rewrite re-arms seating, and both
/// unseating and switching workspaces mid-turn reset the turn note counters.
#[test]
fn downed_navigator_latches_rearms_on_reactivation_or_rewrite_and_clears_turn_counters() {
    use std::time::{Duration, Instant};
    let tmp = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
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

    let seats = std::rc::Rc::new(std::cell::Cell::new(0usize));
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.pair.record_path = tmp.path().join("x.pair.json");
    app.pair.socket = socket.clone();
    app.pair.host_lock_path = tmp.path().join("x.host.lock");
    // Skip relay/lock bootstrap during the death-latch checks so a parallel
    // test's fork cannot transiently report Busy on the lock file.
    app.collab.config = Some((socket, crate::collab::CollabRole::Owner));
    let seats2 = seats.clone();
    app.pair.spawn_override = Some(Box::new(move |_cfg| {
        seats2.set(seats2.get() + 1);
        anyhow::bail!("scripted seat failure");
    }));

    let write_record = |a: &mut App, enabled: bool| {
        crate::session::write_pair_record(
            &a.pair.record_path,
            &crate::session::PairRecord {
                model: None,
                name: "nav".into(),
                enabled,
                task: None,
                provider: None,
                base_url: None,
                context: None,
                tuning: Default::default(),
            },
        )
        .unwrap();
        a.pair.last_check = None;
    };

    // First failed seat latches down; repeated ticks do not respawn.
    write_record(&mut app, true);
    app.maybe_seat_navigator();
    assert_eq!(seats.get(), 1);
    assert!(app.pair.navigator_down);
    for _ in 0..5 {
        app.pair.last_check = None;
        app.maybe_seat_navigator();
    }
    assert_eq!(seats.get(), 1, "latched navigator must not respawn");

    // Deactivating clears the latch; re-enabling retries once and latches again.
    write_record(&mut app, false);
    app.maybe_seat_navigator();
    assert!(!app.pair.navigator_down);
    write_record(&mut app, true);
    app.maybe_seat_navigator();
    assert_eq!(seats.get(), 2);
    assert!(app.pair.navigator_down);

    // Rewriting the record (even with mtime pinned to the old timestamp) re-arms
    // seating via content bytes and seats cleanly.
    let old_mtime = std::fs::metadata(&app.pair.record_path)
        .unwrap()
        .modified()
        .unwrap();
    write_record(&mut app, true);
    let f = std::fs::File::options()
        .write(true)
        .open(&app.pair.record_path)
        .unwrap();
    f.set_modified(old_mtime).unwrap();
    app.collab.config = None;
    app.pair.spawn_override = Some(Box::new(local_test_spawn));
    let seat_with_poll = |app: &mut App| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            app.pair.last_check = None;
            app.maybe_seat_navigator();
            if app.pair.host.is_some() || Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(app.pair.host.is_some(), "must seat: {}", app.status);
    };
    seat_with_poll(&mut app);

    // Unseating mid-turn resets all turn note counters.
    app.pair.notes_this_turn = 3;
    app.pair.last_noted_file = Some(String::from("a.rs"));
    app.pair.noted_files.insert(String::from("a.rs"));
    write_record(&mut app, false);
    app.maybe_seat_navigator();
    assert!(app.pair.host.is_none());
    assert_eq!(app.pair.notes_this_turn, 0);
    assert!(app.pair.last_noted_file.is_none());
    assert!(app.pair.noted_files.is_empty());

    // Re-seat and switch workspaces mid-turn: tears down the seat and resets counters (#2878).
    write_record(&mut app, true);
    seat_with_poll(&mut app);
    app.pair.notes_this_turn = 3;
    app.pair.last_noted_file = Some(String::from("a.rs"));
    app.pair.noted_files.insert(String::from("a.rs"));
    app.change_workspace_root(other.path().to_path_buf());
    app.settle_workspace_load();
    assert!(app.pair.host.is_none());
    assert_eq!(app.pair.notes_this_turn, 0);
    assert!(app.pair.last_noted_file.is_none());
    assert!(app.pair.noted_files.is_empty());
}

/// Only one croft self-appoints the navigator owner per workspace (#2879): a
/// second plain croft is refused the single-host lock, announces the refusal
/// once per workspace without clobbering later status messages, and announces
/// again after switching into another workspace hosted by a different window.
#[test]
fn only_one_croft_self_appoints_the_navigator_owner_and_reroot_reannounces_refusal() {
    use std::time::{Duration, Instant};
    let cache = tempfile::tempdir().unwrap();
    let _cache = crate::paths::CacheDirForThisTestThread::set(cache.path());
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(crate::session::sessions_dir()).unwrap();

    let socket = first.path().join("collab.sock");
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
    for root in [first.path(), second.path()] {
        crate::session::write_pair_record(&crate::session::pair_record_path(root), &record)
            .unwrap();
    }

    // Croft A grabs the single-host lock and hosts for `first`.
    let mut a = App::new(first.path().to_path_buf()).unwrap();
    a.pair.socket = socket.clone();
    a.pair.spawn_override = Some(Box::new(local_test_spawn));
    a.pair.last_check = None;
    a.maybe_seat_navigator();
    assert!(a.pair.host.is_some(), "A must host: {}", a.status);
    assert!(a.pair.host_lock.is_some(), "A must hold the host lock");

    // Croft B on the same workspace is refused without spawning.
    let mut b = App::new(first.path().to_path_buf()).unwrap();
    b.pair.socket = socket;
    b.pair.spawn_override = Some(Box::new(|_| panic!("a second croft must never host")));
    b.pair.last_check = None;
    b.maybe_seat_navigator();
    assert!(b.pair.host.is_none());
    assert!(b.pair.host_lock.is_none());
    assert!(
        b.status.contains("another croft window"),
        "B must announce refusal: {}",
        b.status
    );

    // Refusal is announced once per workspace, not every tick.
    b.status = String::from("Saved src/foo.rs");
    b.pair.last_check = None;
    let redraw = b.maybe_seat_navigator();
    assert!(!redraw, "unchanged refusal must not dirty a frame");
    assert_eq!(b.status, "Saved src/foo.rs");

    // Switching to another workspace whose navigator another window hosts
    // clears the old refusal latch and announces again (#2879).
    let _second_host = crate::session::try_acquire_pair_host_lock(
        &crate::session::pair_host_lock_path(second.path()),
    )
    .unwrap();
    b.change_workspace_root(second.path().to_path_buf());
    b.settle_workspace_load();
    b.status = String::from("Saved src/foo.rs");
    b.pair.last_check = None;
    b.maybe_seat_navigator();
    assert!(b.pair.host.is_none());
    assert!(
        b.status.contains("another croft window"),
        "second workspace's refusal must be announced too: {}",
        b.status
    );
}

#[test]
fn new_navigator_conversation_uses_the_effective_local_address_and_respects_the_owner() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.pair.record_path = tmp.path().join("test.pair.json");
    app.pair.host_lock_path = tmp.path().join("host.lock");
    let record = crate::session::PairRecord {
        name: "reset".into(),
        provider: Some("ollama".into()),
        base_url: None,
        enabled: true,
        model: Some("test".into()),
        task: None,
        context: None,
        tuning: Default::default(),
    };
    crate::session::write_pair_record(&app.pair.record_path, &record).unwrap();
    let local = crate::pair::history_path(&app.tree.root, &record.name, "http://localhost:11434");
    let other = crate::pair::history_path(&app.tree.root, &record.name, "http://localhost:11435");
    std::fs::create_dir_all(local.parent().unwrap()).unwrap();
    let previous = br#"[{"role":"user","content":"previous"}]"#;
    for path in [&local, &other] {
        std::fs::write(path, previous).unwrap();
    }
    #[cfg(unix)]
    {
        let _owner = crate::session::try_acquire_pair_host_lock(&app.pair.host_lock_path).unwrap();
        app.new_navigator_conversation();
        assert_eq!(std::fs::read(&local).unwrap(), previous);
        assert!(app.status.contains("hosting"), "{}", app.status);
    }
    app.pair.thinking = String::from("previous turn");
    app.show_navigator_thinking();
    app.new_navigator_conversation();
    assert!(app.thinking_popup.is_none() && app.pair.thinking.is_empty());
    assert_eq!(std::fs::read(&local).unwrap(), b"[]", "{}", app.status);
    assert_eq!(std::fs::read(&other).unwrap(), previous);
    std::fs::remove_file(local).unwrap();
    std::fs::remove_file(other).unwrap();
}

/// #2062, #2891: after a workspace switch the navigator's state is a fresh one
/// for the new root (every `PairState` field checked exhaustively), open
/// comment-box focus is cleared, and dropping the window's hosted session ends
/// any active AI stream so its badge cannot linger.
#[test]
fn a_workspace_switch_leaves_the_navigator_fresh_for_the_new_root() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let locks = tempfile::tempdir().unwrap();
    let mut app = App::new(a.path().to_path_buf()).unwrap();
    assert_eq!(
        app.pair.record_path,
        crate::session::pair_record_path(a.path())
    );
    app.pair.last_check = Some(std::time::Instant::now());
    app.pair
        .navigator_notes
        .insert("a.rs".into(), vec![(1, 0, "n".into())]);
    app.pair.commentary_buf.push_str("prose so far");
    app.pair.turn_origin = Some(("a.rs".into(), 3));
    app.pair.notes_this_turn = 2;
    app.pair.last_noted_file = Some("a.rs".into());
    app.pair.noted_files.insert("a.rs".into());
    app.pair.host_lock =
        Some(crate::session::try_acquire_pair_host_lock(&locks.path().join("a.lock")).unwrap());
    app.pair.navigator_down = true;
    app.pair.last_record_raw = Some(b"{}".to_vec());
    app.pair.lock_denied = Some(crate::app::agents_collab::PairLockDenial::Busy);
    app.editor.comment_focus = Some(crate::widgets::editor::CommentFocus {
        id: 1,
        reply: String::new(),
        cursor: 0,
    });
    app.collab.stream = Some(crate::app::CollabStreamInfo {
        file: String::from("a.rs"),
        name: String::from("nav"),
        site: 2,
        undo_group: 77,
    });
    let proactive = !app.pair.proactive_navigator_enabled;
    app.pair.proactive_navigator_enabled = proactive;
    let scanned = a.path().join("a.rs");
    app.pair.proactive_scanned.insert(scanned.clone(), 7);
    app.pair.spawn_override = Some(Box::new(local_test_spawn));

    app.change_workspace_root(b.path().to_path_buf());
    app.settle_workspace_load();

    let crate::app::agents_collab::PairState {
        host,
        seated_for: _,
        models_rx,
        models_source: _,
        model_endpoints: _,
        record_path,
        socket,
        host_lock_path,
        last_check,
        navigator_notes,
        commentary_buf,
        turn_origin,
        reply_note,
        notes_this_turn,
        last_noted_file,
        noted_files,
        host_lock,
        navigator_down,
        last_record_raw,
        inline_recheck,
        lock_denied,
        proactive_navigator_enabled,
        proactive_scanned,
        spawn_override,
        thinking: _,
        visuals: _,
    } = &app.pair;
    assert!(host.is_none());
    assert!(models_rx.is_none());
    assert_eq!(*record_path, crate::session::pair_record_path(b.path()));
    assert_eq!(*socket, crate::session::collab_socket_path(b.path()));
    assert_eq!(
        *host_lock_path,
        crate::session::pair_host_lock_path(b.path())
    );
    assert!(last_check.is_none());
    assert!(navigator_notes.is_empty());
    assert!(commentary_buf.is_empty());
    assert!(turn_origin.is_none());
    assert!(reply_note.is_none());
    assert_eq!(*notes_this_turn, 0);
    assert!(last_noted_file.is_none());
    assert!(noted_files.is_empty());
    assert!(host_lock.is_none());
    assert!(!navigator_down);
    assert!(last_record_raw.is_none());
    assert!(
        *inline_recheck,
        "inline suggestions resolve against the new root's record"
    );
    assert!(lock_denied.is_none());
    assert_eq!(*proactive_navigator_enabled, proactive);
    assert_eq!(proactive_scanned.get(&scanned), Some(&7));
    assert!(spawn_override.is_some());
    assert!(app.editor.comment_focus.is_none());
    assert!(
        app.collab.session.is_none() && app.collab.config.is_none() && app.collab.stream.is_none(),
        "dropping the hosted session ends its collab config and active stream"
    );
}

/// The ask box: Cmd+K Q opens the navigator input scoped to the caret line
/// (or the selection), right-click menus carry the entries, and submitting
/// sends the composed ask turn (instruction, 0-based range, numbered
/// buffer) to the pilot's claude stdin.
#[test]
fn ask_box_opens_from_chord_and_menus_and_sends_the_ask_turn() {
    use crate::widgets::input_prompt::InputPurpose;
    use crossterm::event::{MouseButton, MouseEventKind};
    use std::time::{Duration, Instant};
    if !crate::lsp::manager::is_on_path("python3") {
        eprintln!("SKIPPED: python3 not on PATH");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("f.txt");
    std::fs::write(&file, "a\nb\nc\nd\ne").unwrap();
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
    let script = tmp.path().join("fake_claude.py");
    std::fs::write(&script, crate::pair::FAKE_CLAUDE).unwrap();
    let log = tmp.path().join("stdin.log");

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.open_file_at_launch(&file);
    let mut cmd = std::process::Command::new("python3");
    cmd.arg(&script).arg(&log).arg("notes");
    app.pair.host =
        Some(crate::pair_host::PairHost::spawn_cmd(&socket, "navigator", None, cmd).unwrap());

    app.editor.cursor_row = 2;
    assert!(app.handle_cmd_k_chord(key(KeyCode::Char('q'), KeyModifiers::NONE)));
    {
        let p = app.input_prompt.as_ref().expect("ask box opens");
        assert!(matches!(
            &p.purpose,
            InputPurpose::AskNavigator { range: (2, 2), .. }
        ));
        assert!(p.title.contains("line 3"), "title: {}", p.title);
    }
    app.handle_input_prompt_key(key(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.input_prompt.is_none());

    app.editor.selection = Some(crate::widgets::editor::EditorSelection {
        anchor: (1, 0),
        head: (3, 1),
    });
    assert!(app.handle_cmd_k_chord(key(KeyCode::Char('q'), KeyModifiers::NONE)));
    assert!(matches!(
        &app.input_prompt.as_ref().unwrap().purpose,
        InputPurpose::AskNavigator { range: (1, 3), .. }
    ));
    for c in "tighten this".chars() {
        app.handle_input_prompt_key(key(KeyCode::Char(c), KeyModifiers::NONE));
    }
    app.handle_input_prompt_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.input_prompt.is_none(), "submit closes the box");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let sent = std::fs::read_to_string(&log).unwrap_or_default();
        if sent.contains("tighten this") && sent.contains("lines 1-3") && sent.contains("2|c") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "composed ask never reached claude; log: {sent}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    draw(&mut app, 100, 30);
    let gutter_col = app.editor.last_inner.x;
    let row = app.editor.last_inner.y + 1;
    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Right),
        gutter_col,
        row,
    ));
    let labels = menu_labels(&app.context_menu.as_ref().unwrap().items);
    assert!(labels.contains(&"Ask Navigator"), "gutter menu: {labels:?}");
    app.context_menu = None;
    app.editor.selection = Some(crate::widgets::editor::EditorSelection {
        anchor: (0, 0),
        head: (2, 1),
    });
    let text_x = app.editor.last_inner.x + app.editor.last_gutter_width + 2;
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Right), text_x, row));
    let labels = menu_labels(&app.context_menu.as_ref().unwrap().items);
    assert!(
        labels.contains(&"Ask Navigator About Selection"),
        "body menu: {labels:?}"
    );
}

/// The proactive trigger: after the navigator's first look at a file, a
/// newly COMPLETED construct plus a typing pause makes it take a
/// comment-only look on its own. A pause alone never fires, the pref kills
/// the behavior, an open prompt suppresses it, and one buffer state never
/// fires twice.
#[test]
fn a_completed_construct_plus_pause_triggers_a_proactive_look() {
    use std::time::{Duration, Instant};
    if !crate::lsp::manager::is_on_path("python3") {
        eprintln!("SKIPPED: python3 not on PATH");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("f.rs");
    std::fs::write(&file, "fn alpha() {}\n").unwrap();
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
    let script = tmp.path().join("fake_claude.py");
    std::fs::write(&script, crate::pair::FAKE_CLAUDE).unwrap();
    let log = tmp.path().join("stdin.log");

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.open_file_at_launch(&file);
    app.collab.config = Some((socket.clone(), crate::collab::CollabRole::Owner));
    app.collab.last_connect = None;
    let deadline = Instant::now() + Duration::from_secs(5);
    while app.collab.session.is_none() {
        assert!(Instant::now() < deadline, "owner seat never connected");
        app.poll_collab();
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut cmd = std::process::Command::new("python3");
    cmd.arg(&script).arg(&log).arg("notes");
    app.pair.host = Some(crate::pair_host::PairHost::spawn_cmd(&socket, "nav", None, cmd).unwrap());

    app.yield_to_navigator();
    let deadline = Instant::now() + Duration::from_secs(15);
    while app.pair.host.as_ref().unwrap().is_busy() {
        assert!(Instant::now() < deadline, "the first look never finished");
        app.poll_collab();
        app.poll_pair();
        std::thread::sleep(Duration::from_millis(10));
    }

    app.editor.last_edit_at = Some(Instant::now() - Duration::from_secs(3));
    app.editor.edit_seq += 1;
    assert!(!app.tick_proactive_navigator(), "no new construct: no look");

    let beta_row = app.editor.lines.len();
    app.editor.lines.push("fn beta() {}".into());
    app.editor.edit_seq += 1;
    app.editor.last_edit_at = Some(Instant::now() - Duration::from_secs(3));
    app.pair.proactive_navigator_enabled = false;
    assert!(!app.tick_proactive_navigator(), "pref gates the look");

    app.pair.proactive_navigator_enabled = true;
    app.open_ask_navigator((0, 0), String::new());
    assert!(app.input_prompt.is_some());
    assert!(
        !app.tick_proactive_navigator(),
        "open prompt suppresses proactive look"
    );
    app.close_input_prompt();

    assert!(app.tick_proactive_navigator(), "new fn + pause must fire");
    assert_eq!(app.pair.turn_origin, Some((String::from("f.rs"), beta_row)));
    assert!(app.pair.host.as_ref().unwrap().is_busy());
    assert!(!app.tick_proactive_navigator());
}

fn set_stream(owner: &mut App, pilot: &mut crate::collab::CollabSession, active: bool) {
    use std::time::{Duration, Instant};
    pilot.send_stream_state("f.txt", active);
    let deadline = Instant::now() + Duration::from_secs(5);
    while owner.collab.stream.is_some() != active {
        assert!(Instant::now() < deadline, "the stream state never arrived");
        owner.poll_collab();
        std::thread::sleep(Duration::from_millis(5));
    }
}

const ADD: &str = "def add(a, b):\n    return a - b";

/// Navigator stream controls and undo grouping (#1207): `Cmd+K X` and the
/// palette hint when idle, the gutter stop row tracks the pilot's caret (or
/// top visible row, and hides on other files), a cancelled stream's revert
/// leaves nothing to undo, and a multi-fragment completed stream undoes back
/// to the pre-stream buffer in a single step.
#[test]
fn navigator_stream_cancel_stop_row_and_single_step_undo() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut owner, mut pilot) = owner_and_pilot_on(&tmp, ADD);

    // Idle cancel affordances and gutter stop-row tracking.
    assert!(owner.handle_cmd_k_chord(key(KeyCode::Char('x'), KeyModifiers::NONE)));
    assert!(
        owner.status.to_lowercase().contains("no ai stream"),
        "idle chord hints: {}",
        owner.status
    );
    assert_eq!(owner.stream_stop_row(), None);

    owner.collab.stream = Some(CollabStreamInfo {
        file: "f.txt".into(),
        name: "pilot".into(),
        site: 7,
        undo_group: 0,
    });
    assert_eq!(owner.stream_stop_row(), Some(owner.editor.scroll));

    owner.collab.carets.insert(
        7,
        CollabCaret {
            file: "f.txt".into(),
            row: 5,
            col: 2,
            name: "pilot".into(),
            last_moved: std::time::Instant::now(),
        },
    );
    assert_eq!(owner.stream_stop_row(), Some(5));

    owner.collab.stream.as_mut().unwrap().file = "other.txt".into();
    assert_eq!(owner.stream_stop_row(), None);

    // Palette cancel with no connected session also hints idle.
    let saved_session = owner.collab.session.take();
    owner.status.clear();
    owner.run_command(crate::widgets::command_palette::Command::CollabCancelStream);
    assert!(
        owner.status.to_lowercase().contains("no ai stream"),
        "palette cancel hints when disconnected: {}",
        owner.status
    );
    owner.collab.session = saved_session;
    owner.collab.stream = None;
    owner.collab.carets.clear();

    // Cancelled stream reverted to original text leaves no undo step.
    set_stream(&mut owner, &mut pilot, true);
    pilot_writes(
        &mut owner,
        &mut pilot,
        "def add(a, b):\n    \"\"\"Return the sum of a and b.\"\"\"\n    raise TypeError(\"a mus",
    );
    pilot_writes(&mut owner, &mut pilot, ADD);
    set_stream(&mut owner, &mut pilot, false);
    assert_eq!(owner.editor.lines.join("\n"), ADD);
    assert!(
        !owner.editor.undo(),
        "cancelled stream must leave no undo step"
    );
    assert_eq!(owner.editor.lines.join("\n"), ADD);

    // Multi-fragment completed stream undoes in one Ctrl+Z back to ADD.
    set_stream(&mut owner, &mut pilot, true);
    let mut text = String::from("def add(a, b):\n");
    for frag in [
        "    if not isins",
        "tance(a, (int, float)):\n",
        "        raise TypeError(\"a mus",
        "t be a number\")\n",
        "    return a + b",
    ] {
        text.push_str(frag);
        pilot_writes(&mut owner, &mut pilot, &text);
    }
    set_stream(&mut owner, &mut pilot, false);
    assert!(owner.editor.undo());
    assert_eq!(owner.editor.lines.join("\n"), ADD);
    assert!(!owner.editor.undo(), "nothing else to undo");
}

/// Terminal transcript safety: saving bounds the stored window to the newest
/// `TRANSCRIPT_LINES` entries (dropping oldest), and replaying a transcript
/// strips control sequences so escape bytes cannot execute against the grid.
#[test]
fn terminal_transcript_window_bounds_and_strips_control_sequences() {
    let tmp = tempfile::tempdir().unwrap();
    let session_path = tmp.path().join("sessions.json");
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.terminal_session_path = session_path.clone();
    app.split_terminal().unwrap();
    app.terminals[0].resize(80, 24);

    let n = crate::terminal_session::TRANSCRIPT_LINES + 50;
    for i in 1..=n {
        app.terminals[0].feed_bytes_for_test(format!("line-{i}\r\n").as_bytes());
    }
    app.save_terminal_session();

    let store = crate::terminal_session::load(&session_path);
    let rec = store
        .values()
        .next()
        .expect("a session record for this workspace");
    let t = &rec.panes[0].transcript;
    assert!(t.len() <= crate::terminal_session::TRANSCRIPT_LINES);
    let joined = t.join("\n");
    assert!(
        joined.contains(&format!("line-{n}")),
        "newest line survives"
    );
    assert!(
        !joined.contains("line-1\n") && !joined.ends_with("line-1"),
        "oldest line was dropped"
    );

    // Hostile ANSI erase/cursor-move sequences are stripped on replay.
    app.terminals[1].replay_transcript(&[String::from("before\u{1b}[2J\u{1b}[Hafter")]);
    let (lines, _) = app.terminals[1].grid_lines();
    let replayed = lines.join("\n");
    assert!(
        replayed.contains("before") && replayed.contains("after"),
        "plain text survives: {replayed:?}"
    );
    assert!(
        !replayed.contains('\u{1b}'),
        "no escape byte reaches the grid: {replayed:?}"
    );
}

/// #344: a pane whose foreground process is a coding agent is badged, its
/// status is read off the screen once it goes quiet, and the `Waiting`
/// transition fires exactly once per prompt. The fake agent is a shell that
/// prints a permission question and then sits; the sample names it `claude`
/// the way the label sampler would.
#[test]
fn an_agent_pane_is_badged_and_a_prompt_fires_waiting_once() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.terminals[0] = crate::widgets::terminal::PtyTerminal::new_running(
        "/bin/sh",
        &[
            String::from("-c"),
            String::from(
                "printf 'Edited src/main.rs\\nDo you want to proceed? (y/n)\\n'; sleep 30",
            ),
        ],
        tmp.path(),
    )
    .unwrap();
    let shell_pid = app.terminals[0]
        .shell_pid()
        .expect("a running pane has a pid");
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "the fake agent to paint its prompt",
        || app.terminals[0].visible_text().contains("proceed"),
    );
    let zero = std::time::Duration::ZERO;

    let samples = [(shell_pid, String::from("claude"))];
    assert!(app.apply_agent_samples(&samples, zero), "the lane changed");
    let lane = app.terminals[0].agent().cloned().expect("badged");
    assert_eq!(lane.name, "claude");
    assert_eq!(lane.status, crate::agents::AgentStatus::Waiting);
    assert!(app.drain_agent_events(), "a waiting agent is announced");
    assert!(
        app.status.contains("claude") && app.status.contains("waiting"),
        "{}",
        app.status
    );
    assert_eq!(app.agent_counts(), (1, 1));

    app.status.clear();
    assert!(!app.apply_agent_samples(&samples, zero), "nothing changed");
    assert!(!app.drain_agent_events(), "the prompt fires once");
    assert!(app.status.is_empty());

    app.split_terminal().unwrap();
    let mut term = draw_terminal(&mut app, 120, 30);
    let text = screen_text(&term);
    assert!(
        text.contains("\u{25c6} claude \u{25d0}"),
        "the pill wears the badge:\n{text}"
    );
    assert!(
        text.contains("1 agent \u{b7} 1 waiting"),
        "the chip counts it:\n{text}"
    );
    assert!(app.status_hits.agents.width > 0, "and is clickable");

    app.show_terminal = false;
    app.focus_pane(Pane::Editor);
    term.draw(|frame| app.render(frame)).unwrap();
    let chip = app.status_hits.agents;
    assert!(chip.width > 0, "chip stays painted while panel is hidden");
    left_click(&mut app, chip.x, chip.y);
    assert!(app.show_terminal, "click reveals the panel");
    assert!(matches!(app.focus, Pane::Terminal));

    let gone = [(shell_pid, String::from("zsh"))];
    assert!(app.apply_agent_samples(&gone, zero));
    assert!(app.terminals[0].agent().is_none());
    assert_eq!(app.agent_counts(), (0, 0));
    assert!(app.apply_agent_samples(&samples, zero), "re-seated");
    assert!(app.apply_agent_samples(&[], zero), "no sample unseats");
    assert!(app.terminals[0].agent().is_none());
    assert!(
        matches!(
            app.agent_events.back(),
            Some(crate::agents::AgentEvent::Gone { .. })
        ),
        "{:?}",
        app.agent_events
    );

    let fresh = crate::widgets::terminal::PtyTerminal::new_running(
        "/bin/sh",
        &[String::from("-c"), String::from("sleep 30")],
        tmp.path(),
    )
    .unwrap();
    assert!(
        fresh.quiet_for() < std::time::Duration::from_secs(5),
        "quiet for {:?}",
        fresh.quiet_for()
    );
}

/// OSC 7501: an agent that reports its own status is taken at its word, not
/// its screen. The fake agent says it is working with a Y/n prompt on screen,
/// then blocked on a screen with no prompt. Only the seated agent's own
/// reports count: not a departed agent's, not those of a program that is no
/// agent, and when one agent replaces another between two samples, a probe
/// between them is what keeps the second's.
#[test]
fn a_reporting_agent_is_read_by_its_report_not_its_screen() {
    use crate::agents::AgentStatus;
    use crate::program_status::State;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let script = [
        r#"printf 'Do you want to proceed? (y/n)\n\033]7501;state=working\033\\'"#,
        r#"printf '\033[2J\033[H\033]7501;state=blocked:kind=permission\033\\all quiet\n'"#,
        r#"printf '\033]7501;state=done:id=job\033\\'"#,
        r#"printf '\033]7501;?\033\\\033]7501;state=working\033\\'"#,
        r#"printf '\033]7501;state=blocked\033\\'; sleep 30"#,
    ]
    .join("; read -r x; ");
    app.terminals[0] = crate::widgets::terminal::PtyTerminal::new_running(
        "/bin/sh",
        &[String::from("-c"), script],
        tmp.path(),
    )
    .unwrap();
    let shell_pid = app.terminals[0]
        .shell_pid()
        .expect("a running pane has a pid");
    let step = |app: &mut App, enter: bool, want: State, what: &str| {
        if enter {
            app.terminals[0].write_input(b"\r");
        }
        crate::test_budget::await_spawned(
            crate::test_budget::tests::SHELL_PAINT_BASE,
            what,
            || app.terminals[0].reported_status() == Some(want),
        );
    };
    let zero = std::time::Duration::ZERO;
    let sample = |name: &str| [(shell_pid, String::from(name))];
    let status = |app: &App| app.terminals[0].agent().map(|a| a.status);

    step(
        &mut app,
        false,
        State::Working,
        "the fake agent to report working",
    );
    assert!(app.apply_agent_samples(&sample("claude"), zero));
    assert_eq!(status(&app), Some(AgentStatus::Working));

    step(
        &mut app,
        true,
        State::Blocked,
        "the fake agent to report blocked",
    );
    assert!(app.apply_agent_samples(&sample("claude"), zero));
    assert_eq!(status(&app), Some(AgentStatus::Waiting));
    assert!(app.drain_agent_events());
    assert!(app.status.contains("waiting"), "{}", app.status);

    assert!(app.apply_agent_samples(&sample("zsh"), zero));
    step(
        &mut app,
        true,
        State::Done,
        "a non-agent program to report done",
    );
    app.apply_agent_samples(&sample("make"), zero);
    assert!(app.apply_agent_samples(&sample("claude"), zero));
    assert_eq!(app.terminals[0].reported_status(), None);
    assert_eq!(status(&app), Some(AgentStatus::Idle));

    step(
        &mut app,
        true,
        State::Working,
        "the next agent to probe and report",
    );
    assert!(app.apply_agent_samples(&sample("crush"), zero));
    assert_eq!(status(&app), Some(AgentStatus::Working));

    step(
        &mut app,
        true,
        State::Blocked,
        "a report with no probe before it",
    );
    assert!(app.apply_agent_samples(&sample("codex"), zero));
    assert_eq!(app.terminals[0].reported_status(), None);
    assert_eq!(status(&app), Some(AgentStatus::Idle));
}

/// #374: Fix with Navigator from PROBLEMS. With no navigator seated the
/// action refuses up front without moving the caret; the caret-side entry
/// points resolve the diagnostic under the caret with its server; the Quick
/// Fix picker routes the navigator row without colliding with numeric action
/// ids; deactivation clears the fix spinner; and the palette carries the
/// command.
#[test]
fn fix_with_navigator_lands_on_the_diagnostic_and_refuses_without_a_seat() {
    use crate::lsp::manager::DiagnosticSeverity;
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("a.rs");
    std::fs::write(&file, "use std::io;\nfn main() {}\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&file).unwrap();
    let mut by_server = std::collections::HashMap::new();
    by_server.insert(
        String::from("rust-analyzer"),
        vec![crate::lsp::manager::Diagnostic {
            start_line: 0,
            start_char: 4,
            end_line: 0,
            end_char: 11,
            severity: DiagnosticSeverity::Warning,
            message: String::from("unused import: `std::io`"),
            tags: Default::default(),
            code: None,
            origin: None,
        }],
    );
    app.lsp.diagnostics.insert(file.clone(), by_server);
    assert!(app.drain_lsp_diagnostics());
    assert!(app.rebuild_problems());
    let (path, item) = {
        let groups = app.problems.groups();
        (groups[0].path.clone(), groups[0].items[0].clone())
    };
    assert_eq!(item.source, "rust-analyzer");

    app.editor.cursor_row = 1;
    app.fix_problem_with_navigator(path.clone(), item.clone(), Vec::new());
    assert!(
        app.status.to_lowercase().contains("not active"),
        "{}",
        app.status
    );
    assert_eq!(app.editor.path.as_deref(), Some(file.as_path()));
    assert_eq!(app.editor.cursor_row, 1, "refusal moves nothing");
    assert!(app.problems.fixing.is_none());
    app.editor.cursor_row = 0;

    let (cpath, citem) = app
        .navigator_fix_candidate()
        .expect("caret sits on a diagnostic");
    assert_eq!(cpath, file);
    assert_eq!(citem.message, item.message);
    assert_eq!(citem.source, "rust-analyzer");
    assert!(citem.col_utf16);
    app.editor.cursor_row = 1;
    assert!(app.navigator_fix_candidate().is_none());
    app.editor.cursor_row = 0;

    let make_action = || {
        vec![crate::lsp::manager::CodeActionItem {
            title: String::from("Remove unused import"),
            kind: None,
            server: String::from("rust-analyzer"),
            edits: Ok(Vec::new()),
            command: None,
            needs_resolve: false,
            resolve_action: None,
            is_preferred: false,
        }]
    };
    app.open_code_action_picker(make_action());
    let picker = app.list_picker.as_ref().expect("picker opened");
    let labels: Vec<&str> = picker.rows.iter().map(|r| r.label.as_str()).collect();
    assert_eq!(labels, ["Remove unused import", "Fix with Navigator"]);
    assert_eq!(picker.rows[1].id, "navigator");

    if let Some(picker) = app.list_picker.as_mut() {
        picker.select_next();
        assert_eq!(picker.selected_row().unwrap().id, "navigator");
    }
    app.status.clear();
    app.confirm_list_picker();
    assert!(
        app.status.to_lowercase().contains("not active"),
        "{}",
        app.status
    );
    assert_eq!(app.editor.lines.join("\n"), "use std::io;\nfn main() {}");

    app.open_code_action_picker(make_action());
    app.status.clear();
    app.confirm_list_picker();
    assert!(
        !app.status.to_lowercase().contains("not active"),
        "row 0 is the server's: {}",
        app.status
    );

    app.problems.fixing = Some((file, 0));
    app.problems_fix_started = Some(std::time::Instant::now());
    app.pair.last_check = None;
    app.maybe_seat_navigator();
    assert!(app.problems.fixing.is_none());
    assert_eq!(app.problems_fix_spinner_phase(), 0);

    assert!(
        crate::widgets::command_palette::ALL_COMMANDS
            .contains(&crate::widgets::command_palette::Command::FixProblemWithNavigator)
    );
    assert_eq!(
        crate::widgets::command_palette::Command::FixProblemWithNavigator.id(),
        "problems_fix_navigator"
    );
    assert_eq!(
        shortcut_for(&MenuAction::FixProblemWithNavigator {
            path: path.clone(),
            item: item.clone()
        }),
        None
    );

    app.problems.fixing = Some((path, item.line));
    app.problems_fix_started = Some(std::time::Instant::now());
    assert!(app.problems_fix_spinner_phase() < 100);
    app.clear_problem_fix();
    assert!(app.problems.fixing.is_none());
    assert_eq!(app.problems_fix_spinner_phase(), 0);
}

/// #366: a navigator note and a review comment on ONE line keep a stable
/// order (navigator note first), and each box preserves its own text.
#[test]
fn a_navigator_note_and_a_review_comment_on_one_line_keep_a_stable_order() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("a.rs");
    std::fs::write(&file, "one\ntwo\nthree\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.open_file_at_launch(&file);
    app.pair
        .navigator_notes
        .insert("a.rs".into(), vec![(1, 1, "the navigator's note".into())]);
    app.review.boxes = Some((
        file,
        vec![crate::review_threads::Thread {
            id: 4_000_000_001,
            author: String::from("ada"),
            body: String::from("the reviewer's objection"),
            path: String::from("a.rs"),
            anchor: crate::review_threads::Anchor::At(1),
            resolved: false,
        }],
    ));

    draw(&mut app, 100, 30);

    let got: Vec<(u64, usize, String)> = app
        .editor
        .comment_boxes
        .iter()
        .map(|b| (b.id, b.line, b.body.clone()))
        .collect();
    assert_eq!(
        got,
        [
            (1, 1, String::from("the navigator's note")),
            (4_000_000_001, 1, String::from("the reviewer's objection")),
        ]
    );
}

/// #345: a write reported through a symlinked root's realpath is still
/// attributed under the symlinked workspace key, and deleting either the file
/// or its parent directory resolves the deleted path and clears the row.
#[test]
#[cfg(unix)]
fn a_write_under_a_symlinked_root_is_still_the_agents() {
    let tmp = tempfile::tempdir().unwrap();
    let real = tmp.path().join("real");
    std::fs::create_dir(&real).unwrap();
    let link = tmp.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();

    let via_link = link.join("f.rs");
    std::fs::write(&via_link, "fn a() {}\n").unwrap();
    let mut app = App::new(link.clone()).unwrap();
    app.terminals[0].set_agent(Some(crate::agents::AgentLane {
        name: String::from("claude"),
        status: crate::agents::AgentStatus::Working,
    }));

    let mut changed = std::collections::BTreeSet::new();
    changed.insert(real.join("f.rs"));
    assert!(app.attribute_writes_to_working_agents(&changed));
    app.sync_agent_lane_decorations();
    assert!(app.tree.agent_touched.contains(&via_link));

    std::fs::remove_file(&via_link).unwrap();
    assert!(app.attribute_writes_to_working_agents(&changed));
    app.sync_agent_lane_decorations();
    assert!(app.tree.agent_touched.is_empty());

    let sub = link.join("sub");
    std::fs::create_dir(&sub).unwrap();
    let nested = sub.join("g.rs");
    std::fs::write(&nested, "fn g() {}\n").unwrap();
    let mut deep = std::collections::BTreeSet::new();
    deep.insert(real.join("sub/g.rs"));
    assert!(app.attribute_writes_to_working_agents(&deep));
    app.sync_agent_lane_decorations();
    assert!(app.tree.agent_touched.contains(&nested));

    std::fs::remove_dir_all(&sub).unwrap();
    assert!(app.attribute_writes_to_working_agents(&deep));
    app.sync_agent_lane_decorations();
    assert!(app.tree.agent_touched.is_empty());
}

/// #345: the agent lane attributes workspace writes to whichever agents
/// were WORKING when they landed (across primary and secondary roots, never
/// outside roots), tracks review baselines, clears deleted files even when
/// idle, and exposes the lane palette commands.
#[test]
fn the_agent_lane_ledger_attributes_writes_and_tracks_review_baselines() {
    let tmp = tempfile::tempdir().unwrap();
    let touched = tmp.path().join("touched.rs");
    std::fs::write(&touched, "fn a() {}\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    let mut changed = std::collections::BTreeSet::new();
    changed.insert(touched.clone());
    assert!(!app.attribute_writes_to_working_agents(&changed));
    assert!(app.agent_ledger.agents().is_empty());

    app.terminals[0].set_agent(Some(crate::agents::AgentLane {
        name: String::from("claude"),
        status: crate::agents::AgentStatus::Working,
    }));
    assert_eq!(app.working_agents(), ["claude"]);
    assert!(app.attribute_writes_to_working_agents(&changed));
    assert_eq!(app.agent_ledger.unreviewed_count("claude"), 1);
    assert!(app.agent_ledger.is_unreviewed(&touched));

    let second = tempfile::tempdir().unwrap();
    let in_second = second.path().join("lib.rs");
    std::fs::write(&in_second, "fn b() {}\n").unwrap();
    app.roots.add(second.path().to_path_buf());
    let mut second_set = std::collections::BTreeSet::new();
    second_set.insert(in_second.clone());
    assert!(app.attribute_writes_to_working_agents(&second_set));
    assert!(app.agent_ledger.is_unreviewed(&in_second));
    app.mark_agent_file_reviewed("claude", &in_second);

    let outside = tempfile::tempdir().unwrap();
    let stray = outside.path().join("elsewhere.rs");
    std::fs::write(&stray, "x\n").unwrap();
    let mut outside_set = std::collections::BTreeSet::new();
    outside_set.insert(stray.clone());
    assert!(!app.attribute_writes_to_working_agents(&outside_set));
    assert!(!app.agent_ledger.is_unreviewed(&stray));

    assert!(app.mark_agent_file_reviewed("claude", &touched));
    assert_eq!(app.agent_ledger.unreviewed_count("claude"), 0);
    std::fs::write(&touched, "fn a() { todo!() }\n").unwrap();
    assert!(app.attribute_writes_to_working_agents(&changed));
    assert_eq!(app.agent_ledger.unreviewed_count("claude"), 1);

    let later = tmp.path().join("later.rs");
    std::fs::write(&later, "fn c() {}\n").unwrap();
    let mut later_set = std::collections::BTreeSet::new();
    later_set.insert(later.clone());
    assert!(app.attribute_writes_to_working_agents(&later_set));
    assert!(app.agent_ledger.is_unreviewed(&later));
    app.terminals[0].set_agent(Some(crate::agents::AgentLane {
        name: String::from("claude"),
        status: crate::agents::AgentStatus::Idle,
    }));
    std::fs::remove_file(&later).unwrap();
    assert!(app.attribute_writes_to_working_agents(&later_set));
    assert!(!app.agent_ledger.is_unreviewed(&later));

    assert!(app.working_agents().is_empty());
    std::fs::write(&touched, "fn a() { 1 }\n").unwrap();
    assert!(!app.attribute_writes_to_working_agents(&changed));

    assert_eq!(app.mark_agent_lane_reviewed("claude"), 1);
    assert!(
        app.status.contains("1 file marked reviewed"),
        "{}",
        app.status
    );
    assert_eq!(app.agent_ledger.total_unreviewed(), 0);
    assert_eq!(app.mark_agent_lane_reviewed("claude"), 0);
    assert!(app.status.contains("nothing waiting"), "{}", app.status);

    app.terminals[0].set_agent(Some(crate::agents::AgentLane {
        name: String::from("claude"),
        status: crate::agents::AgentStatus::Working,
    }));
    std::fs::write(&touched, "fn a() { 2 }\n").unwrap();
    assert!(app.attribute_writes_to_working_agents(&changed));
    app.run_command(crate::widgets::command_palette::Command::ShowAgentLane);
    assert!(
        app.status.contains("claude: 1 to review") && app.status.contains("touched.rs"),
        "{}",
        app.status
    );

    app.editor.open_pinned(&touched).unwrap();
    app.run_command(crate::widgets::command_palette::Command::MarkAgentFileReviewed);
    assert!(
        app.status.contains("marked reviewed in 1 agent lane"),
        "{}",
        app.status
    );
    assert_eq!(app.agent_ledger.total_unreviewed(), 0);
    app.run_command(crate::widgets::command_palette::Command::MarkAgentFileReviewed);
    assert!(
        app.status.contains("No agent change waiting"),
        "{}",
        app.status
    );

    for (cmd, id) in [
        (
            crate::widgets::command_palette::Command::MarkAgentLaneReviewed,
            "agents_mark_reviewed",
        ),
        (
            crate::widgets::command_palette::Command::ShowAgentLane,
            "agents_show_lane",
        ),
        (
            crate::widgets::command_palette::Command::MarkAgentFileReviewed,
            "agents_mark_file_reviewed",
        ),
    ] {
        assert!(crate::widgets::command_palette::ALL_COMMANDS.contains(&cmd));
        assert_eq!(cmd.id(), id);
    }
}

/// An app on `root` with Local History at `hist` and `agent` working in its
/// first pane (#1051).
fn app_with_working_agent(root: &Path, hist: &Path, agent: &str) -> App {
    let mut app = App::new(root.to_path_buf()).unwrap();
    app.history_root = hist.to_path_buf();
    set_working_agent(&mut app, agent);
    app
}

fn set_working_agent(app: &mut App, agent: &str) {
    // Files written during setup must demonstrably predate this agent,
    // even when Linux gives every write in a clock tick the same stamp.
    #[cfg(target_os = "linux")]
    {
        let setup = std::time::SystemTime::now();
        crate::test_budget::await_spawned(
            std::time::Duration::from_millis(100),
            "a filesystem tick after the baseline fixtures",
            || crate::agent_lane::baseline_clock() > setup,
        );
    }
    app.terminals[0].set_agent(Some(crate::agents::AgentLane {
        name: agent.to_string(),
        status: crate::agents::AgentStatus::Working,
    }));
}

/// What croft does once the watcher reports `paths` written (#1051): the
/// sweep reloads open tabs, the writes are attributed, and the baseline
/// reads they started land.
fn attribute_agent_writes(app: &mut App, paths: &[&Path], created: &[&Path]) {
    app.reload_open_file_after_external_change();
    let changed: BTreeSet<PathBuf> = paths.iter().map(|p| p.to_path_buf()).collect();
    let created: BTreeSet<PathBuf> = created.iter().map(|p| p.to_path_buf()).collect();
    app.attribute_writes_to_working_agents_with(&changed, &created);
    app.settle_pre_agent_reads();
}

fn counted_agent_rows(app: &mut App) -> Vec<crate::widgets::agent_lane::LaneRow> {
    loop {
        let rows = app.agent_lane_panel_rows(true);
        if app.lane_count_job.is_none() {
            return rows;
        }
        crate::test_budget::await_spawned(
            std::time::Duration::from_secs(2),
            "agent lane count",
            || app.poll_lane_count(),
        );
    }
}

/// The `+n −m` of `path`'s lane row.
fn lane_changes(app: &mut App, path: &Path) -> Option<(usize, usize)> {
    use crate::widgets::agent_lane::LaneRow;
    counted_agent_rows(app)
        .into_iter()
        .find_map(|r| match r {
            LaneRow::File {
                path: p, changes, ..
            } if p == path => Some(changes),
            _ => None,
        })
        .expect("the file has a row")
}

/// The open diff's left label and both sides' lines.
fn open_diff_sides(app: &App) -> (PathBuf, Vec<String>, Vec<String>) {
    let diff = app.editor.diff.as_ref().expect("a diff is open");
    (
        diff.left_path.clone(),
        diff.left_lines.clone(),
        diff.right_lines.clone(),
    )
}

/// #1051: a never-reviewed file diffs against what it held before the
/// agent's first write (`HEAD` for a clean tracked file, the index for one
/// the user staged, empty for one the agent created) and shows `+n −m`.
/// The baseline is the one read at that write: staging or committing the
/// agent's change afterwards must not make the change disappear.
#[test]
fn first_agent_change_diffs_against_what_git_held_and_survives_staging() {
    let tmp = tempfile::tempdir().unwrap();
    let hist = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git_init_with_identity(&repo);
    std::fs::write(repo.join("web.py"), "def hi():\n    return 1\n").unwrap();
    std::fs::write(repo.join("staged.py"), "x = 1\n").unwrap();
    git_ok(&repo, &["add", "."]);
    git_ok(&repo, &["commit", "-q", "-m", "init"]);
    // The user's own edit, staged before the agent runs: index != HEAD.
    std::fs::write(repo.join("staged.py"), "x = 1\ny = 2\n").unwrap();
    git_ok(&repo, &["add", "staged.py"]);

    let mut app = app_with_working_agent(&repo, hist.path(), "aider");
    let root = app.tree.root.clone();
    let web = root.join("web.py");
    let staged = root.join("staged.py");
    let created = root.join("new_mod.py");
    std::fs::write(&web, "def hi():\n    msg = 'ok'\n    return msg\n").unwrap();
    std::fs::write(&staged, "x = 1\ny = 2\nz = 3\n").unwrap();
    std::fs::write(&created, "a = 1\nb = 2\n").unwrap();
    attribute_agent_writes(&mut app, &[&web, &staged, &created], &[&created]);

    let check = |app: &mut App, when: &str| {
        assert_eq!(lane_changes(app, &web), Some((2, 1)), "web.py {when}");
        assert_eq!(lane_changes(app, &staged), Some((1, 0)), "staged.py {when}");
        assert_eq!(
            lane_changes(app, &created),
            Some((2, 0)),
            "new_mod.py {when}"
        );
        app.diff_agent_lane_row("aider", &web);
        let (label, left, _) = open_diff_sides(app);
        assert_eq!(label, PathBuf::from("web.py (before aider)"), "{when}");
        assert_eq!(left, vec!["def hi():", "    return 1"], "{when}");
        assert!(app.status.contains("before aider"), "{}", app.status);
        app.diff_agent_lane_row("aider", &staged);
        assert_eq!(open_diff_sides(app).1, vec!["x = 1", "y = 2"], "{when}");
        app.diff_agent_lane_row("aider", &created);
        let (label, left, _) = open_diff_sides(app);
        assert_eq!(label, PathBuf::from("new_mod.py (before aider)"));
        assert!(left.is_empty(), "{when}: {left:?}");
    };
    check(&mut app, "as written");
    // The picker shows the same counts.
    app.pick_agent_lane_file();
    let labels: Vec<String> = app
        .list_picker
        .as_ref()
        .expect("picker opened")
        .rows
        .iter()
        .map(|r| r.label.clone())
        .collect();
    assert!(
        labels
            .iter()
            .any(|l| l.contains("web.py") && l.contains("+2 \u{2212}1")),
        "{labels:?}"
    );
    app.list_picker = None;

    // Staging, then committing, the agent's work moves the index and HEAD
    // to the agent's text; the baseline stays where it was.
    git_ok(&repo, &["add", "."]);
    check(&mut app, "after staging");
    git_ok(&repo, &["commit", "-q", "-m", "agent"]);
    check(&mut app, "after committing");

    // Marking web.py reviewed moves the baseline forward to `(reviewed)`.
    assert!(app.mark_agent_file_reviewed("aider", &web));
    std::fs::write(&web, "def hi():\n    return 'done'\n").unwrap();
    attribute_agent_writes(&mut app, &[&web], &[]);
    app.diff_agent_lane_row("aider", &web);
    assert_eq!(open_diff_sides(&app).0, PathBuf::from("web.py (reviewed)"));
    assert!(
        app.status.contains("since you last reviewed"),
        "{}",
        app.status
    );
}

/// #1051: with no record of what a file held before the agent, the row says
/// so instead of guessing. An existing untracked file is not an empty one, a
/// file outside git that croft never had open has no baseline at all, and
/// git versions that already hold the agent's text (it staged or committed
/// its own write) are not from before it.
#[test]
fn a_first_change_croft_has_no_record_of_refuses_instead_of_guessing() {
    let tmp = tempfile::tempdir().unwrap();
    let hist = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git_init_with_identity(&repo);
    std::fs::write(repo.join("kept.txt"), "kept\n").unwrap();
    std::fs::write(repo.join("both.txt"), "both\n").unwrap();
    std::fs::write(repo.join("staged.txt"), "staged\n").unwrap();
    git_ok(&repo, &["add", "."]);
    git_ok(&repo, &["commit", "-q", "-m", "init"]);
    // Untracked, and there before the agent ran.
    std::fs::write(repo.join("notes.txt"), "mine\n").unwrap();
    let outside = tmp.path().join("plain");
    std::fs::create_dir_all(&outside).unwrap();

    let mut app = app_with_working_agent(&repo, hist.path(), "claude");
    app.add_workspace_folder(outside.clone());
    app.settle_workspace_load();
    let root = app.tree.root.clone();
    let notes = root.join("notes.txt");
    let both = root.join("both.txt");
    let staged = root.join("staged.txt");
    let plain = outside.canonicalize().unwrap().join("loose.txt");
    std::fs::write(&plain, "before\n").unwrap();

    std::fs::write(&notes, "mine\nagent\n").unwrap();
    std::fs::write(&plain, "after\n").unwrap();
    // The agent stages one write, and stages and commits another, before
    // croft hears of either.
    std::fs::write(&staged, "staged by agent\n").unwrap();
    git_ok(&repo, &["add", "staged.txt"]);
    std::fs::write(&both, "committed by agent\n").unwrap();
    git_ok(&repo, &["commit", "-q", "-m", "agent", "--", "both.txt"]);
    attribute_agent_writes(&mut app, &[&notes, &plain, &both, &staged], &[]);

    for path in [&notes, &plain, &both, &staged] {
        assert_eq!(lane_changes(&mut app, path), None, "{}", path.display());
        app.diff_agent_lane_row("claude", path);
        assert!(
            app.status.contains("no record of it from before")
                && app.status.contains("before claude"),
            "{}: {}",
            path.display(),
            app.status
        );
    }
    // Once staging changed, HEAD cannot prove what was in the index
    // before this write. The staged case above must also refuse a diff.
}

/// #1051: an open file's text from before the agent is kept at the sweep
/// that reloads it, which the 50ms poll can run before the watcher's event
/// arrives, and again for a second write before it. The diff must still
/// remove the pre-agent text (not the git version, not the agent's first
/// write), and a re-encoded tab's text is never a restore target or a
/// Local History entry.
#[test]
fn an_open_files_text_from_before_the_agent_survives_a_reload_ahead_of_the_event() {
    let tmp = tempfile::tempdir().unwrap();
    let hist = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git_init_with_identity(&repo);
    std::fs::write(repo.join("buffer.txt"), "GIT-buffer\n").unwrap();
    git_ok(&repo, &["add", "."]);
    git_ok(&repo, &["commit", "-q", "-m", "init"]);
    std::fs::write(repo.join("buffer.txt"), "BUFFER-before\n").unwrap();

    let mut app = app_with_working_agent(&repo, hist.path(), "claude");
    let f = app.tree.root.join("buffer.txt");
    app.editor.open(&f).unwrap();

    // Two writes, each reloaded by the poll, before the one event lands.
    std::fs::write(&f, "BUFFER-after\n").unwrap();
    app.reload_open_file_after_external_change();
    std::fs::write(&f, "BUFFER-after\nmore\n").unwrap();
    app.reload_open_file_after_external_change();
    assert_eq!(app.editor.lines[0], "BUFFER-after", "the tab reloaded");
    attribute_agent_writes(&mut app, &[&f], &[]);

    assert_eq!(lane_changes(&mut app, &f), Some((2, 1)));
    app.diff_agent_lane_row("claude", &f);
    let (label, left, right) = open_diff_sides(&app);
    assert_eq!(label, PathBuf::from("buffer.txt (before claude)"));
    assert_eq!(left, vec!["BUFFER-before"]);
    assert_eq!(right, vec!["BUFFER-after", "more"]);
    assert!(
        app.history_restore.is_none(),
        "a tab's re-encoded text is not the file's bytes to restore"
    );
    assert!(
        crate::history::entries_in(hist.path(), &f).is_empty(),
        "the TIMELINE lists the user's saves, not croft's captures"
    );
}

/// #1051: only text from before the agent's first write is its baseline. A
/// tab opened after it and then edited, or saved, holds text that is newer
/// than that, and using it would hide the agent's first edit.
#[test]
fn a_tab_opened_after_the_first_write_never_becomes_its_baseline() {
    let tmp = tempfile::tempdir().unwrap();
    let hist = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git_init_with_identity(&repo);
    std::fs::write(repo.join("f.txt"), "A\n").unwrap();
    git_ok(&repo, &["add", "."]);
    git_ok(&repo, &["commit", "-q", "-m", "init"]);
    let plain_dir = tmp.path().join("plain");
    std::fs::create_dir_all(&plain_dir).unwrap();

    let mut app = app_with_working_agent(&repo, hist.path(), "claude");
    app.add_workspace_folder(plain_dir.clone());
    app.settle_workspace_load();
    let f = app.tree.root.join("f.txt");
    let g = plain_dir.canonicalize().unwrap().join("g.txt");
    std::fs::write(&g, "A\n").unwrap();

    // Both closed when the agent first writes them.
    std::fs::write(&f, "B\n").unwrap();
    std::fs::write(&g, "B\n").unwrap();
    attribute_agent_writes(&mut app, &[&f, &g], &[]);

    // Opened afterwards, edited and left unsaved; the agent writes again.
    for path in [&f, &g] {
        app.editor.open_in_new_tab(path).unwrap();
        app.editor.insert_str("mine ");
        assert!(app.editor.dirty);
        std::fs::write(path, "C\n").unwrap();
        attribute_agent_writes(&mut app, &[path], &[]);
    }
    app.diff_agent_lane_row("claude", &f);
    assert_eq!(open_diff_sides(&app).1, vec!["A"], "{}", app.status);
    app.diff_agent_lane_row("claude", &g);
    assert!(
        app.status.contains("no record of it from before"),
        "the dirty tab's B is not from before the agent: {}",
        app.status
    );
}

/// #1051: Local History from before the agent's first write is its baseline,
/// and history newer than that write is not.
#[test]
fn first_agent_change_uses_local_history_from_before_the_write() {
    let tmp = tempfile::tempdir().unwrap();
    let hist = tempfile::tempdir().unwrap();
    let mut app = app_with_working_agent(tmp.path(), hist.path(), "claude");
    let f = app.tree.root.join("hist.py");
    crate::history::record_in(hist.path(), &f, b"old_save = 1\n", 100_000).unwrap();
    // Dated after the write, so it cannot be what the agent started from.
    let later = super::now_millis() + 600_000;
    crate::history::record_in(hist.path(), &f, b"later_save = 9\n", later).unwrap();
    std::fs::write(&f, "agent_edit = 2\n").unwrap();
    attribute_agent_writes(&mut app, &[&f], &[]);
    app.diff_agent_lane_row("claude", &f);
    let (label, left, _) = open_diff_sides(&app);
    assert_eq!(label, PathBuf::from("hist.py (before claude)"));
    assert_eq!(left, vec!["old_save = 1"]);
    assert_eq!(
        app.history_restore.as_ref().map(|(_, millis, _)| *millis),
        Some(100_000),
        "a real Local History snapshot restores as the timeline's does"
    );

    // A file the agent created outside git diffs against nothing.
    let fresh = app.tree.root.join("fresh.py");
    std::fs::write(&fresh, "line1\nline2\n").unwrap();
    attribute_agent_writes(&mut app, &[&fresh], &[&fresh]);
    assert_eq!(lane_changes(&mut app, &fresh), Some((2, 0)));
}

/// #1051: a second agent's first write to a file another agent already
/// changed must not claim the first agent's change. Its baseline is what the
/// first agent left, when croft holds exactly that, and nothing otherwise.
#[test]
fn a_second_agents_first_write_never_claims_the_first_agents_change() {
    let tmp = tempfile::tempdir().unwrap();
    let hist = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git_init_with_identity(&repo);
    std::fs::write(repo.join("a.txt"), "v0\n").unwrap();
    std::fs::write(repo.join("b.txt"), "v0\n").unwrap();
    git_ok(&repo, &["add", "."]);
    git_ok(&repo, &["commit", "-q", "-m", "init"]);

    let mut app = app_with_working_agent(&repo, hist.path(), "claude");
    let a = app.tree.root.join("a.txt");
    let b = app.tree.root.join("b.txt");
    std::fs::write(&a, "v1\n").unwrap();
    std::fs::write(&b, "v1\n").unwrap();
    attribute_agent_writes(&mut app, &[&a, &b], &[]);
    // claude's change to b.txt is reviewed, which keeps a copy of v1.
    assert!(app.mark_agent_file_reviewed("claude", &b));

    set_working_agent(&mut app, "codex");
    std::fs::write(&a, "v2\n").unwrap();
    std::fs::write(&b, "v2\n").unwrap();
    attribute_agent_writes(&mut app, &[&a, &b], &[]);

    // HEAD still holds v0, but the file held v1 when codex wrote.
    app.diff_agent_lane_row("codex", &a);
    assert!(
        app.status.contains("no record of it from before"),
        "{}",
        app.status
    );
    app.diff_agent_lane_row("codex", &b);
    let (label, left, right) = open_diff_sides(&app);
    assert_eq!(label, PathBuf::from("b.txt (before codex)"));
    assert_eq!(
        (left, right),
        (vec![String::from("v1")], vec![String::from("v2")])
    );
}

/// #1051: a file that is not valid UTF-8 (and has no tab picking another
/// encoding) gets no count and no diff: decoded lossily, `café` and `cafè`
/// both read `caf\u{fffd}`, and `+0 −0` would say nothing changed.
#[test]
fn a_first_change_to_a_file_that_is_not_utf8_shows_no_count() {
    let tmp = tempfile::tempdir().unwrap();
    let hist = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git_init_with_identity(&repo);
    std::fs::write(repo.join("latin.txt"), b"caf\xe9\n").unwrap();
    git_ok(&repo, &["add", "."]);
    git_ok(&repo, &["commit", "-q", "-m", "init"]);
    let mut app = app_with_working_agent(&repo, hist.path(), "claude");
    let f = app.tree.root.join("latin.txt");
    std::fs::write(&f, b"caf\xe8\n").unwrap();
    attribute_agent_writes(&mut app, &[&f], &[]);
    assert_eq!(lane_changes(&mut app, &f), None);
    app.diff_agent_lane_row("claude", &f);
    assert!(
        app.editor.diff.is_none(),
        "no diff of replacement characters"
    );
    assert!(app.status.contains("is not UTF-8 text"), "{}", app.status);
}

/// #1051: a UTF-16 file's first change opens decoded, as its count was
/// counted, and a later write re-diffs the open view the same way.
#[test]
fn a_utf16_files_first_change_opens_and_follows_later_writes() {
    let utf16 = |text: &str| {
        let mut bytes = vec![0xff, 0xfe];
        bytes.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        bytes
    };
    let tmp = tempfile::tempdir().unwrap();
    let hist = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git_init_with_identity(&repo);
    std::fs::write(repo.join("wide.txt"), utf16("one\ntwo\n")).unwrap();
    git_ok(&repo, &["add", "."]);
    git_ok(&repo, &["commit", "-q", "-m", "init"]);
    let mut app = app_with_working_agent(&repo, hist.path(), "claude");
    let f = app.tree.root.join("wide.txt");
    std::fs::write(&f, utf16("one\nTWO\n")).unwrap();
    attribute_agent_writes(&mut app, &[&f], &[]);
    assert_eq!(lane_changes(&mut app, &f), Some((1, 1)));
    app.diff_agent_lane_row("claude", &f);
    let (_, left, right) = open_diff_sides(&app);
    assert_eq!(left, vec!["one", "two"], "{}", app.status);
    assert_eq!(right, vec!["one", "TWO"]);

    std::fs::write(&f, utf16("one\nTWO\nthree\n")).unwrap();
    let touched: BTreeSet<PathBuf> = [f.canonicalize().unwrap()].into();
    app.refresh_open_diff_views(false, &[], &touched);
    assert_eq!(open_diff_sides(&app).2, vec!["one", "TWO", "three"]);
}

/// #1051: a lane row's diff shows the file on disk, as its count does: with
/// the agent's write on disk and the user's unsaved text in the tab, the
/// diff showing the tab hid the agent's change behind a count that had it.
#[test]
fn a_lane_diff_shows_the_file_on_disk_not_a_tabs_unsaved_text() {
    let tmp = tempfile::tempdir().unwrap();
    let hist = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("f.txt"), "one\n").unwrap();
    let mut app = app_with_working_agent(tmp.path(), hist.path(), "claude");
    let f = app.tree.root.join("f.txt");
    app.editor.open(&f).unwrap();
    std::fs::write(&f, "one\nagent\n").unwrap();
    attribute_agent_writes(&mut app, &[&f], &[]);
    // The tab reloaded the agent's text; the user types without saving,
    // and the agent writes again under the dirty tab.
    app.editor.insert_str("mine ");
    std::fs::write(&f, "one\nagent\nagain\n").unwrap();
    attribute_agent_writes(&mut app, &[&f], &[]);
    assert_eq!(lane_changes(&mut app, &f), Some((2, 0)));
    app.diff_agent_lane_row("claude", &f);
    let (_, left, right) = open_diff_sides(&app);
    assert_eq!(left, vec!["one"]);
    assert_eq!(right, vec!["one", "agent", "again"]);
    assert!(!app.editor.diff.as_ref().unwrap().right_is_unsaved);
}

/// #1051: a file in a repository nested inside the workspace (a submodule,
/// say) diffs against ITS repository's version, not the workspace's, which
/// does not have the file and made it read as all added.
#[test]
fn a_nested_repositorys_file_diffs_against_its_own_repository() {
    let tmp = tempfile::tempdir().unwrap();
    let hist = tempfile::tempdir().unwrap();
    let outer = tmp.path().join("outer");
    let inner = outer.join("inner");
    std::fs::create_dir_all(&inner).unwrap();
    git_init_with_identity(&outer);
    std::fs::write(outer.join("top.txt"), "top\n").unwrap();
    git_ok(&outer, &["add", "top.txt"]);
    git_ok(&outer, &["commit", "-q", "-m", "outer"]);
    git_init_with_identity(&inner);
    std::fs::write(inner.join("lib.rs"), "inner-old\nkeep\n").unwrap();
    git_ok(&inner, &["add", "."]);
    git_ok(&inner, &["commit", "-q", "-m", "inner"]);

    let mut app = app_with_working_agent(&outer, hist.path(), "claude");
    let root = app.tree.root.clone();
    // The trap: the workspace's own repository is known, and the file is
    // under it.
    assert!(
        wait_for_changes(&mut app, |a| a
            .git_worker_for_root(&root)
            .status()
            .repo_root
            .is_some()),
        "the workspace's repository was never reported"
    );
    let f = root.join("inner/lib.rs");
    std::fs::write(&f, "inner-new\nkeep\n").unwrap();
    attribute_agent_writes(&mut app, &[&f], &[]);
    assert_eq!(lane_changes(&mut app, &f), Some((1, 1)));
    app.diff_agent_lane_row("claude", &f);
    assert_eq!(open_diff_sides(&app).1, vec!["inner-old", "keep"]);
}

/// #1051: drawing the Explorer counts the AGENT LANE rows only when the
/// section is on screen and open. Each count reads the file and its
/// baseline, and a hidden or collapsed section showed none of them.
#[test]
fn a_hidden_or_collapsed_agent_lane_counts_nothing_while_drawing() {
    let tmp = tempfile::tempdir().unwrap();
    let hist = tempfile::tempdir().unwrap();
    let mut app = app_with_working_agent(tmp.path(), hist.path(), "claude");
    let f = app.tree.root.join("f.txt");
    std::fs::write(&f, "one\n").unwrap();
    attribute_agent_writes(&mut app, &[&f], &[&f]);
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
    app.show_agent_lane_section();
    app.toggle_explorer_view(ExplorerView::AgentLane);
    assert!(!app.explorer_views.is_visible(ExplorerView::AgentLane));
    term.draw(|frame| app.render(frame)).unwrap();
    assert!(app.lane_change_counts.is_empty(), "hidden: nothing counted");
    app.toggle_explorer_view(ExplorerView::AgentLane);
    app.agent_lane_panel.collapsed = true;
    term.draw(|frame| app.render(frame)).unwrap();
    assert!(
        app.lane_change_counts.is_empty(),
        "collapsed: nothing counted"
    );
    app.agent_lane_panel.collapsed = false;
    term.draw(|frame| app.render(frame)).unwrap();
    assert!(
        app.lane_count_job.is_some(),
        "open: count runs in the background"
    );
    counted_agent_rows(&mut app);
    assert_eq!(app.lane_change_counts.len(), 1);
    app.lane_change_counts.clear();
    app.pick_agent_lane_file();
    app.list_picker.as_mut().unwrap().push_char('f');
    crate::test_budget::await_spawned(std::time::Duration::from_secs(2), "picker count", || {
        app.poll_lane_count()
    });
    app.refresh_lane_picker();
    let picker = app.list_picker.as_ref().unwrap();
    assert_eq!(picker.query, "f");
    assert!(picker.selected_row().unwrap().label.contains("+1"));
}

#[test]
fn agent_lane_ignores_an_intermediate_tab_in_the_same_batch() {
    let dir = tempfile::tempdir().unwrap();
    let hist = tempfile::tempdir().unwrap();
    let root = dir.path();
    git_init_with_identity(root);
    std::fs::write(root.join("f"), "first\n").unwrap();
    git_ok(root, &["add", "."]);
    git_ok(root, &["commit", "-qm", "initial"]);
    let mut app = app_with_working_agent(root, hist.path(), "claude");
    let f = app.tree.root.join("f");
    std::thread::sleep(std::time::Duration::from_millis(10));
    std::fs::write(&f, "intermediate\n").unwrap();
    app.editor.open(&f).unwrap();
    std::fs::write(&f, "last\n").unwrap();
    attribute_agent_writes(&mut app, &[&f], &[]);
    app.diff_agent_lane_row("claude", &f);
    assert_eq!(open_diff_sides(&app).1, vec!["first"]);
}

#[test]
fn agent_lane_refuses_a_newer_index_even_if_it_differs_from_the_write() {
    let dir = tempfile::tempdir().unwrap();
    let hist = tempfile::tempdir().unwrap();
    let root = dir.path();
    git_init_with_identity(root);
    let f = root.join("f");
    std::fs::write(&f, "initial\n").unwrap();
    git_ok(root, &["add", "."]);
    git_ok(root, &["commit", "-qm", "initial"]);
    std::fs::write(&f, "mine\n").unwrap();
    git_ok(root, &["add", "."]);
    let mut app = app_with_working_agent(root, hist.path(), "claude");
    let f = app.tree.root.join("f");
    std::fs::write(&f, "agent\n").unwrap();
    git_ok(root, &["add", "."]);
    std::fs::write(&f, "more\n").unwrap();
    attribute_agent_writes(&mut app, &[&f], &[]);
    assert_eq!(lane_changes(&mut app, &f), None);
}

#[test]
fn agent_lane_settles_a_pending_read_for_its_original_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let hist = tempfile::tempdir().unwrap();
    let mut app = app_with_working_agent(dir.path(), hist.path(), "claude");
    app.agent_ledger_store = Some(hist.path().join("test-ledger.json"));
    let root = app.tree.root.clone();
    let f = root.join("fresh");
    std::fs::write(&f, "new\n").unwrap();
    let changes = BTreeSet::from([f.clone()]);
    app.attribute_writes_to_working_agents_with(&changes, &changes);
    assert!(app.agent_ledger.lane("claude")[0].pre_agent.is_pending());
    app.load_workspace(
        workspace_load::Request::Root(other.path().to_path_buf()),
        false,
        None,
    );
    app.settle_workspace_load();
    app.settle_pre_agent_reads();
    assert!(app.agent_ledger.is_empty());
    app.load_workspace(workspace_load::Request::Root(root), false, None);
    app.settle_workspace_load();
    assert_eq!(lane_changes(&mut app, &f), Some((1, 0)));
}

#[test]
fn agent_lane_skips_history_equal_to_the_agent_output_and_refuses_malformed_boms() {
    let dir = tempfile::tempdir().unwrap();
    let hist = tempfile::tempdir().unwrap();
    let mut app = app_with_working_agent(dir.path(), hist.path(), "claude");
    let f = app.tree.root.join("f");
    let g = app.tree.root.join("g");
    crate::history::record_in(hist.path(), &f, b"before\n", 100_000).unwrap();
    crate::history::record_in(hist.path(), &f, b"after\n", 200_000).unwrap();
    crate::history::record_in(hist.path(), &g, b"\xef\xbb\xbf\xe9", 100_000).unwrap();
    std::fs::write(&f, "after\n").unwrap();
    std::fs::write(&g, b"\xef\xbb\xbf\xe8").unwrap();
    attribute_agent_writes(&mut app, &[&f, &g], &[]);
    assert_eq!(lane_changes(&mut app, &f), Some((1, 1)));
    assert_eq!(lane_changes(&mut app, &g), None);
}

#[test]
fn agent_lane_preserves_history_bytes_through_a_coalesced_save() {
    let dir = tempfile::tempdir().unwrap();
    let hist = tempfile::tempdir().unwrap();
    let mut app = app_with_working_agent(dir.path(), hist.path(), "claude");
    let f = app.tree.root.join("f");
    crate::history::record_in(hist.path(), &f, b"first\n", 100_000).unwrap();
    std::fs::write(&f, "agent\n").unwrap();
    attribute_agent_writes(&mut app, &[&f], &[]);
    crate::history::record_in(hist.path(), &f, b"later\n", 101_000).unwrap();
    assert!(crate::history::snapshot_file_in(hist.path(), &f, 100_000).is_none());
    app.diff_agent_lane_row("claude", &f);
    assert_eq!(open_diff_sides(&app).1, vec!["first"]);
    assert_eq!(
        app.history_restore
            .as_ref()
            .map(|(_, t, bytes)| (*t, bytes.as_slice())),
        Some((100_000, b"first\n".as_slice()))
    );
}

fn snapshot_agent_names(app: &mut App) {
    app.snapshot_agent_directories();
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(500),
        "agent directory snapshot",
        || {
            app.pre_agent_dirs
                .as_deref()
                .is_some_and(|dirs| dirs.get().is_some())
        },
    );
}

#[test]
fn agent_lane_does_not_claim_atomic_replacements_missing_from_the_finder() {
    use notify::event::{EventKind, ModifyKind, RenameMode};
    use notify_debouncer_full::DebouncedEvent;
    let dir = tempfile::tempdir().unwrap();
    let hist = tempfile::tempdir().unwrap();
    git_init_with_identity(dir.path());
    std::fs::write(dir.path().join(".gitignore"), "ignored.txt\n").unwrap();
    for file in ["ignored.txt", "stale.txt"] {
        std::fs::write(dir.path().join(file), "old\n").unwrap();
    }
    let mut app = app_with_working_agent(dir.path(), hist.path(), "claude");
    let root = app.tree.root.clone();
    app.file_finder_index = Some(std::sync::Arc::new(Vec::new()));
    snapshot_agent_names(&mut app);
    let (tx, rx) = std::sync::mpsc::channel();
    app.fs_watch.set_test_events(rx);
    for file in ["ignored.txt", "stale.txt"] {
        let path = root.join(file);
        let temp = root.join("sibling");
        std::fs::write(&temp, "replacement\n").unwrap();
        std::fs::rename(&temp, &path).unwrap();
        tx.send(Ok(vec![DebouncedEvent::new(
            notify::Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::To)))
                .add_path(path.clone()),
            std::time::Instant::now(),
        )]))
        .unwrap();
        app.drain_fs_events();
        app.settle_pre_agent_reads();
        assert_eq!(lane_changes(&mut app, &path), None, "{file}");
    }
}

#[test]
fn agent_lane_tracks_atomic_arrivals_in_an_unborn_repository() {
    use notify::event::{EventKind, ModifyKind, RenameMode};
    use notify_debouncer_full::DebouncedEvent;
    let dir = tempfile::tempdir().unwrap();
    let hist = tempfile::tempdir().unwrap();
    git_init_with_identity(dir.path());
    let mut app = app_with_working_agent(dir.path(), hist.path(), "claude");
    let root = app.tree.root.clone();
    app.file_finder_index = None;
    snapshot_agent_names(&mut app);
    let (tx, rx) = std::sync::mpsc::channel();
    app.fs_watch.set_test_events(rx);
    let f = root.join("arrived.txt");
    let temp = root.join("sibling");
    std::fs::write(&temp, "new\n").unwrap();
    std::fs::rename(&temp, &f).unwrap();
    tx.send(Ok(vec![DebouncedEvent::new(
        notify::Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::To))).add_path(f.clone()),
        std::time::Instant::now(),
    )]))
    .unwrap();
    app.drain_fs_events();
    app.settle_pre_agent_reads();
    assert_eq!(lane_changes(&mut app, &f), Some((1, 0)));
}

#[test]
fn agent_lane_staging_an_unrelated_file_preserves_the_baseline() {
    let dir = tempfile::tempdir().unwrap();
    let hist = tempfile::tempdir().unwrap();
    git_init_with_identity(dir.path());
    std::fs::write(dir.path().join("f"), "original\n").unwrap();
    git_ok(dir.path(), &["add", "f"]);
    git_ok(dir.path(), &["commit", "-qm", "initial"]);
    let mut app = app_with_working_agent(dir.path(), hist.path(), "claude");
    let f = app.tree.root.join("f");
    std::fs::write(&f, "edited\n").unwrap();
    std::fs::write(app.tree.root.join("other"), "unrelated\n").unwrap();
    git_ok(&app.tree.root, &["add", "other"]);
    attribute_agent_writes(&mut app, &[&f], &[]);
    assert_eq!(lane_changes(&mut app, &f), Some((1, 1)));
}

#[test]
fn agent_lane_verifies_the_prior_bytes_even_in_the_same_clock_tick() {
    let dir = tempfile::tempdir().unwrap();
    let hist = tempfile::tempdir().unwrap();
    let path = dir.path().join("f");
    std::fs::write(&path, "second").unwrap();
    crate::history::record_in(hist.path(), &path, b"first", 42).unwrap();
    let read = crate::app::agents_collab::PreAgentRead {
        path,
        token: 1,
        written_hash: crate::agent_lane::content_hash(b"second"),
        before_hash: Some(crate::agent_lane::content_hash(b"first")),
        prior_millis: Some(42),
        buffer: None,
        created: false,
        cutoff: std::time::UNIX_EPOCH + std::time::Duration::from_millis(42),
    };
    let baseline =
        crate::app::agents_collab::read_pre_agent_baseline(hist.path(), dir.path(), &read);
    let crate::agent_lane::PreAgentBaseline::HistoryCopy {
        millis: 42,
        copy_millis,
    } = baseline
    else {
        panic!("expected a verified copy of the first write, got {baseline:?}");
    };
    let copy = crate::history::snapshot_file_in(dir.path(), &read.path, copy_millis).unwrap();
    assert_eq!(std::fs::read(copy).unwrap(), b"first");
}

/// #983: the prior text of a file reached by a link is found in the history
/// kept under the link too, and croft's copy of it stays found once the link
/// leads to another file.
#[cfg(unix)]
#[test]
fn agent_lane_baselines_survive_a_redirected_link() {
    let dir = tempfile::tempdir().unwrap();
    let hist = tempfile::tempdir().unwrap();
    let store = tempfile::tempdir().unwrap();
    let path = dir.path().join("link");
    std::fs::write(&path, "second").unwrap();
    crate::history::record_in(hist.path(), &path, b"first", 42).unwrap();
    std::fs::remove_file(&path).unwrap();
    for name in ["real", "other"] {
        let file = dir.path().join(name);
        std::fs::write(&file, "second").unwrap();
        crate::history::record_in(hist.path(), &file, b"not it", 42).unwrap();
    }
    std::os::unix::fs::symlink(dir.path().join("real"), &path).unwrap();
    let read = crate::app::agents_collab::PreAgentRead {
        path: path.clone(),
        token: 1,
        written_hash: crate::agent_lane::content_hash(b"second"),
        before_hash: Some(crate::agent_lane::content_hash(b"first")),
        prior_millis: Some(1),
        buffer: None,
        created: false,
        cutoff: std::time::UNIX_EPOCH + std::time::Duration::from_millis(43),
    };
    let baseline =
        crate::app::agents_collab::read_pre_agent_baseline(hist.path(), store.path(), &read);
    let crate::agent_lane::PreAgentBaseline::HistoryCopy { copy_millis, .. } = baseline else {
        panic!("expected a verified copy of the first write, got {baseline:?}");
    };
    std::fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(dir.path().join("other"), &path).unwrap();
    let copy =
        crate::history::snapshot_file_in_resolved(store.path(), &path, &path, copy_millis).unwrap();
    assert_eq!(std::fs::read(copy).unwrap(), b"first");
}

/// #345: reviewing an agent-written file records a fresh snapshot of the
/// reviewed bytes rather than adopting an older unrelated save, opens diffs
/// against that reviewed baseline, and updates `+added −removed` counts in the
/// Agent Lane sidebar across successive writes.
#[test]
fn agent_lane_review_anchors_and_diff_line_counts() {
    use crate::widgets::agent_lane::LaneRow;
    let tmp = tempfile::tempdir().unwrap();
    let hist = tempfile::tempdir().unwrap();
    let f = tmp.path().join("f.rs");
    let g = tmp.path().join("g.rs");
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.history_root = hist.path().to_path_buf();

    // Seed an unrelated older user save in local history.
    crate::history::record_in(&app.history_root, &f, b"an older user save\n", 1000).unwrap();

    let working = [String::from("claude")];
    let write = |app: &mut App, path: &Path, text: &str| {
        std::fs::write(path, text).unwrap();
        app.agent_ledger.record_write(
            path,
            crate::agent_lane::content_hash(text.as_bytes()),
            &working,
        );
    };
    let changes_of = |app: &mut App, path: &Path| {
        counted_agent_rows(app)
            .into_iter()
            .find_map(|r| match r {
                LaneRow::File {
                    path: p, changes, ..
                } if p == path => Some(changes),
                _ => None,
            })
            .expect("the file has a row")
    };

    write(&mut app, &f, "a\nb\nc\n");
    write(&mut app, &g, "new\n");
    assert_eq!(
        changes_of(&mut app, &g),
        None,
        "never reviewed: no baseline"
    );

    assert!(app.mark_agent_file_reviewed("claude", &f));
    let millis = app
        .agent_ledger
        .lane("claude")
        .iter()
        .find(|e| e.path == f)
        .and_then(|e| e.reviewed_millis)
        .expect("review recorded an anchor");
    assert_ne!(millis, 1000, "must not adopt older save");
    let snap = crate::history::snapshot_file_in(&app.history_root, &f, millis)
        .expect("anchor names an existing snapshot");
    assert_eq!(std::fs::read(&snap).unwrap(), b"a\nb\nc\n");
    assert_eq!(changes_of(&mut app, &f), Some((0, 0)));

    // Replace one line and add two: counted and diffable against reviewed baseline.
    write(&mut app, &f, "a\nB\nc\nd\ne\n");
    assert_eq!(changes_of(&mut app, &f), Some((3, 1)));
    app.diff_agent_lane_row("claude", &f);
    assert!(
        app.status.contains("since you last reviewed"),
        "{}",
        app.status
    );

    // Later write recounts afresh and paints beside the label.
    write(&mut app, &f, "a\n");
    assert_eq!(changes_of(&mut app, &f), Some((0, 2)));
    app.show_agent_lane_section();
    let screen = draw_screen(&mut app, 120, 40);
    assert!(screen.contains("f.rs  +0 −2"), "{screen}");
}

/// #345: Agent Lane sidebar UI and keyboard picker — empty commands explain
/// there is no activity, `OpenAgentLaneSection` reveals a hidden collapsed
/// section, `PickAgentLaneFile` routes Enter to the file diff, rows list
/// unreviewed files before reviewed ones relative to the workspace root, and
/// clicking a row's `●` marks it reviewed while clicking the filename opens
/// its diff without marking it.
#[test]
fn agent_lane_panel_rows_section_toggle_dot_click_and_picker() {
    use crate::widgets::agent_lane::LaneRow;
    use crate::widgets::command_palette::Command;

    let tmp = tempfile::tempdir().unwrap();
    let hist = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    let a = root.join("src/a.rs");
    let f = root.join("f.rs");
    std::fs::write(&a, "a\n").unwrap();
    std::fs::write(&f, "f\n").unwrap();
    let mut app = App::new(root).unwrap();
    app.history_root = hist.path().to_path_buf();

    // Empty state.
    assert!(app.agent_lane_panel_rows(true).is_empty());
    app.run_command(Command::OpenAgentLaneSection);
    assert!(app.status.contains("no agent"), "{}", app.status);
    app.run_command(Command::PickAgentLaneFile);
    assert_eq!(app.status, "No agent has changed a file");
    assert!(app.list_picker.is_none());

    // Record writes, hide/collapse the section, then reopen via command.
    let working = [String::from("claude")];
    app.agent_ledger
        .record_write(&a, crate::agent_lane::content_hash(b"a\n"), &working);
    app.agent_ledger
        .record_write(&f, crate::agent_lane::content_hash(b"f\n"), &working);
    if app.explorer_views.is_visible(ExplorerView::AgentLane) {
        app.toggle_explorer_view(ExplorerView::AgentLane);
    }
    assert!(app.agent_lane_panel.collapsed);
    app.run_command(Command::OpenAgentLaneSection);
    assert!(app.explorer_views.is_visible(ExplorerView::AgentLane));
    assert!(!app.agent_lane_panel.collapsed);
    assert_eq!(app.sidebar_view, SidebarView::Explorer);

    // Keyboard file picker lists agent files and routes Enter to diff_agent_lane_row.
    app.run_command(Command::PickAgentLaneFile);
    let picker = app.list_picker.as_ref().expect("a picker");
    assert_eq!(picker.rows.len(), 2);
    assert!(
        picker
            .rows
            .iter()
            .any(|r| r.label.contains("src/a.rs") && r.label.contains("(claude)")),
        "{:?}",
        picker.rows.iter().map(|r| &r.label).collect::<Vec<_>>()
    );
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(app.list_picker.is_none());
    assert!(app.status.contains("review"), "{}", app.status);

    // Marking src/a.rs reviewed sorts unreviewed f.rs first.
    app.agent_ledger
        .mark_reviewed("claude", &a, crate::agent_lane::content_hash(b"a\n"), None);
    let rows = app.agent_lane_panel_rows(true);
    assert_eq!(
        rows[0],
        LaneRow::Agent {
            name: String::from("claude"),
            unreviewed: 1
        }
    );
    let files: Vec<(String, bool)> = rows[1..]
        .iter()
        .map(|r| match r {
            LaneRow::File {
                label, unreviewed, ..
            } => (label.clone(), *unreviewed),
            other => panic!("expected file row, got {other:?}"),
        })
        .collect();
    assert_eq!(
        files,
        [
            (String::from("f.rs"), true),
            (String::from("src/a.rs"), false)
        ]
    );

    // Clicking the name opens the diff (stays unreviewed); clicking ● marks reviewed.
    let buf = draw_buffer(&mut app, 120, 40);
    let (x, y) = (0..buf.area.height)
        .find_map(|y| {
            let row: String = (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect();
            let at = row.find("● f.rs")?;
            Some((row[..at].chars().count() as u16, y))
        })
        .expect("unreviewed row is painted");
    let has_unreviewed = |app: &mut App| {
        app.agent_lane_panel_rows(true).into_iter().any(|r| {
            matches!(
                r,
                LaneRow::File {
                    unreviewed: true,
                    ..
                }
            )
        })
    };
    assert!(has_unreviewed(&mut app));
    left_click(&mut app, x + 3, y);
    assert!(has_unreviewed(&mut app), "{}", app.status);
    left_click(&mut app, x, y);
    assert!(!has_unreviewed(&mut app), "{}", app.status);
    assert!(app.status.contains("f.rs: reviewed"), "{}", app.status);
}

/// #345: the agent review queue, and what was marked reviewed, survive a
/// restart and a re-root away and back; the Explorer's dots come back too,
/// and forgetting the last lane prunes the persisted workspace entry.
#[test]
fn the_agent_review_queue_survives_a_restart_and_a_reroot() {
    let tmp = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let store_dir = tempfile::tempdir().unwrap();
    let store = store_dir.path().join("agent_lane.json");
    let root = tmp.path().canonicalize().unwrap();
    let (a, b) = (root.join("a.rs"), root.join("b.rs"));
    std::fs::write(&a, "a").unwrap();
    std::fs::write(&b, "b").unwrap();
    let working = [String::from("claude")];

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.agent_ledger_store = Some(store.clone());
    app.agent_ledger.record_write(&a, 1, &working);
    app.agent_ledger.record_write(&b, 2, &working);
    app.agent_ledger.mark_reviewed("claude", &b, 2, None);
    app.persist_agent_ledger(true);
    drop(app);

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.agent_ledger_store = Some(store.clone());
    app.agent_ledger = app.load_agent_ledger(&root);
    app.sync_agent_lane_decorations();
    assert!(app.agent_ledger.is_unreviewed(&a), "queue came back");
    assert!(!app.agent_ledger.is_unreviewed(&b), "b stays reviewed");
    assert!(app.tree.agent_touched.contains(&a), "Explorer dot restored");

    app.change_workspace_root(other.path().to_path_buf());
    app.settle_workspace_load();
    assert!(app.agent_ledger.is_empty());
    app.change_workspace_root(tmp.path().to_path_buf());
    app.settle_workspace_load();
    assert!(app.agent_ledger.is_unreviewed(&a));

    app.agent_ledger.mark_reviewed("claude", &a, 1, None);
    app.agent_ledger.forget("claude");
    app.persist_agent_ledger(true);
    let saved = std::fs::read_to_string(&store).unwrap();
    assert!(!saved.contains(&root.display().to_string()), "{saved}");
}

/// Worktree lane creation and chord (#348): `Cmd+K Shift+L`/`l` opens the new
/// lane prompt while plain `l` still folds; creating a lane with a configured
/// agent runs its launch line in a named worktree pane and persists the
/// canonical lane record; missing `lane_agent` or missing launch line falls
/// back to a plain shell with an explanatory status.
#[test]
fn worktree_lane_creation_agent_launch_fallback_and_chord() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_lane_repo(&repo);
    let mut app = App::new(repo).unwrap();
    app.terminal_session_path = tmp.path().join("sessions.json");

    // Chord routing: Shift+L / Shift+l asks for a new lane; plain l still folds.
    for ch in ['L', 'l'] {
        assert!(app.handle_cmd_k_chord(key(KeyCode::Char(ch), KeyModifiers::SHIFT)));
        assert_eq!(
            app.input_prompt.as_ref().map(|p| p.purpose.clone()),
            Some(crate::widgets::input_prompt::InputPurpose::NewWorktreeLane)
        );
        app.close_input_prompt();
    }
    assert!(app.handle_cmd_k_chord(key(KeyCode::Char('l'), KeyModifiers::NONE)));
    assert!(app.input_prompt.is_none());

    // Configured agent launches inside the new worktree pane and saves cleanly.
    app.agents = crate::agents::AgentTable::from_json(
        r#"[{ "name": "probe", "launch": "printf '%s%s\\n' 'croft-lane' '-seated-1'" }]"#,
    );
    app.lane_agent = Some(String::from("Probe"));
    let before = app.terminals.len();
    app.create_worktree_lane("fix login");
    // Its pane does not wait for the folder, whose load can be cancelled.
    assert!(app.workspace_load.is_some());
    assert_eq!(app.terminals.len(), before + 1);
    app.settle_workspace_load();
    let lane = tmp.path().join("repo-fix-login");
    assert!(lane.is_dir(), "worktree exists: {}", app.status);
    assert!(app.roots.iter().any(|r| r == lane.canonicalize().unwrap()));
    assert_eq!(app.terminals.len(), before + 1);
    let pane = &app.terminals[app.active_terminal];
    assert_eq!(pane.manual_name(), Some("Lane: fix-login"));
    let rec = app
        .lane_panes
        .get(&pane.uid())
        .expect("pane recorded as lane");
    assert_eq!(rec.branch, "agent/fix-login");
    assert_eq!(rec.agent.as_deref(), Some("probe"));
    assert!(app.status.contains("probe started"), "{}", app.status);
    let budget = crate::test_budget::spawn_budget(crate::test_budget::tests::TERMINAL_PROBE_BASE);
    let started = std::time::Instant::now();
    while started.elapsed() < budget
        && !app.terminals[app.active_terminal]
            .visible_text()
            .contains("croft-lane-seated-1")
    {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        app.terminals[app.active_terminal]
            .visible_text()
            .contains("croft-lane-seated-1"),
        "launch line ran; screen:\n{}",
        app.terminals[app.active_terminal].visible_text()
    );
    let saved = crate::terminal_session::load(&app.terminal_session_path);
    let root_key = app.workspace_root().display().to_string();
    let lanes: Vec<_> = saved[&root_key]
        .panes
        .iter()
        .filter_map(|p| p.lane.clone())
        .collect();
    assert_eq!(lanes.len(), 1, "{saved:?}");
    assert_eq!(lanes[0].agent.as_deref(), Some("probe"));
    assert_eq!(
        std::path::Path::new(&lanes[0].path),
        lane.canonicalize().unwrap()
    );

    // No lane_agent configured -> plain shell and guidance status.
    app.lane_agent = None;
    app.create_worktree_lane("docs");
    app.settle_workspace_load();
    let pane = &app.terminals[app.active_terminal];
    assert_eq!(pane.manual_name(), Some("Lane: docs"));
    assert_eq!(app.lane_panes[&pane.uid()].agent, None);
    assert!(app.status.contains("set lane_agent"), "{}", app.status);

    // Agent configured without a launch line -> plain shell and specific gap status.
    app.agents = crate::agents::AgentTable::from_json(r#"[{ "name": "mute" }]"#);
    app.lane_agent = Some(String::from("mute"));
    app.create_worktree_lane("tests");
    app.settle_workspace_load();
    let pane = &app.terminals[app.active_terminal];
    assert_eq!(pane.manual_name(), Some("Lane: tests"));
    assert_eq!(app.lane_panes[&pane.uid()].agent, None);
    assert!(
        app.status.contains("no launch line for \"mute\""),
        "{}",
        app.status
    );
}

/// Worktree lane session restore (#348, #1458): local launch drops a lane
/// whose worktree vanished, keeps an existing lane while dropping plain panes,
/// and respawn restore re-registers live lanes, launches agents inside the
/// lane worktree (even if saved cwd drifted elsewhere or vanished), and
/// demotes a vanished lane to an ordinary pane without typing its launch line.
#[test]
fn worktree_lane_session_restore_local_and_respawn() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_lane_repo(&repo);
    let session = tmp.path().join("sessions.json");
    let lane_dir = tmp.path().join("repo-fix-login");
    std::fs::create_dir_all(&lane_dir).unwrap();
    let elsewhere = tmp.path().join("notes");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let vanished = lane_dir.join("scratch");
    let root_key = repo.display().to_string();

    let mut app = App::new(repo).unwrap();
    app.terminal_session_path = session.clone();

    // Local launch drops a lane whose worktree is gone, keeping default shell.
    let gone_rec = crate::terminal_session::SessionRecord {
        panes: vec![crate::terminal_session::PaneRecord {
            host: None,
            cwd: root_key.clone(),
            name: Some(String::from("Lane: gone")),
            transcript: Vec::new(),
            lane: Some(crate::terminal_session::LaneRecord {
                path: tmp.path().join("repo-gone").display().to_string(),
                branch: String::from("agent/gone"),
                agent: None,
                base: None,
                launch_owed: false,
            }),
        }],
        active: 0,
    };
    crate::terminal_session::save_for_root(&session, &root_key, gone_rec).unwrap();
    app.restore_terminal_session_with(false);
    assert_eq!(app.terminals.len(), 1);
    assert_eq!(app.terminals[0].manual_name(), None);
    assert!(app.lane_panes.is_empty());

    // Local launch drops plain panes beside a live lane and focuses the lane.
    let local_rec = crate::terminal_session::SessionRecord {
        panes: vec![
            crate::terminal_session::PaneRecord {
                host: None,
                cwd: root_key.clone(),
                name: Some(String::from("plain")),
                transcript: Vec::new(),
                lane: None,
            },
            crate::terminal_session::PaneRecord {
                host: None,
                cwd: lane_dir.display().to_string(),
                name: Some(String::from("Lane: fix-login")),
                transcript: Vec::new(),
                lane: Some(crate::terminal_session::LaneRecord {
                    path: lane_dir.display().to_string(),
                    branch: String::from("agent/fix-login"),
                    agent: None,
                    base: None,
                    launch_owed: false,
                }),
            },
        ],
        active: 1,
    };
    crate::terminal_session::save_for_root(&session, &root_key, local_rec).unwrap();
    app.restore_terminal_session_with(false);
    assert_eq!(app.terminals.len(), 1, "only the lane comes back");
    assert_eq!(app.terminals[0].manual_name(), Some("Lane: fix-login"));
    assert_eq!(
        app.lane_panes
            .get(&app.terminals[0].uid())
            .map(|l| l.branch.as_str()),
        Some("agent/fix-login")
    );
    assert_eq!(app.active_terminal, 0);

    // Respawn restore seats lane agents in the lane worktree regardless of
    // drifted or vanished saved cwd, and leaves vanished-worktree lanes plain.
    let lane_rec = |agent: &str| crate::terminal_session::LaneRecord {
        path: lane_dir.display().to_string(),
        branch: String::from("agent/fix-login"),
        agent: Some(String::from(agent)),
        base: None,
        launch_owed: false,
    };
    let respawn_rec = crate::terminal_session::SessionRecord {
        panes: vec![
            crate::terminal_session::PaneRecord {
                host: None,
                cwd: root_key.clone(),
                name: None,
                transcript: Vec::new(),
                lane: None,
            },
            crate::terminal_session::PaneRecord {
                host: None,
                cwd: elsewhere.display().to_string(),
                name: Some(String::from("Lane: fix-login")),
                transcript: Vec::new(),
                lane: Some(lane_rec("probe-a")),
            },
            crate::terminal_session::PaneRecord {
                host: None,
                cwd: vanished.display().to_string(),
                name: Some(String::from("Lane: fix-login")),
                transcript: Vec::new(),
                lane: Some(lane_rec("probe-b")),
            },
            crate::terminal_session::PaneRecord {
                host: None,
                cwd: root_key.clone(),
                name: Some(String::from("Lane: gone")),
                transcript: Vec::new(),
                lane: Some(crate::terminal_session::LaneRecord {
                    path: tmp.path().join("repo-gone").display().to_string(),
                    branch: String::from("agent/gone"),
                    agent: Some(String::from("probe-c")),
                    base: None,
                    launch_owed: false,
                }),
            },
        ],
        active: 1,
    };
    crate::terminal_session::save_for_root(&session, &root_key, respawn_rec).unwrap();
    app.agents = crate::agents::AgentTable::from_json(
        r#"[
          { "name": "probe-a", "launch": "printf '%s%s\\n' 'croft-seat' \"-a:$(pwd)\"" },
          { "name": "probe-b", "launch": "printf '%s%s\\n' 'croft-seat' \"-b:$(pwd)\"" },
          { "name": "probe-c", "launch": "printf '%s%s\\n' 'croft-seat' '-c-bad'" }
        ]"#,
    );
    app.restore_terminal_session_with(true);
    // The agents wait for the lane to be a workspace root.
    app.add_workspace_folder(lane_dir.clone());
    app.settle_workspace_load();
    assert_eq!(app.terminals.len(), 4);
    assert_eq!(app.active_terminal, 1);
    assert_eq!(
        app.lane_panes
            .get(&app.terminals[1].uid())
            .map(|l| l.branch.as_str()),
        Some("agent/fix-login")
    );
    assert!(app.lane_panes.contains_key(&app.terminals[2].uid()));
    assert!(
        !app.lane_panes.contains_key(&app.terminals[3].uid()),
        "vanished worktree is not restored as a lane"
    );

    let lane_canon = lane_dir.canonicalize().unwrap().display().to_string();
    let budget = crate::test_budget::spawn_budget(crate::test_budget::tests::TERMINAL_PROBE_BASE);
    let started = std::time::Instant::now();
    let has_tag = |app: &App, idx: usize, tag: &str| {
        app.terminals[idx]
            .visible_text()
            .contains(&format!("croft-seat-{tag}:"))
    };
    while started.elapsed() < budget && !(has_tag(&app, 1, "a") && has_tag(&app, 2, "b")) {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    for (idx, tag) in [(1, "a"), (2, "b")] {
        let screen = app.terminals[idx].visible_text();
        let line = screen
            .lines()
            .find(|l| l.contains(&format!("croft-seat-{tag}:")))
            .unwrap_or_else(|| panic!("probe {tag} never printed cwd:\n{screen}"));
        assert!(
            line.trim_end().ends_with(&lane_canon)
                || line.trim_end().ends_with(&lane_dir.display().to_string()),
            "agent {tag} must be seated in the lane, got: {line:?}"
        );
    }
    assert!(
        !app.terminals[3].visible_text().contains("croft-seat-c-bad"),
        "nothing typed into pane whose lane worktree vanished"
    );
}

/// Closing a worktree lane (#348, #1050): refuses while a spreadsheet cell
/// edit is pending or while a tab in any split group (even unfocused) has
/// unsaved edits; once clean, removes the worktree and root, closes saved lane
/// tabs across all groups (folding empty groups away), and parks the lane pane
/// through the undoable close path.
#[test]
fn closing_a_lane_guards_dirty_tabs_and_sheets_then_closes_clean_tabs_and_pane() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_lane_repo(&repo);
    std::fs::write(repo.join("stock.csv"), "item,qty\nbolt,4\n").unwrap();
    git_ok(&repo, &["add", "."]);
    git_ok(&repo, &["commit", "-q", "-m", "stock"]);

    let mut app = App::new(repo.clone()).unwrap();
    app.terminal_session_path = tmp.path().join("sessions.json");
    app.lane_agent = None;
    app.create_worktree_lane("fix login");
    app.settle_workspace_load();
    let lane = tmp.path().join("repo-fix-login").canonicalize().unwrap();
    let main_file = repo.canonicalize().unwrap().join("seed.txt");
    let lane_uid = app.terminals[app.active_terminal].uid();
    assert_eq!(app.terminals.len(), 2);

    // Pending spreadsheet cell edit blocks closing the lane.
    let csv = lane.join("stock.csv");
    app.editor.open_pinned(&csv).unwrap();
    app.handle_sheet_key(key(KeyCode::Right, KeyModifiers::NONE));
    type_into_sheet(&mut app, "40");
    assert!(app.editor.sheet_pending_cell().is_some());
    app.active_scm_root = lane.clone();
    app.close_worktree_lane();
    assert_eq!(
        app.status,
        "Keeping the lane: stock.csv has unsaved changes \u{2014} save or revert first"
    );
    assert!(csv.exists());
    assert!(app.editor.sheet_pending_cell().is_some());
    app.handle_sheet_key(key(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.editor.sheet_pending_cell().is_none());
    app.editor.close_active();

    // Unsaved edit in an UNFOCUSED split group also blocks closing the lane (#1050).
    let lane_file = lane.join("seed.txt");
    app.editor.open_pinned(&lane_file).unwrap();
    app.editor.insert_str("edited ");
    app.split_editor();
    app.editor.open_pinned(&main_file).unwrap();
    // A split inherits the edits. Close that duplicate to keep this
    // exercise specific to the lane tab in the unfocused group.
    let shared = app.editor.find_buffer_tab(&lane_file).unwrap();
    app.request_close_tab(shared);
    assert!(!app.editor.editors.iter().any(|e| e.dirty));
    app.active_scm_root = lane.clone();
    app.close_worktree_lane();
    assert_eq!(
        app.status,
        "Keeping the lane: seed.txt has unsaved changes \u{2014} save or revert first"
    );
    assert!(lane_file.exists());
    assert!(app.roots.iter().any(|r| r == lane));
    assert_eq!(app.terminals.len(), 2);
    {
        let tab = app
            .editor_layout
            .inactive_groups_mut()
            .next()
            .unwrap()
            .editors
            .iter_mut()
            .find(|e| e.path.as_deref() == Some(lane_file.as_path()))
            .unwrap();
        assert!(tab.dirty && tab.lines[0] == "edited one");
        // Mark clean so the unfocused group now holds only the saved lane tab.
        tab.dirty = false;
        tab.lines[0] = String::from("one");
    }

    // Now closing succeeds: worktree/root gone, unfocused group folded away,
    // main tab preserved, and lane pane closed through the undoable path.
    assert_eq!(app.editor_layout.inactive_groups().count(), 1);
    app.active_scm_root = lane.clone();
    app.close_worktree_lane();
    assert!(!lane.exists(), "worktree gone: {}", app.status);
    assert!(!app.roots.iter().any(|r| r == lane));
    assert!(
        app.editor_layout.inactive_groups().next().is_none(),
        "group showing only the lane folded away"
    );
    let open: Vec<PathBuf> = app
        .editor
        .editors
        .iter()
        .filter_map(|e| e.path.clone())
        .collect();
    assert_eq!(open, [main_file]);
    assert_eq!(app.terminals.len(), 1, "{}", app.status);
    assert!(!app.terminals.iter().any(|t| t.uid() == lane_uid));
    assert!(app.lane_panes.is_empty());
    assert!(
        app.closed_terminals
            .iter()
            .any(|c| c.term.uid() == lane_uid),
        "lane pane went through undoable close"
    );
    assert!(app.status.contains("closed its pane"), "{}", app.status);
}

/// Lane pane detachment and last-pane replacement (#348): closing a lane pane
/// directly drops its lane membership even after undo-reopen, and closing a
/// lane whose pane is the last terminal opens a replacement shell in the
/// primary root before parking the lane pane.
#[test]
fn closing_a_lane_last_pane_replacement_and_reopened_pane_detachment() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_lane_repo(&repo);
    let mut app = App::new(repo.clone()).unwrap();
    app.terminal_session_path = tmp.path().join("sessions.json");
    app.lane_agent = None;

    // Closing a lane pane directly drops its lane association even when reopened.
    app.create_worktree_lane("fix login");
    app.settle_workspace_load();
    let uid = app.terminals[app.active_terminal].uid();
    assert!(app.lane_panes.contains_key(&uid));
    assert!(app.close_active_terminal());
    assert!(app.lane_panes.is_empty());
    app.undo_close_terminal();
    assert!(app.terminals.iter().any(|t| t.uid() == uid));
    assert!(
        app.lane_panes.is_empty(),
        "reopened pane is not re-associated as a lane"
    );
    assert!(app.close_active_terminal());

    // Closing a lane whose pane is the only terminal spawns a primary-root replacement.
    app.create_worktree_lane("solo");
    app.settle_workspace_load();
    assert!(app.close_terminal_at(0));
    assert_eq!(app.terminals.len(), 1);
    let lane_uid = app.terminals[0].uid();
    assert_eq!(app.terminals[0].manual_name(), Some("Lane: solo"));
    let lane = tmp.path().join("repo-solo").canonicalize().unwrap();
    app.active_scm_root = lane.clone();
    app.close_worktree_lane();
    assert!(!lane.exists(), "{}", app.status);
    assert_eq!(app.terminals.len(), 1);
    assert_ne!(app.terminals[0].uid(), lane_uid);
    assert_eq!(app.terminals[0].manual_name(), None);
    assert!(app.lane_panes.is_empty());
    assert!(
        app.closed_terminals
            .iter()
            .any(|c| c.term.uid() == lane_uid)
    );
    assert!(app.status.contains("closed its pane"), "{}", app.status);

    app.terminals[0].write_input(b"printf '%s%s\\n' 'croft-repl' \"-at:$(pwd)\"\r");
    let budget = crate::test_budget::spawn_budget(crate::test_budget::tests::TERMINAL_PROBE_BASE);
    let started = std::time::Instant::now();
    while started.elapsed() < budget && !app.terminals[0].visible_text().contains("croft-repl-at:")
    {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let screen = app.terminals[0].visible_text();
    let line = screen
        .lines()
        .find(|l| l.contains("croft-repl-at:"))
        .unwrap_or_else(|| panic!("replacement shell never answered;\n{screen}"));
    let repo_canon = repo.canonicalize().unwrap().display().to_string();
    assert!(
        line.trim_end().ends_with(&repo_canon)
            || line.trim_end().ends_with(&repo.display().to_string()),
        "replacement sits in primary root, got: {line:?}"
    );
}

/// Worktree lane badges and duplicate-branch disambiguation (#348): root
/// badges render branch/configured/seated forms, disappear on close, prefer a
/// seated pane over a plain sibling in any uid order, and two lanes sharing a
/// branch name fall back to their folder labels until only one remains.
#[test]
fn lane_root_badges_seat_precedence_and_duplicate_branch_disambiguation() {
    use crate::agents::{AgentLane, AgentStatus};

    let seated = AgentLane {
        name: String::from("claude"),
        status: AgentStatus::Waiting,
    };
    assert_eq!(
        lane_root_badge("agent/fix-login", Some(&seated), Some("claude")),
        "agent/fix-login \u{b7} \u{25c6} claude \u{25d0}"
    );
    assert_eq!(
        lane_root_badge("agent/fix-login", None, Some("claude")),
        "agent/fix-login \u{b7} claude"
    );
    assert_eq!(lane_root_badge("agent/docs", None, None), "agent/docs");

    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    init_lane_repo(&repo);
    let mut app = App::new(repo).unwrap();
    app.terminal_session_path = tmp.path().join("sessions.json");

    // Plain-shell lane shows branch badge, primary gets none, close clears it.
    app.lane_agent = None;
    app.create_worktree_lane("docs");
    app.settle_workspace_load();
    app.sync_lane_root_badges();
    let docs_lane = tmp.path().join("repo-docs").canonicalize().unwrap();
    assert_eq!(
        app.tree.root_badges.get(&docs_lane).map(String::as_str),
        Some("agent/docs")
    );
    assert!(!app.tree.root_badges.contains_key(app.roots.primary()));
    app.active_scm_root = docs_lane;
    app.close_worktree_lane();
    app.sync_lane_root_badges();
    assert!(app.tree.root_badges.is_empty());

    // Configured agent badge follows the seat and outranks a plain sibling in either uid order.
    app.agents =
        crate::agents::AgentTable::from_json(r#"[{ "name": "claude", "launch": "true" }]"#);
    app.lane_agent = Some(String::from("claude"));
    app.create_worktree_lane("fix login");
    app.settle_workspace_load();
    let lane = tmp.path().join("repo-fix-login").canonicalize().unwrap();
    let idx = app.active_terminal;
    app.sync_lane_root_badges();
    assert_eq!(
        app.tree.root_badges.get(&lane).map(String::as_str),
        Some("agent/fix-login \u{b7} claude")
    );
    app.terminals[idx].set_agent(Some(AgentLane {
        name: String::from("claude"),
        status: AgentStatus::Working,
    }));
    app.sync_lane_root_badges();
    assert_eq!(
        app.tree.root_badges.get(&lane).map(String::as_str),
        Some("agent/fix-login \u{b7} \u{25c6} claude \u{25cf}")
    );

    let plain = crate::widgets::terminal::PtyTerminal::new(&lane).unwrap();
    let second_uid = plain.uid();
    assert!(app.terminals[idx].uid() < second_uid);
    app.lane_panes.insert(
        second_uid,
        crate::terminal_session::LaneRecord {
            path: lane.display().to_string(),
            branch: String::from("agent/fix-login"),
            agent: None,
            base: None,
            launch_owed: false,
        },
    );
    app.terminals.push(plain);
    let last = app.terminals.len() - 1;
    app.sync_lane_root_badges();
    assert_eq!(
        app.tree.root_badges.get(&lane).map(String::as_str),
        Some("agent/fix-login \u{b7} \u{25c6} claude \u{25cf}")
    );
    app.terminals[idx].set_agent(None);
    app.terminals[last].set_agent(Some(AgentLane {
        name: String::from("claude"),
        status: AgentStatus::Idle,
    }));
    app.sync_lane_root_badges();
    assert_eq!(
        app.tree.root_badges.get(&lane).map(String::as_str),
        Some("agent/fix-login \u{b7} \u{25c6} claude \u{25cb}")
    );
    app.terminals[last].set_agent(None);
    app.sync_lane_root_badges();
    assert_eq!(
        app.tree.root_badges.get(&lane).map(String::as_str),
        Some("agent/fix-login \u{b7} claude")
    );

    // Two lanes sharing a branch fall back to folder labels until unique again.
    let one = tmp.path().join("one-fix");
    let two = tmp.path().join("two-fix");
    for dir in [&one, &two] {
        std::fs::create_dir_all(dir).unwrap();
        app.add_workspace_folder(dir.clone());
        app.settle_workspace_load();
    }
    let (one, two) = (one.canonicalize().unwrap(), two.canonicalize().unwrap());
    for (i, dir) in [(0u64, &one), (1, &two)] {
        app.lane_panes.insert(
            1000 + i,
            crate::terminal_session::LaneRecord {
                path: dir.display().to_string(),
                branch: String::from("agent/fix"),
                agent: None,
                base: None,
                launch_owed: false,
            },
        );
    }
    let working = [String::from("claude")];
    app.agent_ledger
        .record_write(&one.join("a.rs"), 1, &working);
    app.agent_ledger
        .record_write(&two.join("b.rs"), 2, &working);
    let row = app.agent_lane_rows().remove(0);
    assert!(!row.contains("agent/fix"), "shared branch omitted: {row}");
    assert!(
        row.contains("one-fix 1") && row.contains("two-fix 1"),
        "{row}"
    );
    app.lane_panes.remove(&1001);
    let row = app.agent_lane_rows().remove(0);
    assert!(row.contains("agent/fix 1"), "{row}");
}

/// #1368: the agent hook socket creates a missing sessions directory on bind
/// so first-time launches serve hooks, and bind errors explain why except
/// `AddrInUse` (another croft already serving the workspace).
#[test]
fn agent_hook_socket_binds_without_sessions_dir_and_reports_errors() {
    let gone = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "Permission denied");
    assert_eq!(
        crate::app::hook_bind_status(&gone).as_deref(),
        Some("Agent edit approvals are unavailable: Permission denied")
    );
    let taken = std::io::Error::new(std::io::ErrorKind::AddrInUse, "already served");
    assert_eq!(crate::app::hook_bind_status(&taken), None);

    let home = tempfile::tempdir().unwrap();
    let _cache =
        crate::paths::CacheDirForThisTestThread::set(&home.path().join(".cache").join("croft"));
    let ws = home.path().join("w");
    std::fs::create_dir_all(&ws).unwrap();
    assert!(!crate::session::sessions_dir().exists());
    let _listener = crate::agent_approval::bind(&ws).expect("hook socket binds");
    assert!(crate::agent_hook::connect_croft(&ws).is_some());
}

// ---- Inline AI suggestions (#607) ----

/// A one-shot fake `/v1/messages`: answers the first request with `text`
/// and hands back the raw request it read.
fn fake_messages_endpoint(text: &'static str) -> (String, std::sync::mpsc::Receiver<String>) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let mut buf = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            let n = stream.read(&mut chunk).unwrap_or(0);
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
            let s = String::from_utf8_lossy(&buf).to_string();
            if let Some(h) = s.find("\r\n\r\n") {
                let len = s[..h]
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                    })
                    .unwrap_or(0);
                if buf.len() >= h + 4 + len {
                    break;
                }
            }
        }
        let body = serde_json::json!({"stop_reason": "end_turn", "content": [{"type": "text", "text": text}]}).to_string();
        let _ = write!(
            stream,
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = tx.send(String::from_utf8_lossy(&buf).to_string());
    });
    (url, rx)
}

/// An app with `a.rs` open at the end of `let x = `, typing paused, and
/// inline suggestions on from a model whose worker is `worker`.
fn app_paused_for_inline(tmp: &Path, worker: crate::inline_complete::Worker) -> App {
    let mut app = app_with_open_file(tmp, "a.rs", "let x = \n");
    app.inline_config = Some(crate::inline_complete::Config {
        backend: crate::inline_complete::Backend::Claude {
            base_url: String::from("http://127.0.0.1:1"),
            api_key: String::from("test-key"),
        },
        model: String::from("claude-opus-5"),
    });
    app.inline_worker = Some(worker);
    app.inline_enabled = true;
    app.editor.cursor_row = 0;
    app.editor.cursor_col = 8;
    app.editor.last_edit_at = Some(std::time::Instant::now() - std::time::Duration::from_secs(2));
    app
}

/// Type `text` at the end of the line and let the pause pass.
fn type_and_pause(app: &mut App, text: &str) {
    app.editor.lines[0].push_str(text);
    app.editor.cursor_col = app.editor.lines[0].chars().count();
    app.editor.edit_seq += 1;
    app.editor.last_edit_at = Some(std::time::Instant::now() - std::time::Duration::from_secs(2));
}

/// Tick inline suggestions until `done`, within a load-scaled five seconds.
fn tick_inline_until(app: &mut App, what: &str, mut done: impl FnMut(&App) -> bool) {
    crate::test_budget::await_spawned(std::time::Duration::from_secs(5), what, || {
        app.tick_inline_complete();
        done(app)
    });
}

#[test]
fn a_local_only_record_stops_a_cached_cloud_job_before_submission() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_paused_for_inline(tmp.path(), crate::inline_complete::Worker::spawn());
    app.pair.record_path = tmp.path().join("local.pair.json");
    let local = crate::session::PairRecord {
        model: Some("test".into()),
        name: "navigator".into(),
        enabled: true,
        task: None,
        provider: Some("local".into()),
        base_url: Some("http://localhost:11434".into()),
        context: None,
        tuning: crate::session::PairTuning {
            api: Some("openai".into()),
            ..Default::default()
        },
    };
    crate::session::write_pair_record(&app.pair.record_path, &local).unwrap();
    let before = app.inline_next_id;
    app.tick_inline_complete();
    assert_eq!(app.inline_next_id, before);
    assert!(app.inline_config.is_none());
    assert!(app.inline_job.is_none());
}

/// Inline completion HTTP lifecycle (#607): after a pause, a Claude request
/// carries headers and `<CURSOR>`, Tab accepts the ghost text, and a failed
/// request is not re-asked while the caret stays put.
#[test]
fn inline_suggestion_http_request_accept_and_failure_suppression() {
    let (url, requests) = fake_messages_endpoint("1 + 1;");
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_paused_for_inline(tmp.path(), crate::inline_complete::Worker::spawn());
    app.inline_config = Some(crate::inline_complete::Config {
        backend: crate::inline_complete::Backend::Claude {
            base_url: url,
            api_key: String::from("test-key"),
        },
        model: String::from("claude-opus-5"),
    });

    tick_inline_until(&mut app, "inline suggestion to land", |app| {
        app.editor.live_ghost().is_some()
    });
    assert_eq!(app.editor.live_ghost(), Some("1 + 1;"));
    let req = requests
        .recv_timeout(std::time::Duration::from_secs(5))
        .unwrap();
    assert!(req.contains("x-api-key: test-key"), "{req}");
    assert!(req.contains("anthropic-version: 2023-06-01"));
    assert!(req.contains("let x = <CURSOR>"), "{req}");
    app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.lines[0], "let x = 1 + 1;");
    assert!(app.editor.live_ghost().is_none());

    // Switch to an unreachable endpoint and pause at a new caret: only one request is sent.
    app.inline_config = Some(crate::inline_complete::Config {
        backend: crate::inline_complete::Backend::Claude {
            base_url: String::from("http://127.0.0.1:1"),
            api_key: String::from("test-key"),
        },
        model: String::from("claude-opus-5"),
    });
    type_and_pause(&mut app, " ");
    let first = app.inline_next_id;
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
    while std::time::Instant::now() < deadline {
        app.tick_inline_complete();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(app.inline_next_id - first, 1, "one request for one caret");
}

/// #2598, #2601: inline completion worker crash recovery — a single crash
/// restarts without resending the crashed request and serves the next pause,
/// two crashes stop the worker with a one-time notice until turned back on,
/// and turning suggestions on after an unseen second crash also recovers.
#[test]
fn inline_worker_crash_recovery_double_crash_stop_and_unseen_crash_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_paused_for_inline(
        tmp.path(),
        crate::inline_complete::Worker::crashing(1, "1 + 1;"),
    );

    // Single crash: crashed request is not resent; next pause gets its suggestion.
    let first = app.inline_next_id;
    tick_inline_until(&mut app, "first crash to be read", |app| {
        app.inline_job.is_none() && app.inline_next_id > first
    });
    for _ in 0..20 {
        app.tick_inline_complete();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(app.inline_next_id - first, 1, "crashed request not resent");
    type_and_pause(&mut app, "y");
    tick_inline_until(&mut app, "suggestion after crash", |app| {
        app.editor.live_ghost().is_some()
    });
    assert_eq!(app.editor.live_ghost(), Some("1 + 1;"));

    // Two crashes: stops with a single notice, sends nothing more, recovers on turn_inline_model_on.
    app.inline_worker = Some(crate::inline_complete::Worker::crashing(2, "1 + 1;"));
    app.editor.ghost = None;
    app.status.clear();
    type_and_pause(&mut app, "a");
    let before = app.inline_next_id;
    tick_inline_until(&mut app, "first of two crashes to be read", |app| {
        app.inline_job.is_none() && app.inline_next_id > before
    });
    type_and_pause(&mut app, "b");
    tick_inline_until(&mut app, "worker to stop", |app| {
        app.status == INLINE_SUGGESTIONS_STOPPED
    });
    app.status.clear();
    let asked = app.inline_next_id;
    type_and_pause(&mut app, "c");
    app.tick_inline_complete();
    assert_eq!(app.status, "", "stopped notice printed once");
    assert_eq!(app.inline_next_id, asked, "nothing sent to stopped worker");
    let config = app.inline_config.clone().unwrap();
    app.turn_inline_model_on(config.clone());
    tick_inline_until(&mut app, "suggestion after restart", |app| {
        app.editor.live_ghost().is_some()
    });

    // Unseen second crash (#2601): toggling off and turning on restarts cleanly.
    app.inline_worker = Some(crate::inline_complete::Worker::crashing(2, "1 + 1;"));
    app.editor.ghost = None;
    app.status.clear();
    let thread_ends = |app: &mut App| {
        crate::test_budget::await_spawned(
            std::time::Duration::from_secs(5),
            "the worker's thread to end",
            || app.inline_worker.as_mut().unwrap().has_ended(),
        );
    };
    type_and_pause(&mut app, "d");
    app.tick_inline_complete();
    thread_ends(&mut app);
    app.tick_inline_complete(); // sees first crash
    type_and_pause(&mut app, "e");
    app.tick_inline_complete();
    thread_ends(&mut app); // second crash unseen by tick
    app.toggle_inline_suggestions();
    app.turn_inline_model_on(config);
    type_and_pause(&mut app, "f");
    tick_inline_until(&mut app, "suggestion after unseen crash restart", |app| {
        app.editor.live_ghost().is_some()
    });
    assert_ne!(app.status, INLINE_SUGGESTIONS_STOPPED);
}

/// The issue's file (#1625) with the caret at the end of `def add(a, b):`
/// and the stub's suggestion live there.
fn app_with_body_suggestion(tmp: &std::path::Path) -> App {
    let mut app = app_with_open_file(tmp, "m.py", "def add(a, b):\n\n\nprint(add(1, 2))\n");
    app.editor.cursor_row = 0;
    app.editor.cursor_col = 14;
    let seq = app.editor.edit_seq;
    app.editor.ghost = Some(Ghost::insert(
        0,
        14,
        seq,
        String::from("\n    total = a + b\n    return total"),
    ));
    app
}

/// [`draw_screen`] as rows: draws `app` at `w` x `h`, one string per row.
fn draw_screen_rows(app: &mut App, w: u16, h: u16) -> Vec<String> {
    draw_screen(app, w, h).lines().map(str::to_string).collect()
}

/// Multi-line inline suggestions (#607, #1625): paints every line under the
/// caret without mutating the buffer, counts overflow lines when taller than
/// the pane, accepts word-by-word (`Ctrl+Right`) and line-by-line
/// (`Ctrl+Down`), suppresses re-request after `Esc` on a partial take, keeps
/// plain word motion when no ghost is live, and dismisses or stales ghosts on
/// `Esc` and typing.
#[test]
fn multiline_inline_suggestion_rendering_partial_accept_and_staleness() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_body_suggestion(tmp.path());
    app.inline_config = Some(crate::inline_complete::Config {
        backend: crate::inline_complete::Backend::Claude {
            base_url: String::from("http://127.0.0.1:1"),
            api_key: String::from("test-key"),
        },
        model: String::from("claude-opus-5"),
    });
    app.inline_worker = Some(crate::inline_complete::Worker::spawn());
    app.inline_enabled = true;

    // Multi-line painting pushes buffer lines down without mutating lines.
    let orig_lines = app.editor.lines.clone();
    let rows = draw_screen_rows(&mut app, 120, 30);
    let at = |needle: &str| {
        rows.iter()
            .position(|r| r.contains(needle))
            .unwrap_or_else(|| panic!("{needle} not on screen:\n{}", rows.join("\n")))
    };
    let def = at("def add(a, b):");
    assert_eq!(at("total = a + b"), def + 1);
    assert_eq!(at("return total"), def + 2);
    assert!(at("print(add(1, 2))") > def + 2);
    assert!(!rows.iter().any(|r| r.contains("(+2 lines)")));
    assert_eq!(app.editor.lines, orig_lines);

    // Tall suggestion counts only the lines that did not fit.
    let seq = app.editor.edit_seq;
    let body: String = (1..=60).map(|i| format!("\n    x{i} = {i}")).collect();
    app.editor.ghost = Some(Ghost::insert(0, 14, seq, body));
    let rows = draw_screen_rows(&mut app, 120, 30);
    let shown = (1..=60)
        .filter(|i| rows.iter().any(|r| r.contains(&format!("x{i} = {i}"))))
        .count();
    assert!(shown > 0 && shown < 60, "{shown} shown");
    let suffix = format!("(+{} lines)", 60 - shown);
    assert!(
        rows.iter()
            .any(|r| r.contains("def add(a, b):") && r.contains(&suffix)),
        "{suffix} missing:\n{}",
        rows.join("\n")
    );

    let reseed_body = |app: &mut App| {
        app.editor.lines = orig_lines.clone();
        app.editor.cursor_row = 0;
        app.editor.cursor_col = 14;
        app.editor.edit_seq += 1;
        let s = app.editor.edit_seq;
        app.editor.ghost = Some(Ghost::insert(
            0,
            14,
            s,
            String::from("\n    total = a + b\n    return total"),
        ));
    };

    // Ctrl+Right takes next word, Esc dismisses remainder and suppresses re-request.
    reseed_body(&mut app);
    app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL))
        .unwrap();
    assert_eq!(app.editor.lines[0], "def add(a, b):");
    assert_eq!(app.editor.lines[1], "    total");
    assert_eq!(app.editor.live_ghost(), Some(" = a + b\n    return total"));
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(app.editor.live_ghost().is_none());
    app.editor.last_edit_at = Some(std::time::Instant::now() - std::time::Duration::from_secs(2));
    let first = app.inline_next_id;
    for _ in 0..5 {
        app.tick_inline_complete();
    }
    assert_eq!(app.inline_next_id, first, "no request after Esc");

    // Ctrl+Right then Tab accepts the rest cleanly.
    reseed_body(&mut app);
    app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL))
        .unwrap();
    app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.lines[1], "    total = a + b");
    assert_eq!(app.editor.lines[2], "    return total");
    assert!(app.editor.live_ghost().is_none());

    // Ctrl+Down takes one line at a time.
    reseed_body(&mut app);
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::CONTROL))
        .unwrap();
    assert_eq!(app.editor.lines[1], "    total = a + b");
    assert_eq!(app.editor.live_ghost(), Some("\n    return total"));
    assert_eq!(app.editor.lines[2], "");
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::CONTROL))
        .unwrap();
    assert_eq!(app.editor.lines[2], "    return total");
    assert!(app.editor.live_ghost().is_none());

    // With no suggestion live, Ctrl+Right moves by word without editing.
    app.editor.lines = vec![String::from("def add(a, b):")];
    app.editor.cursor_row = 0;
    app.editor.cursor_col = 0;
    app.editor.dirty = false;
    app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL))
        .unwrap();
    assert_eq!(app.editor.lines[0], "def add(a, b):");
    assert!(app.editor.cursor_col > 0);
    assert!(!app.editor.dirty);

    // Single-line ghost: Esc dismisses, typing makes it stale.
    app.editor.lines = vec![String::from("let x = ")];
    app.editor.cursor_col = 8;
    let s = app.editor.edit_seq;
    app.editor.ghost = Some(Ghost::insert(0, 8, s, String::from("1;")));
    assert!(app.editor.live_ghost().is_some());
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(app.editor.ghost.is_none());
    app.editor.ghost = Some(Ghost::insert(0, 8, s, String::from("1;")));
    app.handle_key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE))
        .unwrap();
    assert!(app.editor.live_ghost().is_none());
}

/// A Rust file whose language server offers inline completions (LSP
/// 3.18), suggestions on with a model that cannot answer, and the caret
/// paused at the end of `line`.
fn app_with_server_suggestions(tmp: &std::path::Path, line: &str) -> App {
    let mut app = app_with_open_file(tmp, "a.rs", &format!("{line}\n"));
    let path = app.editor.path.clone().unwrap();
    app.lsp
        .manager
        .as_ref()
        .unwrap()
        .set_inline_completion_for_test(&path);
    app.inline_config = Some(crate::inline_complete::Config {
        backend: crate::inline_complete::Backend::Claude {
            base_url: String::from("http://127.0.0.1:1"),
            api_key: String::from("test-key"),
        },
        model: String::from("claude-opus-5"),
    });
    app.inline_worker = Some(crate::inline_complete::Worker::spawn());
    app.inline_enabled = true;
    app.editor.cursor_row = 0;
    app.editor.cursor_col = line.chars().count();
    app.editor.last_edit_at = Some(std::time::Instant::now() - std::time::Duration::from_secs(2));
    app
}

/// The id of the server request a tick sends.
fn ask_server_inline(app: &mut App) -> u64 {
    app.tick_inline_complete();
    app.inline_lsp.as_ref().expect("the server is asked").0
}

/// Answer server request `id` with `text` replacing UTF-16 columns `range`
/// of line 0, and land it.
fn answer_server_inline(app: &mut App, id: u64, text: &str, range: std::ops::Range<u32>) {
    let item = Some(crate::lsp::manager::InlineItem {
        text: text.to_string(),
        range: Some((0, range.start, 0, range.end)),
    });
    app.lsp
        .manager
        .as_ref()
        .unwrap()
        .push_inline_completion_for_test(crate::lsp::manager::InlineCompletionResult {
            request_id: id,
            item,
        });
    app.tick_inline_complete();
}

/// LSP 3.18 inline completions: stale answers after further typing are
/// dropped, suffix completions pre-empt the model and accept via Tab,
/// rewriting replacements strike through old text and accept/undo in one step,
/// and `Ctrl+Right` never partially accepts a replacement.
#[test]
fn lsp_inline_completions_ghost_replacement_strikeout_and_staleness() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_server_suggestions(tmp.path(), "let x = pri");

    // Stale answer for text typed over since asked is dropped.
    let id = ask_server_inline(&mut app);
    app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE))
        .unwrap();
    answer_server_inline(&mut app, id, "println!()", 8..11);
    assert!(app.editor.ghost.is_none());
    assert_eq!(app.editor.lines[0], "let x = prin");

    // Suffix completion preempts the model and Tab accepts it.
    app.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE))
        .unwrap();
    app.editor.last_edit_at = Some(std::time::Instant::now() - std::time::Duration::from_secs(2));
    let model_requests = app.inline_next_id;
    let id = ask_server_inline(&mut app);
    answer_server_inline(&mut app, id, "println!()", 8..11);
    assert_eq!(app.inline_next_id, model_requests, "model is not asked");
    assert_eq!(app.editor.live_ghost(), Some("ntln!()"));
    app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.lines[0], "let x = println!()");

    // Replacement strikes old text through and Tab replaces/undoes in one step.
    app.editor.lines[0] = String::from("let x = pritn");
    app.editor.cursor_row = 0;
    app.editor.cursor_col = 13;
    app.editor.edit_seq += 1;
    app.editor.last_edit_at = Some(std::time::Instant::now() - std::time::Duration::from_secs(2));
    let id = ask_server_inline(&mut app);
    answer_server_inline(&mut app, id, "println!()", 8..13);
    let term = draw_terminal(&mut app, 80, 12);
    let screen = screen_text(&term);
    let (y, row) = screen
        .lines()
        .enumerate()
        .find(|(_, r)| r.contains("let x = pritn println!()"))
        .unwrap_or_else(|| panic!("replacement beside old text:\n{screen}"));
    let x = row[..row.find("pritn").unwrap()].chars().count() as u16;
    let struck = |x: u16| {
        term.backend().buffer()[(x, y as u16)]
            .modifier
            .contains(ratatui::style::Modifier::CROSSED_OUT)
    };
    assert!((x..x + 5).all(struck), "pritn is struck through");
    assert!(!struck(x - 2), "text before it is not");
    app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.editor.lines[0], "let x = println!()");
    assert_eq!(app.editor.cursor_col, 18);
    assert!(app.editor.live_ghost().is_none());
    app.editor.undo();
    assert_eq!(app.editor.lines[0], "let x = pritn", "one undo step");

    // Ctrl+Right never takes part of a replacement.
    let mut app2 = app_with_server_suggestions(tmp.path(), "let x = pritn");
    let id = ask_server_inline(&mut app2);
    answer_server_inline(&mut app2, id, "println!()", 8..13);
    assert!(app2.editor.live_ghost().is_some());
    app2.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL))
        .unwrap();
    assert_eq!(app2.editor.lines[0], "let x = pritn");
    assert!(
        app2.editor
            .live_ghost()
            .is_none_or(|text| text == "println!()")
    );
}

/// #1066: a proposal for a file is checked under the mode picked for it, and
/// is not sent anywhere when that mode is Plain Text.
#[test]
fn a_proposal_check_honours_the_picked_mode() {
    let root = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(root.path(), "main.py", "x = 1\n");
    let path = app.editor.path.clone().unwrap();
    app.sync_lsp();
    app.set_editor_language("plaintext");
    app.sync_lsp();
    let _hook = queue_edit_proposal(&mut app, root.path(), &path, "1", "2");
    app.sync_approval_check();
    assert!(app.approval_check.is_none());
    let lsp = app.lsp.manager.as_ref().unwrap();
    assert_eq!(lsp.synced_language_for_test(&path), None);

    app.set_editor_language("shellscript");
    app.sync_approval_check();
    assert!(app.approval_check.is_some());
    let lsp = app.lsp.manager.as_ref().unwrap();
    assert_eq!(
        lsp.synced_language_for_test(&path),
        Some(Some(crate::lsp::Language::BASH))
    );
}

/// #347, #915: proposal LSP checking sends proposed text while queued and
/// restores a buffer held in an inactive split group when the check ends;
/// diagnostics for a checked proposal go to the popup (annotated on the
/// proposed row) rather than the buffer's diagnostics, and answering clears
/// the check.
#[test]
fn proposal_lsp_check_routes_diagnostics_to_popup_and_restores_split_buffer() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("a.py");
    std::fs::write(&file, "x = 1\n").unwrap();
    let notes = tmp.path().join("notes.txt");
    std::fs::write(&notes, "").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&file).unwrap();
    app.split_editor_dir(editor_layout::SplitDir::Horizontal, true);
    app.editor.open(&notes).unwrap();
    app.sync_lsp();

    let synced = |app: &App| {
        app.lsp
            .manager
            .as_ref()
            .unwrap()
            .synced_text_for_test(&file)
    };
    let _hook = queue_edit_proposal(&mut app, tmp.path(), &file, "1", "nope_undefined");
    app.sync_approval_check();
    assert_eq!(synced(&app).as_deref(), Some("x = nope_undefined\n"));
    app.approvals.clear();
    app.approval_ui = None;
    app.sync_approval_check();
    app.sync_lsp();
    assert_eq!(synced(&app).as_deref(), Some("x = 1\n"));

    // Without a server manager, no check starts; injected proposal diagnostics render in popup only.
    app.lsp.manager = None;
    app.hook_listener = None;
    let _ = std::fs::remove_file(tmp.path().join("hook.sock"));
    let _hook2 = queue_edit_proposal(&mut app, tmp.path(), &file, "1", "nope_undefined");
    app.sync_approval_check();
    assert!(app.approval_check.is_none());

    app.approval_check = Some(crate::agent_approval::ProposalCheck {
        arrived: app.approvals[0].arrived,
        started: std::time::Instant::now(),
        path: file.clone(),
        opened: true,
        by_server: Default::default(),
    });
    let screen = draw_screen(&mut app, 110, 30);
    assert!(screen.contains("Checking the proposed file"), "{screen}");
    app.apply_diagnostics_updates(vec![crate::lsp::manager::DiagnosticsUpdate {
        path: file.clone(),
        server: "ruff".into(),
        diagnostics: vec![crate::lsp::manager::Diagnostic {
            start_line: 0,
            start_char: 4,
            end_line: 0,
            end_char: 18,
            severity: crate::lsp::manager::DiagnosticSeverity::Error,
            message: "Undefined name `nope_undefined`".into(),
            tags: Default::default(),
            code: None,
            origin: None,
        }],
        pulled: false,
    }]);
    assert!(
        !app.lsp.diagnostics.contains_key(&file),
        "buffer diagnostics remain untouched"
    );
    let screen = draw_screen(&mut app, 110, 30);
    assert!(
        screen.contains("1 error, 0 warnings in the proposed file"),
        "{screen}"
    );
    assert!(
        screen
            .lines()
            .any(|l| l.contains("+ x = nope_undefined") && l.contains("\u{25c0} Undefined name")),
        "proposed row carries diagnostic: {screen}"
    );
    app.approval_ui.as_mut().unwrap().shown_at -= crate::agent_approval::ARM_DELAY;
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(app.approvals.is_empty());
    app.sync_approval_check();
    assert!(app.approval_check.is_none());
}

/// #347's criterion against a real server: a proposal that uses an
/// undefined name shows the server's diagnostic in the popup before it is
/// approved. Ignored by default: it needs a Python language server that
/// publishes diagnostics for an open buffer (run it with `--ignored` where
/// one does); `proposal_lsp_check_routes_diagnostics_to_popup_and_restores_split_buffer`
/// covers the routing and rendering without one.
#[test]
#[ignore]
fn a_real_server_flags_the_proposal_before_approval() {
    if !["ruff", "pyright-langserver", "basedpyright-langserver"]
        .iter()
        .any(|b| crate::lsp::manager::is_on_path(b))
    {
        eprintln!("SKIPPED: no Python language server on PATH");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("a.py");
    std::fs::write(&file, "x = 1\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    if app.lsp.manager.is_none() {
        eprintln!("SKIPPED: no language server manager");
        return;
    }
    let _hook = queue_edit_proposal(&mut app, tmp.path(), &file, "1", "nope_undefined");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        app.sync_approval_check();
        app.drain_lsp_diagnostics();
        let found = app.approval_check.as_ref().is_some_and(|c| {
            c.diagnostics()
                .iter()
                .any(|d| d.message.contains("nope_undefined"))
        });
        if found {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no server flagged the proposal: {:?}",
            app.approval_check
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(!app.lsp.diagnostics.contains_key(&file));
}

/// End-to-end approval popup and auto-approve (#347): hook requests open the
/// popup over the app, timed-out requests drop cleanly, early Enter inside
/// `ARM_DELAY` is swallowed, armed Enter answers `Allow` without croft writing
/// the file, `'a'` auto-approves one agent for 10 minutes with a status
/// countdown while other agents still prompt, `StopAutoApprove` ends it, and
/// an expired window clears itself.
#[test]
fn agent_approval_popup_timeout_arm_delay_and_auto_approve() {
    use std::io::{BufRead, Write};
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("a.rs");
    std::fs::write(&file, "let x = 1;\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let sock = tmp.path().join("hook.sock");
    let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    listener.set_nonblocking(true).unwrap();
    app.hook_listener = Some(listener);
    assert!(!app.drain_hook_requests());
    assert!(app.approval_ui.is_none());

    let propose = |app: &mut App, agent: &str| {
        let mut hook = std::os::unix::net::UnixStream::connect(&sock).unwrap();
        let req = crate::agent_hook::EditRequest {
            agent: agent.into(),
            tool: "Edit".into(),
            input: serde_json::json!({"file_path": file, "old_string": "1", "new_string": "2"}),
            cwd: tmp.path().into(),
        };
        writeln!(hook, "{}", serde_json::to_string(&req).unwrap()).unwrap();
        app.drain_hook_requests();
        hook
    };
    let answer = |hook: std::os::unix::net::UnixStream| {
        hook.set_read_timeout(Some(std::time::Duration::from_millis(200)))
            .unwrap();
        let mut line = String::new();
        let _ = std::io::BufReader::new(hook).read_line(&mut line);
        serde_json::from_str::<crate::agent_hook::Decision>(line.trim()).ok()
    };

    // Expired proposal leaves with the popup.
    let _expired = propose(&mut app, "claude-code");
    assert!(app.popup_open());
    app.approvals[0].arrived -= crate::agent_hook::ANSWER_WINDOW;
    assert!(app.drain_hook_requests());
    assert!(app.approval_ui.is_none() && app.approvals.is_empty());

    // Fresh proposal renders diff, swallows early Enter, and allows once armed.
    let hook = propose(&mut app, "claude-code");
    let screen = draw_screen(&mut app, 100, 30);
    assert!(
        screen.contains("claude-code wants to edit a.rs"),
        "{screen}"
    );
    assert!(screen.contains("+ let x = 2;") && screen.contains("- let x = 1;"));
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(app.approval_ui.is_some(), "early Enter swallowed");
    app.approval_ui.as_mut().unwrap().shown_at -= crate::agent_approval::ARM_DELAY;
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(app.approval_ui.is_none() && app.approvals.is_empty());
    assert_eq!(answer(hook), Some(crate::agent_hook::Decision::Allow));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "let x = 1;\n");

    // Approve-all (`a`) lets one agent through for 10m with countdown chip; another still asks.
    let first = propose(&mut app, "claude-code");
    let other = propose(&mut app, "other-agent");
    app.approval_ui.as_mut().unwrap().shown_at -= crate::agent_approval::ARM_DELAY;
    app.handle_key(key(KeyCode::Char('a'), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(answer(first), Some(crate::agent_hook::Decision::Allow));
    assert!(app.status.contains("for 10 minutes"), "{}", app.status);
    assert_eq!(app.approvals.len(), 1);
    assert_eq!(app.approvals[0].request.agent, "other-agent");

    let next = propose(&mut app, "claude-code");
    assert_eq!(answer(next), Some(crate::agent_hook::Decision::Allow));
    assert_eq!(app.approvals.len(), 1);
    let term = draw_terminal(&mut app, 160, 30);
    let bottom = status_row(&term);
    assert!(
        bottom.contains("auto-approving claude-code 9:")
            || bottom.contains("auto-approving claude-code 10:00"),
        "{bottom}"
    );

    app.run_command(crate::widgets::command_palette::Command::StopAutoApprove);
    let after = propose(&mut app, "claude-code");
    assert_eq!(app.approvals.len(), 2, "asks again once stopped");
    drop((after, other));

    app.auto_approve = Some((String::from("x"), std::time::Instant::now()));
    app.drain_hook_requests();
    assert!(app.auto_approve.is_none());
}

/// The phone loop (#359), end to end through the App: a proposal sends one
/// notification whose Approve link carries the proposal's token, and that
/// token, sent back the way `croft decide` sends it, answers the hook and
/// closes the popup without a key pressed.
#[test]
fn an_approval_notifies_once_and_its_approve_token_answers_the_hook() {
    use std::io::{BufRead, Write};
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("a.rs");
    std::fs::write(&file, "let x = 1;\n").unwrap();
    let out = tmp.path().join("notified");
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.notifier = crate::notifications::Notifier::new(&[crate::prefs::NotificationSink {
        kind: String::from("command"),
        argv: vec![
            String::from("/bin/sh"),
            String::from("-c"),
            format!(
                "printf '%s %s\\n' \"$CROFT_EVENT\" \"$CROFT_APPROVE_LINK\" >> '{}'",
                out.display()
            ),
        ],
        ..Default::default()
    }]);
    let sock = tmp.path().join("hook.sock");
    let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    listener.set_nonblocking(true).unwrap();
    app.hook_listener = Some(listener);

    let mut hook = std::os::unix::net::UnixStream::connect(&sock).unwrap();
    let req = crate::agent_hook::EditRequest {
        agent: "claude-code".into(),
        tool: "Edit".into(),
        input: serde_json::json!({"file_path": file, "old_string": "1", "new_string": "2"}),
        cwd: tmp.path().into(),
    };
    writeln!(hook, "{}", serde_json::to_string(&req).unwrap()).unwrap();
    assert!(app.drain_hook_requests());
    app.drain_hook_requests();
    app.drain_hook_requests();
    let token = app.approvals[0].token.clone();
    app.notifier.emit(
        crate::notifications::Event::Osc9 {
            pane: String::from("p"),
            message: String::from("sentinel"),
        },
        tmp.path(),
        "h",
    );
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(5),
        "the notification",
        || std::fs::read_to_string(&out).is_ok_and(|s| s.contains("osc9")),
    );
    let sent = std::fs::read_to_string(&out).unwrap();
    let approvals: Vec<_> = sent
        .lines()
        .filter(|l| l.starts_with("approval_pending "))
        .collect();
    assert_eq!(approvals.len(), 1, "{sent}");
    let (event, link) = approvals[0].split_once(' ').unwrap();
    assert_eq!(event, "approval_pending");
    let link = crate::deep_link::parse(link).unwrap();
    assert_eq!(link.decide.as_ref().unwrap().token, token);
    assert!(link.decide.as_ref().unwrap().allow);
    assert_eq!(link.path.as_deref(), Some(tmp.path().to_str().unwrap()));

    let mut phone = std::os::unix::net::UnixStream::connect(&sock).unwrap();
    writeln!(
        phone,
        "{}",
        serde_json::json!({"decide": {"token": token, "allow": true}})
    )
    .unwrap();
    assert!(app.drain_hook_requests());
    assert!(app.approval_ui.is_none() && app.approvals.is_empty());
    let mut reply = String::new();
    std::io::BufReader::new(phone)
        .read_line(&mut reply)
        .unwrap();
    assert!(reply.contains("\"ok\":true"), "{reply}");
    let mut line = String::new();
    std::io::BufReader::new(hook).read_line(&mut line).unwrap();
    assert_eq!(
        serde_json::from_str::<crate::agent_hook::Decision>(line.trim()).unwrap(),
        crate::agent_hook::Decision::Allow
    );
}

/// Edit-then-approve and dirty-tab 3-way merge (#347, #1353): `'e'` opens an
/// editable scratch copy without disturbing another dirty tab, closing unsaved
/// restores the popup, and saving approves with `AllowEdited`; on a dirty tab,
/// auto-approve never bypasses, Enter opens a 3-way merge with proposal chrome
/// (not git-stage wording), unresolved conflicts block saving, resolving and
/// saving updates the tab and sends `AllowEdited`, and `MergeComplete`
/// approves without running `git add`.
#[test]
fn edit_then_approve_and_dirty_tab_three_way_merge() {
    use std::io::{BufRead, Write};
    let _guard = relay_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let home = tempfile::tempdir().unwrap();
    with_relay_home(home.path(), || {
        let tmp = tempfile::tempdir().unwrap();
        git_init(tmp.path());
        let a = tmp.path().join("a.rs");
        let b = tmp.path().join("b.rs");
        std::fs::write(&a, "let x = 1;\n").unwrap();
        std::fs::write(&b, "fn b() {}\n").unwrap();

        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        let sock = tmp.path().join("hook.sock");
        let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        listener.set_nonblocking(true).unwrap();
        app.hook_listener = Some(listener);

        let send_req = |tool: &str, input: serde_json::Value| {
            let mut hook = std::os::unix::net::UnixStream::connect(&sock).unwrap();
            let req = crate::agent_hook::EditRequest {
                agent: "claude-code".into(),
                tool: tool.into(),
                input,
                cwd: tmp.path().into(),
            };
            writeln!(hook, "{}", serde_json::to_string(&req).unwrap()).unwrap();
            hook
        };
        let arm = |app: &mut App| {
            app.approval_ui.as_mut().unwrap().shown_at -= crate::agent_approval::ARM_DELAY;
        };
        let read_edited = |hook: std::os::unix::net::UnixStream| -> serde_json::Value {
            hook.set_read_timeout(Some(std::time::Duration::from_millis(500)))
                .unwrap();
            let mut line = String::new();
            std::io::BufReader::new(hook).read_line(&mut line).unwrap();
            let crate::agent_hook::Decision::AllowEdited { input } =
                serde_json::from_str(line.trim()).unwrap()
            else {
                panic!("not an edited approval: {line}");
            };
            input
        };

        // Phase 1: edit-then-approve on clean `a.rs` preserves unsaved `b.rs`.
        app.editor.open_pinned(&b).unwrap();
        app.editor.lines[0] = String::from("fn b() { unsaved }");
        app.editor.dirty = true;
        let hook1 = send_req(
            "Edit",
            serde_json::json!({"file_path": a, "old_string": "1", "new_string": "2"}),
        );
        app.drain_hook_requests();

        arm(&mut app);
        app.handle_key(key(KeyCode::Char('e'), KeyModifiers::NONE))
            .unwrap();
        assert!(app.approval_ui.is_none());
        let scratch = app.approval_edit.as_ref().unwrap().1.clone();
        assert_eq!(app.editor.path.as_deref(), Some(scratch.as_path()));
        assert_eq!(app.editor.lines[0], "let x = 2;");
        app.drain_hook_requests();
        assert!(app.approval_ui.is_none(), "popup stays away while editing");

        app.editor.close_active();
        app.drain_hook_requests();
        assert!(app.approval_edit.is_none() && app.approval_ui.is_some());
        assert_eq!(app.approvals.len(), 1);

        arm(&mut app);
        app.handle_key(key(KeyCode::Char('e'), KeyModifiers::NONE))
            .unwrap();
        app.editor.lines[0] = String::from("let x = 3;");
        app.editor.dirty = true;
        app.write_current_to_disk();
        assert!(app.status.contains("as you changed it"), "{}", app.status);
        assert!(app.approvals.is_empty() && app.approval_edit.is_none());

        let edited = read_edited(hook1);
        let read = |p: &std::path::Path| std::fs::read_to_string(p);
        let replay =
            crate::agent_approval::proposal_for("Edit", &edited, tmp.path(), &read).unwrap();
        assert_eq!(replay.after, "let x = 3;\n");
        app.editor.open_pinned(&b).unwrap();
        assert!(app.editor.dirty && app.editor.lines[0] == "fn b() { unsaved }");
        app.editor.dirty = false;
        app.editor.close_active();

        // Phase 2: dirty tab blocks auto-approve, opens 3-way merge with proposal chrome.
        let c = tmp.path().join("c.rs");
        std::fs::write(&c, "one\ntwo\nthree\nfour\nfive\n").unwrap();
        app.editor.open(&c).unwrap();
        app.editor.lines[0] = String::from("ONE");
        app.editor.lines[2] = String::from("mine");
        app.editor.dirty = true;
        app.editor.pin_active();
        let hook2 = send_req(
            "Write",
            serde_json::json!({"file_path": c, "content": "one\ntwo\ntheirs\nfour\nFIVE\n"}),
        );
        app.auto_approve = Some((
            String::from("claude-code"),
            std::time::Instant::now() + std::time::Duration::from_secs(60),
        ));
        app.drain_hook_requests();
        assert_eq!(app.approvals.len(), 1, "auto-approve blocked on dirty tab");
        app.auto_approve = None;
        assert!(app.approval_ui.as_ref().unwrap().target_dirty);

        arm(&mut app);
        app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
            .unwrap();
        assert_eq!(app.approvals.len(), 1);
        let scratch = app.approval_edit.as_ref().unwrap().1.clone();
        assert_eq!(app.editor.path.as_deref(), Some(scratch.as_path()));
        let conflict_row = {
            let mv = app.editor.merge.as_ref().expect("a merge view");
            assert_eq!(mv.conflicts.len(), 1);
            mv.conflicts[0].result_start
        };
        assert_eq!(app.editor.lines, ["ONE", "two", "three", "four", "FIVE"]);

        let screen = draw_screen(&mut app, 140, 40);
        assert!(screen.contains("MERGE (claude-code's proposal"), "{screen}");
        assert!(screen.contains("save to approve"), "{screen}");
        assert!(!screen.contains("git stages"), "{screen}");
        assert!(!screen.contains("stages the file"), "{screen}");

        app.editor.dirty = true;
        app.write_current_to_disk();
        assert!(app.status.contains("1 conflict left"), "{}", app.status);
        assert_eq!(app.approvals.len(), 1);

        app.editor.cursor_row = conflict_row;
        app.merge_apply(crate::merge_editor::ConflictState::Incoming);
        app.write_current_to_disk();
        assert!(app.approvals.is_empty(), "{}", app.status);
        assert!(
            app.status.contains("your tab holds the same text"),
            "{}",
            app.status
        );
        assert_eq!(
            read_edited(hook2)["content"],
            "ONE\ntwo\ntheirs\nfour\nFIVE\n"
        );
        app.editor.open_pinned(&c).unwrap();
        assert_eq!(app.editor.lines, ["ONE", "two", "theirs", "four", "FIVE"]);

        // Phase 3 (#1353): Command::MergeComplete approves and stages nothing in git.
        let d = tmp.path().join("d.rs");
        std::fs::write(&d, "one\ntwo\nthree\n").unwrap();
        app.editor.open(&d).unwrap();
        app.editor.lines[1] = String::from("mine");
        app.editor.dirty = true;
        app.editor.pin_active();
        let hook3 = send_req(
            "Write",
            serde_json::json!({"file_path": d, "content": "one\ntheirs\nthree\n"}),
        );
        app.drain_hook_requests();
        arm(&mut app);
        app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
            .unwrap();
        assert!(app.editor.merge.is_some());
        app.merge_apply(crate::merge_editor::ConflictState::Incoming);
        app.run_command(crate::widgets::command_palette::Command::MergeComplete);
        assert!(app.approvals.is_empty(), "approved: {}", app.status);
        assert!(!app.status.contains("Stage failed"), "{}", app.status);
        assert!(app.status.starts_with("Approved"), "{}", app.status);
        let staged = git_stdout_untrimmed(tmp.path(), &["diff", "--cached", "--name-only"]);
        assert!(staged.is_empty(), "nothing staged");
        assert_eq!(read_edited(hook3)["content"], "one\ntheirs\nthree\n");
    });
}

/// #1045: after `croft pair --off` flips `enabled: false`, inline suggestions
/// ignore the stale Ollama record and fall through to `ANTHROPIC_API_KEY`;
/// connection-refused failures name the endpoint and back off until toggled.
#[test]
fn inline_suggestions_ignore_deactivated_pair_and_back_off_on_refused_endpoint() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "a.rs", "let x = \n");
    app.pair.record_path = tmp.path().join("pair.json");

    // A deactivated Ollama pair record must not hijack inline suggestions.
    let disabled = crate::session::PairRecord {
        model: Some(String::from("qwen3-coder:30b")),
        name: String::from("nav"),
        enabled: false,
        task: None,
        provider: Some(String::from("ollama")),
        base_url: Some(String::from("http://localhost:11434")),
        context: None,
        tuning: Default::default(),
    };
    crate::session::write_pair_record(&app.pair.record_path, &disabled).unwrap();

    let with_key = app
        .resolve_inline_model(|k| (k == "ANTHROPIC_API_KEY").then(|| String::from("sk-test")))
        .expect("falls back to ANTHROPIC_API_KEY when pair is disabled");
    assert!(matches!(
        with_key.backend,
        crate::inline_complete::Backend::Claude { .. }
    ));

    let without_key = app
        .resolve_inline_model(|_| None)
        .expect_err("without API key and disabled pair, no backend resolves");
    assert!(without_key.contains("ANTHROPIC_API_KEY"), "{without_key}");

    // When re-enabled, the local Ollama seat takes precedence again.
    let mut active = disabled;
    active.enabled = true;
    crate::session::write_pair_record(&app.pair.record_path, &active).unwrap();
    let local = app
        .resolve_inline_model(|k| (k == "ANTHROPIC_API_KEY").then(|| String::from("sk-test")))
        .expect("enabled local pair seat resolves");
    assert_eq!(local.model, "qwen3-coder:30b");
    assert!(matches!(
        local.backend,
        crate::inline_complete::Backend::Local { .. }
    ));

    // A connection-refused error names the endpoint and backs off on later pauses.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let url = format!("http://127.0.0.1:{port}");
    active.base_url = Some(url.clone());
    crate::session::write_pair_record(&app.pair.record_path, &active).unwrap();
    app.inline_config = Some(crate::inline_complete::Config {
        backend: crate::inline_complete::Backend::Local {
            base_url: url.clone(),
        },
        model: String::from("qwen3-coder:30b"),
    });
    app.inline_worker = Some(crate::inline_complete::Worker::spawn());
    app.inline_enabled = true;
    app.editor.cursor_row = 0;
    app.editor.cursor_col = 8;
    app.editor.last_edit_at = Some(std::time::Instant::now() - std::time::Duration::from_secs(2));

    let before = app.inline_next_id;
    tick_inline_until(&mut app, "connection-refused failure to land", |app| {
        app.inline_job.is_none() && app.inline_next_id > before && !app.status.is_empty()
    });
    assert!(
        app.status.contains(&format!("request to {url} failed:")),
        "error must name endpoint {url}: {}",
        app.status
    );
    assert!(
        app.inline_backoff_until.is_some(),
        "connection refused must arm backoff"
    );

    // Subsequent typing pauses do not retry while backed off.
    let after_first = app.inline_next_id;
    type_and_pause(&mut app, "1");
    app.tick_inline_complete();
    assert_eq!(
        app.inline_next_id, after_first,
        "backoff must suppress retries on later pauses"
    );

    // Toggling off and back on clears the backoff so the next pause retries.
    let cfg = app.inline_config.clone().unwrap();
    app.turn_inline_model_on(cfg);
    assert!(app.inline_backoff_until.is_none());
    app.tick_inline_complete();
    assert_eq!(
        app.inline_next_id,
        after_first + 1,
        "re-enabling clears backoff and retries"
    );
}

/// #1045 review: inline suggestions already on from an active local pair
/// seat stop asking it once the seat is turned off, even by `croft pair
/// --off` in another process. The 1s pair-record check flags the rewrite and
/// the model is resolved again before the next typing pause; a seat turned
/// back on takes precedence again.
#[test]
fn deactivating_pair_stops_inline_suggestions_already_using_it() {
    use crate::inline_complete::Backend;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "a.rs", "let x = \n");
    app.pair.record_path = tmp.path().join("pair.json");
    app.pair.host_lock_path = tmp.path().join("pair-host.lock");
    let record = |enabled| crate::session::PairRecord {
        model: Some(String::from("qwen3-coder:30b")),
        name: String::from("local"),
        enabled,
        task: None,
        provider: Some(String::from("local")),
        base_url: Some(String::from("http://127.0.0.1:1")),
        context: None,
        tuning: Default::default(),
    };
    let write = |app: &App, enabled| {
        crate::session::write_pair_record(&app.pair.record_path, &record(enabled)).unwrap();
    };
    let is_local = |app: &App| {
        matches!(
            app.inline_config.as_ref().map(|c| &c.backend),
            Some(Backend::Local { .. })
        )
    };

    write(&app, true);
    app.toggle_inline_suggestions();
    assert!(app.inline_enabled && is_local(&app), "{}", app.status);

    // Disabled between polls, before the next typing pause could
    // send another request. No ID should be allocated on this tick.
    app.pair.last_check = Some(std::time::Instant::now());
    write(&app, false);
    type_and_pause(&mut app, "a");
    let next_id = app.inline_next_id;
    app.tick_inline_complete();
    assert_eq!(app.inline_next_id, next_id);
    assert!(!is_local(&app));
    write(&app, true);
    app.inline_enabled = true;
    assert!(app.refresh_inline_model(|_| None));

    // `croft pair --off` rewrites the record from its own process; the
    // running app notices on its next pair-record check.
    write(&app, false);
    app.pair.last_check = None;
    app.maybe_seat_navigator();
    assert!(app.recheck_inline_model(), "the switch must repaint");
    assert!(!is_local(&app), "a deactivated seat still answers");
    assert!(!app.recheck_inline_model(), "one rewrite, one recheck");

    // With an API key the Claude API takes over; a seat turned back on wins
    // again; with neither, suggestions turn off and say why.
    app.inline_enabled = true;
    app.inline_config = None;
    write(&app, true);
    assert!(app.refresh_inline_model(|_| None));
    assert!(is_local(&app));
    assert!(
        !app.refresh_inline_model(|_| None),
        "unchanged: nothing to do"
    );
    write(&app, false);
    assert!(app.refresh_inline_model(|k| (k == "ANTHROPIC_API_KEY").then(|| "sk".into())));
    assert!(matches!(
        app.inline_config.as_ref().map(|c| &c.backend),
        Some(Backend::Claude { .. })
    ));
    write(&app, true);
    assert!(app.refresh_inline_model(|_| None));
    assert!(is_local(&app));
    write(&app, false);
    assert!(app.refresh_inline_model(|_| None));
    assert!(!app.inline_enabled && app.inline_config.is_none());
    assert!(
        app.status.starts_with("Inline suggestions: off"),
        "{}",
        app.status
    );
}

/// A paste (bracketed or the clipboard chord) into a focused comment-box
/// reply lands in the reply at the caret, never in the buffer behind it.
#[test]
fn paste_goes_into_the_focused_comment_reply() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "line\n").unwrap();
    let mut app = App::new(dir.path().to_path_buf()).unwrap();
    app.focus = Pane::Editor;
    app.editor.comment_focus = Some(crate::widgets::editor::CommentFocus {
        id: 1,
        reply: String::from("ab"),
        cursor: 1,
    });
    let before = app.editor.lines.clone();
    app.handle_paste("X\nY");
    let f = app.editor.comment_focus.as_ref().unwrap();
    assert_eq!(f.reply, "aX Yb");
    assert_eq!(f.cursor, 4);
    assert_eq!(app.editor.lines, before, "the buffer is untouched");
}

/// Leaving the reply field (arrow keys, Esc, a click elsewhere) keeps the
/// draft; focusing the box again brings it back.
#[test]
fn leaving_a_comment_reply_keeps_the_draft() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "l0\nl1\nl2\n").unwrap();
    let mut app = App::new(dir.path().to_path_buf()).unwrap();
    app.focus = Pane::Editor;
    app.editor.comment_focus = Some(crate::widgets::editor::CommentFocus {
        id: 4,
        reply: String::from("half-typed"),
        cursor: 10,
    });
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE))
        .unwrap();
    assert!(app.editor.comment_focus.is_none());
    assert_eq!(
        app.editor.reply_drafts.get(&4).map(String::as_str),
        Some("half-typed")
    );
    // A frame with a different file's review boxes loaded.
    let _ = draw_buffer(&mut app, 120, 40);
    let f = app.editor.focus_for_comment(4);
    assert_eq!(f.reply, "half-typed");
    assert_eq!(f.cursor, 10);
    assert!(app.editor.reply_drafts.is_empty());
    app.editor.comment_focus = Some(f);
    app.editor.release_comment_focus();
    app.ignore_comment_box(4);
    assert!(!app.editor.reply_drafts.contains_key(&4));
}

/// Pasting into the Ask Navigator prompt (and any input prompt) fills the
/// field; line breaks become spaces rather than gluing words together.
#[test]
fn paste_into_the_ask_prompt_keeps_words_apart() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "l0\n").unwrap();
    let mut app = App::new(dir.path().to_path_buf()).unwrap();
    app.open_input_prompt(crate::widgets::input_prompt::InputPrompt::new(
        crate::widgets::input_prompt::InputPurpose::AskNavigator {
            file: "a.txt".into(),
            range: (0, 0),
            selection: String::new(),
        },
        "Ask",
        "What?",
    ));
    app.handle_paste("first line\nsecond");
    assert_eq!(
        app.input_prompt.as_ref().unwrap().value,
        "first line second"
    );
}

/// Delete, Home and End work in the comment-box reply field.
#[test]
fn comment_reply_field_handles_delete_home_end() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "l0\n").unwrap();
    let mut app = App::new(dir.path().to_path_buf()).unwrap();
    app.focus = Pane::Editor;
    app.editor.comment_focus = Some(crate::widgets::editor::CommentFocus {
        id: 1,
        reply: String::from("abcd"),
        cursor: 2,
    });
    let key = |app: &mut App, c| {
        app.handle_key(KeyEvent::new(c, KeyModifiers::NONE))
            .unwrap()
    };
    key(&mut app, KeyCode::Delete);
    assert_eq!(app.editor.comment_focus.as_ref().unwrap().reply, "abd");
    key(&mut app, KeyCode::Home);
    assert_eq!(app.editor.comment_focus.as_ref().unwrap().cursor, 0);
    key(&mut app, KeyCode::End);
    assert_eq!(app.editor.comment_focus.as_ref().unwrap().cursor, 3);
    key(&mut app, KeyCode::Delete);
    assert_eq!(app.editor.comment_focus.as_ref().unwrap().reply, "abd");
}

/// "Navigator: Choose Model": the picker lists the endpoint's usable chat
/// models with the seat's current one marked, and a pick is recorded.
#[test]
fn choosing_a_navigator_model_records_it_in_the_pair_record() {
    use crate::pair::models::{ModelInfo, Wire};
    let tmp = tempfile::tempdir().unwrap();
    let _file = crate::pair::providers::FILE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.pair.record_path = tmp.path().join("x.pair.json");
    // No local seat configured: say so instead of fetching.
    app.choose_navigator_model();
    assert!(app.status.contains("local endpoint"), "{}", app.status);
    crate::session::write_pair_record(
        &app.pair.record_path,
        &crate::session::PairRecord {
            model: Some("old".into()),
            name: "navigator".into(),
            enabled: false,
            task: None,
            provider: Some("local".into()),
            base_url: Some("http://localhost:1".into()),
            context: None,
            tuning: Default::default(),
        },
    )
    .unwrap();
    let m = |id: &str, chat: bool, wire: Option<Wire>| ModelInfo {
        id: id.into(),
        chat,
        wire,
        wire_base: None,
        context: Some(1_000_000),
        output: None,
        training: false,
        free: false,
    };
    app.open_navigator_model_picker(&[crate::app::agents_collab::ServerModels {
        name: String::new(),
        base: "http://localhost:1".into(),
        models: Ok(vec![
            m("old", true, None),
            m("new", true, Some(Wire::OpenAi)),
            m("embed", false, None),
            m("resp", true, Some(Wire::Unsupported("responses".into()))),
        ]),
    }]);
    let picker = app.list_picker.as_ref().expect("picker opens");
    assert_eq!(
        picker.rows.len(),
        2,
        "embeddings and unsupported wires are left out"
    );
    assert!(
        picker.rows[0].label.starts_with("● old"),
        "{}",
        picker.rows[0].label
    );
    assert!(
        picker.rows[1].label.starts_with("  new"),
        "{}",
        picker.rows[1].label
    );
    // Columns line up: the context column ends at the same offset in both rows.
    let end = |l: &str| l[..l.find("1M").unwrap()].chars().count() + 2;
    assert_eq!(end(&picker.rows[0].label), end(&picker.rows[1].label));
    app.set_navigator_model(&picker.rows[1].id.clone());
    let record = crate::session::read_pair_record(&app.pair.record_path).unwrap();
    assert_eq!(record.model.as_deref(), Some("new"));
    assert_eq!(
        record.base_url.as_deref(),
        Some("http://localhost:1"),
        "the rest is kept"
    );
    assert!(app.status.contains("new"), "{}", app.status);
    let mut changed = record;
    changed.base_url = Some("http://localhost:2".to_string());
    crate::session::write_pair_record(&app.pair.record_path, &changed).unwrap();
    app.set_navigator_model("old");
    assert!(app.status.contains("endpoint changed"));
    let saved = crate::session::read_pair_record(&app.pair.record_path).unwrap();
    assert_eq!(saved.model.as_deref(), Some("new"));
}

/// With a providers.toml and no seat yet, choosing a model in the picker seats
/// the navigator on that server (no `croft pair` first), and the Toggle command
/// opens the same picker instead of seating the cloud claude CLI.
#[test]
fn a_pick_from_providers_toml_seats_the_navigator_without_croft_pair() {
    let _file = crate::pair::providers::FILE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.pair.record_path = tmp.path().join("state").join("x.pair.json");
    std::fs::write(
        crate::pair::providers::path(),
        "[fastflow]\nbase_url = \"http://127.0.0.1:52625/v1\"\ntimeout = 3600\n",
    )
    .unwrap();
    // Toggle with no record: no claude record is written; the list is fetched.
    app.toggle_navigator();
    assert!(!app.pair.record_path.exists());
    assert!(app.pair.models_rx.is_some());
    app.pair.models_rx = None;
    // The list landed for a server of providers.toml (there was no seat).
    app.pair.model_endpoints = vec![(
        String::from("fastflow"),
        String::from("http://127.0.0.1:52625/v1"),
    )];
    // The pick creates and enables the seat.
    app.set_navigator_model("fastflow\u{1}qwen");
    let record = crate::session::read_pair_record(&app.pair.record_path).expect("record");
    assert!(record.enabled);
    assert_eq!(record.name, "fastflow");
    assert_eq!(record.provider.as_deref(), Some("local"));
    assert_eq!(
        record.base_url.as_deref(),
        Some("http://127.0.0.1:52625/v1")
    );
    assert_eq!(record.model.as_deref(), Some("qwen"));
    assert_eq!(record.tuning.timeout, Some(3600));
    // A seat that wore the default `claude` name takes the picked server's name.
    let mut stale = record.clone();
    stale.name = String::from("claude");
    crate::session::write_pair_record(&app.pair.record_path, &stale).unwrap();
    // The list was fetched for this seat.
    app.pair.models_source = Some((
        app.pair.record_path.clone(),
        super::super::agents_collab::seat_key(&stale),
    ));
    app.set_navigator_model("fastflow\u{1}qwen");
    let record = crate::session::read_pair_record(&app.pair.record_path).unwrap();
    assert_eq!(record.name, "fastflow");
    let _ = std::fs::remove_file(crate::pair::providers::path());
}

/// With a providers.toml the picker lists every server's models under its
/// name, and choosing one switches the seat to that server's address and limits.
#[test]
fn choosing_a_model_on_another_server_moves_the_seat_there() {
    use crate::pair::models::ModelInfo;
    let _file = crate::pair::providers::FILE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.pair.record_path = tmp.path().join("x.pair.json");
    std::fs::write(
        crate::pair::providers::path(),
        "[fastflow]\nbase_url = \"http://127.0.0.1:52625/v1\"\ntimeout = 3600\n\n\
         [opencode]\nbase_url = \"https://opencode.ai/inference/go/v1\"\nmax_tokens = 16384\n",
    )
    .unwrap();
    crate::session::write_pair_record(
        &app.pair.record_path,
        &crate::session::PairRecord {
            model: Some("qwen".into()),
            name: "navigator".into(),
            enabled: false,
            task: None,
            provider: Some("local".into()),
            base_url: Some("http://127.0.0.1:52625/v1".into()),
            context: None,
            tuning: crate::session::PairTuning {
                timeout: Some(3600),
                ..Default::default()
            },
        },
    )
    .unwrap();
    let m = |id: &str| ModelInfo {
        id: id.into(),
        chat: true,
        wire: None,
        wire_base: None,
        context: None,
        output: None,
        training: false,
        free: false,
    };
    let server = |name: &str, base: &str, id: &str| crate::app::agents_collab::ServerModels {
        name: name.into(),
        base: base.into(),
        models: Ok(vec![m(id)]),
    };
    app.open_navigator_model_picker(&[
        server("fastflow", "http://127.0.0.1:52625/v1", "qwen"),
        server(
            "opencode",
            "https://opencode.ai/inference/go/v1",
            "glm-5.3-flash",
        ),
    ]);
    let picker = app.list_picker.as_ref().expect("picker opens");
    assert_eq!(picker.rows.len(), 2);
    assert!(
        picker.rows[0].label.starts_with("● fastflow"),
        "{}",
        picker.rows[0].label
    );
    assert!(
        picker.rows[1].label.starts_with("  opencode"),
        "{}",
        picker.rows[1].label
    );
    let id = picker.rows[1].id.clone();
    app.set_navigator_model(&id);
    let record = crate::session::read_pair_record(&app.pair.record_path).unwrap();
    assert_eq!(record.model.as_deref(), Some("glm-5.3-flash"));
    assert_eq!(
        record.base_url.as_deref(),
        Some("https://opencode.ai/inference/go/v1")
    );
    assert_eq!(record.tuning.max_tokens, Some(16384));
    assert_eq!(
        record.tuning.timeout, None,
        "the other server's limits are dropped"
    );
    let _ = std::fs::remove_file(crate::pair::providers::path());
}

/// A record written by `croft pair` for a local server (provider "ollama", no
/// wire pin) keeps its local backend for inline suggestions: its code does not
/// go to the cloud because of a pin the user never made. A record that says
/// the server speaks the OpenAI wire is left out, as the inline worker has no
/// route for it.
#[test]
fn inline_suggestions_keep_an_unpinned_local_record_and_skip_an_openai_one() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = app_with_open_file(tmp.path(), "a.rs", "let x = \n");
    let record = |api: Option<&str>| crate::session::PairRecord {
        model: Some("qwen3-coder:30b".into()),
        name: "navigator".into(),
        enabled: true,
        task: None,
        provider: Some("ollama".into()),
        base_url: Some("http://localhost:11434".into()),
        context: None,
        tuning: crate::session::PairTuning {
            api: api.map(String::from),
            ..Default::default()
        },
    };
    let path = crate::session::pair_record_path(&app.tree.root);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    crate::session::write_pair_record(&path, &record(None)).unwrap();
    app.toggle_inline_suggestions();
    assert!(matches!(
        app.inline_config.as_ref().map(|c| &c.backend),
        Some(crate::inline_complete::Backend::Local { .. })
    ));
    // Start over, then pin the record to the OpenAI wire.
    app.inline_config = None;
    app.inline_enabled = false;
    crate::session::write_pair_record(&path, &record(Some("openai"))).unwrap();
    let key = |k: &str| (k == "ANTHROPIC_API_KEY").then(|| String::from("sk-test"));
    assert!(App::inline_model_for_record(Some(record(Some("openai"))), key).is_err());
    let mut disabled = record(Some("openai"));
    disabled.enabled = false;
    assert!(matches!(
        App::inline_model_for_record(Some(disabled), key)
            .unwrap()
            .backend,
        crate::inline_complete::Backend::Claude { .. }
    ));
    app.toggle_inline_suggestions();
    assert!(!matches!(
        app.inline_config.as_ref().map(|c| &c.backend),
        Some(crate::inline_complete::Backend::Local { .. })
    ));
    let _ = std::fs::remove_file(&path);
}

/// A rewritten record (`croft pair --max-tokens N`) reaches the wire settings
/// without reseating: they are applied whenever the record changes.
#[test]
fn a_rewritten_record_updates_the_wire_settings_of_a_running_seat() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.pair.record_path = tmp.path().join("x.pair.json");
    crate::session::write_pair_record(
        &app.pair.record_path,
        &crate::session::PairRecord {
            model: None,
            name: String::from("pilot"),
            enabled: false,
            task: None,
            provider: Some(String::from("local")),
            base_url: None,
            context: None,
            tuning: crate::session::PairTuning {
                max_tokens: Some(4321),
                ..Default::default()
            },
        },
    )
    .unwrap();
    app.maybe_seat_navigator();
    assert_eq!(crate::pair::local::reply_cap("http://h:1", "m"), 4321);
    crate::pair::local::configure(&Default::default());
}

/// **Navigator: Show Thinking** opens the reasoning in a popup of its own that
/// stays open, follows the text as it streams in, and closes on Esc or on the
/// command again; with nothing to show it says so in the status line.
#[test]
fn show_thinking_follows_the_reasoning_as_it_streams_in() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.show_navigator_thinking();
    assert!(app.thinking_popup.is_none());
    assert!(app.status.contains("no reasoning"), "{}", app.status);
    app.pair.thinking = String::from("weigh the options");
    app.show_navigator_thinking();
    assert!(app.thinking_popup.is_some());
    assert!(
        app.hover.popup.is_none(),
        "not a hover: it is not dismissed"
    );
    let long = (0..80).map(|n| format!("line {n}\n")).collect::<String>();
    {
        let popup = app.thinking_popup.as_mut().unwrap();
        popup.set_text(&long);
        assert_eq!(popup.scroll, u16::MAX, "following the tail");
        popup.last_area = popup.area_for(ratatui::layout::Rect::new(0, 0, 120, 40));
        popup.scroll = 0; // the reader scrolled to the top
        popup.set_text(&format!("{long}more\n"));
        assert_eq!(popup.scroll, 0, "a reader who scrolled up is left there");
    }
    app.show_navigator_thinking();
    assert!(app.thinking_popup.is_none(), "the command again closes it");
    app.begin_navigator_turn("file.rs".into(), 0);
    assert!(app.pair.thinking.is_empty());
    app.show_navigator_thinking();
    assert!(
        app.thinking_popup.is_some(),
        "can open while waiting for data"
    );
}

/// What lies under the Show Thinking window is not hovered: a pointer moving
/// over it arms no tooltip for the editor text behind it.
#[test]
fn nothing_under_the_thinking_popup_is_hovered() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("a.txt");
    std::fs::write(&file, "one\ntwo\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_in_new_tab(&file).unwrap();
    app.focus_pane(Pane::Editor);
    draw(&mut app, 120, 40);
    app.pair.thinking = (0..80).map(|n| format!("line {n}\n")).collect();
    app.show_navigator_thinking();
    draw(&mut app, 120, 40);
    let area = app.thinking_popup.as_ref().unwrap().last_area;
    // Arm the dwell as if the pointer had rested on the text, then move
    // inside the window.
    app.hover
        .dwell
        .on_move(std::time::Instant::now(), area.x + 3, area.y + 3);
    assert!(app.hover.dwell.is_armed());
    app.handle_mouse(crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::Moved,
        column: area.x + 4,
        row: area.y + 3,
        modifiers: KeyModifiers::empty(),
    });
    assert!(!app.hover.dwell.is_armed(), "no hover under the window");
    assert!(app.hover.popup.is_none());
}

/// The editor's caret is hidden while the reasoning popup is open; its `↓ N more lines` note is
/// a button that jumps to the last line and follows the text again.
#[test]
fn the_thinking_popup_hides_the_caret_and_jumps_to_the_end() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("a.txt");
    std::fs::write(&file, "one\ntwo\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_in_new_tab(&file).unwrap();
    app.focus_pane(Pane::Editor);
    draw(&mut app, 120, 40);
    assert!(app.cursor_should_be_visible(), "the caret shows before");
    app.pair.thinking = (0..80).map(|n| format!("line {n}\n")).collect();
    app.show_navigator_thinking();
    draw(&mut app, 120, 40);
    assert!(!app.cursor_should_be_visible(), "no caret behind the popup");
    let popup = app.thinking_popup.as_mut().unwrap();
    popup.scroll = 0;
    draw(&mut app, 120, 40);
    let popup = app.thinking_popup.as_ref().unwrap();
    let area = popup.last_area;
    assert_eq!(
        app.pointer_shape_at(area.x + 3, area.y + 2),
        crate::pointer_shape::PointerShape::Arrow
    );
    let note = popup.more_note_rect().expect("more lines below");
    left_click(&mut app, note.x + 2, note.y);
    draw(&mut app, 120, 40);
    let popup = app.thinking_popup.as_ref().unwrap();
    assert_eq!(popup.scroll, u16::MAX, "the button jumps to the end");
    assert!(popup.more_note_rect().is_none());
    assert!(app.thinking_popup.is_some(), "a click does not close it");
    // And the `↑ N more lines` note on the top border jumps to the start.
    let up = popup.earlier_note_rect().expect("lines above");
    left_click(&mut app, up.x + 2, up.y);
    draw(&mut app, 120, 40);
    let popup = app.thinking_popup.as_ref().unwrap();
    assert_eq!(popup.scroll, 0, "the top button jumps to the first line");
    assert!(popup.earlier_note_rect().is_none());
}

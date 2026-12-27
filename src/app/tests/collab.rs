//! Live collaboration: owner and guest sessions and their shared edits.

use super::*;
use std::time::{Duration, Instant};

/// Spawn a local collab relay on `root/collab.sock` and wait until it is live.
fn spawn_relay(root: &Path) -> PathBuf {
    let socket = root.join("collab.sock");
    let s = socket.clone();
    std::thread::spawn(move || {
        let _ = crate::collab::relay_serve(&s);
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while !crate::session::is_alive(&socket) {
        assert!(Instant::now() < deadline, "relay never came up");
        std::thread::sleep(Duration::from_millis(10));
    }
    socket
}

/// Poll every app's collab session until `done` holds (5s bound).
fn pump_apps_until(apps: &mut [&mut App], what: &str, done: impl Fn(&[&mut App]) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done(apps) {
        assert!(Instant::now() < deadline, "never settled: {what}");
        for app in apps.iter_mut() {
            app.poll_collab();
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A relay on a temp socket with `name` holding `content`, plus an owner and a
/// `--solo` guest that have both opened it and bootstrapped.
fn collab_pair_on(name: &str, content: &str) -> (tempfile::TempDir, PathBuf, App, App) {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join(name);
    std::fs::write(&file, content).unwrap();
    let socket = spawn_relay(tmp.path());
    let mut owner = App::new(tmp.path().to_path_buf()).unwrap();
    owner.collab.config = Some((socket.clone(), crate::collab::CollabRole::Owner));
    let mut guest = App::new(tmp.path().to_path_buf()).unwrap();
    guest.collab.config = Some((socket, crate::collab::CollabRole::Guest));
    owner.open_file_at_launch(&file);
    guest.open_file_at_launch(&file);
    pump_apps_until(&mut [&mut owner, &mut guest], "bootstrap", |apps| {
        apps[1]
            .collab
            .session
            .as_ref()
            .is_some_and(|s| s.is_live(name))
    });
    (tmp, file, owner, guest)
}

/// A shared file keeps its one writer whatever link leads to it: a guest's
/// `:w!` from a link outside the workspace, or a write to the real name of a
/// file that is edited under a link's name.
#[test]
fn links_to_a_shared_file_do_not_get_around_its_owner() {
    let (tmp, file, mut owner, mut guest) = collab_pair_on("f.txt", "shared");
    let elsewhere = tempfile::tempdir().unwrap();
    let link = elsewhere.path().join("link.txt");
    std::os::unix::fs::symlink(&file, &link).unwrap();
    guest.close_tab_now(guest.editor.active_index());
    guest.open_at(&link, 0, 0).unwrap();
    assert_eq!(guest.editor.path.as_deref(), Some(link.as_path()));
    guest.editor.lines = vec!["guest".into()];
    guest.editor.dirty = true;
    guest.vim_run_ex(&format!("w! {}", file.display()));
    assert!(
        guest.status.contains("only the session owner"),
        "{}",
        guest.status
    );
    guest.save();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "shared");

    // `alias.txt` is live, under that name; the owner has no tab for it.
    let real = tmp.path().join("real.txt");
    std::fs::write(&real, "real").unwrap();
    let alias = tmp.path().join("alias.txt");
    std::os::unix::fs::symlink(&real, &alias).unwrap();
    owner.open_at(&alias, 0, 0).unwrap();
    guest.open_at(&alias, 0, 0).unwrap();
    pump_apps_until(&mut [&mut owner, &mut guest], "the alias", |apps| {
        apps[1]
            .collab
            .session
            .as_ref()
            .is_some_and(|s| s.is_live("alias.txt"))
    });
    owner.close_tab_now(owner.editor.active_index());
    assert_ne!(owner.editor.path.as_deref(), Some(alias.as_path()));
    for app in [&mut owner, &mut guest] {
        app.vim_run_ex(&format!("w! {}", real.display()));
        assert_eq!(
            std::fs::read_to_string(&real).unwrap(),
            "real",
            "{}",
            app.status
        );
    }
    assert!(
        owner.status.contains("being edited in this session"),
        "{}",
        owner.status
    );
}

/// #862 negative: edits the user already chose to leave behind at the
/// connect prompt (D records them; the answer itself would start a real
/// ssh here) go with the handoff without a second question. One more edit
/// after that answer is asked about.
#[test]
fn edits_left_at_the_connect_prompt_are_not_asked_about_again() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, a) = app_with_unsaved_file(tmp.path());
    app.remote_handoff_ok = app.unsaved_stamp();
    ready_to_hand_off(&mut app, crate::install_session::InstallEvent::CanLaunch);
    app.poll_install_session();
    assert!(app.quit, "already answered: {}", app.status);
    assert!(app.pending_unsaved.is_none());
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "alpha\n");

    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _) = app_with_unsaved_file(tmp.path());
    app.remote_handoff_ok = app.unsaved_stamp();
    type_keys(&mut app, "y");
    ready_to_hand_off(&mut app, crate::install_session::InstallEvent::CanLaunch);
    app.poll_install_session();
    assert!(!app.quit, "the later edit was never agreed to");
    assert!(app.pending_unsaved.is_some());
}

/// Session-host presence (#977): typist switches stash, restore, and clamp
/// per-participant carets; roster transitions announce joins/detaches cleanly,
/// never display `"0 attached"` after sole detach, greet reattaches, and keep
/// status untouched on same-client resizes.
#[test]
fn session_presence_tracks_participant_carets_and_roster_status() {
    use crate::session_host::Participant;

    // 1. Typist change stashes, restores, and clamps per-participant carets.
    {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("f.txt");
        std::fs::write(&file, "hello world\nsecond line\n").unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.open_at(&file, 0, 0).unwrap();

        app.editor.cursor_row = 1;
        app.editor.cursor_col = 3;
        app.apply_typist_change(1);
        assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (1, 3));

        app.editor.cursor_row = 0;
        app.editor.cursor_col = 2;
        app.apply_typist_change(2);
        let parked = app.session_carets.get(&1).expect("caret parked for 1");
        assert_eq!((parked.row, parked.col), (0, 2));

        app.editor.cursor_row = 1;
        app.editor.cursor_col = 4;
        app.apply_typist_change(1);
        assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (0, 2));
        let parked = app.session_carets.get(&2).expect("caret parked for 2");
        assert_eq!((parked.row, parked.col), (1, 4));

        // A parked caret past the end of a shrunken buffer restores clamped.
        app.session_carets.insert(
            3,
            SessionCaret {
                path: app.editor.path.clone().unwrap(),
                row: 99,
                col: 99,
            },
        );
        app.apply_typist_change(3);
        assert!(app.editor.cursor_row < app.editor.lines.len());
        let line_len = app.editor.lines[app.editor.cursor_row].chars().count();
        assert!(app.editor.cursor_col <= line_len);
    }

    // 2. Roster transitions: attach, detach, sole detach, reattach, resize.
    {
        let p = |id: u64, control: bool| Participant {
            id,
            name: format!("client-{id}"),
            cols: 80,
            rows: 24,
            control,
            version: env!("CARGO_PKG_VERSION").to_string(),
        };

        let tmp = tempfile::tempdir().unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.status = String::from("Ready");

        app.apply_session_roster(vec![p(1, true)], None);
        assert_eq!(app.status, "Ready");

        app.apply_session_roster(vec![p(1, true), p(2, false)], None);
        assert!(
            app.status
                .contains("A participant attached read-only (2 attached)")
        );

        app.apply_session_roster(vec![p(1, true)], None);
        assert_eq!(app.status, "A participant detached (1 attached)");

        app.apply_session_roster(vec![], None);
        assert!(
            !app.status.contains("0 attached"),
            "empty roster must never say 0 attached: {}",
            app.status
        );
        assert_eq!(app.status, "Ready");

        app.apply_session_roster(vec![p(3, true)], None);
        assert_eq!(app.status, "Reattached to the session");

        // Sub-500ms detach + reattach (direct replacement of participant IDs).
        app.status = String::from("A participant detached (1 attached)");
        app.apply_session_roster(vec![p(4, true)], None);
        assert_eq!(app.status, "Reattached to the session");

        // Resizing the same client leaves status untouched.
        app.status = String::from("Saved main.rs");
        let mut resized = p(4, true);
        resized.cols = 120;
        app.apply_session_roster(vec![resized], None);
        assert_eq!(app.status, "Saved main.rs");
    }
}

/// #1044: when a read-only participant requests write control, the inner croft
/// surfaces a Grant / Deny picker to the control holder on `poll_session_typing`.
#[test]
fn readonly_control_request_opens_grant_deny_picker_for_holder() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("ctrl-req.mux.sock");
    let token = "holder-prompt-token";
    let sock_srv = socket.clone();
    let server = std::thread::spawn(move || {
        crate::session_host::serve_with_token(&sock_srv, None, &[String::from("/bin/cat")], token)
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !crate::session::is_alive(&socket) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(crate::session::is_alive(&socket));

    let mut app = App::new(dir.path().to_path_buf()).unwrap();
    app.session_channel = crate::session_host::InnerChannel::connect(&socket, token);
    assert!(app.session_channel.is_some());

    // Connect holder then read-only browser guest.
    let connect_client = |name: &str| {
        let mut s = std::os::unix::net::UnixStream::connect(&socket).unwrap();
        s.write_all(&crate::session_host::encode_control_frame(
            &crate::session_host::Control::Hello {
                name: name.to_string(),
                cols: 80,
                rows: 24,
                version: String::new(),
                client_id: String::new(),
            },
        ))
        .unwrap();
        // Receipt of SelfRole proves that the host has seated this
        // connection. Never race two greetings on separate client threads.
        use std::io::Read;
        s.set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        let mut reader = crate::session_host::FrameReader::new();
        let mut buf = [0; 4096];
        loop {
            let n = s.read(&mut buf).unwrap();
            assert!(n > 0);
            if reader.push(&buf[..n]).into_iter().any(|frame| {
                matches!(
                    frame,
                    crate::session_host::Frame::Control(
                        crate::session_host::Control::SelfRole { .. }
                    )
                )
            }) {
                break;
            }
        }
        s
    };
    let mut owner = connect_client("owner");
    let mut guest = connect_client("browser");

    // A request must not intercept typing in another dialog or
    // disappear while that dialog is open.
    app.open_command_palette();
    guest
        .write_all(&crate::session_host::encode_control_frame(
            &crate::session_host::Control::RequestWrite,
        ))
        .unwrap();

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while !app
        .session_channel
        .as_ref()
        .unwrap()
        .control_request_queued()
    {
        assert!(std::time::Instant::now() < deadline, "request was lost");
        app.poll_session_typing();
        assert!(app.list_picker.is_none());
        assert!(app.command_palette.is_some());
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    app.command_palette = None;
    assert!(app.poll_session_typing());
    let picker = app
        .list_picker
        .as_ref()
        .expect("control request must open Grant/Deny picker for holder");
    assert_eq!(
        picker.purpose,
        crate::widgets::list_picker::ListPurpose::SessionParticipantAction
    );
    assert!(
        picker.title.contains("browser wants write control"),
        "{}",
        picker.title
    );
    assert!(picker.rows[0].id.starts_with("deny:"));
    assert!(picker.rows.iter().any(|r| r.id.starts_with("grant:")));
    assert_eq!(picker.rows.len(), 2);

    // Clean exit.
    owner
        .write_all(&crate::session_host::encode_bytes_frame(&[0x04]))
        .unwrap();
    let _ = server.join();
}

/// Headless end-to-end of the Phase D live wiring (#56, #1379): two Apps on
/// the same workspace (an owner and a solo guest) connected through a real
/// relay socket. The guest bootstraps the owner's buffer, edits flow both ways
/// and converge, the guest never echoes an applied edit back, and the
/// save-owner gates hold (guest Cmd+S and Save with Sudo are no-ops with a
/// hint; the owner writes).
#[test]
fn collab_solo_apps_bootstrap_edit_and_gate_saves() {
    let (_tmp, file, mut owner, mut guest) = collab_pair_on("f.txt", "hello world");

    guest.editor.insert_str("GUEST ");
    pump_apps_until(
        &mut [&mut owner, &mut guest],
        "guest edit reaches owner",
        |apps| apps[0].editor.lines[0].contains("GUEST"),
    );

    owner.editor.cursor_row = 0;
    owner.editor.cursor_col = 0;
    owner.editor.insert_str("OWNER ");
    pump_apps_until(
        &mut [&mut owner, &mut guest],
        "concurrent edits converge",
        |apps| {
            apps[0].editor.lines == apps[1].editor.lines
                && apps[0].editor.lines[0].contains("OWNER")
        },
    );

    // A single empty poll does not prove that trailing caret frames have
    // arrived. Require twenty consecutive quiet polls within the deadline.
    let settled = owner.editor.lines.clone();
    let settle = Instant::now() + Duration::from_secs(5);
    let mut quiet = 0;
    while quiet < 20 {
        let owner_drained = owner.poll_collab();
        let guest_drained = guest.poll_collab();
        if owner_drained || guest_drained {
            quiet = 0;
        } else {
            quiet += 1;
        }
        assert!(
            Instant::now() < settle,
            "the wire never went quiet: an echo storm, not a trailing caret"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(owner.editor.lines, settled);
    assert_eq!(guest.editor.lines, settled);

    // Save-owner gate: neither Cmd+S nor Save with Sudo (#1379) writes for guest.
    let disk_before = std::fs::read_to_string(&file).unwrap();
    guest.save();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), disk_before);
    assert!(
        guest.status.contains("owner saves"),
        "guest gets a hint, got: {}",
        guest.status
    );
    let panes = guest.terminals.len();
    guest.run_command(crate::widgets::command_palette::Command::SaveWithSudo);
    assert_eq!(guest.terminals.len(), panes);
    assert!(guest.pending_sudo_saves.is_empty());
    assert!(guest.status.contains("owner saves"), "{}", guest.status);

    // A new guest cannot undo a batch from before joining the session.
    guest.undo_last_replace_all();
    assert!(guest.status.contains("owner-only"), "{}", guest.status);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), disk_before);

    // The owner writes the converged text.
    owner.save();
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        settled.join("\n"),
        "owner save must persist the converged buffer"
    );
}

/// #1147: while the owner is alive across heartbeats, guest saves stay
/// deferred; once the owner quits, stranded guest edits rejoin and converge
/// when a new owner connects; and after that owner quits, guest Cmd+S writes
/// the converged work to disk.
#[test]
fn guest_save_defers_to_live_owner_writes_after_owner_leaves_and_rejoins_new_owner() {
    let (tmp, file, mut owner, mut guest) = collab_pair_on("plan.txt", "Owner: alice\nDue: Friday");
    let socket = owner.collab.config.clone().unwrap().0;

    // Guest edits line 2 and syncs to owner.
    guest.editor.cursor_row = 1;
    guest.editor.cursor_col = "Due: Friday".len();
    guest.editor.insert_str(" -> moved to Monday");
    pump_apps_until(
        &mut [&mut owner, &mut guest],
        "the edit reaches the owner",
        |apps| {
            apps[0]
                .editor
                .lines
                .get(1)
                .is_some_and(|l| l.ends_with("Monday"))
        },
    );

    // 1. While the owner stays present across multiple heartbeats, guest saves defer.
    let until = Instant::now() + Duration::from_millis(2500);
    while Instant::now() < until {
        owner.poll_collab();
        guest.poll_collab();
        std::thread::sleep(Duration::from_millis(5));
    }
    guest.save();
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "Owner: alice\nDue: Friday"
    );
    assert!(guest.status.contains("owner saves"), "{}", guest.status);

    // 2. Owner quits -> guest makes stranded edits -> new owner joins and converges.
    drop(owner);
    let wait_owner_left = |guest: &mut App| {
        let until = Instant::now() + Duration::from_secs(3);
        while Instant::now() < until && !guest.status.contains("owner left") {
            guest.poll_collab();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            guest.status.contains("owner left"),
            "expected owner-left notice, got: {}",
            guest.status
        );
    };
    wait_owner_left(&mut guest);

    guest.editor.cursor_row = 0;
    guest.editor.cursor_col = "Owner: alice".len();
    guest.editor.insert_str(" and bob");
    let mut owner2 = App::new(tmp.path().to_path_buf()).unwrap();
    owner2.collab.config = Some((socket, crate::collab::CollabRole::Owner));
    owner2.open_file_at_launch(&file);
    pump_apps_until(
        &mut [&mut owner2, &mut guest],
        "the new owner converges",
        |apps| {
            apps[0].editor.lines == apps[1].editor.lines
                && apps[0].editor.lines[0].ends_with("and bob")
        },
    );
    assert_eq!(
        guest.editor.lines,
        vec!["Owner: alice and bob", "Due: Friday -> moved to Monday"]
    );
    assert!(
        !guest.status.contains("owner left"),
        "OwnerReturned replaces the owner-left banner, got: {}",
        guest.status
    );

    // 3. Once the second owner quits too, guest Cmd+S persists directly to disk.
    drop(owner2);
    wait_owner_left(&mut guest);
    guest.save();
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "Owner: alice and bob\nDue: Friday -> moved to Monday",
        "{}",
        guest.status
    );
}

/// Splitting a live shared file seeds the duplicate pane from the replicated
/// document (never reverting peers to the stale disk copy), keeps every pane
/// mirrored while online, and replays offline edits made in both split panes
/// once the link reconnects.
#[test]
fn split_live_file_mirrors_online_and_replays_offline_edits_across_panes() {
    let (_tmp, _file, mut owner, mut guest) = collab_pair_on("f.txt", "hello world");

    guest.editor.insert_str("SESSION ");
    pump_apps_until(
        &mut [&mut owner, &mut guest],
        "session edit converges",
        |apps| {
            apps[0].editor.lines == apps[1].editor.lines
                && apps[0].editor.lines[0].contains("SESSION")
        },
    );
    let session_text = owner.editor.lines.clone();

    // 1. Splitting seeds from the live doc and typing extends without reverting.
    guest.split_editor_dir(crate::app::editor_layout::SplitDir::Horizontal, true);
    pump_apps_until(
        &mut [&mut owner, &mut guest],
        "the split pane seeds from the live doc, not the disk",
        |apps| apps[1].editor.lines == session_text,
    );
    guest.editor.insert_str("MORE ");
    pump_apps_until(
        &mut [&mut owner, &mut guest],
        "the split edit reaches the owner",
        |apps| apps[0].editor.lines[0].contains("MORE"),
    );
    assert!(
        owner.editor.lines[0].contains("SESSION"),
        "the pre-split session work survived, got: {:?}",
        owner.editor.lines
    );
    pump_apps_until(&mut [&mut owner, &mut guest], "both panes mirror", |apps| {
        apps[1].editor.lines == apps[0].editor.lines
            && apps[1].editor_layout.inactive_groups().all(|grp| {
                grp.editors
                    .iter()
                    .all(|ed| ed.lines == apps[0].editor.lines)
            })
    });

    // 2. Link dies (no harvested merge base): edits in both panes survive reconnect.
    guest.collab.session = None;
    guest.collab.last_connect = Some(Instant::now());
    guest.editor.insert_str("RIGHT ");
    guest.poll_collab();
    guest.focus_editor_group(true);
    guest.editor.insert_str("LEFT ");
    guest.poll_collab();

    guest.collab.last_connect = None;
    pump_apps_until(
        &mut [&mut owner, &mut guest],
        "both offline edits reach the owner",
        |apps| {
            let text = apps[0].editor.lines.join("\n");
            text.contains("SESSION")
                && text.contains("MORE")
                && text.contains("RIGHT")
                && text.contains("LEFT")
        },
    );
}

/// A guest whose bootstrap nobody answered degrades to plain local editing,
/// as the timeout promises: the input gate lifts, the file stays local-only
/// (no re-request re-arming the gate every 3 seconds), and the guest's save
/// writes to disk — with no owner there is no other author to defer to, so
/// a refused save meant the work could never persist anywhere.
#[test]
fn a_guest_without_an_owner_degrades_to_local_editing_and_saves() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("f.txt");
    std::fs::write(&file, "hello").unwrap();
    let socket = spawn_relay(tmp.path());

    // A guest alone on the relay: nobody answers its snapshot request.
    let mut guest = App::new(tmp.path().to_path_buf()).unwrap();
    guest.collab.config = Some((socket, crate::collab::CollabRole::Guest));
    guest.open_file_at_launch(&file);
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        guest.poll_collab();
        if let Some(s) = guest.collab.session.as_ref()
            && s.is_local_only("f.txt")
        {
            break;
        }
        assert!(Instant::now() < deadline, "bootstrap never gave up");
        std::thread::sleep(Duration::from_millis(20));
    }
    // Later ticks must not re-arm the bootstrap gate.
    for _ in 0..5 {
        guest.poll_collab();
    }
    assert!(
        !guest
            .collab
            .session
            .as_ref()
            .unwrap()
            .is_bootstrapping("f.txt"),
        "the tick re-armed the input gate after the give-up"
    );
    // The guest is the only author: its save persists.
    guest.editor.insert_str("LOCAL ");
    guest.save();
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        guest.editor.lines.join("\n"),
        "the degraded file's save must reach disk, got status: {}",
        guest.status
    );
}

#[test]
fn palette_cut_and_paste_wait_for_collab_bootstrap_and_attachment() {
    use crate::command_registry::Command;
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("f.txt");
    std::fs::write(&file, "shared").unwrap();
    let socket = spawn_relay(tmp.path());

    let mut guest = App::new(tmp.path().to_path_buf()).unwrap();
    guest.collab.config = Some((socket, crate::collab::CollabRole::Guest));
    guest.open_file_at_launch(&file);
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        guest.poll_collab();
        if guest
            .collab
            .session
            .as_ref()
            .is_some_and(|s| s.is_bootstrapping("f.txt"))
        {
            break;
        }
        assert!(Instant::now() < deadline, "guest never entered bootstrap");
        std::thread::sleep(Duration::from_millis(10));
    }

    guest.run_command(Command::SelectAll);
    guest.clipboard_reader = || Some(String::from("injected"));
    guest.run_command(Command::EditorCut);
    assert_eq!(guest.editor.lines, ["shared"]);
    assert!(guest.status.contains("joining the shared session"));

    guest.run_command(Command::EditorPaste);
    assert_eq!(guest.editor.lines, ["shared"]);
    assert!(guest.status.contains("joining the shared session"));
}

/// While the relay link is down, a disconnected guest can save its shared file
/// to disk, and reconnecting replays its offline edits three-way against the
/// last shared base so both guest and owner edits made during the outage
/// survive on every replica.
#[test]
fn disconnected_guest_saves_and_reconnect_merges_offline_edits() {
    let (_tmp, file, mut owner, mut guest) = collab_pair_on("f.txt", "alpha\nbeta\ngamma");

    // Pre-outage live edit so the harvested merge base diverges from disk.
    guest.editor.insert_str("SESSION ");
    pump_apps_until(
        &mut [&mut owner, &mut guest],
        "session edit converges",
        |apps| {
            apps[0].editor.lines == apps[1].editor.lines
                && apps[0].editor.lines[0].contains("SESSION")
        },
    );

    // Link dies through the real teardown (harvests merge base).
    let dead = guest.collab.session.take().unwrap();
    guest.drop_lost_collab_session(dead);
    guest.collab.last_connect = Some(Instant::now());

    // Guest edits line 1 offline and saves directly to disk while disconnected.
    guest.editor.insert_str("OFFLINE ");
    guest.save();
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        guest.editor.lines.join("\n"),
        "a disconnected guest's save must reach disk, got status: {}",
        guest.status
    );

    // Meanwhile, the owner edits line 3 and flushes it into its live doc.
    owner.editor.cursor_row = 2;
    owner.editor.cursor_col = 0;
    owner.editor.insert_str("OWNER ");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !owner
        .collab
        .session
        .as_ref()
        .and_then(|s| s.doc_text("f.txt"))
        .is_some_and(|t| t.contains("OWNER"))
    {
        assert!(
            Instant::now() < deadline,
            "owner edit never entered collab doc"
        );
        owner.poll_collab();
        std::thread::sleep(Duration::from_millis(5));
    }

    // Reconnect: guest keeps offline work and merges with owner's outage edit.
    guest.collab.last_connect = None;
    pump_apps_until(
        &mut [&mut owner, &mut guest],
        "reconnect goes live",
        |apps| {
            apps[1]
                .collab
                .session
                .as_ref()
                .is_some_and(|s| s.is_live("f.txt"))
        },
    );
    assert!(
        guest.editor.lines[0].contains("OFFLINE"),
        "the bootstrap deleted the guest's offline edit, got: {:?}",
        guest.editor.lines
    );
    pump_apps_until(
        &mut [&mut owner, &mut guest],
        "both offline-era edits converge on every replica",
        |apps| {
            apps[0].editor.lines == apps[1].editor.lines
                && apps[0]
                    .editor
                    .lines
                    .first()
                    .is_some_and(|l| l.contains("SESSION") && l.contains("OFFLINE"))
                && apps[0]
                    .editor
                    .lines
                    .get(2)
                    .is_some_and(|l| l.contains("OWNER"))
        },
    );
}

/// Diff, image, and sheet tabs can carry a shared file's path (a diff tab
/// stores it so close-by-path works), but their `lines` are not documents:
/// the collab passes must never seed, span-splice, or mark them — and a
/// diff tab sitting earlier in the tab strip must not shadow the real text
/// tab out of receiving the session's updates.
#[test]
fn collab_never_touches_diff_image_or_sheet_tabs() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("f.txt");
    std::fs::write(&file, "hello world").unwrap();
    let socket = spawn_relay(tmp.path());
    let mut owner = App::new(tmp.path().to_path_buf()).unwrap();
    owner.collab.config = Some((socket.clone(), crate::collab::CollabRole::Owner));
    let mut guest = App::new(tmp.path().to_path_buf()).unwrap();
    guest.collab.config = Some((socket, crate::collab::CollabRole::Guest));
    owner.open_file_at_launch(&file);
    // The guest's diff tab lands at index 0, AHEAD of the text tab: a
    // first-found-by-path lookup would hand it the session's updates.
    guest.editor.open_diff(&file, &file).unwrap();
    guest.open_file_at_launch(&file);
    pump_apps_until(&mut [&mut owner, &mut guest], "bootstrap", |apps| {
        apps[1]
            .collab
            .session
            .as_ref()
            .is_some_and(|s| s.is_live("f.txt"))
    });
    owner.editor.insert_str("OWNER ");
    pump_apps_until(
        &mut [&mut owner, &mut guest],
        "the owner edit reaches the guest text tab",
        |apps| {
            apps[1].editor.lines == apps[0].editor.lines
                && apps[1].editor.lines[0].contains("OWNER")
        },
    );
    let diff_tab = &guest.editor.editors[0];
    assert!(diff_tab.diff.is_some(), "the diff tab survived");
    assert_eq!(
        diff_tab.collab_doc_gen, 0,
        "a diff tab must never be marked as an attached collab buffer"
    );
    assert!(
        !diff_tab.lines.join("\n").contains("hello"),
        "the collab passes seeded document text into a diff tab"
    );
}

#[test]
fn diff_edit_routes_collab_guard_through_backing_buffer_and_blocks_unattached_paste() {
    use crate::widgets::diff::DiffSide;
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("f.txt");
    std::fs::write(&file, "a\n").unwrap();
    let socket = spawn_relay(tmp.path());
    let mut owner = App::new(tmp.path().to_path_buf()).unwrap();
    owner.collab.config = Some((socket.clone(), crate::collab::CollabRole::Owner));
    let mut guest = App::new(tmp.path().to_path_buf()).unwrap();
    guest.collab.config = Some((socket, crate::collab::CollabRole::Guest));
    owner.open_file_at_launch(&file);
    guest.open_file_at_launch(&file);
    pump_apps_until(&mut [&mut owner, &mut guest], "bootstrap", |apps| {
        apps[1]
            .collab
            .session
            .as_ref()
            .is_some_and(|s| s.is_live("f.txt"))
            && apps[1].editor.collab_doc_gen > 0
    });

    // Open an editable head-vs-working diff and close the text tab so the diff
    // is the only tab holding `f.txt` (unattached when reopened on demand).
    guest
        .editor
        .open_head_diff_with_text(PathBuf::from("f.txt (HEAD)"), "old\n", &file, true)
        .unwrap();
    guest.tag_open_diff(crate::widgets::diff::DiffSource::HeadVsWorking {
        root: tmp.path().to_path_buf(),
        rel: String::from("f.txt"),
    });
    if let Some(text_idx) = guest.editor.editors.iter().position(|ed| ed.diff.is_none()) {
        guest.editor.close_tab(text_idx);
    }
    guest.focus_pane(Pane::Editor);
    assert_eq!(guest.editor.tab_count(), 1);
    assert!(guest.editor.diff.is_some());
    assert_eq!(guest.editor.collab_doc_gen, 0);
    {
        let diff = guest.editor.diff.as_mut().unwrap();
        let row = diff.right_display_row(0);
        diff.start_selection(DiffSide::Right, row, 1);
    }

    // 1. Bracketed paste while no attached text tab exists opens the backing
    //    tab for collab attachment and refuses to mutate it while unattached.
    guest.paste_diff_text("x");
    assert!(
        guest.status.contains("syncing this pane"),
        "unexpected status: {}",
        guest.status
    );
    assert_eq!(guest.editor.tab_count(), 2);
    assert_eq!(guest.editor.editors[1].lines, ["a"]);
    assert_eq!(guest.editor.editors[1].collab_doc_gen, 0);

    // 2. Once collab attaches the backing text tab, keyboard edits and pastes
    //    from the diff tab (whose own collab_doc_gen stays 0) succeed and sync.
    pump_apps_until(
        &mut [&mut owner, &mut guest],
        "attach backing tab",
        |apps| apps[1].editor.editors[1].collab_doc_gen > 0,
    );
    assert_eq!(guest.editor.collab_doc_gen, 0);
    guest.status.clear();
    guest
        .handle_key(key(KeyCode::Char('Z'), KeyModifiers::NONE))
        .unwrap();
    assert!(
        !guest.status.contains("syncing this pane"),
        "attached backing buffer must not be blocked: {}",
        guest.status
    );
    assert_eq!(guest.editor.editors[1].lines[0], "aZ");
    guest.paste_diff_text("!");
    pump_apps_until(
        &mut [&mut owner, &mut guest],
        "diff edit replicates to owner",
        |apps| apps[0].editor.lines[0] == "aZ!",
    );
}

/// #2062: a workspace switch starts the multiplayer side over as
/// `CollabState::rebind` says. A session croft was launched into stays live,
/// with its socket, stream, connect throttle, last caret sent and name-tag
/// flag; the old root's merge bases and peers' carets go. The pattern names
/// every field, so a field added later has to say here whether a switch
/// starts it over.
#[test]
fn a_workspace_switch_keeps_a_launched_session_and_drops_the_old_roots_files() {
    let (_tmp, _file, _owner, mut guest) = collab_pair_on("plan.txt", "Owner: alice\nDue: Friday");
    let elsewhere = tempfile::tempdir().unwrap();
    let config = guest.collab.config.clone();
    let connected = guest.collab.last_connect;
    guest
        .collab
        .offline_base
        .insert(String::from("plan.txt"), String::from("base"));
    guest.collab.carets.insert(
        7,
        CollabCaret {
            file: String::from("plan.txt"),
            row: 1,
            col: 0,
            name: String::from("owner"),
            last_moved: Instant::now(),
        },
    );
    guest.collab.caret_sent = Some((String::from("plan.txt"), 1, 2));
    guest.collab.labels_visible = true;
    guest.collab.stream = Some(CollabStreamInfo {
        file: String::from("plan.txt"),
        name: String::from("nav"),
        site: 2,
        undo_group: 77,
    });

    guest.change_workspace_root(elsewhere.path().to_path_buf());
    guest.settle_workspace_load();

    let crate::app::agents_collab::CollabState {
        session,
        config: config_after,
        last_connect,
        offline_base,
        carets,
        caret_sent,
        labels_visible,
        stream,
    } = &guest.collab;
    assert!(session.is_some(), "a launched session stays connected");
    assert_eq!(
        *config_after, config,
        "with the socket it was launched into"
    );
    assert_eq!(*last_connect, connected);
    assert!(offline_base.is_empty(), "old-root merge bases go");
    assert!(carets.is_empty(), "old-root peer carets go");
    assert_eq!(*caret_sent, Some((String::from("plan.txt"), 1, 2)));
    assert!(*labels_visible);
    assert_eq!(stream.as_ref().map(|s| s.undo_group), Some(77));
}

/// A solo guest never hosts the navigator, and on the owner side a pilot's
/// `StreamState` drives the badge lifecycle while `collab_cancel_stream`
/// hints when idle and broadcasts `StreamCancel` when active.
#[test]
fn navigator_seat_skips_solo_guest_and_drives_stream_badge_and_cancel() {
    // 1. Solo guest viewport never spawns the navigator host.
    {
        let tmp = tempfile::tempdir().unwrap();
        let socket = tmp.path().join("collab.sock");
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.pair.record_path = tmp.path().join("x.pair.json");
        app.pair.socket = socket.clone();
        app.pair.host_lock_path = tmp.path().join("x.pair-host.lock");
        app.collab.config = Some((socket, crate::collab::CollabRole::Guest));
        app.pair.spawn_override = Some(Box::new(|_| {
            panic!("a solo guest must never spawn the pilot");
        }));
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
        app.pair.last_check = None;
        app.maybe_seat_navigator();
        assert!(app.pair.host.is_none());
    }

    // 2. Owner stream badge & StreamCancel lifecycle with a pilot seat.
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("f.txt");
    std::fs::write(&file, "hello world").unwrap();
    let socket = spawn_relay(tmp.path());

    let mut owner = App::new(tmp.path().to_path_buf()).unwrap();
    owner.collab.config = Some((socket.clone(), crate::collab::CollabRole::Owner));
    owner.open_file_at_launch(&file);

    owner.collab_cancel_stream();
    assert!(
        owner.status.to_lowercase().contains("no ai stream"),
        "inactive cancel hints, got: {}",
        owner.status
    );

    // Owner must be connected before the pilot broadcasts (relay has no replay).
    let deadline = Instant::now() + Duration::from_secs(5);
    while owner.collab.session.is_none() {
        assert!(Instant::now() < deadline, "owner never joined the relay");
        owner.poll_collab();
        std::thread::sleep(Duration::from_millis(5));
    }

    let mut pilot = {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(ch) =
                crate::collab::CollabChannel::connect(&socket, crate::collab::CollabRole::Guest)
            {
                break crate::collab::CollabSession::new(ch, "pilot".into());
            }
            assert!(Instant::now() < deadline, "pilot never connected");
            std::thread::sleep(Duration::from_millis(10));
        }
    };

    pilot.send_stream_state("f.txt", true);
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut dirty_on_arrival = false;
    while owner.collab.stream.is_none() {
        assert!(Instant::now() < deadline, "badge never appeared");
        dirty_on_arrival = owner.poll_collab();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(dirty_on_arrival, "the badge tick must request a redraw");
    let stream = owner.collab.stream.as_ref().unwrap();
    assert_eq!(
        (stream.name.as_str(), stream.file.as_str()),
        ("pilot", "f.txt")
    );

    owner.collab_cancel_stream();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let events = pilot.poll(|_| None);
        if events
            .iter()
            .any(|e| matches!(e, crate::collab::CollabEvent::StreamCancel))
        {
            break;
        }
        assert!(Instant::now() < deadline, "pilot never saw the cancel");
        std::thread::sleep(Duration::from_millis(5));
    }

    pilot.send_stream_state("f.txt", false);
    let deadline = Instant::now() + Duration::from_secs(5);
    while owner.collab.stream.is_some() {
        assert!(Instant::now() < deadline, "badge never cleared");
        owner.poll_collab();
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// #919: a peer's edit is no step of this user's undo. The owner types on
/// line 1 and a peer on line 3; the owner's Ctrl+Z removes only the owner's
/// text, the peer's stays, and the peer sees the undo as an ordinary edit.
#[test]
fn undo_reverts_only_your_own_edit_and_keeps_the_peers() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut owner, mut pilot) =
        owner_and_pilot_on(&tmp, "def a():\n    return 1\ndef b():\n    return 2");
    owner.editor.cursor_row = 0;
    owner.editor.cursor_col = "def a():".len();
    owner.editor.insert_str("  # A-edit");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !pilot
        .doc_text("f.txt")
        .is_some_and(|t| t.contains("A-edit"))
    {
        assert!(
            Instant::now() < deadline,
            "the peer never saw the owner's edit"
        );
        owner.poll_collab();
        pilot.poll(|_| None);
        std::thread::sleep(Duration::from_millis(5));
    }
    pilot_writes(
        &mut owner,
        &mut pilot,
        "def a():  # A-edit\n    return 1\ndef b():  # B-edit\n    return 2",
    );
    assert!(owner.editor.undo());
    let undone = "def a():\n    return 1\ndef b():  # B-edit\n    return 2";
    assert_eq!(
        owner.editor.lines.join("\n"),
        undone,
        "the owner's undo takes back the owner's edit, not the peer's"
    );
    assert!(
        !owner.editor.undo(),
        "the peer's edit is not the owner's step"
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while pilot.doc_text("f.txt") != Some(undone) {
        assert!(Instant::now() < deadline, "the peer never saw the undo");
        owner.poll_collab();
        pilot.poll(|_| None);
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// #918: peer edits before the caret carry both caret and scroll offset,
/// interleaved turns at the same spot keep each side's words in order, and
/// remote caret name-tag fade signals exactly one redraw per transition.
#[test]
fn peer_edits_carry_caret_scroll_interleaved_turns_and_fade_labels() {
    // 1. Peer edits earlier on the line and above the viewport carry caret & scroll.
    {
        let tmp = tempfile::tempdir().unwrap();
        let mut text: Vec<String> = (0..60).map(|i| format!("# {i}")).collect();
        text[40] = "    return f\"hi {name}\"".into();
        let (mut owner, mut pilot) = owner_and_pilot_on(&tmp, &text.join("\n"));
        owner.editor.scroll = 30;
        owner.editor.cursor_row = 40;
        owner.editor.cursor_col = text[40].len();
        text[40] = "    result = return f\"hi {name}\"".into();
        pilot_writes(&mut owner, &mut pilot, &text.join("\n"));
        text.insert(0, "import os".into());
        pilot_writes(&mut owner, &mut pilot, &text.join("\n"));
        assert_eq!(owner.editor.scroll, 31, "the view still starts at # 30");
        owner.editor.insert_str("  # A");
        assert_eq!(
            owner.editor.lines[41],
            "    result = return f\"hi {name}\"  # A"
        );
    }

    // 2. Interleaved turns at the same spot preserve word order.
    {
        let (_tmp, _file, mut owner, mut guest) =
            collab_pair_on("plan.txt", "Owner: alice\nDue: Friday");
        for app in [&mut owner, &mut guest] {
            app.editor.cursor_row = 0;
            app.editor.cursor_col = "Owner: alice".len();
        }
        for word in ["one", "two", "three"] {
            for typist in [0, 1] {
                let mut apps = [&mut owner, &mut guest];
                let tag = ["A", "B"][typist];
                apps[typist].editor.insert_str(&format!(" {tag}-{word}"));
                pump_apps_until(&mut apps, "the word reaches the peer", |apps| {
                    apps[0].editor.lines == apps[1].editor.lines
                });
            }
        }
        assert_eq!(
            owner.editor.lines[0],
            "Owner: alice A-one B-one A-two B-two A-three B-three"
        );
    }

    // 3. Remote caret name-tag fade signals one redraw on appear and one on expire.
    {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        assert!(
            !app.collab_labels_dirty(),
            "no carets, no labels, no redraw"
        );

        app.collab.carets.insert(
            2,
            CollabCaret {
                file: "f.txt".into(),
                row: 0,
                col: 3,
                name: "claude".into(),
                last_moved: Instant::now(),
            },
        );
        assert!(app.collab_labels_dirty(), "fresh tag: one redraw");
        assert!(!app.collab_labels_dirty(), "still visible: quiet");

        app.collab.carets.get_mut(&2).unwrap().last_moved = Instant::now() - Duration::from_secs(3);
        assert!(app.collab_labels_dirty(), "expired tag: one redraw");
        assert!(!app.collab_labels_dirty(), "stays hidden: quiet");
    }
}

/// #1382: when the session owner renames a shared file (or moves a folder
/// containing one), the guest retargets its tab to the new path, subsequent
/// edits flow in both directions, in-flight edits keyed by the old name land
/// on the renamed buffer, and if a shared file disappears on disk without a
/// rename the guest's Ctrl+S offers Save As instead of claiming edits are live.
#[test]
fn collab_owner_rename_and_folder_move_retarget_guest_and_preserve_edits() {
    use std::time::{Duration, Instant};
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let dir = root.join("sub");
    std::fs::create_dir_all(&dir).unwrap();
    let a = dir.join("a.txt");
    std::fs::write(&a, "v1").unwrap();
    let socket = root.join("collab.sock");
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

    let mut owner = App::new(root.to_path_buf()).unwrap();
    owner.collab.config = Some((socket.clone(), crate::collab::CollabRole::Owner));
    let mut guest = App::new(root.to_path_buf()).unwrap();
    guest.collab.config = Some((socket.clone(), crate::collab::CollabRole::Guest));
    owner.open_file_at_launch(&a);
    guest.open_file_at_launch(&a);

    let pump_until =
        |owner: &mut App, guest: &mut App, what: &str, done: &dyn Fn(&App, &App) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !done(owner, guest) {
                assert!(Instant::now() < deadline, "never settled: {what}");
                owner.poll_collab();
                guest.poll_collab();
                std::thread::sleep(Duration::from_millis(5));
            }
        };

    pump_until(&mut owner, &mut guest, "bootstrap sub/a.txt", &|o, g| {
        o.collab
            .session
            .as_ref()
            .is_some_and(|s| s.is_live("sub/a.txt"))
            && g.collab
                .session
                .as_ref()
                .is_some_and(|s| s.is_live("sub/a.txt"))
    });

    // 1. Owner renames `sub/a.txt` -> `sub/b.txt`. Before the guest polls the
    // rename, the guest edits under the old tab path (`in-flight` op).
    assert!(owner.run_file_move(FileMove::Rename {
        parent: dir.clone(),
        old: a.clone(),
        new_name: String::from("b.txt"),
    }));
    let b = dir.join("b.txt");
    assert_eq!(owner.editor.path.as_deref(), Some(b.as_path()));

    guest.editor.cursor_row = 0;
    guest.editor.cursor_col = guest.editor.lines[0].len();
    guest.editor.insert_str(" # in-flight");
    pump_until(
        &mut owner,
        &mut guest,
        "guest tab retargets and in-flight edit lands in owner b.txt",
        &|o, g| {
            g.editor.path.as_deref() == Some(b.as_path())
                && o.editor.lines[0].contains("# in-flight")
                && g.editor.lines == o.editor.lines
        },
    );

    // 2. Subsequent edits from both guest and owner flow under `sub/b.txt`.
    guest.editor.cursor_row = 0;
    guest.editor.cursor_col = guest.editor.lines[0].len();
    guest.editor.insert_str(" # guest");
    pump_until(
        &mut owner,
        &mut guest,
        "post-rename guest edit reaches owner",
        &|o, g| o.editor.lines[0].contains("# guest") && o.editor.lines == g.editor.lines,
    );

    owner.editor.cursor_row = 0;
    owner.editor.cursor_col = owner.editor.lines[0].len();
    owner.editor.insert_str(" # owner");
    pump_until(
        &mut owner,
        &mut guest,
        "post-rename owner edit reaches guest",
        &|o, g| g.editor.lines[0].contains("# owner") && o.editor.lines == g.editor.lines,
    );

    // 3. Moving the containing folder `sub` -> `pkg` re-keys `sub/b.txt` ->
    // `pkg/b.txt` on both sides and keeps edits flowing.
    assert!(owner.run_file_move(FileMove::Rename {
        parent: root.to_path_buf(),
        old: dir.clone(),
        new_name: String::from("pkg"),
    }));
    let pkg_b = root.join("pkg/b.txt");
    pump_until(
        &mut owner,
        &mut guest,
        "folder rename retargets guest tab",
        &|_, g| g.editor.path.as_deref() == Some(pkg_b.as_path()),
    );
    guest.editor.cursor_row = 0;
    guest.editor.cursor_col = guest.editor.lines[0].len();
    guest.editor.insert_str(" # moved");
    pump_until(
        &mut owner,
        &mut guest,
        "edit after folder move reaches owner",
        &|o, g| o.editor.lines[0].contains("# moved") && o.editor.lines == g.editor.lines,
    );

    // 4. Backstop: if the shared file vanishes on disk (e.g. external delete
    // or older owner), guest Ctrl+S opens Save As instead of falsely claiming
    // "your edits are already live".
    std::fs::remove_file(&pkg_b).unwrap();
    guest.save();
    assert!(
        guest
            .prompt
            .as_ref()
            .is_some_and(|p| matches!(p.kind, PromptKind::SaveAs)),
        "expected Save As prompt when shared file is missing on disk, status={}",
        guest.status
    );
    assert!(
        guest.status.contains("no longer exists on disk"),
        "{}",
        guest.status
    );
}

/// #1098: when a peer clears the implicit `final_newline` flag via `DocMeta`
/// (e.g. replacing a file with a single `"\n"`), an earlier local undo snapshot
/// must not reinstate `final_newline == true` on Ctrl+Z and double the newline
/// on save.
#[test]
fn undo_after_peer_doc_meta_preserves_final_newline_false() {
    use std::time::{Duration, Instant};
    let tmp = tempfile::tempdir().unwrap();
    let (mut owner, mut pilot) = owner_and_pilot_on(&tmp, "alpha\nbeta\n");
    assert!(owner.editor.has_final_newline());

    // Owner makes a local edit (pushing a snapshot while final_newline == true).
    owner.editor.cursor_row = 0;
    owner.editor.cursor_col = "alpha".len();
    owner.editor.insert_str("!");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !pilot
        .doc_text("f.txt")
        .is_some_and(|t| t.starts_with("alpha!"))
    {
        assert!(Instant::now() < deadline, "pilot never saw owner's edit");
        owner.poll_collab();
        pilot.poll(|_| None);
        std::thread::sleep(Duration::from_millis(5));
    }

    // Peer replaces the buffer with a single explicit newline and clears
    // final_newline so disk serialization stays 1 byte (`"\n"`), not `"\n\n"`.
    pilot.set_doc_final_newline("f.txt", false);
    pilot_writes(&mut owner, &mut pilot, "\n");
    let deadline = Instant::now() + Duration::from_secs(5);
    while owner.editor.has_final_newline() {
        assert!(Instant::now() < deadline, "owner never received DocMeta");
        owner.poll_collab();
        pilot.poll(|_| None);
        std::thread::sleep(Duration::from_millis(5));
    }

    // Undoing the earlier local edit must keep final_newline == false and
    // stay dirty so saving writes 1 byte (`"\n"`), not `"\n\n"`.
    assert!(owner.editor.undo());
    assert!(
        !owner.editor.has_final_newline(),
        "undo must not restore stale final_newline == true after peer DocMeta"
    );
    assert!(owner.editor.dirty, "buffer must remain dirty after undo");
    owner.save();
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("f.txt")).unwrap(),
        "\n"
    );
}

/// #1098: splitting a live shared file after a peer sent `DocMeta` must sync
/// the newly created sibling pane's `final_newline` flag from the session and
/// must never rebroadcast the stale on-disk `final_newline == true` back to
/// peers.
#[test]
fn splitting_after_peer_doc_meta_inherits_final_newline_without_rebroadcast() {
    use std::time::{Duration, Instant};
    let tmp = tempfile::tempdir().unwrap();
    let (mut owner, mut pilot) = owner_and_pilot_on(&tmp, "alpha\n");
    assert!(owner.editor.has_final_newline());

    // Peer switches the live document to `final_newline = false` while disk
    // still holds `"alpha\n"`.
    pilot.set_doc_final_newline("f.txt", false);
    pilot_writes(&mut owner, &mut pilot, "\n");
    let deadline = Instant::now() + Duration::from_secs(5);
    while owner.editor.has_final_newline() {
        assert!(Instant::now() < deadline, "owner never received DocMeta");
        owner.poll_collab();
        pilot.poll(|_| None);
        std::thread::sleep(Duration::from_millis(5));
    }

    // Owner splits the editor: the new sibling pane loads from disk (where
    // `final_newline == true`). Attaching must inherit `false` and never
    // flip the peer back to `true`.
    owner.split_editor_dir(crate::app::editor_layout::SplitDir::Horizontal, true);
    for _ in 0..20 {
        owner.poll_collab();
        pilot.poll(|_| None);
        std::thread::sleep(Duration::from_millis(5));
    }
    for group in owner.editor_layout.all_groups(&owner.editor) {
        for ed in &group.editors {
            assert!(
                !ed.has_final_newline(),
                "split sibling pane must inherit session final_newline == false"
            );
        }
    }
    assert!(
        !pilot.doc_final_newline("f.txt"),
        "split sibling pane must not rebroadcast stale final_newline == true"
    );
}

/// #1098: a metadata-only `DocMeta` change (e.g. replacing `"\n\n"` with `"\n"`,
/// where replicated lines stay `["", ""]` and only `final_newline` flips from
/// `true` to `false`) must set `last_edit_at` and bump `edit_seq` so delayed
/// autosave writes the updated single-newline file to disk.
#[test]
fn metadata_only_doc_meta_change_schedules_delayed_autosave() {
    use std::time::{Duration, Instant};
    let tmp = tempfile::tempdir().unwrap();
    let (mut owner, mut pilot) = owner_and_pilot_on(&tmp, "\n\n");
    assert!(owner.editor.has_final_newline());
    assert!(
        owner.editor.last_edit_at.is_none(),
        "freshly opened file has no pending autosave timestamp"
    );

    // Metadata-only flip: replicated body is already `"\n"`, only final_newline changes.
    let seq_before = owner.editor.edit_seq;
    pilot.set_doc_final_newline("f.txt", false);
    let deadline = Instant::now() + Duration::from_secs(5);
    while owner.editor.has_final_newline() {
        assert!(Instant::now() < deadline, "owner never received DocMeta");
        owner.poll_collab();
        pilot.poll(|_| None);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(owner.editor.dirty);
    assert!(
        owner.editor.last_edit_at.is_some(),
        "metadata-only DocMeta change must arm delayed autosave timestamp"
    );
    assert_ne!(
        owner.editor.edit_seq, seq_before,
        "metadata-only DocMeta change must advance edit_seq"
    );
    assert_eq!(
        owner.editor.collab_synced_seq, owner.editor.edit_seq,
        "remote DocMeta must stay echo-suppressed"
    );
}

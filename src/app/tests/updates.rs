//! Self-update: update checks, staged updates and relaunch.

use super::*;

/// Locate the rendered click target for `action` on the active update toast.
fn toast_button(app: &App, action: super::UpdateToastAction) -> Option<Rect> {
    app.update_toast
        .as_ref()?
        .buttons
        .iter()
        .find(|(_, a)| *a == action)
        .map(|(r, _)| *r)
}

/// #865 / #1844: only Ctrl/Cmd+Shift+F9 reaches the updater (other F9 chords
/// keep their breakpoint/logpoint roles); it starts an offered drift rebuild
/// once, checks for updates when idle, and arms re-exec when ready (including
/// when the terminal pane has focus).
#[test]
fn update_chord_dispatches_check_rebuild_and_relaunch_by_state_and_modifiers() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let ctrl_chord = key(KeyCode::F(9), KeyModifiers::CONTROL | KeyModifiers::SHIFT);

    // #865 guard: with a drift rebuild offered, adjacent F9 chords do not
    // touch the updater.
    app.local_drift = Some(String::from("def456"));
    let _ = app.handle_key(key(KeyCode::F(9), KeyModifiers::SHIFT));
    assert_eq!(app.status, "Open a file to set a conditional breakpoint");
    let _ = app.handle_key(key(
        KeyCode::F(9),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT | KeyModifiers::ALT,
    ));
    assert_eq!(app.status, "Open a file to set a logpoint");
    assert!(app.self_install.is_none(), "no rebuild started");
    assert!(!app.pending_reexec && !app.quit, "and no relaunch");

    // Ctrl+Shift+F9 starts the drift rebuild once and latches subsequent presses.
    let _ = app.handle_key(ctrl_chord);
    assert!(app.self_install.is_some(), "the chord starts the rebuild");
    assert!(
        app.editor.breakpoints.is_empty(),
        "and toggles no breakpoint"
    );
    assert!(!app.update_armed(), "a started rebuild latches the updater");
    let _ = app.handle_key(ctrl_chord);
    assert_eq!(app.status, "croft is already updating in the background");

    // Idle app: chord checks now instead of arming re-exec (#1844).
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let _ = app.handle_key(ctrl_chord);
    assert!(!app.pending_reexec && !app.quit);
    assert_eq!(app.status, "Checking for croft updates\u{2026}");
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(500),
        "the update check to answer",
        || app.poll_update_watch(),
    );
    assert_eq!(
        app.status,
        "Could not check for croft updates: tests never ask the network"
    );

    // Ready: Cmd+Shift+F9 arms re-exec, and Ctrl+Shift+F9 wins even over a
    // focused terminal pane.
    app.update_status = UpdateStatus::Ready;
    let _ = app.handle_key(key(
        KeyCode::F(9),
        KeyModifiers::SUPER | KeyModifiers::SHIFT,
    ));
    assert!(app.pending_reexec && app.quit);

    app.pending_reexec = false;
    app.quit = false;
    app.focus_pane(Pane::Terminal);
    let _ = app.handle_key(ctrl_chord);
    assert!(
        app.pending_reexec && app.quit,
        "a landed update's chord must win over PTY forwarding"
    );
}

/// #1844 / #2579: manual update checks honour the startup-check refusal rules,
/// recover if a check thread panics, report offline / up-to-date / available
/// outcomes, and `Help: Update croft` stages an already-offered version.
#[test]
fn manual_update_check_rules_outcomes_crash_recovery_and_staging() {
    assert_eq!(super::manual_update_check_refusal(false, false), None);
    for (remote, disabled) in [(true, false), (false, true), (true, true)] {
        let why = super::manual_update_check_refusal(remote, disabled)
            .expect("no check when the startup check is off");
        assert!(why.starts_with("No croft update is waiting"), "{why}");
    }

    let _guard = relay_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let home = tempfile::tempdir().unwrap();
    with_relay_home(home.path(), || {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.install_source = crate::update_check::InstallSource::SelfManaged;

        // #2579: a crashed check thread is released so subsequent checks run.
        app.update_fetch = || panic!("the check crashed (on purpose, in a test)");
        app.update_croft();
        assert!(app.manual_update_check.is_some(), "{}", app.status);
        crate::test_budget::await_spawned(
            std::time::Duration::from_millis(500),
            "the crashed check to settle",
            || {
                app.poll_update_watch();
                app.manual_update_check.is_none()
            },
        );

        type FetchFn = fn() -> Result<Option<crate::update_check::Release>, String>;
        let ask = |app: &mut App, fetch: FetchFn| {
            app.update_fetch = fetch;
            app.update_croft();
            assert_eq!(app.status, "Checking for croft updates\u{2026}");
            crate::test_budget::await_spawned(
                std::time::Duration::from_millis(500),
                "the update check to answer",
                || app.poll_update_watch(),
            );
            app.status.clone()
        };

        assert_eq!(
            ask(&mut app, || Err(String::from(
                crate::update_check::OFFLINE_REASON
            ))),
            "Could not check for croft updates: no internet connection"
        );
        assert_eq!(
            ask(&mut app, || Ok(None)),
            format!("croft v{} is up to date", env!("CARGO_PKG_VERSION"))
        );
        assert!(app.update_toast.is_none());
        assert_eq!(
            ask(&mut app, || Ok(Some("999.0.0".into()))),
            "croft v999.0.0 is available"
        );
        assert_eq!(
            app.update_toast
                .as_ref()
                .map(|t| t.release.version.as_str()),
            Some("999.0.0")
        );

        // #1844: Help: Update croft stages the version already on offer.
        app.run_command(crate::widgets::command_palette::Command::UpdateCroft);
        assert_eq!(
            app.staged_install.as_ref().map(|s| s.version.as_str()),
            Some("999.0.0")
        );
        assert!(app.manual_update_check.is_none(), "{}", app.status);
    });
}

/// #1844 / #1852: a failed staged update explains why in the popup, links to
/// its install log (replacing the release-notes link) and opens it in a tab,
/// and offers Retry which re-stages and hides the popup.
#[test]
fn failed_update_popup_links_install_log_and_retries() {
    use crate::update_watch::UpdateEvent;
    let _guard = relay_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let home = tempfile::tempdir().unwrap();
    with_relay_home(home.path(), || {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        let log = super::staged_install_log_path();
        std::fs::create_dir_all(log.parent().unwrap()).unwrap();
        std::fs::write(&log, "error: could not find `croft-software`\n").unwrap();

        app.install_source = crate::update_check::InstallSource::SelfManaged;
        app.update_toast = Some(super::UpdateToast::offer("9.9.9".into()));
        app.staged_install = Some(
            crate::update_check::StagedInstall::preloaded(
                &[UpdateEvent::InProgress, UpdateEvent::Failed],
                PathBuf::new(),
                "9.9.9",
            )
            .failing_with(crate::update_check::OFFLINE_REASON),
        );
        assert!(app.poll_update_watch());
        assert!(app.staged_install.is_none());
        assert!(
            app.status.contains("not installed: no internet connection"),
            "{}",
            app.status
        );

        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 50)).unwrap();
        term.draw(|f| app.render(f)).unwrap();
        let screen = screen_text(&term);
        for want in [
            "Update Failed",
            "Not installed: no internet connection.",
            "View the Install Log",
        ] {
            assert!(screen.contains(want), "{want:?} in\n{screen}");
        }
        assert!(
            !screen.contains("What's New in v9.9.9"),
            "one link: the log"
        );

        let link = toast_button(&app, super::UpdateToastAction::InstallLog).expect("a log link");
        left_click(&mut app, link.x + 6, link.y);
        assert_eq!(app.editor.path.as_deref(), Some(log.as_path()));

        let retry = toast_button(&app, super::UpdateToastAction::Update).expect("a Retry button");
        assert_eq!(
            term.backend().buffer()[(retry.x + 2, retry.y)].symbol(),
            "R",
            "labelled Retry"
        );
        left_click(&mut app, retry.x, retry.y);
        assert!(app.staged_install.is_some(), "Retry stages again");
        assert!(
            app.update_toast.is_none(),
            "Retry takes the popup down: the status bar shows the build (#1852)"
        );
    });
}

/// #333: a newer release raises a bottom-left card with release-notes link,
/// yields clicks to any overlay covering its buttons, folds via Later into a
/// clickable status-bar pill without persisting dismissal, and clears + persists
/// the dismissed version on Skip.
#[test]
fn update_offer_card_actions_overlay_occlusion_and_skip_persistence() {
    let _guard = relay_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let home = tempfile::tempdir().unwrap();
    with_relay_home(home.path(), || {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        app.install_source = crate::update_check::InstallSource::SelfManaged;
        app.update_check = Some(crate::update_check::UpdateCheck::preloaded(Some(
            crate::update_check::Release {
                version: "9.9.9".into(),
                published: Some("2026-03-03".into()),
                size: Some(20_803_574),
            },
        )));
        assert!(app.poll_update_watch(), "the offer landing is a redraw");
        let toast = app
            .update_toast
            .as_ref()
            .expect("the offer raises the toast");
        assert_eq!(toast.release.version, "9.9.9");

        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 50)).unwrap();
        term.draw(|f| app.render(f)).unwrap();
        let screen = screen_text(&term);
        for shown in [
            "Update Available",
            "Version:  v9.9.9",
            "Released:  Mar 3, 2026",
            "Size:  19.8 MB",
            "What's New in v9.9.9",
        ] {
            assert!(screen.contains(shown), "{shown:?} in\n{screen}");
        }
        let status_row = screen.lines().last().unwrap().to_string();
        assert!(
            status_row.contains("Update Available: v9.9.9"),
            "the pill under the card: {status_row:?}"
        );
        let update = toast_button(&app, super::UpdateToastAction::Update).expect("Update button");
        assert!(update.x < 70 && update.y > 40, "bottom-left: {update:?}");

        // Clicking the release-notes link opens the GitHub tag URL and leaves
        // the card open.
        let link =
            toast_button(&app, super::UpdateToastAction::ReleaseNotes).expect("release-notes link");
        left_click(&mut app, link.x + 10, link.y);
        assert_eq!(
            app.status,
            "Open https://github.com/vitali87/croft/releases/tag/v9.9.9"
        );
        assert!(
            app.update_toast.as_ref().is_some_and(|t| t.open),
            "reading the notes leaves the offer up"
        );

        // An overlay painted over the card takes clicks on covered buttons.
        let at = toast_button(&app, super::UpdateToastAction::Skip)
            .expect("Skip, while nothing covers it");
        let uncovered = term.backend().buffer()[(at.x, at.y)].symbol().to_string();
        assert_eq!(uncovered, crate::widgets::update_popup::HALF_CAP_L);
        app.open_status_indent_menu(at.x, at.y - 2);
        term.draw(|f| app.render(f)).unwrap();
        let cap = term.backend().buffer()[(at.x, at.y)].symbol().to_string();
        assert_ne!(cap, uncovered, "the menu covers Skip's cap");
        assert_eq!(
            toast_button(&app, super::UpdateToastAction::Skip),
            None,
            "a covered button is no target"
        );
        left_click(&mut app, at.x + 1, at.y);
        assert!(app.update_toast.is_some(), "the click was the menu's");
        let cache_dir = home.path().join(".cache").join("croft");
        assert_eq!(
            crate::update_check::CheckCache::load(&cache_dir).dismissed,
            None
        );
        app.context_menu = None;
        term.draw(|f| app.render(f)).unwrap();
        assert_eq!(toast_button(&app, super::UpdateToastAction::Skip), Some(at));

        // Later: folded into its status-bar pill without persisting dismissal.
        let later = toast_button(&app, super::UpdateToastAction::Later).expect("Later button");
        left_click(&mut app, later.x, later.y);
        assert!(
            app.update_toast.as_ref().is_some_and(|t| !t.open),
            "Later folds the card into its pill"
        );
        term.draw(|f| app.render(f)).unwrap();
        let screen = screen_text(&term);
        assert!(!screen.contains("What's New in v9.9.9"), "{screen}");
        assert!(
            app.update_toast.as_ref().unwrap().buttons.is_empty(),
            "and has no controls to click"
        );
        assert!(
            screen.contains("Update Available: v9.9.9"),
            "the pill stays"
        );
        assert_eq!(
            crate::update_check::CheckCache::load(&cache_dir).dismissed,
            None,
            "Later remembers nothing"
        );
        assert!(app.staged_install.is_none(), "Later stages nothing");

        // The status-bar pill reopens the card, and Skip dismisses + remembers it.
        let pill = app.status_hits.offer;
        assert!(pill.width > 0, "the pill is a click target");
        left_click(&mut app, pill.x + 2, pill.y);
        assert!(app.update_toast.as_ref().is_some_and(|t| t.open));
        term.draw(|f| app.render(f)).unwrap();

        let skip = toast_button(&app, super::UpdateToastAction::Skip).expect("Skip button");
        left_click(&mut app, skip.x, skip.y);
        assert!(app.update_toast.is_none(), "Skip clears card and pill");
        assert!(app.staged_install.is_none(), "Skip stages nothing");
        assert_eq!(
            crate::update_check::CheckCache::load(&cache_dir)
                .dismissed
                .as_deref(),
            Some("9.9.9"),
            "Skip is remembered"
        );
        term.draw(|f| app.render(f)).unwrap();
        assert!(!screen_text(&term).contains("9.9.9"));
    });
}

/// #333 / #1852: spinner frames cycle and wrap cleanly; clicking Update hides
/// the popup and shows a single status-bar progress indicator; landing offers
/// Relaunch without auto-re-execing and only clicking Relaunch arms re-exec.
#[test]
fn staged_update_progress_spinner_and_relaunch() {
    use crate::update_watch::UpdateEvent;

    let cycle = UPDATE_SPINNER_FRAME_MS * UPDATE_SPINNER_FRAMES.len() as u128;
    for (label, elapsed, want) in [
        ("start frame", 0, UPDATE_SPINNER_FRAMES[0]),
        (
            "second frame",
            UPDATE_SPINNER_FRAME_MS,
            UPDATE_SPINNER_FRAMES[1],
        ),
        (
            "mid-frame floor",
            UPDATE_SPINNER_FRAME_MS * 5 + 50,
            UPDATE_SPINNER_FRAMES[5],
        ),
        ("wrap to frame 0", cycle, UPDATE_SPINNER_FRAMES[0]),
        (
            "wrap to frame 1",
            cycle + UPDATE_SPINNER_FRAME_MS,
            UPDATE_SPINNER_FRAMES[1],
        ),
    ] {
        assert_eq!(update_spinner_frame(elapsed), want, "{label}");
    }

    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.install_source = crate::update_check::InstallSource::SelfManaged;
    app.update_toast = Some(super::UpdateToast::offer("9.9.9".into()));
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 40)).unwrap();
    term.draw(|f| app.render(f)).unwrap();

    let update = toast_button(&app, super::UpdateToastAction::Update).expect("Update button");
    left_click(&mut app, update.x, update.y);
    assert!(app.staged_install.is_some(), "Update stages the version");
    assert!(app.update_toast.is_none(), "Update takes the popup down");

    // InProgress shows the build version once, in the status bar only (#1852).
    app.staged_install = Some(crate::update_check::StagedInstall::preloaded(
        &[UpdateEvent::InProgress],
        PathBuf::new(),
        "9.9.9",
    ));
    assert!(app.poll_update_watch());
    term.draw(|f| app.render(f)).unwrap();
    let screen = screen_text(&term);
    let rows: Vec<&str> = screen.lines().collect();
    let status_row = *rows.last().unwrap();
    assert!(
        status_row.contains("Updating croft to v9.9.9 in the background"),
        "the status bar carries the build and names the version: {status_row:?}"
    );
    let mentions: Vec<&str> = rows.into_iter().filter(|r| r.contains("9.9.9")).collect();
    assert_eq!(
        mentions,
        [status_row],
        "the build is shown once, in the status bar"
    );

    // Ready brings back the Relaunch card without re-execing automatically (#333).
    let staged = tmp.path().join("staged-croft");
    app.staged_install = Some(crate::update_check::StagedInstall::preloaded(
        &[UpdateEvent::InProgress, UpdateEvent::Ready],
        staged.clone(),
        "9.9.9",
    ));
    assert!(app.poll_update_watch());
    assert_eq!(app.staged_status, UpdateStatus::Ready);
    assert!(app.any_update_ready());
    assert!(!app.pending_reexec, "landing never relaunches by itself");
    assert_eq!(
        app.staged_update_binary().as_deref(),
        Some(staged.as_path())
    );
    let toast = app.update_toast.as_ref().expect("the ready popup");
    assert!(toast.ready && toast.release.version == "9.9.9");

    term.draw(|f| app.render(f)).unwrap();
    let relaunch =
        toast_button(&app, super::UpdateToastAction::Relaunch).expect("a Relaunch button");
    left_click(&mut app, relaunch.x, relaunch.y);
    assert!(app.pending_reexec && app.quit, "Relaunch arms the re-exec");
}

/// Crashed background worker threads for both a staged release build and a
/// local drift rebuild stop the spinner, preserve the crash notice on the
/// status line, and allow the update to be retried cleanly.
#[test]
fn crashed_staged_build_and_drift_rebuild_stop_spinner_and_allow_retry() {
    let tmp = tempfile::tempdir().unwrap();

    // Crashed staged build.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.install_source = crate::update_check::InstallSource::SelfManaged;
    app.staged_install = Some(crate::update_check::StagedInstall::crashing("9.9.9"));
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(1),
        "the crashed build to end",
        || {
            app.poll_update_watch();
            app.staged_install.is_none()
        },
    );
    assert!(!app.any_update_in_progress(), "the spinner stopped");
    assert!(
        !app.status.contains("not installed"),
        "the status line is left to the crash notice: {}",
        app.status
    );
    let toast = app.update_toast.as_ref().expect("the popup is back");
    assert_eq!(
        toast.failed,
        Some(crate::update_check::CRASHED_REASON),
        "it says why"
    );
    app.run_command(crate::widgets::command_palette::Command::UpdateCroft);
    assert!(
        app.staged_install.is_some(),
        "the update starts again: {}",
        app.status
    );

    // Crashed drift rebuild.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.local_drift = Some(String::from("abc123"));
    app.self_install = Some(crate::update_watch::SelfInstall::crashing());
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(1),
        "the crashed rebuild to end",
        || {
            app.poll_update_watch();
            app.self_install.is_none()
        },
    );
    assert!(!app.any_update_in_progress(), "the spinner stopped");
    assert!(
        !app.status.contains("rebuild failed"),
        "the status line is left to the crash notice: {}",
        app.status
    );
    app.run_command(crate::widgets::command_palette::Command::UpdateCroft);
    assert!(
        app.self_install.is_some(),
        "the rebuild starts again: {}",
        app.status
    );
}

/// #333: the three update producers share one event type; a drift
/// rebuild's Failed must not be charged to the staged release build, and a
/// drift Ready must not hand Relaunch a staged binary that was never built.
#[test]
fn update_events_are_charged_to_their_own_producer() {
    let _guard = relay_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let home = tempfile::tempdir().unwrap();
    with_relay_home(home.path(), || {
        update_events_are_charged_to_their_own_producer_body();
    });
}

fn update_events_are_charged_to_their_own_producer_body() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let staged = tmp.path().join("never-built");
    app.staged_install = Some(crate::update_check::StagedInstall::preloaded(
        &[],
        staged.clone(),
        "9.9.9",
    ));
    app.self_install = Some(crate::update_watch::SelfInstall::preloaded(&[
        crate::update_watch::UpdateEvent::Failed,
    ]));
    assert!(app.poll_update_watch());
    assert!(
        app.staged_install.is_some(),
        "the drift rebuild's failure leaves the staged build running"
    );
    assert!(
        app.self_install.is_none(),
        "the drift rebuild is the one that ended"
    );
    assert!(
        app.status.contains("rebuild failed") && !app.status.contains("9.9.9"),
        "the failure names the rebuild, not the release: {}",
        app.status
    );

    app.self_install = Some(crate::update_watch::SelfInstall::preloaded(&[
        crate::update_watch::UpdateEvent::Ready,
    ]));
    assert!(app.poll_update_watch());
    assert_eq!(
        app.update_status,
        UpdateStatus::Ready,
        "the updater is armed for the rebuild"
    );
    assert_eq!(
        app.staged_update_binary(),
        None,
        "Relaunch must not swap in a staged binary that never landed"
    );
    assert!(
        !app.update_toast.as_ref().is_some_and(|t| t.ready),
        "the popup does not claim the release is ready"
    );

    // And the updater stays out of the rebuild path while the staged build
    // holds cargo's lock (#245's latch, extended).
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.local_drift = Some(String::from("abc123"));
    assert!(app.update_armed(), "a drift hint arms the updater");
    app.staged_install = Some(crate::update_check::StagedInstall::preloaded(
        &[],
        staged,
        "9.9.9",
    ));
    assert!(!app.update_armed(), "not while a staged build runs");

    // A staged build that LANDED keeps its Relaunch through an unrelated
    // rebuild, whatever that rebuild does: the staged channel delivers one
    // Ready only, so the two lifecycles must never write each other's cell.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let landed = tmp.path().join("landed");
    std::fs::write(&landed, b"bin").unwrap();
    app.staged_install = Some(crate::update_check::StagedInstall::preloaded(
        &[
            crate::update_watch::UpdateEvent::InProgress,
            crate::update_watch::UpdateEvent::Ready,
        ],
        landed.clone(),
        "9.9.9",
    ));
    assert!(app.poll_update_watch());
    assert_eq!(
        app.staged_update_binary().as_deref(),
        Some(landed.as_path())
    );
    // The real sequence a drift rebuild emits: InProgress first, then its
    // outcome. The staged binary stays swappable throughout.
    app.self_install = Some(crate::update_watch::SelfInstall::preloaded(&[
        crate::update_watch::UpdateEvent::InProgress,
    ]));
    assert!(app.poll_update_watch());
    assert_eq!(
        app.staged_update_binary().as_deref(),
        Some(landed.as_path())
    );
    assert!(
        app.update_armed(),
        "the updater still relaunches mid-rebuild"
    );
    app.self_install = Some(crate::update_watch::SelfInstall::preloaded(&[
        crate::update_watch::UpdateEvent::Failed,
    ]));
    assert!(app.poll_update_watch());
    assert_eq!(
        app.staged_update_binary().as_deref(),
        Some(landed.as_path())
    );
    assert!(app.update_armed(), "and after the rebuild fails");
    assert!(app.status.contains("rebuild failed"), "{}", app.status);
    let backend = ratatui::backend::TestBackend::new(140, 50);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let relaunch = app
        .update_toast
        .as_ref()
        .expect("the ready toast")
        .buttons
        .iter()
        .find(|(_, a)| matches!(a, super::UpdateToastAction::Relaunch))
        .map(|(r, _)| *r)
        .expect("a Relaunch button");
    left_click(&mut app, relaunch.x, relaunch.y);
    assert!(app.pending_reexec && app.quit, "Relaunch still fires");

    // The symmetric case: a drift rebuild that landed survives a staged
    // build failing.
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.self_install = Some(crate::update_watch::SelfInstall::preloaded(&[
        crate::update_watch::UpdateEvent::InProgress,
        crate::update_watch::UpdateEvent::Ready,
    ]));
    assert!(app.poll_update_watch());
    app.staged_install = Some(crate::update_check::StagedInstall::preloaded(
        &[
            crate::update_watch::UpdateEvent::InProgress,
            crate::update_watch::UpdateEvent::Failed,
        ],
        tmp.path().join("nope"),
        "9.9.9",
    ));
    assert!(app.poll_update_watch());
    assert_eq!(
        app.update_status,
        UpdateStatus::Ready,
        "the rebuild's relaunch is alive"
    );
    assert!(app.update_armed());
    assert_eq!(app.staged_update_binary(), None);

    // Relaunch on the popup fires only for the STAGED readiness: with a
    // drift Ready and no staged one, the click does nothing.
    app.update_toast = Some(super::UpdateToast {
        ready: true,
        ..super::UpdateToast::offer("9.9.9".into())
    });
    term.draw(|f| app.render(f)).unwrap();
    let relaunch = app
        .update_toast
        .as_ref()
        .unwrap()
        .buttons
        .iter()
        .find(|(_, a)| matches!(a, super::UpdateToastAction::Relaunch))
        .map(|(r, _)| *r)
        .expect("a Relaunch button");
    left_click(&mut app, relaunch.x, relaunch.y);
    assert!(
        !app.pending_reexec,
        "no staged binary: Relaunch does not re-exec a rebuild"
    );
}

/// #333 / #1958: the update card stacks above the port toast without overlap,
/// holds back inline activity-bar icons it covers and restores them on fold,
/// and clears prior icon positions once when nothing remains to send.
#[test]
fn update_card_stacks_above_port_toast_and_manages_activity_icon_overlays() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.overlays.activity.set_images(dummy_activity_images());
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let sent = |app: &App| -> Vec<(u16, u16)> {
        app.pending_activity_image_overlays()
            .iter()
            .map(|(cell, _)| *cell)
            .collect()
    };
    let gear = app.sidebar_areas.activity_icons[ActivityIcon::Settings];
    let heart = app.sidebar_areas.activity_icons[ActivityIcon::Sponsor];
    assert!(sent(&app).contains(&(gear.x, gear.y)), "precondition");
    app.overlays.activity.mark_emitted();
    term.draw(|f| app.render(f)).unwrap();
    assert!(!app.overlays.activity.dirty(), "precondition: still frame");

    // #1958: opening the card suppresses covered icons and restores them on fold.
    app.update_toast = Some(super::UpdateToast::offer("9.9.9".into()));
    term.draw(|f| app.render(f)).unwrap();
    let card = app.update_card_rect.expect("the card is painted");
    assert!(card.intersects(gear), "{card:?} over {gear:?}");
    assert!(app.overlays.activity.dirty(), "the card opening re-sends");
    let during = sent(&app);
    for icon in [gear, heart] {
        assert!(
            !during.contains(&(icon.x, icon.y)),
            "{icon:?} under {card:?}"
        );
    }
    assert!(
        during.len() > 2,
        "uncovered icons are still sent: {during:?}"
    );

    app.overlays.activity.mark_emitted();
    app.update_toast.as_mut().unwrap().open = false;
    term.draw(|f| app.render(f)).unwrap();
    assert_eq!(app.update_card_rect, None);
    assert!(app.overlays.activity.dirty(), "the card folding re-sends");
    let after = sent(&app);
    for icon in [gear, heart] {
        assert!(after.contains(&(icon.x, icon.y)), "{icon:?} back");
    }

    // #333: both corner popups stack vertically without overlapping.
    app.update_toast.as_mut().unwrap().open = true;
    app.show_port_toast(3000, Some("node".into()));
    let mut narrow = ratatui::Terminal::new(ratatui::backend::TestBackend::new(60, 40)).unwrap();
    narrow.draw(|f| app.render(f)).unwrap();
    let update_row = app.update_toast.as_ref().unwrap().buttons[0].0.y;
    let port_row = app.port_toast.as_ref().unwrap().buttons[0].0.y;
    assert!(
        update_row + 4 <= port_row,
        "the update popup sits a full box above the port toast: {update_row} vs {port_row}"
    );

    // #1958: flushing an empty overlay list clears previously drawn icons once.
    let mut fresh = App::new(tmp.path().to_path_buf()).unwrap();
    fresh.overlays.activity.set_images(dummy_activity_images());
    assert!(fresh.pending_activity_image_overlays().is_empty());
    fresh
        .overlays
        .activity
        .store_positions(vec![(1, 30), (1, 32)]);
    fresh.overlays.activity.mark_dirty();
    fresh.flush_activity_image_overlays(&[]);
    assert!(fresh.overlays.activity.consume_clear(), "the old icons go");
    assert!(fresh.overlays.activity.last_positions().is_empty());
    fresh.flush_activity_image_overlays(&[]);
    assert!(!fresh.overlays.activity.consume_clear(), "and only once");
}

/// Remote compile-fallback confirmation (#950): proceeds only on explicit
/// `y`/`yes`, declines and tears down on anything else (pointing at
/// `setup-cross`), tolerates an absent dialog without panicking, and holds a
/// `y` answer while the window is too short to display the side-effect notes.
#[test]
fn install_fallback_confirmation_yes_decline_height_guard_and_missing_dialog() {
    use crate::widgets::connect_dialog::{ConnectDialog, DialogPhase};
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    // Explicit yes replies advance to Installing.
    for reply in ["y", "Y", "yes", "YES", "  yes  "] {
        app.connect_dialog = Some(ConnectDialog::new("gitcgr".to_string()));
        app.answer_install_fallback(reply);
        let dialog = app
            .connect_dialog
            .as_ref()
            .unwrap_or_else(|| panic!("{reply:?} accepts the slow compile"));
        assert_eq!(
            dialog.phase,
            DialogPhase::Installing,
            "{reply:?} should hand over to the installing phase"
        );
    }

    // Anything else (including empty Enter) declines and tears down state.
    for reply in ["", "   ", "n", "no", "yep", "later"] {
        app.connect_dialog = Some(ConnectDialog::new("gitcgr".to_string()));
        app.pending_remote_launch_host = Some("gitcgr".to_string());
        app.answer_install_fallback(reply);
        assert!(app.connect_dialog.is_none(), "{reply:?} closes the dialog");
        assert!(
            app.pending_remote_launch_host.is_none(),
            "{reply:?} clears pending launch"
        );
        assert!(
            app.status.contains("setup-cross"),
            "decline must point at fast-path fix, got {:?}",
            app.status
        );
    }

    // Absent dialog must not panic on either arm.
    app.connect_dialog = None;
    app.answer_install_fallback("y");
    assert!(app.connect_dialog.is_none());
    app.answer_install_fallback("");
    assert!(app.connect_dialog.is_none());

    // #950 review: a yes is held until the notes fit on screen.
    let mut dialog = ConnectDialog::new("devbox".to_string());
    dialog.set_fallback_prompt(
        "no cross toolchain",
        &crate::remote::REMOTE_COMPILE_SIDE_EFFECTS,
    );
    app.connect_dialog = Some(dialog);
    let render = |app: &mut App, h: u16| {
        let area = Rect::new(0, 0, 80, h);
        let mut buf = ratatui::buffer::Buffer::empty(area);
        ratatui::widgets::Widget::render(app.connect_dialog.as_mut().unwrap(), area, &mut buf);
    };
    let answer_y = |app: &mut App| {
        app.handle_connect_dialog_key(key(KeyCode::Char('y'), KeyModifiers::NONE));
        app.handle_connect_dialog_key(key(KeyCode::Enter, KeyModifiers::NONE));
    };
    render(&mut app, 12);
    answer_y(&mut app);
    let dialog = app.connect_dialog.as_ref().expect("still asking");
    assert_eq!(dialog.phase, DialogPhase::AwaitingFallbackConfirmation);
    assert!(
        dialog
            .error
            .as_deref()
            .is_some_and(|e| e.contains("taller"))
    );
    render(&mut app, 30);
    answer_y(&mut app);
    assert_eq!(
        app.connect_dialog.as_ref().unwrap().phase,
        DialogPhase::Installing
    );
}

/// #242 / #243 / #865: a drift probe against a git repo arms the rebuild hint,
/// the updater stays latched while an install is spawned or in progress, a
/// failed rebuild logs the PID log path and keeps the drift hint armed for
/// retry, and a landed update re-arms the updater for re-exec.
#[test]
fn drift_probe_arms_updater_respects_busy_latch_and_rearms_after_failure() {
    let repo = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| git_ok(repo.path(), args);
    git_init(repo.path());
    git(&["commit", "-q", "--allow-empty", "-m", "one"]);
    let head = git(&["rev-parse", "--short", "HEAD"]);

    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    assert!(!app.update_armed(), "idle app has nothing armed");

    app.drift_probe = Some(crate::update_watch::DriftProbe::start(
        repo.path().to_string_lossy().into_owned(),
        String::from("0000000"),
    ));
    let mut armed = false;
    for _ in 0..50 {
        if app.poll_drift_probe() {
            armed = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(armed, "the probe's verdict must arrive and report drift");
    assert!(app.drift_probe.is_none(), "the probe answers exactly once");
    assert_eq!(app.local_drift.as_deref(), Some(head.as_str()));
    assert!(
        app.status.contains(super::UPDATE_CROFT_CHORD),
        "the status must say how to act on the drift: {:?}",
        app.status
    );
    assert!(app.update_armed(), "an armed drift hint offers a rebuild");

    // Busy latches prevent double-spawning while an install is running.
    app.self_install = Some(crate::update_watch::SelfInstall::preloaded(&[]));
    assert!(
        !app.update_armed(),
        "a spawned install latches the updater before InProgress is drained"
    );
    app.self_install = None;
    app.update_status = UpdateStatus::InProgress;
    assert!(!app.update_armed(), "a running rebuild must not re-trigger");

    // #243: a failed rebuild names this process's log and keeps the drift hint armed.
    app.update_status = UpdateStatus::Idle;
    app.self_install = Some(crate::update_watch::SelfInstall::preloaded(&[
        crate::update_watch::UpdateEvent::InProgress,
        crate::update_watch::UpdateEvent::Failed,
    ]));
    assert!(app.poll_update_watch());
    assert_eq!(app.update_status, UpdateStatus::Idle);
    assert!(
        app.status
            .contains(&format!("self-install-{}.log", std::process::id())),
        "a failure must say where THIS process's build log is: {:?}",
        app.status
    );
    assert!(
        app.update_armed(),
        "the drift hint must survive a failed rebuild so the updater retries"
    );

    app.local_drift = None;
    app.update_status = UpdateStatus::Ready;
    assert!(app.update_armed(), "a landed update offers the re-exec");
}

/// #375: a binary under `target/` defaults to `SelfManaged`, while a Homebrew
/// install replaces Update with a copyable `brew upgrade croft` command and
/// refuses direct self-update staging.
#[test]
fn homebrew_vs_self_managed_install_source_update_offer() {
    let _guard = relay_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let home = tempfile::tempdir().unwrap();
    with_relay_home(home.path(), || {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = App::new(tmp.path().to_path_buf()).unwrap();
        assert_eq!(
            app.install_source,
            crate::update_check::InstallSource::SelfManaged,
            "a test binary under target/ is not Homebrew-owned"
        );

        app.install_source = crate::update_check::InstallSource::Homebrew;
        app.update_check = Some(crate::update_check::UpdateCheck::preloaded(Some(
            "9.9.9".into(),
        )));
        assert!(app.poll_update_watch());
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(140, 50)).unwrap();
        term.draw(|f| app.render(f)).unwrap();
        assert_eq!(
            toast_button(&app, super::UpdateToastAction::Update),
            None,
            "no Update button on a Homebrew install"
        );
        assert!(
            toast_button(&app, super::UpdateToastAction::Later).is_some(),
            "Later still dismisses the offer"
        );
        assert!(
            screen_text(&term).contains("brew upgrade croft"),
            "the popup names the command to run"
        );
        let copy = toast_button(&app, super::UpdateToastAction::CopyCommand)
            .expect("its primary action copies the command");
        left_click(&mut app, copy.x, copy.y);
        assert_eq!(app.status, "Copied `brew upgrade croft` to clipboard");

        // Even a direct request cannot stage a build over the Cellar.
        app.start_staged_update("9.9.9".into());
        assert!(app.staged_install.is_none(), "nothing staged");
        assert!(app.status.contains("brew upgrade croft"), "{}", app.status);
    });
}

/// #1588: an update relaunch, unlike hot exit, carries the merge editor's
/// unsaved Result to the new process: it exits at once, and the Result
/// exists nowhere else.
#[test]
fn an_update_relaunch_keeps_a_dirty_merge_result() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, file) = app_with_merge_editor_open(tmp.path());
    let disk = std::fs::read_to_string(&file).unwrap();
    let result = app.editor.lines.clone();
    assert_eq!(result, vec!["top", "mine", "bottom"]);
    app.arm_reexec();
    assert!(app.pending_reexec, "the relaunch is armed");
    let state = app.capture_session_state();
    let tab = state
        .tabs
        .iter()
        .find(|t| t.path.as_deref() == Some(file.as_path()))
        .expect("the tab is handed over");
    assert!(tab.dirty);
    assert_eq!(tab.unsaved_text.as_deref(), Some("top\nmine\nbottom"));

    let mut next = App::new(tmp.path().to_path_buf()).unwrap();
    next.apply_session_state(&state);
    let ed = next
        .editor
        .editors
        .iter()
        .find(|e| e.path.as_deref() == Some(file.as_path()))
        .expect("the file is reopened");
    assert!(ed.dirty);
    assert_eq!(ed.lines, result);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), disk);
}

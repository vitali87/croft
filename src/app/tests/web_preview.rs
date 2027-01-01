//! End-to-end input and lifecycle tests against a recording TGK stand-in.
use super::*;
use crate::widgets::ports::PortOrigin;
use serde_json::Value;

fn preview_app(tmp: &Path, script: &str) -> App {
    crate::proc::stand_in_script(tmp, "tg", script);
    let mut app = App::new(tmp.into()).unwrap();
    app.inline_protocol = crate::iterm2_inline::InlineImageProtocol::Kitty;
    app.cell_pixel = Some((10, 20));
    app.ports.upsert(5173, None, None, PortOrigin::Local);
    app.preview_selected_port();
    draw(&mut app, 150, 45);
    app
}

/// Tests that run a setup check take turns: its report goes to an OUTPUT
/// channel that the whole process shares, and each check clears it first.
fn setup_check_turn() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

const RECORD: &str = r#"
    log="$(dirname "$0")/requests"
    while IFS= read -r request; do
        printf '%s\n' "$request" >> "$log"
        case "$request" in
            *'"op":"credit"'*)
                echo '{"event":"frame","frame":1,"view":"preview","png":"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="}' ;;
        esac
    done
    touch "$log.closed"
"#;

fn ready(tmp: &Path) -> App {
    let mut app = preview_app(tmp, RECORD);
    crate::test_budget::await_spawned(Duration::from_secs(2), "the preview frame", || {
        app.poll_web_preview()
    });
    draw(&mut app, 150, 45);
    assert!(app.editor_image_payload(1).is_some());
    app
}

fn requests(tmp: &Path) -> Vec<Value> {
    std::fs::read_to_string(tmp.join("requests"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

fn closed(app: &mut App, tmp: &Path) {
    app.poll_web_preview();
    assert!(
        app.web_previews.is_empty(),
        "closing must disconnect the view"
    );
    crate::test_budget::await_spawned(Duration::from_secs(2), "TGK EOF", || {
        tmp.join("requests.closed").exists()
    });
}

#[test]
fn close_shortcut_is_owned_by_the_tab_and_never_sent_to_the_page() {
    for modifier in [KeyModifiers::CONTROL, KeyModifiers::SUPER] {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = ready(tmp.path());
        app.handle_key(key(KeyCode::Char('w'), modifier)).unwrap();
        closed(&mut app, tmp.path());
        assert_eq!(app.editor_layout.leaf_count(), 1);
        assert!(!requests(tmp.path()).iter().any(|r| r["key"] == "w"));
    }
}

#[test]
fn divider_drag_finishes_over_the_preview_without_clicking_it() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = ready(tmp.path());
    let seam = app.editor_seams[0].pos;
    let row = app.editor_image_payload(1).unwrap().1.cell_y + 2;
    left_click(&mut app, seam, row);
    assert!(app.gesture.is_some());
    app.handle_mouse(mouse(
        MouseEventKind::Drag(MouseButton::Left),
        seam + 8,
        row,
    ));
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), seam + 8, row));
    assert!(app.gesture.is_none(), "divider release was lost");
    draw(&mut app, 150, 45);
    assert!(app.editor_seams[0].pos > seam);
    app.editor.close_active();
    closed(&mut app, tmp.path());
    assert!(!requests(tmp.path()).iter().any(|r| r["op"] == "pointer"));
}

#[test]
fn page_drag_released_outside_the_preview_stays_with_the_page() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = ready(tmp.path());
    let frame = app.editor_image_payload(1).unwrap().1;
    let (x, y) = (frame.cell_x + 3, frame.cell_y + 2);
    left_click(&mut app, x, y);
    app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 0, y));
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), 0, y));
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), x, y));
    app.editor.close_active();
    closed(&mut app, tmp.path());
    let pointer: Vec<_> = requests(tmp.path())
        .into_iter()
        .filter(|r| r["op"] == "pointer")
        .collect();
    assert_eq!(pointer.len(), 3, "{pointer:?}");
    assert_eq!(pointer[1]["kind"], "move");
    assert_eq!(pointer[2]["kind"], "release");
    assert_eq!(pointer[2]["x"], 0.5);
}

#[test]
fn a_popup_or_new_press_ends_the_page_press_without_stealing_a_source_drag() {
    for popup in [true, false] {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = ready(tmp.path());
        let frame = app.editor_image_payload(1).unwrap().1;
        let (x, y) = (frame.cell_x + 3, frame.cell_y + 2);
        left_click(&mut app, x, y);
        if popup {
            app.browser_address(Some(app.editor.tab_id));
            draw(&mut app, 150, 45);
            assert!(app.input_prompt.is_some());
            app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), x, y));
            assert!(app.input_prompt.is_some());
            app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
                .unwrap();
        }
        // A terminal can also drop the release entirely. Either way, the
        // next gesture belongs to the source pane, including across the seam.
        let source = app.editor_seams[0].pos - 5;
        left_click(&mut app, source, y);
        app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), x, y));
        app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), x, y));
        app.web_previews.clear();
        crate::test_budget::await_spawned(Duration::from_secs(2), "TGK EOF", || {
            tmp.path().join("requests.closed").exists()
        });
        let events: Vec<_> = requests(tmp.path())
            .into_iter()
            .filter(|m| m["op"] == "pointer")
            .map(|m| m["kind"].clone())
            .collect();
        assert_eq!(events, ["press", "release"], "popup = {popup}");
    }
}

#[test]
fn closing_a_stalled_renderer_interrupts_a_blocked_paste() {
    let tmp = tempfile::tempdir().unwrap();
    let started = tmp.path().join("started");
    let mut app = preview_app(
        tmp.path(),
        r#"
        while IFS= read -r request; do
            case "$request" in *'"op":"credit"'*) break ;; esac
        done
        dd bs=1 count=1 >/dev/null 2>&1
        echo "$$" > "$(dirname "$0")/started"
        exec sleep 12
    "#,
    );
    app.web_preview_paste(&"a".repeat(1024 * 1024));
    crate::test_budget::await_spawned(
        Duration::from_secs(2),
        "TGK began reading the paste",
        || std::fs::read_to_string(&started).is_ok_and(|s| !s.trim().is_empty()),
    );
    let pid: i32 = std::fs::read_to_string(started)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    app.editor.close_active();
    app.poll_web_preview();
    assert!(app.web_previews.is_empty());
    crate::test_budget::await_spawned(
        Duration::from_secs(2),
        "stalled renderer to be reaped",
        || {
            // SAFETY: signal zero only checks whether our child process exists.
            unsafe { libc::kill(pid, 0) == -1 }
        },
    );
}

#[test]
fn ssh_preview_uses_the_session_host_and_never_the_forwarded_port() {
    for ipv6 in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        crate::proc::stand_in_script(tmp.path(), "tg", RECORD);
        let mut app = App::new(tmp.path().into()).unwrap();
        app.inline_protocol = crate::iterm2_inline::InlineImageProtocol::Kitty;
        app.cell_pixel = Some((10, 20));
        app.session.is_remote = true;
        if !ipv6 {
            app.ports.upsert(
                5173,
                Some("https://localhost:5173/docs".into()),
                None,
                app.port_origin(),
            );
        }
        app.ports
            .record_forwarded(5173, ipv6, 63111, app.port_origin());
        app.set_bottom_panel_tab(BottomPanelTab::Ports);
        app.handle_key(key(KeyCode::Char('p'), KeyModifiers::NONE))
            .unwrap();
        assert!(app.web_preview_focused(), "{}", app.status);
        draw(&mut app, 150, 45);
        crate::test_budget::await_spawned(Duration::from_secs(2), "the SSH preview", || {
            app.poll_web_preview()
        });
        app.editor.close_active();
        closed(&mut app, tmp.path());
        let log = requests(tmp.path());
        let open = log.iter().find(|r| r["op"] == "open").unwrap();
        assert_eq!(
            open["spec"]["url"],
            if ipv6 {
                "http://[::1]:5173/"
            } else {
                "https://localhost:5173/docs"
            }
        );
        assert_eq!(app.ports.forwarded_local_port_for(5173, ipv6), Some(63111));
    }
}

#[test]
fn ssh_toast_previews_its_own_port_and_refuses_a_local_row() {
    let tmp = tempfile::tempdir().unwrap();
    crate::proc::stand_in_script(tmp.path(), "tg", RECORD);
    let mut app = App::new(tmp.path().into()).unwrap();
    app.inline_protocol = crate::iterm2_inline::InlineImageProtocol::Kitty;
    app.cell_pixel = Some((10, 20));
    app.session.is_remote = true;
    app.ports.upsert(3000, None, None, PortOrigin::Local);
    app.preview_selected_port();
    assert!(app.web_previews.is_empty());
    app.ports.upsert(5173, None, None, app.port_origin());
    app.show_port_toast(5173, None);
    draw(&mut app, 150, 45);
    let button = app
        .port_toast
        .as_ref()
        .unwrap()
        .buttons
        .iter()
        .find_map(|&(area, action)| (action == super::PortToastAction::Preview).then_some(area))
        .expect("preview button in an SSH window");
    left_click(&mut app, button.x + 1, button.y);
    assert!(app.web_preview_focused());
    assert!(draw_screen(&mut app, 150, 45).contains("127.0.0.1:5173"));
    assert_eq!(app.ports.forwarded_count(), 0);
}

#[test]
fn shift_p_keeps_each_page_alive_and_returns_to_its_own_tab() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = ready(tmp.path());
    let first = app.editor.tab_id;
    app.ports.upsert(8123, None, None, PortOrigin::Local);
    app.ports.select_index(1);
    app.set_bottom_panel_tab(BottomPanelTab::Ports);
    app.handle_key(key(KeyCode::Char('P'), KeyModifiers::SHIFT))
        .unwrap();
    assert!(app.web_preview_focused(), "Shift+P opens a second tab");
    assert_ne!(app.editor.tab_id, first);
    assert!(draw_screen(&mut app, 150, 45).contains("127.0.0.1:8123"));
    crate::test_budget::await_spawned(Duration::from_secs(2), "both browser views", || {
        app.poll_web_preview();
        requests(tmp.path())
            .iter()
            .any(|r| r["activity"] == "hidden")
            && app
                .editor
                .image
                .as_ref()
                .is_some_and(|i| !i.bytes.is_empty())
    });
    assert!(!tmp.path().join("requests.closed").exists());
    app.handle_key(key(KeyCode::Char('w'), KeyModifiers::CONTROL))
        .unwrap();
    app.poll_web_preview();
    assert_eq!(app.editor.tab_id, first);
    assert!(app.web_preview_focused());
    assert!(draw_screen(&mut app, 150, 45).contains("127.0.0.1:5173"));
    assert_eq!(app.editor_layout.leaf_count(), 2);
}

#[test]
fn browser_location_accepts_only_explicit_web_addresses_and_retains_history() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = ready(tmp.path());
    for bad in [
        "file:///etc/hosts",
        "javascript:alert(1)",
        "https://user:pw@example.com/",
        "data:text/html,hello",
    ] {
        app.handle_key(key(KeyCode::Char('l'), KeyModifiers::CONTROL))
            .unwrap();
        assert!(app.input_prompt.is_some(), "address field");
        app.handle_paste(bad);
        app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
            .unwrap();
        assert!(app.input_prompt.is_none());
        assert!(app.status.contains("HTTP"), "{}", app.status);
    }
    let keys = [
        (KeyCode::F(6), KeyModifiers::NONE),
        (KeyCode::Enter, KeyModifiers::NONE),
        (KeyCode::Left, KeyModifiers::ALT),
        (KeyCode::Right, KeyModifiers::ALT),
        (KeyCode::Char('='), KeyModifiers::CONTROL),
        (KeyCode::Char('0'), KeyModifiers::CONTROL),
        (KeyCode::Char('-'), KeyModifiers::CONTROL),
    ];
    for (code, mods) in keys {
        app.handle_key(key(code, mods)).unwrap();
        if code == KeyCode::F(6) {
            assert!(
                app.input_prompt
                    .as_ref()
                    .is_some_and(|p| p.selected && p.value.contains("5173"))
            );
            app.handle_paste("https://example.org/docs?q=private");
        }
    }
    assert!(!draw_screen(&mut app, 150, 45).contains("q=private"));
    app.editor.close_active();
    closed(&mut app, tmp.path());
    let log = requests(tmp.path());
    let select = |op: &str, field: &str| {
        log.iter()
            .filter(|r| r["op"] == op)
            .map(|r| r[field].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        select("navigate", "url"),
        [serde_json::json!("https://example.org/docs?q=private")]
    );
    assert_eq!(
        select("history", "delta"),
        [serde_json::json!(-1), serde_json::json!(1)]
    );
    assert_eq!(
        select("zoom", "level"),
        [
            serde_json::json!(1.1),
            serde_json::json!(1.0),
            serde_json::json!(0.9)
        ]
    );
    assert!(!log.iter().any(|r| r["op"] == "text" || r["op"] == "key"));
}

#[test]
fn browser_toolbar_picks_the_page_location_and_can_stop_a_load() {
    let tmp = tempfile::tempdir().unwrap();
    let script = RECORD.replace("echo '{\"event\":\"frame", r#"echo '{"event":"page","url":"https://example.org/new?q=secret","loading":true,"back":true,"forward":false}'
                echo '{"event":"frame"#);
    let mut app = preview_app(tmp.path(), &script);
    crate::test_budget::await_spawned(Duration::from_secs(2), "page state", || {
        app.poll_web_preview();
        app.editor
            .image
            .as_ref()
            .is_some_and(|i| !i.bytes.is_empty())
    });
    let screen = draw_screen(&mut app, 150, 45);
    assert!(screen.contains("example.org/new") && !screen.contains("secret"));
    let frame = app.editor_image_payload(1).unwrap().1;
    let (x, y) = (frame.cell_x, frame.cell_y - 1);
    left_click(&mut app, x + 8, y);
    left_click(&mut app, x + 17, y);
    let prompt = app.input_prompt.as_ref().expect("editable address");
    assert_eq!(prompt.value, "https://example.org/new?q=secret");
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    app.editor.close_active();
    closed(&mut app, tmp.path());
    assert!(requests(tmp.path()).iter().any(|r| r["op"] == "stop"));
}

#[test]
fn browser_palette_requires_an_explicit_url_and_does_not_launch_on_cancel() {
    use crate::widgets::command_palette::Command;
    let tmp = tempfile::tempdir().unwrap();
    crate::proc::stand_in_script(tmp.path(), "tg", RECORD);
    let mut app = App::new(tmp.path().into()).unwrap();
    app.cell_pixel = Some((10, 20));
    app.inline_protocol = crate::iterm2_inline::InlineImageProtocol::Kitty;
    let cmd = Command::from_id("browser_open").expect("browser palette command");
    app.run_command(cmd);
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(!app.editor_layout.is_split());
    app.run_command(cmd);
    app.handle_paste("https://example.org/docs");
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(app.web_preview_focused(), "{}", app.status);
    assert!(draw_screen(&mut app, 150, 45).contains("https://example.org"));
}

fn with_event(tmp: &Path, event: Value) -> App {
    let script = RECORD.replace(
        "echo '{\"event\":\"frame",
        &format!("echo '{event}'\n                echo '{{\"event\":\"frame"),
    );
    let mut app = preview_app(tmp, &script);
    crate::test_budget::await_spawned(Duration::from_secs(2), "frame after the event", || {
        app.poll_web_preview();
        app.editor
            .image
            .as_ref()
            .is_some_and(|i| !i.bytes.is_empty())
    });
    draw(&mut app, 150, 45);
    app
}

#[test]
fn page_dialog_responds_once_and_never_looks_like_a_croft_request() {
    for accept in [true, false] {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = with_event(
            tmp.path(),
            serde_json::json!({"event":"dialog", "kind":"prompt","message":"Search","default":"old"}),
        );
        let prompt = app.input_prompt.as_ref().expect("page prompt");
        assert!(prompt.title.contains("127.0.0.1:5173") && prompt.title.contains("Page"));
        assert!(app.screencast_hides_typing());
        app.handle_paste("  café  ");
        app.handle_key(key(
            if accept { KeyCode::Enter } else { KeyCode::Esc },
            KeyModifiers::NONE,
        ))
        .unwrap();
        assert!(app.input_prompt.is_none());
        app.editor.close_active();
        closed(&mut app, tmp.path());
        let answers: Vec<_> = requests(tmp.path())
            .into_iter()
            .filter(|r| r["op"] == "dialog")
            .collect();
        assert_eq!(answers.len(), 1);
        assert_eq!(answers[0]["accept"], accept);
        if accept {
            assert_eq!(answers[0]["text"], "  café  ");
        } else {
            assert!(answers[0]["text"].is_null());
        }
    }
}

#[test]
fn replacing_a_page_question_cancels_it_once_without_cancelling_the_new_picker() {
    use crate::widgets::input_prompt::{InputPrompt, InputPurpose};
    use crate::widgets::list_picker::{ListPicker, ListPurpose, ListRow};

    for dialog in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let event = if dialog {
            serde_json::json!({"event":"dialog","kind":"confirm","message":"Continue?"})
        } else {
            serde_json::json!({"event":"menu","items":[{"label":"Yes","id":11,"enabled":true}]})
        };
        let mut app = with_event(tmp.path(), event);
        if dialog {
            assert!(matches!(
                app.input_prompt.as_ref().unwrap().purpose,
                InputPurpose::WebDialog { .. }
            ));
            app.open_input_prompt(InputPrompt::new(
                InputPurpose::BrowserAddress { tab_id: None },
                "Address",
                "",
            ));
            assert_eq!(app.input_prompt.as_ref().unwrap().title, "Address");
            app.close_input_prompt();
        } else {
            assert!(matches!(
                app.list_picker.as_ref().unwrap().purpose,
                ListPurpose::WebMenu { .. }
            ));
            app.open_list_picker(
                ListPicker::new(ListPurpose::OpenRecent, "Recent", vec![]),
                "Nothing",
            );
            assert!(matches!(
                app.list_picker.as_ref().unwrap().purpose,
                ListPurpose::WebMenu { .. }
            ));
            app.open_list_picker(
                ListPicker::new(
                    ListPurpose::OpenRecent,
                    "Recent",
                    vec![ListRow {
                        id: "0".into(),
                        label: "Example".into(),
                    }],
                ),
                "Nothing",
            );
            assert_eq!(app.list_picker.as_ref().unwrap().title, "Recent");
            app.dismiss_list_picker();
        }
        app.editor.close_active();
        closed(&mut app, tmp.path());
        let responses: Vec<_> = requests(tmp.path())
            .into_iter()
            .filter(|r| r["op"] == "menu" || r["op"] == "dialog")
            .collect();
        assert_eq!(responses.len(), 1, "dialog={dialog}");
        if dialog {
            assert_eq!(responses[0]["accept"], false);
        } else {
            assert!(responses[0]["item"].is_null());
        }
    }
}

#[test]
fn page_select_uses_enabled_ids_and_escape_cancels() {
    for accept in [true, false] {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = with_event(
            tmp.path(),
            serde_json::json!({"event":"menu","items":[
                {"label":"No","id":0,"enabled":false},{"label":"Yes","id":11,"enabled":true},
                {"label":"Again","id":32,"enabled":true,"selected":true}
            ]}),
        );
        assert_eq!(
            app.list_picker
                .as_ref()
                .expect("HTML select")
                .selected_row()
                .unwrap()
                .id,
            "32"
        );
        app.handle_key(key(KeyCode::Up, KeyModifiers::NONE))
            .unwrap();
        app.handle_key(key(KeyCode::Up, KeyModifiers::NONE))
            .unwrap();
        assert_ne!(
            app.list_picker.as_ref().unwrap().selected_row().unwrap().id,
            "0"
        );
        if accept {
            app.handle_key(key(KeyCode::Home, KeyModifiers::NONE))
                .unwrap();
        }
        app.handle_key(key(
            if accept { KeyCode::Enter } else { KeyCode::Esc },
            KeyModifiers::NONE,
        ))
        .unwrap();
        app.editor.close_active();
        closed(&mut app, tmp.path());
        let answers: Vec<_> = requests(tmp.path())
            .into_iter()
            .filter(|r| r["op"] == "menu")
            .collect();
        assert_eq!(answers.len(), 1);
        if accept {
            assert_eq!(answers[0]["item"], 11);
        } else {
            assert!(answers[0]["item"].is_null());
        }
    }
}

#[test]
fn browser_rejects_large_pastes_before_the_transport_queue() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = ready(tmp.path());
    app.handle_paste(&"b".repeat(1024 * 1024 + 1));
    assert!(app.status.contains("1 MiB"), "{}", app.status);
    app.editor.close_active();
    closed(&mut app, tmp.path());
    assert!(!requests(tmp.path()).iter().any(|r| r["op"] == "text"));
}

#[test]
fn only_an_explicit_copy_delivers_the_page_selection() {
    let _guard = relay_test_lock().lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let mut app = with_event(
        tmp.path(),
        serde_json::json!({"event":"selection","text":"selected words"}),
    );
    let sent = relay_copied(&mut app, |app| {
        app.handle_key(key(KeyCode::Char('c'), KeyModifiers::SUPER))
            .unwrap();
    });
    assert_eq!(sent.as_deref(), Some("selected words"));
    let second = tempfile::tempdir().unwrap();
    let mut second_app = with_event(
        second.path(),
        serde_json::json!({"event":"clipboard","text":"unexpected"}),
    );
    let untrusted = relay_copied(&mut second_app, |app| {
        app.handle_key(key(KeyCode::Char('c'), KeyModifiers::SUPER))
            .unwrap();
    });
    assert!(untrusted.is_none());
}

#[test]
fn browser_clipboard_paste_uses_the_text_channel() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = ready(tmp.path());
    app.clipboard_reader = || Some("two\nlines".into());
    app.handle_key(key(KeyCode::Char('v'), KeyModifiers::SUPER))
        .unwrap();
    app.editor.close_active();
    closed(&mut app, tmp.path());
    assert!(
        requests(tmp.path())
            .iter()
            .any(|r| r["op"] == "text" && r["text"] == "two\nlines")
    );
}

#[test]
fn developer_tools_run_only_the_builtin_inspector_in_the_focused_page() {
    use crate::widgets::command_palette::Command;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = ready(tmp.path());
    assert!(!requests(tmp.path()).iter().any(|r| r["op"] == "navigate"));
    app.handle_key(key(KeyCode::F(12), KeyModifiers::NONE))
        .unwrap();
    let inspector = Command::from_id("browser_inspect").expect("inspector command");
    app.run_command(inspector);
    app.editor.close_active();
    closed(&mut app, tmp.path());
    let ops: Vec<_> = requests(tmp.path())
        .into_iter()
        .filter(|r| r["op"] == "navigate")
        .collect();
    assert_eq!(ops.len(), 2);
    assert_eq!(ops[0], ops[1]);
    let url = ops[0]["url"].as_str().unwrap();
    assert!(
        url.starts_with("javascript:")
            && url.contains("getEntriesByType")
            && url.contains("getComputedStyle")
    );
    assert!(!url.contains("5173"));
}

fn preview_chord(app: &mut App, second: u8) {
    let leader = if cfg!(target_os = "macos") {
        KeyModifiers::SUPER
    } else {
        KeyModifiers::CONTROL
    };
    app.handle_key(key(KeyCode::Char('k'), leader)).unwrap();
    app.handle_key(key(KeyCode::F(second), KeyModifiers::NONE))
        .unwrap();
}

#[test]
fn browser_chords_open_address_console_and_snapshot_only_after_the_leader() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = ready(tmp.path());
    assert!(!app.handle_cmd_k_chord(key(KeyCode::F(6), KeyModifiers::ALT)));
    assert!(app.input_prompt.is_none());
    preview_chord(&mut app, 6);
    assert_eq!(
        app.input_prompt.as_ref().map(|p| p.title.as_str()),
        Some("Open address")
    );
    app.close_input_prompt();
    preview_chord(&mut app, 10);
    assert_eq!(
        app.input_prompt.as_ref().map(|p| p.value.as_str()),
        Some("page.png")
    );
    app.close_input_prompt();
    preview_chord(&mut app, 12);
    assert_eq!(app.bottom_panel_tab, BottomPanelTab::Output);
}

#[test]
fn preview_doctor_uses_plain_f2_only_after_the_leader() {
    let _turn = setup_check_turn();
    let tmp = tempfile::tempdir().unwrap();
    crate::proc::stand_in_script(tmp.path(), "tg", "cat >/dev/null");
    let mut app = App::new(tmp.path().to_owned()).unwrap();
    app.focus_pane(Pane::Editor);
    app.handle_key(key(KeyCode::F(2), KeyModifiers::NONE))
        .unwrap();
    assert!(app.preview_setup.is_none());
    for modified in [
        KeyModifiers::ALT,
        KeyModifiers::SHIFT,
        KeyModifiers::CONTROL,
    ] {
        assert!(!app.handle_cmd_k_chord(key(KeyCode::F(2), modified)));
    }
    assert!(app.preview_setup.is_none());
    preview_chord(&mut app, 2);
    assert!(app.preview_setup.is_some());
    assert_eq!(app.bottom_panel_tab, BottomPanelTab::Output);
    app.shutdown_web_previews();
}

#[test]
fn preview_doctor_reports_a_missing_display_without_opening_a_tab_or_trusting_renderer_text() {
    let _turn = setup_check_turn();
    use crate::widgets::command_palette::Command;
    let tmp = tempfile::tempdir().unwrap();
    crate::proc::stand_in_script(
        tmp.path(),
        "tg",
        r#"
        echo '{"event":"error","message":"private text from the renderer"}'
    "#,
    );
    let mut app = App::new(tmp.path().to_owned()).unwrap();
    let original = app.editor.tab_id;
    app.cell_pixel = None;
    let cmd = Command::from_id("preview_doctor").expect("Preview: Check Setup");
    app.run_command(cmd);
    assert_eq!(app.bottom_panel_tab, BottomPanelTab::Output);
    crate::test_budget::await_spawned(Duration::from_secs(3), "preview setup report", || {
        app.poll_web_preview();
        draw_screen(&mut app, 154, 52).contains("CROFT_TG")
    });
    let text = draw_screen(&mut app, 154, 52);
    assert!(
        text.contains("Preview Setup") && text.contains("Kitty"),
        "{text}"
    );
    assert!(!text.contains("private text from the renderer"));
    assert_eq!(app.editor.tab_id, original);
    assert!(app.web_previews.is_empty());
}

#[test]
fn console_view_shows_only_bounded_printable_messages_from_this_tab() {
    use crate::widgets::command_palette::Command;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = with_event(
        tmp.path(),
        serde_json::json!({"event":"console","level":"error","text":"task unavailable"}),
    );
    assert_eq!(app.bottom_panel_tab, BottomPanelTab::Terminal);
    let console = Command::from_id("browser_console").expect("browser console command");
    app.run_command(console);
    assert_eq!(app.bottom_panel_tab, BottomPanelTab::Output);
    let screen = draw_screen(&mut app, 150, 45);
    assert!(
        screen.contains("task unavailable") && screen.contains("Browser"),
        "{screen}"
    );
}

#[test]
fn saving_a_browser_snapshot_is_explicit_and_never_overwrites_a_file() {
    use crate::widgets::command_palette::Command;
    let tmp = tempfile::tempdir().unwrap();
    let script = RECORD.replace("case \"$request\" in",r#"case "$request" in
          *'"op":"snapshot"'*)
             id=$(printf '%s' "$request" | sed -E 's/.*"request":([0-9]+).*/\1/')
             echo '{"event":"snapshot","request":'"$id"',"png":"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="}' ;;"#);
    let mut app = preview_app(tmp.path(), &script);
    let cmd = Command::from_id("browser_snapshot").expect("snapshot command");
    let path = tmp.path().join("page.png");
    app.run_command(cmd);
    app.handle_paste(path.to_str().unwrap());
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    crate::test_budget::await_spawned(Duration::from_secs(2), "saved PNG", || {
        app.poll_web_preview();
        std::fs::read(&path).is_ok_and(|bytes| bytes.starts_with(b"\x89PNG"))
    });
    std::fs::write(&path, b"keep").unwrap();
    app.run_command(cmd);
    app.handle_paste(path.to_str().unwrap());
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    crate::test_budget::await_spawned(Duration::from_secs(2), "existing file refusal", || {
        app.poll_web_preview();
        app.status.contains("already exists")
    });
    assert_eq!(std::fs::read(&path).unwrap(), b"keep");
}

#[test]
fn a_nonfatal_poster_error_keeps_the_interactive_page() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = with_event(
        tmp.path(),
        serde_json::json!({"event":"error","fatal":false,"message":"poster write failed"}),
    );
    assert!(app.status.contains("poster write failed"), "{}", app.status);
    app.handle_key(key(KeyCode::Char('q'), KeyModifiers::NONE))
        .unwrap();
    app.editor.close_active();
    closed(&mut app, tmp.path());
    assert!(
        requests(tmp.path())
            .iter()
            .any(|r| r["op"] == "key" && r["key"] == "q")
    );
}

#[test]
fn paste_command_targets_the_live_page() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = ready(tmp.path());
    app.clipboard_reader = || Some("command text".into());
    app.run_command(crate::widgets::command_palette::Command::EditorPaste);
    app.editor.close_active();
    closed(&mut app, tmp.path());
    assert!(
        requests(tmp.path())
            .iter()
            .any(|r| r["op"] == "text" && r["text"] == "command text")
    );
}

#[test]
fn exit_cancels_preview_doctor_and_reaps_its_renderer_before_returning() {
    let _turn = setup_check_turn();
    let tmp = tempfile::tempdir().unwrap();
    crate::proc::stand_in_script(
        tmp.path(),
        "tg",
        r#"
        work=$(dirname "$0")
        printf '%s\n' "$3" > "$work/cache"
        cat > "$work/requests"
        touch "$work/closed"
    "#,
    );
    let mut app = App::new(tmp.path().to_owned()).unwrap();
    app.check_preview_setup();
    let requests = || std::fs::read_to_string(tmp.path().join("requests")).unwrap_or_default();
    crate::test_budget::await_spawned(Duration::from_secs(3), "first setup sample", || {
        requests().contains("\"html\"")
    });
    let cache = std::fs::read_to_string(tmp.path().join("cache")).unwrap();
    assert!(Path::new(cache.trim()).is_dir());
    app.shutdown_web_previews();
    assert!(app.preview_setup.is_none());
    assert!(tmp.path().join("closed").exists());
    assert!(!Path::new(cache.trim()).exists());
    assert!(!requests().contains("\"chart\""));
}

#[test]
fn exit_reaps_visible_and_recently_closed_renderers_before_returning() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = preview_app(
        tmp.path(),
        r#"
       echo "$$" >> "$(dirname "$0")/pids"
       exec sleep 15
    "#,
    );
    app.open_selected_port_preview(false);
    let pids = || {
        std::fs::read_to_string(tmp.path().join("pids"))
            .unwrap_or_default()
            .lines()
            .filter_map(|s| s.parse::<i32>().ok())
            .collect::<Vec<_>>()
    };
    crate::test_budget::await_spawned(Duration::from_secs(2), "both TGK instances", || {
        pids().len() == 2
    });
    app.editor.close_active();
    app.poll_web_preview();
    app.shutdown_web_previews();
    for pid in pids() {
        // SAFETY: signal zero only checks for the child we started.
        assert_eq!(
            unsafe { libc::kill(pid, 0) },
            -1,
            "renderer {pid} survived exit"
        );
    }
}

#[test]
fn navigated_pages_never_keep_the_previous_origin_in_their_header_or_questions() {
    for (reported, shown) in [
        (
            "https://secret:password@other.example/site",
            "https://other.example",
        ),
        ("data:text/html,secret", "Unverified page"),
        ("about:blank", "Unverified page"),
        ("not a URL", "Unverified page"),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let script = RECORD.replace(
            "echo '{\"event\":\"frame",
            &format!(
                r#"echo '{{"event":"page","url":"{reported}"}}'
                echo '{{"event":"dialog","kind":"confirm","message":"Continue?"}}'
                echo '{{"event":"frame"#
            ),
        );
        let mut app = preview_app(tmp.path(), &script);
        crate::test_budget::await_spawned(
            Duration::from_secs(2),
            "question after navigation",
            || {
                app.poll_web_preview();
                app.input_prompt.is_some()
            },
        );
        let title = &app.input_prompt.as_ref().unwrap().title;
        let header = app
            .editor
            .image
            .as_ref()
            .unwrap()
            .live_header
            .as_ref()
            .unwrap();
        for text in [title, header] {
            assert!(text.contains(shown), "{text}");
            assert!(
                !text.contains("secret") && !text.contains("127.0.0.1"),
                "{text}"
            );
        }
    }
}

fn document_app(tmp: &Path, file: &str, text: &str) -> App {
    crate::proc::stand_in_script(tmp, "tg", RECORD);
    let path = tmp.join(file);
    std::fs::write(&path, text).unwrap();
    let mut app = App::new(tmp.into()).unwrap();
    app.inline_protocol = crate::iterm2_inline::InlineImageProtocol::Kitty;
    app.cell_pixel = Some((10, 20));
    app.editor.open(&path).unwrap();
    app.focus_pane(Pane::Editor);
    draw(&mut app, 150, 45);
    app
}

fn preview_command(app: &mut App, id: &str) {
    let cmd = crate::widgets::command_palette::Command::from_id(id)
        .unwrap_or_else(|| panic!("missing command {id}"));
    app.run_command(cmd);
}

fn confirm_preview(app: &mut App) {
    draw(app, 150, 45);
    assert!(
        app.input_prompt.as_ref().is_some_and(|p| p.confirm),
        "{}",
        app.status
    );
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
}

fn wait_open(app: &mut App, tmp: &Path, number: usize) -> Value {
    crate::test_budget::await_spawned(Duration::from_secs(3), "TGK open request", || {
        app.poll_web_preview();
        draw(app, 150, 45);
        requests(tmp).iter().filter(|r| r["op"] == "open").count() >= number
    });
    requests(tmp)
        .iter()
        .filter(|r| r["op"] == "open")
        .nth(number - 1)
        .unwrap()["spec"]
        .clone()
}

fn rich_notebook() -> String {
    serde_json::json!({"nbformat":4,"nbformat_minor":5,"metadata":{},"cells":[
        {"cell_type":"code","id":"plot","execution_count":1,"source":["plot()"],"metadata":{},"outputs":[
          {"output_type":"display_data","data":{"application/vnd.echarts+json":{"series":[{"type":"bar","data":[1,4,2]}]}},"metadata":{}}
        ]},
        {"cell_type":"code","id":"ui","execution_count":2,"source":["ui()"],"metadata":{},"outputs":[
          {"output_type":"display_data","data":{"text/html":["<strong>","Active</strong>"],"text/plain":"ignored fallback"},"metadata":{}},
          {"output_type":"display_data","data":{"application/javascript":"element.innerText = 'live';"},"metadata":{}},
          {"output_type":"stream","name":"stdout","text":"<script>plain text</script>"}
        ]}
    ]}).to_string()
}

#[test]
fn document_chords_request_trust_and_never_auto_run_an_unapproved_file() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = document_app(tmp.path(), "example.html", "<button>Example</button>");
    preview_chord(&mut app, 5);
    assert!(app.input_prompt.as_ref().is_some_and(|p| p.confirm));
    app.close_input_prompt();
    assert!(app.web_previews.is_empty());
    preview_chord(&mut app, 9);
    assert_eq!(
        app.input_prompt.as_ref().map(|p| p.title.as_str()),
        Some("Browse Storybook on this host")
    );
    app.close_input_prompt();
    preview_chord(&mut app, 7);
    assert!(app.input_prompt.is_none());
    assert!(app.status.contains("Jupyter"));
    let mut app = document_app(tmp.path(), "example.ipynb", &rich_notebook());
    preview_chord(&mut app, 7);
    assert!(app.input_prompt.as_ref().is_some_and(|p| p.confirm));
    assert!(app.web_previews.is_empty());
}

#[test]
fn notebook_previews_only_the_approved_cell_and_follows_its_output() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = document_app(tmp.path(), "report.ipynb", &rich_notebook());
    assert!(requests(tmp.path()).is_empty());
    app.notebook_select_cell(1);
    let source = app.editor.tab_id;
    preview_command(&mut app, "notebook_interactive");
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    app.poll_web_preview();
    assert!(requests(tmp.path()).is_empty() && !app.editor_layout.is_split());
    preview_command(&mut app, "notebook_interactive");
    confirm_preview(&mut app);
    let spec = wait_open(&mut app, tmp.path(), 1);
    let html = spec["html"].as_str().unwrap();
    assert!(html.contains("<strong>Active</strong>") && html.contains("element.innerText"));
    assert!(!html.contains("ignored fallback") && !html.contains("<script>plain text"));
    assert!(!html.contains("\"type\":\"bar\""));
    let view = app.editor.tab_id;
    app.focus_editor_group(true);
    assert_eq!(app.editor.tab_id, source);
    app.editor.lines = vec![rich_notebook().replace("Active", "Updated")];
    app.editor.edit_seq += 1;
    let updated = wait_open(&mut app, tmp.path(), 2);
    assert!(updated["html"].as_str().unwrap().contains("Updated"));
    assert_eq!(app.editor.tab_id, source);
    app.focus_editor_group(false);
    assert_eq!(app.editor.tab_id, view);
}

#[test]
fn notebook_charts_are_typed_specs_and_a_changed_cell_cannot_inherit_approval() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = document_app(tmp.path(), "report.ipynb", &rich_notebook());
    preview_command(&mut app, "notebook_interactive");
    app.editor.edit_seq += 1;
    confirm_preview(&mut app);
    assert!(
        !app.editor_layout.is_split() && app.status.contains("changed"),
        "{}",
        app.status
    );
    preview_command(&mut app, "notebook_interactive");
    confirm_preview(&mut app);
    let spec = wait_open(&mut app, tmp.path(), 1);
    assert_eq!(spec["chart"]["series"][0]["type"], "bar");
    assert!(spec.get("feed").is_none() && spec.get("url").is_none());
    app.focus_editor_group(true);
    app.editor.lines = vec![rich_notebook().replace("\"id\":\"plot\"", "\"id\":\"other\"")];
    app.editor.edit_seq += 1;
    crate::test_budget::await_spawned(
        Duration::from_secs(2),
        "refuse unrelated replacement",
        || {
            app.poll_web_preview();
            app.status.contains("cell") && app.status.contains("removed")
        },
    );
    assert_eq!(
        requests(tmp.path())
            .iter()
            .filter(|r| r["op"] == "open")
            .count(),
        1
    );
}

#[test]
fn sheet_chart_separates_duplicate_headers_and_skips_mixed_text() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = document_app(
        dir.path(),
        "hours.csv",
        "Month,Hours,Hours,Tag\nMay,1,2,notify\nJun,3,4,23\n",
    );
    preview_chord(&mut app, 8);
    choose_visual(&mut app, "Line · label");
    let page = wait_open(&mut app, dir.path(), 1);
    let series = page["chart"]["series"].as_array().unwrap();
    assert_eq!(series.len(), 2);
    assert_eq!(series[0]["name"], "B · Hours");
    assert_eq!(series[1]["name"], "C · Hours");
}

#[test]
fn sheet_chart_uses_the_active_column_and_rejects_a_changed_page() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = document_app(
        dir.path(),
        "hours.csv",
        "Hours,Month,Cost\n1,May,9\n3,Jun,11\n",
    );
    app.editor.sheet.as_mut().unwrap().sheets[0].cur_col = 1;
    preview_chord(&mut app, 8);
    app.editor.sheet.as_mut().unwrap().sheets[0].row_base = 100;
    choose_visual(&mut app, "Bar · label by Month");
    assert!(app.web_previews.is_empty() && app.status.contains("changed"));
    preview_chord(&mut app, 8);
    choose_visual(&mut app, "Bar · label by Month");
    let chart = &wait_open(&mut app, dir.path(), 1)["chart"];
    assert_eq!(chart["xAxis"]["data"], serde_json::json!(["May", "Jun"]));
    assert_eq!(chart["series"][1]["data"][0], 9.0);
}

#[test]
fn sheet_chart_filters_to_one_column_and_counts_numeric_samples() {
    for (choice, kind) in [("Histogram", "bar"), ("Line by row · Hours only", "line")] {
        let dir = tempfile::tempdir().unwrap();
        let mut app = document_app(
            dir.path(),
            "hours.csv",
            "Month,Hours,Cost\nMay,1,2\nJun,3,4\nJul,,9\nAug,2,6\n",
        );
        app.editor.sheet.as_mut().unwrap().sheets[0].cur_col = 1;
        preview_command(&mut app, "sheet_chart");
        choose_visual(&mut app, choice);
        let page = wait_open(&mut app, dir.path(), 1);
        let series = page["chart"]["series"].as_array().unwrap();
        assert_eq!(series.len(), 1);
        assert_eq!(series[0]["type"], kind);
        assert!(!page.to_string().contains("Cost"));
        let values = &series[0]["data"];
        if kind == "line" {
            assert_eq!(values, &serde_json::json!([1.0, 3.0, null, 2.0]));
        } else {
            assert_eq!(
                values
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v.as_f64().unwrap())
                    .sum::<f64>(),
                3.0
            );
        }
    }
}

#[test]
fn sheet_chart_bounds_categorical_labels_too() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = document_app(dir.path(), "hours.csv", "Name,Cost\nMay,1\n");
    app.editor.sheet.as_mut().unwrap().sheets[0].rows =
        vec![vec!["a".repeat(128), "1".into()]; 66_000];
    preview_chord(&mut app, 8);
    choose_visual(&mut app, "Line · label");
    let page = wait_open(&mut app, dir.path(), 1);
    assert!(
        page["html"]
            .as_str()
            .unwrap()
            .contains("Chart data is limited")
    );
}

#[test]
fn sheet_chart_tracks_unsaved_cells_and_keeps_gaps_out_of_the_numbers() {
    let dir = tempfile::tempdir().unwrap();
    let source = "Month,North,South,Note\nJan,4,9,blue\nFeb,8,,green\nMar,6,12,pink\n";
    let mut app = document_app(dir.path(), "orders.csv", source);
    preview_chord(&mut app, 5);
    assert!(
        app.list_picker.is_some(),
        "chart choices in the grid: {}",
        app.status
    );
    choose_visual(&mut app, "Bar");
    let chart = &wait_open(&mut app, dir.path(), 1)["chart"];
    assert_eq!(
        chart["xAxis"]["data"],
        serde_json::json!(["Jan", "Feb", "Mar"])
    );
    assert_eq!(chart["series"].as_array().unwrap().len(), 2);
    assert_eq!(chart["series"][0]["type"], "bar");
    assert_eq!(chart["series"][1]["name"], "South");
    assert_eq!(
        chart["series"][1]["data"],
        serde_json::json!([9.0, null, 12.0])
    );
    assert_eq!(chart["tooltip"]["renderMode"], "richText");
    assert!(!chart.to_string().contains("pink"));
    app.focus_editor_group(true);
    let id = app.editor.tab_id;
    app.editor.sheet.as_mut().unwrap().sheets[0].set_cell(1, 1, "42".into());
    let changed = wait_open(&mut app, dir.path(), 2);
    assert_eq!(changed["chart"]["series"][0]["data"][1], 42.0);
    assert_eq!(app.editor.tab_id, id, "never move focus for an edit");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("orders.csv")).unwrap(),
        source
    );
}

#[test]
fn sheet_chart_rejects_uncommitted_edits_and_stale_choices() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = document_app(dir.path(), "draft.tsv", "Day\tValue\nMon\t2\nTue\t4\n");
    app.editor.sheet.as_mut().unwrap().editing = Some(crate::sheet::CellEdit {
        value: "draft".into(),
        cursor: 5,
    });
    preview_command(&mut app, "preview_interactive_file");
    assert!(app.status.contains("Finish editing"), "{}", app.status);
    assert!(app.web_previews.is_empty() && app.list_picker.is_none());
    app.editor.sheet.as_mut().unwrap().editing = None;
    preview_chord(&mut app, 5);
    app.editor.sheet.as_mut().unwrap().sheets[0].set_cell(0, 0, "Fri".into());
    choose_visual(&mut app, "Line");
    assert!(app.status.contains("changed"), "{}", app.status);
    assert!(app.web_previews.is_empty() && requests(dir.path()).is_empty());
}

#[test]
fn sheet_chart_does_not_repeat_the_page_summary_or_show_internal_table_ids() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = document_app(dir.path(), "visits.csv", "Day,North\nMon,7\n");
    let tables = serde_json::from_value(serde_json::json!({
        "page_rows": 2,
        "tables": [{
            "name": "internal_id",
            "label": "Visits: weekly",
            "first": {
                "columns": ["Day", "North"],
                "rows": [["Mon", "7"], ["Tue", "9"]],
                "more": true
            }
        }]
    }))
    .unwrap();
    app.editor.sheet = Some(crate::ext_table::view("sample/tables", 0, tables).unwrap());
    preview_chord(&mut app, 8);
    choose_visual(&mut app, "Line · label");
    let page = wait_open(&mut app, dir.path(), 1);
    assert_eq!(page["chart"]["title"]["text"], "Visits: weekly · rows 1–2");
}

#[test]
fn sheet_chart_by_row_uses_stored_numbers_and_updates_on_extension_pages() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = document_app(dir.path(), "demo.csv", "Rate,Code\n21%,a\n34%,b\n");
    let view = app.editor.sheet.as_mut().unwrap();
    view.kind = crate::sheet::SheetKind::Program;
    let table = &mut view.sheets[0];
    table.row_base = 500;
    table.raw_values.insert((0, 0), "0.21".into());
    table.raw_values.insert((1, 0), "0.34".into());
    table.null_cells.insert((1, 0));
    assert!(!app.handle_cmd_k_chord(key(KeyCode::F(8), KeyModifiers::ALT)));
    preview_chord(&mut app, 8);
    assert!(
        app.list_picker.is_some(),
        "the sheet chart shortcut opens a picker"
    );
    choose_visual(&mut app, "Line by row");
    let chart = &wait_open(&mut app, dir.path(), 1)["chart"];
    assert_eq!(chart["xAxis"]["data"], serde_json::json!(["501", "502"]));
    assert_eq!(chart["series"][0]["data"], serde_json::json!([0.21, null]));
    app.focus_editor_group(true);
    let table = &mut app.editor.sheet.as_mut().unwrap().sheets[0];
    table.row_base = 1000;
    table.raw_values.insert((0, 0), "0.92".into());
    let chart = &wait_open(&mut app, dir.path(), 2)["chart"];
    assert_eq!(chart["xAxis"]["data"][0], "1001");
    assert_eq!(chart["series"][0]["data"][0], 0.92);
}

#[test]
fn sheet_chart_refuses_text_only_tables_and_excessive_grids() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = document_app(dir.path(), "bad.csv", "Name,Value\nA,NaN\nB,inf\n");
    preview_chord(&mut app, 5);
    assert!(app.list_picker.is_some(), "missing chart picker");
    choose_visual(&mut app, "Line");
    let page = wait_open(&mut app, dir.path(), 1);
    assert!(page.get("chart").is_none(), "never draw invented zeroes");
    assert!(page["html"].as_str().unwrap().contains("numeric"));
    app.focus_editor_group(true);
    app.editor.sheet.as_mut().unwrap().sheets[0].rows = vec![vec![]; 125_001];
    preview_chord(&mut app, 5);
    assert!(
        app.status.contains("250,000") && app.list_picker.is_none(),
        "{}",
        app.status
    );
}

#[test]
fn interactive_html_uses_unsaved_edits_and_refreshes_without_touching_the_source_file() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = document_app(dir.path(), "demo.html", "<p>saved</p>");
    let unsaved =
        "<canvas></canvas><script>document.querySelector('canvas').getContext('webgl')</script>";
    app.editor.lines = vec![unsaved.into()];
    app.editor.edit_seq += 1;
    preview_command(&mut app, "preview_interactive_file");
    confirm_preview(&mut app);
    assert!(
        wait_open(&mut app, dir.path(), 1)["html"]
            .as_str()
            .unwrap()
            .contains(unsaved)
    );
    app.web_preview_key(key(KeyCode::F(5), KeyModifiers::NONE));
    assert!(
        wait_open(&mut app, dir.path(), 2)["html"]
            .as_str()
            .unwrap()
            .contains(unsaved)
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("demo.html")).unwrap(),
        "<p>saved</p>"
    );
    app.focus_editor_group(true);
    app.editor.lines = vec!["<p>changed</p>".to_string()];
    app.editor.edit_seq += 1;
    let spec = wait_open(&mut app, dir.path(), 3);
    assert!(spec["html"].as_str().unwrap().contains("<p>changed</p>"));
}

#[test]
fn picture_layout_centers_the_reported_cells_and_ignores_invalid_sizes() {
    let dir = tempfile::tempdir().unwrap();
    let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="180" height="100"><circle cx="40" cy="40" r="30"/></svg>"#;
    let mut app = document_app(dir.path(), "motion.svg", svg);
    let script = RECORD.replace(
        "echo '{\"event\":\"frame\"",
        r#"echo '{"event":"layout","view":"preview","kind":"svg","cols":18,"rows":5}'
                echo '{"event":"layout","view":"preview","kind":"svg","cols":0,"rows":99999}'
                echo '{"event":"frame""#,
    );
    crate::proc::stand_in_script(dir.path(), "tg", &script);
    preview_command(&mut app, "preview_interactive_file");
    confirm_preview(&mut app);
    let spec = wait_open(&mut app, dir.path(), 1);
    assert_eq!(spec["svg"], svg);
    crate::test_budget::await_spawned(Duration::from_secs(3), "picture frame", || {
        app.poll_web_preview();
        draw(&mut app, 150, 45);
        app.editor_image_payload(1).is_some()
    });
    let (_, layout) = app.editor_image_payload(1).unwrap();
    assert_eq!((layout.cell_w, layout.cell_h), (18, 5));
    let (left, top) = (layout.cell_x, layout.cell_y);
    assert!(!app.web_preview_mouse(mouse(MouseEventKind::Moved, left - 1, top)));
    assert!(app.web_preview_mouse(mouse(MouseEventKind::Moved, left, top)));
    crate::test_budget::await_spawned(Duration::from_secs(2), "local pointer origin", || {
        requests(dir.path())
            .iter()
            .any(|r| r["op"] == "pointer" && r["x"] == 0.5 && r["y"] == 0.5)
    });
    assert_eq!(
        requests(dir.path())
            .iter()
            .filter(|r| r["op"] == "resize")
            .count(),
        0
    );
}

#[test]
fn animated_svg_uses_original_markup_and_raster_playback_uses_only_the_selected_path() {
    let dir = tempfile::tempdir().unwrap();
    let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="30"><rect width="8" height="8"><animate attributeName="x" values="0;20" dur="2s" repeatCount="indefinite"/></rect></svg>"#;
    let mut app = document_app(dir.path(), "motion.svg", svg);
    preview_command(&mut app, "preview_interactive_file");
    confirm_preview(&mut app);
    assert!(
        wait_open(&mut app, dir.path(), 1)["svg"]
            .as_str()
            .unwrap()
            .contains("<animate")
    );
    app.focus_editor_group(true);
    let path = dir.path().join("motion.gif");
    image::RgbaImage::new(2, 2).save(&path).unwrap();
    app.editor.open(&path).unwrap();
    preview_command(&mut app, "preview_interactive_file");
    let spec = wait_open(&mut app, dir.path(), 2);
    assert_eq!(spec["image"], path.to_string_lossy().as_ref());
    assert!(spec.get("url").is_none() && spec.get("html").is_none());
}

#[test]
fn unsupported_active_content_never_launches_a_renderer() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = document_app(dir.path(), "demo.txt", "<script>alert(1)</script>");
    preview_command(&mut app, "preview_interactive_file");
    assert!(
        app.input_prompt.is_none()
            && !app.editor_layout.is_split()
            && requests(dir.path()).is_empty()
    );
}

fn interactive_guide(text: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    let mut app = document_app(dir.path(), "guide.md", text);
    preview_command(&mut app, "preview_interactive_file");
    assert!(requests(dir.path()).is_empty());
    confirm_preview(&mut app);
    wait_open(&mut app, dir.path(), 1)["html"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn markdown_fragments_cannot_navigate_the_split_to_a_blank_document() {
    let page = interactive_guide(
        "[Skip](#review) [Elsewhere](https://example.org/help#review) [^1]\n\n## Review {#review}\n\n[^1]: Notes",
    );
    // Without a local base Ladybird resolves a fragment against about:blank.
    let base = page
        .find(r#"<base href="about:srcdoc">"#)
        .expect("keep fragment navigation on the approved page");
    assert!(base < page.find(r##"href="#review""##).unwrap());
    assert!(page.contains(r#"href="https://example.org/help#review""#));
    assert!(page.contains(r##"href="#1""##));
    assert!(!page.contains("<script"));
}

#[test]
fn markdown_fragment_default_does_not_override_a_base_supplied_by_the_author() {
    let page = interactive_guide(
        "<BASE href=\"https://example.org/guide/\">\n\n[Chapter](part#start)\n\n## Start",
    );
    assert!(!page.contains(r#"<base href="about:srcdoc">"#));
    assert!(page.contains("https://example.org/guide/"));
    assert!(page.contains(r#"href="part#start""#));
}

#[test]
fn markdown_heading_links_never_steal_explicit_ids_or_numbered_headings() {
    let page = interactive_guide(concat!(
        "[Topics](#preview-shortcuts) [Next](#reset-3)\n\n",
        "## Preview **Shortcuts!**\n\n",
        "## Reset\n\n## Reset-2\n\n## Reset\n\n",
        "## Other {#reset .topic}\n\n",
        "Run `Δ_1` & **Café**\n--------------------\n\n",
        "## !!!\n\n`## Reset`",
    ));
    for id in [
        "preview-shortcuts",
        "reset-1",
        "reset-2",
        "reset-3",
        "reset",
        "run-δ_1--café",
    ] {
        let attr = format!(r#" id="{id}""#);
        assert_eq!(page.matches(&attr).count(), 1, "missing or duplicate {id}");
    }
    assert!(page.contains(r#"<h2 id="reset" class="topic">Other</h2>"#));
    assert!(page.contains("Preview <strong>Shortcuts!</strong>"));
    assert!(!page.contains(r#" id="""#));
    assert!(!page.contains("reset-4"));
}

#[test]
fn markdown_heading_links_cannot_shadow_footnotes_or_html_anchors() {
    let page = interactive_guide(concat!(
        "[Notes](#notes) [Part](#part) Note[^1]\n\n",
        "## 1\n\n## Notes\n\n## Part\n\n",
        "<span id=\"notes\">Edited by hand</span>\n\n",
        "<a name=\"part\"></a>\n\n",
        "[^1]: Original note",
    ));
    for name in ["1", "notes", "part"] {
        assert!(
            page.contains(&format!(r#"<h2 id="{name}-1">"#)),
            "shadowed {name}"
        );
    }
    assert!(page.contains(r##"href="#1""##));
    assert_eq!(page.matches(r#"id="1""#).count(), 1);
}

#[test]
fn styled_markdown_keeps_a_mermaid_source_fallback_and_does_not_execute_other_fences() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = document_app(
        dir.path(),
        "flow.md",
        "# Build\n\n<style>h1 {color: teal}</style>\n\n| Step |\n| --- |\n| Check |\n\n```mermaid\nflowchart LR\n A-->B\n```\n\n```html\n<script>example()</script>\n```",
    );
    preview_command(&mut app, "preview_interactive_file");
    confirm_preview(&mut app);
    let spec = wait_open(&mut app, dir.path(), 1);
    let html = spec["html"].as_str().unwrap();
    assert!(
        html.contains(r#"<h1 id="build">Build</h1>"#)
            && html.contains("<table>")
            && html.contains("color: teal")
    );
    assert!(html.contains("flowchart LR") && html.contains("mermaid"));
    assert!(html.contains("&lt;script") && !html.contains("<script>example()"));
    assert!(!html.contains("https://cdn.jsdelivr.net/npm/mermaid"));
}
#[test]
fn email_previews_decoded_content_and_inline_images_without_scripts_or_remote_beacons() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = document_app(
        dir.path(),
        "mail.eml",
        concat!(
            "Subject: Build summary\nMIME-Version: 1.0\nContent-Type: multipart/related; boundary=\"croft\"\n\n",
            "--croft\nContent-Type: text/html; charset=utf-8\nContent-Transfer-Encoding: quoted-printable\n\n",
            "<strong style=3D\"color: green\">=E2=9C=93 ready</strong><script>evil()</script>\n",
            "<img src=3D\"cid:badge\"><img src=3D\"https://tracker.test/open\" onerror=3Devil()>\n",
            "<meta http-equiv=3Drefresh content=3D\"0;url=3Dhttps://tracker.test\">\n",
            "<p style=3D\"background:url(//tracker.test)\">done</p><form action=3D//tracker.test>Send</form>\n",
            "--croft\nContent-Type: image/png\nContent-ID: <badge>\nContent-Transfer-Encoding: base64\n\n",
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=\n--croft--\n"
        ),
    );
    preview_command(&mut app, "preview_interactive_file");
    let spec = wait_open(&mut app, dir.path(), 1);
    let html = spec["html"].as_str().unwrap();
    for present in [
        "Build summary",
        "✓ ready",
        "green",
        "data:image/png;base64,iVB",
        "default-src 'none'",
    ] {
        assert!(html.contains(present), "missing {present}");
    }
    for forbidden in [
        "evil",
        "<script",
        "onerror",
        "tracker.test",
        "<form",
        "refresh",
    ] {
        assert!(!html.contains(forbidden), "allowed {forbidden}");
    }
}

fn assert_fixed_viewer_policy(html: &str) {
    use base64::Engine as _;
    use ring::digest::{SHA256, digest};
    let policy = html
        .split_once("Content-Security-Policy\" content=\"")
        .unwrap()
        .1
        .split('"')
        .next()
        .unwrap();
    assert!(policy.contains("default-src 'none'") && !policy.contains("'unsafe-inline'"));
    for tag in ["script", "style"] {
        let source = html
            .split_once(&format!("<{tag}>"))
            .unwrap()
            .1
            .split_once(&format!("</{tag}>"))
            .unwrap()
            .0;
        let hash = base64::engine::general_purpose::STANDARD
            .encode(digest(&SHA256, source.as_bytes()).as_ref());
        assert!(policy.contains(&format!("{tag}-src 'sha256-{hash}'")));
    }
}

fn write_pixels(path: &Path, w: u32, h: u32, changed: usize) {
    let mut bitmap = image::RgbaImage::from_pixel(w, h, image::Rgba([20, 30, 40, 255]));
    for pixel in bitmap.pixels_mut().take(changed) {
        *pixel = image::Rgba([20, 30, 40, 156]);
    }
    bitmap.save(path).unwrap();
}

fn image_repo(root: &Path) -> PathBuf {
    git_init_with_identity(root);
    let file = "art files/icon 2.png";
    let path = root.join(file);
    std::fs::create_dir(path.parent().unwrap()).unwrap();
    write_pixels(&path, 4, 3, 0);
    git_ok(root, &["add", file]);
    git_ok(root, &["commit", "-q", "-m", "icon"]);
    write_pixels(&path, 4, 3, 3);
    git_ok(root, &["add", file]);
    write_pixels(&path, 4, 3, 5);
    path
}

fn select_image_change(app: &mut App, kind: crate::git::ChangeKind, name: &str) {
    app.sidebar_view = SidebarView::SourceControl;
    app.focus_pane(Pane::Tree);
    app.source_control.keys = crate::widgets::source_control::KeyStop::List;
    app.source_control.entries = vec![crate::git::ChangeEntry {
        path: name.into(),
        kind,
        ..Default::default()
    }];
    app.source_control.selected_change = Some(0);
}

#[test]
fn compare_image_from_the_editor_counts_alpha_changes_and_refreshes_both_sides() {
    let tmp = tempfile::tempdir().unwrap();
    let path = image_repo(tmp.path());
    let mut app = document_app(tmp.path(), "info.txt", "editor");
    app.editor.open_pinned(&path).unwrap();
    assert!(!app.handle_cmd_k_chord(key(KeyCode::F(3), KeyModifiers::SHIFT)));
    preview_chord(&mut app, 3);
    assert!(!app.web_previews.is_empty(), "{}", app.status);
    let page = wait_open(&mut app, tmp.path(), 1);
    let html = page["html"].as_str().unwrap();
    assert!(html.contains("HEAD") && html.contains("Working tree") && html.contains("5 of 12"));
    assert_fixed_viewer_policy(html);
    assert_eq!(html.matches("data:image/png;base64,").count(), 3);
    assert!(!html.contains("file://") && !html.contains("art files"));
    write_pixels(&path, 4, 3, 0);
    app.web_preview_key(key(KeyCode::F(5), KeyModifiers::NONE));
    let page = wait_open(&mut app, tmp.path(), 2);
    assert!(page["html"].as_str().unwrap().contains("0 of 12"));
    git_ok(tmp.path(), &["commit", "-q", "-m", "staged icon"]);
    app.web_preview_key(key(KeyCode::F(5), KeyModifiers::NONE));
    let page = wait_open(&mut app, tmp.path(), 3);
    assert!(page["html"].as_str().unwrap().contains("3 of 12"));
}

#[test]
fn compare_image_from_source_control_respects_partially_staged_files() {
    use crate::git::ChangeKind;
    for (kind, labels, count) in [
        (ChangeKind::StagedModified, ["HEAD", "Index"], "3 of 12"),
        (ChangeKind::Modified, ["Index", "Working tree"], "2 of 12"),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let path = image_repo(tmp.path());
        let mut app = document_app(tmp.path(), "info.txt", "a different file");
        let on_disk = std::fs::read(&path).unwrap();
        let staged = crate::git::read_bytes_at_index(tmp.path(), "art files/icon 2.png").unwrap();
        select_image_change(&mut app, kind, "art files/icon 2.png");
        preview_command(&mut app, "git_compare_image");
        let page = wait_open(&mut app, tmp.path(), 1);
        let html = page["html"].as_str().unwrap();
        assert!(
            labels.iter().all(|s| html.contains(s)) && html.contains(count),
            "{kind:?}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), on_disk);
        assert_eq!(
            crate::git::read_bytes_at_index(tmp.path(), "art files/icon 2.png").unwrap(),
            staged
        );
    }
}

#[test]
fn compare_image_reports_size_changes_without_stretching_and_clears_stale_results() {
    let tmp = tempfile::tempdir().unwrap();
    let path = image_repo(tmp.path());
    write_pixels(&path, 3, 4, 0);
    let mut app = document_app(tmp.path(), "info.txt", "sample");
    app.editor.open_pinned(&path).unwrap();
    preview_chord(&mut app, 3);
    let page = wait_open(&mut app, tmp.path(), 1);
    let html = page["html"].as_str().unwrap();
    assert!(html.contains("4 × 3") && html.contains("3 × 4") && html.contains("6 of 15"));
    std::fs::write(&path, b"<script>invalid()</script>").unwrap();
    app.web_preview_key(key(KeyCode::F(5), KeyModifiers::NONE));
    let page = wait_open(&mut app, tmp.path(), 2);
    let html = page["html"].as_str().unwrap();
    assert!(html.contains("image") && !html.contains("<script") && !html.contains("data:image"));
}

#[test]
fn compare_image_rejects_a_non_image_and_panel_paths_outside_the_repository() {
    use crate::git::ChangeKind;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = document_app(tmp.path(), "info.txt", "sample");
    preview_chord(&mut app, 3);
    assert!(
        app.status.contains("image") && app.web_previews.is_empty(),
        "{}",
        app.status
    );
    select_image_change(&mut app, ChangeKind::Modified, "../icon.png");
    preview_command(&mut app, "git_compare_image");
    assert!(
        app.web_previews.is_empty(),
        "an invalid row cannot open a preview"
    );
    assert!(requests(tmp.path()).is_empty());
}

#[test]
fn compare_image_treats_added_and_deleted_images_as_one_sided_changes() {
    use crate::git::ChangeKind;
    for kind in [ChangeKind::StagedDeleted, ChangeKind::StagedAdded] {
        let tmp = tempfile::tempdir().unwrap();
        let path = image_repo(tmp.path());
        let name = if kind == ChangeKind::StagedAdded {
            let name = "new.png";
            std::fs::copy(&path, tmp.path().join(name)).unwrap();
            git_ok(tmp.path(), &["add", name]);
            name
        } else {
            git_ok(tmp.path(), &["rm", "-fq", "art files/icon 2.png"]);
            "art files/icon 2.png"
        };
        let mut app = document_app(tmp.path(), "info.txt", "sample");
        select_image_change(&mut app, kind, name);
        preview_chord(&mut app, 3);
        let page = wait_open(&mut app, tmp.path(), 1);
        let html = page["html"].as_str().unwrap();
        assert!(
            html.contains("12 of 12") && html.contains("Absent"),
            "{kind:?}"
        );
    }
}

#[test]
fn compare_image_never_follows_a_working_tree_link_or_renders_a_pointer() {
    let tmp = tempfile::tempdir().unwrap();
    let path = image_repo(tmp.path());
    let other = tempfile::tempdir().unwrap();
    write_pixels(&other.path().join("example.png"), 4, 3, 1);
    std::fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(other.path().join("example.png"), &path).unwrap();
    let mut app = document_app(tmp.path(), "info.txt", "sample");
    select_image_change(
        &mut app,
        crate::git::ChangeKind::Modified,
        "art files/icon 2.png",
    );
    preview_chord(&mut app, 3);
    let page = wait_open(&mut app, tmp.path(), 1);
    let html = page["html"].as_str().unwrap();
    assert!(html.contains("Cannot read working tree image") && !html.contains("data:image"));
    std::fs::remove_file(&path).unwrap();
    std::fs::write(&path, "version https://git-lfs.github.com/spec/v1\n").unwrap();
    app.web_preview_key(key(KeyCode::F(5), KeyModifiers::NONE));
    let page = wait_open(&mut app, tmp.path(), 2);
    let html = page["html"].as_str().unwrap();
    assert!(html.contains("Git LFS pointer") && !html.contains("https://"));
    std::fs::write(&path, b"").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(8 * 1024 * 1024 + 1)
        .unwrap();
    app.web_preview_key(key(KeyCode::F(5), KeyModifiers::NONE));
    let page = wait_open(&mut app, tmp.path(), 3);
    assert!(!page.to_string().contains("data:image"));
}

fn json_nodes(page: &Value) -> Vec<Value> {
    let html = page["html"].as_str().expect("an explorer document");
    assert_fixed_viewer_policy(html);
    let (_, data) = html
        .split_once(r#"<script id="tree-data" type="application/json">"#)
        .expect("a data-only JSON payload");
    serde_json::from_str(data.split_once("</script>").unwrap().0).unwrap()
}

#[test]
fn json_explorer_reads_http_bodies_without_the_request_or_headers() {
    let tmp = tempfile::tempdir().unwrap();
    let response = crate::http_file::HttpResponse {
        status: 200, status_text: "OK".into(), http_version: "1.1".into(), elapsed_ms: 42,
        headers: vec![("Content-Type".into(), "application/vnd.store+json; charset=utf-8".into()),
                      ("Set-Cookie".into(),"DO_NOT_SEND_THIS".into())],
        body: br#"{"openapi":"3.1.0","note":"</script><script>poison()</script>","items":[{"a~/b":9007199254740993}]}"#.to_vec(),
        truncated:false,
    };
    let (ext, body) = crate::http_file::response_doc_bytes(
        "GET https://private.invalid/DO_NOT_REPEAT",
        &response,
    );
    assert_eq!(ext, "jsonc");
    let mut app = document_app(
        tmp.path(),
        "reply.jsonc",
        std::str::from_utf8(&body).unwrap(),
    );
    preview_chord(&mut app, 5);
    assert!(!app.web_previews.is_empty(), "{}", app.status);
    let page = wait_open(&mut app, tmp.path(), 1);
    let html = page["html"].as_str().unwrap();
    for bad in [
        "DO_NOT_SEND_THIS",
        "DO_NOT_REPEAT",
        "private.invalid",
        "<script>poison",
        "SwaggerUI",
        "innerHTML",
        "http://",
    ] {
        assert!(!html.contains(bad), "leaked {bad}");
    }
    let nodes = json_nodes(&page);
    assert_eq!(nodes[2]["text"], "</script><script>poison()</script>");
    assert_eq!(nodes[5]["key"], "a~/b");
    assert_eq!(nodes[5]["text"], "9007199254740993");
    assert_eq!(nodes[5]["parent"], 4);
    assert!(app.http_run.is_none());
}

#[test]
fn json_explorer_follows_edits_preserves_order_and_clears_invalid_data() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = document_app(tmp.path(), "order.JSON", r#"{"z":4.20,"a":false,"b":null}"#);
    preview_command(&mut app, "preview_interactive_file");
    confirm_preview(&mut app);
    let nodes = json_nodes(&wait_open(&mut app, tmp.path(), 1));
    assert_eq!(nodes[1]["key"], "z");
    assert_eq!(nodes[1]["text"], "4.20");
    assert_eq!(nodes[2]["kind"], "boolean");
    assert_eq!(nodes[3]["kind"], "null");
    app.focus_editor_group(true);
    app.editor.lines = vec![r#"{"x":]"#.into()];
    app.editor.edit_seq += 1;
    let page = wait_open(&mut app, tmp.path(), 2);
    let html = page["html"].as_str().unwrap();
    assert!(html.contains("Invalid JSON") && !html.contains("tree-data"));
    app.editor.lines = vec![r#"{"item":"changed"}"#.into()];
    app.editor.edit_seq += 1;
    let nodes = json_nodes(&wait_open(&mut app, tmp.path(), 3));
    assert_eq!(nodes[1]["text"], "changed");
    assert!(
        !std::fs::read_to_string(tmp.path().join("order.JSON"))
            .unwrap()
            .contains("changed")
    );
}

#[test]
fn json_explorer_distinguishes_json_lines_and_jsonc() {
    for file in ["samples.jsonl", "samples.ndjson"] {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = document_app(tmp.path(), file, "{\"x\":1}\n\n{\"x\":3}\n");
        preview_chord(&mut app, 5);
        assert!(!app.web_previews.is_empty(), "{}", app.status);
        let nodes = json_nodes(&wait_open(&mut app, tmp.path(), 1));
        assert_eq!(nodes[0]["kind"], "array");
        assert_eq!(nodes[4]["text"], "3");
        app.focus_editor_group(true);
        app.editor.lines.push("{".into());
        app.editor.edit_seq += 1;
        let page = wait_open(&mut app, tmp.path(), 2);
        assert!(page["html"].as_str().unwrap().contains("line 4"));
    }
    let tmp = tempfile::tempdir().unwrap();
    let mut app = document_app(
        tmp.path(),
        "settings.jsonc",
        r#"{"link":"https://example.org/a//b", /*REMOVED*/}"#,
    );
    preview_chord(&mut app, 5);
    assert!(!app.web_previews.is_empty(), "{}", app.status);
    let page = wait_open(&mut app, tmp.path(), 1);
    assert_eq!(json_nodes(&page)[1]["text"], "https://example.org/a//b");
    assert!(!page.to_string().contains("REMOVED"));
}

#[test]
fn json_explorer_rejects_duplicate_keys_deep_documents_and_huge_node_counts() {
    for (source, reason) in [
        (r#"{"a":1,"\u0061":2}"#.to_owned(), "Duplicate"),
        (
            format!("{}1{}", "[".repeat(120), "]".repeat(120)),
            "nesting",
        ),
        (format!("[{}1]", "1,".repeat(30_000)), "30,000"),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = document_app(tmp.path(), "bad.jsonc", &source);
        preview_chord(&mut app, 5);
        assert!(!app.web_previews.is_empty(), "{}", app.status);
        let page = wait_open(&mut app, tmp.path(), 1);
        let html = page["html"].as_str().unwrap();
        assert!(
            html.contains(reason) && !html.contains("tree-data"),
            "{reason} expected"
        );
    }
}

#[test]
fn api_docs_render_yaml_and_json_from_the_buffer_without_an_external_validator() {
    for (file, body) in [
        (
            "openapi.yaml",
            "openapi: 3.0.3\ninfo:\n  title: Animals\n  version: '1'\npaths:\n  /pets:\n    get:\n      summary: 'Read </script><script>attack()</script>'",
        ),
        (
            "api.json",
            r#"{"swagger":"2.0","info":{"title":"Animals","version":"1"},"paths":{"/pets":{"get":{}}}}"#,
        ),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = document_app(tmp.path(), file, body);
        preview_command(&mut app, "preview_interactive_file");
        confirm_preview(&mut app);
        let spec = wait_open(&mut app, tmp.path(), 1);
        let html = spec["html"].as_str().unwrap();
        assert!(html.contains("Animals") && html.contains("/pets") && html.contains("GET"));
        assert!(!html.contains("<script>attack()"));
        assert!(!html.contains("https://cdn.jsdelivr.net/npm/swagger"));
    }
}

#[test]
fn an_invalid_spec_explains_itself_and_recovers_when_the_buffer_changes() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = document_app(tmp.path(), "openapi.yaml", "openapi: [");
    preview_command(&mut app, "preview_interactive_file");
    confirm_preview(&mut app);
    let spec = wait_open(&mut app, tmp.path(), 1);
    let html = spec["html"].as_str().unwrap();
    assert!(html.contains("Invalid YAML") && !html.contains("<script>"));
    app.focus_editor_group(true);
    app.editor.lines = vec!["openapi: 3.0.3".into(), "info: {title: Recovered}".into()];
    app.editor.edit_seq += 1;
    let spec = wait_open(&mut app, tmp.path(), 2);
    assert!(spec["html"].as_str().unwrap().contains("Recovered"));
}

#[test]
fn storybook_uses_the_session_port_and_encodes_only_the_chosen_story() {
    use std::io::{BufRead, BufReader, Write};
    let tmp = tempfile::tempdir().unwrap();
    let mut app = document_app(tmp.path(), "button.tsx", "// hello");
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = server.local_addr().unwrap();
    let port = addr.port();
    app.ports.upsert(port, None, None, PortOrigin::Local);
    preview_command(&mut app, "preview_storybook");
    let initial = app.input_prompt.as_ref().expect("choose Storybook");
    assert!(initial.value.contains(&format!(":{port}")));
    let worker = std::thread::spawn(move || {
        let (mut stream, _) = server.accept().unwrap();
        let mut reader = BufReader::new(&stream);
        let mut first = String::new();
        reader.read_line(&mut first).unwrap();
        assert_eq!(first.trim(), "GET /index.json HTTP/1.1");
        for line in reader.lines() {
            if line.unwrap().is_empty() {
                break;
            }
        }
        let body = r#"{"v":5,"entries":{"a":{"type":"story","id":"ui-button--primary&viewMode=docs","title":"UI/Button","name":"Primary"},"z":{"type":"docs","id":"intro","title":"Introduction","name":"Docs"}}}"#;
        write!(
            &mut stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    });
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    crate::test_budget::await_spawned(Duration::from_secs(3), "component index", || {
        app.poll_web_preview();
        app.list_picker.is_some()
    });
    worker.join().unwrap();
    let picker = app.list_picker.as_ref().unwrap();
    assert_eq!(picker.visible_count(), 1);
    assert!(picker.selected_row().unwrap().label.contains("Primary"));
    assert!(requests(tmp.path()).is_empty());
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    let spec = wait_open(&mut app, tmp.path(), 1);
    let url = url::Url::parse(spec["url"].as_str().unwrap()).unwrap();
    assert_eq!(url.port(), Some(port));
    assert_eq!(url.path(), "/iframe.html");
    let pairs: std::collections::HashMap<_, _> = url.query_pairs().collect();
    assert_eq!(pairs["id"], "ui-button--primary&viewMode=docs");
    assert_eq!(pairs["viewMode"], "story");
}

#[test]
fn storybook_never_fetches_a_nonlocal_index() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = document_app(tmp.path(), "button.tsx", "x");
    preview_command(&mut app, "preview_storybook");
    app.input_prompt.as_mut().unwrap().value = "https://example.org/".into();
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(app.status.contains("loopback") && !app.editor_layout.is_split());
}

#[test]
fn a_story_keeps_its_component_across_a_dynamic_server_restart() {
    use crate::app::web_preview::Server;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = document_app(tmp.path(), "story.js", "x");
    let path = "/demo/iframe.html?id=ui-button--primary&viewMode=story";
    app.open_story(&format!("http://127.0.0.1:43201{path}"));
    wait_open(&mut app, tmp.path(), 1);
    let poll = |port, pid| PortPoll {
        scoped_complete: true,
        hits: vec![],
        listening: Some([port].into_iter().collect()),
        preview_servers: vec![Server {
            shell: 7,
            pid,
            command: 9,
            port,
        }],
    };
    assert!(!app.follow_preview_restart(&poll(43201, 10)));
    assert!(app.follow_preview_restart(&poll(43202, 11)));
    let spec = wait_open(&mut app, tmp.path(), 2);
    assert_eq!(spec["url"], format!("http://127.0.0.1:43202{path}"));
}

fn plot_request(app: &mut App) -> (std::os::unix::net::UnixStream, crate::view_ipc::ViewReply) {
    use std::io::{BufRead, BufReader, Write};
    let (mut producer, server) = std::os::unix::net::UnixStream::pair().unwrap();
    producer
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    writeln!(producer, "{}", serde_json::json!({"path":[],"plot":true})).unwrap();
    let (reply, _) =
        app.answer_view_client(server, std::time::Instant::now() + Duration::from_secs(1));
    // Like connect_plot, consume the handshake before writing samples.
    // Dropping a Unix socket with unread bytes resets its peer on Linux.
    let mut ack = String::new();
    BufReader::new(&producer).read_line(&mut ack).unwrap();
    assert_eq!(
        serde_json::from_str::<crate::view_ipc::ViewReply>(&ack).unwrap(),
        reply
    );
    (producer, reply)
}

#[test]
fn plot_wait_tracks_the_final_sample_without_polling_empty_or_hidden_tabs() {
    use std::io::Write;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = document_app(tmp.path(), "notes", "source");
    let (mut producer, reply) = plot_request(&mut app);
    assert_eq!(reply, crate::view_ipc::ViewReply::Ok);
    let chart = r#"{"animation":false,"series":[{"type":"line","data":[4]}]}"#;
    writeln!(producer, "{chart}").unwrap();
    wait_open(&mut app, tmp.path(), 1);
    let now = std::time::Instant::now();
    assert!(!app.web_previews[0].set_test_plot_deadline(now));
    assert!(!app.next_idle_wait(0).is_zero(), "no pending frame");
    writeln!(producer, "{chart}").unwrap();
    drop(producer);
    crate::test_budget::await_spawned(Duration::from_secs(2), "last sample", || {
        app.web_previews[0].set_test_plot_deadline(now + Duration::from_millis(50))
    });
    assert!(app.next_idle_wait(0) <= Duration::from_millis(50));
    assert!(app.web_previews[0].set_test_plot_deadline(now));
    assert!(
        app.next_idle_wait(0).is_zero(),
        "draw the due frame on the next tick"
    );
    app.editor
        .open_text_buffer(&tmp.path().join("other.txt"), "switch")
        .unwrap();
    app.poll_web_preview();
    assert!(app.web_previews[0].set_test_plot_deadline(now));
    assert!(
        !app.next_idle_wait(0).is_zero(),
        "hidden plots must not busy-loop"
    );
    app.editor.close_active();
    app.poll_web_preview();
    assert!(!app.web_previews[0].set_test_plot_deadline(now));
    assert!(
        !app.next_idle_wait(0).is_zero(),
        "an idle producer costs no ticks"
    );
}

#[test]
fn plot_stream_opens_once_merges_updates_and_reloads_latest_after_eof() {
    use std::io::Write;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = document_app(tmp.path(), "readme.txt", "keep this");
    let (mut producer, reply) = plot_request(&mut app);
    assert_eq!(reply, crate::view_ipc::ViewReply::Ok);
    let option = |v| serde_json::json!({"series":[{"type":"line","data":[v]}],"dataZoom":[{"type":"inside"}]});
    writeln!(producer, "{}", option(1)).unwrap();
    assert_eq!(wait_open(&mut app, tmp.path(), 1)["chart"], option(1));
    writeln!(producer, "{}", option(2)).unwrap();
    drop(producer);
    crate::test_budget::await_spawned(Duration::from_secs(3), "chart update", || {
        app.poll_web_preview();
        requests(tmp.path()).iter().any(|r| {
            r["op"] == "update"
                && r["update"]["series"] == option(2)["series"]
                && r["update"].get("dataZoom").is_none()
        })
    });
    assert_eq!(
        requests(tmp.path())
            .iter()
            .filter(|r| r["op"] == "open")
            .count(),
        1
    );
    app.handle_key(key(KeyCode::F(5), KeyModifiers::NONE))
        .unwrap();
    assert_eq!(wait_open(&mut app, tmp.path(), 2)["chart"], option(2));
    app.editor.close_active();
    closed(&mut app, tmp.path());
}

#[test]
fn plot_stream_refuses_unsupported_terminals_and_never_opens_a_raw_spec() {
    use std::io::Write;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = document_app(tmp.path(), "readme.txt", "test");
    app.cell_pixel = None;
    let (_, reply) = plot_request(&mut app);
    assert!(matches!(reply,crate::view_ipc::ViewReply::Err{message} if message.contains("Kitty")));
    assert!(app.web_previews.is_empty());
    app.cell_pixel = Some((10, 20));
    let (mut producer, reply) = plot_request(&mut app);
    assert_eq!(reply, crate::view_ipc::ViewReply::Ok);
    writeln!(
        producer,
        "{}",
        serde_json::json!({"html":"<script>bad()</script>"})
    )
    .unwrap();
    crate::test_budget::await_spawned(Duration::from_secs(3), "non-chart refused", || {
        app.poll_web_preview();
        app.status.contains("ECharts")
    });
    assert!(
        requests(tmp.path())
            .iter()
            .all(|r| r["spec"]["html"].is_null())
    );
}

#[test]
fn chart_files_open_as_echarts_only_on_explicit_approval() {
    let tmp = tempfile::tempdir().unwrap();
    let chart = serde_json::json!({"series":[{"type":"pie","data":[1,2]}]});
    let mut app = document_app(tmp.path(), "totals.echarts.json", &chart.to_string());
    preview_command(&mut app, "preview_interactive_file");
    assert!(app.web_previews.is_empty());
    confirm_preview(&mut app);
    assert_eq!(wait_open(&mut app, tmp.path(), 1)["chart"], chart);
}

#[test]
fn plot_stream_keeps_a_single_frame_when_the_producer_exits_before_first_draw() {
    use std::io::Write;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = document_app(tmp.path(), "readme.txt", "test");
    let (mut producer, reply) = plot_request(&mut app);
    assert_eq!(reply, crate::view_ipc::ViewReply::Ok);
    let chart = serde_json::json!({"series":[{"type":"heatmap","data":[[0,0,9]]}]});
    writeln!(producer, "{chart}").unwrap();
    drop(producer);
    assert_eq!(wait_open(&mut app, tmp.path(), 1)["chart"], chart);
    assert!(!app.status.starts_with("Plot ·"), "{}", app.status);
}

fn choose_visual(app: &mut App, item: &str) {
    let picker = app.list_picker.as_mut().expect("visualization picker");
    picker.selected = picker
        .rows
        .iter()
        .position(|row| row.label.contains(item))
        .unwrap_or_else(|| panic!("{item}: {:?}", picker.rows));
    app.confirm_list_picker();
}

#[test]
fn navigator_visualizations_open_reviewable_source_and_require_consent() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("secret.js"), "NOT_FOR_THE_PREVIEW").unwrap();
    let sample = "Documentation\n\n~~~html\n<script src=\"secret.js\"></script><button>Run</button>\n~~~\n\n~~~rust\npanic!()\n~~~\n~~~html\nincomplete";
    let mut app = document_app(tmp.path(), "reply.md", sample);
    preview_command(&mut app, "navigator_visualize");
    let rows = &app.list_picker.as_ref().unwrap().rows;
    assert_eq!(rows.iter().filter(|r| r.label.contains("HTML")).count(), 1);
    choose_visual(&mut app, "HTML");
    assert!(app.editor.scratch);
    assert!(app.editor.lines.join("\n").contains("Run"));
    assert!(!app.editor.lines.join("\n").contains("incomplete"));
    assert!(app.input_prompt.as_ref().unwrap().confirm);
    app.handle_input_prompt_key(key(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.web_previews.is_empty());
    assert!(requests(tmp.path()).is_empty());
    preview_command(&mut app, "preview_interactive_file");
    confirm_preview(&mut app);
    let spec = wait_open(&mut app, tmp.path(), 1);
    assert!(spec["html"].as_str().unwrap().contains("<button>Run"));
    assert!(!spec.to_string().contains("NOT_FOR_THE_PREVIEW"));
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("reply.md")).unwrap(),
        sample
    );
}

#[test]
fn navigator_visualizations_reject_unfinished_or_unrelated_code_and_render_each_type() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = document_app(
        tmp.path(),
        "reply.md",
        "~~~rust\n~~~html\n~~~\n~~~mermaid\nunfinished",
    );
    preview_chord(&mut app, 11);
    assert!(app.list_picker.is_none());
    assert!(app.status.contains("croft pair"), "{}", app.status);
    let sample = "~~~mermaid\ngraph LR\nA-->B\n~~~\n~~~echarts\n{\"series\":[{\"type\":\"bar\",\"data\":[2,3]}]}\n~~~";
    let mut app = document_app(tmp.path(), "diagram.md", sample);
    preview_chord(&mut app, 11);
    choose_visual(&mut app, "Mermaid");
    confirm_preview(&mut app);
    let spec = wait_open(&mut app, tmp.path(), 1);
    assert!(spec["html"].as_str().unwrap().contains("language-mermaid"));
    let mut app = document_app(tmp.path(), "bench.md", sample);
    preview_chord(&mut app, 11);
    choose_visual(&mut app, "ECharts");
    confirm_preview(&mut app);
    assert_eq!(
        wait_open(&mut app, tmp.path(), 2)["chart"]["series"][0]["data"],
        serde_json::json!([2, 3])
    );
}

#[test]
fn navigator_visual_request_is_selection_only_read_only_and_never_runs_the_reply() {
    if !crate::lsp::manager::is_on_path("python3") {
        return;
    }
    let tmp = tempfile::Builder::new()
        .prefix("nav")
        .tempdir_in("/tmp")
        .unwrap();
    let dir = tmp.path();
    let socket = dir.join("pair.sock");
    let relay = socket.clone();
    std::thread::spawn(move || {
        let _ = crate::collab::relay_serve(&relay);
    });
    crate::test_budget::await_spawned(Duration::from_secs(5), "pair relay", || {
        crate::session::is_alive(&socket)
    });
    let sample = "private-before\nserver -> store\nprivate-after";
    let mut app = document_app(dir, "demo.txt", sample);
    let script = dir.join("reply.py");
    let log = dir.join("request.json");
    let provider = crate::pair::FAKE_CLAUDE.replace(
        r#"delta("Reviewing.\n")"#,
        r#"delta("~~~mermaid\ngraph LR\nserver-->store\n~~~\n")
    delta("«EDIT demo.txt:0:0-0:0»\nREJECTED\n«END»\n")"#,
    );
    std::fs::write(&script, provider).unwrap();
    let mut cmd = std::process::Command::new("python3");
    cmd.arg(script).arg(&log).arg("notes");
    app.pair.host =
        Some(crate::pair_host::PairHost::spawn_cmd(&socket, "visual", None, cmd).unwrap());
    app.editor.selection = Some(crate::widgets::editor::EditorSelection {
        anchor: (1, 0),
        head: (1, 15),
    });
    preview_command(&mut app, "navigator_visualize");
    choose_visual(&mut app, "Architecture");
    assert!(!log.exists() || std::fs::read(&log).unwrap().is_empty());
    app.handle_input_prompt_key(key(KeyCode::Enter, KeyModifiers::NONE));
    crate::test_budget::await_spawned(Duration::from_secs(8), "visual response", || {
        app.poll_pair();
        app.status.contains("visualization ready")
    });
    let sent = std::fs::read_to_string(&log).unwrap();
    assert!(
        sent.contains("server -> store") && sent.contains("mermaid"),
        "{sent}"
    );
    assert!(!sent.contains("private-before") && !sent.contains("private-after"));
    assert_eq!(app.editor.lines.join("\n"), sample);
    assert!(app.web_previews.is_empty() && requests(dir).is_empty());
    preview_chord(&mut app, 11);
    choose_visual(&mut app, "Mermaid");
    assert!(app.input_prompt.as_ref().unwrap().confirm);
    assert!(app.editor.lines.join("\n").contains("server-->store"));
    assert!(!app.editor.lines.join("\n").contains("REJECTED"));
}

#[test]
fn navigator_visuals_forget_pending_prompts_when_the_conversation_changes() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = document_app(tmp.path(), "demo.txt", "first provider");
    let code = "~~~html\n<button>test</button>\n~~~";
    assert!(app.pair.visuals.receive(code));
    preview_chord(&mut app, 11);
    let old = app.list_picker.as_ref().unwrap().rows[0].id.clone();
    app.clear_navigator_notes();
    assert!(
        app.list_picker.is_none(),
        "old artifacts must leave with the conversation"
    );
    app.choose_visualization(&old);
    assert!(app.input_prompt.is_none());
    assert!(app.status.contains("changed"));
    app.choose_visualization("html");
    assert!(app.input_prompt.is_some());
    app.clear_navigator_notes();
    assert!(
        app.input_prompt.is_none(),
        "a new provider must never inherit pending prompts"
    );
    app.browser_address(None);
    app.clear_navigator_notes();
    assert!(
        app.input_prompt.is_some(),
        "do not dismiss unrelated prompts"
    );
    assert!(requests(tmp.path()).is_empty());
}

#[test]
fn navigator_visual_requests_reject_large_excerpts_and_changed_sources() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = document_app(tmp.path(), "huge.md", &"x".repeat(65537));
    app.choose_visualization("mermaid");
    assert!(app.input_prompt.is_none());
    assert!(app.status.contains("64 KiB"));
    app.editor.selection = Some(crate::widgets::editor::EditorSelection {
        anchor: (0, 0),
        head: (0, 65537),
    });
    app.choose_visualization("html");
    assert!(app.input_prompt.is_none());
    assert!(
        !app.pair
            .visuals
            .receive(&("~~~html\n".to_string() + &"x".repeat(1024 * 1024) + "\n~~~"))
    );
    app.editor.selection = Some(crate::widgets::editor::EditorSelection {
        anchor: (0, 7),
        head: (0, 19),
    });
    app.choose_visualization("echarts");
    assert!(app.input_prompt.is_some());
    app.editor.edit_seq += 1;
    app.handle_input_prompt_key(key(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.input_prompt.is_none());
    assert!(app.status.contains("Source changed"));
    assert!(app.web_previews.is_empty() && requests(tmp.path()).is_empty());
}

#[test]
fn navigator_visual_source_does_not_start_a_language_server_or_share_its_contents() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = document_app(tmp.path(), "project.html", "<main>workspace</main>");
    let original = app.editor.path.clone().unwrap();
    assert!(
        app.pair
            .visuals
            .receive("~~~html\n<h1>Private draft</h1>\n~~~")
    );
    preview_chord(&mut app, 11);
    choose_visual(&mut app, "HTML");
    let artifact = app.editor.path.clone().unwrap();
    app.sync_lsp();
    let synced = app.lsp.manager.as_ref().unwrap();
    assert!(
        synced.synced_text_for_test(&original).is_some(),
        "workspace language sync"
    );
    assert!(
        synced.synced_text_for_test(&artifact).is_none(),
        "a preview scratch buffer must not auto-install or activate an HTML server"
    );
    assert!(app.input_prompt.as_ref().is_some_and(|p| p.confirm));
}

#[test]
fn reviewing_a_reply_again_preserves_the_edited_draft_and_real_files_with_the_same_label() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = document_app(dir.path(), "notes.txt", "ready");
    assert!(app.pair.visuals.receive("~~~html\n<h1>Original</h1>\n~~~"));
    preview_chord(&mut app, 11);
    let id = app.list_picker.as_ref().unwrap().rows[0].id.clone();
    app.close_list_picker();
    let real = dir.path().join(format!("Visualization-{id}.html"));
    std::fs::write(&real, "on disk").unwrap();
    app.editor.open(&real).unwrap();
    app.editor.lines[0] = "edited project file".into();
    app.editor.edit_seq += 1;
    let original = app.editor.tab_id;
    app.choose_visualization(&id);
    let draft = app.editor.tab_id;
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    app.editor.lines[0] = "<h1>Mine</h1>".into();
    app.editor.edit_seq += 1;
    app.editor.select(0);
    preview_chord(&mut app, 11);
    choose_visual(&mut app, "HTML");
    assert_eq!(app.editor.tab_id, draft);
    assert_eq!(app.editor.lines[0], "<h1>Mine</h1>");
    assert!(app.input_prompt.is_some());
    assert!(
        app.editor
            .iter_tabs()
            .any(|t| t.tab_id == original && t.lines[0] == "edited project file")
    );
    assert_eq!(std::fs::read_to_string(real).unwrap(), "on disk");
    assert!(requests(dir.path()).is_empty());
}

#[test]
fn a_workspace_change_keeps_generated_drafts_out_of_language_sync_and_reviewable() {
    let dir = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let mut app = document_app(
        dir.path(),
        "file.md",
        "~~~html\n<strong>Review</strong>\n~~~",
    );
    preview_chord(&mut app, 11);
    choose_visual(&mut app, "HTML");
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    let path = app.editor.path.clone().unwrap();
    app.change_workspace_root(other.path().to_path_buf());
    app.settle_workspace_load();
    assert_eq!(app.editor.path.as_ref(), Some(&path));
    app.sync_lsp();
    assert!(
        app.lsp
            .manager
            .as_ref()
            .unwrap()
            .synced_text_for_test(&path)
            .is_none()
    );
    preview_command(&mut app, "preview_interactive_file");
    assert!(app.input_prompt.as_ref().is_some_and(|p| p.confirm));
    assert!(app.web_previews.is_empty() && requests(dir.path()).is_empty());
}

#[test]
fn a_new_workspace_does_not_inherit_pending_visualization_requests() {
    let dir = tempfile::tempdir().unwrap();
    let next = tempfile::tempdir().unwrap();
    let mut app = document_app(
        dir.path(),
        "file.txt",
        "only the original provider may see this",
    );
    app.choose_visualization("html");
    assert!(app.input_prompt.is_some());
    app.change_workspace_root(next.path().to_path_buf());
    app.settle_workspace_load();
    assert!(
        app.input_prompt.is_none(),
        "an unsent excerpt must not cross workspaces"
    );
    assert!(app.web_previews.is_empty());
}

fn panel_app(tmp: &Path, messages: bool) -> (App, PathBuf) {
    let mut app = document_app(tmp, "private.rs", "unshared text");
    let source = format!(
        "id='board'\nname='Board'\nversion='1.0'\napi_version=2\n[runtime]\nprogram='run'\n[[runtime.webviews]]\nid='summary'\ntitle='Build history'\nmessages={messages}\n"
    );
    let manifest = crate::ext_manifest::parse(&source).unwrap();
    let config = tmp.join("config");
    let directory = config.join("extensions/board");
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("extension.toml");
    std::fs::write(&path, &source).unwrap();
    let script = br#"#!/bin/sh
log="$(dirname "$0")/calls"
n=0
while IFS= read -r request; do
    printf '%s\n' "$request" >> "$log"
    n=$((n+1))
    case "$request" in
       *initialize*) result='{"protocol":2}' ;;
       *webviews/open*) while [ -f "$log.block" ]; do sleep .01; done
            result='{"html":"<p id=\"count\">3</p>"}' ;;
       *webviews/message*) result='{"body":{"count":4}}' ;;
       *) exit 1 ;;
    esac
    echo "{\"id\":$n,\"result\":$result}"
done
"#;
    let store = tmp.join("store");
    let (payload, bytes) = crate::ext_payload::payload_for_test(&[("run", script)]);
    crate::ext_payload::install(&store, &manifest, source.as_bytes(), &payload, &bytes)
        .unwrap()
        .keep();
    app.config_dir = config;
    app.ext_programs = crate::ext_host::Programs::new(store);
    (app, path)
}

fn select_panel(app: &mut App) {
    preview_command(app, "open_extension_webview");
    let picker = app.list_picker.as_ref().expect("a panel picker");
    assert_eq!(picker.visible_count(), 1);
    let row = picker.selected_row().unwrap();
    assert!(row.label.contains("Build history") && row.label.contains("board"));
    app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
        .unwrap();
    assert!(
        app.input_prompt
            .as_ref()
            .unwrap()
            .details
            .iter()
            .any(|d| d.ends_with("/run"))
    );
}

#[test]
fn extension_webview_never_runs_on_discovery_cancel_or_a_stale_approval() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, path) = panel_app(tmp.path(), true);
    select_panel(&mut app);
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(app.input_prompt.is_none());
    select_panel(&mut app);
    let source = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, source.replace("history", "other")).unwrap();
    confirm_preview(&mut app);
    assert!(app.web_previews.is_empty() && app.status.contains("changed"));
    std::fs::write(&path, &source).unwrap();
    select_panel(&mut app);
    let (payload, bytes) = crate::ext_payload::payload_for_test(&[("run", b"#!/bin/sh\nexit 3\n")]);
    crate::ext_payload::install(
        &app.ext_programs.store,
        &crate::ext_manifest::parse(&source).unwrap(),
        source.as_bytes(),
        &payload,
        &bytes,
    )
    .unwrap()
    .keep();
    confirm_preview(&mut app);
    assert!(app.web_previews.is_empty() && app.status.contains("changed"));
    select_panel(&mut app);
    app.disabled_extensions.insert("board".into());
    confirm_preview(&mut app);
    assert!(app.web_previews.is_empty());
    preview_command(&mut app, "open_extension_webview");
    assert!(app.list_picker.is_none());
    assert_eq!(app.status, "No enabled extension contributes a webview");
    assert!(requests(tmp.path()).is_empty());
    assert!(app.ext_programs.troubles().next().is_none());
    assert!(!app.consented_extensions.contains("board"));
}

#[test]
fn extension_webview_without_messages_is_plain_html_and_disable_stops_it() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, _) = panel_app(tmp.path(), false);
    select_panel(&mut app);
    confirm_preview(&mut app);
    let spec = wait_open(&mut app, tmp.path(), 1);
    assert_eq!(spec["html"], "<p id=\"count\">3</p>");
    assert!(!app.consented_extensions.contains("board"));
    app.stop_program("board");
    crate::test_budget::await_spawned(Duration::from_secs(3), "webview EOF", || {
        app.poll_web_preview();
        tmp.path().join("requests.closed").exists()
    });
    assert!(app.web_previews.is_empty());
    assert!(
        app.editor
            .image
            .as_ref()
            .unwrap()
            .live_header
            .as_deref()
            .unwrap()
            .contains("stopped")
    );
}

#[test]
fn extension_webview_only_bridges_the_approved_instance_and_refresh_changes_it() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, path) = panel_app(tmp.path(), true);
    let stand_in = RECORD.replace(
        "case \"$request\" in",
        r#"case "$request" in
            *'"op":"open"'*)
                marker=$(printf '%s' "$request" | sed -n 's/.*\(croft-panel-[a-f0-9]*:\).*/\1/p')
                echo '{"event":"page","view":"preview","url":"about:srcdoc"}'
                echo '{"event":"page","view":"preview","url":"about:srcdoc#runs/818"}'
                echo '{"event":"console","view":"preview","text":"croft-panel-wrong:[1,true]"}'
                echo "{\"event\":\"console\",\"view\":\"preview\",\"text\":\"$marker[]\"}"
                echo "{\"event\":\"console\",\"view\":\"preview\",\"text\":\"$marker[1,42]\"}" ;;"#,
    );
    crate::proc::stand_in_script(tmp.path(), "tg", &stand_in);
    select_panel(&mut app);
    assert!(
        app.input_prompt
            .as_ref()
            .unwrap()
            .details
            .iter()
            .any(|d| d.contains("messages"))
    );
    confirm_preview(&mut app);
    let first = wait_open(&mut app, tmp.path(), 1);
    assert!(first["html"].as_str().unwrap().contains("postMessage"));
    let calls = panel_log(&app, &path);
    for i in 1..=2 {
        crate::test_budget::await_spawned(Duration::from_secs(3), "panel reply", || {
            app.poll_web_preview();
            requests(tmp.path())
                .iter()
                .filter(|r| {
                    r["op"] == "navigate"
                        && r["url"].as_str().is_some_and(|url| {
                            url.starts_with("javascript:") && url.contains("count")
                        })
                })
                .count()
                >= i
        });
        if i == 1 {
            app.handle_key(key(KeyCode::F(5), KeyModifiers::NONE))
                .unwrap();
            let second = wait_open(&mut app, tmp.path(), 2);
            assert_ne!(first["html"], second["html"]);
        }
    }
    let text = std::fs::read_to_string(calls).unwrap();
    assert!(!text.contains("private.rs") && !text.contains("unshared text"));
    let log: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .filter(|v: &Value| v["method"] != "initialize")
        .collect();
    assert_eq!(log.len(), 4, "{text}");
    for pair in log.chunks(2) {
        assert_eq!(pair[0]["method"], "webviews/open");
        assert_eq!(pair[1]["method"], "webviews/message");
        assert_eq!(pair[1]["params"]["body"], 42);
        assert_eq!(pair[1]["params"]["instance"], pair[0]["params"]["instance"]);
    }
    assert_ne!(log[0]["params"]["instance"], log[2]["params"]["instance"]);
    app.editor.close_active();
    closed(&mut app, tmp.path());
}

fn panel_log(app: &App, manifest: &Path) -> PathBuf {
    let source = std::fs::read_to_string(manifest).unwrap();
    crate::ext_payload::program(
        &app.ext_programs.store,
        &crate::ext_manifest::parse(&source).unwrap(),
        &crate::net::sha256_hex(source.as_bytes()),
    )
    .unwrap()
    .with_file_name("calls")
}

#[test]
fn extension_webview_drops_a_late_page_when_the_manifest_changes() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, path) = panel_app(tmp.path(), true);
    let log = panel_log(&app, &path);
    let hold = log.with_extension("block");
    std::fs::write(&hold, "").unwrap();
    select_panel(&mut app);
    confirm_preview(&mut app);
    crate::test_budget::await_spawned(Duration::from_secs(3), "start opening the panel", || {
        draw(&mut app, 150, 45);
        app.poll_web_preview();
        std::fs::read_to_string(&log).is_ok_and(|l| l.contains("webviews/open"))
    });
    std::fs::write(path, "id='retired'\nname='Retired'").unwrap();
    std::fs::remove_file(hold).unwrap();
    crate::test_budget::await_spawned(Duration::from_secs(3), "react to the stale answer", || {
        app.poll_web_preview();
        app.web_previews.is_empty() || requests(tmp.path()).iter().any(|r| r["op"] == "open")
    });
    assert!(
        app.web_previews.is_empty(),
        "an answer from a removed panel must be discarded"
    );
    assert!(app.status.contains("changed"));
    assert!(!requests(tmp.path()).iter().any(|r| r["op"] == "open"));
}

#[test]
fn extension_webview_ignores_duplicate_requests_and_stops_on_navigation() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut app, path) = panel_app(tmp.path(), true);
    let log = panel_log(&app, &path);
    let renderer = RECORD.replace(
        "case \"$request\" in",
        r#"case "$request" in
            *'"op":"open"'*)
                marker=$(printf '%s' "$request" | sed -n 's/.*\(croft-panel-[a-f0-9]*:\).*/\1/p')
                echo '{"event":"page","view":"preview","url":"about:srcdoc"}'
                echo '{"event":"page","view":"preview","url":"about:srcdoc#runs/818"}'
                # A missing part must not run a different operation, consume the
                # sequence number, or block a complete message that follows.
                echo "{\"event\":\"console\",\"view\":\"preview\",\"text\":\"$marker+0:[1,\"}"
                echo "{\"event\":\"console\",\"view\":\"preview\",\"text\":\"$marker=2:99]\"}"
                echo "{\"event\":\"console\",\"view\":\"preview\",\"text\":\"$marker+0:[1,\"}"
                echo "{\"event\":\"console\",\"view\":\"preview\",\"text\":\"$marker=1:7]\"}" ;;
            *'"op":"navigate"'*)
                if [ -z "$sent" ]; then
                    sent=yes
                    echo "{\"event\":\"console\",\"view\":\"preview\",\"text\":\"$marker[1,77]\"}"
                    echo "{\"event\":\"console\",\"view\":\"preview\",\"text\":\"$marker[2,8]\"}"
                else
                    echo '{"event":"page","view":"preview","url":"https://outside.invalid/"}'
                    echo "{\"event\":\"console\",\"view\":\"preview\",\"text\":\"$marker[3,9]\"}"
                fi ;;"#,
    );
    crate::proc::stand_in_script(tmp.path(), "tg", &renderer);
    select_panel(&mut app);
    confirm_preview(&mut app);
    wait_open(&mut app, tmp.path(), 1);
    crate::test_budget::await_spawned(Duration::from_secs(3), "navigation stops the panel", || {
        app.poll_web_preview();
        app.web_previews.is_empty()
    });
    let log = std::fs::read_to_string(log).unwrap();
    let bodies: Vec<_> = log
        .lines()
        .map(|s| serde_json::from_str::<Value>(s).unwrap())
        .filter(|r| r["method"] == "webviews/message")
        .map(|r| r["params"]["body"].as_i64().unwrap())
        .collect();
    assert_eq!(bodies, [7, 8]);
}

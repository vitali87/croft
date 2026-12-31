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
        app.web_preview.is_none(),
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
    assert!(app.web_preview.is_none());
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
    assert!(app.web_preview.is_none());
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

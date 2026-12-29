//! No view may paint outside the area it is given (#1121). What it paints
//! there covers its neighbour, and stays until that neighbour repaints.

use ratatui::{buffer::Buffer, layout::Rect, widgets::Widget};
use std::path::{Path, PathBuf};

use crate::theme::Theme;
use crate::widgets::editor::{Editor, EditorTabs};
use crate::widgets::view_cx::ViewCx;

/// Longer than any test area, and with characters two cells wide: text cut
/// at so many characters instead of so many cells runs over by the rest.
const LONG: &str = "日本語の長い名前がどこまでも続いて隣の画面にはみ出す-and-then-some-more-latin-text-that-goes-on";

type Paint<'a> = &'a mut dyn FnMut(Theme, Rect, &mut Buffer);

/// Paint into areas of many sizes in the middle of a marked buffer, in a
/// theme with its own surfaces and in one without, and return the first
/// cells painted outside, or the panic, of each theme.
fn outside(name: &str, paint: Paint) -> Vec<String> {
    outside_from(1, name, paint)
}

/// [`outside`] for areas at least `min` cells wide.
fn outside_from(min: u16, name: &str, paint: Paint) -> Vec<String> {
    let mut found = Vec::new();
    for (theme_name, theme) in [("loch", Theme::LOCH), ("dark-blue", Theme::DARK_BLUE)] {
        'sizes: for h in [1, 2, 3, 6, 12, 24] {
            for w in (min..=30).chain([45, 70]) {
                let area = Rect::new(10, 4, w, h);
                let mut buf = Buffer::empty(Rect::new(0, 0, 160, 30));
                for cell in &mut buf.content {
                    cell.set_symbol("\u{2592}");
                }
                let clean = buf.clone();
                let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    paint(theme, area, &mut buf);
                }));
                if ran.is_err() {
                    found.push(format!("{name} ({theme_name}) panics at {w}x{h}"));
                    break 'sizes;
                }
                let spilled: String = (0..buf.area.height)
                    .flat_map(|y| (0..buf.area.width).map(move |x| (x, y)))
                    .filter(|&(x, y)| !area.contains((x, y).into()))
                    .filter(|&at| buf[at] != clean[at])
                    .map(|at| format!("{at:?}{}", buf[at].symbol()))
                    .collect();
                if !spilled.is_empty() {
                    found.push(format!(
                        "{name} ({theme_name}) at {w}x{h} paints outside: {spilled:?}"
                    ));
                    break 'sizes;
                }
            }
        }
    }
    found
}

fn cx(theme: Theme) -> ViewCx {
    ViewCx {
        theme,
        focused: true,
        pointer: None,
    }
}

fn fail_on(found: Vec<String>) {
    assert!(found.is_empty(), "\n{}", found.join("\n"));
}

/// #1121: every editor view, on files and lines named far past its width.
#[test]
fn no_editor_view_paints_outside_its_area() {
    let dir = tempfile::tempdir().unwrap();
    let path = |ext: &str| dir.path().join(format!("{LONG}.{ext}"));
    let write = |ext: &str, bytes: &[u8]| -> PathBuf {
        std::fs::write(path(ext), bytes).unwrap();
        path(ext)
    };
    let text = format!("fn main() {{}} // {LONG}\n").repeat(12);
    let png = {
        let mut out = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(8, 8)
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    };
    let files = [
        write("rs", text.as_bytes()),
        write("md", format!("# {LONG}\n\n{LONG}\n").as_bytes()),
        write("csv", format!("{LONG},b\n1,{LONG}\n").as_bytes()),
        write("png", &png),
        write("bin", &[0u8, 1, 2, 255].repeat(100)),
    ];
    let mut found = Vec::new();
    for file in &files {
        let mut tabs = EditorTabs::new();
        tabs.open(file).unwrap();
        let name = file.extension().unwrap().to_string_lossy().into_owned();
        found.extend(outside(&name, &mut |theme, area, buf| {
            tabs.theme = theme;
            (&mut tabs).render(area, buf);
        }));
    }
    let raw = format!("diff --git a/{LONG} b/{LONG}\n@@ -1 +1 @@ {LONG}\n-{LONG}\n+{LONG}\n");
    let mut diffs = [EditorTabs::new(), EditorTabs::new(), EditorTabs::new()];
    diffs[0]
        .open_git_diff_side_by_side(Path::new(LONG), &raw)
        .unwrap();
    diffs[1]
        .open_deleted_diff_with_text(Path::new(LONG), &text)
        .unwrap();
    diffs[2].open_diff(&files[0], &files[1]).unwrap();
    for (tabs, name) in diffs.iter_mut().zip(["patch", "deleted file", "two files"]) {
        found.extend(outside(name, &mut |theme, area, buf| {
            tabs.theme = theme;
            (&mut *tabs).render(area, buf);
        }));
    }
    fail_on(found);
}

/// #1121: what the editor writes after a line's text ends at the pane's
/// edge, also when it is in characters two cells wide.
#[test]
fn no_note_after_a_line_paints_outside_the_editor() {
    let mut found = Vec::new();
    for note in ["blame", "inline value"] {
        let mut e = Editor::new();
        e.lines = vec!["let x = 1;".into()];
        e.focused = true;
        if note == "blame" {
            let commit = crate::git::BlameCommit {
                hash: "abc12345".into(),
                summary: LONG.into(),
                author: "山田太郎".into(),
                age_secs: 90,
                uncommitted: false,
            };
            let blame = crate::git::Blame::new(vec![std::sync::Arc::new(commit)], None);
            let path = PathBuf::from("a.rs");
            e.path = Some(path.clone());
            e.set_blame(path, Some(blame));
            assert!(e.current_line_blame_annotation().is_some());
        } else {
            e.inline_values.insert(0, format!("x = {LONG}"));
        }
        found.extend(outside(note, &mut |theme, area, buf| {
            e.theme = theme;
            (&mut e).render(area, buf);
        }));
    }
    fail_on(found);
}

/// The narrowest the app lets the side bar get (`SIDEBAR_WIDTH_MIN`).
const SIDE_BAR_MIN: u16 = 12;

/// #1121: the side-bar and panel views, holding names far past their width.
#[test]
fn no_side_bar_or_panel_view_paints_outside_its_area() {
    let mut found = Vec::new();

    for targets in [0, 3] {
        let mut remote = crate::widgets::remote::RemotePanel::new();
        remote.targets = vec![
            crate::ssh_hosts::RemoteTarget {
                alias: LONG.into(),
                host_name: Some(LONG.into()),
                user: Some(LONG.into()),
            };
            targets
        ];
        found.extend(outside_from(SIDE_BAR_MIN, "remote", &mut |t, a, b| {
            remote.draw(&cx(t), a, b)
        }));
        for c in LONG.chars() {
            remote.push_filter_char(c);
        }
        remote.push_filter_char('?');
        found.extend(outside_from(
            SIDE_BAR_MIN,
            "remote filter",
            &mut |t, a, b| remote.draw(&cx(t), a, b),
        ));
    }

    let mut captures = crate::widgets::captures::CapturesPanel::new();
    found.extend(outside("no captures", &mut |t, a, b| {
        captures.draw(&cx(t), a, b)
    }));
    captures.push(crate::widgets::captures::CapturedLine {
        pane: LONG.into(),
        shell_pid: None,
        message: LONG.into(),
        line: LONG.into(),
        anchor: None,
    });
    found.extend(outside("captures", &mut |t, a, b| {
        captures.draw(&cx(t), a, b)
    }));

    let mut ports = crate::widgets::ports::PortsPanel::new();
    ports.upsert(
        8080,
        Some(format!("http://{LONG}")),
        Some(LONG.into()),
        crate::widgets::ports::PortOrigin::Remote(LONG.into()),
    );
    found.extend(outside("ports", &mut |t, a, b| ports.draw(&cx(t), a, b)));

    let mut testing = crate::widgets::testing::TestingPanel::new();
    found.extend(outside_from(SIDE_BAR_MIN, "no tests", &mut |t, a, b| {
        testing.draw(&cx(t), a, b)
    }));
    testing.apply_case(crate::testing::model::TestCase {
        name: format!("{LONG}::{LONG}"),
        status: crate::testing::model::TestStatus::Failed,
    });
    found.extend(outside_from(SIDE_BAR_MIN, "testing", &mut |t, a, b| {
        testing.draw(&cx(t), a, b)
    }));

    let mut debug = crate::widgets::run_debug::RunDebugPanel::new();
    debug.active_file = Some(PathBuf::from(format!("/x/{LONG}.py")));
    debug.feedback = Some(LONG.into());
    debug.breakpoints = vec![crate::widgets::run_debug::BreakpointItem {
        path: PathBuf::from(LONG),
        line: 1,
        label: LONG.into(),
        detail: Some(LONG.into()),
    }];
    found.extend(outside_from(SIDE_BAR_MIN, "run", &mut |t, a, b| {
        debug.draw(&cx(t), a, b)
    }));
    debug.debug_active = true;
    debug.debug_status = LONG.into();
    debug.repl_input = LONG.into();
    use crate::widgets::run_debug::{DebugRow, DebugRowKind};
    debug.debug_rows = vec![
        DebugRowKind::Header { title: LONG.into() },
        DebugRowKind::Thread {
            id: 1,
            name: LONG.into(),
            selected: true,
        },
        DebugRowKind::Frame {
            id: 1,
            selected: true,
            name: LONG.into(),
            location: LONG.into(),
        },
        DebugRowKind::Scope {
            name: LONG.into(),
            index: 0,
            open: Some(true),
        },
        DebugRowKind::Variable {
            reference: 1,
            parent_ref: 1,
            expandable: true,
            expanded: false,
            name: LONG.into(),
            value: LONG.into(),
            type_name: LONG.into(),
            evaluate_name: None,
        },
    ]
    .into_iter()
    .map(|kind| DebugRow { indent: 1, kind })
    .collect();
    found.extend(outside_from(SIDE_BAR_MIN, "debug", &mut |t, a, b| {
        debug.draw(&cx(t), a, b)
    }));

    let mut extensions = crate::widgets::extensions::ExtensionsPanel::new();
    let item = |builtin, available, vscode| crate::widgets::extensions::ExtensionItem {
        id: LONG.into(),
        name: LONG.into(),
        description: LONG.into(),
        builtin,
        enabled: true,
        available,
        removable: true,
        vscode,
        install: vscode.then(|| LONG.into()),
    };
    extensions.set_items(vec![
        item(true, false, false),
        item(false, false, false),
        item(false, true, false),
        item(false, false, true),
    ]);
    found.extend(outside_from(SIDE_BAR_MIN, "extensions", &mut |t, a, b| {
        extensions.draw(&cx(t), a, b)
    }));

    let mut codeql = crate::widgets::codeql::CodeqlPanel::new();
    found.extend(outside_from(SIDE_BAR_MIN, "codeql", &mut |t, a, b| {
        codeql.draw(&cx(t), a, b)
    }));

    let mut scm = crate::widgets::source_control::SourceControlPanel::new();
    found.extend(outside_from(
        SIDE_BAR_MIN,
        "no repository",
        &mut |t, a, b| scm.draw(&cx(t), a, b),
    ));

    let mut search = crate::widgets::search::SearchPanel::new(PathBuf::from("/x"));
    search.query = LONG.into();
    found.extend(outside_from(SIDE_BAR_MIN, "search", &mut |t, a, b| {
        search.draw(&cx(t), a, b)
    }));

    let hits: Vec<_> = (1..4)
        .map(|line_no| crate::search::SearchHit {
            path: PathBuf::from(format!("/x/{LONG}/{LONG}.rs")),
            line_no,
            line_text: LONG.into(),
            multiline: None,
            matches: 1,
        })
        .collect();
    search.add_hits(hits);
    found.extend(outside_from(
        SIDE_BAR_MIN,
        "search results",
        &mut |t, a, b| search.draw(&cx(t), a, b),
    ));

    let entry = |staged| crate::git::ChangeEntry {
        path: format!("{LONG}/{LONG}.rs"),
        kind: if staged {
            crate::git::ChangeKind::StagedModified
        } else {
            crate::git::ChangeKind::Modified
        },
        ..Default::default()
    };
    let status = crate::git::GitStatus {
        in_repo: true,
        branch: Some(LONG.into()),
        ahead: 12,
        behind: 34,
        changed_count: 2,
        ..Default::default()
    };
    scm.set_status(status, vec![entry(true), entry(false)]);
    scm.commit_feedback = Some(LONG.into());
    found.extend(outside_from(
        SIDE_BAR_MIN,
        "source control",
        &mut |t, a, b| scm.draw(&cx(t), a, b),
    ));
    fail_on(found);
}

/// #1121: a file whose name is wider than the tab strip still has its tab,
/// cut to the strip, with a close button.
#[test]
fn a_tab_wider_than_the_strip_is_cut_instead_of_left_out() {
    let mut tabs = EditorTabs::new();
    tabs.open_text_buffer(Path::new(LONG), "x\n").unwrap();
    for theme in [Theme::LOCH, Theme::DARK_BLUE] {
        tabs.theme = theme;
        let area = Rect::new(0, 0, 30, 6);
        let mut buf = Buffer::empty(area);
        (&mut tabs).render(area, &mut buf);
        let strip: String = (0..30).map(|x| buf[(x, 0)].symbol()).collect();
        assert!(
            strip.contains("\u{65e5}") && strip.contains("\u{2715}"),
            "{strip:?}"
        );
    }
}

/// A pane too narrow for text shows no line, so a click there means none:
/// not one of the wider frame before it, which may be gone, nor one that a
/// wider frame would show.
#[test]
fn a_click_in_a_pane_too_narrow_for_text_does_nothing() {
    let mut editor = Editor::new();
    editor.lines = vec!["one".into(), "two".into(), "three".into()];
    let mut buf = Buffer::empty(Rect::new(0, 0, 60, 20));
    (&mut editor).render(Rect::new(0, 0, 60, 20), &mut buf);
    for left in [3, 1] {
        editor.lines.truncate(left);
        (&mut editor).render(Rect::new(0, 0, 5, 20), &mut buf);
        for (col, row) in (0..5).flat_map(|col| (0..20).map(move |row| (col, row))) {
            editor.click(col, row);
            assert_eq!((editor.cursor_row, editor.cursor_col), (0, 0));
            assert_eq!(editor.gutter_line_at(col, row), None);
            assert_eq!(editor.buffer_pos_at(col, row), None);
        }
    }
}
